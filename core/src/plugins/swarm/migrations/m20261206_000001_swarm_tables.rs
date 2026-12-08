//! The swarm's two tables: chunks this node holds, and who is believed to hold them.
//!
//! A chunk is addressed by content and belongs to no pack, which is why `chunks` has no
//! manifest column. A location names the manifest it was learned while serving, because a
//! peer asked "what do you hold for pack X" must answer from an index, not from a disk scan.

use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
	async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
		manager
			.create_table(
				Table::create()
					// Named by alias, not by the derived idents: SeaORM derives `chunk` and
					// `location` from the enum variants, while the entities in
					// `infra/db/entities/` declare `chunks` and `chunk_locations`. A migration
					// whose name disagrees with its entity produces "no such table" at query
					// time and nothing at all at compile time — which is how the swarm's first
					// live evidence write failed while every unit test passed.
					.table(Alias::new("chunks"))
					.if_not_exists()
					.col(
						ColumnDef::new(Chunk::Id)
							.integer()
							.not_null()
							.auto_increment()
							.primary_key(),
					)
					// The ObjectName, 64 lowercase hex. Text, not a blob: it is what peers
					// exchange and what a person reads in a query.
					.col(ColumnDef::new(Chunk::Cid).string().not_null().unique_key())
					.col(ColumnDef::new(Chunk::Size).big_integer().not_null())
					// Null until the bytes are actually in this node's CAS.
					.col(ColumnDef::new(Chunk::LocalPath).text())
					.col(
						ColumnDef::new(Chunk::FirstSeen)
							.timestamp_with_time_zone()
							.not_null(),
					)
					.col(ColumnDef::new(Chunk::LastVerified).timestamp_with_time_zone())
					.to_owned(),
			)
			.await?;

		manager
			.create_table(
				Table::create()
					.table(Alias::new("chunk_locations"))
					.if_not_exists()
					.col(
						ColumnDef::new(Location::Id)
							.integer()
							.not_null()
							.auto_increment()
							.primary_key(),
					)
					.col(ColumnDef::new(Location::Cid).string().not_null())
					// The holder's Iroh node id (64 lowercase hex), not a device uuid: the node
					// id is unforgeable and exists without pairing, while a uuid only exists
					// after pairing and left every unpaired holder uncounted.
					.col(ColumnDef::new(Location::Holder).string().not_null())
					.col(ColumnDef::new(Location::Manifest).string().not_null())
					.col(ColumnDef::new(Location::Evidence).string().not_null())
					.col(
						ColumnDef::new(Location::At)
							.timestamp_with_time_zone()
							.not_null(),
					)
					.to_owned(),
			)
			.await?;

		// One row per (chunk, device): a re-observation updates evidence and time, it does
		// not insert. Without this unique index coverage counts one holder twice, and a pack
		// with a single real holder reports itself safe.
		manager
			.create_index(
				Index::create()
					.name("idx_location_cid_device")
					.table(Alias::new("chunk_locations"))
					.col(Location::Cid)
					.col(Location::Holder)
					.unique()
					.to_owned(),
			)
			.await?;

		manager
			.create_index(
				Index::create()
					.name("idx_location_manifest")
					.table(Alias::new("chunk_locations"))
					.col(Location::Manifest)
					.to_owned(),
			)
			.await
	}

	async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
		manager
			.drop_table(Table::drop().table(Alias::new("chunk_locations")).to_owned())
			.await?;
		manager
			.drop_table(Table::drop().table(Alias::new("chunks")).to_owned())
			.await
	}
}

#[derive(DeriveIden)]
enum Chunk {
	/// Unused: the table is addressed by `Alias::new("chunks")` so its name matches the
	/// entity. Kept because the column idents below still derive from this enum.
	Table,
	Id,
	Cid,
	Size,
	LocalPath,
	FirstSeen,
	LastVerified,
}

#[derive(DeriveIden)]
enum Location {
	/// Unused, see the note on `Chunk::Table`.
	Table,
	Id,
	Cid,
	Holder,
	Manifest,
	Evidence,
	At,
}
