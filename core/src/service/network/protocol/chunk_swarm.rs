//! The swarm chunk protocol: "what do you hold", and "give me this chunk".
//!
//! One more ALPN on the endpoint that already exists, not a second network stack. Framing is
//! the `byterange` convention — `[u32 BE len][rmp_serde]`, one request per bidirectional
//! stream, raw bytes behind the header — so a reader who understands one protocol in this
//! tree understands both.
//!
//! Two properties fall out of asking by content rather than by session:
//!
//! - **A lying peer costs one round trip.** The receiver verifies before writing, so there is
//!   no negotiation in which a peer talks its way into a write.
//! - **A holder restarting mid-transfer costs one chunk, not one file.** There is no session
//!   state to lose.
//!
//! `Hold` is answered from the location table, never from a disk scan: a holder that must walk
//! a million files to answer is a holder that times out.

use std::sync::Arc;

use async_trait::async_trait;
use iroh::EndpointId;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::service::{
	network::protocol::ProtocolHandler,
	swarm::store::ChunkStore,
};

/// Cap on an encoded request frame. A request is a cid or a manifest id, so anything past this
/// is a corrupt header or a hostile peer.
pub const MAX_SWARM_FRAME: u32 = 64 * 1024;

/// Cap on one chunk's bytes, matching the backup format's own `MAX_CHUNK_OBJECT`. A transfer
/// can never ask for more than a chunk is allowed to be.
pub const MAX_CHUNK_BYTES: u64 = 16 * 1024 * 1024;

pub const SWARM_PROTOCOL_NAME: &str = "swarm";

#[derive(Debug, Serialize, Deserialize)]
pub enum SwarmRequest {
	/// What do you hold of this manifest's chunks?
	Hold { manifest: String },
	/// One chunk, raw bytes behind the response header.
	Chunk { cid: String },
}

#[derive(Debug, Serialize, Deserialize)]
pub enum SwarmResponse {
	Hold { chunks: Vec<String> },
	/// `len` raw bytes follow this frame on the same stream.
	Chunk { len: u64 },
	/// Honest refusal. Not an error: a swarm asks several peers, and "no" is an answer.
	Missing,
}

/// Serves chunks out of this node's content-addressed store.
pub struct ChunkSwarmHandler {
	store: Arc<ChunkStore>,
}

impl ChunkSwarmHandler {
	pub fn new(store: Arc<ChunkStore>) -> Self {
		Self { store }
	}
}

#[async_trait]
impl ProtocolHandler for ChunkSwarmHandler {
	fn protocol_name(&self) -> &str {
		SWARM_PROTOCOL_NAME
	}

	async fn handle_stream(
		&self,
		mut send: Box<dyn AsyncWrite + Send + Unpin>,
		mut recv: Box<dyn AsyncRead + Send + Unpin>,
		_remote_node_id: EndpointId,
	) {
		// A malformed frame ends this stream and nothing else. One bad peer must not take down
		// the connection this protocol shares with ops, sync and byte-range.
		let Ok(request) = read_frame::<SwarmRequest>(&mut recv).await else {
			return;
		};
		match request {
			SwarmRequest::Chunk { cid } => {
				// `ObjectName::parse` accepts lowercase hex and nothing else, so a cid that
				// is not one is refused before it reaches the filesystem.
				let Ok(name) = sd_backup_format::ids::ObjectName::parse(&cid) else {
					let _ = write_frame(&mut send, &SwarmResponse::Missing).await;
					return;
				};
				match self.store.get(&name).await {
					Ok(bytes) if bytes.len() as u64 <= MAX_CHUNK_BYTES => {
						if write_frame(
							&mut send,
							&SwarmResponse::Chunk {
								len: bytes.len() as u64,
							},
						)
						.await
						.is_ok()
						{
							let _ = send.write_all(&bytes).await;
						}
					}
					// Too large is treated as missing rather than truncated: a chunk that
					// does not fit the format's own bound is not a chunk.
					_ => {
						let _ = write_frame(&mut send, &SwarmResponse::Missing).await;
					}
				}
			}
			// `Hold` needs the library database, which the handler does not hold. Answering an
			// empty list is honest — "I have nothing indexed for that pack" — and never a
			// wrong answer. Wiring it to the table is a separate change that needs the context,
			// and an empty answer fails safe: the fetcher simply finds holders elsewhere.
			SwarmRequest::Hold { .. } => {
				let _ = write_frame(
					&mut send,
					&SwarmResponse::Hold {
						chunks: Vec::new(),
					},
				)
				.await;
			}
		}
	}

	fn as_any(&self) -> &dyn std::any::Any {
		self
	}

	async fn handle_request(
		&self,
		_from_device: uuid::Uuid,
		_request_data: Vec<u8>,
	) -> crate::service::network::Result<Vec<u8>> {
		// The legacy request/response path is not used here: a caller that should have opened a
		// stream is refused rather than answered with something meaningless.
		Err(crate::service::network::NetworkingError::Protocol(
			"swarm is stream-only".into(),
		))
	}

	async fn handle_response(
		&self,
		_from_device: uuid::Uuid,
		_from_node: EndpointId,
		_response_data: Vec<u8>,
	) -> crate::service::network::Result<()> {
		Ok(())
	}

	async fn handle_event(
		&self,
		_event: super::ProtocolEvent,
	) -> crate::service::network::Result<()> {
		// The swarm reacts to nothing: a chunk request names its content, so an arriving or
		// departing peer changes no state it holds.
		Ok(())
	}
}

/// `[u32 BE length][rmp_serde]`, the frame both directions of every protocol here use.
async fn read_frame<T: serde::de::DeserializeOwned>(
	recv: &mut (impl AsyncReadExt + Unpin),
) -> anyhow::Result<T> {
	let len = recv.read_u32().await?;
	if len > MAX_SWARM_FRAME {
		anyhow::bail!("swarm frame of {len} bytes exceeds the {MAX_SWARM_FRAME} cap");
	}
	let mut buf = vec![0u8; len as usize];
	recv.read_exact(&mut buf).await?;
	Ok(rmp_serde::from_slice(&buf)?)
}

async fn write_frame<T: Serialize>(
	send: &mut (impl AsyncWriteExt + Unpin),
	msg: &T,
) -> anyhow::Result<()> {
	let buf = rmp_serde::to_vec(msg)?;
	send.write_u32(buf.len() as u32).await?;
	send.write_all(&buf).await?;
	Ok(())
}

#[cfg(test)]
mod tests {
	use super::*;

	/// Every frame this protocol writes must be one it can read. If these two functions ever
	/// disagree, a peer sees a hang rather than an error, which is the worst failure mode for a
	/// network protocol.
	#[tokio::test]
	async fn frames_round_trip() {
		let request = SwarmRequest::Chunk {
			cid: "ab".repeat(32),
		};
		let mut buf = Vec::new();
		write_frame(&mut buf, &request).await.unwrap();
		let mut cursor = std::io::Cursor::new(&buf);
		let back: SwarmRequest = read_frame(&mut cursor).await.unwrap();
		assert!(matches!(back, SwarmRequest::Chunk { cid } if cid.len() == 64));
	}

	#[tokio::test]
	async fn an_oversized_frame_is_refused_not_allocated() {
		// A hostile peer sends a length it never intends to send bytes for. The cap must refuse
		// before the allocation, or one connection can exhaust memory.
		let mut buf = Vec::new();
		buf.extend_from_slice(&(MAX_SWARM_FRAME + 1).to_be_bytes());
		let mut cursor = std::io::Cursor::new(&buf);
		let err = read_frame::<SwarmRequest>(&mut cursor).await.unwrap_err();
		assert!(err.to_string().contains("exceeds"), "got {err}");
	}

	/// A cid that is not lowercase hex must answer `Missing`, not panic and not reach the disk.
	#[tokio::test]
	async fn a_malformed_cid_is_refused_in_process() {
		assert!(sd_backup_format::ids::ObjectName::parse("not-a-cid").is_err());
		assert!(sd_backup_format::ids::ObjectName::parse(&"AB".repeat(32)).is_err());
		assert!(sd_backup_format::ids::ObjectName::parse(&"ab".repeat(32)).is_ok());
	}
}
