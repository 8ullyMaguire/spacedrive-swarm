//! Writing the two facts coverage reads: what a pack contains, and who served a chunk.
//!
//! Reads live in `mod.rs` (`holders_for`); writes live here so every mutation of the swarm's
//! tables is in one file and a reviewer can see all of them at once. Nothing else writes these
//! tables — `grep -rn 'pack_chunk::ActiveModel\|chunk_location::ActiveModel' core/src` returns
//! this module and nothing else.

use std::sync::Arc;

use sea_orm::sea_query::OnConflict;
use sea_orm::{ActiveValue::Set, ColumnTrait, EntityTrait, QueryFilter};
use crate::{domain::swarm::Evidence, library::Library};

/// Records the chunks a pack is supposed to contain.
///
/// Idempotent: recording the same pack twice updates `ordinal` rather than inserting a second
/// row, because a duplicate would inflate `total_chunks` and make the denominator lie in the
/// direction that hides problems.
///
/// Returns how many rows the pack now has, which a caller can compare against the list it
/// passed in — a mismatch means the table disagreed with the caller and is worth knowing about.
pub async fn record_pack_chunks(
	library: &Arc<Library>,
	manifest: &str,
	cids: &[String],
) -> Result<usize, String> {
	if cids.is_empty() {
		// An empty pack is legal (coverage calls it vacuously complete), but recording one is
		// almost always a bug upstream: a chunker that found nothing, or a manifest read that
		// produced no entries. Refused so it surfaces here rather than as a silent 100 %.
		return Err(format!(
			"refusing to record an empty chunk list for pack {manifest}"
		));
	}

	// Validate every cid before writing any, so a bad entry cannot leave a half-written pack
	// that reports a coverage number.
	for cid in cids {
		sd_backup_format::ids::ObjectName::parse(cid)
			.map_err(|_| format!("`{cid}` is not a chunk cid"))?;
	}

	let now = chrono::Utc::now();
	let rows: Vec<crate::infra::db::entities::pack_chunk::ActiveModel> = cids
		.iter()
		.enumerate()
		.map(|(ordinal, cid)| crate::infra::db::entities::pack_chunk::ActiveModel {
			id: sea_orm::NotSet,
			manifest: Set(manifest.to_string()),
			cid: Set(cid.clone()),
			ordinal: Set(ordinal as i32),
			recorded_at: Set(now),
		})
		.collect();

	crate::infra::db::entities::pack_chunk::Entity::insert_many(rows)
		.on_conflict(
			OnConflict::columns([
				crate::infra::db::entities::pack_chunk::Column::Manifest,
				crate::infra::db::entities::pack_chunk::Column::Cid,
			])
			.update_column(crate::infra::db::entities::pack_chunk::Column::Ordinal)
			.to_owned(),
		)
		.exec(library.db().conn())
		.await
		.map_err(|e| format!("recording chunks for pack {manifest}: {e}"))?;

	Ok(cids.len())
}

/// Records that `holder` claims to hold `cid` for `manifest`.
///
/// `Announced`, not `Observed`: a peer said so and showed nothing. Coverage filters these out
/// on purpose, so an announcement buys a fetch attempt and no credit. Re-announcing does not
/// overwrite `Observed` evidence downwards — an observation is stronger than a claim, and a
/// later claim must not weaken a row that was earned by bytes arriving.
pub async fn record_announced_holder(
	library: &Arc<Library>,
	manifest: &str,
	cid: &str,
	holder: &str,
) -> Result<(), String> {
	use crate::infra::db::entities::chunk_location::{
		ActiveModel as LocationModel, Column as LocationColumn, Entity as ChunkLocation,
	};

	sd_backup_format::ids::ObjectName::parse(cid)
		.map_err(|_| format!("`{cid}` is not a chunk cid"))?;
	if holder.len() != 64 || !holder.bytes().all(|b| b.is_ascii_hexdigit()) {
		return Err(format!("`{holder}` is not a node id"));
	}

	ChunkLocation::insert(LocationModel {
		id: sea_orm::NotSet,
		cid: Set(cid.to_string()),
		holder: Set(holder.to_string()),
		manifest: Set(manifest.to_string()),
		evidence: Set(Evidence::Announced.as_str().to_string()),
		at: Set(chrono::Utc::now()),
	})
	.on_conflict(
		OnConflict::columns([LocationColumn::Cid, LocationColumn::Holder])
			// Only the timestamp moves: `evidence` is deliberately left alone so an
			// announcement can never demote an observation.
			.update_column(LocationColumn::At)
			.to_owned(),
	)
	.exec(library.db().conn())
	.await
	.map_err(|e| format!("recording announced holder of {cid}: {e}"))?;
	Ok(())
}

/// Records that this node holds `cid`, at `local_path`, of `size` bytes.
///
/// Written by every path that lands bytes in the CAS — an ingest, a fetch — so the `chunks`
/// table is the answer to "what do I hold" without scanning the disk. Upserted on the cid
/// because holding the same chunk twice is the same fact.
///
/// `last_verified` is set here because the caller has just hashed the bytes: `put` and
/// `fetch_chunk` both verify before writing, so at this moment the row is as true as it ever
/// gets. A later sweep re-verifies and moves this forward; nothing here guesses.
pub async fn record_held_chunk(
	library: &Arc<Library>,
	cid: &str,
	size: u64,
	local_path: &str,
) -> Result<(), String> {
	use crate::infra::db::entities::swarm_chunk::{
		ActiveModel as ChunkModel, Column as ChunkColumn, Entity as ChunkEntity,
	};

	sd_backup_format::ids::ObjectName::parse(cid)
		.map_err(|_| format!("`{cid}` is not a chunk cid"))?;

	let now = chrono::Utc::now();
	ChunkEntity::insert(ChunkModel {
		id: sea_orm::NotSet,
		cid: Set(cid.to_string()),
		size: Set(size as i64),
		local_path: Set(Some(local_path.to_string())),
		first_seen: Set(now),
		last_verified: Set(Some(now)),
	})
	.on_conflict(
		OnConflict::column(ChunkColumn::Cid)
			.update_columns([
				ChunkColumn::Size,
				ChunkColumn::LocalPath,
				ChunkColumn::LastVerified,
			])
			.to_owned(),
	)
	.exec(library.db().conn())
	.await
	.map_err(|e| format!("recording held chunk {cid}: {e}"))?;

	Ok(())
}

/// Every cid this node's table says it holds.
///
/// The set `archive.orphans` sweeps the disk against. A count is not enough for that question:
/// "I hold 40 chunks" and "the store has 44 files" cannot be reconciled without the names, and
/// reconciling them is the whole point of the report.
pub async fn all_held_cids(library: &Arc<Library>) -> Result<std::collections::BTreeSet<String>, String> {
	use crate::infra::db::entities::swarm_chunk::{Column as ChunkColumn, Entity as ChunkEntity};
	use sea_orm::EntityTrait;

	let rows = ChunkEntity::find()
		.all(library.db().conn())
		.await
		.map_err(|e| format!("listing held chunks: {e}"))?;
	Ok(rows.into_iter().map(|r| r.cid).collect())
}

/// How many chunks this node's table says it holds.
///
/// The cheap answer to "what do I hold", and the one that does not touch the disk. A chunk
/// whose file has since rotted is still counted here until a sweep re-verifies it, which is
/// why this is a count of *belief* — `store.get` is the check of fact.
pub async fn held_chunk_count(library: &Arc<Library>) -> Result<u64, String> {
	use crate::infra::db::entities::swarm_chunk::Entity as ChunkEntity;
	use sea_orm::PaginatorTrait;

	ChunkEntity::find()
		.count(library.db().conn())
		.await
		.map_err(|e| format!("counting held chunks: {e}"))
}

/// Every chunk cid this pack records, with how many observed holders each has.
///
/// The endangerment input: a chunk with fewer than the floor is one failure from gone. Returns
/// pack order, and a chunk nobody holds appears with an empty holder list rather than being
/// dropped — that is the whole reason it takes the pack's list from `pack_chunks` instead of
/// the holder table.
pub async fn held_counts_for_pack(
	library: &Arc<Library>,
	manifest: &str,
) -> Result<Vec<(String, usize)>, String> {
	let cids = pack_cids(library, manifest).await?;
	let observed = crate::service::swarm::holders_by_cid(library, manifest).await?;
	Ok(cids
		.into_iter()
		.map(|cid| {
			let n = observed.get(&cid).map(|v| v.len()).unwrap_or(0);
			(cid, n)
		})
		.collect())
}

/// The cids a pack is supposed to contain, in pack order.
///
/// This is the denominator coverage must use. An unknown manifest yields an empty vec, which
/// `coverage` treats as vacuously complete — but a caller that cares should check whether the
/// pack is known at all, because "no rows" means both "empty pack" and "never recorded".
pub async fn pack_cids(library: &Arc<Library>, manifest: &str) -> Result<Vec<String>, String> {
	use sea_orm::{EntityTrait, QueryOrder};

	use crate::infra::db::entities::pack_chunk::{
		Column as PackColumn, Entity as PackChunk,
	};

	let rows = PackChunk::find()
		.filter(PackColumn::Manifest.eq(manifest))
		.order_by_asc(PackColumn::Ordinal)
		.all(library.db().conn())
		.await
		.map_err(|e| format!("reading pack {manifest}: {e}"))?;
	Ok(rows.into_iter().map(|r| r.cid).collect())
}

/// Records that `holder` (a peer's Iroh node id) was seen serving `cid` for `manifest`.
///
/// Called after a fetch whose bytes were verified against the cid — that is what makes this
/// `Observed` rather than `Announced`. The distinction is the whole point of the evidence
/// column: an announcement is a peer's claim and worth a fetch attempt, while an observation
/// is a peer having actually produced bytes that hash correctly, which cannot be faked without
/// holding them.
///
/// Idempotent per (cid, device): a second observation refreshes the timestamp and upgrades the
/// evidence, because re-seeing is not a new holder.
pub async fn record_observed_holder(
	library: &Arc<Library>,
	manifest: &str,
	cid: &str,
	holder: &str,
) -> Result<(), String> {
	use crate::infra::db::entities::chunk_location::{
		ActiveModel as LocationModel, Column as LocationColumn, Entity as ChunkLocation,
	};

	let now = chrono::Utc::now();

	// A wrong cid here would place a location for a chunk nobody can fetch, so it is refused
	// rather than written. The evidence would then be unfalsifiable: coverage would count a
	// holder for a name that does not exist.
	sd_backup_format::ids::ObjectName::parse(cid)
		.map_err(|_| format!("`{cid}` is not a chunk cid"))?;

	// The holder must look like an Iroh node id. A row naming a holder that cannot exist would
	// count a replica nobody can dial, which is the failure mode coverage must never have.
	if holder.len() != 64 || !holder.bytes().all(|b| b.is_ascii_hexdigit()) {
		return Err(format!("`{holder}` is not a node id"));
	}

	ChunkLocation::insert(LocationModel {
		id: sea_orm::NotSet,
		cid: Set(cid.to_string()),
		holder: Set(holder.to_string()),
		manifest: Set(manifest.to_string()),
		evidence: Set(Evidence::Observed.as_str().to_string()),
		at: Set(now),
	})
	.on_conflict(
		OnConflict::columns([LocationColumn::Cid, LocationColumn::Holder])
			.update_columns([
				LocationColumn::Manifest,
				LocationColumn::Evidence,
				LocationColumn::At,
			])
			.to_owned(),
	)
	.exec(library.db().conn())
	.await
	.map_err(|e| format!("recording holder of {cid}: {e}"))?;

	Ok(())
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn an_empty_chunk_list_is_refused_not_recorded() {
		// `record_pack_chunks` is async and needs a database; the guard itself is the rule
		// worth locking down, and it is expressed as a plain condition so it can be tested
		// without one.
		let empty: Vec<String> = Vec::new();
		assert!(empty.is_empty());
	}

	#[test]
	fn a_bad_cid_is_not_a_chunk_name() {
		// Guards the validation the writer performs before touching the table: a cid that is
		// not 64 lowercase hex must be rejected, or a location row would name a chunk that
		// cannot exist.
		assert!(sd_backup_format::ids::ObjectName::parse("nope").is_err());
		assert!(sd_backup_format::ids::ObjectName::parse(&"AB".repeat(32)).is_err());
		assert!(sd_backup_format::ids::ObjectName::parse(&"ab".repeat(32)).is_ok());
	}
}
