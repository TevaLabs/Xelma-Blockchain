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

## Error Codes

Every `ContractError` variant in `contracts/src/errors.rs`, by its on-chain `u32` code. Numbers that are missing (4, 5, 17, 21, 26, …) were retired and are never returned. Changing a code is a breaking change and needs a `MIGRATION.md` entry.

CI fails when this table drifts from `errors.rs` (`python3 scripts/check_spec_drift.py --error-codes`). Wallet-facing messages live in `docs/WALLET_ERROR_GUIDE.md`.

<!-- error-codes:start -->
| Code | Hex | Variant | Meaning |
|---:|---|---|---|
| 1 | `0x01` | `AlreadyInitialized` | Contract has already been initialized |
| 2 | `0x02` | `AdminNotSet` | Admin address not set; call initialize first |
| 3 | `0x03` | `OracleNotSet` | Oracle address not set; call initialize first |
| 6 | `0x06` | `InvalidBetAmount` | Bet amount must be greater than zero |
| 7 | `0x07` | `NoActiveRound` | No active round exists |
| 8 | `0x08` | `RoundEnded` | Round has already ended |
| 9 | `0x09` | `InsufficientBalance` | User has insufficient balance |
| 10 | `0x0a` | `AlreadyBet` | User has already placed a bet in this round |
| 11 | `0x0b` | `Overflow` | Arithmetic overflow occurred |
| 12 | `0x0c` | `InvalidPrice` | Invalid price value |
| 13 | `0x0d` | `InvalidDuration` | Invalid duration value |
| 14 | `0x0e` | `InvalidMode` | Invalid round mode (must be 0 or 1) |
| 15 | `0x0f` | `WrongModeForPrediction` | Wrong prediction type for the current round mode |
| 16 | `0x10` | `RoundNotEnded` | Round has not reached end_ledger yet |
| 18 | `0x12` | `StaleOracleData` | Oracle data is too old (stale) |
| 19 | `0x13` | `InvalidOracleRound` | Oracle payload round_id does not match the active round |
| 20 | `0x14` | `RoundAlreadyActive` | An active round already exists and cannot be overwritten |
| 22 | `0x16` | `ContractPaused` | Contract is paused for emergency recovery |
| 23 | `0x17` | `WindowOutOfRange` | One or more window values exceed configured maximum bounds |
| 24 | `0x18` | `FutureOracleData` | Oracle payload timestamp is in the future |
| 25 | `0x19` | `PayoutOverflow` | Arithmetic overflow in payout accumulation; no funds moved |
| 27 | `0x1b` | `RoundNotCancellable` | Round cannot be cancelled (no active round or already resolved) |
| 28 | `0x1c` | `StakeExceedsMax` | Bet amount exceeds the configured maximum stake |
| 29 | `0x1d` | `ExposureCapExceeded` | User's cumulative exposure in this round exceeds the configured cap |
| 30 | `0x1e` | `PendingWinningsCapExceeded` | Pending winnings accumulation would exceed the configured cap |
| 31 | `0x1f` | `InvalidStartPrice` | Start price is outside the allowed range |
| 33 | `0x21` | `OracleNonceReused` | Oracle payload nonce was already consumed for this round (replay) |
| 35 | `0x23` | `InvalidMinParticipants` | Minimum participants value is out of the valid range |
| 38 | `0x26` | `InvalidPrecisionCap` | Precision participant cap is out of the valid range |
| 39 | `0x27` | `PrecisionCapExceeded` | Precision round has reached the configured participant cap |
| 41 | `0x29` | `OracleDeviationExceeded` | Oracle final price deviates beyond the configured threshold |
| 42 | `0x2a` | `UnsupportedSchemaVersion` | Stored schema version is unknown or unsupported by this contract build |
| 44 | `0x2c` | `MigrationActiveRound` | Migration cannot run while a round is active |
| 45 | `0x2d` | `CommitmentNotFound` | Commitment for the precision prediction was not found |
| 46 | `0x2e` | `AlreadyRevealed` | Precision prediction has already been revealed |
| 47 | `0x2f` | `InvalidRevealWindow` | Reveal attempted outside the valid reveal window |
| 48 | `0x30` | `HashMismatch` | Revealed prediction hash does not match the committed hash |
| 49 | `0x31` | `OracleNetworkMismatch` | Oracle payload was signed for a different network |
| 51 | `0x33` | `InvalidProtocolFeeBps` | Protocol fee basis points are out of the valid range |
| 53 | `0x35` | `MintLimitExceeded` | Mint would exceed the configured mint limit |
| 54 | `0x36` | `NoPendingRotation` | No oracle rotation is pending |
| 55 | `0x37` | `RotationDelayNotElapsed` | Oracle rotation delay has not elapsed yet (must wait MIN_ROTATION_DELAY_SECONDS) |
| 62 | `0x3e` | `InvalidArchiveRetention` | Invalid archive retention limit |
| 63 | `0x3f` | `InvalidCommitment` | Commitment hash is malformed (e.g. all-zero placeholder) |
| 64 | `0x40` | `InvalidSalt` | Reveal salt fails minimum entropy rules |
| 65 | `0x41` | `NoRoundTemplate` | No round template configured |
| 66 | `0x42` | `OracleTimestampOutsideWindow` | Oracle payload timestamp is outside the round-relative economic window |
| 67 | `0x43` | `EpochBudgetExceeded` | Epoch mint budget has been fully consumed |
| 68 | `0x44` | `OracleNotLive` | Oracle heartbeat is not live and strict mode blocks settlement |
| 69 | `0x45` | `InvalidPayoutPolicy` | Invalid precision payout policy |
| 70 | `0x46` | `BelowMinBet` | Stake is below the configured minimum bet (dust protection) |
| 71 | `0x47` | `InsufficientOracleQuorum` | Multi-feed: fewer observations survived outlier rejection than the quorum threshold |
| 72 | `0x48` | `TooFewObservations` | Multi-feed: payload has fewer observations than the configured minimum |
| 73 | `0x49` | `OracleOutlierRejected` | Multi-feed: outliers would dominate the result, so no quorum can form |
| 74 | `0x4a` | `DuplicateOracleSource` | Multi-feed payload contains duplicate source identifiers |
| 75 | `0x4b` | `InvalidObservationOrder` | Multi-feed observations are unsorted or sources are out of range |
| 76 | `0x4c` | `UnsupportedDataKeyForTtlTouch` | Requested data key is not allowed for batch TTL touch |
| 77 | `0x4d` | `PendingWinningsNotFound` | Pending winnings entry does not exist or expiry is not configured |
| 78 | `0x4e` | `ExpiryNotConfigured` | Pending winnings expiry is not configured (value is 0) |
| 79 | `0x4f` | `AccessDenied` | Participant is blocked by the active allowlist or denylist policy |
| 80 | `0x50` | `ProposalNotFound` | Governance proposal does not exist |
| 81 | `0x51` | `ProposalExpired` | Governance proposal is past its execution deadline |
| 82 | `0x52` | `GovInvalidState` | Governance proposal cannot transition from its current state |
| 83 | `0x53` | `GovUnauthorized` | Caller is not authorized by the configured governance policy |
| 84 | `0x54` | `IllegalPhaseTransition` | Requested action is not valid in the round's current lifecycle phase |
| 85 | `0x55` | `OracleHeartbeatUnhealthy` | Oracle heartbeat failed the configured freshness or health policy |
| 86 | `0x56` | `PendingWinningsNotExpired` | Pending winnings entry exists but has not reached the expiry threshold |
| 87 | `0x57` | `ClaimBatchTooLarge` | claim_many batch size exceeds MAX_CLAIM_BATCH_SIZE |
| 88 | `0x58` | `DuplicateClaimAddress` | claim_many batch contains the same address more than once |
| 91 | `0x5b` | `DisputeWindowExpired` | Dispute window for void_round has expired, or dispute windows are not configured |
| 92 | `0x5c` | `ClaimLocked` | finalize_round was called before the dispute window elapsed |
| 93 | `0x5d` | `RoundStartLedgerReused` | Current ledger sequence already backed another round's start_ledger; retry once the ledger advances |
| 94 | `0x5e` | `PageSizeExceeded` | Pagination limit exceeds MAX_PAGE_SIZE |
| 95 | `0x5f` | `EarlyCashoutDisabled` | Early cash-out is disabled or penalty rate is unset |
| 96 | `0x60` | `PositionNotFound` | User has no active position in the round to cash out |
| 97 | `0x61` | `InvalidPhaseForCashout` | Early cash-out is only permitted during the running phase |
| 98 | `0x62` | `WrongModeForCashout` | Early cash-out is only supported for UpDown rounds |
| 99 | `0x63` | `InsuranceInvalidSplit` | Proposed insurance payout split does not sum to the covered balance |
| 100 | `0x64` | `InsuranceInsufficientFund` | Insurance backstop fund has insufficient balance to cover the claim |
| 101 | `0x65` | `InvalidAmount` | Supplied token amount is invalid for the requested operation |
| 102 | `0x66` | `BettingClosed` | Close-buffer window has frozen; betting is closed early but the round has not ended |
| 103 | `0x67` | `CollateralTransferFailed` | Token transfer for a bet, claim or fee withdrawal was rejected (e.g. insufficient token balance or missing approval) |
| 104 | `0x68` | `CollateralModeLocked` | Collateral token is already configured or rounds already exist |
<!-- error-codes:end -->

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
