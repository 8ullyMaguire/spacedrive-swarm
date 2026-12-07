//! `archive.pack` — record which chunks a pack is supposed to contain.
//!
//! Coverage needs two facts from different places: how many chunks *should* exist (this action
//! writes that) and who holds each one (`chunk_locations`, written by fetches and holds). The
//! first cannot be derived from the second — that was the bug where a pack 90 % gone reported
//! 100 % — so it has to be recorded when the pack is produced.
//!
//! Recording is the publish step: a producer knows its chunk list because it just chunked the
//! file, and this is where that knowledge enters the swarm's index. It is idempotent, so a
//! re-publish of the same pack updates ordinals instead of doubling the denominator.

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use specta::Type;

use crate::{
	context::CoreContext,
	infra::action::{error::ActionError, LibraryAction},
	library::Library,
	service::swarm,
};

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct PackInput {
	/// The pack's manifest id.
	pub manifest: String,
	/// The chunk cids the pack contains, in pack order. Every entry must be a 64-hex
	/// `ObjectName`; one bad entry refuses the whole list rather than recording a partial pack.
	pub cids: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct PackOutput {
	pub manifest: String,
	/// How many chunks the pack now records. Equal to `cids.len()` or the action failed.
	pub chunks: u64,
}

pub struct PackAction {
	input: PackInput,
}

impl LibraryAction for PackAction {
	type Input = PackInput;
	type Output = PackOutput;

	fn from_input(input: Self::Input) -> Result<Self, String> {
		if input.manifest.trim().is_empty() {
			return Err("a manifest is required".into());
		}
		// An empty list is refused here rather than at the table: `record_pack_chunks` also
		// refuses it, but saying so before the round trip gives a caller a clear reason.
		if input.cids.is_empty() {
			return Err("a pack must contain at least one chunk".into());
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

		let recorded = swarm::records::record_pack_chunks(
			&library,
			&self.input.manifest,
			&self.input.cids,
		)
		.await
		.map_err(ActionError::InvalidInput)?;

		Ok(PackOutput {
			manifest: self.input.manifest,
			chunks: recorded as u64,
		})
	}

	fn action_kind(&self) -> &'static str {
		"archive.pack"
	}
}

crate::register_library_action!(PackAction, "archive.pack");

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn an_empty_pack_is_refused() {
		let err = PackAction::from_input(PackInput {
			manifest: "m".into(),
			cids: Vec::new(),
		})
		.err()
		.expect("an empty pack must be refused");
		assert!(err.contains("at least one chunk"), "got {err}");
	}

	#[test]
	fn a_blank_manifest_is_refused() {
		let err = PackAction::from_input(PackInput {
			manifest: "  ".into(),
			cids: vec!["ab".repeat(32)],
		})
		.err()
		.expect("a blank manifest must be refused");
		assert!(err.contains("manifest"), "got {err}");
	}

	#[test]
	fn a_valid_pack_constructs() {
		assert!(PackAction::from_input(PackInput {
			manifest: "pack-1".into(),
			cids: vec!["ab".repeat(32)],
		})
		.is_ok());
	}
}
