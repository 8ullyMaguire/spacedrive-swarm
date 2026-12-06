//! Which device is believed to hold which chunk, and on what evidence.
//!
//! The `(cid, device_id)` pair is unique: a re-observation updates the row rather than
//! inserting a second one, because two rows for one holder make a pack look safer than it is.

use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
#[sea_orm(table_name = "chunk_locations")]
pub struct Model {
	#[sea_orm(primary_key)]
	pub id: i32,
	pub cid: String,
	pub device_id: Uuid,
	/// The pack this location was learned while serving.
	pub manifest: String,
	/// `observed` or `announced`. Only `observed` counts towards coverage.
	pub evidence: String,
	pub at: DateTimeUtc,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
