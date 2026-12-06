//! `archive.*`: the swarm, as actions.
//!
//! These are registered with `register_core_action!`, so the CLI, the Tauri app (through the
//! specta-generated TypeScript), the GPUI app and extensions all reach the swarm the same
//! way and none of them grows a second code path. That is the whole of what "default plugin"
//! means here — the swarm is a first-class action, not a private module with a CLI bolted on.
//!
//! Every action calls [`crate::service::swarm::refuse_unless_enabled`] first: `swarm.enabled =
//! false` must produce one clear refusal, not a feature that half works.

pub mod coverage;

pub use coverage::{CoverageAction, CoverageInput, CoverageOutput};