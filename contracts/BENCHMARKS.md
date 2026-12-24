# Performance Benchmarks & Regression Guardrails

This crate ships a gas/cost benchmark suite that measures the host
CPU-instruction and memory cost of the critical contract paths and gates them
against a documented ceiling, so performance drift is caught early.

Benchmarks live in [`src/tests/cost_benchmarks.rs`](src/tests/cost_benchmarks.rs).

## Covered paths

| Path                | Benchmark                      |
| ------------------- | ------------------------------ |
| `create_round`      | `bench_cost_create_round`      |
| `place_bet`         | `bench_cost_place_bet`         |
| precision submit    | `bench_cost_precision_submit`  |
| `resolve_round`     | `bench_cost_resolve_round`     |
| `claim_winnings`    | `bench_cost_claim_winnings`    |
| `cash_out_early`    | `bench_cost_cash_out_early`    |
| `claim_many` (N=10) | `bench_cost_claim_many_n10`    |
| `claim_many` (N=50) | `bench_cost_claim_many_max_cap_n50` |
| leaderboard update  | `bench_cost_leaderboard_update_at_limit` |
| season reset        | `bench_cost_season_reset_at_limit`       |
| leaderboard read    | `bench_cost_leaderboard_full_page_read_at_limit` |

## Running locally

```bash
cargo test --package xelma-contract cost_benchmarks -- --nocapture
```

The `--nocapture` flag prints a `[bench]` line per path with the measured CPU
instructions and memory bytes, e.g.:

```text
[bench] create_round             cpu=      ...... mem=      ......
[bench] place_bet                cpu=      ...... mem=      ......
```

## Baselines and tolerances

Each path is asserted to stay within the **standard Soroban per-transaction
resource budget** (`100,000,000` CPU instructions and `100 MiB` memory). This
is a hard guardrail: a path that exceeds it would fail on-chain. The benchmark
output records the actual per-path cost.

To tighten the guardrail toward true regression detection:

1. Run the suite with `--nocapture` on a clean `main`.
2. Record the printed `cpu`/`mem` numbers below as the baseline.
3. Lower the `*_CPU_MAX` / `*_MEM_MAX` constants in `cost_benchmarks.rs` to
   `baseline × tolerance` (a 15–25% tolerance absorbs allocator/host jitter).
4. Update this table in the same PR that changes the constants.

| Path                    | Baseline CPU | Baseline MEM | Captured on |
| ----------------------- | ------------ | ------------ | ----------- |
| create_round            | _record_     | _record_     | _date/sha_  |
| place_bet               | _record_     | _record_     | _date/sha_  |
| precision submit        | _record_     | _record_     | _date/sha_  |
| resolve_round           | _record_     | _record_     | _date/sha_  |
| claim_winnings          | _record_     | _record_     | _date/sha_  |
| cash_out_early          | _record_     | _record_     | _date/sha_  |
| claim_many (N=10)       | _record_     | _record_     | _date/sha_  |
| claim_many (N=50 cap)   | _record_     | _record_     | _date/sha_  |
| leaderboard update      | _record_     | _record_     | _date/sha_  |
| season reset            | _record_     | _record_     | _date/sha_  |
| leaderboard read        | _record_     | _record_     | _date/sha_  |

The three leaderboard rows are generated at the hard cap of 100 entries by
`bench_cost_leaderboard_update_at_limit`, `bench_cost_season_reset_at_limit`,
and `bench_cost_leaderboard_full_page_read_at_limit`. Their companion guard
tests require update and reset CPU consumption to remain below 50% of the
Soroban transaction budget.

The `cash_out_early` row exercises a configured 10% early-exit penalty during
the Running phase. The `claim_many` rows use fixed batch sizes N=10 and
N=MAX_CLAIM_BATCH_SIZE (50); the benchmark seeds pending winnings directly so
the measurement isolates the batch claim loop. All three assert the same
per-transaction CPU and memory ceilings as the other paths.

CI publishes the untruncated measurements for every test in this module in
its `cost-benchmarks` artifact (the `cost_benchmarks` filter includes the new
`cash_out_early` and `claim_many` benchmark names); copy those values here
only from a green run on the same SDK version.

## CI integration

The CI `rust-test` job runs the full workspace test suite (which includes these
benchmarks, so a breach fails the build) and additionally runs a dedicated
`Benchmark report` step with `--nocapture` to surface the measured cost numbers
in the workflow logs for drift review.
