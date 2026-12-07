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

/// Refuses when the swarm is off, naming the key.
///
/// Every swarm action calls this before touching a table, so `swarm.enabled = false` produces
/// one clear refusal rather than a half-working feature that behaves strangely.
pub async fn refuse_unless_enabled(context: &CoreContext) -> Result<(), String> {
	if enabled(context).await {
		Ok(())
	} else {
		Err("the swarm is off; set swarm.enabled in the daemon config".into())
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
			.insert(row.device_id.to_string());
	}
	Ok(by_cid
		.into_iter()
		.map(|(cid, devices)| (cid, devices.into_iter().collect()))
		.collect())
}

/// The observed holders of each chunk in a manifest, one entry per chunk.
///
/// Answers from `chunk_locations` rather than the disk: a peer asking "what do you hold for
/// pack X" must get an answer that does not scan a million files. Only `observed` evidence is
/// returned — an announcement is worth a fetch attempt and worth nothing as a number, because
/// a peer that claims everything is a free rider.
///
/// The result has one entry per chunk that at least one device is believed to hold. A chunk
/// nobody is believed to hold simply does not appear, and the caller counts it as unsafe,
/// which is what it is.
pub async fn holders_for(library: &Library, manifest: &str) -> Result<Vec<Vec<String>>, String> {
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

	// Group by cid, keeping device ids distinct. The unique index already prevents a duplicate
	// (cid, device) row, so the dedupe here guards against a future second writer rather than
	// against today's schema — cheap, and the number it protects is the one that decides
	// whether a pack looks safe.
	let mut by_cid: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
	for row in rows {
		by_cid
			.entry(row.cid)
			.or_default()
			.insert(row.device_id.to_string());
	}
	Ok(by_cid
		.into_values()
		.map(|devices| devices.into_iter().collect())
		.collect())
}
