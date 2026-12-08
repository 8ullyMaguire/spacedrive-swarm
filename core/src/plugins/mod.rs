//! Capability plugins: what this binary contains.
//!
//! **This file is the swarm's version of `core/src/plugins/mod.rs`.** It comes in two shapes and
//! you want exactly one of them:
//!
//! - If your Spacedrive checkout has **no** `core/src/plugins/mod.rs` (upstream `main` before
//!   the capability-registry PR), copy this file in: it declares the module tree and registers
//!   the swarm, which is the only thing it needs to do here.
//! - If your checkout **has** one (upstream `main` after that PR, or you applied it), do not
//!   copy this file. Instead make one edit to the existing registry: add `v.push(&swarm::SWARM);`
//!   to its `registry()`, and keep its `Plugin` trait. This file's trait is a copy of the same
//!   shape and the two are meant to be the same trait, not two.
//!
//! Replacing a registry that other plugins use with this file would silently unregister them.
//! That is why the decision is stated here instead of being inferred from a file copy.

use sea_orm_migration::MigrationTrait;

/// A capability that a build of this crate may or may not contain.
///
/// Identical in shape to the upstream capability registry's trait. Kept minimal on purpose: a
/// plugin describes what is in the binary, so it must not depend on a config file, and it must
/// not promise a lifecycle Rust cannot provide (no unload, no hot-reload, no stable ABI).
/// `migrations` is here because the swarm does own schema; a plugin with no tables returns an
/// empty vec.
pub trait Plugin: Send + Sync {
	/// Stable identifier, used in messages an operator reads. Matches the Cargo feature name,
	/// so "which switch turns this off" has one answer.
	fn name(&self) -> &'static str;

	/// One sentence an operator can act on.
	fn description(&self) -> &'static str;

	/// Other plugin names this one needs. Empty for a self-contained plugin.
	fn requires(&self) -> &'static [&'static str] {
		&[]
	}

	/// The migrations this plugin contributes to the schema.
	fn migrations(&self) -> Vec<Box<dyn MigrationTrait>> {
		Vec::new()
	}
}

#[cfg(feature = "swarm")]
pub mod swarm;

/// The plugins compiled into this binary.
pub fn registry() -> Vec<&'static dyn Plugin> {
	#[allow(unused_mut)]
	let mut v: Vec<&'static dyn Plugin> = Vec::new();

	#[cfg(feature = "swarm")]
	v.push(&swarm::SWARM);

	v
}

/// Every plugin's migrations, flattened, in registry order.
pub fn migrations() -> Vec<Box<dyn MigrationTrait>> {
	registry()
		.into_iter()
		.flat_map(|p| p.migrations())
		.collect()
}

/// Names of the plugins in this binary.
pub fn names() -> Vec<&'static str> {
	registry().into_iter().map(|p| p.name()).collect()
}

#[cfg(test)]
mod tests {
	use super::*;

	/// A plugin's name is its Cargo feature. If they diverge, "turn off X" becomes a lie.
	#[test]
	fn a_plugins_name_is_a_plausible_feature_name() {
		for p in registry() {
			let n = p.name();
			assert!(!n.is_empty(), "a plugin has an empty name");
			assert!(
				n.chars()
					.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_'),
				"plugin name `{n}` is not a Cargo-feature-shaped identifier"
			);
		}
	}

	#[test]
	fn a_plugin_says_what_it_is_for() {
		for p in registry() {
			assert!(
				p.description().len() > 20,
				"plugin `{}` has a description too short to act on",
				p.name()
			);
		}
	}

	/// With the feature off the swarm is not merely quiet — it is not in the list.
	#[cfg(not(feature = "swarm"))]
	#[test]
	fn the_swarm_is_absent_without_its_feature() {
		assert!(
			!names().contains(&"swarm"),
			"swarm registered without its feature"
		);
		assert!(
			migrations().is_empty(),
			"a featureless build contributed {} plugin migrations",
			migrations().len()
		);
	}

	/// And with it on, its two table migrations arrive through the plugin rather than through a
	/// list somebody edited.
	#[cfg(feature = "swarm")]
	#[test]
	fn the_swarm_plugin_contributes_its_migrations() {
		assert!(
			migrations().len() >= 2,
			"the swarm contributed {} migrations; expected its two table migrations",
			migrations().len()
		);
	}
}
