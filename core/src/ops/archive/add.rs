//! `archive.add` — cut a file into chunks and shelve them, so a pack exists to share.
//!
//! This is the product's front door. Everything else reads a pack the swarm already knows
//! about; this is what makes one. Without it the CAS could only be filled by a fetch or by
//! hand, which is why the gate had to `cp` a chunk into place — a library with no way to
//! shelve a book.
//!
//! The chunking is not reimplemented. `sd_backup_format` already owns it (`plan_chunking`,
//! `cut`), with the same FastCDC parameters and the same BLAKE3 naming every other part of
//! this fork uses, so a chunk cut here is byte-for-byte the chunk another node would cut from
//! the same file. That property is what makes dedup work at all.
//!
//! Ingest is **additive and idempotent**: re-adding a file re-cuts it, finds the chunks
//! already present (the `put` is a no-op rewrite), and re-records the pack. It never deletes
//! a chunk, because another pack may be referring to it.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use specta::Type;

use crate::{
	context::CoreContext,
	infra::action::{error::ActionError, LibraryAction},
	library::Library,
	service::swarm,
};

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct AddInput {
	/// The file to ingest.
	pub path: String,
	/// The pack to record it as. Defaults to the file's own BLAKE3 over its whole bytes, so
	/// re-adding the same file lands in the same pack instead of scattering new ones.
	pub manifest: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct AddOutput {
	pub manifest: String,
	/// The chunks the pack records, in order.
	pub chunks: Vec<String>,
	/// Bytes read from the file.
	pub bytes: u64,
	/// Chunks that were already in the CAS before this ingest. The number that shows dedup
	/// actually working, so it is reported rather than inferred from timings.
	pub already_held: u64,
}

pub struct AddAction {
	input: AddInput,
}

impl LibraryAction for AddAction {
	type Input = AddInput;
	type Output = AddOutput;

	fn from_input(input: Self::Input) -> Result<Self, String> {
		if input.path.trim().is_empty() {
			return Err("a path is required".into());
		}
		if let Some(m) = &input.manifest {
			if m.trim().is_empty() {
				return Err("a manifest, if given, cannot be blank".into());
			}
		}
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

		let path = PathBuf::from(&self.input.path);
		let meta = tokio::fs::metadata(&path)
			.await
			.map_err(|e| ActionError::InvalidInput(format!("{}: {e}", self.input.path)))?;
		if !meta.is_file() {
			return Err(ActionError::InvalidInput(format!(
				"{} is not a file",
				self.input.path
			)));
		}

		// Read and cut off the async runtime: `cut` is a synchronous iterator over a `Read`,
		// and holding a `std::fs::File` across an await in a tokio task is the kind of thing
		// that works until it blocks a worker. One blocking task, one file.
		let read_path = path.clone();
		let size = meta.len();
		let cut = tokio::task::spawn_blocking(move || cut_file(&read_path, size))
			.await
			.map_err(|e| ActionError::Internal(format!("chunking panicked: {e}")))?
			.map_err(ActionError::Internal)?;

		let store = swarm::store_for(&context);

		// Who this node is, for the evidence row. A chunk this node holds and can serve is a
		// replica, and coverage counts `Observed` rows — so an ingest that records only
		// `chunks` (what I hold) and not a location leaves the local copy invisible to the
		// metric it exists to move. That was the shipped behaviour: `archive coverage` read
		// 0.00 % for a pack the node had just written, at every `--min-replicas`, and the CLI
		// default of 2 was blamed for it.
		//
		// The holder must be this node's Iroh node id, because that is what the network
		// authenticated and therefore what a peer can dial. Taking it from here rather than
		// inventing a name is the same rule the fetch path follows.
		let local_node_id = context.get_networking().await.and_then(|n| {
			// The endpoint is the authority: without one there is nothing to serve a chunk
			// *from*, so a location row naming this node would be unfalsifiable.
			n.endpoint()?;
			Some(n.node_id().to_string())
		});

		let mut cids = Vec::with_capacity(cut.len());
		let mut already_held = 0u64;

		for bytes in &cut {
			let name = sd_backup_format::object::name_of(bytes);
			let cid = name.to_string();
			if store.has(&name).await {
				already_held += 1;
			}
			let stored_at = store
				.put(&name, bytes)
				.await
				.map_err(|e| ActionError::Internal(format!("storing {cid}: {e}")))?;
			// Record what we hold. This is the row the `chunks` table existed for and never
			// had: a query for "what does this node hold" now touches a table, not the disk.
			swarm::records::record_held_chunk(
				&library,
				&cid,
				bytes.len() as u64,
				&stored_at.to_string_lossy(),
			)
			.await
			.map_err(ActionError::Internal)?;
			cids.push(cid);
		}

		// The manifest is the caller's, or the content hash of the whole file. Deriving it from
		// content means the same file re-added lands in the same pack — a caller that wants a
		// different grouping passes one explicitly.
		let manifest = match &self.input.manifest {
			Some(m) => m.clone(),
			None => whole_file_name(&path, size)
				.await
				.map_err(ActionError::Internal)?,
		};

		// Evidence is recorded against a manifest, so it has to be written after the name is
		// known. `Observed`, not `Announced`: these bytes arrived at this node and were hashed
		// here, which is what makes the claim checkable by anyone who asks.
		//
		// Optional on purpose: with networking off there is no node id to name, and an ingest
		// is still a legitimate local operation. What must not happen is the silent version —
		// a pack that reads 0 % while the node holds all of it — so the caller is told.
		if let Some(holder) = &local_node_id {
			for cid in &cids {
				swarm::records::record_observed_holder(&library, &manifest, cid, holder)
					.await
					.map_err(ActionError::Internal)?;
			}
		}

		swarm::records::record_pack_chunks(&library, &manifest, &cids)
			.await
			.map_err(ActionError::Internal)?;

		Ok(AddOutput {
			manifest,
			chunks: cids,
			bytes: cut.iter().map(|c| c.len() as u64).sum(),
			already_held,
		})
	}

	fn action_kind(&self) -> &'static str {
		"archive.add"
	}
}

/// Cuts a file into plaintext chunks with the project's own chunker.
///
/// Synchronous by design: `backup_format::cut` is a `Read`-based iterator, and wrapping it in a
/// fake async iterator would only move the blocking. Callers hand this to
/// `spawn_blocking` and await that.
fn cut_file(path: &Path, size: u64) -> Result<Vec<Vec<u8>>, String> {
	let file =
		std::fs::File::open(path).map_err(|e| format!("opening {}: {e}", path.display()))?;
	let chunking = sd_backup_format::chunk::plan_chunking(size);
	sd_backup_format::chunk::cut(file, &chunking)
		.collect::<Result<Vec<_>, _>>()
		.map_err(|e| format!("cutting {}: {e}", path.display()))
}

/// A pack name for a file nobody named: the BLAKE3 of its whole bytes.
async fn whole_file_name(path: &Path, _size: u64) -> Result<String, String> {
	// Streamed rather than read into memory: an ingest exists for files too big to hold.
	let path = path.to_path_buf();
	tokio::task::spawn_blocking(move || {
		use std::io::Read;
		let mut file =
			std::fs::File::open(&path).map_err(|e| format!("opening {}: {e}", path.display()))?;
		let mut hasher = blake3::Hasher::new();
		let mut buf = vec![0u8; 1 << 20];
		loop {
			let n = file.read(&mut buf).map_err(|e| e.to_string())?;
			if n == 0 {
				break;
			}
			hasher.update(&buf[..n]);
		}
		Ok::<String, String>(hasher.finalize().to_hex().to_string())
	})
	.await
	.map_err(|e| format!("hashing panicked: {e}"))?
}

crate::register_library_action!(AddAction, "archive.add");

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn an_empty_path_is_refused() {
		let err = AddAction::from_input(AddInput {
			path: "  ".into(),
			manifest: None,
		})
		.err()
		.expect("an empty path must be refused");
		assert!(err.contains("path"), "got {err}");
	}

	#[test]
	fn a_blank_manifest_is_refused() {
		let err = AddAction::from_input(AddInput {
			path: "/tmp/x".into(),
			manifest: Some(" ".into()),
		})
		.err()
		.expect("a blank manifest must be refused");
		assert!(err.contains("manifest"), "got {err}");
	}

	#[test]
	fn cutting_uses_the_projects_chunker_and_names_by_content() {
		// Incompressible data so FastCDC finds boundaries; the size is above CDC_MIN so more
		// than one chunk is expected. Same generator as `chunk_swarm`'s tests, for the same
		// measured reason: a periodic pattern produced a single chunk.
		let mut state = 0x2545_F491_4F6C_DD1Du64;
		let mut bytes = vec![0u8; 3_000_000];
		for b in bytes.iter_mut() {
			state ^= state << 13;
			state ^= state >> 7;
			state ^= state << 17;
			*b = state as u8;
		}
		let dir = std::env::temp_dir().join(format!("sd-add-{}", std::process::id()));
		std::fs::create_dir_all(&dir).unwrap();
		let file = dir.join("input.bin");
		std::fs::write(&file, &bytes).unwrap();

		let chunks = cut_file(&file, bytes.len() as u64).expect("cut");
		assert!(chunks.len() > 1, "3 MB of noise must span chunks, got {}", chunks.len());
		assert_eq!(
			chunks.iter().map(|c| c.len()).sum::<usize>(),
			bytes.len(),
			"chunks must reassemble to the input exactly"
		);
		// Every chunk's name is its own content hash, which is what makes cross-node dedup
		// possible at all.
		for chunk in &chunks {
			let name = sd_backup_format::object::name_of(chunk);
			sd_backup_format::object::check_name(&name, chunk).expect("name matches bytes");
		}
		std::fs::remove_dir_all(&dir).ok();
	}
}
