//! Archive CLI domain
//!
//! The swarm's front door: `archive coverage` reports how safe a pack is.
//!
//! Every command here goes through the action registry, the same way the Tauri app does, so
//! there is one implementation behind both. Nothing in this file knows how a chunk is stored or
//! what a basis point is — it formats an answer the core already computed.

mod args;

use anyhow::Result;
use clap::Subcommand;
use comfy_table::{presets::UTF8_BORDERS_ONLY, Attribute, Cell, Table};

use crate::context::Context;
use crate::util::prelude::*;

use sd_core::ops::archive::{
	AddInput, AddOutput, CoverageInput, CoverageOutput, EndangeredInput, EndangeredOutput,
	FetchInput, FetchOutput, HoldersInput, HoldersOutput, OrphansInput, OrphansOutput, PackInput,
	PackOutput, PullInput, PullOutput,
};

use self::args::*;

#[derive(Subcommand, Debug)]
pub enum ArchiveCmd {
	/// Report how much of a pack has enough holders, in basis points
	Coverage(CoverageArgs),
	/// Pull one chunk from a peer into this node's content-addressed store
	Fetch(FetchArgs),
	/// Record which chunks a pack is supposed to contain
	Pack(PackArgs),
	/// Chunk a file into this node's archive, so a pack exists to share
	Add(AddArgs),
	/// List the chunks of a pack that are one failure from gone
	Endangered(EndangeredArgs),
	/// Ask a peer which chunks of a pack it holds
	Holders(HoldersArgs),
	/// Fill this node's copy of a pack from peers, several chunks at a time
	Pull(PullArgs),
	/// List objects on disk that the index does not know about
	Orphans(OrphansArgs),
}

pub async fn run(ctx: &Context, cmd: ArchiveCmd) -> Result<()> {
	match cmd {
		ArchiveCmd::Coverage(args) => run_coverage(ctx, args).await,
		ArchiveCmd::Fetch(args) => run_fetch(ctx, args).await,
		ArchiveCmd::Pack(args) => run_pack(ctx, args).await,
		ArchiveCmd::Add(args) => run_add(ctx, args).await,
		ArchiveCmd::Endangered(args) => run_endangered(ctx, args).await,
		ArchiveCmd::Holders(args) => run_holders(ctx, args).await,
		ArchiveCmd::Pull(args) => run_pull(ctx, args).await,
		ArchiveCmd::Orphans(args) => run_orphans(ctx, args).await,
	}
}

async fn run_holders(ctx: &Context, args: HoldersArgs) -> Result<()> {
	let input: HoldersInput = args.into();
	let out: HoldersOutput = execute_action!(ctx, input);

	print_output!(ctx, &out, |o: &HoldersOutput| {
		println!(
			"peer {} claims {} chunks of pack {}",
			o.node_id,
			o.chunks.len(),
			o.manifest
		);
		for c in &o.chunks {
			println!("  {c}");
		}
	});
	Ok(())
}

async fn run_add(ctx: &Context, args: AddArgs) -> Result<()> {
	let input: AddInput = args.into();
	let out: AddOutput = execute_action!(ctx, input);

	print_output!(ctx, &out, |o: &AddOutput| {
		println!(
			"pack {} : {} chunks from {} bytes ({} already held)",
			o.manifest,
			o.chunks.len(),
			o.bytes,
			o.already_held
		);
	});
	Ok(())
}

async fn run_endangered(ctx: &Context, args: EndangeredArgs) -> Result<()> {
	let input: EndangeredInput = args.into();
	let out: EndangeredOutput = execute_action!(ctx, input);

	print_output!(ctx, &out, |o: &EndangeredOutput| {
		println!(
			"{} of {} chunks below floor {}",
			o.endangered.len(),
			o.total_chunks,
			o.floor
		);
		for c in &o.endangered {
			println!("  {}  holders={}", c.cid, c.observed_holders);
		}
	});
	Ok(())
}

async fn run_pack(ctx: &Context, args: PackArgs) -> Result<()> {
	let input: PackInput = args.into();
	let out: PackOutput = execute_action!(ctx, input);

	print_output!(ctx, &out, |o: &PackOutput| {
		println!("recorded {} chunks for pack {}", o.chunks, o.manifest);
	});
	Ok(())
}

async fn run_fetch(ctx: &Context, args: FetchArgs) -> Result<()> {
	let input: FetchInput = args.into();
	let out: FetchOutput = execute_action!(ctx, input);

	print_output!(ctx, &out, |o: &FetchOutput| {
		// The destination is the CAS, and saying so is the point: a reader must never wonder
		// whether this command wrote into a source tree.
		println!(
			"stored {} bytes for {} in the content-addressed archive",
			o.bytes, o.cid
		);
	});

	Ok(())
}

async fn run_coverage(ctx: &Context, args: CoverageArgs) -> Result<()> {
	let input: CoverageInput = args.into();
	let out: CoverageOutput = execute_action!(ctx, input);

	print_output!(ctx, &out, |o: &CoverageOutput| {
		let c = &o.coverage;
		let mut table = Table::new();
		table.load_preset(UTF8_BORDERS_ONLY);
		table.set_header(vec![
			Cell::new("pack").add_attribute(Attribute::Bold),
			Cell::new("safe / total").add_attribute(Attribute::Bold),
			Cell::new("coverage").add_attribute(Attribute::Bold),
		]);

		// Basis points are shown as a percentage with two decimals: 9_990 reads as "99.90%",
		// and the reader can see the 0.10% that whole-number percentages would hide.
		let percent = format!("{}.{:02}%", c.coverage_bp / 100, c.coverage_bp % 100);
		table.add_row(vec![
			Cell::new(&c.manifest),
			Cell::new(format!("{} / {}", c.safe_chunks, c.total_chunks)),
			Cell::new(percent),
		]);

		println!("{table}");

		if c.total_chunks == 0 {
			println!("This pack has no chunks recorded, so it is complete by definition.");
		} else if c.safe_chunks < c.total_chunks {
			// Naming the shortfall is the whole point: an operator needs to know how many chunks
			// are under-replicated, not just that the number is not 100%.
			println!(
				"{} chunk(s) have fewer holders than the policy requires.",
				c.total_chunks - c.safe_chunks
			);
		}
	});

	Ok(())
}

async fn run_pull(ctx: &Context, args: PullArgs) -> Result<()> {
	let input: PullInput = args.into();
	let out: PullOutput = execute_action!(ctx, input);

	print_output!(ctx, &out, |o: &PullOutput| {
		println!(
			"pack {} : fetched {}, skipped {} already held, {} missing",
			o.manifest, o.fetched, o.skipped, o.missing
		);
		if !o.unreachable.is_empty() {
			println!("unreachable peers: {}", o.unreachable.join(", "));
		}
		for c in &o.missing_cids {
			println!("  missing {c}");
		}
	});
	Ok(())
}

async fn run_orphans(ctx: &Context, args: OrphansArgs) -> Result<()> {
	let input: OrphansInput = args.into();
	let out: OrphansOutput = execute_action!(ctx, input);

	print_output!(ctx, &out, |o: &OrphansOutput| {
		println!(
			"{} orphaned object(s) of {} bytes, {} object(s) on disk{}",
			o.orphans.len(),
			o.orphan_bytes,
			o.scanned,
			if o.truncated { " (truncated)" } else { "" }
		);
		// Deliberately a report, not a delete: an object no pack references may still be the
		// only copy of a chunk somebody is about to re-add. The list is for a human to decide on.
		for cid in &o.orphans {
			println!("  {cid}");
		}
	});
	Ok(())
}
