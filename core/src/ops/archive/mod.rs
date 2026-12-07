//! `archive.*`: the swarm, as actions.
//!
//! These are registered with `register_library_action!`, so the CLI, the Tauri app (through the
//! specta-generated TypeScript), the GPUI app and extensions all reach the swarm the same
//! way and none of them grows a second code path. That is the whole of what "default plugin"
//! means here — the swarm is a first-class action, not a private module with a CLI bolted on.
//!
//! `LibraryAction`, not `CoreAction`: coverage reads the per-library database, and
//! `register_core_action!` binds the type to `CoreAction` and stamps the operation as `Core`
//! scope, so a library action registered with it does not compile. The macro name is not
//! interchangeable and the compiler is the only thing that says so.
//!
//! Every action calls [`crate::service::swarm::refuse_unless_enabled`] first: `swarm.enabled =
//! false` must produce one clear refusal, not a feature that half works.
//!
//! ## The name `archive`, and the crate that already had it
//!
//! `crates/archive` (`sd-archive`) is upstream Spacedrive's, and it is a different capability:
//! adapter ingest for mail, notes, bookmarks and calendars into per-source SQLite FTS5 stores.
//! It has no chunk layer — its only `blake3` use is change detection on adapter scripts.
//! Spacedrive routes it through `ops/sources` and `ops/adapters`, so there is no collision in
//! the ops tree; the collision is only that both a crate and this module answer to "archive".
//!
//! This module keeps the name because `archive.coverage` is the product-facing action id and
//! ArchiveNet's vocabulary, and renaming a shipped action id to spare a reader one lookup is a
//! worse trade. A reader looking for adapter ingest wants `crates/archive`; a reader looking
//! for chunk coverage wants here. Written down so the next session does not spend the hour I
//! just spent.

pub mod add;
pub mod coverage;
pub mod endangered;
pub mod fetch;
pub mod holders;
pub mod orphans;
pub mod pack;
pub mod pull;

pub use add::{AddAction, AddInput, AddOutput};
pub use coverage::{CoverageAction, CoverageInput, CoverageOutput};
pub use endangered::{EndangeredAction, EndangeredInput, EndangeredOutput};
pub use holders::{HoldersAction, HoldersInput, HoldersOutput};
pub use orphans::{OrphansAction, OrphansInput, OrphansOutput};
pub use pull::{PullAction, PullInput, PullOutput};
pub use fetch::{FetchAction, FetchInput, FetchOutput};
pub use pack::{PackAction, PackInput, PackOutput};
