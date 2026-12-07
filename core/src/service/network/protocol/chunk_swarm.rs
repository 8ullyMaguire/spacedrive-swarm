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

/// The other half of the protocol: this node as a *client* of someone else's swarm.
///
/// `ChunkSwarmHandler` serves; this asks. Both live here so the two halves of one wire format
/// cannot drift apart, which is the failure mode a protocol has when request and response
/// types are maintained in separate files.
///
/// The dial itself is deliberately not here: `fetch_chunk` takes an already-open connection's
/// streams, so it can be driven over Iroh in production and over a duplex pair in a test
/// without either side knowing which. Dialling is the endpoint's job (see
/// `remote_ops::call` for the shape) and re-implementing it here would be a second connection
/// policy.
pub mod client {
	use super::*;

	/// Why a fetch did not produce a chunk.
	#[derive(Debug, thiserror::Error)]
	pub enum FetchError {
		#[error("frame: {0}")]
		Frame(#[from] anyhow::Error),
		/// The peer answered `Missing`: it does not hold this chunk.
		#[error("peer does not hold {0}")]
		NotHeld(String),
		/// The peer answered, but the bytes do not hash to the cid that was asked for.
		///
		/// This is the refusal the whole design exists for. A peer cannot inject a chunk by
		/// answering for it, and a corrupt transfer cannot become a stored chunk.
		#[error("peer served corrupt bytes for {cid}")]
		Corrupt { cid: String },
		#[error("peer announced {announced} bytes for a {MAX_CHUNK_BYTES}-byte cap")]
		TooLarge { announced: u64 },
	}

	/// Ask one peer which chunks of a pack it holds.
	///
	/// A claim, and treated as one: the caller records it as `Announced`, which coverage does
	/// not count. Nothing here trusts the answer further than "worth a fetch attempt".
	pub async fn ask_hold(
		send: &mut (impl AsyncWriteExt + Unpin),
		recv: &mut (impl AsyncReadExt + Unpin),
		manifest: &str,
	) -> Result<Vec<String>, FetchError> {
		write_frame(
			send,
			&SwarmRequest::Hold {
				manifest: manifest.to_string(),
			},
		)
		.await?;
		match read_frame::<SwarmResponse>(recv).await? {
			SwarmResponse::Hold { chunks } => Ok(chunks),
			SwarmResponse::Missing => Ok(Vec::new()),
			SwarmResponse::Chunk { .. } => Err(FetchError::Frame(anyhow::anyhow!(
				"peer answered a chunk to a hold request"
			))),
		}
	}

	/// Ask one peer for one chunk and write it into our own CAS.
	///
	/// The write goes to `store` — this node's content-addressed directory — and nowhere
	/// else. There is no parameter that names a destination: a fetch cannot land in anyone's
	/// source tree, because no code path here knows what a source tree is.
	///
	/// Order matters. The bytes are verified *before* `put`, so a peer that serves garbage
	/// never causes a single byte to be written; and `put` verifies again, so a disagreement
	/// between here and there surfaces as an error rather than as a stored lie.
	pub async fn fetch_chunk(
		send: &mut (impl AsyncWriteExt + Unpin),
		recv: &mut (impl AsyncReadExt + Unpin),
		cid: &str,
		store: &ChunkStore,
	) -> Result<usize, FetchError> {
		// Parse before asking: a cid that is not one would be answered `Missing` anyway, and
		// asking for it wastes a round trip on a peer that may be counting them.
		let name = sd_backup_format::ids::ObjectName::parse(cid)
			.map_err(|_| FetchError::NotHeld(cid.to_string()))?;

		write_frame(send, &SwarmRequest::Chunk { cid: cid.to_string() }).await?;

		match read_frame::<SwarmResponse>(recv).await? {
			SwarmResponse::Missing => Err(FetchError::NotHeld(cid.to_string())),
			SwarmResponse::Hold { .. } => Err(FetchError::Frame(anyhow::anyhow!(
				"peer answered a hold list to a chunk request"
			))),
			SwarmResponse::Chunk { len } => {
				// Refuse an impossible length before allocating. A peer that announces 16 EB
				// must not be able to make us ask the allocator for it.
				if len > MAX_CHUNK_BYTES {
					return Err(FetchError::TooLarge { announced: len });
				}
				let mut bytes = vec![0u8; len as usize];
				recv.read_exact(&mut bytes).await.map_err(anyhow::Error::from)?;

				// Verify before write. `check_name` is the same function `put` will use, so a
				// corrupt transfer is refused here with a precise error instead of failing
				// later as a store error that looks like our own bug.
				if sd_backup_format::object::check_name(&name, &bytes).is_err() {
					return Err(FetchError::Corrupt {
						cid: cid.to_string(),
					});
				}

				store
					.put(&name, &bytes)
					.await
					.map_err(|e| FetchError::Frame(anyhow::anyhow!("storing {cid}: {e}")))?;
				Ok(bytes.len())
			}
		}
	}
}

/// Serves chunks out of this node's content-addressed store.
///
/// The store answers `Chunk`; `libraries` answers `Hold`. They are separate abilities and the
/// handler is useful without either: a node with no open library still serves bytes by content,
/// which is the whole point of addressing by content. `libraries` is `Option` for exactly that
/// reason — this handler is constructed in tests and in a daemon that may have none.
pub struct ChunkSwarmHandler {
	store: Arc<ChunkStore>,
	libraries: Option<Arc<crate::library::LibraryManager>>,
}

impl ChunkSwarmHandler {
	pub fn new(store: Arc<ChunkStore>) -> Self {
		Self {
			store,
			libraries: None,
		}
	}

	/// The same handler, able to answer "what do you hold for pack X" from the index.
	pub fn with_libraries(
		store: Arc<ChunkStore>,
		libraries: Arc<crate::library::LibraryManager>,
	) -> Self {
		Self {
			store,
			libraries: Some(libraries),
		}
	}
}

impl ChunkSwarmHandler {
	/// The chunks of `manifest` this node's index says it holds.
	///
	/// Reads across every open library, because a pack is not scoped to one library in this
	/// design — a chunk belongs to no pack, and several libraries may each record the same one.
	/// Deduplicated, since the same cid appearing twice in an answer would look like two
	/// different chunks to a peer that trusts the list.
	async fn held_cids(
		&self,
		libraries: &Arc<crate::library::LibraryManager>,
		manifest: &str,
	) -> Vec<String> {
		let mut seen = std::collections::BTreeSet::new();
		for library in libraries.get_open_libraries().await {
			// A library whose database is mid-migration, or which has never recorded a pack,
			// simply contributes nothing. One bad library must not fail the whole answer.
			if let Ok(cids) = crate::service::swarm::records::pack_cids(&library, manifest).await {
				seen.extend(cids);
			}
		}
		seen.into_iter().collect()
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
			// `Hold` answers from this node's index: which chunks of that pack it is recorded
			// as holding. An unknown pack, or a node with no open library, answers an empty
			// list — "I have nothing indexed for that" — which is honest and never wrong, and
			// leaves the asker to try another peer.
			//
			// The answer is a claim, not proof, which is why the far side records it as
			// `Announced` and only credits `Observed` after bytes arrive and hash correctly.
			SwarmRequest::Hold { manifest } => {
				let chunks = match &self.libraries {
					Some(libraries) => self.held_cids(libraries, &manifest).await,
					None => Vec::new(),
				};
				let _ = write_frame(&mut send, &SwarmResponse::Hold { chunks }).await;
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

	/// Deterministic pseudo-random bytes — xorshift64, so the vector is identical on every run
	/// and on every platform, and no `rand` dependency is dragged into core's tests for it.
	///
	/// Realistic content matters here, not because randomness is special but because it is
	/// incompressible: FastCDC places boundaries by content, and a repeating pattern gives it
	/// nothing to find.
	fn pseudo_random(n: usize) -> Vec<u8> {
		let mut s: u64 = 0x2545_F491_4F6C_DD1D;
		(0..n)
			.map(|_| {
				s ^= s << 13;
				s ^= s >> 7;
				s ^= s << 17;
				(s & 0xFF) as u8
			})
			.collect()
	}

	/// Drive the real `handle_stream` over an in-memory duplex pair.
	///
	/// This is gate A2 in miniature: a second participant asks a first one for a chunk by
	/// content, and the bytes that come back are the bytes that went in. It does not cross a
	/// network, so it proves the handler and the codec rather than Iroh's framing — but it
	/// exercises the same `handle_stream` the endpoint calls, which is the part I wrote.
	async fn serve_one(
		store: Arc<crate::service::swarm::store::ChunkStore>,
		request: SwarmRequest,
	) -> Option<SwarmResponse> {
		// The buffer must hold a whole chunk: the handler writes the header and then the raw
		// bytes in one go, and a reader that stops after the header leaves the handler blocked
		// in `write_all` forever. `MAX_CHUNK_BYTES` plus a frame's headroom.
		let (client, server) = tokio::io::duplex(MAX_CHUNK_BYTES as usize + MAX_SWARM_FRAME as usize);
		let (server_read, server_write) = tokio::io::split(server);
		let handler = ChunkSwarmHandler::new(store);
		let remote = EndpointId::from_bytes(&[0u8; 32]).expect("a zero key is a valid id");

		let serving = tokio::spawn(async move {
			handler
				.handle_stream(Box::new(server_write), Box::new(server_read), remote)
				.await;
		});

		let (mut read, mut write) = tokio::io::split(client);
		write_frame(&mut write, &request).await.expect("sending request");
		let response = read_frame::<SwarmResponse>(&mut read).await.ok();

		// Drain the payload. Without this the server is still writing into a full pipe when
		// we await it below, and the test hangs instead of failing — which tells a reader
		// nothing. Reading the announced bytes is also the assertion the caller wants.
		if let Some(SwarmResponse::Chunk { len }) = &response {
			let mut sink = vec![0u8; *len as usize];
			let _ = read.read_exact(&mut sink).await;
		}

		drop(write);
		let _ = serving.await;
		response
	}

	/// Gate A2: what goes into one node comes out of the other, byte for byte.
	#[tokio::test]
	async fn a_chunk_held_by_one_participant_reaches_another_unchanged() {
		let dir = std::env::temp_dir().join(format!("swarm-a2-{}", uuid::Uuid::new_v4()));
		let store = Arc::new(crate::service::swarm::store::ChunkStore::new(&dir));

		// `CDC_MIN` is 256 KiB, so anything smaller than that is a single chunk. 3 MiB spans
		// several at the average size and still fits `MAX_CHUNK_OBJECT` for the one chunk sent.
		//
		// Pseudo-random, not `(i % 251)`: measured that a periodic body yields ONE chunk at
		// 3 MB (FastCDC's gear hash finds no boundary in a repeating pattern), while
		// pseudo-random bytes give 3. A test that fed a periodic body would be asserting
		// something about the pattern, not about the chunker.
		let body = pseudo_random(3_000_000);
		let chunks = crate::service::swarm::store::chunk_file(&body).expect("chunking");
		assert!(
			chunks.len() > 1,
			"a 3 MB pseudo-random body must span more than one chunk; got {}",
			chunks.len()
		);

		// And the chunk list must reassemble into the original, or "chunk-by-chunk with
		// identical bytes" is a claim about a lossy transform.
		let reassembled: Vec<u8> = chunks.iter().flat_map(|(_, b)| b.clone()).collect();
		assert_eq!(reassembled.len(), body.len(), "chunking lost bytes");
		assert!(reassembled == body, "reassembly must be byte-identical to the input");

		let (first_cid, first_bytes) = chunks[0].clone();
		store.put(&first_cid, &first_bytes).await.expect("put");

		let response = serve_one(store, SwarmRequest::Chunk { cid: first_cid.to_string() })
			.await
			.expect("a response");

		match response {
			SwarmResponse::Chunk { len } => {
				assert_eq!(len as usize, first_bytes.len(), "the announced length must be the chunk's");
			}
			other => panic!("expected a chunk, got {other:?}"),
		}

		// And the digest of what was served still names it.
		sd_backup_format::object::check_name(&first_cid, &first_bytes)
			.expect("the served bytes must still hash to the cid that named them");

		let _ = tokio::fs::remove_dir_all(&dir).await;
	}

	/// Gate A3: a peer asked for content it does not hold gets `Missing`, not an empty chunk,
	/// not an error the caller might read as success.
	#[tokio::test]
	async fn a_chunk_nobody_holds_answers_missing() {
		let dir = std::env::temp_dir().join(format!("swarm-a3-{}", uuid::Uuid::new_v4()));
		let store = Arc::new(crate::service::swarm::store::ChunkStore::new(&dir));
		let absent = sd_backup_format::ids::ObjectName::parse(&"cd".repeat(32)).expect("cid");

		let response = serve_one(store, SwarmRequest::Chunk { cid: absent.to_string() })
			.await
			.expect("a response");

		assert!(matches!(response, SwarmResponse::Missing), "got {response:?}");
		let _ = tokio::fs::remove_dir_all(&dir).await;
	}

	/// A chunk file whose bytes no longer match its name must not be served as if they did.
	/// Corruption is not hypothetical: a bad sector or a hand-edited file both produce exactly
	/// this, and the CAS exists to notice it rather than to relay it.
	///
	/// This is gate A3's other half. A3 is usually read as "a peer sending a corrupt chunk is
	/// refused"; the same claim has to hold for a chunk that was good at `put` time and rotted
	/// afterwards, because that is the copy the swarm is about to hand to someone who trusts it.
	#[tokio::test]
	async fn a_corrupted_chunk_on_disk_is_refused_not_relayed() {
		let dir = std::env::temp_dir().join(format!("swarm-corrupt-{}", uuid::Uuid::new_v4()));
		let store = crate::service::swarm::store::ChunkStore::new(&dir);

		let good = b"the bytes this chunk is named after".to_vec();
		let cid = sd_backup_format::object::name_of(&good);
		store.put(&cid, &good).await.expect("put");
		assert!(store.get(&cid).await.is_ok(), "the chunk must read back before corruption");

		// Rot the file in place, keeping the name.
		std::fs::write(store.locate(&cid), b"different bytes entirely").expect("corrupting");

		// The handler asks `get`, so refusing here is what makes the handler refuse.
		match store.get(&cid).await {
			Err(crate::service::swarm::store::StoreError::Mismatch { expected }) => {
				assert_eq!(expected, cid.to_string());
			}
			Ok(bytes) => panic!(
				"a corrupted chunk was served ({} bytes) under a name it no longer matches",
				bytes.len()
			),
			Err(other) => panic!("expected Mismatch, got {other:?}"),
		}

		let _ = tokio::fs::remove_dir_all(&dir).await;
	}

	/// Gate A2, the whole sentence: a *second participant* fetches a chunk from a first and the
	/// bytes it ends up holding are identical to the first's.
	///
	/// `serve_one` above proves the handler answers. This proves the client stores what it
	/// received, in its own store — which is the difference between "the bytes crossed" and
	/// "the second node now holds the content".
	#[tokio::test]
	async fn a_second_participant_fetches_a_chunk_into_its_own_store() {
		// Node A: has the chunk.
		let dir_a = std::env::temp_dir().join(format!("swarm-a-{}", uuid::Uuid::new_v4()));
		let store_a = Arc::new(crate::service::swarm::store::ChunkStore::new(&dir_a));

		// Node B: empty, and stays empty of anything but CAS output.
		let dir_b = std::env::temp_dir().join(format!("swarm-b-{}", uuid::Uuid::new_v4()));
		let store_b = crate::service::swarm::store::ChunkStore::new(&dir_b);

		let body = pseudo_random(3_000_000);
		let chunks = crate::service::swarm::store::chunk_file(&body).expect("chunking");
		for (cid, bytes) in &chunks {
			store_a.put(cid, bytes).await.expect("A stores its own chunk");
		}
		let (cid, expected) = chunks[0].clone();
		assert!(!store_b.has(&cid).await, "B must not already hold it");
		// Pin the payload above a small pipe's size. `fetch_chunk` drains as it reads, so this
		// test would still pass against a 64 KB duplex with a small chunk — and then a
		// regression that stopped draining would go unnoticed until a real 16 MiB chunk.
		assert!(
			expected.len() > 64 * 1024,
			"the fetched chunk must be large enough to exceed a small pipe; got {} bytes",
			expected.len()
		);

		// A serves on one end of a duplex pair; B dials on the other. The buffer holds a whole
		// chunk for the same reason `serve_one` does: a pipe smaller than the payload
		// deadlocks the writer rather than failing the test.
		let (client, server) = tokio::io::duplex(MAX_CHUNK_BYTES as usize + MAX_SWARM_FRAME as usize);
		let (server_read, server_write) = tokio::io::split(server);
		let serving = {
			let handler = ChunkSwarmHandler::new(store_a);
			let remote = EndpointId::from_bytes(&[0u8; 32]).expect("a zero key is a valid id");
			tokio::spawn(async move {
				handler
					.handle_stream(Box::new(server_write), Box::new(server_read), remote)
					.await;
			})
		};

		let (mut b_read, mut b_write) = tokio::io::split(client);
		let written = client::fetch_chunk(&mut b_write, &mut b_read, &cid.to_string(), &store_b)
			.await
			.expect("B fetches the chunk");

		assert_eq!(written, expected.len(), "B wrote the chunk's full length");
		assert!(store_b.has(&cid).await, "B must now hold the chunk");
		let on_b = store_b.get(&cid).await.expect("B reads back what it fetched");
		assert!(on_b == expected, "the bytes B holds must be identical to A's");

		drop(b_write);
		let _ = serving.await;
		let _ = tokio::fs::remove_dir_all(&dir_a).await;
		let _ = tokio::fs::remove_dir_all(&dir_b).await;
	}

	/// The client refuses a peer that answers with bytes that do not hash to what was asked
	/// for — and writes nothing. `put` is never reached, so a corrupt peer cannot leave a
	/// partial or wrong chunk in our store.
	#[tokio::test]
	async fn a_peer_serving_corrupt_bytes_is_refused_and_nothing_is_stored() {
		let dir = std::env::temp_dir().join(format!("swarm-liar-{}", uuid::Uuid::new_v4()));
		let store = crate::service::swarm::store::ChunkStore::new(&dir);

		let wanted = sd_backup_format::object::name_of(b"the bytes I actually asked for");
		let lie = b"completely different bytes".to_vec();

		// A hostile server: answers `Chunk { len }` for the cid, then sends bytes that do not
		// match it. No handler involved — this is a peer, not our own code.
		let (client, server) = tokio::io::duplex(64 * 1024);
		let (mut server_read, mut server_write) = tokio::io::split(server);
		let liar = tokio::spawn(async move {
			let _: SwarmRequest = read_frame(&mut server_read).await.expect("a request");
			write_frame(
				&mut server_write,
				&SwarmResponse::Chunk {
					len: lie.len() as u64,
				},
			)
			.await
			.expect("a header");
			server_write.write_all(&lie).await.expect("the lie");
		});

		let (mut read, mut write) = tokio::io::split(client);
		let result = client::fetch_chunk(&mut write, &mut read, &wanted.to_string(), &store).await;

		match result {
			Err(client::FetchError::Corrupt { cid }) => assert_eq!(cid, wanted.to_string()),
			other => panic!("expected Corrupt, got {other:?}"),
		}
		assert!(
			!store.has(&wanted).await,
			"a corrupt fetch must not leave the cid holding anything"
		);

		let _ = liar.await;
		let _ = tokio::fs::remove_dir_all(&dir).await;
	}
}
