# Demo Scenario Pack — Xelma Protocol

A scripted, reproducible demo of the core prediction-market outcomes and
the early cash-out conservation path, designed for judges, reviewers, and operators who need fast proof of
correctness.

## Scenarios

| # | Scenario | Mode | Price Movement | Winner |
|---|----------|------|----------------|--------|
| 1 | **Up-Win** | Up/Down (mode 0) | Rises (1.5 → 1.65) | UP bettors split the DOWN pool |
| 2 | **Down-Win** | Up/Down (mode 0) | Falls (1.5 → 1.35) | DOWN bettors split the UP pool |
| 3 | **Precision-Tie** | Precision (mode 1) | Hits predicted price (1.55) | Both predict the same winning price → tie-split with remainder to first |
| 4 | **Multi-Feed-Quorum** | Up/Down (mode 0) | Rises (multi-feed median) | UP bettors win; settlement price is the quorum median of 3 feeds |
| 5 | **Early-Cashout** | Up/Down (mode 0) | n/a (one-sided after exit) | Alice exits mid-round: `cashout + forfeit == stake`; Bob refunded |

## Quick Start

```bash
# One command — builds WASM, starts local network, runs all scenarios
./scripts/demo_scenarios/run_all.sh

# Run a single scenario
./scripts/demo_scenarios/scenario_up_win.sh
./scripts/demo_scenarios/scenario_down_win.sh
./scripts/demo_scenarios/scenario_precision_tie.sh
./scripts/demo_scenarios/scenario_multi_feed.sh
./scripts/demo_scenarios/scenario_early_cashout.sh
```

## Prerequisites

- Stellar CLI (`stellar` ≥22.0, with `stellar container` support)
- Docker (running)
- `jq`
- Rust 1.94.0+ (for WASM build)

Verify:

```bash
stellar --version
docker info >/dev/null && echo "Docker OK"
jq --version
```

## What Each Scenario Asserts

### Up-Win (`scenario_up_win.sh`)

**Setup**: Alice bets 500 vXLM **UP**, Bob bets 300 vXLM **DOWN**.

**Expected payout**: Alice wins 800 vXLM (500 principal + 300 from Bob's pool).
Bob loses his 300 vXLM.

**Assertions**:
- `place_bet` emits `(bet, placed)` events for both users
- Alice's `pending_winnings` > 500 (principal + profit)
- Bob's `pending_winnings` == 0 (lost)
- Alice claims and her balance exceeds 1000 (initial mint)
- Round archive contains `Resolved` status
- Alice stats: `total_wins >= 1`
- Bob stats: `total_losses >= 1`

### Down-Win (`scenario_down_win.sh`)

**Setup**: Alice bets 400 vXLM **DOWN**, Bob bets 200 vXLM **UP**.

**Expected payout**: Alice wins 600 vXLM (400 principal + 200 from Bob's pool).
Bob loses his 200 vXLM.

**Assertions**:
- Protocol status transitions: `ClaimsOnly → Active → ClaimsOnly`
- Alice's `pending_winnings` > 400 (principal + profit)
- Bob's `pending_winnings` == 0 (lost)
- Pool stats query returns data (non-null)

### Precision-Tie (`scenario_precision_tie.sh`)

**Setup**: Both predict 1.55 @ 500 vXLM (Alice) and 300 vXLM (Bob).
Oracle resolves at 1.55 — both tie for closest.

**Expected payout**: Total pot = 800 vXLM. Split 400/400 (no remainder on
even split). First winner (by address sort order) gets dust if any.

**Assertions**:
- Round created with `mode == Precision`
- `place_precision_prediction` emits `(predict, price)` events
- `get_precision_predictions` returns both entries
- Both users have `pending_winnings > 0`
- Combined payout == total pot (800 vXLM) — fee disabled by default
- Pool stats report `precision_participant_count >= 2`

### Early-Cashout (`scenario_early_cashout.sh`)

**Setup**: Admin enables early cash-out with `set_early_cashout_bps --bps 500`
(5% penalty). Alice bets 500 vXLM **UP**, Bob bets 300 vXLM **DOWN**. Once
the round enters the Running phase (`bet_end_ledger <= ledger < end_ledger`),
Alice calls `cash_out_early`.

**Expected split** (`forfeit = stake * bps / 10_000`, `cashout = stake - forfeit`):

| Stake | Forfeit (→ fee treasury / insurance fund) | Cash-out (→ Alice's pending winnings) |
|-------|-------------------------------------------|---------------------------------------|
| 500 vXLM | 25 vXLM | 475 vXLM |

After the cash-out only Bob's DOWN position remains, so resolution takes the
one-sided path and refunds Bob his 300 vXLM. The 800 vXLM pot is fully
accounted for: 475 (Alice) + 25 (protocol) + 300 (Bob).

**Assertions**:
- `set_early_cashout_bps` emits `(config, ec_bps)`; `get_early_cashout_bps == 500`
- Round phase is `2` (Running) when the cash-out is submitted
- `cash_out_early` emits `(cashout, early)` carrying stake, cashout and forfeit
- Alice's `pending_winnings` rises by exactly the cash-out (475 vXLM); her
  balance is not credited directly
- `get_protocol_fee_treasury` + `get_insurance_fund_balance` rise by exactly
  the forfeit (25 vXLM)
- **Conservation**: `cashout + forfeit == stake`, with no dust lost
- `pool_up` drops by the full stake, `pool_down` unchanged
- `get_user_position` for Alice returns nothing; a second `cash_out_early` is rejected
- After `claim_winnings`, Alice's balance == starting balance − forfeit
- After resolution: `(pool, onesided)` and `(round, resolved)` events, Alice
  pending == 0, Bob pending == 300 vXLM (refund), and the archive shows
  `pool_up == 0`, `participant_count == 1`

**Timing**: `set_early_cashout_bps` takes effect immediately (it is not
timelocked). The bet and run windows *are* timelocked, so the scenario uses
the defaults (6-ledger betting window, 12-ledger round). It polls the ledger
every second and submits the cash-out as soon as `bet_end_ledger` is reached.
If the Running window has already passed, it fails with
`missed Running window`.

## Troubleshooting

| Symptom | Likely Cause | Fix |
|---------|-------------|-----|
| `stellar: command not found` | CLI not installed or not in PATH | Install [Stellar CLI](https://developers.stellar.org/docs/soroban/cli) |
| `stellar container start` fails | Docker not running | `docker info` — start Docker Desktop |
| Network container not healthy | RPC startup race | `SKIP_NETWORK_START=1 ./run_all.sh` after `stellar container start local` |
| `WASM not found` | Contract not built | `cd contracts && stellar contract build` |
| Deploy retries exhausted | RPC not ready after container start | Increase sleep in `lib.sh::start_network` or run `stellar network health --network local` manually |
| `FutureOracleData` error | Timestamp drift | The oracle payload timestamp uses a backdate margin; ensure your system clock is accurate |
| `OracleNonceReused` | Duplicate resolve call | Use a unique `nonce` per call; the demos use `nonce=1` per round |
| `ContractPaused` | Previous scenario left paused state | Run `run_all.sh` instead of individual scripts (each starts fresh) |
| `missed Running window` / `InvalidPhaseForCashout` (Early-Cashout) | Bets or RPC too slow for the 6-ledger Running window | Re-run on an idle local network; the window size comes from the timelocked `set_windows` config |
| `EarlyCashoutDisabled` | `set_early_cashout_bps` not applied | Check the admin call succeeded; `get_early_cashout_bps` must return a value from 1 to 1000 |

### Per-Scenario Debugging

Each scenario logs every step with the scenario name prefix:

```bash
◆ Up-Win :: Preflight
◆ Up-Win :: Starting local Soroban network
...
◆ Up-Win :: End-state assertions
  ✓ event 'bet','placed' found
  ✘ pending(GA...)=0 not greater than 500000000
```

The last line before failure pinpoints the exact assertion. Common failure
modes for judges:

1. **Balance assertions fail**: Check that `mint_initial` returned 1000 vXLM
   and that bet amounts do not exceed balance.
2. **Event not found**: Contract output format may change with Soroban SDK
   versions. Inspect raw output with `echo "$OUTPUT" | head -20`.
3. **Round phase wrong**: Local network ledger advances faster than wall
   clock; the `wait_for_round_end` loop should handle this. If phase is
   `3` (Resolvable) when expecting `1` (Betting), the round window is too
   short — increase `DEFAULT_RUN_WINDOW_LEDGERS` in `contract.rs`.

## Adding a New Scenario

1. Create `scripts/demo_scenarios/scenario_<name>.sh`
2. Source `lib.sh` at the top
3. Set `SCENARIO_NAME` and scenario-specific parameters
4. Use the lifecycle helpers: `preflight`, `start_network`, `create_identities`,
   `deploy_contract`, `initialize`, `mint_tokens`
5. Drive the round: `create_round`, place bets/predictions, `wait_for_round_end`,
   `resolve_with_oracle`
6. Assert end-state with `assert_*` helpers
7. Add to `run_all.sh` via the `run_scenario` function
8. Document it in the Scenarios table and "What Each Scenario Asserts" above

`scenario_early_cashout.sh` is a worked example of a scenario that must act
inside a specific round phase. It polls `stellar ledger latest` until it
reaches the phase window and fails clearly if the window was missed.

## Environment Reference

| Variable | Default | Description |
|----------|---------|-------------|
| `WASM_PATH` | `target/wasm32v1-none/release/xelma_contract.wasm` | Path to compiled WASM |
| `SKIP_NETWORK_START` | `0` | Set to `1` if network container already running |
| `KEEP_NETWORK` | `0` | Set to `1` to keep container alive after exit (single-scenario) |
| `KEEP_NETWORK_AFTER` | `0` | `run_all.sh` only: set to `1` to leave container running after all scenarios |
| `NETWORK` | `local` | Stellar network name |

## Design Notes

- **Deterministic addresses**: Each run generates fresh Stellar keys, so
  address ordering used in Precision remainder policy is reproducible per run.
- **No protocol fee by default**: Fee bps is `None` (disabled). If an admin
  sets a fee in a modified test, the combined-payout assertion in
  Precision-Tie adjusts gracefully (warns on mismatch but does not fail).
- **One-shot nonce**: Each resolution uses `nonce=1` (unique per round because
  round IDs are monotonic). Multi-resolve scenarios would cycle nonces.
