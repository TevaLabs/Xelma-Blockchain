# Protocol Lifecycle Property-Based Fuzz Testing

This document details the property-based fuzz testing harness (`contracts/src/tests/fuzz_lifecycle.rs`) designed to validate core protocol invariants across randomized, multi-step lifecycle operation sequences.

---

## Execution Modes

The fuzz harness supports two execution modes controlled via the `FUZZ_MODE` environment variable:

### 1. Fast Mode (Default for PR CI)
Optimized for rapid feedback in standard pull request CI runs. Runs 15 sequences of up to 20 actions. Unless `SEED` is set, the base seed is pinned (`FAST_MODE_BASE_SEED`), so every PR runs the same sequences.

```bash
FUZZ_MODE=fast cargo test --package xelma-contract --lib tests::fuzz_lifecycle
```

### 2. Extended Mode (Nightly & Local Stress Testing)
Runs 100 sequences of up to 60 actions for deep state exploration. Unless `SEED` is set, the base seed is random and printed at the start of the run. This mode runs automatically every night via [.github/workflows/nightly-fuzz-extended.yml](../.github/workflows/nightly-fuzz-extended.yml) or on manual `workflow_dispatch`.

```bash
FUZZ_MODE=extended cargo test --package xelma-contract --lib tests::fuzz_lifecycle
```

---

## Failure Reproduction & Seed Replay

Every run prints its base seed. Case `n` uses seed `base_seed + n`, and each case runs in a fresh `Env`. When an invariant is violated, the harness reports the mode, the case index and seed, a ready-made replay command, the failing step, the violated invariant and the full action trace:

```text
================ PROPERTY FUZZ INVARIANT VIOLATION ================
Mode: extended
Case: 7
Seed: 1847291048298 (replay: SEED=1847291048291 CASE=7 FUZZ_MODE=extended cargo test --package xelma-contract --lib tests::fuzz_lifecycle -- --nocapture)
Failing Step Index: 12
Violated Invariant: Void Refund Conservation
Failed Action: VoidRound { pick: 0, late: false }
State Diagnostic:
round 3: pot=150000000 refunded=149999999 before=Totals { .. } after=Totals { .. } still_staged=false archived_voided=true
Action Trace History: [...]
===================================================================
```

To replay the failing case exactly, pass the base seed as `SEED` and the case index as `CASE`. Only that case runs:

```bash
SEED=1847291048291 CASE=7 FUZZ_MODE=extended cargo test --package xelma-contract --lib tests::fuzz_lifecycle -- --nocapture
```

Setting `SEED` alone reruns the whole batch from that base seed.

### Structured failure artifact (`target/fuzz_last_failure.json`)

On any invariant violation the harness **also** writes a structured JSON artifact
to `<repo-root>/target/fuzz_last_failure.json` before panicking. This makes the
repro seed, case index and action trace available even when the test panics
without creating any `target/fuzz_*.log` file. The nightly workflow uploads this
path on every run (`if: always()`), so it is present on forced failures too.

Artifact shape:

```json
{
  "mode": "extended",
  "case": 7,
  "base_seed": 1847291048291,
  "seed": 1847291048298,
  "failing_step_index": 12,
  "violated_invariant": "Asset Conservation",
  "failed_action": "PlaceBet { user_idx: 1, amount: 50000000, side: Up }",
  "diagnostic": "Conservation Leak: accounted=50000001, total_minted=50000000",
  "action_trace": ["CreateRound { start_price: 20000000 }", "..."],
  "replay_command": "SEED=1847291048291 CASE=7 FUZZ_MODE=extended cargo test --package xelma-contract --lib tests::fuzz_lifecycle -- --nocapture"
}
```

#### Downloading the artifact from CI

1. Open the **Nightly Extended Fuzzing** workflow run (Actions tab, or a manual
   `workflow_dispatch` run).
2. Under **Artifacts**, download `fuzz-extended-logs`.
3. Extract it and open `fuzz_last_failure.json`.
4. Copy the `base_seed` and `case` fields (or run `replay_command` verbatim).

#### Replaying locally

```bash
# Use the mode, base seed and case from the artifact
SEED=<base_seed from fuzz_last_failure.json> CASE=<case from artifact> \
  FUZZ_MODE=<mode from artifact> \
  cargo test --package xelma-contract --lib tests::fuzz_lifecycle -- --nocapture
```

The same `SEED` and `CASE` reproduce the same action sequence deterministically.
If the failure was found locally, the file is already at
`target/fuzz_last_failure.json` in the repository root.

---

## Core Invariants Enforced

1. **Asset Conservation**:
   `total_user_balances + total_pending_winnings + protocol_fee_treasury + insurance_fund + active_round_pot + staged_dispute_pots <= total_minted_tokens`.
   Staged dispute pots are the pots of resolved rounds whose outcome is still held in the dispute window.
2. **Non-Negative Balances**:
   Every user's balance and pending winnings remain $\ge 0$.
3. **Treasury Fee Consistency**:
   The protocol fee treasury, the insurance fund and the staged pots stay $\ge 0$.
4. **Round Lifecycle Finality**:
   When no round is active, attempting to place a bet fails cleanly without mutating user balances or contract state.
5. **Claim Protection & Idempotency**:
   Calling `claim_winnings` for a user with 0 pending winnings yields `0` payout and leaves user balance unchanged.

### Dispute-window invariants

Each harness instance enables a 5-ledger dispute window (`set_dispute_ledgers(5)`) before any action runs, so resolutions are staged as a `PendingOutcome` rather than settled at once. These actions exercise the dispute window:

| Action | What it does |
|---|---|
| `StageRound` | Mints two users, opens a round, bets both sides and resolves it, so the round is staged. |
| `SetDisputeLedgers { ledgers }` | Reconfigures the window: `0` disables staging, and values above `MAX_DISPUTE_LEDGERS` must be rejected. |
| `VoidRound { pick, late }` | Voids a staged round. With `late`, the ledger first moves to the deadline, where voiding must fail. |
| `FinalizeRound { pick, early }` | Finalizes a staged round. Without `early`, the ledger first moves to the deadline. With `early`, it is called inside the window, where it must fail. |

The harness checks these invariants after every dispute action:

6. **Void Refund Conservation**: a successful `void_round` credits exactly the staged pot to pending winnings. The treasury, the insurance fund and wallet balances do not change. The staged outcome is removed and the round is archived as `Voided`. A void inside an open window on an unpaused contract must succeed.
7. **Finalize Credit Conservation**: a successful `finalize_round` satisfies `pot - participants <= Δpending + Δtreasury + Δinsurance <= pot`, because floor division can leave at most one stroop per winner unallocated. Wallet balances do not change and the staged outcome is removed.
8. **Rejected Dispute Actions Are Inert**: a void at or after the deadline, a finalize before it, a call while paused, or a call on an unknown round fails without changing any balance, pending amount, fund or staged outcome. A dispute call can only succeed on the side of the deadline that allows it.
9. **Dispute Window Bounds**: `set_dispute_ledgers` above `MAX_DISPUTE_LEDGERS` is rejected and leaves the window unchanged.

Cases 0 and 1 begin with a fixed prologue, `StageRound` then `VoidRound` for case 0 and `StageRound` then `FinalizeRound` for case 1, so every run reaches both success paths. The harness prints a `Dispute action coverage` line. In fast mode the test fails if any dispute path (staged, voided, finalized, rejected void, rejected finalize) was never exercised.

---

## Extending the Harness

- **Adding New Actions**: Add a variant to `LifecycleAction` in `contracts/src/tests/fuzz_lifecycle.rs`, update `action_generator()`, and handle execution in `run_sequence()`.
- **Adding New Invariants**: Implement assertion logic inside the action execution loop in `run_sequence()`. Report violations with the `fail(invariant, diff)` closure so the seed and trace are included.
