# Installing this plugin into a Spacedrive checkout

Two things have to happen: the plugin's own files are copied in, and Spacedrive's core is
wired to reach them. The second is `spacedrive-swarm.patch`.

## Why a patch and not a submodule

A submodule needs a path Spacedrive's `Cargo.toml` can point at, and the swarm is not a crate of
its own — it is modules *inside* `sd-core`, because it uses `CoreContext`, the action registry
and the entity layer directly. Turning it into a separate crate would mean publishing those as a
library first, which is a much larger change than this plugin.

So the split is: the plugin's files live here and are copied in; the wiring that Spacedrive must
own is a patch. That keeps the diff to *Spacedrive's* files small (16 files, ~350 lines) and
reviewable, and it keeps the plugin's ~3,600 lines in one place with their history, instead of
scattered through a fork where nobody can find what the swarm actually is.

## Applying

```sh
cd /path/to/spacedrive
git apply --check /path/to/spacedrive-swarm/install/spacedrive-swarm.patch
git apply         /path/to/spacedrive-swarm/install/spacedrive-swarm.patch
```

Then copy the plugin files in — see the README's Install section for the exact list.

## What the patch changes

| file | why |
|---|---|
| `core/Cargo.toml` | declares the `swarm` feature |
| `core/src/lib.rs` | constructs and registers the protocol handler, behind `#[cfg]` |
| `core/src/service/mod.rs` | `pub mod swarm;` |
| `core/src/service/network/protocol/mod.rs` | `pub mod chunk_swarm;` |
| `core/src/service/network/core/mod.rs` | advertises `SWARM_ALPN` in the endpoint's ALPN list |
| `core/src/service/network/core/event_loop.rs` | routes an incoming swarm stream to its handler |
| `core/src/ops/mod.rs` | `pub mod archive;` — the eight actions |
| `core/src/domain/mod.rs` | the `Evidence` enum |
| `core/src/infra/db/entities/mod.rs` | the three entities |
| `core/src/infra/db/migration/mod.rs` | chains the plugin's migrations after the core's |
| `core/src/config/app_config.rs` | `swarm.enabled`, `endangered_floor`, `parallel_peers` |
| `apps/cli/{Cargo.toml,src/main.rs,src/domains/mod.rs}` | the `archive` subcommand |
| `apps/server/Cargo.toml` | forwards the feature from the server binary |
| `apps/tauri/scripts/ensure-daemon-sidecar.sh` | defaults the packaged daemon to include it |

## The two half-switches, which are independent on purpose

- **Compile time** — is the plugin in the binary? Without the `swarm` feature: no actions, no
  tables, no ALPN, no config field.
- **Run time** — does this instance serve it? `swarm.enabled = false` removes the handler and
  refuses at the action boundary, naming the switch.

Neither substitutes for the other. A build without the feature has no field to set, which is the
honest behaviour: it should not offer a switch implying it can do something it cannot.

## Updating

Because the patch touches only Spacedrive's files and the copy touches only the plugin's, they
can move independently:

- plugin updated → re-copy its files, patch unchanged;
- Spacedrive moved → regenerate the patch (`git diff upstream/main <branch> -- <core files>`),
  re-verify with `git apply --check`, re-copy if the plugin's own files changed too.
