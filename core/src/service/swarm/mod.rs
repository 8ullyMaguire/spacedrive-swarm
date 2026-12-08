//! The swarm: content-addressed chunks shared with paired devices.
//!
//! This is the layer that makes the fork a different product rather than a different skin.
//! Spacedrive addresses storage by source and path (`SdPath` → a device's volume → a path),
//! so a file on one node is not addressable by content on another, and a chunk held for one
//! backup cannot serve another. This module adds the two things that gap costs: a chunk
//! addressed by content that belongs to no pack, and an account of which real devices hold
//! it.
//!
//! Host-native and not a WASM extension, because `crates/sdk` exposes no network primitive at
//! all — an extension cannot dial. It is reachable only through the action registry
//! (`core/src/ops/archive/`), so the CLI, the Tauri app, the GPUI app and extensions all get
//! it without a second code path.
//!
//! Three modules:
//! - [`coverage`] — pure accounting: how safe is a pack, in basis points.
//! - [`store`] — the local CAS: chunks on disk, named by their BLAKE3, verified on write.
//! - `records` — the two tables: what this node holds, and who is believed to hold what.

pub mod coverage;
pub mod records;
pub mod store;
#[cfg(test)]
mod wiring;

use std::{
	collections::{BTreeMap, BTreeSet},
	sync::Arc,
};

use crate::{context::CoreContext, library::Library};

pub use store::{ChunkStore, StoreError};

/// Whether the swarm may run on this node.
///
/// Reads the config the same way `ops::backup::drives::enabled` does, and — unlike that one —
/// **defaults to true**. That asymmetry is deliberate and documented in D1/T7: sharing
/// storage is this fork's point, so a missing config must not silently disable it, while a
/// config that was never written must not silently enable a backup either.
pub async fn enabled(context: &CoreContext) -> bool {
	let data_dir = context.data_dir.clone();
	tokio::task::spawn_blocking(move || {
		crate::config::AppConfig::load_from(&data_dir)
			.map(|config| config.swarm.enabled)
			.unwrap_or(true)
	})
	.await
	.unwrap_or(true)
}

/// The configured endangerment floor: a chunk with fewer observed holders is at risk.
///
/// This is the reader `swarm.endangered_floor` never had. Kept beside `enabled` so both config
/// reads are in one place and a reader can see, in two functions, everything the swarm's config
/// actually controls.
pub async fn endangered_floor(context: &CoreContext) -> u32 {
	let data_dir = context.data_dir.clone();
	tokio::task::spawn_blocking(move || {
		crate::config::AppConfig::load_from(&data_dir)
			.map(|config| config.swarm.endangered_floor)
			.unwrap_or(2)
	})
	.await
	.unwrap_or(2)
}

/// How many peers the swarm may talk to at once.
///
/// The reader `swarm.parallel_peers` never had. It matters exactly where a pack is filled: one
/// chunk at a time over one peer is the throughput of a single TCP stream, and a pack of forty
/// chunks from four peers should not take forty sequential round trips. Without a bound here
/// the knob is decoration, which is the failure it was added to avoid.
pub async fn parallel_peers(context: &CoreContext) -> usize {
	let data_dir = context.data_dir.clone();
	tokio::task::spawn_blocking(move || {
		crate::config::AppConfig::load_from(&data_dir)
			.map(|config| config.swarm.parallel_peers)
			.unwrap_or(4)
	})
	.await
	.unwrap_or(4)
	// A zero here would mean "never fetch", which is never what an operator meant.
	.max(1) as usize
}

/// Refuses when the swarm is off, naming the key.
///
/// Every swarm action calls this before touching a table, so `swarm.enabled = false` produces
/// one clear refusal rather than a half-working feature that behaves strangely.
pub async fn refuse_unless_enabled(context: &CoreContext) -> Result<(), String> {
	if enabled(context).await {
		Ok(())
	} else {
		// Names the plugin, the switch, and where the switch lives. An operator reading this
		// must be able to act without knowing the source tree: "set swarm.enabled" alone does
		// not say whether the file is the daemon config or a Cargo feature, and those are two
		// very different actions.
		Err("the `swarm` plugin is compiled in but switched off; set `swarm.enabled = true` \
		     in the daemon config. (A build without the `swarm` Cargo feature has no such \
		     field, and no `archive` command at all.)"
			.into())
	}
}

/// The store for this node, at the canonical path under its data directory.
pub fn store_for(context: &CoreContext) -> Arc<ChunkStore> {
	Arc::new(ChunkStore::new(store::store_root(&context.data_dir)))
}

/// The observed holders of each chunk in a manifest, keyed by cid.
///
/// Same query and same `Observed`-only rule as [`holders_for`], in the shape
/// `coverage::coverage_of_pack` takes. It returns only cids somebody is believed to hold,
/// which is correct for a *map* — the pack supplies the key set, and a cid absent from the map
/// has no holders. That is the opposite of using its length as a denominator, which is the bug
/// recorded in `coverage_of_pack`.
pub async fn holders_by_cid(
	library: &Library,
	manifest: &str,
) -> Result<std::collections::HashMap<String, Vec<String>>, String> {
	use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};

	let rows = crate::infra::db::entities::chunk_location::Entity::find()
		.filter(crate::infra::db::entities::chunk_location::Column::Manifest.eq(manifest))
		.filter(
			crate::infra::db::entities::chunk_location::Column::Evidence
				.eq(crate::domain::swarm::Evidence::Observed.as_str()),
		)
		.all(library.db().conn())
		.await
		.map_err(|e| format!("reading chunk locations for {manifest}: {e}"))?;

	let mut by_cid: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
	for row in rows {
		by_cid
			.entry(row.cid)
			.or_default()
			.insert(row.holder.clone());
	}
	Ok(by_cid
		.into_iter()
		.map(|(cid, devices)| (cid, devices.into_iter().collect()))
		.collect())
}

