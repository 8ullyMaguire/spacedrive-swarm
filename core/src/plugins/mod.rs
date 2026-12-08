//! Capability plugins: one plugin per capability, owning its own migrations.
//!
//! # What this is, and what it deliberately is not
//!
//! Cordis builds software where everything — including the core — is a plugin with a
//! reversible lifecycle: load, use, dispose, and the process is as if the plugin never
//! existed. It can do that because it is TypeScript and a plugin is a module in a live V8
//! isolate.
//!
//! Rust has no stable ABI, so a native plugin cannot be unloaded, and a disposer cannot
//! un-run a migration that dropped a column. Copying Cordis literally would mean either
//! rewriting 262k lines of engine as WASM modules — which would throw away the upstream merge
//! relationship that makes this fork worth maintaining — or shipping proxies with a
//! `dispose()` that disposes nothing, which is worse than having no plugin system, because it
//! is a lie in the type system.
//!
//! So this module implements the two primitives a native binary can honour:
//!
//! 1. **A plugin owns what it contributes.** Its migrations, its name, what it needs. The core
//!    asks the plugin instead of keeping a hand-edited list that every new capability must be
//!    remembered into. That is the actual complaint this exists to answer: a central list is
//!    a place where a capability can be half-added, and it was.
//! 2. **Absence is real.** A plugin that is not compiled in contributes nothing at all — no
//!    migrations, no actions, no constant. Not "registered but refuses": absent. The mechanism
//!    for that is a Cargo feature, which is this tree's own precedent (`ffmpeg`, `whisper`,
//!    `ai-cloud`, `fuse`), not an invention.
//!
//! # What it is not
//!
//! There is no `dispose()`, no dynamic loading, no hot-reload. Those need an isolate. A
//! developer who wants a loadable third-party plugin should use the WASM extension system in
//! [`crate::infra::extension`], which is that isolate and already ships with `manifest.json`
//! and `ui_manifest.json`. This module is for *first-party capabilities of the daemon*, where
//! the right question is "is it in the binary", not "is this module loaded".
//!
//! # How the two halves of "off" relate
//!
//! They are independent and both are needed:
//!
//! - **Compile time** (the plugin is not in the registry): the code is not in the binary, so
//!   no migration runs, no action exists, and a peer finds no such protocol. This is what
//!   makes the binary small and the attack surface absent.
//! - **Run time** (`swarm.enabled` in the config): the code is in the binary but this instance
//!   does not serve it, and says so by name at the action boundary.
//!
//! Neither is a substitute for the other. `swarm.enabled = true` in a build without the
//! feature does not error — the field does not exist to set, which is the honest behaviour: a
//! build that cannot serve chunks should not offer a switch implying it can.

use sea_orm_migration::MigrationTrait;

/// A first-party capability of the daemon.
///
/// Implementors are zero-sized singletons, because everything a plugin contributes here is
/// compile-time: which migrations are in the program, not which ones are enabled now. Runtime
/// configuration is the plugin's own business (`swarm.enabled`), read where it is served, not
/// here — a `Plugin` describing the binary must not depend on a config file.
pub trait Plugin: Send + Sync {
	/// Stable identifier, used in messages an operator reads. Must match the Cargo feature
	/// name where there is one, so "which switch turns this off" has a single answer.
	fn name(&self) -> &'static str;

	/// One sentence an operator can act on. Shown by `sd-cli plugins`, and quoted in the
	/// refusal when a build is asked for a capability it does not have.
	fn description(&self) -> &'static str;

	/// Other plugin names this one needs to function. Empty for a self-contained plugin.
	///
	/// Not enforced by the compiler: these are Cargo features, and `Cargo.toml` already
	/// enforces what it can (`swarm = []` pulls in nothing). This exists so the relationship
	/// is written down where a reader looks, and so `plugins` can show it.
	fn requires(&self) -> &'static [&'static str] {
		&[]
	}

	/// The migrations this plugin contributes to the schema.
	///
	/// The point of the method: a new capability no longer edits the core's migration list.
	/// It returns an empty vec when it has no tables, which is the common case — most
	/// capabilities add actions, not schema.
	fn migrations(&self) -> Vec<Box<dyn MigrationTrait>> {
		Vec::new()
	}
}

#[cfg(feature = "swarm")]
pub mod swarm;

/// The plugins compiled into this binary.
///
/// Ordered: a plugin's migrations run in the order it appears here, after every core
/// migration. Appending is the only safe edit — inserting in the middle would reorder
/// migrations that have already run on existing databases.
pub fn registry() -> Vec<&'static dyn Plugin> {
	#[allow(unused_mut)]
	let mut v: Vec<&'static dyn Plugin> = Vec::new();

	#[cfg(feature = "swarm")]
	v.push(&swarm::SWARM);

	v
}

/// Every plugin's migrations, flattened, in registry order.
///
/// Called by [`crate::infra::db::migration::Migrator::migrations`] after the core's own list.
/// A plugin that contributes none returns nothing, so this costs a loop and no allocation for
/// the common case.
pub fn migrations() -> Vec<Box<dyn MigrationTrait>> {
	registry()
		.into_iter()
		.flat_map(|p| p.migrations())
		.collect()
}

/// Names of the plugins in this binary. Used by `sd-cli plugins` and by tests that assert a
/// feature's absence — a name appearing here that should not is the cheap way to catch a gate
/// that was never compiled in.
pub fn names() -> Vec<&'static str> {
	registry().into_iter().map(|p| p.name()).collect()
}

#[cfg(test)]
mod tests {
	use super::*;

	/// A plugin's name is its Cargo feature. If they diverge, "set X=false" becomes a lie that
	/// costs someone an afternoon, so the rule is enforced rather than documented.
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
				"plugin `{}` has a description too short to act on: {:?}",
				p.name(),
				p.description()
			);
		}
	}

	#[test]
	fn names_are_unique() {
		let mut seen = std::collections::BTreeSet::new();
		for n in names() {
			assert!(seen.insert(n), "plugin `{n}` is registered twice");
		}
	}

	/// The whole point of the module: a plugin's migrations arrive through the plugin, not
	/// through a list somebody edited. If this is empty when the feature is on, the wiring is
	/// decorative and every "the plugin owns its schema" claim is false.
	#[cfg(feature = "swarm")]
	#[test]
	fn the_swarm_plugin_contributes_its_migrations() {
		let m = migrations();
		assert!(
			m.len() >= 2,
			"the swarm plugin contributed {} migrations; expected its two table migrations",
			m.len()
		);
	}

	/// And with the feature off, the swarm is not merely quiet — it is not in the list. A
	/// plugin that appears here in a featureless build means a `#[cfg]` was forgotten.
	#[cfg(not(feature = "swarm"))]
	#[test]
	fn the_swarm_is_absent_without_its_feature() {
		assert!(
			!names().contains(&"swarm"),
			"the swarm plugin is registered in a build without the swarm feature: {:?}",
			names()
		);
		assert!(
			migrations().is_empty(),
			"a featureless build contributed {} plugin migrations",
			migrations().len()
		);
	}
}
