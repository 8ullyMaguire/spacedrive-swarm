# spacedrive-swarm

ArchiveNet's chunk swarm, as a capability plugin for [Spacedrive](https://github.com/spacedriveapp/spacedrive).

Content-addressed chunks served over the Iroh endpoint Spacedrive already opens, a global
holder index that records who is believed to hold what and on what evidence, and coverage and
endangerment numbers computed against a pack's real chunk list rather than against whatever
happens to be in the evidence table.

> **Status: experimental.** This is a working plugin, gated behind a Cargo feature, with a gate
> that runs two real daemons over a real socket. It is not upstream and it is not in
> Spacedrive's release builds.

## Why this is a plugin and not a fork

The swarm was originally added straight to core, where disabling it was a runtime boolean that
removed the handler but not the advertised ALPN — a peer still saw the protocol on the wire. The
fix was structural: the plugin is a Cargo feature, so a build without it contains no swarm code,
no swarm tables, no swarm ALPN, and no `archive.*` actions at all.

That is also why this repository is small. **Everything that is genuinely the swarm lives here**
(~3,600 lines, with its history). Everything that is *Spacedrive's* — the endpoint builder, the
action registry, the migration list — is a patch you apply, about 350 lines across 16 files. The
plugin does not fork Spacedrive; it installs into it.

This repository is an extracted subtree: the commits are the real ones, filtered to the plugin's
own paths. `UPSTREAM-README.md` is Spacedrive's README, kept because it was the root file of the
tree this was cut from.

## What it provides

Eight actions, reachable from `sd-cli` and every other client:

| action | what it answers |
|---|---|
| `archive.add` | ingest a file into the content-addressed store and index its chunks |
| `archive.pack` | publish a pack's chunk list, so coverage has a denominator |
| `archive.coverage` | how much of a pack is safe, in basis points, under a replica policy |
| `archive.endangered` | the specific chunks below the holder floor — what a sweep must fix |
| `archive.holders` | which peers are believed to hold what, and on what evidence |
| `archive.fetch` | fetch a chunk by cid from a peer, verifying the hash |
| `archive.pull` | pull a whole pack, several chunks at a time |
| `archive.orphans` | reconcile the index against disk. **Reports; never deletes.** |

There is no GC and no delete, deliberately. A preservation tool that can delete is a different
risk class from one that reports.

## Install

Requires a Spacedrive checkout at or near `7638d9e3c` (upstream `main`, 2026-12-08).

```sh
# inside your Spacedrive checkout
git apply --check ../spacedrive-swarm/install/spacedrive-swarm.patch   # verify first
git apply            ../spacedrive-swarm/install/spacedrive-swarm.patch

# copy the plugin itself into core
cp -r ../spacedrive-swarm/core/src/service/swarm        core/src/service/
cp -r ../spacedrive-swarm/core/src/ops/archive          core/src/ops/
cp -r ../spacedrive-swarm/core/src/plugins/swarm        core/src/plugins/
cp    ../spacedrive-swarm/core/src/domain/swarm.rs      core/src/domain/
cp    ../spacedrive-swarm/core/src/service/network/protocol/chunk_swarm.rs \
      core/src/service/network/protocol/
cp    ../spacedrive-swarm/core/src/infra/db/entities/{chunk_location,pack_chunk,swarm_chunk}.rs \
      core/src/infra/db/entities/
cp    ../spacedrive-swarm/scripts/swarm-two-daemon-check.sh scripts/
```

The last line is the one that needs care. A checkout **without** a capability registry has no
`core/src/plugins/mod.rs`, so copy the one from this repository — it declares the module tree and
registers the swarm. A checkout that **has** one already does not need the copy: add
`v.push(&swarm::SWARM);` to its `registry()` and leave its `Plugin` trait alone. Replacing a
registry other plugins use would silently unregister them.

**Verified**, on a pristine `upstream/main` at `7638d9e3c`:

```
$ git apply --check install/spacedrive-swarm.patch   # exits 0
$ # ...copy the files as above...
$ cargo build -p sd-core --lib --features swarm      # exit 0
$ cargo build -p sd-core --lib                       # exit 0
```

The patch is 17 files, +351/−12: the `swarm` feature, the ALPN, the action registration, the CLI
subcommand, the entity and migration wiring, and the config field. It does not touch any of the
plugin's own files, so the two halves can be updated independently — which is also how the one
bug this had was found: `AppConfig` gained a `swarm` field and the test helper's literal was not
in the patch, so an installed checkout failed with `E0063: missing field swarm` until
`core/src/testing/integration_utils.rs` was added to it.

## Build

The swarm is **off by default**, like every other heavy subsystem in Spacedrive:

```sh
cargo build -p sd-core                                     # upstream Spacedrive: no swarm
cargo build -p sd-server -p sd-cli --features sd-server/swarm,sd-cli/swarm   # with the swarm
```

`sd-cli plugins` tells you which build you have:

```
$ sd-cli plugins
Capability plugins in this binary (1):
  swarm
    Content-addressed chunks shared over the paired Iroh endpoint, ...
    owns 2 migration(s)
```

A build without the feature prints `No capability plugins are compiled into this binary.`

## Verify

The gate runs two real daemons on loopback with two data directories and two Iroh endpoints, and
checks that B's fetched bytes hash to the cid B asked for. It is the only test that crosses a
socket; every other swarm test drives the handler over a duplex pipe.

```sh
./scripts/swarm-two-daemon-check.sh
```

Expected: **11 PASS / 0 FAIL / exit 0**, ending with

```
--- A7 PASS: with the swarm off the action refuses by name
```

The gate **refuses to run** against a binary built without the feature rather than passing
vacuously:

```
FAIL: REFUSING: sd-cli was built without the swarm feature (no `archive` command).
```

That refusal exists because a gate that skips is worse than no gate.

## Design notes worth knowing before you rely on it

**A holder is an Iroh node id, not a device uuid.** The node id is what signed the connection
the bytes arrived on, so it is the one identity a holder cannot forge. A device uuid only exists
once devices are paired, and a swarm that refused to count an unpaired holder would report every
chunk as held by nobody — measured: with the uuid column, a successful fetch from an unpaired
peer recorded nothing at all.

**Coverage's denominator comes from the pack, never from the evidence table.** `holders_for`
returns only chunks somebody is believed to hold, so using its length as a denominator reports
`coverage_bp == COMPLETE` for a pack that is 90 % gone. Measured, before it was fixed: a pack of
ten chunks with one holder read 100 %. A metric that reads 100 % while the pack is dying is
worse than no metric, because an operator acts on it.

**Evidence is `observed` or `announced`, and only `observed` counts.** Observed means this node
received bytes that hashed correctly from that peer. Announced means the peer said so.

**Known limitation — evidence goes stale.** A holder that serves a chunk and then deletes it
keeps its `observed` row indefinitely, so coverage overstates preservation. This is staleness,
not forgery: the row was true when written. The fix is re-verification (`archive.coverage
--reverify` plus separate `verified_chunks` / `claimed_chunks` in the default output), designed
but not implemented. Until then, treat a coverage number covering a remote holder as a claim with
a timestamp attached, not a guarantee.

## Licensing

Apache-2.0, matching Spacedrive. The plugin is original work; Spacedrive itself is not
redistributed here — only a patch against it, applied to a checkout you obtained yourself under
its own licence.