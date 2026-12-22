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

Both modes generate from the same action set, including the insurance-fund actions described [below](#insurance-fund-invariants). Extended mode runs longer sequences, so insurance configuration, accruals, withdrawals and covered cancels interleave with resolve, cancel, void and finalize in many more orders. A short local extended run is a quick way to soak the insurance paths before pushing:

```bash
FUZZ_MODE=extended cargo test --package xelma-contract --lib tests::fuzz_lifecycle -- --nocapture
```

The run prints an `Insurance action coverage` line showing how often each insurance path ran.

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

Cases 0 and 1 begin with a fixed prologue, `StageRound` then `VoidRound` for case 0 and `StageRound` then `FinalizeRound` for case 1, so every run reaches both success paths. Case 2's prologue (see below) also makes an early finalize and a late void, so the rejected paths are reached whatever the seed. The harness prints a `Dispute action coverage` line. In fast mode the test fails if any dispute path (staged, voided, finalized, rejected void, rejected finalize) was never exercised.

### Insurance-fund invariants

The insurance fund (`InsFundBal`) receives a share of every protocol fee and pays out in two ways: withdrawals through the governance dual-approval pipeline (`GovAction::WithdrawInsuranceFund`) and coverage on eligible cancellations. These actions exercise it:

| Action | What it does |
|---|---|
| `ConfigureInsurance { split_bps, coverage_bps, events_mask }` | Sets the fee split, the coverage rate and the eligible-event whitelist (bit `n` whitelists `InsuranceEvent` discriminant `n`). Out-of-range values are generated on purpose. If no protocol fee is set, it first seeds one (500 bps) in storage. The public fee setter is timelocked, and `tests/insurance.rs` seeds the fee the same way. |
| `AccrueViaResolve { up_amount, down_amount, price_up }` | Stages a funded round, then closes its dispute window and finalizes it in the same step, so its fee is collected and split into the fund. |
| `AttemptWithdraw { authorized, actor_idx, amount_bps, overdraw }` | Withdraws from the fund to a harness user. The first call installs a second governor (`set_gov_approver`). With `authorized = false`, an outsider tries to propose, approve and execute, and the admin tries the direct single-key `withdraw_insurance_fund`. With `authorized = true`, one governor proposes and the other approves and executes. The amount is `amount_bps` of the fund, or more than the fund holds with `overdraw`. |
| `CancelRound { reason }` | Cancels the active round with reason 0 (generic) or 1 to 3 (oracle outage, oracle deviation, fallback refund). Reasons 1 to 3 pay coverage when the matching event is whitelisted and `coverage_bps > 0`. |

Once a governor is installed, the single-key `pause_contract` and `unpause_contract` are refused, so `TogglePause` switches to governance `PauseProtocol` / `UnpauseProtocol`.

The harness keeps a per-run ledger of the fund. `accrued` is the sum of fee-split credits, `withdrawn` is the sum of successful dual-control withdrawals and `paid_out` is the sum of coverage paid on cancels. After every step it checks:

10. **Insurance Fund Solvency**: `0 <= fund == accrued - withdrawn - paid_out <= accrued - withdrawn`. The fund may only fall through a withdrawal or a coverage payout that the action verified. A fall of any other kind fails the run.
11. **Insurance Split Accrual**: any credit to the fund fits within the split of the fee collected in that step: `Δfund * 10_000 <= (Δtreasury + Δfund) * split_bps`, and a credit with the split at 0 fails. `AccrueViaResolve` collects exactly one fee, so it must credit exactly `floor(fee * split_bps / 10_000)`.
12. **Insurance Withdrawal Dual-Control**: an outsider's propose, approve and execute each fail with `GovUnauthorized`. The direct `withdraw_insurance_fund` also fails with `GovUnauthorized` once a governor is installed. In every one of these cases the fund and the recipient stay unchanged. A proposal cannot be executed before the second governor approves it, and its proposer cannot approve it. Both attempts fail with `GovInvalidState`. An approved withdrawal moves exactly `amount` from the fund to the recipient and marks the proposal `Executed`. If `amount` exceeds the fund, it fails with `InsuranceInsufficientFund` and changes nothing.
13. **Insurance Payout Solvency**: a cancel pays coverage only on success, for a whitelisted reason with `coverage_bps > 0`. The payout is never more than the fund held or more than `pot * coverage_bps / 10_000`.
14. **Insurance Config Bounds**: a split above `MAX_INSURANCE_SPLIT_BPS` (50%) or coverage above `MAX_INSURANCE_COVERAGE_BPS` (100%) fails with `InsuranceInvalidSplit`. While the contract is paused, every insurance setter fails with `ContractPaused`. A rejected setter leaves its value unchanged.

Case 2 begins with a fixed prologue that runs every insurance path in order:

1. An invalid `ConfigureInsurance`, then a valid one.
2. A staged round, with an early finalize (rejected), a late void (rejected) and a finalize that accrues.
3. `AccrueViaResolve`.
4. An unauthorized withdrawal, an overdrawn one and a successful dual-control withdrawal.
5. A round that is cancelled with a whitelisted reason, which pays coverage.

In fast mode the test fails if any of these paths was never exercised: configured, invalid config rejected, accrual, exact accrual, unauthorized rejected, withdrawal, overdraw rejected and payout.

---

## Extending the Harness

- **Adding New Actions**: Add a variant to `LifecycleAction` in `contracts/src/tests/fuzz_lifecycle.rs`, update `action_generator()`, and handle execution in `run_sequence()`.
- **Adding New Invariants**: Implement assertion logic inside the action execution loop in `run_sequence()`. Report violations with the `fail(invariant, diff)` closure so the seed and trace are included.
