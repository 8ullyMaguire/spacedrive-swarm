//! A chunk this node holds, addressed by content.
//!
//! `crate::service::swarm` owns every write of this table. There is deliberately no pack
//! column: a chunk that knew which pack it belonged to could not serve a second one, which is
//! the limitation this fork exists to remove.

use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
#[sea_orm(table_name = "chunks")]
pub struct Model {
	#[sea_orm(primary_key)]
	pub id: i32,
	/// The `ObjectName`, 64 lowercase hex — the spelling `Display`, `Serialize` and `parse`
	/// all use, so a cid in a query, on the wire and on disk are one string.
	#[sea_orm(unique)]
	pub cid: String,
	pub size: i64,
	/// Where the bytes are in this node's CAS. `None` until they are actually written.
	pub local_path: Option<String>,
	pub first_seen: DateTimeUtc,
	pub last_verified: Option<DateTimeUtc>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
