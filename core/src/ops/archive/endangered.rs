//! `archive.endangered` — the chunks a sweep must fix, not a percentage.
//!
//! Coverage answers "how much of this pack is safe"; this answers "which chunks are one
//! failure from gone". The two are different questions and a pack can look healthy while
//! carrying hundreds of single-holder chunks, which is why the design kept `is_endangered`
//! separate from `coverage`.
//!
//! The floor comes from config (`swarm.endangered_floor`) unless the caller overrides it, so
//! an operator sets policy once. `endangered_floor` had no reader before this; a config knob
//! nothing consults is a knob that lies.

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
pub struct EndangeredInput {
	pub manifest: String,
	/// Override the configured floor. `None` uses `swarm.endangered_floor`.
	pub floor: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct EndangeredChunk {
	pub cid: String,
	pub observed_holders: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct EndangeredOutput {
	pub manifest: String,
	/// The floor this answer was computed at, so a reader never has to guess the policy.
	pub floor: u32,
	pub total_chunks: u64,
	/// The specific chunks below the floor, in pack order.
	pub endangered: Vec<EndangeredChunk>,
}

pub struct EndangeredAction {
	input: EndangeredInput,
}

impl LibraryAction for EndangeredAction {
	type Input = EndangeredInput;
	type Output = EndangeredOutput;

	fn from_input(input: Self::Input) -> Result<Self, String> {
		if input.manifest.trim().is_empty() {
			return Err("a manifest is required".into());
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

		let floor = match self.input.floor {
			Some(f) => f,
			None => swarm::endangered_floor(&context).await,
		};
		// A floor of zero would report nothing as endangered, which is the answer of a node
		// that holds nothing and wants to keep quiet — valid, but never a default, so it has
		// to be asked for explicitly.
		if floor == 0 {
			return Err(ActionError::InvalidInput(
				"an endangered floor of 0 means 'nothing is endangered'; pass a floor of 1 or more"
					.into(),
			));
		}

		let counts = swarm::records::held_counts_for_pack(&library, &self.input.manifest)
			.await
			.map_err(ActionError::Internal)?;
		if counts.is_empty() {
			return Err(ActionError::InvalidInput(format!(
				"pack {} has no recorded chunk list; nothing can be said about its endangerment",
				self.input.manifest
			)));
		}

		let endangered: Vec<EndangeredChunk> = counts
			.iter()
			.filter(|(_, holders)| swarm::coverage::is_endangered(*holders, floor))
			.map(|(cid, holders)| EndangeredChunk {
				cid: cid.clone(),
				observed_holders: *holders as u32,
			})
			.collect();

		Ok(EndangeredOutput {
			manifest: self.input.manifest,
			floor,
			total_chunks: counts.len() as u64,
			endangered,
		})
	}

	fn action_kind(&self) -> &'static str {
		"archive.endangered"
	}
}

crate::register_library_action!(EndangeredAction, "archive.endangered");

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn a_blank_manifest_is_refused() {
		let err = EndangeredAction::from_input(EndangeredInput {
			manifest: " ".into(),
			floor: None,
		})
		.err()
		.expect("a blank manifest must be refused");
		assert!(err.contains("manifest"), "got {err}");
	}

	#[test]
	fn a_valid_input_constructs() {
		assert!(EndangeredAction::from_input(EndangeredInput {
			manifest: "pack-1".into(),
			floor: Some(2),
		})
		.is_ok());
	}
}
