//! The swarm's wiring, asserted rather than inspected.
//!
//! Every test here fails if a piece is dropped from a registration list, which is the failure
//! mode a code review cannot catch: the action compiles, the handler compiles, and nothing
//! reaches them.

/// Gate A8: the generated bindings can only contain what the inventory holds, so the
/// action must be in the dispatch registry. This is the structural half of "the Tauri app and
/// the CLI can drive the swarm"; the other half is running the generator, which this asserts
/// the precondition for.
#[test]
fn the_coverage_action_is_registered_for_dispatch() {
	let registered = crate::infra::wire::registry::LIBRARY_ACTIONS
		.contains_key("action:archive.coverage.input");
	assert!(
		registered,
		"archive.coverage is not in LIBRARY_ACTIONS, so no client could reach it; \
		 registered library actions: {:?}",
		{
			let mut names: Vec<_> = crate::infra::wire::registry::LIBRARY_ACTIONS
				.keys()
				.copied()
				.collect();
			names.sort_unstable();
			names
		}
	);
}

/// The type extractor is what `generate_spacedrive_api()` iterates, so an action missing here
/// appears in no generated TypeScript and no Swift — reachable in Rust and invisible in every
/// app. A8 depends on this list, not on the dispatch map above.
#[test]
fn the_coverage_action_reaches_type_generation() {
	let identifiers: Vec<&str> = inventory::iter::<crate::infra::wire::type_extraction::TypeExtractorEntry>()
		.map(|entry| entry.identifier)
		.collect();
	assert!(
		identifiers.contains(&"archive.coverage"),
		"archive.coverage is absent from the type-extractor inventory, so the generated \
		 bindings would not contain it; {} identifiers present",
		identifiers.len()
	);
}

/// All eight archive actions, in both lists, by name.
///
/// The two tests above check `coverage` — the first action written — and would stay green if
/// every action added after it were registered but never extracted, which is the exact failure
/// they exist to prevent. This one enumerates the surface, so adding `archive.nine` without
/// registering it fails here rather than in a generated file nobody diffs.
#[test]
fn every_archive_action_reaches_dispatch_and_type_generation() {
	let expected = [
		"archive.add",
		"archive.coverage",
		"archive.endangered",
		"archive.fetch",
		"archive.holders",
		"archive.orphans",
		"archive.pack",
		"archive.pull",
	];

	let registered: Vec<&str> = crate::infra::wire::registry::LIBRARY_ACTIONS
		.keys()
		.filter_map(|k| k.strip_prefix("action:"))
		.filter_map(|k| k.strip_suffix(".input"))
		.collect();
	let extracted: Vec<&str> = inventory::iter::<crate::infra::wire::type_extraction::TypeExtractorEntry>()
		.map(|e| e.identifier)
		.collect();

	for action in expected {
		assert!(
			registered.contains(&action),
			"{action} is not in LIBRARY_ACTIONS, so no client could dispatch it"
		);
		assert!(
			extracted.contains(&action),
			"{action} is not in the type-extractor inventory, so it appears in no generated \
			 bindings and is reachable in Rust while invisible in every app"
		);
	}
}

/// The swarm must be off unless someone turned it on, and on when the file says nothing.
/// This is the compiled default, which is what a fresh install gets.
#[test]
fn the_swarm_defaults_on() {
	assert!(
		crate::config::app_config::SwarmConfig::default().enabled,
		"the swarm must default on: sharing storage is the point of this fork, and a feature \
		 that has to be switched on is a feature nobody uses"
	);
}

/// `swarm.enabled = false` must be expressible in a config file and must survive a round trip.
/// A switch whose off state cannot be written down is not a switch.
#[test]
fn the_swarm_switch_round_trips_through_json() {
	let off = crate::config::app_config::SwarmConfig {
		enabled: false,
		..Default::default()
	};
	let json = serde_json::to_string(&off).expect("serialising SwarmConfig");
	let back: crate::config::app_config::SwarmConfig =
		serde_json::from_str(&json).expect("parsing SwarmConfig");
	assert!(!back.enabled, "the off state did not survive a round trip");

	// And a config file that names only `enabled` must fill the rest from the compiled
	// defaults rather than zeroing them — `endangered_floor: 0` would silence endangerment.
	let partial: crate::config::app_config::SwarmConfig =
		serde_json::from_str(r#"{"enabled":false}"#).expect("partial SwarmConfig");
	assert!(!partial.enabled);
	assert_eq!(partial.endangered_floor, 2, "a partial entry must not zero the floor");
	assert_eq!(partial.parallel_peers, 4, "a partial entry must not zero the peers");
}
