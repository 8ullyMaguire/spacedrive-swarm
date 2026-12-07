//! `archive.holders` — ask a peer which chunks of a pack it holds.
//!
//! The counterpart to the `Hold` request. Before this, a fetcher had to be *told* a node id,
//! which meant the only way to fetch was out of band ("the other machine's id is on screen").
//! A swarm whose members cannot be asked what they have is a directory of strangers.
//!
//! The answer is a **claim**. It is recorded as `Announced`, which coverage deliberately does
//! not count: a peer that says it holds everything costs one round trip and earns nothing until
//! it serves bytes that hash correctly. Fetching is what turns a claim into `Observed`.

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
pub struct HoldersInput {
	/// The pack to ask about.
	pub manifest: String,
	/// The peer to ask, as Iroh spells its node id.
	pub node_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct HoldersOutput {
	pub manifest: String,
	pub node_id: String,
	/// The chunk cids the peer claims to hold for this pack, sorted.
	pub chunks: Vec<String>,
}

pub struct HoldersAction {
	input: HoldersInput,
}

impl LibraryAction for HoldersAction {
	type Input = HoldersInput;
	type Output = HoldersOutput;

	fn from_input(input: Self::Input) -> Result<Self, String> {
		if input.manifest.trim().is_empty() {
			return Err("a manifest is required".into());
		}
		if input.node_id.trim().is_empty() {
			return Err("a peer node id is required".into());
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

		let connection = endpoint
			.connect(iroh::EndpointAddr::new(node_id), SWARM_ALPN)
			.await
			.map_err(|e| ActionError::Internal(format!("connect to peer: {e}")))?;
		let (mut send, mut recv) = connection
			.open_bi()
			.await
			.map_err(|e| ActionError::Internal(format!("open stream: {e}")))?;

		let chunks = client::ask_hold(&mut send, &mut recv, &self.input.manifest)
			.await
			.map_err(|e| ActionError::Internal(e.to_string()))?;
		let _ = send.finish();

		// Learn the pack's shape, if this node does not already know it.
		//
		// A node that fetched a chunk knows one chunk; a node that ingested the file knows the
		// whole pack. Coverage asks "how much of this pack is safe", which needs the total, so
		// the answer has to come from a peer that has it. Deliberately only when we have no
		// record: a peer that could shorten a pack we already know would be able to inflate our
		// coverage by shrinking the denominator, which is the same class of lie as counting only
		// held chunks. The list is peer-supplied and worth exactly as much as the peer; the
		// bytes are not, because those are hash-verified on arrival.
		if !chunks.is_empty() {
			let known = swarm::records::pack_cids(&library, &self.input.manifest)
				.await
				.map_err(ActionError::Internal)?;
			if known.is_empty() {
				swarm::records::record_pack_chunks(&library, &self.input.manifest, &chunks)
					.await
					.map_err(ActionError::Internal)?;
			}
		}

		// Record the claim for every chunk the peer named, as `Announced`. This is what makes
		// discovery worth doing twice: the next fetch for this pack knows who to ask, and
		// coverage still will not count any of it until bytes arrive.
		for cid in &chunks {
			swarm::records::record_announced_holder(
				&library,
				&self.input.manifest,
				cid,
				&self.input.node_id,
			)
			.await
			.map_err(ActionError::Internal)?;
		}

		Ok(HoldersOutput {
			manifest: self.input.manifest,
			node_id: self.input.node_id,
			chunks,
		})
	}

	fn action_kind(&self) -> &'static str {
		"archive.holders"
	}
}

crate::register_library_action!(HoldersAction, "archive.holders");

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn a_blank_manifest_is_refused() {
		let err = HoldersAction::from_input(HoldersInput {
			manifest: " ".into(),
			node_id: "abc".into(),
		})
		.err()
		.expect("a blank manifest must be refused");
		assert!(err.contains("manifest"), "got {err}");
	}

	#[test]
	fn a_blank_node_id_is_refused() {
		let err = HoldersAction::from_input(HoldersInput {
			manifest: "pack".into(),
			node_id: "  ".into(),
		})
		.err()
		.expect("a blank node id must be refused");
		assert!(err.contains("node id"), "got {err}");
	}
}
