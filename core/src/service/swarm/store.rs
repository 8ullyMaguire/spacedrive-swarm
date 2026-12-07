//! The swarm's content-addressed store: one file per chunk, named by its BLAKE3.
//!
//! Not `crates/backup::store::BackupStore`: that trait carries heads, wrapped keys and a
//! drive incarnation, none of which a pack has. A chunk store is a directory and a name, and
//! the name is the verification.
//!
//! Chunks are stored as **plaintext**, which is a decision and not an oversight — see D2 in
//! `ARCHIVENET-FORK-PLAN.md`. `seal_chunk` encrypts with per-file subkeys, so the same file
//! seals to different bytes under different drives and a sealed chunk could never be
//! content-addressed across two nodes. Sealing stays a backup-at-rest concern applied after
//! this layer.

use std::path::{Path, PathBuf};

use sd_backup_format::{
	ids::ObjectName,
	object::{check_name, name_of},
};

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
	#[error("chunk {0} is not held here")]
	Missing(String),
	#[error("chunk bytes do not hash to {expected}")]
	Mismatch { expected: String },
	#[error("{0}")]
	Io(#[from] std::io::Error),
}

/// A directory of chunks, addressed by content.
pub struct ChunkStore {
	root: PathBuf,
}

impl ChunkStore {
	/// `root` is `…/archive/objects`; created on first write.
	pub fn new(root: impl Into<PathBuf>) -> Self {
		Self { root: root.into() }
	}

	/// Two characters of fan-out, so a million chunks do not sit in one directory and `ls`
	/// stays readable by hand.
	fn path_of(&self, cid: &ObjectName) -> PathBuf {
		// `ObjectName`'s own spelling is 64 lowercase hex, so there is no encoding here and
		// the on-disk name is the cid a database row and a peer both show.
		let name = cid.to_string();
		let (prefix, _) = name.split_at(2);
		self.root.join(prefix).join(name)
	}

	/// Writes a chunk, verifying first. A chunk whose bytes do not hash to `cid` is refused
	/// and never reaches the disk: this is the check that makes a lying peer cost nothing.
	///
	/// Returns the path the chunk landed at, so the caller can record it in `chunks.local_path`
	/// without a second `locate` call. The store still owns the layout — callers record what
	/// they were told, they do not compute it.
	pub async fn put(&self, cid: &ObjectName, bytes: &[u8]) -> Result<PathBuf, StoreError> {
		check_name(cid, bytes).map_err(|_| StoreError::Mismatch {
			expected: cid.to_string(),
		})?;
		let path = self.path_of(cid);
		if let Some(parent) = path.parent() {
			tokio::fs::create_dir_all(parent).await?;
		}
		// Write beside, then rename: a half-written chunk under its own name would be
		// reported held and then fail to verify, which is worse than not having it at all.
		let tmp = path.with_extension("part");
		tokio::fs::write(&tmp, bytes).await?;
		tokio::fs::rename(&tmp, &path).await?;
		Ok(path)
	}

	pub async fn get(&self, cid: &ObjectName) -> Result<Vec<u8>, StoreError> {
		let path = self.path_of(cid);
		let bytes = match tokio::fs::read(&path).await {
			Ok(bytes) => bytes,
			Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
				return Err(StoreError::Missing(cid.to_string()));
			}
			Err(e) => return Err(StoreError::Io(e)),
		};

		// Verify on read, not just on write. A chunk file can rot after `put` — a bad sector, a
		// truncated copy, a hand edit — and `put`'s check only ever ran once, at write time.
		// Without this, a corrupted chunk on disk is relayed to every peer that asks, which is
		// worse than not holding it: the name promises bytes this node no longer has.
		//
		// BLAKE3 hashes at GB/s, so a 1 MiB chunk costs well under a millisecond against the
		// disk read that just happened. There is no performance argument for trusting the disk.
		check_name(cid, &bytes).map_err(|_| StoreError::Mismatch {
			expected: cid.to_string(),
		})?;

		Ok(bytes)
	}

	pub async fn has(&self, cid: &ObjectName) -> bool {
		tokio::fs::try_exists(self.path_of(cid)).await.unwrap_or(false)
	}

	/// The on-disk path, recorded in `chunks.local_path` so a sweep can find orphans.
	pub fn locate(&self, cid: &ObjectName) -> PathBuf {
		self.path_of(cid)
	}
}

/// Chunk a file the way the backup format does, and report each chunk's cid. Plaintext, not
/// sealed — see D2.
///
/// `cut` takes the plan and returns a fallible iterator, so a cut failure is reported rather
/// than silently yielding a short chunk list, which would read as a smaller file.
pub fn chunk_file(bytes: &[u8]) -> std::io::Result<Vec<(ObjectName, Vec<u8>)>> {
	let plan = sd_backup_format::chunk::plan_chunking(bytes.len() as u64);
	let mut out = Vec::new();
	for chunk in sd_backup_format::chunk::cut(std::io::Cursor::new(bytes), &plan) {
		let chunk = chunk?;
		let cid = name_of(&chunk);
		out.push((cid, chunk));
	}
	Ok(out)
}

/// Where the store lives under a data directory. One place decides the layout, so the path is
/// not spelled in two files and then diverging.
pub fn store_root(data_dir: &Path) -> PathBuf {
	data_dir.join("archive").join("objects")
}

#[cfg(test)]
mod tests {
	use super::*;

	fn temp_root(tag: &str) -> PathBuf {
		std::env::temp_dir().join(format!("sd-swarm-store-{tag}-{}", std::process::id()))
	}

	#[tokio::test]
	async fn put_then_get_round_trips() {
		let root = temp_root("round");
		let store = ChunkStore::new(&root);
		let bytes = b"a chunk of bytes".to_vec();
		let cid = name_of(&bytes);
		store.put(&cid, &bytes).await.unwrap();
		assert_eq!(store.get(&cid).await.unwrap(), bytes);
		assert!(store.has(&cid).await);
		let _ = tokio::fs::remove_dir_all(&root).await;
	}

	/// The load-bearing test: a peer that sends bytes which do not hash to the cid it named
	/// must cost this node nothing. If this passes while allowing a write, coverage is a lie.
	#[tokio::test]
	async fn put_refuses_bytes_that_do_not_hash() {
		let root = temp_root("mismatch");
		let store = ChunkStore::new(&root);
		let bytes = b"the real chunk".to_vec();
		let cid = name_of(&bytes);
		let mut forged = bytes.clone();
		forged[0] ^= 0xff;
		let err = store.put(&cid, &forged).await.unwrap_err();
		assert!(matches!(err, StoreError::Mismatch { .. }), "got {err:?}");
		assert!(!store.has(&cid).await, "a refused chunk must not be on disk");
		let _ = tokio::fs::remove_dir_all(&root).await;
	}

	#[tokio::test]
	async fn has_is_false_before_put() {
		let root = temp_root("absent");
		let store = ChunkStore::new(&root);
		assert!(!store.has(&name_of(b"never written")).await);
	}

	/// An empty file yields no chunks; one byte yields exactly one. These are the
	/// `plan_chunking` boundaries a swarm would otherwise discover in production.
	#[test]
	fn chunk_file_boundaries() {
		assert!(chunk_file(b"").unwrap().is_empty());
		assert_eq!(chunk_file(b"x").unwrap().len(), 1);
	}

	/// The chunker's output must reassemble to the input, byte for byte. A swarm that loses
	/// a byte here has no way to notice later: each chunk verifies against its own hash.
	#[test]
	fn chunking_reassembles_exactly() {
		let data: Vec<u8> = (0..70_000u32).map(|i| (i % 251) as u8).collect();
		let chunks = chunk_file(&data).unwrap();
		assert!(!chunks.is_empty());
		let rejoined: Vec<u8> = chunks.into_iter().flat_map(|(_, bytes)| bytes).collect();
		assert_eq!(rejoined, data);
	}
}
