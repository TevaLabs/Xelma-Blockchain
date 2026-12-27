# CEI Pattern Audit — XLM Prediction Market Contract

**Issue:** [#195](https://github.com/TevaLabs/Xelma-Blockchain/issues/195)  
**Audit date:** 2026-06-27  
**Reviewer:** Security maintainer (automated review + manual inspection)  
**Contract file:** `contracts/src/contract.rs`  
**Schema version at audit time:** 2  
**Soroban note:** Soroban's deterministic, single-tenant execution model eliminates classical EVM reentrancy via external calls, but CEI compliance remains critical to ensure consistent on-chain accounting across complex multi-step flows and future cross-contract interaction paths.

---

## What is CEI?

**Checks-Effects-Interactions (CEI)** is a state-ordering discipline:

1. **Checks** — Validate all preconditions (auth, paused guard, balances, timing).
2. **Effects** — Apply all state changes (storage writes, balance mutations, status flags).
3. **Interactions** — Emit events, call external contracts.

Violating CEI means that storage can be left in an intermediate/inconsistent state if an Interaction panics, or that an emitted event does not accurately reflect the final committed state.

---

## Audit Scope

All `pub fn` entrypoints in `contracts/src/contract.rs` that **mutate on-chain state**.

Read-only functions (`get_*`, `is_*`, `balance`) are excluded.

---

## Mutating Entrypoints — CEI Compliance Table

| # | Function | Auth | Checks | Effects | Interactions | CEI Status | Notes |
|---|---|---|---|---|---|---|---|
| 1 | `initialize` | admin | Schema not set, admin != oracle | Write Admin, Oracle, Paused, SchemaVersion, windows | None | PASS | One-time init guard is checked first |
| 2 | `migrate_schema_v1_to_v2` | admin | Schema version == 1, no active round | Write SchemaVersion | Emit `(schema, migrated)` | PASS | |
| 3 | `pause_contract` | admin | Schema OK | Write Paused=true | None | PASS | No interaction after effects |
| 4 | `unpause_contract` | admin | Schema OK | Write Paused=false | None | PASS | |
| 5 | `create_round` | admin | Schema OK, not paused, no active round, price bounds, mode valid | Write LastRoundId, ActiveRound | Emit `(round, created)` | PASS | All checks before all writes before event |
| 6 | `place_bet` | user | Schema OK, not paused, amount > 0, max stake, max exposure, mode == UpDown, bet window open, balance sufficient, no duplicate | Write balance, Position, RoundParticipants, ActiveRound (pool totals) | Emit `(bet, placed)` | PASS | |
| 7 | `place_precision_prediction` | user | Schema OK, not paused, amount > 0, max stake, price scale, max exposure, mode == Precision, bet window open, participant cap, balance sufficient, no duplicate | Write balance, PrecisionPosition, RoundParticipants | Emit `(predict, price)` | PASS | |
| 8 | `predict_price` | user | (delegates to `place_precision_prediction`) | (same as above) | (same as above) | PASS | Thin alias |
| 9 | `commit_prediction` | user | Not paused, non-zero commitment hash, amount > 0, max stake, max exposure, mode == Precision, bet window open, balance sufficient, no duplicate | Write balance, PrecisionCommitment, RoundParticipants | Emit `(commit, predict)` | PASS | All-zero hash → `InvalidCommitment` before writes |
| 10 | `reveal_prediction` | user | Not paused, salt entropy OK, mode == Precision, reveal window open, commitment exists, not already revealed, hash matches | Write commitment.revealed=true, PrecisionPosition | Emit `(reveal, predict)` | PASS | Weak salt → `InvalidSalt`; hash verified before any write |
| 11 | `resolve_round` | oracle | Schema OK, price != 0, not paused, active round exists, round_id matches, network_id matches, contract_addr matches, timestamp not future, not stale, deviation check, nonce not consumed, round has ended | Write ConsumedOracleNonce, OracleDeviationOverrideArmed (remove), pending winnings (N users), archived round, cleanup (N positions + participants + ActiveRound) | Emit `(round, summary)` or `(pool, onesided)` | PASS | Nonce is consumed (Effect) after all validation Checks but before winner accounting begins |
| 12 | `cancel_round` | admin | Schema OK, active round exists | Write pending winnings (refunds), archived round, RoundParticipants (remove), CancelledRound=true, ActiveRound (remove) | Emit `(round, summary)` | PASS | All state mutations complete before event |
| 13 | `claim_winnings` | user | Schema OK, not paused, pending > 0 | Remove PendingWinnings key, write new balance | Emit `(claim, winnings)` | PASS (fixed) | **CEI fix applied**: pending winnings slot now removed before balance is increased. See SR-2026-06-001. |
| 14 | `arm_oracle_deviation_override` | admin | Admin set, not paused | Write OracleDeviationOverrideArmed=true | None | PASS | No interaction after effect |
| 15 | `update_oracle_heartbeat` | oracle | Schema OK, status <= 2, oracle set | Write OracleHeartbeat record | Emit `(oracle, heartbeat)` | PASS | |
| 16 | `set_min_participants` | admin | Schema OK, not paused, value bounds | Write or remove MinParticipants | None | PASS | |
| 17 | `set_max_precision_participants` | admin | Not paused, value in 1..=10_000 | Write MaxPrecisionParticipants | None | PASS | |
| 18 | `schedule_windows` | admin | Schema OK, window bounds valid | Write PendingConfigChange(Windows) | None | PASS | |
| 19 | `schedule_max_stake` | admin | Schema OK, value bounds | Write PendingConfigChange(MaxStake) | None | PASS | |
| 20 | `schedule_max_user_exposure` | admin | Schema OK, value bounds | Write PendingConfigChange(MaxUserRoundExposure) | None | PASS | |
| 21 | `schedule_max_pending_winnings` | admin | Schema OK, value bounds | Write PendingConfigChange(MaxPendingWinnings) | None | PASS | |
| 22 | `schedule_oracle_stale_threshold` | admin | Schema OK, seconds in valid range | Write PendingConfigChange(OracleStaleThreshold) | None | PASS | |
| 23 | `schedule_oracle_deviation_bps` | admin | Schema OK, bps within bounds | Write PendingConfigChange(OracleMaxDeviationBps) | None | PASS | |
| 24 | `set_oracle_max_deviation_bps` | admin | (delegates to `schedule_oracle_deviation_bps`) | (same as above) | None | PASS | Thin alias |
| 25 | `set_oracle_stale_threshold` | admin | (delegates to `schedule_oracle_stale_threshold`) | (same as above) | None | PASS | Thin alias |
| 26 | `set_windows` | admin | (delegates to `schedule_windows`) | (same as above) | None | PASS | Thin alias |
| 27 | `set_max_stake` | admin | (delegates to `schedule_max_stake`) | (same as above) | None | PASS | Thin alias |
| 28 | `set_max_user_exposure` | admin | (delegates to `schedule_max_user_exposure`) | (same as above) | None | PASS | Thin alias |
| 29 | `set_max_pending_winnings` | admin | (delegates to `schedule_max_pending_winnings`) | (same as above) | None | PASS | Thin alias |
| 30 | `apply_scheduled_changes` | any | Schema OK, not paused, pending change exists, activation_ledger reached | Apply config payload (write actual config key), remove PendingConfigChange | Emit `(config, applied)` | PASS | |
| 31 | `cancel_config_change` | admin | Schema OK, not paused, pending change exists, activation ledger not yet reached | Remove PendingConfigChange | Emit `(config, cancel)` | PASS (fixed) | **CEI fix applied**: storage removal now occurs before event emission. See SR-2026-06-002. |
| 32 | `mint_initial` | none | Checks if user already minted (balance > 0) | Write balance | None | PASS | |

**Total mutating entrypoints audited: 32 (including aliases)**
**CEI violations found: 2**
**CEI violations fixed: 2**
**Remaining open items: 0**

---

## Real-Token Collateral Interaction Points (Issue #947)

When the admin sets a SEP-41 token with `set_collateral_token` (one-shot, only
before the first round), value enters and leaves the contract through token
`transfer` calls made by `StandardCollateralAdapter`. These are the only
**external cross-contract interactions** in the contract. Each one is placed
**after every check and storage effect** of its entrypoint and before the
final event. A rejected transfer (panic, trap or error inside the token
contract) is caught with `try_invoke_contract` and returned as
`CollateralTransferFailed` (103). Because the entrypoint then returns `Err`,
Soroban discards every storage write and event of the invocation, so a failed
transfer leaves no partial state.

In virtual mode (no token set, the default) none of these calls happen and
every path below behaves as before.

| Entrypoint | Effects committed first | Interaction (RealToken only) | Direction |
|---|---|---|---|
| `place_bet` | Position, RoundParticipants, pools, exposure (the internal balance is not debited) | `lock(user, amount)` | user → contract |
| `place_precision_prediction` / `predict_price` | PrecisionPosition, participants, pot | `lock(user, amount)` | user → contract |
| `commit_prediction` | PrecisionCommitment, pot | `lock(user, amount)` | user → contract |
| `claim_winnings` | PendingWinnings removed, stats/outcome updated (no internal credit) | `payout(user, pending)` | contract → user |
| `claim_many` | Same as `claim_winnings`, per round | `payout(user, pending)` per claimed round | contract → user |
| `withdraw_protocol_fee` | ProtocolFeeTreasury debited | `collect_fee(recipient, amount)` | contract → recipient |
| `execute_gov_proposal` (`WithdrawProtocolFee`) | ProtocolFeeTreasury debited | `collect_fee(recipient, amount)` | contract → recipient |
| `top_up_insurance_fund` | Insurance fund credited (no internal debit) | `lock(admin, amount)` | admin → contract |
| `withdraw_insurance_fund` / `execute_gov_proposal` (`WithdrawInsuranceFund`) | Insurance fund debited | `payout(recipient, amount)` | contract → recipient |
| `reclaim_expired_pending_winnings` | PendingWinnings and its timestamp removed | `payout(admin, pending)` | contract → admin |

Refunds from `cancel_round`, void and one-sided rounds, and early cash-outs all
accrue to `PendingWinnings`. Their tokens therefore leave through
`claim_winnings` / `claim_many` above; `cancel_round` itself makes no token
call. `mint_initial` only credits the internal ledger, which is unused in
RealToken mode.

**Tests** (`contracts/src/tests/collateral_real_token.rs`):

| Test | What it verifies |
|---|---|
| `virtual_mode_is_the_default` | No token set: internal balances behave as before |
| `real_token_bets_escrow_tokens_and_claims_pay_them_out` | Stakes move into escrow; claim pays out; a second claim is a no-op |
| `claim_many_pays_every_user_in_tokens` | Batch claim transfers per user |
| `precision_and_commit_paths_also_lock_tokens` | Precision and commit-reveal stakes are escrowed |
| `rejected_lock_reverts_the_bet_without_any_state_change` | Transfer fails mid-`place_bet` → `CollateralTransferFailed`, pools, positions and balances unchanged |
| `rejected_lock_on_a_failing_token_reverts_too` | Same with a token that rejects every transfer |
| `rejected_payout_keeps_pending_winnings_claimable` | Payout fails → PendingWinnings intact, claim succeeds after recovery |
| `protocol_fee_withdrawal_transfers_tokens_and_reverts_on_failure` | Treasury debit reverted when `collect_fee` fails |
| `insurance_top_up_and_withdrawal_move_tokens` | Insurance fund inflow and outflow in tokens |
| `rejected_insurance_transfers_revert_the_fund_update` | Fund credit or debit reverted when the transfer fails |
| `expired_pending_winnings_are_reclaimed_in_tokens` | Reclaim pays the admin in tokens |
| `collateral_token_is_one_shot_and_only_before_the_first_round` | `CollateralModeLocked` after the first set or after any round |

---

## Violations Fixed

### SR-2026-06-001 — `claim_winnings`: Effect ordering (Low, Mitigated → Hardened #260)

**Original issue:** Before the CEI fix, the balance was credited *before* the pending
winnings slot was removed, leaving a window where state was temporarily inconsistent.

**After first fix (issue #195):**
```rust
// EFFECT: remove the claim slot FIRST (prevents double-claim in future cross-contract paths)
env.storage().persistent().remove(&key);
// EFFECT: then credit the balance
Self::_set_balance(&env, user.clone(), new_balance);
// INTERACTION: event reflects committed state
env.events().publish(...);
```

**After hardening (issue #260):**
```rust
// ── Checks ────────────────────────────────────────────────────────────
_require_supported_schema(&env)?;
user.require_auth();
_ensure_not_paused(&env)?;  // rejects FullyPaused; allows Normal & ClaimsOnly

let key = DataKey::PendingWinnings(user.clone());
let pending: i128 = env.storage().persistent().get(&key).unwrap_or(0);

if pending == 0 { return Ok(0); }  // idempotent zero-pending fast path

let current_balance = balance(env.clone(), user.clone());
let new_balance = payout_add(current_balance, pending)?;  // overflow guard

// ── Effects ───────────────────────────────────────────────────────────
// 1. Remove the pending-winnings claim slot FIRST (prevent double-claim).
env.storage().persistent().remove(&key);

// 2. Credit the user balance only after the claim slot is cleared.
_set_balance(&env, user.clone(), new_balance);

// ── Interactions ──────────────────────────────────────────────────────
// Structured event: (user, amount_claimed, balance_before, balance_after)
env.events().publish(
    (symbol_short!("claim"), symbol_short!("winnings")),
    (user.clone(), pending, current_balance, new_balance),
);
```

**Key improvements in the hardened version (Issue #260):**

1. **Inline CEI documentation** — Every block (`Checks`, `Effects`, `Interactions`) is
   explicitly commented so reviewers can verify ordering at a glance.

2. **Richer structured event** — The event now emits the full 4-tuple
   `(user, amount_claimed, balance_before, balance_after)` so indexers can
   reconstruct the exact state transition without an extra balance read.

3. **Overflow-proof arithmetic** — `payout_add(current_balance, pending)` returns
   `PayoutOverflow` if the sum exceeds `i128::MAX`. No storage writes occur on
   overflow (all-or-nothing guarantee). Tested with:
   - `balance + pending` at the exact boundary `i128::MAX` (succeeds)
   - `balance + pending` at `i128::MAX + 1` (returns `PayoutOverflow`)
   - `i128::MAX + 0` = `i128::MAX` (succeeds with zero balance)
   - Repeat idempotency after a successful claim

4. **Mode compatibility** — The function uses `_ensure_not_paused()` which allows
   `Normal` (0) and `ClaimsOnly` (1) modes while rejecting `FullyPaused` (2).

**Risk level:** Low. Soroban's execution model does not currently support reentrancy
within a single invocation, but ordering the removal of the claim slot before crediting
the balance is the strictly correct CEI ordering and future-proofs the code against
cross-contract interaction paths.

---

### SR-2026-06-002 — `cancel_config_change`: Interaction before Effect (Low, Mitigated)

**Before fix:**
```rust
let cancelled_at = env.ledger().sequence();
// INTERACTION: event emitted while key still exists in storage
env.events().publish((symbol_short!("config"), symbol_short!("cancel")), (kind, cancelled_at));
// EFFECT: key removed (too late)
env.storage().persistent().remove(&key);
```

**After fix (CEI-correct):**
```rust
let cancelled_at = env.ledger().sequence();
// EFFECT: remove key first — committed state change
env.storage().persistent().remove(&key);
// INTERACTION: event emitted only after state is fully settled
env.events().publish((symbol_short!("config"), symbol_short!("cancel")), (kind, cancelled_at));
```

**Risk level:** Low. The event emission cannot reenter the contract in Soroban's model, but the prior ordering meant the emitted event did not accurately represent a completed state transition (the key was still present in storage at the moment the event fired). The fix ensures state is finalized before any observable side-effect.

---

## Tests (Updated for Issue #260 Hardening)

### CEI Ordering Tests (`contracts/src/tests/cei_ordering.rs`)

| Test | Entrypoint | What it verifies |
|---|---|---|
| `test_claim_winnings_cei_pending_cleared_after_claim` | `claim_winnings` | After a successful claim, the `PendingWinnings` slot is absent, balance reflects the credited amount, AND the structured event contains `(user, amount, balance_before, balance_after)` |
| `test_cancel_config_change_cei_key_removed_before_event` | `cancel_config_change` | After cancellation, the `PendingConfigChange` key is absent, the structured `(config, cancel)` event `(kind, cancelled_at)` is emitted, and a second cancellation attempt fails with `CommitmentNotFound` |
| `test_cancel_config_change_rejected_after_activation` | `cancel_config_change` | Cancellation is rejected once the activation ledger is reached |
| `test_claim_winnings_respects_runtime_mode` | `claim_winnings` | Claim succeeds in Normal and ClaimsOnly modes; rejected with `ContractPaused` in FullyPaused mode |

### Overflow Tests (`contracts/src/tests/overflow_tests.rs`)

| Test | What it verifies |
|---|---|
| `test_claim_winnings_happy_path` | Normal claim: pending winnings accumulate correctly, no overflow |
| `test_claim_winnings_overflow_returns_payout_overflow` | `pending = i128::MAX + balance = 1_000_0000000` → `PayoutOverflow`, storage unchanged |
| `test_claim_winnings_overflow_balance_at_max` | `balance = i128::MAX + pending = 1` → `PayoutOverflow`, storage unchanged |
| `test_claim_winnings_near_max_succeeds` | `balance = 0 + pending = i128::MAX` → success (boundary, no overflow) |
| `test_claim_winnings_boundary_max_exact` | `balance = i128::MAX - 100 + pending = 100` → success (exact i128::MAX) |
| `test_claim_winnings_boundary_max_minus_one` | `balance = 0 + pending = i128::MAX - 1` → success (i128::MAX - 1) |
| `test_claim_winnings_repeat_idempotent` | Second claim after successful claim returns 0, state unchanged |
| `test_claim_winnings_zero_pending_no_mutation` | Claim with zero pending returns 0 without any storage writes |
| `test_record_winnings_mul_overflow_returns_payout_overflow` | `amount * losing_pool` overflows → `PayoutOverflow` |
| `test_record_refunds_overflow_returns_payout_overflow` | Existing pending + refund overflows → `PayoutOverflow` |

### Event Coverage Tests (`contracts/src/tests/event_coverage.rs`)

| Test | What it verifies |
|---|---|
| `test_event_coverage_claim_winnings` | Updated to validate the 4-element structured event `(user, amount, balance_before, balance_after)` |

---

## CEI Guidelines for Future Entrypoints

When adding a new mutating entrypoint:

1. **Auth first.** Call `require_auth()` before reading state it should gatekeep.
2. **All checks before any writes.** No storage write should precede a check that could cause an early return — that leaves orphaned state.
3. **Remove/invalidate claim slots before crediting.** In any payout or claim flow, zero-out or remove the pending balance key before writing the new balance.
4. **Events last.** `env.events().publish(...)` is always the final statement before `Ok(())`.
5. **Nonce consumption is an Effect.** Mark/consume replay-guard keys after all validation checks but before winner accounting or balance updates.

---

*This document is linked from [`SECURITY_REVIEW.md`](../SECURITY_REVIEW.md) and satisfies the acceptance criteria for issue #195.*
