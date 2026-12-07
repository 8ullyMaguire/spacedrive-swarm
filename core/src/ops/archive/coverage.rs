//! `archive.coverage` — how safe is this pack, and who holds what.
//!
//! A `LibraryAction` rather than a `CoreAction`, because coverage reads the per-library
//! database where chunks and their holders are recorded; the action layer validates the
//! library and hands it over.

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
pub struct CoverageInput {
	/// The pack's manifest id, as recorded in `chunk_locations.manifest`.
	pub manifest: String,
	/// A chunk with fewer than this many `Observed` holders is not safe.
	pub min_replicas: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct CoverageOutput {
	pub coverage: swarm::coverage::Coverage,
}

pub struct CoverageAction {
	input: CoverageInput,
}

impl LibraryAction for CoverageAction {
	type Input = CoverageInput;
	type Output = CoverageOutput;

	fn from_input(input: Self::Input) -> Result<Self, String> {
		if input.manifest.trim().is_empty() {
			return Err("a manifest cid is required".into());
		}
		// A policy of zero would report every pack safe while holding nothing, so it is
		// refused rather than accepted as a convenient default.
		if input.min_replicas == 0 {
			return Err("min_replicas must be at least 1".into());
		}
		Ok(Self { input })
	}

	async fn execute(
		self,
		library: Arc<Library>,
		context: Arc<CoreContext>,
	) -> Result<Self::Output, ActionError> {
		// `swarm.enabled = false` must refuse here, not start and then behave oddly.
		swarm::refuse_unless_enabled(&context)
			.await
			.map_err(ActionError::InvalidInput)?;
		// `holders_for` returns only chunks somebody is believed to hold, so it cannot supply
		// the denominator: doing that once made a pack of ten chunks with one holder report
		// COMPLETE while nine tenths of it was gone from the network (see
		// `coverage::coverage_of_pack`). The pack must say how many chunks exist.
		//
		// TODO(evidence): the pack's chunk list has no reader yet — `chunks` and
		// `chunk_locations` have writers pending, and nothing in the fork records a manifest's
		// chunk set. Until that exists this action cannot answer honestly, and answering with
		// the holder-only composition would be the exact bug above. It therefore refuses
		// rather than reporting a number it cannot support.
		let _ = &library;
		let _ = &self.input;
		Err(ActionError::Internal(
			"coverage needs the pack's chunk list, which nothing records yet (see \
			 ARCHIVENET-FORK-PLAN.md, 'Open: coverage cannot be computed honestly')"
				.into(),
		))
	}

	fn action_kind(&self) -> &'static str {
		"archive.coverage"
	}
}

crate::register_library_action!(CoverageAction, "archive.coverage");

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn an_empty_manifest_is_refused_at_the_input() {
		let err = CoverageAction::from_input(CoverageInput {
			manifest: "   ".into(),
			min_replicas: 2,
		})
		.err()
		.expect("a blank manifest must be refused");
		assert!(err.contains("manifest"), "got {err}");
	}

	#[test]
	fn a_zero_policy_is_refused() {
		let err = CoverageAction::from_input(CoverageInput {
			manifest: "m".into(),
			min_replicas: 0,
		})
		.err()
		.expect("min_replicas 0 must be refused");
		assert!(err.contains("min_replicas"), "got {err}");
	}

	#[test]
	fn a_valid_input_constructs() {
		assert!(CoverageAction::from_input(CoverageInput {
			manifest: "m".into(),
			min_replicas: 2,
		})
		.is_ok());
	}
}
