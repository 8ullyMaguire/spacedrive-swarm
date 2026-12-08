//! `pack_chunks`: which chunks a pack is *supposed* to contain.
//!
//! This table exists because coverage was wrong without it. `chunk_locations` records who is
//! believed to hold a chunk, and it only gains a row when somebody is seen holding one — so
//! using it as the denominator made a pack that was 90 % gone report 100 % coverage. Measured
//! on 2026-12-07:
//!
//! ```text
//! OLD (location rows as denominator): bp=10000 total=1  safe=1
//! NEW (the pack's own list):          bp=1000  total=10 safe=1
//! ```
//!
//! Coverage needs two facts and they come from different places: *how many chunks should
//! exist* (this table) and *who holds each one* (`chunk_locations`). A metric that derives the
//! first from the second cannot see a missing chunk at all.
//!
//! Deliberately a join table rather than a `manifest` column on `chunks`: a chunk that knew
//! its pack could not serve a second one, which is the limitation this fork exists to remove.
//! A chunk may appear in many packs, and this table is how that is spelled.

use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
	async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
		manager
			.create_table(
				Table::create()
					.table(Alias::new("pack_chunks"))
					.if_not_exists()
					.col(
						ColumnDef::new(PackChunk::Id)
							.integer()
							.not_null()
							.auto_increment()
							.primary_key(),
					)
					// The pack's identity as the producer named it. Text, not a blob, for the
					// same reason `chunks.cid` is: it is what a person types and reads.
					.col(ColumnDef::new(PackChunk::Manifest).string().not_null())
					.col(ColumnDef::new(PackChunk::Cid).string().not_null())
					// Position within the pack. Kept because it is free to keep and is the only
					// way to reassemble without re-reading the manifest; coverage itself does
					// not care about order.
					.col(ColumnDef::new(PackChunk::Ordinal).integer().not_null())
					.col(
						ColumnDef::new(PackChunk::RecordedAt)
							.timestamp_with_time_zone()
							.not_null(),
					)
					.to_owned(),
			)
			.await?;

		// One row per (pack, chunk). A duplicate would inflate `total_chunks` and make the
		// denominator lie in the *safe* direction, which is the direction that hides problems.
		manager
			.create_index(
				Index::create()
					.name("idx_pack_chunk_manifest_cid")
					.table(Alias::new("pack_chunks"))
					.col(PackChunk::Manifest)
					.col(PackChunk::Cid)
					.unique()
					.to_owned(),
			)
			.await?;

		// Coverage reads a whole pack at once, so this is the index that matters in practice.
		manager
			.create_index(
				Index::create()
					.name("idx_pack_chunk_manifest")
					.table(Alias::new("pack_chunks"))
					.col(PackChunk::Manifest)
					.to_owned(),
			)
			.await
	}

	async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
		manager
			.drop_table(Table::drop().table(Alias::new("pack_chunks")).to_owned())
			.await
	}
}

#[derive(DeriveIden)]
enum PackChunk {
	/// Unused: the table is addressed by `Alias::new("pack_chunks")`. See the note in
	/// m20261206_000001_swarm_tables — a derived name that disagrees with the entity's
	/// `table_name` fails only at query time.
	Table,
	Id,
	Manifest,
	Cid,
	Ordinal,
	RecordedAt,
}
