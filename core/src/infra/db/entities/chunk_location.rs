//! Which device is believed to hold which chunk, and on what evidence.
//!
//! The `(cid, holder)` pair is unique: a re-observation updates the row rather than inserting
//! a second one, because two rows for one holder make a pack look safer than it is.
//!
//! `holder` is the peer's Iroh node id, not a Spacedrive device uuid. The node id is what
//! signed the connection the bytes arrived on, so it is the one identity a holder cannot
//! forge; a device uuid only exists once devices are paired, and a swarm that refused to count
//! an unpaired holder would report every chunk as held by nobody. Measured: with the uuid
//! column, a successful fetch from an unpaired peer recorded nothing at all.

use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
#[sea_orm(table_name = "chunk_locations")]
pub struct Model {
	#[sea_orm(primary_key)]
	pub id: i32,
	pub cid: String,
	/// The holder's Iroh node id, 64 lowercase hex — the key that signed the connection.
	pub holder: String,
	/// The pack this location was learned while serving.
	pub manifest: String,
	/// `observed` or `announced`. Only `observed` counts towards coverage.
	pub evidence: String,
	pub at: DateTimeUtc,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
