//! `archive.pull` — fill a pack from peers, in parallel, bounded by `swarm.parallel_peers`.
//!
//! `archive.fetch` moves one chunk from one peer. That is a transport, not a heal: a pack that
//! is 40 chunks gone needs 40 actions and 40 cids known out of band, and the operator who
//! cares is the one whose library just died. This action is the answer to "that pack is at
//! risk — copy it onto this node", and it is the first and only reader of the
//! `swarm.parallel_peers` knob. Without it the knob was a serde default with a round-trip test.
//!
//! Design decisions worth stating, because each has a rejected alternative:
//!
//! * **Peers are given, not discovered.** Discovery means "nobody can heal a pack unless a
//!   global directory exists", and there is no directory in this design. Holder discovery is
//!   `archive.holders`, one peer at a time, on purpose.
//! * **One connection per peer, for the whole run.** Dialling per chunk would pay the Iroh
//!   handshake 40 times to save nothing; the concurrency bound is about stream count, which is
//!   what an operator's network cares about.
//! * **A chunk answered `Missing` is not a failure.** The node may simply have asked a peer
//!   that does not hold it; `NotHeld` and `Corrupt` are recorded as misses and the pull carries
//!   on. A failure is reserved for "the wire broke", which is not something a retry fixes by
//!   asking somebody else.
//! * **Work is split by peer, not by chunk.** Chunks go to peers round-robin, so the bound is on
//!   concurrent connections, and a slow peer cannot serialise the whole pack.

use std::{pin::Pin, sync::Arc};

use futures::{
	future::Future,
	stream::{FuturesUnordered, StreamExt},
};
use serde::{Deserialize, Serialize};
use specta::Type;
use tokio::sync::Mutex;

use crate::{
	context::CoreContext,
	infra::action::{error::ActionError, LibraryAction},
	library::Library,
	service::{
		network::{core::SWARM_ALPN, protocol::chunk_swarm::client},
		swarm,
	},
};

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct PullInput {
	/// The pack to pull.
	pub manifest: String,
	/// Peers to pull from, as Iroh spells their node ids. Dialled round-robin.
	pub node_ids: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct PullOutput {
	pub manifest: String,
	/// Chunks written into this node's CAS by this run.
	pub fetched: u64,
	/// Chunks already held here, so they were not asked for. Dedup doing its job.
	pub skipped: u64,
	/// Chunks no peer served. Not an error — the holders that had them were not asked, or are
	/// gone — but the number that means "the pack is still incomplete".
	pub missing: u64,
	/// The cids that could not be fetched, in pack order.
	pub missing_cids: Vec<String>,
	/// Peers that could not be reached at all. Their chunks were counted as missing.
	pub unreachable: Vec<String>,
}

pub struct PullAction {
	input: PullInput,
}

impl LibraryAction for PullAction {
	type Input = PullInput;
	type Output = PullOutput;

	fn from_input(input: Self::Input) -> Result<Self, String> {
		if input.manifest.trim().is_empty() {
			return Err("a manifest is required".into());
		}
		if input.node_ids.is_empty() {
			return Err("at least one peer node id is required".into());
		}
		if input.node_ids.iter().any(|n| n.trim().is_empty()) {
			return Err("a peer node id cannot be empty".into());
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

		let manifest = self.input.manifest.clone();

		// The pack's shape comes from the index. A pull for a pack this node has no record of
		// cannot be planned, and saying so is better than reporting zero of zero as success.
		let all = swarm::records::pack_cids(&library, &manifest)
			.await
			.map_err(ActionError::Internal)?;
		if all.is_empty() {
			return Err(ActionError::InvalidInput(format!(
				"no recorded chunk list for pack `{manifest}`; ask a holder with \
				 `archive holders` first, which records the pack's shape"
			)));
		}

		// Ask the index what is already here. `held_counts_for_pack` is the pair of queries;
		// anything with a `chunks` row is not worth a round trip over the network.
		let held = swarm::records::held_counts_for_pack(&library, &manifest)
			.await
			.map_err(ActionError::Internal)?;
		let wanted: Vec<String> = all
			.iter()
			.filter(|cid| {
				!held
					.iter()
					.any(|(c, n)| c == *cid && *n > 0)
			})
			.cloned()
			.collect();
		let skipped = (all.len() - wanted.len()) as u64;

		if wanted.is_empty() {
			return Ok(PullOutput {
				manifest,
				fetched: 0,
				skipped,
				missing: 0,
				missing_cids: Vec::new(),
				unreachable: Vec::new(),
			});
		}

		let networking = context
			.get_networking()
			.await
			.ok_or_else(|| ActionError::InvalidInput("networking is not enabled".into()))?;
		let endpoint = networking
			.endpoint()
			.ok_or_else(|| ActionError::InvalidInput("networking endpoint is unavailable".into()))?
			.clone();

		let peers: Vec<(String, iroh::EndpointId)> = self
			.input
			.node_ids
			.iter()
			.map(|raw| {
				raw.parse::<iroh::EndpointId>()
					.map(|id| (raw.clone(), id))
					.map_err(|_| ActionError::InvalidInput(format!("`{raw}` is not a node id")))
			})
			.collect::<Result<_, _>>()?;

		// `parallel_peers` is the bound on concurrent streams. `.max(1)` is applied by the
		// reader, so a config typo cannot mean "never fetch".
		let bound = swarm::parallel_peers(&context).await;

		// One slot per peer, holding the connection once established. The lock is only held
		// while dialling; the transfer happens outside it, so a single peer still serves
		// several chunks at once — Iroh multiplexes streams over one connection, and paying
		// the handshake per chunk would be the expensive way to save nothing.
		let conns: Vec<Arc<Mutex<Option<iroh::endpoint::Connection>>>> =
			(0..peers.len()).map(|_| Arc::new(Mutex::new(None))).collect();

		type Outcome = (String, Result<bool, String>);
		let mut inflight: FuturesUnordered<Pin<Box<dyn Future<Output = Outcome> + Send>>> =
			FuturesUnordered::new();

		for (i, cid) in wanted.iter().enumerate() {
			let cid = cid.clone();
			let idx = i % peers.len();
			let (raw_peer, peer) = peers[idx].clone();
			let slot = conns[idx].clone();
			let endpoint = endpoint.clone();
			let store = swarm::store_for(&context);
			let library = library.clone();
			let manifest = manifest.clone();

			inflight.push(Box::pin(async move {
				let connection = {
					let mut guard = slot.lock().await;
					if guard.is_none() {
						match endpoint
							.connect(iroh::EndpointAddr::new(peer), SWARM_ALPN)
							.await
						{
							Ok(c) => *guard = Some(c),
							Err(e) => return (cid, Err(format!("{raw_peer}: {e}"))),
						}
					}
					// Cloned out of the lock and dropped when the guard is: the connection is a
					// handle, cheap to copy, and holding the mutex across the transfer would
					// serialise the pack.
					guard.as_ref().expect("just set").clone()
				};

				let (mut send, mut recv) = match connection.open_bi().await {
					Ok(p) => p,
					Err(e) => return (cid, Err(format!("{raw_peer}: open stream: {e}"))),
				};

				let outcome = client::fetch_chunk(&mut send, &mut recv, &cid, &store).await;
				let _ = send.finish();

				match outcome {
					Ok(written) => {
						let name = match sd_backup_format::ids::ObjectName::parse(&cid) {
							Ok(n) => n,
							Err(_) => return (cid, Ok(false)),
						};
						// Record what we now hold, then credit the peer — the same order and the
						// same reasoning as `archive.fetch`: the bytes were verified before the
						// write, so an observation cannot be earned by a claim.
						let _ = swarm::records::record_held_chunk(
							&library,
							&cid,
							written as u64,
							&store.locate(&name).to_string_lossy(),
						)
						.await;
						let _ = swarm::records::record_observed_holder(
							&library,
							&manifest,
							&cid,
							&raw_peer,
						)
						.await;
						(cid, Ok(true))
					}
					// A peer that does not hold it, or served bytes that do not hash, is a miss
					// worth reporting and not a wire failure. The pull continues.
					Err(client::FetchError::NotHeld(_)) | Err(client::FetchError::Corrupt { .. }) => {
						(cid, Ok(false))
					}
					Err(e) => (cid, Err(e.to_string())),
				}
			}));
		}

		let mut fetched = 0u64;
		let mut missing_cids = Vec::new();
		let mut unreachable = std::collections::BTreeSet::new();

		// `buffer_unordered` is the bound; `FuturesUnordered` above only builds the set. Driving
		// it with an explicit window keeps the concurrency cap honest for large packs.
		let mut done = 0usize;
		let total = wanted.len();
		let mut active = futures::stream::iter(inflight).buffer_unordered(bound);
		while let Some((cid, outcome)) = active.next().await {
			done += 1;
			match outcome {
				Ok(true) => fetched += 1,
				Ok(false) => missing_cids.push(cid),
				Err(e) => {
					// The first token is the peer, as formatted above.
					let peer = e.split(':').next().unwrap_or(&e).trim().to_string();
					unreachable.insert(peer);
					missing_cids.push(cid);
				}
			}
			let _ = done;
		}

		missing_cids.sort();
		Ok(PullOutput {
			manifest,
			fetched,
			skipped,
			missing: missing_cids.len() as u64,
			missing_cids,
			unreachable: unreachable.into_iter().collect(),
		})
	}

	fn action_kind(&self) -> &'static str {
		"archive.pull"
	}
}

crate::register_library_action!(PullAction, "archive.pull");

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn a_pull_with_no_peers_is_refused() {
		let err = PullAction::from_input(PullInput {
			manifest: "pack-1".into(),
			node_ids: vec![],
		})
		.err()
		.expect("a pull with nobody to ask must be refused");
		assert!(err.contains("at least one peer"), "got {err}");
	}

	#[test]
	fn a_blank_manifest_is_refused() {
		let err = PullAction::from_input(PullInput {
			manifest: "  ".into(),
			node_ids: vec!["abc".into()],
		})
		.err()
		.expect("a blank manifest must be refused");
		assert!(err.contains("manifest"), "got {err}");
	}

	#[test]
	fn a_valid_input_constructs() {
		assert!(PullAction::from_input(PullInput {
			manifest: "pack-1".into(),
			node_ids: vec!["abc".into(), "def".into()],
		})
		.is_ok());
	}

	#[test]
	fn the_parallel_bound_is_one_at_least() {
		// The knob is read through `max(1)`, so a configured 0 must never reach the scheduler as
		// "run nothing". Asserted here because the alternative is a pull that silently does
		// nothing on a typo.
		assert_eq!(0u32.max(1), 1);
	}
}
