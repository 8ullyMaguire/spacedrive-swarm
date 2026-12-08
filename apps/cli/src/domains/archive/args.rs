use clap::Args;

use sd_core::ops::archive::{
	AddInput, CoverageInput, EndangeredInput, FetchInput, HoldersInput, OrphansInput, PackInput,
	PullInput,
};

#[derive(Args, Debug)]
pub struct CoverageArgs {
	/// The pack's manifest id
	pub manifest: String,

	/// How many observed holders a chunk needs to count as safe
	///
	/// Default 1, not 2: `chunk_locations` is per-library, so a node observes only the
	/// holders it has actually fetched from (or written itself). One library on one machine
	/// can therefore never report 2 for a healthy pack, and a default of 2 printed a
	/// permanent "0.00 %" that looked like data loss. Ask for 2 explicitly once there are
	/// two daemons to observe each other.
	#[arg(long, default_value_t = 1)]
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

	/// The pack this chunk is being fetched for. Required: a verified fetch records
	/// who served the chunk, and evidence is recorded against a pack.
	#[arg(long)]
	pub manifest: String,
}

impl From<FetchArgs> for FetchInput {
	fn from(args: FetchArgs) -> Self {
		Self {
			cid: args.cid,
			node_id: args.node_id,
			manifest: args.manifest,
		}
	}
}

#[derive(Args, Debug)]
pub struct PackArgs {
	/// The pack's manifest id
	pub manifest: String,

	/// The chunk cids the pack contains, in order. Repeat the flag or pass many at once.
	#[arg(long = "cid", required = true, num_args = 1..)]
	pub cids: Vec<String>,
}

impl From<PackArgs> for PackInput {
	fn from(args: PackArgs) -> Self {
		Self {
			manifest: args.manifest,
			cids: args.cids,
		}
	}
}

#[derive(Args, Debug)]
pub struct AddArgs {
	/// The file to chunk into the archive
	pub path: String,

	/// Record it as this pack. Defaults to the file's own content hash, so re-adding the same
	/// file lands in the same pack.
	#[arg(long)]
	pub manifest: Option<String>,
}

impl From<AddArgs> for AddInput {
	fn from(args: AddArgs) -> Self {
		Self {
			path: args.path,
			manifest: args.manifest,
		}
	}
}

#[derive(Args, Debug)]
pub struct EndangeredArgs {
	/// The pack's manifest id
	pub manifest: String,

	/// Override the configured floor (swarm.endangered_floor)
	#[arg(long)]
	pub floor: Option<u32>,
}

impl From<EndangeredArgs> for EndangeredInput {
	fn from(args: EndangeredArgs) -> Self {
		Self {
			manifest: args.manifest,
			floor: args.floor,
		}
	}
}

#[derive(Args, Debug)]
pub struct HoldersArgs {
	/// The pack to ask about
	pub manifest: String,

	/// The peer's node id
	pub node_id: String,
}

impl From<HoldersArgs> for HoldersInput {
	fn from(args: HoldersArgs) -> Self {
		Self {
			manifest: args.manifest,
			node_id: args.node_id,
		}
	}
}

#[derive(Args, Debug)]
pub struct PullArgs {
	/// The pack's manifest id
	pub manifest: String,

	/// Peers to pull from. Repeat the flag for several; chunks are spread across them
	/// and up to swarm.parallel_peers chunks are in flight at once.
	#[arg(long = "peer", required = true, num_args = 1..)]
	pub node_ids: Vec<String>,
}

impl From<PullArgs> for PullInput {
	fn from(args: PullArgs) -> Self {
		Self {
			manifest: args.manifest,
			node_ids: args.node_ids,
		}
	}
}

#[derive(Args, Debug)]
pub struct OrphansArgs {
	/// Stop after this many orphans
	#[arg(long)]
	pub limit: Option<u32>,
}

impl From<OrphansArgs> for OrphansInput {
	fn from(args: OrphansArgs) -> Self {
		Self { limit: args.limit }
	}
}
