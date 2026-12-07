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
	CoverageInput, CoverageOutput, FetchInput, FetchOutput, PackInput, PackOutput,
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
}

pub async fn run(ctx: &Context, cmd: ArchiveCmd) -> Result<()> {
	match cmd {
		ArchiveCmd::Coverage(args) => run_coverage(ctx, args).await,
		ArchiveCmd::Fetch(args) => run_fetch(ctx, args).await,
		ArchiveCmd::Pack(args) => run_pack(ctx, args).await,
	}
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
