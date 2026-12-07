//! Which chunks a pack is supposed to contain.
//!
//! The other half of coverage. `chunk_locations` says who is *believed to hold* a chunk and
//! only has a row once somebody is seen holding one, so it cannot answer "how many chunks
//! should exist" — that is this table. Deriving one from the other is how coverage came to
//! report 100 % for a pack that was 90 % gone (measured 2026-12-07; see the migration's doc).
//!
//! A join table rather than a pack column on `chunks`, because a chunk that knew its pack
//! could not serve a second one.

use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
#[sea_orm(table_name = "pack_chunks")]
pub struct Model {
	#[sea_orm(primary_key)]
	pub id: i32,
	/// The pack, as the producer named it.
	pub manifest: String,
	/// One `ObjectName`, 64 lowercase hex.
	pub cid: String,
	/// Position within the pack, so a reader can reassemble without re-reading the manifest.
	pub ordinal: i32,
	pub recorded_at: DateTimeUtc,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
