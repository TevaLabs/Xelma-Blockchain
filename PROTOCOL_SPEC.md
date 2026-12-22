# Xelma Protocol Specification

This document defines the protocol guarantees, trust boundaries, and test
coverage map for the Xelma Soroban prediction market contract. It is intended
for maintainers, auditors, oracle operators, indexer authors, and contributors.

The implementation reference is `contracts/src/contract.rs`; the canonical data
types and errors live in `contracts/src/types.rs` and `contracts/src/errors.rs`.

## Protocol Scope

Xelma is a virtual-token prediction market for XLM price movement. Users receive
one initial vXLM allocation, stake it into one active round, and later claim
pending winnings after oracle resolution or refund paths.

The contract supports two round modes:

| Mode | Value | Settlement rule |
|---|---:|---|
| Up/Down | `0` | Correct side receives stake plus a proportional share of the losing pool. Unchanged price refunds all participants. |
| Precision | `1` | Closest price prediction wins the pot. Ties split the pot evenly; deterministic remainder goes to the first winner in resolution order (see below). |

**Remainder ordering.** "Resolution order" means participants sorted by
`Address` ascending (ties broken lexicographically by the address's
underlying bytes — `common::sort_addresses`), not bet order or generation
order. `settlement.rs` sorts `RoundParticipants` this way before handing the
list to `settlement_math::compute_precision_payouts`, so among tied
winners, the indivisible remainder from splitting the pot always goes to
whichever tied winner has the lexicographically-lowest address — regardless
of stake size or who bet first. See
`contracts/test_vectors/settlement_math.json`'s `precision_remainder_ordering`
section for pure-math golden vectors (2/3/5-way ties, including one with an
unrevealed non-winner) and
`tests::resolution::precision::test_precision_remainder_goes_to_lexicographically_lowest_winner`
(plus its 3-way sibling) for the end-to-end contract-level proof with real
addresses.

### Precision commit-reveal (user-visible rules)

Precision rounds accept either a direct `place_precision_prediction` or a
commit-reveal flow (`commit_prediction` → `reveal_prediction`).

**Commitment format.** The on-chain commitment is a 32-byte SHA-256 digest:

```text
commitment = sha256( predicted_price.to_xdr() || salt.to_xdr() )
```

- The all-zero hash is rejected at commit time (`InvalidCommitment`).
- Clients MUST sample `salt` as 32 cryptographically random bytes.
- The contract additionally rejects clearly weak salts at reveal time:
  all-zero or constant-byte salts fail with `InvalidSalt`.

**Reveal window.** Reveals are accepted only while
`bet_end_ledger ≤ ledger < end_ledger`.

**Unrevealed commitments at settlement (deterministic):**

| Situation | Policy |
|---|---|
| ≥1 prediction revealed (or placed directly) | Unrevealed commitments **forfeit to the pot** and count as losers (anti-griefing). |
| Nobody revealed | All committed stakes are **refunded** to pending winnings (conservation; no locked liquidity). |
| Admin `cancel_round` / insufficient-participants fallback | All stakes including unrevealed commitments are **refunded**. |

Pot conservation (I8) still holds: with mixed reveals,
`Σ winner payouts + protocol fee == total pot` (including forfeited
unrevealed stakes); with all-unrevealed refunds,
`Σ refunds == total pot`.

Evidence:
- Code: `_resolve_precision_mode` (mixed-reveal forfeit branch).
- Tests: `tests::conservation::precision_mixed_reveal_forfeit_fee_enabled_exact_conservation`
  (fee on: payouts + treasury delta == pot),
  `tests::commit_reveal_e2e::test_commit_reveal_e2e_mixed_reveal_forfeits_unrevealed_to_pot`
  (forfeit event + supply conservation),
  `tests::conservation::precision_all_unrevealed_refunds_ignores_configured_fee`
  (refund branch conserves with `fee == 0`).

All token amounts are stored as `i128` stroops where `1 vXLM = 10_000_000`.
Prices are stored as `u128` values scaled to 4 decimal places.

## Roles and Trust Assumptions

| Role | Trust level | Authority | Assumptions |
|---|---|---|---|
| Admin | Trusted operator | Initialize roles, create rounds, configure windows and risk controls, pause/unpause, cancel active rounds. | Admin key custody is secure; admin does not maliciously configure unusable windows or cancel rounds unfairly. |
| Oracle | Trusted data signer | Resolve rounds, submit liveness heartbeat. | Oracle reports accurate prices for the intended round and submits fresh payloads. |
| Users | Untrusted | Mint once, bet/predict, claim winnings, read state. | Users may attempt invalid auth, duplicate bets, timing abuse, overflow inputs, and replay-like calls. |
| Indexers/frontends | Off-chain consumers | Read events and contract state. | Consumers treat `docs/EVENT_SCHEMA.md` as canonical and handle additive events safely. |

The protocol does not currently prove oracle correctness on-chain. A valid
oracle signature plus payload validation establishes authorization and
freshness, not price truth. Mainnet use requires an operational oracle runbook,
monitoring, and incident response policy.

## Core Invariants

### I1. Single Active Round

At most one round can be active at a time. `create_round` must fail without
mutating round state when `ActiveRound` already exists.

Evidence:
- Code: `assert_no_active_round`, `create_round`.
- Tests: `guard_tests.rs`, `lifecycle.rs::test_create_round_while_active_fails`.
- Docs: `ROUND_LIFECYCLE.md`.

### I2. Role Authorization

State-changing entrypoints require the relevant signer:

| Entrypoint class | Required signer |
|---|---|
| Admin operations | `Admin` |
| Oracle resolution and heartbeat | `Oracle` |
| User mint, bet, prediction, claim | `User` |

Unauthorized calls must fail before meaningful state mutation.

Evidence:
- Code: `require_auth()` calls in admin, oracle, and user entrypoints.
- Tests: `initialization.rs`, `lifecycle.rs`, `pause.rs`, `windows.rs`, `security.rs`.

### I3. Pause Safety

When paused, high-risk mutating operations are rejected. Read-only queries remain
available so operators can inspect contract state during an incident.

Evidence:
- Code: `_ensure_not_paused`, `pause_contract`, `unpause_contract`.
- Tests: `pause.rs`, `chaos_recovery.rs::test_chaos_pause_mid_round_then_unpause_resolve`.

### I4. Round Timing

Bets and predictions are only accepted before `bet_end_ledger`. Resolution is
only accepted at or after `end_ledger`. Admin-configured windows must be
positive, bounded, and must close betting before resolution.

Evidence:
- Code: `set_windows`, `place_bet`, `place_precision_prediction`, `resolve_round`.
- Tests: `windows.rs`.

### I5. One Position Per User Per Round

A user may hold at most one Up/Down position or one Precision prediction in the
active round. Duplicate submissions fail.

Evidence:
- Code: indexed keys `Position(round_id, user)` and
  `PrecisionPosition(round_id, user)`.
- Tests: `betting.rs::test_place_bet_twice_same_round`,
  `mode_tests.rs::test_precision_prediction_already_bet`.
- Docs: `STORAGE_DESIGN.md`.

### I6. Mode Isolation

Up/Down bets are only valid in Up/Down rounds. Precision predictions are only
valid in Precision rounds.

Evidence:
- Code: `RoundMode` checks in betting entrypoints.
- Tests: `mode_tests.rs`.

### I7. Balance and Pending-Winnings Accounting

User balances cannot go negative. Bets deduct the staked amount before storing a
position. Resolution credits payouts to `PendingWinnings(user)`. Claims move
pending winnings to balance atomically and clear the pending entry.

Evidence:
- Code: `balance`, `_set_balance`, `_accumulate_pending`, `claim_winnings`.
- Tests: `betting.rs`, `resolution.rs`, `overflow_tests.rs`.

### I8. Settlement Conservation

For each resolved round, credited payouts must not exceed the round pot. Refund
paths return participant stake amounts. Precision tie remainders are assigned
deterministically and no dust is intentionally lost.

Evidence:
- Code: `_resolve_updown_mode`, `_resolve_precision_mode`, refund helpers.
- Tests: `resolution.rs`, `property_invariants.rs`,
  `storage_benchmarks.rs::bench_large_round_resolves_correctly`,
  `conservation.rs` rows 9–10 (all-unrevealed refund and mixed-reveal
  forfeit exact conservation).

### I9. Checked Arithmetic

Arithmetic that can affect balances, pending winnings, pools, windows, round
IDs, and stats must use checked operations or bounded validation. Overflow must
return a contract error and avoid partial writes in covered payout paths.

Evidence:
- Code: `checked_*`, `payout_add`, `payout_mul`.
- Tests: `overflow_tests.rs`, `edge_cases.rs`.

### I10. Oracle Payload Binding

Oracle resolution payloads must bind to exactly one round, contain a non-zero
price, use a fresh per-round nonce, and satisfy timestamp freshness checks.

#### Two round identifiers

A round carries two distinct identifiers, and they are not interchangeable:

| Field | Type | Meaning | Unique? |
|---|---|---|---|
| `Round.round_id` | `u64` | Monotonic counter, incremented once per created round | Yes, by construction |
| `Round.start_ledger` | `u32` | Ledger sequence at which the round was created | Only via invariant I10-A below |

`OraclePayload.round_id` is a `u32` and is matched against
**`Round.start_ledger`**, not against `Round.round_id`. The field name refers to
"the round" loosely; the value an operator must submit is the active round's
`start_ledger`. This asymmetry is deliberate and load-bearing, because the two
identifiers are used in different places:

- **Payload binding** uses `Round.start_ledger` (`payload.round_id == round.start_ledger`).
- **Nonce replay protection** uses the monotonic id, keyed as
  `ConsumedOracleNonce(Round.round_id, payload.nonce)`.
- **Attestation signatures** cover `payload.round_id` — that is, `start_ledger` —
  so a signature does not disambiguate between rounds sharing a `start_ledger`.

#### I10-A. `start_ledger` uniquely identifies a round

Because binding is by `start_ledger`, correctness requires that a ledger
sequence back at most one round. `Round.start_ledger` is
`env.ledger().sequence()` at creation time, which is **not** inherently unique:
a round can be created, then cancelled or settled, and a replacement created
within the same ledger. Both rounds would then share a `start_ledger` while
holding different `Round.round_id` values.

That combination is exploitable. A payload signed for the first round satisfies
the binding check against the second, and the nonce guard does not catch it:
consumed nonces are namespaced by the monotonic `Round.round_id`, so a nonce
burned in the first round is unconsumed in the second. The result is a
wrong-round settlement in which the replacement round settles at the previous
round's price.

The protocol therefore enforces uniqueness at round creation. `create_round`
records the owning round under `DataKeyScoped::RoundStartLedger(start_ledger)`
and rejects any later round that would reuse a claimed ledger sequence with
`RoundStartLedgerReused`. A same-ledger replacement round could not be settled
unambiguously under a `start_ledger`-keyed binding, so it is refused up front
rather than created and left unsettleable.

Operational consequence: after a cancel or settle, the replacement round must be
created in a later ledger. In normal operation consecutive transactions already
land in different ledgers; a keeper batching cancel and create into a single
ledger must retry the create once the ledger advances.

#### Validated payload semantics

- `payload.round_id` is matched against `Round.start_ledger`.
- `Round.start_ledger` is unique per round (I10-A).
- `payload.nonce` must not already be consumed for `Round.round_id`.
- `payload.timestamp` must not be future-dated.
- `payload.timestamp` must not be stale beyond the configured contract policy.

Evidence:
- Code: `resolve_round`, `resolve_round_multi`, `create_round`.
- Tests: `security.rs`, `adversarial/oracle.rs`.

### I11. Cancellation and Fallback Refunds

Admin cancellation and insufficient-participant fallback paths must refund
participant stakes to pending winnings, remove active round state, and allow
future rounds to be created.

Evidence:
- Code: `cancel_round`, `_refund_under_threshold`.
- Tests: `lifecycle.rs`, `resolution.rs`, `chaos_recovery.rs`.

### I12. Storage Cleanup and Migration Compatibility

Resolution and cancellation must remove indexed participant keys and participant
lists for the completed round. Legacy map keys remain readable for migration
fallbacks but are not written by new betting paths.

Evidence:
- Code: indexed storage writes and cleanup in `contract.rs`.
- Tests: `storage_benchmarks.rs`.
- Docs: `STORAGE_DESIGN.md`.

### I13. Event Semantics

Events are an append-only observability interface. Existing event topic and
payload meanings must remain stable. Additive events are allowed when documented
in `docs/EVENT_SCHEMA.md`.

Canonical event classes:
- Round lifecycle: `("round", "created")`, `("round", "summary")`.
- User actions: `("mint", "initial")`, `("bet", "placed")`,
  `("predict", "price")`, `("claim", "winnings")`,
  `("cashout", "early")`.
- Configuration/liveness: `("windows", "updated")`,
  `("oracle", "heartbeat")`, `("config", "ec_bps")`.

Evidence:
- Code: event publishing calls in `contract.rs`.
- Tests: `lifecycle.rs`, `mode_tests.rs`, `resolution.rs`, `security.rs`,
  `conservation.rs`.
- Docs: `docs/EVENT_SCHEMA.md`.

### I14. Early Cash-Out

When enabled by admin (`EarlyCashoutBps` set to a non-`None` penalty rate in
basis points), a bettor in an UpDown round may exit their position early during the
Running phase (`bet_end_ledger ≤ ledger < end_ledger`). The user receives
`stake * (10000 - penalty_bps) / 10000` as pending winnings; the forfeited
amount is credited to the protocol fee treasury. The full original stake is
deducted from the pool so remaining participants are unaffected.

#### Restrictions & Errors
- **Disabled by default**: Rejects with `EarlyCashoutDisabled` if `EarlyCashoutBps` is unset or `0`.
- **Mode restriction**: UpDown rounds only. Rejects with `WrongModeForCashout` if called on Precision rounds.
- **Phase restriction**: Running phase only (`bet_end_ledger ≤ ledger < end_ledger`). Rejects with `InvalidPhaseForCashout` during Betting or after `end_ledger`.
- **Position requirement**: User must hold an active position in the round. Rejects with `PositionNotFound` if no position exists or if user already cashed out.
- **Operational pause**: Blocked with `ContractPaused` if the protocol is paused or in non-Normal mode.

#### Invariant Conservation
Exact conservation holds at all times:
$$\text{cashout} + \text{forfeit} = \text{stake}$$
The full stake is deducted from the respective side's pool (`pool_up` or `pool_down`), with `cashout` credited to pending winnings and `forfeit` transferred to protocol fees. Pool totals strictly match the sum of remaining active positions.

Evidence:
- Code: `cash_out_early` in `betting.rs`, `set_early_cashout_bps` in `config.rs`, `errors.rs`.
- Tests: `conservation.rs`.
- Docs: `PROTOCOL_SPEC.md` (this section), `docs/WALLET_ERROR_GUIDE.md`.

## Threat Model

### In Scope

- Unauthorized user, admin, or oracle calls.
- Duplicate bets and duplicate predictions.
- Late betting and premature resolution.
- Oracle payload replay across rounds or within a round.
- Stale or future-dated oracle timestamps.
- Invalid round mode usage.
- Arithmetic overflow in accounting paths.
- Storage growth and write amplification during betting.
- Indexer ambiguity caused by undocumented events.

### Out of Scope

- Malicious but authorized admin behavior.
- Compromised oracle signer submitting fresh but false prices.
- Off-chain price feed quality, exchange outages, or aggregation logic.
- Wallet UX, frontend signing prompts, and phishing resistance.
- Stellar network-level consensus failures.
- External economic/legal/regulatory risk of prediction markets.

### Accepted Trust Boundaries

- The admin can pause and cancel rounds. These controls are intended for
  recovery and are not trustless governance.
- The oracle is a single trusted signer in the current architecture.
- Resolution remains O(n) over participants; very large rounds may hit Soroban
  resource limits before protocol-level settlement logic completes.
- TypeScript bindings are generated artifacts and must be kept in parity with
  the Rust contract for safe client use.

## Upgrade and Compatibility Guarantees

- Backward-compatible documentation and additive events do not require a
  migration entry unless they alter consumer assumptions.
- Breaking changes to storage keys, public method signatures, event payload
  order, error codes, or `OraclePayload` semantics must be documented in
  `MIGRATION.md`.
- Legacy storage fallbacks may be removed only after maintainers explicitly
  decide no deployed migration window depends on them.
- Any new public contract method must be reflected in TypeScript bindings and
  parity checks.

## Invariant Coverage Matrix

| ID | Invariant | Primary code | Test coverage | Status |
|---|---|---|---|---|
| I1 | Single active round | `create_round`, `assert_no_active_round` | `guard_tests.rs`, `lifecycle.rs` | Covered |
| I2 | Role authorization | `require_auth()` gates | `initialization.rs`, `lifecycle.rs`, `pause.rs`, `windows.rs`, `security.rs` | Covered |
| I3 | Pause safety | `_policy_gate`, `_ensure_not_paused` | `pause.rs`, `chaos_recovery.rs`, `policy_gate.rs`, `drill.rs`, `pause_policy_matrix.rs` (full `AdminConfig` action × mode matrix) | Covered — see `docs/EMERGENCY_DRILL.md` for the operational matrix |
| I4 | Round timing | `set_windows`, betting/resolution ledger checks | `windows.rs` | Covered |
| I5 | One position per user | indexed position keys | `betting.rs`, `mode_tests.rs` | Covered |
| I6 | Mode isolation | `RoundMode` checks | `mode_tests.rs` | Covered |
| I7 | Balance and pending accounting | `_set_balance`, `_accumulate_pending`, `claim_winnings` | `betting.rs`, `resolution.rs`, `overflow_tests.rs` | Covered |
| I8 | Settlement conservation | payout/refund helpers | `resolution.rs`, `property_invariants.rs` | Covered |
| I8-A | Mixed-reveal forfeit-to-pot accounting: unrevealed stakes stay in `total_pot` and are redistributed to winners; never refunded or burned | `_resolve_precision_mode` mixed branch | `conservation.rs` (row 10, fee-on exact conservation), `commit_reveal_e2e.rs` (forfeit event + supply conservation), `adversarial/grinding.rs` (commit-and-grief) | Covered |
| I9 | Checked arithmetic | `checked_*`, `payout_add`, `payout_mul` | `overflow_tests.rs`, `edge_cases.rs` | Covered with noted precision-error caveat in `SECURITY_REVIEW.md` |
| I10 | Oracle payload binding | `resolve_round`, `create_round` | `security.rs`, `adversarial/oracle.rs` | Covered |
| I11 | Cancellation/fallback refunds | `cancel_round`, `_refund_under_threshold` | `lifecycle.rs`, `resolution.rs`, `chaos_recovery.rs`, `cancel_refund_matrix.rs` (UpDown + Precision, including unrevealed commitments, zero-fee, `Cancelled` archive status) | Covered |
| I12 | Storage cleanup/migration | indexed cleanup and legacy fallbacks | `storage_benchmarks.rs` | Covered |
| I13 | Event semantics | event publishing calls | `lifecycle.rs`, `mode_tests.rs`, `resolution.rs`, `security.rs`, `event_order_golden.rs` | Covered; canonical schema in `docs/EVENT_SCHEMA.md` |
| I14 | Early cash-out | `cash_out_early`, `set_early_cashout_bps` | `conservation.rs`, `event_order_golden.rs` (event field order) | Covered |

## Contributor Checklist

When changing protocol behavior:

1. Identify which invariant is affected.
2. Update this document if the invariant, trust boundary, or compatibility
   guarantee changes.
3. Add or update tests listed in the coverage matrix.
4. Update `docs/EVENT_SCHEMA.md` for event changes.
5. Update `MIGRATION.md` for breaking ABI, storage, event, or error changes.
6. Regenerate and validate TypeScript bindings for public ABI changes.

## Appendix: Entrypoint and error index

Machine-checked index of every public entrypoint in `contracts/src/contract.rs`
and every error in `contracts/src/errors.rs`. CI's `docs-drift` job runs
`scripts/check_spec_drift.py` and fails if any of these tokens is missing from
this file, so add new entrypoints and errors here when you introduce them.
Behavioural detail lives in the sections above; this index only guarantees
that nothing public is undocumented.

### Entrypoints

| Entrypoint | Entrypoint | Entrypoint |
|---|---|---|
| `_update_stats_loss` | `_update_stats_win` | `accept_oracle_rotation` |
| `activate_amendment` | `add_allowlisted` | `add_denylisted` |
| `announce_next_schema` | `apply_scheduled_changes` | `approve_gov_proposal` |
| `arm_hb_override` | `arm_oracle_deviation_override` | `balance` |
| `batch_touch_ttl` | `cancel_config_change` | `cancel_gov_proposal` |
| `cancel_oracle_rotation` | `cancel_round` | `cash_out_early` |
| `claim_many` | `claim_winnings` | `clear_next_schema` |
| `clear_round_template` | `commit_prediction` | `create_next_from_template` |
| `create_round` | `establish_constitution` | `execute_gov_proposal` |
| `finalize_round` | `get_access_policy` | `get_access_state` |
| `get_active_round` | `get_admin` | `get_amendment` |
| `get_archive_retention` | `get_archived_round` | `get_attestation_key` |
| `get_bet_window_ledgers` | `get_close_buffer_ledgers` | `get_collateral_token` |
| `get_committee_members` | `get_committee_quorum_bps` | `get_constitution` |
| `get_current_season_id` | `get_deviation_ref_mode` | `get_deviation_window_samples` |
| `get_dispute_ledgers` | `get_early_cashout_bps` | `get_epoch_mint_budget` |
| `get_fee_model` | `get_gov_approver` | `get_gov_proposal` |
| `get_gov_proposal_ttl` | `get_hb_grace_seconds` | `get_hb_override_armed` |
| `get_hb_strict_mode` | `get_insurance_coverage_bps` | `get_insurance_eligible_events` |
| `get_insurance_fund_balance` | `get_insurance_split_bps` | `get_last_round_id` |
| `get_leaderboard_by_streak` | `get_leaderboard_by_wins` | `get_market_snapshot` |
| `get_max_pending_winnings` | `get_max_precision_participants` | `get_max_stake` |
| `get_max_user_exposure` | `get_min_bet` | `get_min_participants` |
| `get_mint_limit` | `get_next_schema` | `get_one_sided_policy` |
| `get_oracle` | `get_oracle_heartbeat` | `get_oracle_max_deviation_bps` |
| `get_oracle_min_confidence_bps` | `get_oracle_quorum_config` | `get_oracle_rotation_proposal` |
| `get_oracle_stale_threshold` | `get_oracle_strict_mode` | `get_oracle_timestamp_skew` |
| `get_pending_config_change` | `get_pending_winnings` | `get_pending_winnings_expiry` |
| `get_precision_payout_policy` | `get_precision_predictions` | `get_precision_predictions_page` |
| `get_protocol_fee_bps` | `get_protocol_fee_treasury` | `get_protocol_health` |
| `get_protocol_status` | `get_recent_archived_rounds` | `get_round_phase` |
| `get_round_pool_stats` | `get_round_status` | `get_round_template` |
| `get_run_window_ledgers` | `get_runtime_mode` | `get_schema_version` |
| `get_season_archive` | `get_season_leaderboard_by_streak` | `get_season_leaderboard_by_wins` |
| `get_season_user_stats` | `get_twap_samples` | `get_updown_positions` |
| `get_updown_positions_page` | `get_user_archive_history` | `get_user_archived_participation` |
| `get_user_position` | `get_user_precision_prediction` | `get_user_stats` |
| `initialize` | `is_access_control_enabled` | `is_action_allowed` |
| `is_allowlisted` | `is_denylisted` | `is_oracle_live` |
| `is_paused` | `is_round_cancelled` | `migrate_schema_v1_to_v2` |
| `migrate_schema_v2_to_v3` | `mint_initial` | `pause_contract` |
| `place_bet` | `place_precision_prediction` | `predict_price` |
| `propose_amendment` | `propose_gov_action` | `propose_oracle_rotation` |
| `reclaim_expired_pending_winnings` | `remove_allowlisted` | `remove_committee_member` |
| `remove_denylisted` | `reset_leaderboard_season` | `resolve_round` |
| `resolve_round_committee` | `resolve_round_multi` | `reveal_prediction` |
| `schedule_max_pending_winnings` | `schedule_max_stake` | `schedule_max_user_exposure` |
| `schedule_min_bet` | `schedule_oracle_deviation_bps` | `schedule_oracle_stale_threshold` |
| `schedule_oracle_timestamp_skew` | `schedule_pending_winnings_expiry` | `schedule_protocol_fee_bps` |
| `schedule_windows` | `set_access_control_enabled` | `set_archive_retention` |
| `set_attestation_key` | `set_close_buffer_ledgers` | `set_collateral_token` |
| `set_committee_member` | `set_committee_quorum_bps` | `set_deviation_ref_mode` |
| `set_dispute_ledgers` | `set_early_cashout_bps` | `set_epoch_mint_budget` |
| `set_fee_model` | `set_gov_approver` | `set_gov_proposal_ttl` |
| `set_hb_grace_seconds` | `set_hb_strict_mode` | `set_insurance_coverage_bps` |
| `set_insurance_eligible_events` | `set_insurance_split_bps` | `set_max_pending_winnings` |
| `set_max_precision_participants` | `set_max_stake` | `set_max_user_exposure` |
| `set_min_bet` | `set_min_participants` | `set_mint_limit` |
| `set_oracle_max_deviation_bps` | `set_oracle_min_confidence_bps` | `set_oracle_quorum_config` |
| `set_oracle_stale_threshold` | `set_oracle_strict_mode` | `set_pending_winnings_expiry` |
| `set_precision_payout_policy` | `set_protocol_fee_bps` | `set_round_template` |
| `set_runtime_mode` | `set_windows` | `simulate_payout` |
| `slash_committee_member` | `top_up_insurance_fund` | `unpause_contract` |
| `update_oracle_heartbeat` | `veto_amendment` | `void_round` |
| `withdraw_insurance_fund` | `withdraw_protocol_fee` |  |

### Errors (`ContractError`)

| Identifier | Code | Hex |
|---|---|---|
| `AlreadyInitialized` | `1` | `0x01` |
| `AdminNotSet` | `2` | `0x02` |
| `OracleNotSet` | `3` | `0x03` |
| `InvalidBetAmount` | `6` | `0x06` |
| `NoActiveRound` | `7` | `0x07` |
| `RoundEnded` | `8` | `0x08` |
| `InsufficientBalance` | `9` | `0x09` |
| `AlreadyBet` | `10` | `0x0a` |
| `Overflow` | `11` | `0x0b` |
| `InvalidPrice` | `12` | `0x0c` |
| `InvalidDuration` | `13` | `0x0d` |
| `InvalidMode` | `14` | `0x0e` |
| `WrongModeForPrediction` | `15` | `0x0f` |
| `RoundNotEnded` | `16` | `0x10` |
| `StaleOracleData` | `18` | `0x12` |
| `InvalidOracleRound` | `19` | `0x13` |
| `RoundAlreadyActive` | `20` | `0x14` |
| `ContractPaused` | `22` | `0x16` |
| `WindowOutOfRange` | `23` | `0x17` |
| `FutureOracleData` | `24` | `0x18` |
| `PayoutOverflow` | `25` | `0x19` |
| `RoundNotCancellable` | `27` | `0x1b` |
| `StakeExceedsMax` | `28` | `0x1c` |
| `ExposureCapExceeded` | `29` | `0x1d` |
| `PendingWinningsCapExceeded` | `30` | `0x1e` |
| `InvalidStartPrice` | `31` | `0x1f` |
| `OracleNonceReused` | `33` | `0x21` |
| `InvalidMinParticipants` | `35` | `0x23` |
| `InvalidPrecisionCap` | `38` | `0x26` |
| `PrecisionCapExceeded` | `39` | `0x27` |
| `OracleDeviationExceeded` | `41` | `0x29` |
| `UnsupportedSchemaVersion` | `42` | `0x2a` |
| `MigrationActiveRound` | `44` | `0x2c` |
| `CommitmentNotFound` | `45` | `0x2d` |
| `AlreadyRevealed` | `46` | `0x2e` |
| `InvalidRevealWindow` | `47` | `0x2f` |
| `HashMismatch` | `48` | `0x30` |
| `OracleNetworkMismatch` | `49` | `0x31` |
| `InvalidProtocolFeeBps` | `51` | `0x33` |
| `MintLimitExceeded` | `53` | `0x35` |
| `NoPendingRotation` | `54` | `0x36` |
| `RotationDelayNotElapsed` | `55` | `0x37` |
| `InvalidArchiveRetention` | `62` | `0x3e` |
| `InvalidCommitment` | `63` | `0x3f` |
| `InvalidSalt` | `64` | `0x40` |
| `NoRoundTemplate` | `65` | `0x41` |
| `OracleTimestampOutsideWindow` | `66` | `0x42` |
| `EpochBudgetExceeded` | `67` | `0x43` |
| `OracleNotLive` | `68` | `0x44` |
| `InvalidPayoutPolicy` | `69` | `0x45` |
| `BelowMinBet` | `70` | `0x46` |
| `InsufficientOracleQuorum` | `71` | `0x47` |
| `TooFewObservations` | `72` | `0x48` |
| `OracleOutlierRejected` | `73` | `0x49` |
| `DuplicateOracleSource` | `74` | `0x4a` |
| `InvalidObservationOrder` | `75` | `0x4b` |
| `UnsupportedDataKeyForTtlTouch` | `76` | `0x4c` |
| `PendingWinningsNotFound` | `77` | `0x4d` |
| `ExpiryNotConfigured` | `78` | `0x4e` |
| `AccessDenied` | `79` | `0x4f` |
| `ProposalNotFound` | `80` | `0x50` |
| `ProposalExpired` | `81` | `0x51` |
| `GovInvalidState` | `82` | `0x52` |
| `GovUnauthorized` | `83` | `0x53` |
| `IllegalPhaseTransition` | `84` | `0x54` |
| `OracleHeartbeatUnhealthy` | `85` | `0x55` |
| `PendingWinningsNotExpired` | `86` | `0x56` |
| `ClaimBatchTooLarge` | `87` | `0x57` |
| `DuplicateClaimAddress` | `88` | `0x58` |
| `DisputeWindowExpired` | `91` | `0x5b` |
| `ClaimLocked` | `92` | `0x5c` |
| `RoundStartLedgerReused` | `93` | `0x5d` |
| `PageSizeExceeded` | `94` | `0x5e` |
| `EarlyCashoutDisabled` | `95` | `0x5f` |
| `PositionNotFound` | `96` | `0x60` |
| `InvalidPhaseForCashout` | `97` | `0x61` |
| `WrongModeForCashout` | `98` | `0x62` |
| `InsuranceInvalidSplit` | `99` | `0x63` |
| `InsuranceInsufficientFund` | `100` | `0x64` |
| `InvalidAmount` | `101` | `0x65` |
| `BettingClosed` | `102` | `0x66` |
| `CollateralTransferFailed` | `103` | `0x67` |
| `CollateralModeLocked` | `104` | `0x68` |
