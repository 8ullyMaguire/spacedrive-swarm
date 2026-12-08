//! The swarm's schema, owned by the plugin rather than by the core's migration list.
//!
//! These two files used to live in `infra/db/migration/`, where every new capability had to
//! be remembered into a hand-edited `vec![Box::new(...)]`. That list is why the swarm could be
//! half-added: the tables were in the engine's schema whether or not the capability was
//! wanted. Moving them here is the structural half of the fix; the `swarm` feature is the
//! other half, because without it this module is not compiled and the migrations do not exist.

pub mod m20261206_000001_swarm_tables;
pub mod m20261207_000001_pack_chunks;
