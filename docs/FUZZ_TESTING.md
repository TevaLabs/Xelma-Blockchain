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

### Protocol-fee timelock actions & invariants

`set_protocol_fee_bps` schedules a `ConfigChangeKind::ProtocolFeeBps` update behind the `CONFIG_TIMELOCK_LEDGERS` (`1_440`-ledger) delay rather than taking effect immediately. The harness maintains a shadow timelock model (`FeeTimelockShadow`: `active_bps` and `pending`) across both `FUZZ_MODE=fast` and `FUZZ_MODE=extended` using these generator actions and weights:

| Action | Weight | What it does |
|---|---|---|
| `SetFeeBps { bps }` | `3` | Calls `set_protocol_fee_bps` (`schedule_protocol_fee_bps`) with valid rates (`None`, `1`, `100`, `500`, `MAX_PROTOCOL_FEE_BPS = 1_000`) and out-of-range rates (`0`, `1_001`, `10_001`, `u32::MAX`). |
| `ApplyFeeBps { early }` | `3` | Calls `apply_scheduled_changes(ConfigChangeKind::ProtocolFeeBps)`. When `early == false` and a change is pending, advances the ledger to `activation_ledger` first; when `early == true`, calls at the current ledger. |
| `CancelFeeBps` | `2` | Calls `cancel_config_change(ConfigChangeKind::ProtocolFeeBps)` in empty, open, paused, and post-activation states. |
| `AdvanceLedger { ledgers }` | `2` | Interleaves ledger sequence advances (`1`, `5`, `50`, `720`, `1_440` ledgers) with lifecycle and timelock operations. |
| `UnauthorizedFeeBps { cancel }` | `1` | Exercises a non-admin caller via `env.mock_auths` against `set_protocol_fee_bps` or `cancel_config_change` and asserts no state change. |

Case 2 opens with a deterministic fee-timelock prologue (`SetFeeBps` out-of-range -> valid `SetFeeBps` -> duplicate `SetFeeBps` -> early `ApplyFeeBps` -> `StageRound` + `FinalizeRound` while pending -> `ApplyFeeBps` -> `SetFeeBps` + `CancelFeeBps` -> `UnauthorizedFeeBps`), and fast mode asserts `Fee timelock coverage` reaches every transition. After every relevant step, the harness checks:

10. **Active Fee Immutability**: `get_protocol_fee_bps()` never changes except through a successful `apply_scheduled_changes` after `CONFIG_TIMELOCK_LEDGERS`.
11. **Timelocked Apply Commit**: a successful `apply_scheduled_changes` sets active `ProtocolFeeBps` to the previously pending value and clears `PendingConfigChange(ProtocolFeeBps)`.
12. **Timelocked Cancel Isolation**: a successful `cancel_config_change` (before `activation_ledger`) clears `PendingConfigChange(ProtocolFeeBps)` and leaves the active fee unchanged; calling after `activation_ledger` fails with `RoundNotCancellable` and leaves state unchanged.
13. **Empty Apply/Cancel Are Inert**: calling `apply_scheduled_changes` or `cancel_config_change` with nothing pending fails without mutating balances, pending winnings, funds, or fee config.
14. **Early Apply Rejection**: calling `apply_scheduled_changes` before `activation_ledger` fails with `RoundNotEnded` and leaves state unchanged.
15. **Fee Bounds Enforcement**: out-of-range values (`Some(0)` and `> MAX_PROTOCOL_FEE_BPS`) fail with `InvalidProtocolFeeBps` and never become pending or active.
16. **Duplicate Schedule Rejection**: scheduling a fee change while one is already pending fails with `RoundAlreadyActive` and preserves the original pending entry.
17. **Settlement Uses Active Fee, Never Pending**: on every competitive UpDown settlement (`resolve_round` when `dispute_ledgers == 0` or `finalize_round` when staged), the collected fee (`Δtreasury + Δinsurance`) equals the pure reference fee for `active_bps`, never the unapplied pending value.
18. **Unauthorized Caller Rejection**: non-admin calls to `set_protocol_fee_bps` or `cancel_config_change` fail without altering balances, active fee, or pending fee state.

---

## Extending the Harness

- **Adding New Actions**: Add a variant to `LifecycleAction` in `contracts/src/tests/fuzz_lifecycle.rs`, update `action_generator()`, and handle execution in `run_sequence()`.
- **Adding New Invariants**: Implement assertion logic inside the action execution loop in `run_sequence()`. Report violations with the `fail(invariant, diff)` closure so the seed and trace are included.
