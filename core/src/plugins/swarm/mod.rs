//! The swarm capability: content-addressed chunks, holder evidence, and the extra ALPN.
//!
//! Compiled only with `--features swarm`, and absent from the default build entirely — see
//! [`super`] for why absence rather than a refusal is the right shape here.
//!
//! # What it owns
//!
//! - Its two schema migrations (`swarm_tables`, `pack_chunks`), returned by [`Plugin::migrations`]
//!   so the core's migration list does not name them.
//! - `SWARM_ALPN`, which exists in the binary only when this module is compiled.
//! - The eight `archive.*` actions and the `chunk_swarm` protocol handler.
//!
//! What it does *not* own is the decision to serve: that is `swarm.enabled` in the daemon
//! config, read at the action boundary by `refuse_unless_enabled`. A plugin describes the
//! binary, so it must not depend on a config file.

use sea_orm_migration::MigrationTrait;

use super::Plugin;

pub mod migrations;

pub struct Swarm;

pub static SWARM: Swarm = Swarm;

impl Plugin for Swarm {
	fn name(&self) -> &'static str {
		"swarm"
	}

	fn description(&self) -> &'static str {
		"Content-addressed chunks shared over the paired Iroh endpoint, with a global holder \
		 index, coverage, and endangerment reporting. Off at runtime with `swarm.enabled = \
		 false`; absent from the binary without the `swarm` Cargo feature."
	}

	fn requires(&self) -> &'static [&'static str] {
		// The swarm rides the existing paired networking endpoint rather than opening one, so
		// it needs the networking service — always present, not a feature. Listing it here
		// would imply a switch that does not exist, so the list is empty and this comment is
		// the relation.
		&[]
	}

	fn migrations(&self) -> Vec<Box<dyn MigrationTrait>> {
		vec![
			Box::new(migrations::m20261206_000001_swarm_tables::Migration),
			Box::new(migrations::m20261207_000001_pack_chunks::Migration),
		]
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	/// Migrations must come back in the order they were applied. `swarm_tables` creates
	/// `chunks` and `chunk_locations`; `pack_chunks` creates `pack_chunks` and reads the first
	/// two in its own reasoning. Reversing them on a fresh database is the failure this pins.
	#[test]
	fn migrations_are_returned_in_creation_order() {
		let m = Swarm.migrations();
		assert_eq!(m.len(), 2);
		let first = m[0].name().to_string();
		let second = m[1].name().to_string();
		assert!(
			first < second,
			"swarm migrations are out of order: {first} came before {second}"
		);
		assert!(first.contains("swarm_tables"), "unexpected first migration: {first}");
		assert!(second.contains("pack_chunks"), "unexpected second migration: {second}");
	}
}
