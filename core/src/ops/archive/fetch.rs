//! `archive.fetch` — pull one chunk from a peer into this node's CAS.
//!
//! The destination is not an input. A fetch writes into the shared content-addressed store
//! under the data dir, and there is no parameter that could point it anywhere else — a file
//! manager that silently writes to a user's source tree on a fetch is the one unforgivable
//! bug for this product, so the operation has no way to express it.

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use specta::Type;

use crate::{
	context::CoreContext,
	infra::action::{error::ActionError, LibraryAction},
	library::Library,
	service::{
		network::{core::SWARM_ALPN, protocol::chunk_swarm::client},
		swarm,
	},
};

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct FetchInput {
	/// The chunk to fetch, as lowercase hex `ObjectName`.
	pub cid: String,
	/// The peer's node id, as Iroh spells it.
	pub node_id: String,
	/// The pack this chunk is being fetched for.
	///
	/// Required, not optional, for two reasons. A successful fetch is *evidence* — the peer
	/// produced bytes that hash to the cid — and evidence is recorded against a manifest, so
	/// there is nowhere to put it without one. It also cannot be derived: one chunk may belong
	/// to many packs, so the caller is the only party that knows which pack this transfer is
	/// serving.
	pub manifest: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct FetchOutput {
	pub cid: String,
	/// Bytes written into the CAS. Equal to the chunk's length, or the fetch failed.
	pub bytes: u64,
}

pub struct FetchAction {
	input: FetchInput,
}

impl LibraryAction for FetchAction {
	type Input = FetchInput;
	type Output = FetchOutput;

	fn from_input(input: Self::Input) -> Result<Self, String> {
		// Parse the cid here rather than in `execute`, so a typo is refused as bad input
		// instead of being sent to a peer that will answer `Missing` and make it look like the
		// peer's fault.
		sd_backup_format::ids::ObjectName::parse(&input.cid)
			.map_err(|_| format!("`{}` is not a chunk cid", input.cid))?;
		if input.node_id.trim().is_empty() {
			return Err("a peer node id is required".into());
		}
		if input.manifest.trim().is_empty() {
			return Err("a manifest is required: a fetch records who served the chunk, and \
			            evidence is recorded against a pack"
				.into());
		}
		Ok(Self { input })
	}

	async fn execute(
		self,
		library: Arc<Library>,
		context: Arc<CoreContext>,
	) -> Result<Self::Output, ActionError> {
		swarm::refuse_unless_enabled(&context)
			.await
			.map_err(ActionError::InvalidInput)?;

		let networking = context
			.get_networking()
			.await
			.ok_or_else(|| ActionError::InvalidInput("networking is not enabled".into()))?;
		let endpoint = networking
			.endpoint()
			.ok_or_else(|| ActionError::InvalidInput("networking endpoint is unavailable".into()))?
			.clone();

		let node_id: iroh::EndpointId = self
			.input
			.node_id
			.parse()
			.map_err(|_| ActionError::InvalidInput(format!("`{}` is not a node id", self.input.node_id)))?;

		// The connection policy — relay, timeout, direct addresses — belongs to the endpoint.
		// This action dials the swarm ALPN and nothing more.
		let connection = endpoint
			.connect(iroh::EndpointAddr::new(node_id), SWARM_ALPN)
			.await
			.map_err(|e| ActionError::Internal(format!("connect to peer: {e}")))?;
		let (mut send, mut recv) = connection
			.open_bi()
			.await
			.map_err(|e| ActionError::Internal(format!("open stream: {e}")))?;

		let store = swarm::store_for(&context);

		let written = client::fetch_chunk(&mut send, &mut recv, &self.input.cid, &store)
			.await
			.map_err(|e| match e {
				// A peer that does not hold the chunk is a normal answer, not a server fault.
				client::FetchError::NotHeld(_) => ActionError::InvalidInput(e.to_string()),
				// Corrupt bytes are a refused write, and worth surfacing as such.
				client::FetchError::Corrupt { .. } => ActionError::InvalidInput(e.to_string()),
				other => ActionError::Internal(other.to_string()),
			})?;

		let _ = send.finish();

		// Record what this node now holds. Separate from crediting the peer: this row is about
		// us, that one is about them, and a node can hold a chunk it fetched from nobody
		// (an ingest) or credit a peer for a chunk it already had.
		let store = swarm::store_for(&context);
		let name = sd_backup_format::ids::ObjectName::parse(&self.input.cid)
			.map_err(|_| ActionError::InvalidInput("bad cid".into()))?;
		swarm::records::record_held_chunk(
			&library,
			&self.input.cid,
			written as u64,
			&store.locate(&name).to_string_lossy(),
		)
		.await
		.map_err(ActionError::Internal)?;

		// Credit the peer, now that the bytes have been verified against the cid.
		//
		// This is the strongest evidence the system has, and worth stating precisely: the peer
		// produced bytes whose BLAKE3 equals the name asked for, and `fetch_chunk` checked
		// that *before* writing. A peer cannot earn a location row by claiming a chunk — only
		// by serving one — so crediting a fetch cannot inflate coverage.
		//
		// The holder recorded is the Iroh node id the connection was authenticated under, not a
		// Spacedrive device uuid. The node id exists and is unforgeable without pairing; keying
		// this on the uuid meant a successful fetch from an unpaired peer recorded nothing at
		// all, which is how the first live evidence write vanished (2026-12-07).
		swarm::records::record_observed_holder(
			&library,
			&self.input.manifest,
			&self.input.cid,
			&self.input.node_id,
		)
		.await
		.map_err(ActionError::Internal)?;

		Ok(FetchOutput {
			cid: self.input.cid,
			bytes: written as u64,
		})
	}

	fn action_kind(&self) -> &'static str {
		"archive.fetch"
	}
}

crate::register_library_action!(FetchAction, "archive.fetch");

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn a_malformed_cid_is_refused_before_any_dial() {
		let err = FetchAction::from_input(FetchInput {
			cid: "not-a-cid".into(),
			node_id: "abc".into(),
			manifest: "pack-1".into(),
		})
		.err()
		.expect("a bad cid must be refused");
		assert!(err.contains("not a chunk cid"), "got {err}");
	}

	#[test]
	fn an_empty_node_id_is_refused() {
		let err = FetchAction::from_input(FetchInput {
			cid: "ab".repeat(32),
			node_id: "  ".into(),
			manifest: "pack-1".into(),
		})
		.err()
		.expect("an empty node id must be refused");
		assert!(err.contains("node id"), "got {err}");
	}

	#[test]
	fn a_missing_manifest_is_refused() {
		// Not cosmetic: without a manifest a verified fetch has no pack to record evidence
		// against, so the transfer would silently fail to move any coverage number.
		let err = FetchAction::from_input(FetchInput {
			cid: "ab".repeat(32),
			node_id: "some-node".into(),
			manifest: "   ".into(),
		})
		.err()
		.expect("a blank manifest must be refused");
		assert!(err.contains("manifest"), "got {err}");
	}

	#[test]
	fn a_valid_input_constructs() {
		assert!(FetchAction::from_input(FetchInput {
			cid: "ab".repeat(32),
			node_id: "some-node".into(),
			manifest: "pack-1".into(),
		})
		.is_ok());
	}
}
