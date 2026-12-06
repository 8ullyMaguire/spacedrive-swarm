//! A chunk's identity, and one device's claim to hold it.
//!
//! The identity is `sd_backup_format::ids::ObjectName`: BLAKE3 over the chunk's plaintext,
//! spelled as 64 lowercase hex. It is not re-invented here. What this module adds is the
//! envelope the backup format has no need for — that a chunk knows nothing about which pack
//! it belongs to, so one chunk can serve every pack that needs it. That is the BitTorrent
//! limitation this fork exists to avoid, and it is why the `chunks` table has no `pack_id`
//! column.

use serde::{Deserialize, Serialize};
use specta::Type;

/// A chunk's content address.
///
/// Re-exported rather than redefined: two spellings of a hash in one product is one too
/// many, and `object::{name_of, check_name}` already operate on this type.
pub use sd_backup_format::ids::ObjectName as ChunkId;

/// On what evidence a device is believed to hold a chunk.
///
/// `Observed` and `Announced` are not interchangeable. A peer that claims everything is a
/// free rider, so coverage counts only `Observed`; an announcement is worth a fetch attempt
/// and worth nothing as a number.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Type)]
pub enum Evidence {
	/// We fetched bytes for this chunk from this device and `check_name` accepted them.
	Observed,
	/// The device said it holds the chunk. Never counted towards coverage.
	Announced,
}

impl Evidence {
	/// How it is stored, one spelling, so a row read back compares equal to the one written.
	pub fn as_str(self) -> &'static str {
		match self {
			Evidence::Observed => "observed",
			Evidence::Announced => "announced",
		}
	}

	/// Unknown text is refused rather than defaulted: a typo must not become an
	/// announcement silently counted as an observation.
	pub fn parse(text: &str) -> Option<Self> {
		match text {
			"observed" => Some(Evidence::Observed),
			"announced" => Some(Evidence::Announced),
			_ => None,
		}
	}

	/// Whether this evidence counts towards coverage.
	///
	/// A method rather than a `==` at each call site, so there is one place that decides what
	/// "counted" means and a future `Receipt` variant cannot be forgotten in one of them.
	pub fn counts(self) -> bool {
		matches!(self, Evidence::Observed)
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn evidence_round_trips_through_its_stored_spelling() {
		for evidence in [Evidence::Observed, Evidence::Announced] {
			assert_eq!(Evidence::parse(evidence.as_str()), Some(evidence));
		}
	}

	#[test]
	fn unknown_evidence_text_is_refused_not_defaulted() {
		assert_eq!(Evidence::parse("observd"), None);
		assert_eq!(Evidence::parse(""), None);
		// The failure mode this guards: a defaulted typo would read as Observed and inflate
		// coverage, which is the one number the metric exists to keep honest.
		assert_eq!(Evidence::parse("OBSERVED"), None);
	}

	#[test]
	fn only_observation_counts() {
		assert!(Evidence::Observed.counts());
		assert!(!Evidence::Announced.counts());
	}
}
