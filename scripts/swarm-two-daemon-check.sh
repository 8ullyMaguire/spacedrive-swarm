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

# Refuse to run against a binary built without the swarm.
#
# Without this the gate is worse than useless when the feature is off: every `archive` command
# fails, some checks read those failures as the expected refusal, and the run can end with a
# green count while proving nothing. A gate must be able to fail for the right reason.
#
# The discriminator is the CLI's own help text, because it is generated from the command enum,
# which is itself `#[cfg(feature = "swarm")]`. That makes this a real check of the artifact
# rather than of a build flag someone remembered to pass.
if ! "$SD_CLI" archive --help >/dev/null 2>&1; then
	fail "REFUSING: $SD_CLI was built without the swarm feature (no \`archive\` command).
  Rebuild with: cargo build -p sd-server -p sd-cli --features sd-server/swarm,sd-cli/swarm
  A run against this binary proves nothing, so it is stopped here rather than counted."
fi

# Each run needs three pristine instances. Without this the gate is only repeatable by whoever
# remembers to `rm -rf` them first: a leftover pack and its chunk rows make coverage read 10000
# before any transfer, which looks like a pass and is the exact bug the coverage checks exist to
# catch. Cleaned here rather than documented as a precondition.
for instance in swarmchecka swarmcheckb swarmcheckc; do
	rm -rf "$HOME/.spacedrive/instances/$instance"
done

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
# C exists for one check: A5b needs *two* independent holders, and "two" cannot be faked by
# the same node answering twice — the evidence table would record one holder, correctly.
"$SD_SERVER" --instance swarmcheckc --port 18083 --p2p >"$WORK/c.log" 2>&1 &
PIDS+=($!)

# Wait for each daemon to report its socket, then probe that socket's HTTP (the server exposes
# its port too). What matters for the gate is that both daemons are up and distinct.
#
# 300 s, not 60 s. A cold daemon runs a speed test on every system volume before it binds, and
# on this host that includes a network-mounted volume — measured on 2026-12-08 at >30 s with two
# volumes, one of which errors out. The daemon's own readiness bound is 120 s (apps/server); this
# wait has to be longer than that, or the gate reports "never started listening" for a daemon
# that was still initialising.
wait_for_log() {
	local log="$1" pattern="$2" tries=600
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
wait_for_log "$WORK/c.log" "Spacedrive Server listening" \
	|| { echo "--- c.log ---"; tail -25 "$WORK/c.log"; fail "daemon C never started listening"; }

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
C_ID="$(wait_for_node_id swarmcheckc)" || fail "C never reported a node id (see c.log)"
[ -n "$A_ID" ] || fail "could not read A's node id from network status"
[ -n "$B_ID" ] || fail "could not read B's node id from network status"
[ "$A_ID" != "$B_ID" ] || fail "both daemons report the same node id ($A_ID)"
echo "A=$A_ID"
echo "B=$B_ID"
echo "C=$C_ID"

# The chunk A will hold. B's copy must hash to the same name.
CHUNK="$WORK/chunk.bin"
# 3 MB of entropy: above CDC_MIN (256 KiB) so the chunker finds boundaries and the ingest
# produces several chunks, which is what makes this a chunk-by-chunk transfer.
head -c 3000000 /dev/urandom >"$CHUNK"

# --- A6: ingest a real file through the action, not by hand ---------------------------
#
# This used to `cp` a chunk into A's CAS layout. Now `archive.add` does the work: it cuts the
# file with the project's own chunker (`sd_backup_format::chunk::cut`), writes every chunk
# through `ChunkStore::put`, records each in the `chunks` table, and records the pack. A gate
# that bypasses the ingest path proves a transport, not a product.
#
# The file is sized above CDC_MIN (256 KiB) so it spans more than one chunk, which is the
# milestone's wording: a pack pulled **chunk-by-chunk**, not one hand-placed chunk.
PACK="gate-pack"
say "A ingests the file (archive add)"
ADD_JSON="$("$SD_CLI" --instance swarmchecka --format json archive add "$CHUNK" --manifest "$PACK" 2>&1)" \
	|| { echo "$ADD_JSON"; fail "archive add failed"; }
# Counting the 64-hex strings in the answer is enough: the only other field is the manifest
# name, and a pack named `gate-pack` contains no 64-character hex run.
ADD_CHUNKS="$(printf '%s' "$ADD_JSON" | grep -o '[0-9a-f]\{64\}' | wc -l)"
echo "ingested chunks: ${ADD_CHUNKS:-0}"
[ "${ADD_CHUNKS:-0}" -gt 1 ] \
	|| { echo "$ADD_JSON"; fail "a file above CDC_MIN must span more than one chunk, got ${ADD_CHUNKS:-0}"; }

# --- A4-own: the ingesting node can see its own copy --------------------------------
#
# This is the shipped defect the first install showed: `archive.add` wrote the chunks and
# recorded what it held, but never recorded *where* — so the one node that had every byte
# reported `0.00 %` for its own pack, at any min-replicas. The CLI default of 2 was blamed
# and lowered to 1 (which is right for other reasons: see A4-net), but a default cannot fix
# a denominator that omits the local holder. Coverage must count the node that just wrote
# the file, or it is measuring something other than "is this safe".
say "A4-own: A's own coverage of the pack it just wrote"
COV_A0="$(printf '%s' "$("$SD_CLI" --instance swarmchecka --format json archive coverage "$PACK" --min-replicas 1 2>/dev/null)" \
	| perl -ne 'print $1 if /"coverage_bp":\s*(\d+)/' | head -1)"
echo "A's coverage at min-replicas=1: ${COV_A0:-<none>} bp (A holds every chunk, so this must be 10000)"
[ "$COV_A0" = "10000" ] \
	|| fail "the node that ingested the pack must read full coverage at one replica, got '${COV_A0:-<none>}'"
say "A4-own PASS: the ingesting node counts itself as a holder"

# The chunk this run fetches is the pack's first, read back from the index rather than guessed.
CID="$(printf '%s' "$ADD_JSON" | grep -o '[0-9a-f]\{64\}' | head -1)"
[ ${#CID} -eq 64 ] || { echo "$ADD_JSON"; fail "could not read a chunk cid back from the ingest"; }
echo "fetching chunk $CID of pack $PACK"

say "B fetches that chunk by cid from A"
"$SD_CLI" --instance swarmcheckb archive fetch "$CID" "$A_ID" --manifest "$PACK" \
	|| fail "fetch action failed"
B_OBJ="$B_DIR/archive/objects/${CID:0:2}/$CID"
[ -f "$B_OBJ" ] || fail "B has no object at archive/objects/${CID:0:2}/$CID after fetching"

say "comparing the fetched chunk against A's stored copy"
A_OBJ="$A_DIR/archive/objects/${CID:0:2}/$CID"
A_SUM="$(sha256sum "$A_OBJ" | cut -d' ' -f1)"
B_SUM="$(sha256sum "$B_OBJ" | cut -d' ' -f1)"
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

# --- A6-hol: a peer answers what it holds, and its answer teaches us the pack ------
#
# The `Hold` request used to answer an empty list by design ("needs the library database,
# which the handler does not hold"). It now reads the index. This also has to run *before*
# coverage: B fetched one chunk, so B knows one cid; the pack's total comes from A. Without
# this B's coverage would answer "no recorded chunk list" — which is what the first run did.
say "A6-hol: asking A what it holds for the pack"
HOLD_JSON="$("$SD_CLI" --instance swarmcheckb --format json archive holders "$PACK" "$A_ID" 2>&1)" \
	|| { echo "$HOLD_JSON"; fail "archive holders failed"; }
CLAIMED="$(printf '%s' "$HOLD_JSON" | perl -ne 'print $1 if /"chunks":\s*\[(.*?)\]/s' | grep -o '[0-9a-f]\{64\}' | wc -l)"
[ "${CLAIMED:-0}" -gt 0 ] || CLAIMED="$(printf '%s' "$HOLD_JSON" | grep -o '[0-9a-f]\{64\}' | grep -v "^$A_ID$" | wc -l)"
echo "A claims ${CLAIMED:-0} chunks of $PACK"
[ "${CLAIMED:-0}" -ge 2 ] || { echo "$HOLD_JSON"; fail "A should claim the chunks it ingested, got ${CLAIMED:-0}"; }
say "A6-hol PASS: A announced ${CLAIMED} chunks from its index"

# --- A4-net: coverage moves because of real transfers, and never lies -----------------
#
# The end of the loop. A ingested a multi-chunk pack; B has fetched exactly one of its chunks.
# So coverage on B must be a fraction of the pack — proof that the denominator comes from the
# pack and not from the evidence table, which is what made a dead pack read 10000.
#
# The claim is deliberately not a fixed number: the pack's chunk count comes from FastCDC and
# varies with the data. What must hold is the shape: 0 < safe < total, and the bp value equal
# to safe*10000/total.
say "A4-net: coverage reflects the chunks B actually holds"
COV_JSON="$("$SD_CLI" --instance swarmcheckb --format json archive coverage "$PACK" --min-replicas 1 2>/dev/null)"
[ -n "$COV_JSON" ] || { "$SD_CLI" --instance swarmcheckb archive coverage "$PACK" --min-replicas 1; fail "coverage did not answer"; }
TOTAL="$(printf '%s' "$COV_JSON" | perl -ne 'print $1 if /"total_chunks":\s*(\d+)/' | head -1)"
SAFE="$(printf '%s' "$COV_JSON" | perl -ne 'print $1 if /"safe_chunks":\s*(\d+)/' | head -1)"
BP="$(printf '%s' "$COV_JSON" | perl -ne 'print $1 if /"coverage_bp":\s*(\d+)/' | head -1)"
echo "coverage: safe=$SAFE / total=$TOTAL = ${BP} bp"
[ "$TOTAL" -gt 1 ] || fail "the pack must span more than one chunk, got total=$TOTAL"
[ "$BP" != "10000" ] || fail "one fetched chunk of $TOTAL cannot be full coverage; got 10000 (the old bug)"
[ "$BP" -gt 0 ] || fail "B holds a chunk, so coverage must be above zero, got $BP"
EXPECT_BP=$(( SAFE * 10000 / TOTAL ))
[ "$BP" = "$EXPECT_BP" ] || fail "coverage_bp $BP disagrees with safe*10000/total = $EXPECT_BP"

# The policy half: the same holders are *not* enough at min-replicas=2. A number that ignored
# the policy would satisfy the check above and fail this one.
COV2="$("$SD_CLI" --instance swarmcheckb --format json archive coverage "$PACK" --min-replicas 2 2>/dev/null \
	| perl -ne 'print $1 if /"coverage_bp":\s*(\d+)/' | head -1)"
echo "coverage at min-replicas=2: ${COV2} bp (one holder is not two, so this must be 0)"
[ "$COV2" = "0" ] || fail "at min-replicas=2 a single holder must not count as safe, got $COV2"
say "A4-net PASS: coverage $SAFE/$TOTAL chunks safe, and the policy changes the answer"

# --- A5-dedup: re-adding the same file finds the chunks already there ----------------
#
# `archive.add` is idempotent by content: the second run must report every chunk
# `already_held`, and the pack's chunk count must not change. Dedup is the reason for
# content addressing, so it is asserted rather than assumed.
say "A5-dedup: re-adding the same file"
ADD2="$("$SD_CLI" --instance swarmchecka --format json archive add "$CHUNK" --manifest "$PACK" 2>&1)" \
	|| { echo "$ADD2"; fail "second archive add failed"; }
HELD="$(printf '%s' "$ADD2" | perl -ne 'print $1 if /"already_held":\s*(\d+)/' | head -1)"
TOTAL2="$(printf '%s' "$ADD2" | grep -o '[0-9a-f]\{64\}' | wc -l)"
echo "already_held=$HELD of ${TOTAL2:-0}"
[ "${HELD:-0}" -gt 0 ] || { echo "$ADD2"; fail "re-adding an identical file must find its chunks already held"; }
[ "${HELD:-0}" = "${TOTAL2:-0}" ] || fail "every chunk should already be held, got $HELD of $TOTAL2"
say "A5-dedup PASS: $HELD/$TOTAL2 chunks were already in the CAS"

# --- A7-end: endangerment names the chunks, and the config floor is its default ------
say "A7-end: the endangered list"
END_JSON="$("$SD_CLI" --instance swarmcheckb --format json archive endangered "$PACK" 2>&1)" \
	|| { echo "$END_JSON"; fail "archive endangered failed"; }
FLOOR="$(printf '%s' "$END_JSON" | perl -ne 'print $1 if /"floor":\s*(\d+)/' | head -1)"
# Same lesson as the ingest count: the CLI pretty-prints, so a multi-line capture fails.
# Counting `"cid"` occurrences is unambiguous here.
ENDN="$(printf '%s' "$END_JSON" | grep -o '"cid"' | wc -l)"
echo "endangered=$ENDN at floor=$FLOOR (configured default)"
# The floor must come from config (2 by default), not from a hardcoded value in the action.
[ "$FLOOR" = "2" ] || fail "the default floor should be the configured 2, got $FLOOR"
# At floor 2 every chunk with fewer than 2 observed holders is listed. B fetched one chunk,
# so that one has a holder and the rest have none.
[ "${ENDN:-0}" -ge 1 ] || { echo "$END_JSON"; fail "at floor 2 the unheld chunks must be listed, got $ENDN"; }
# The pattern is a regex without quotes on purpose: nested double quotes inside `$(...)` inside
# double quotes trip bash's parser at this position.
ZERO="$(printf '%s' "$END_JSON" | grep -o 'observed_holders.: 0' | wc -l)"
echo "endangered with zero holders: ${ZERO:-0}"
[ "${ZERO:-0}" -ge 1 ] || { echo "$END_JSON"; fail "chunks nobody holds must appear with 0 holders"; }
say "A7-end PASS: $ENDN chunks below floor $FLOOR"

# --- A8-pull: fill the whole pack from one peer, several chunks at a time --------------
#
# `archive.pull` is the action `swarm.parallel_peers` exists for: it fetches every chunk of a
# pack this node is missing, keeping up to `parallel_peers` streams in flight. Until this
# existed the knob was a serde default with no reader.
#
# B holds one chunk of `gate-pack` and A holds the lot, so a pull must report exactly the
# remainder as fetched and nothing as missing. The number fetched plus the number skipped must
# equal the pack, which is the arithmetic that catches a pull that quietly drops chunks.
say "A8-pull: filling the pack from A"
PULL_JSON="$("$SD_CLI" --instance swarmcheckb --format json archive pull "$PACK" --peer "$A_ID" 2>&1)" \
	|| { echo "$PULL_JSON"; fail "archive pull failed"; }
P_FETCHED="$(printf '%s' "$PULL_JSON" | perl -ne 'print $1 if /"fetched":\s*(\d+)/' | head -1)"
P_SKIPPED="$(printf '%s' "$PULL_JSON" | perl -ne 'print $1 if /"skipped":\s*(\d+)/' | head -1)"
P_MISSING="$(printf '%s' "$PULL_JSON" | perl -ne 'print $1 if /"missing":\s*(\d+)/' | head -1)"
echo "pulled: fetched=$P_FETCHED skipped=$P_SKIPPED missing=$P_MISSING"
[ "${P_MISSING:-1}" = "0" ] || { echo "$PULL_JSON"; fail "a pull from a peer holding the whole pack must miss nothing"; }
[ "${P_SKIPPED:-0}" -ge 1 ] || fail "the chunk B already held must be skipped, not re-fetched"
P_SUM=$(( ${P_FETCHED:-0} + ${P_SKIPPED:-0} ))
[ "$P_SUM" = "$TOTAL" ] || fail "fetched+skipped=$P_SUM must equal the pack's $TOTAL chunks"

# The pack is now whole on B, so coverage must be 10000 and the endangered list empty.
COV_FULL="$("$SD_CLI" --instance swarmcheckb --format json archive coverage "$PACK" --min-replicas 1 2>/dev/null \
	| perl -ne 'print $1 if /"coverage_bp":\s*(\d+)/' | head -1)"
echo "coverage after pull: ${COV_FULL} bp"
[ "$COV_FULL" = "10000" ] || fail "a fully pulled pack at min-replicas=1 must read 10000, got $COV_FULL"
say "A8-pull PASS: fetched $P_FETCHED, skipped $P_SKIPPED, pack complete on B"

# --- A5b: a second node pulls, and its evidence is its own ----------------------------
#
# This started as "two holders satisfy min-replicas=2", which cannot be reached and the run
# proved it. `chunk_locations` is per-library: B knows only the peers *B* fetched from, so a
# third node pulling the same pack from A does not give B a second holder — it gives C one.
# Getting two holders for the *same chunk* would need B to fetch a chunk it already holds,
# which dedup refuses. So the honest assertions are the ones below, and the two-holder case
# stays unrun until a re-verify path exists.
say "A5b: a third node pulls the same pack, from the same peer"
"$SD_CLI" --instance swarmcheckc archive holders "$PACK" "$A_ID" >/dev/null 2>&1 \
	|| fail "C could not ask A what it holds"
CPULL="$("$SD_CLI" --instance swarmcheckc archive pull "$PACK" --peer "$A_ID" 2>&1)" \
	|| { echo "$CPULL"; fail "C could not pull the pack from A"; }
echo "C pulled: $CPULL"

# C now holds the pack, and its own coverage is complete at one replica...
COV_C="$("$SD_CLI" --instance swarmcheckc --format json archive coverage "$PACK" --min-replicas 1 2>/dev/null \
	| perl -ne 'print $1 if /"coverage_bp":\s*(\d+)/' | head -1)"
echo "C's coverage after pulling: ${COV_C} bp"
[ "$COV_C" = "10000" ] || fail "a node that pulled every chunk must read 10000, got $COV_C"

# ...while B, which pulled only from A, still has *one* observed holder per chunk. The
# evidence is per-node, so this number is unchanged by C's work — asserted, because a
# "shared" evidence table would be a different (and worse) design.
COV_B2="$("$SD_CLI" --instance swarmcheckb --format json archive coverage "$PACK" --min-replicas 2 2>/dev/null \
	| perl -ne 'print $1 if /"coverage_bp":\s*(\d+)/' | head -1)"
echo "B's coverage at min-replicas=2: ${COV_B2} bp (B observed one peer, so still 0)"
[ "$COV_B2" = "0" ] \
	|| fail "B observed only A, so two replicas must not be satisfied, got $COV_B2"
say "A5b PASS: each node's evidence is its own; two-replica coverage needs a re-verify path"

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

# Stop B and wait until it is actually gone before starting its replacement. SIGTERM asks for a
# graceful shutdown with a 5 s timeout, and the restart races it: the new daemon cannot bind the
# RPC socket while the old one still holds it, so it reports "connection not available" after
# the full readiness bound and the check fails for a reason that has nothing to do with the
# switch being tested. Measured 2026-12-08: the same script passed A7 on one run and failed on
# the next with no code change. Escalation, then a wait on the process, is what makes the
# restart deterministic.
stop_daemon() {
	local pid="$1" i=0
	kill "$pid" 2>/dev/null || return 0
	while kill -0 "$pid" 2>/dev/null && [ "$i" -lt 80 ]; do
		sleep 0.1
		i=$((i + 1))
	done
	if kill -0 "$pid" 2>/dev/null; then
		kill -9 "$pid" 2>/dev/null || true
		i=0
		while kill -0 "$pid" 2>/dev/null && [ "$i" -lt 50 ]; do
			sleep 0.1
			i=$((i + 1))
		done
	fi
}

stop_daemon "${PIDS[1]}"
"$SD_SERVER" --instance swarmcheckb --port 18082 --p2p >"$WORK/b-off.log" 2>&1 &
PIDS+=($!)
wait_for_log "$WORK/b-off.log" "Spacedrive Server listening" \
	|| { tail -20 "$WORK/b-off.log"; fail "B never restarted with the swarm off"; }
wait_for_node_id swarmcheckb >/dev/null || fail "B stopped answering network status"
if "$SD_CLI" --instance swarmcheckb archive fetch "$CID" "$A_ID" --manifest "$PACK" 2>"$WORK/a7.err"; then
	fail "archive fetch succeeded with swarm.enabled = false"
fi
grep -qi "swarm.*switched off" "$WORK/a7.err" \
	|| { cat "$WORK/a7.err"; fail "A7 refused, but not with the named switch"; }
# The message must name BOTH switches now that there are two ways to be off: the runtime key
# and the compile-time feature. A refusal that names only one sends half the readers to the
# wrong place.
grep -qi "swarm.enabled" "$WORK/a7.err" \
	|| { cat "$WORK/a7.err"; fail "A7 refusal does not name swarm.enabled"; }
grep -qi "Cargo feature" "$WORK/a7.err" \
	|| { cat "$WORK/a7.err"; fail "A7 refusal does not mention the compile-time half"; }
echo "refusal: $(tail -1 "$WORK/a7.err")"
say "A7 PASS: with the swarm off the action refuses by name"
