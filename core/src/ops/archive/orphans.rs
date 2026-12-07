//! `archive.orphans` — objects on disk that the index does not know about.
//!
//! A read-only report, on purpose. The audit's item 8 asked for delete/GC, and refused to
//! guess: an object may be unreferenced by every pack and still be the only copy of a chunk
//! somebody is about to re-add, and deleting the wrong one destroys data that content addressing
//! cannot recover. So this action answers "what is on disk that says nothing about it", and the
//! deleting stays a decision an operator makes with the list in hand.
//!
//! It is also the check that makes item 1 true in practice. `chunks` is now the authoritative
//! record of what this node holds; anything in `…/archive/objects` with no row there predates
//! the table, arrived by hand, or was left behind by an ingest that died between the write and
//! the record. All three are worth naming, and none of them can be found by looking at the
//! database alone.

use std::{collections::BTreeSet, sync::Arc};

use serde::{Deserialize, Serialize};
use specta::Type;

use crate::{
	context::CoreContext,
	infra::action::{error::ActionError, LibraryAction},
	library::Library,
	service::swarm,
};

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct OrphansInput {
	/// Stop after this many, so a report on a huge store stays readable. `None` reports all.
	pub limit: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct OrphansOutput {
	/// Objects on disk that no `chunks` row mentions, as lowercase hex cids, sorted.
	pub orphans: Vec<String>,
	/// Total bytes those objects occupy, so the size of the problem is visible.
	pub orphan_bytes: u64,
	/// Objects on disk in total, so an empty orphan list is distinguishable from an empty store.
	pub scanned: u64,
	/// Whether the list was cut short by `limit`.
	pub truncated: bool,
}

pub struct OrphansAction {
	input: OrphansInput,
}

impl LibraryAction for OrphansAction {
	type Input = OrphansInput;
	type Output = OrphansOutput;

	fn from_input(input: Self::Input) -> Result<Self, String> {
		Ok(Self { input })
	}

	async fn execute(
		self,
		library: Arc<Library>,
		context: Arc<CoreContext>,
	) -> Result<Self::Output, ActionError> {
		swarm::refuse_unless_enabled(&context)
			.await
			.map_err(ActionError::InvalidInput)?;

		// Everything the index claims to hold. `held_chunk_count` answers "how many"; this
		// needs the names, and an unnamed-store sweep is exactly the case where trusting a
		// count over the rows would hide the problem.
		let known: BTreeSet<String> = swarm::records::all_held_cids(&library)
			.await
			.map_err(ActionError::Internal)?;

		let root = swarm::store::store_root(&context.data_dir);
		// Walking the tree is blocking I/O, and a store with a million chunks is not a
		// pathological size for this product.
		let entries = tokio::task::spawn_blocking(move || walk_objects(&root))
			.await
			.map_err(|e| ActionError::Internal(format!("walking the store: {e}")))?
			.map_err(ActionError::Internal)?;

		let scanned = entries.len() as u64;
		let mut orphans = Vec::new();
		let mut orphan_bytes = 0u64;
		for (cid, bytes) in entries {
			if known.contains(&cid) {
				continue;
			}
			if let Some(limit) = self.input.limit {
				if orphans.len() as u32 >= limit {
					return Ok(OrphansOutput {
						orphans,
						orphan_bytes,
						scanned,
						truncated: true,
					});
				}
			}
			orphan_bytes += bytes;
			orphans.push(cid);
		}

		Ok(OrphansOutput {
			orphans,
			orphan_bytes,
			scanned,
			truncated: false,
		})
	}

	fn action_kind(&self) -> &'static str {
		"archive.orphans"
	}
}

/// Reads `…/archive/objects/<xx>/<cid>` into `(cid, len)` pairs.
///
/// A file whose name is not a chunk cid is skipped rather than reported: the store owns the
/// layout, so a foreign name there is not an orphan chunk, it is somebody else's file, and
/// listing it as collectable would be the one mistake this action must not make.
fn walk_objects(root: &std::path::Path) -> Result<Vec<(String, u64)>, String> {
	let mut out = Vec::new();
	let shards = match std::fs::read_dir(root) {
		Ok(d) => d,
		// No store yet is not an error: nothing has been ingested or fetched on this node.
		Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(out),
		Err(e) => return Err(format!("reading {}: {e}", root.display())),
	};

	for shard in shards {
		let shard = shard.map_err(|e| format!("reading {}: {e}", root.display()))?;
		if !shard.path().is_dir() {
			continue;
		}
		let files = match std::fs::read_dir(shard.path()) {
			Ok(f) => f,
			Err(e) => return Err(format!("reading {}: {e}", shard.path().display())),
		};
		for file in files {
			let file = file.map_err(|e| format!("reading {}: {e}", shard.path().display()))?;
			let name = file.file_name().to_string_lossy().into_owned();
			if sd_backup_format::ids::ObjectName::parse(&name).is_err() {
				continue;
			}
			let len = match file.metadata() {
				Ok(m) => m.len(),
				Err(_) => 0,
			};
			out.push((name, len));
		}
	}

	out.sort();
	Ok(out)
}

crate::register_library_action!(OrphansAction, "archive.orphans");

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn an_absent_store_reports_nothing_rather_than_failing() {
		// A node that has never ingested or fetched has no `archive/objects` directory. That is
		// an empty answer, not an error — and returning an error here would make the first run
		// of the command look like a broken store.
		let dir = std::env::temp_dir().join("sd-orphans-absent-does-not-exist");
		let _ = std::fs::remove_dir_all(&dir);
		let found = walk_objects(&dir).expect("an absent store is not an error");
		assert!(found.is_empty());
	}

	#[test]
	fn a_foreign_file_is_not_reported_as_a_chunk() {
		// The store must never call somebody else's file collectable. A stray name in the
		// objects tree is skipped, not listed.
		let dir = std::env::temp_dir().join("sd-orphans-foreign");
		let _ = std::fs::remove_dir_all(&dir);
		std::fs::create_dir_all(dir.join("ab")).unwrap();
		std::fs::write(dir.join("ab").join("README"), b"not a chunk").unwrap();
		let ok_name = "ab".repeat(32);
		std::fs::write(dir.join("ab").join(&ok_name), b"chunk").unwrap();

		let found = walk_objects(&dir).expect("walk");
		assert_eq!(found.len(), 1, "only the well-named file counts: {found:?}");
		assert_eq!(found[0].0, ok_name);
		assert_eq!(found[0].1, 5);

		std::fs::remove_dir_all(&dir).ok();
	}
}
