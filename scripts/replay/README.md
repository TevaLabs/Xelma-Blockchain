# Deterministic Round Replay (Issue #369)

Offline tooling to recompute Xelma round outcomes from a canonical input transcript.
Replay uses the same `settlement_math` code path as live settlement via the
`xelma-replay` workspace crate.

## Quick start

```bash
# Run all replay parity tests (golden + property)
cargo test -p xelma-replay

# Build the CLI
cargo build -p xelma-replay --release

# Verify a transcript (live == replay)
./scripts/replay/replay.sh replay-engine/fixtures/updown_resolve_golden.json

# Print transcript SHA-256 commitment
./scripts/replay/replay.sh --hash replay-engine/fixtures/updown_cancel.json
```

## Transcript schema (v1 and v2)

| Field | Description |
|-------|-------------|
| `schema_version` | `1` (legacy) or `2` (adds optional `cashouts`) |
| `mode` | `updown` or `precision` |
| `terminal` | `resolve`, `cancel`, `void`, `fallback_refund` |
| `fee_bps` | Optional protocol fee rate in basis points (`null` = no fee) |
| `fee_model` | Optional fallback fee model (`0` = FeeOnPot, `1` = FeeOnWinnings); omitted means `0` |
| `participants` | Sorted by ascending `index` (canonical ordering) |
| `cashouts` | Optional (v2) early cash-out actions in execution order: `{ "index", "penalty_bps" }` |
| `oracle` | Settlement price payload (`price`, `timestamp`, `round_id`, `nonce`) |
| `expected` | Live outcome captured at record time; replay must match |

Each participant row includes stake `amount`, optional UpDown `side_up`, and
commit/reveal fields (`revealed`, `predicted_price`, optional `commit_hash_hex`).

Early cash-out transcripts (schema v2) list each exiting participant's
`index` and the `penalty_bps` applied when `cash_out_early` ran. Replay
derives `forfeit = stake * penalty_bps / 10_000` and `cashout = stake - forfeit`,
credits the forfeit into `total_fee`, removes the full stake from that side's
pool, and settles the remaining active participants. The cash-out payout is
reported under `payouts` with outcome `refund`. Omitted/empty `cashouts` keeps
legacy transcripts byte-for-byte unchanged for hashing.

## Terminal paths

- **resolve** — runs `compute_updown_payouts` or `compute_precision_payouts`
- **cancel** / **void** — full stake refund (`void` outcome)
- **fallback_refund** — full refund when `participant_count < min_participants`

## Mismatch diagnostics

When verification fails, the CLI prints field-level diffs (`archive_status`,
`total_fee`, per-participant `payout` / `outcome`).

## Hash commitments

`transcript_commitment_hex` SHA-256-hashes the canonical JSON encoding. Use
`--hash` to obtain an audit anchor without re-running settlement math.

## Regenerating fixtures

Golden fixtures are plain JSON; edit the **input** fields (`participants`,
pools, `fee_bps`/`fee_model`, `cashouts`, terminal path) and refresh
`expected` from the replay engine, then verify parity and determinism:

```bash
# 1. Produce the replay outcome for the edited fixture and copy its
#    archive_status / total_fee / payouts into the fixture's "expected" block.
cargo run -q -p xelma-replay --bin xelma-replay -- --replay \
  replay-engine/fixtures/updown_fee_on_winnings.json

# 2. Verify live == replay and all golden/property tests.
cargo test -p xelma-replay -- --nocapture

# 3. Confirm the commitment hash is stable across runs and record it if needed.
./scripts/replay/replay.sh --hash replay-engine/fixtures/updown_fee_on_winnings.json
./scripts/replay/replay.sh --hash replay-engine/fixtures/updown_fee_on_winnings.json
```

`updown_fee_on_winnings.json` pins the unequal-pool worked example in
[`docs/FEE_MODEL.md`](../../docs/FEE_MODEL.md) (`FeeOnWinnings` taxes only the
losing pool). `updown_cashout_early_resolve.json` pins an early cash-out
followed by normal settlement with conservation checked over cash-out payout +
forfeit + remaining payouts.

## Shared arithmetic (single source of truth)

`contracts/src/math_common.rs` is the **single source of truth** for checked
payout arithmetic used by both live settlement and replay. The copy at
`replay-engine/src/math_common.rs` MUST stay byte-for-byte identical; CI runs
`scripts/check_math_common_sync.sh` and fails on any drift. After editing the
canonical file, resynchronize with:

```bash
cp contracts/src/math_common.rs replay-engine/src/math_common.rs
bash scripts/check_math_common_sync.sh
```

## Layout

```
replay-engine/          Rust crate (transcript, hash, engine, tests)
replay-engine/fixtures/ Golden transcripts
scripts/replay/         Shell wrapper + this README
```
