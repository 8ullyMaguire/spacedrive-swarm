//! Coverage: the share of a pack's chunks with enough real holders.
//!
//! Basis points, like the old ArchiveNet node (`10_000` is complete), because a percentage
//! that rounds to whole numbers cannot tell 99.6 % from 100 % on a pack of 250 chunks — and
//! that difference is the whole point of the metric.
//!
//! Pure functions with no database and no async, so the tests are exhaustive rather than
//! illustrative. Coverage is the number an operator acts on, and a coverage function that
//! returns 100 % for everything passes any smoke test.

/// Complete coverage: every chunk has enough holders.
pub const COMPLETE: u64 = 10_000;

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, specta::Type)]
pub struct Coverage {
	pub manifest: String,
	pub total_chunks: u64,
	pub safe_chunks: u64,
	/// `safe_chunks / total_chunks`, in basis points.
	pub coverage_bp: u64,
}

/// `per_chunk` holds one entry per chunk: the distinct `Observed` device ids that count for
/// it. A chunk with fewer than `min_replicas` is not safe, which is why this takes the policy
/// rather than a precomputed count — a count cannot tell "4 holders, want 5" from "1 holder".
pub fn coverage(manifest: &str, per_chunk: &[Vec<String>], min_replicas: u64) -> Coverage {
	let total = per_chunk.len() as u64;
	if total == 0 {
		// An empty pack is vacuously complete. Returning 0 would make "no files" read as
		// "everything lost", which is how a dashboard trains its operator to ignore it.
		return Coverage {
			manifest: manifest.to_string(),
			total_chunks: 0,
			safe_chunks: 0,
			coverage_bp: COMPLETE,
		};
	}
	let safe = per_chunk
		.iter()
		.filter(|holders| holders.len() as u64 >= min_replicas)
		.count() as u64;
	Coverage {
		manifest: manifest.to_string(),
		total_chunks: total,
		safe_chunks: safe,
		coverage_bp: safe * COMPLETE / total,
	}
}

/// A chunk is endangered when it has fewer than `floor` holders: one failure from gone.
///
/// Separate from coverage because the two answer different questions. Coverage says how much
/// of a pack is safe; endangerment names the specific chunks a sweep must fix, and a pack at
/// 99 % coverage with 400 endangered chunks needs work even though the number looks healthy.
pub fn is_endangered(observed_holders: usize, floor: u32) -> bool {
	observed_holders < floor as usize
}

#[cfg(test)]
mod tests {
	use super::*;

	fn holders(n: usize) -> Vec<String> {
		(0..n).map(|i| format!("device-{i}")).collect()
	}

	#[test]
	fn a_fully_held_pack_is_complete() {
		let per_chunk = vec![holders(2), holders(3), holders(2)];
		let c = coverage("m", &per_chunk, 2);
		assert_eq!(c.coverage_bp, COMPLETE);
		assert_eq!(c.safe_chunks, 3);
		assert_eq!(c.total_chunks, 3);
	}

	#[test]
	fn one_short_chunk_moves_the_number() {
		// 4 chunks, one with a single holder: 3 of 4 safe.
		let per_chunk = vec![holders(2), holders(2), holders(2), holders(1)];
		let c = coverage("m", &per_chunk, 2);
		assert_eq!(c.safe_chunks, 3);
		assert_eq!(c.coverage_bp, 7_500);
	}

	#[test]
	fn the_policy_decides_not_the_holder_count() {
		// Two holders is safe at N=2 and unsafe at N=3. A function that ignored
		// `min_replicas` would pass every other test in this file.
		let per_chunk = vec![holders(2)];
		assert_eq!(coverage("m", &per_chunk, 2).coverage_bp, COMPLETE);
		assert_eq!(coverage("m", &per_chunk, 3).coverage_bp, 0);
	}

	#[test]
	fn an_empty_pack_is_complete_not_zero() {
		let c = coverage("empty", &[], 2);
		assert_eq!(c.coverage_bp, COMPLETE);
		assert_eq!(c.total_chunks, 0);
	}

	#[test]
	fn basis_points_do_not_round_a_nearly_complete_pack_to_complete() {
		// 999 of 1000 safe is 9990 bp, not 10000. This is the case a percentage hides.
		let mut per_chunk = vec![holders(2); 999];
		per_chunk.push(holders(0));
		let c = coverage("big", &per_chunk, 2);
		assert_eq!(c.coverage_bp, 9_990);
		assert_ne!(c.coverage_bp, COMPLETE);
	}

	#[test]
	fn endangerment_follows_the_floor() {
		assert!(is_endangered(1, 2));
		assert!(!is_endangered(2, 2));
		assert!(is_endangered(0, 1));
		// A floor of 0 would mean nothing is endangered, which is the switch to use when a
		// node holds nothing and should keep quiet.
		assert!(!is_endangered(0, 0));
	}
}
