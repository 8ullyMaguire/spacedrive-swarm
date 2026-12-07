#!/usr/bin/env bash
# Two-daemon swarm check on loopback: A holds a chunk, B fetches it by cid, B's bytes must
# be identical to A's.
#
# This is gate A2-net. It exists because every other swarm test drives the handler through a
# duplex pipe, which proves the handler and the frame codec and nothing about Iroh carrying
# the stream. This script is the part that crosses a real socket.
#
# One host, two daemons, two data dirs, two Iroh endpoints. Iroh does relay-assisted NAT
# traversal, but two endpoints on one machine reach each other directly over loopback, so no
# relay is required for the gate to be meaningful.
#
# Usage: scripts/swarm-two-daemon-check.sh
# Exit 0 only when B's stored bytes hash to the cid B asked for, and they equal A's chunk.

set -uo pipefail

REPO="$(cd "$(dirname "$0")/.." && pwd)"
# The binaries are wherever cargo put them. A global `target-dir` in ~/.cargo/config.toml is
# common (this host has one), so guessing `$REPO/target/debug` fails for a reason that has
# nothing to do with the swarm. Ask cargo, and fall back to the two conventional locations.
TARGET_DIR="$(cd "$REPO" && cargo metadata --format-version 1 --no-deps 2>/dev/null \
	| sed -n 's/.*"target_directory":"\([^"]*\)".*/\1/p' | head -1)"
BIN="${TARGET_DIR:-$REPO/target}/debug"
SD_SERVER="${SD_SERVER:-$BIN/sd-server}"
SD_CLI="${SD_CLI:-$BIN/sd-cli}"

WORK="$(mktemp -d "${TMPDIR:-/tmp}/swarm-2node.XXXXXX")"
A_DIR="$WORK/a"
B_DIR="$WORK/b"
mkdir -p "$A_DIR" "$B_DIR"

PIDS=()
cleanup() {
	# Kill both daemons and drop the temp dirs. Never leave a daemon behind: a stray one holds
	# a port and an Iroh identity, and the next run then fails for the wrong reason.
	for pid in "${PIDS[@]:-}"; do
		[ -n "${pid:-}" ] && kill "$pid" 2>/dev/null
	done
	wait 2>/dev/null
	[ "${KEEP:-0}" = "1" ] || rm -rf "$WORK"
}
trap cleanup EXIT

fail() { echo "FAIL: $*" >&2; exit 1; }
say() { echo "--- $*"; }

[ -x "$SD_SERVER" ] || fail "no sd-server at $SD_SERVER (cargo build -p sd-server)"
[ -x "$SD_CLI" ] || fail "no sd-cli at $SD_CLI (cargo build -p sd-cli)"

say "booting daemons"
# Two daemons on one host need two daemon *instances*, not two ports. Measured: `--port` moves
# only the HTTP port, while the RPC socket that the CLI and the web UI actually talk to is
# hardcoded to 127.0.0.1:6969 for the default instance — so the second daemon loses the race
# and every CLI call reaches the first one's data dir (its a.log says exactly that).
#
# `--instance <name>` is the project's own answer: sd_core_types::addr derives both
# `instances/<name>` under the data dir and a distinct socket port from the name. Every
# process that addresses an instance applies the same rule, the CLI included.
#
# `--port` is still needed in addition: `--instance` derives the RPC socket, but the HTTP
# listener defaults to 8080 for every instance, so the second daemon dies with
# `AddrInUse` after its RPC socket bound successfully. Two listeners, two namespaces.
#
# `--p2p` is a boolean flag (clap `bool`), so it takes no value: `--p2p true` is an
# "unexpected argument" error.
"$SD_SERVER" --instance swarmchecka --port 18081 --p2p >"$WORK/a.log" 2>&1 &
PIDS+=($!)
"$SD_SERVER" --instance swarmcheckb --port 18082 --p2p >"$WORK/b.log" 2>&1 &
PIDS+=($!)

# Wait for each daemon to report its socket, then probe that socket's HTTP (the server exposes
# its port too). What matters for the gate is that both daemons are up and distinct.
wait_for_log() {
	local log="$1" pattern="$2" tries=120
	for _ in $(seq 1 "$tries"); do
		grep -q "$pattern" "$log" 2>/dev/null && return 0
		sleep 0.5
	done
	return 1
}
wait_for_log "$WORK/a.log" "Spacedrive Server listening" \
	|| { echo "--- a.log ---"; tail -25 "$WORK/a.log"; fail "daemon A never started listening"; }
wait_for_log "$WORK/b.log" "Spacedrive Server listening" \
	|| { echo "--- b.log ---"; tail -25 "$WORK/b.log"; fail "daemon B never started listening"; }

# Each daemon prints the data dir it actually used; instance dirs are derived, so read them.
A_DIR="$(perl "$REPO/scripts/daemon-data-dir.pl" < "$WORK/a.log")"
B_DIR="$(perl "$REPO/scripts/daemon-data-dir.pl" < "$WORK/b.log")"
[ -n "$A_DIR" ] && [ -n "$B_DIR" ] || fail "could not read data dirs from the daemon logs"
[ "$A_DIR" != "$B_DIR" ] || fail "both daemons are using the same data dir ($A_DIR) — they are not isolated"
echo "A data dir: $A_DIR"
echo "B data dir: $B_DIR"
say "both daemons listening"

say "node ids"
# The CLI reaches a daemon through its data dir (Context carries data_dir + socket_addr), not
# through a port flag: `--data-dir` selects which daemon to talk to.
#
# Parsed from the human-readable form because that is what this command actually prints —
# measured, not assumed: `network status --json` still emits "Networking: running / Node ID:
# <hex>", so a JSON-shaped sed matches nothing.
node_id_of() {
	"$SD_CLI" --instance "$1" network status 2>/dev/null \
		| sed -n 's/^Node ID: *\([0-9a-f]\{64\}\)$/\1/p' | head -1
}

# `/health` answering does not mean the Iroh endpoint is up: the HTTP server binds first and
# networking is started alongside core. Measured — querying immediately returns "Networking:
# running" with no Node ID line, which reads exactly like a parse failure. Retry until the id
# appears rather than treating startup order as a bug.
wait_for_node_id() {
	local dir="$1" id="" tries=60
	for _ in $(seq 1 "$tries"); do
		id="$(node_id_of "$dir")"
		[ -n "$id" ] && { echo "$id"; return 0; }
		sleep 0.5
	done
	return 1
}

A_ID="$(wait_for_node_id swarmchecka)" || fail "A never reported a node id (see a.log)"
B_ID="$(wait_for_node_id swarmcheckb)" || fail "B never reported a node id (see b.log)"
[ -n "$A_ID" ] || fail "could not read A's node id from network status"
[ -n "$B_ID" ] || fail "could not read B's node id from network status"
[ "$A_ID" != "$B_ID" ] || fail "both daemons report the same node id ($A_ID)"
echo "A=$A_ID"
echo "B=$B_ID"

# The chunk A will hold. B's copy must hash to the same name.
CHUNK="$WORK/chunk.bin"
head -c 300000 /dev/urandom >"$CHUNK"
# The cid MUST come from the project's own hasher (`sd_backup_format::object::name_of`),
# not b3sum or a python module: those are second implementations of the naming rule, and a
# gate that names a chunk differently from the store proves nothing.
CID="$("$REPO/scripts/chunk-cid.sh" "$CHUNK")" || fail "chunk-cid.sh failed"
[ ${#CID} -eq 64 ] || fail "cid should be 64 hex chars, got '${CID}'"
echo "cid=$CID"

say "A ingests the chunk into its CAS"
# The swarm has no 'put from a local file' action yet — that is the ingest path, a separate
# task. This script therefore writes the chunk straight into A's CAS layout, which is
# <data>/archive/objects/<first 2 hex>/<cid>. Doing it by hand keeps this gate about the
# *network* rather than about an ingest action that does not exist.
#
# The two-character shard directory is not decoration: `ChunkStore::path_of` splits the cid
# and stores it under its own prefix, so a flat copy at <root>/<cid> is invisible to the
# handler, which reports "peer does not hold <cid>" for a file sitting right there. That
# mistake cost a run — the harness wrote a layout the store never reads.
A_OBJ="$A_DIR/archive/objects/${CID:0:2}/$CID"
mkdir -p "$(dirname "$A_OBJ")"
cp "$CHUNK" "$A_OBJ"
say "A holds $A_OBJ"

say "B fetches by cid from A"
PACK="gate-pack-$CID"
"$SD_CLI" --instance swarmcheckb archive fetch "$CID" "$A_ID" --manifest "$PACK" \
	|| fail "fetch action failed"
[ -f "$B_DIR/archive/objects/${CID:0:2}/$CID" ] || fail "B has no object at archive/objects/${CID:0:2}/$CID after fetching"

say "comparing bytes"
A_SUM="$(sha256sum "$CHUNK" | cut -d' ' -f1)"
B_SUM="$(sha256sum "$B_DIR/archive/objects/${CID:0:2}/$CID" | cut -d' ' -f1)"
echo "A sha256=$A_SUM"
echo "B sha256=$B_SUM"
[ "$A_SUM" = "$B_SUM" ] || fail "bytes differ across the two nodes"

say "A2-net PASS: B fetched $CID over Iroh with identical bytes"

# --- A3-net: a corrupted chunk is refused, not counted -------------------------------
#
# Corrupt A's copy after the successful fetch and ask again. The store verifies on read,
# so A should answer Missing rather than relay bytes whose name it can no longer honour.
# This is the property the whole design exists for, and it is a *live* claim: the fetch
# above proves the happy path, this one proves the refusal travels.
# --- A5-ev: a verified fetch records an observed location ------------------------------
#
# The reason `--manifest` exists. Before this, a fetch wrote bytes and recorded nothing, so
# coverage could never move because of network activity. `chunk_locations` must now carry
# (cid, A's device, this pack, 'observed').
say "A5-ev: checking that the fetch recorded an observed holder"
LIB_DB="$(find "$B_DIR/libraries" -name "*.db" -o -name "*.sqlite*" 2>/dev/null | head -1)"
if [ -n "$LIB_DB" ] && command -v sqlite3 >/dev/null 2>&1; then
	ROW="$(sqlite3 "$LIB_DB" "select cid, manifest, evidence from chunk_locations where cid='$CID'" 2>/dev/null | head -1)"
	echo "chunk_locations: ${ROW:-<none>}"
	case "$ROW" in
		*"$CID"*observed*) say "A5-ev PASS: a verified fetch recorded an observed holder" ;;
		*) fail "no observed location recorded for $CID (got '${ROW:-<none>}')" ;;
	esac
else
	echo "SKIP A5-ev: no library db at $B_DIR/libraries or no sqlite3"
fi

# --- A4-net: coverage moves because of a real transfer -------------------------------
#
# The end of the loop, and the one thing none of the earlier gates could show. Publish a
# 3-chunk pack on B (only one of its chunks is actually held by anybody), fetch that one from
# A, and watch coverage go from 0 to 3333 basis points — one chunk of three safe.
#
# 0 is the expected starting state and it must be 0, not 10000: that was the bug.
say "A4-net: publishing a 3-chunk pack and moving its coverage with one fetch"
COV_PACK="cov-pack-$CID"
OTHER1="$(printf 'a%.0s' {1..64})"
OTHER2="$(printf 'b%.0s' {1..64})"
# Give the other two chunks well-formed but distinct cids. They are never fetched, so they are
# "supposed to exist and nobody holds them" — exactly the case the old denominator dropped.
"$SD_CLI" --instance swarmcheckb archive pack "$COV_PACK" --cid "$CID" --cid "$OTHER1" --cid "$OTHER2" \
	|| fail "archive pack failed"
# --min-replicas 1 is stated explicitly: the policy is part of the question, and the default
# of 2 would make one holder "unsafe" and the expected number 0, which is a different claim.
COV0="$("$SD_CLI" --instance swarmcheckb --format json archive coverage "$COV_PACK" --min-replicas 1 2>/dev/null \
	| perl -ne 'print $1 if /"coverage_bp":\s*(\d+)/' | head -1)"
[ -n "$COV0" ] || { "$SD_CLI" --instance swarmcheckb archive coverage "$COV_PACK" --min-replicas 1; fail "coverage did not answer"; }
echo "coverage before fetch: ${COV0} bp"
[ "$COV0" = "0" ] || fail "a pack with no observed holders must be 0 bp, got $COV0 (the old bug read 10000)"

"$SD_CLI" --instance swarmcheckb archive fetch "$CID" "$A_ID" --manifest "$COV_PACK" \
	|| fail "fetch for coverage failed"
COV1="$("$SD_CLI" --instance swarmcheckb --format json archive coverage "$COV_PACK" --min-replicas 1 2>/dev/null \
	| perl -ne 'print $1 if /"coverage_bp":\s*(\d+)/' | head -1)"
echo "coverage after fetch:  ${COV1} bp (expect 3333: one of three chunks safe at min-replicas=1)"
[ "$COV1" = "3333" ] || fail "coverage should be 3333 bp after one of three chunks is held at min-replicas=1, got $COV1"

# And at the default policy of 2 the same pack is still 0: one holder is not two. Both numbers
# together are the proof that the policy drives the answer, not the holder count.
COV2="$("$SD_CLI" --instance swarmcheckb --format json archive coverage "$COV_PACK" --min-replicas 2 2>/dev/null \
	| perl -ne 'print $1 if /"coverage_bp":\s*(\d+)/' | head -1)"
echo "coverage at min-replicas=2: ${COV2} bp (expect 0: one holder is not two)"
[ "$COV2" = "0" ] || fail "at min-replicas=2 one holder must not count as safe, got $COV2"
say "A4-net PASS: coverage moved 0 -> 3333 because of a real transfer"

say "A3-net: corrupting A's copy and asking again"
printf 'corruption' >>"$A_OBJ"
B_OBJ="$B_DIR/archive/objects/${CID:0:2}/$CID"
BEFORE_SUM="$(sha256sum "$B_OBJ" | cut -d' ' -f1)"
if "$SD_CLI" --instance swarmcheckb archive fetch "$CID" "$A_ID" --manifest "$PACK" 2>"$WORK/a3.err"; then
	fail "A served a corrupted chunk instead of refusing it"
fi
grep -qi "does not hold\|corrupt\|mismatch" "$WORK/a3.err" \
	|| { cat "$WORK/a3.err"; fail "A3 failed, but not with a refusal we recognise"; }
AFTER_SUM="$(sha256sum "$B_OBJ" | cut -d' ' -f1)"
[ "$BEFORE_SUM" = "$AFTER_SUM" ] || fail "the refused fetch overwrote B's good copy"
echo "refusal: $(tail -1 "$WORK/a3.err")"
say "A3-net PASS: A refused corrupted bytes, B's stored copy untouched"

# --- A7: swarm.enabled = false refuses the action ------------------------------------
#
# Flip the switch in B's own config and restart it. The action door is the observable
# surface: with the swarm off, `archive fetch` must refuse by name rather than half-work.
# This cannot assert socket absence — the ALPN is advertised unconditionally because the
# endpoint is built before a config handle exists (see A7 in the plan) — so the assertion
# is deliberately about the action, which is what every client actually calls.
say "A7: switching the swarm off in B's config"
CFG="$B_DIR/spacedrive.json"
[ -f "$CFG" ] || fail "no config at $CFG"
python3 - "$CFG" <<'PYEOF'
import json, sys
path = sys.argv[1]
cfg = json.load(open(path))
cfg.setdefault("swarm", {})["enabled"] = False
json.dump(cfg, open(path, "w"), indent=2)
PYEOF
kill "${PIDS[1]}" 2>/dev/null || true
sleep 2
"$SD_SERVER" --instance swarmcheckb --port 18082 --p2p >"$WORK/b-off.log" 2>&1 &
PIDS+=($!)
wait_for_log "$WORK/b-off.log" "Spacedrive Server listening" \
	|| { tail -20 "$WORK/b-off.log"; fail "B never restarted with the swarm off"; }
wait_for_node_id swarmcheckb >/dev/null || fail "B stopped answering network status"
if "$SD_CLI" --instance swarmcheckb archive fetch "$CID" "$A_ID" --manifest "$PACK" 2>"$WORK/a7.err"; then
	fail "archive fetch succeeded with swarm.enabled = false"
fi
grep -qi "swarm is off" "$WORK/a7.err" \
	|| { cat "$WORK/a7.err"; fail "A7 refused, but not with the named switch"; }
echo "refusal: $(tail -1 "$WORK/a7.err")"
say "A7 PASS: with the swarm off the action refuses by name"
