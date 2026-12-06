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
		Ok(Self { input })
	}

	async fn execute(
		self,
		_library: Arc<Library>,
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
		})
		.err()
		.expect("an empty node id must be refused");
		assert!(err.contains("node id"), "got {err}");
	}

	#[test]
	fn a_valid_input_constructs() {
		assert!(FetchAction::from_input(FetchInput {
			cid: "ab".repeat(32),
			node_id: "some-node".into(),
		})
		.is_ok());
	}
}
