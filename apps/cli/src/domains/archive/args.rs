use clap::Args;

use sd_core::ops::archive::{CoverageInput, FetchInput};

#[derive(Args, Debug)]
pub struct CoverageArgs {
	/// The pack's manifest id
	pub manifest: String,

	/// How many observed holders a chunk needs to count as safe
	#[arg(long, default_value_t = 2)]
	pub min_replicas: u64,
}

impl From<CoverageArgs> for CoverageInput {
	fn from(args: CoverageArgs) -> Self {
		Self {
			manifest: args.manifest,
			min_replicas: args.min_replicas,
		}
	}
}

#[derive(Args, Debug)]
pub struct FetchArgs {
	/// The chunk's cid (lowercase hex BLAKE3)
	pub cid: String,

	/// The peer's node id
	pub node_id: String,
}

impl From<FetchArgs> for FetchInput {
	fn from(args: FetchArgs) -> Self {
		Self {
			cid: args.cid,
			node_id: args.node_id,
		}
	}
}
