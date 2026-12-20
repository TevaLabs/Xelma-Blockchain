# Xelma Contract — Canonical Event Schema

This document is the authoritative reference for all events emitted by the Xelma smart contract.
Indexers, explorers, and client libraries must use these definitions to avoid incompatible
field assumptions.

---

## Versioning strategy

Events are versioned by **schema version tag** in the documentation rather than on-chain.
Breaking field changes will increment the schema version and are announced in `MIGRATION.md`.
Additive changes (new optional events) do not increment the version.

Current schema version: **v1**

---

## Encoding conventions

| Field type   | On-chain encoding                                      |
|--------------|--------------------------------------------------------|
| `u32`        | Raw unsigned 32-bit integer                            |
| `u64`        | Raw unsigned 64-bit integer                            |
| `u128`       | Raw unsigned 128-bit integer                           |
| `i128`       | Raw signed 128-bit integer                             |
| `Address`    | Soroban `Address` (account or contract)                |
| `bool`       | Soroban boolean                                        |

**Amount units**: all token amounts are in stroops (1 vXLM = 10 000 000 stroops, 7 decimal places).

**Price units**: prices are scaled to **4 decimal places** (e.g., 0.2297 XLM → `2297`).

**Ledger sequence**: `u32` counter that increments with each Stellar ledger (~5 s/ledger).

**Timestamp**: Unix epoch seconds (`u64`), sourced from oracle payload or `env.ledger().timestamp()`.

---

## Topic encoding

Each event carries exactly **two topics**, both `Symbol` values.  
They form the canonical `(namespace, action)` pair used for filtering.

---

## Events

### `("round", "created")`

Emitted when a new prediction round is opened.

| Position | Field            | Type   | Description                                                     |
|----------|------------------|--------|-----------------------------------------------------------------|
| 0        | `round_id`       | `u64`  | Monotonically increasing round identifier                       |
| 1        | `start_price`    | `u128` | Starting XLM price (4 decimal places)                          |
| 2        | `start_ledger`   | `u32`  | Ledger sequence number when the round was created               |
| 3        | `bet_end_ledger` | `u32`  | Last ledger at which new bets are accepted                      |
| 4        | `end_ledger`     | `u32`  | Ledger at or after which the round can be resolved              |
| 5        | `mode`           | `u32`  | Round mode: `0` = UpDown, `1` = Precision                      |

---

### `("bet", "placed")`

Emitted when a user places an Up/Down bet.

| Position | Field      | Type      | Description                                      |
|----------|------------|-----------|--------------------------------------------------|
| 0        | `user`     | `Address` | User who placed the bet                          |
| 1        | `round_id` | `u64`     | Round the bet belongs to                         |
| 2        | `amount`   | `i128`    | Bet amount in stroops                            |
| 3        | `side`     | `u32`     | Prediction side: `0` = Up, `1` = Down            |

---

### `("predict", "price")`

Emitted when a user submits a Precision mode price prediction.

| Position | Field             | Type      | Description                                          |
|----------|-------------------|-----------|------------------------------------------------------|
| 0        | `user`            | `Address` | User who submitted the prediction                    |
| 1        | `round_id`        | `u64`     | Round the prediction belongs to                      |
| 2        | `predicted_price` | `u128`    | Predicted price (4 decimal places)                   |
| 3        | `amount`          | `i128`    | Bet amount in stroops                                |

---

### `("commit", "predict")`

Emitted when a user locks a Precision stake behind a commitment hash.

| Position | Field        | Type         | Description                                      |
|----------|--------------|--------------|--------------------------------------------------|
| 0        | `user`       | `Address`    | User who submitted the commitment                |
| 1        | `round_id`   | `u64`        | Round the commitment belongs to                  |
| 2        | `commitment` | `BytesN<32>` | SHA-256 commitment digest                        |
| 3        | `amount`     | `i128`       | Locked stake in stroops                          |

---

### `("reveal", "predict")`

Emitted after a commitment is successfully opened during the reveal window.
The salt is intentionally omitted from the event payload.

| Position | Field             | Type      | Description                                      |
|----------|-------------------|-----------|--------------------------------------------------|
| 0        | `user`            | `Address` | User who revealed the commitment                 |
| 1        | `round_id`        | `u64`     | Round the revealed prediction belongs to         |
| 2        | `predicted_price` | `u128`    | Revealed price (4 decimal places)                 |
| 3        | `amount`          | `i128`    | Locked stake in stroops                          |

---

### `("forfeit", "predict")`

Emitted at competitive Precision settlement for each commitment that was not
revealed. The stake remains in the pot and can only be paid to eligible,
revealed winners. It is not emitted when nobody reveals and all stakes are
refunded, or on cancellation/fallback refund paths.

| Position | Field      | Type      | Description                                      |
|----------|------------|-----------|--------------------------------------------------|
| 0        | `user`     | `Address` | User whose unrevealed commitment was forfeited   |
| 1        | `round_id` | `u64`     | Round settled                                    |
| 2        | `amount`   | `i128`    | Forfeited stake in stroops                       |

---

### `("round", "summary")`
### `("round", "resolved")`

Emitted when a round is settled competitively by the oracle.

| Position | Field         | Type   | Description                                      |
|----------|---------------|--------|--------------------------------------------------|
| 0        | `round_id`    | `u64`  | Round that was resolved                          |
| 1        | `final_price` | `u128` | Closing price reported by the oracle (4 dec.)    |
| 2        | `mode`        | `u32`  | Round mode: `0` = UpDown, `1` = Precision        |
| 3        | `protocol_fee_bps` | `Option<u32>` | Active protocol fee in basis points (if set)     |
| 4        | `precision_payout_policy` | `u32` | Payout distribution policy used for Precision round: `0` = Equal, `1` = StakeWeighted |

---

Emitted exactly once per terminal round transition — competitive resolution,
admin cancellation, or min-participants fallback. Replaces the previously
separate `("round", "resolved")`, `("round", "cancelled")`, and
`("round", "fallback")` events.

This is the **canonical terminal round event**. Indexers should listen for
`("round", "summary")` and ignore legacy topic names.

The payload carries the full terminal state of the round:

| Position | Field               | Type         | Description                                                                 |
|----------|---------------------|--------------|-----------------------------------------------------------------------------|
| 0        | `version`           | `u32`        | Schema version tag (`0` for this layout). Reserved for future field changes. |
| 1        | `round_id`          | `u64`        | Monotonically increasing round identifier                                   |
| 2        | `status`            | `u32`        | Terminal status: `0` = Resolved, `1` = Cancelled, `2` = FallbackRefund, `3` = Voided |
| 3        | `mode`              | `u32`        | Round mode: `0` = UpDown, `1` = Precision                                   |
| 4        | `price_start`       | `u128`       | Opening price at round start (4 decimal places)                             |
| 5        | `price_final`       | `u128`       | Settlement price from oracle, or `0` for cancelled/fallback rounds           |
| 6        | `pool_up`           | `i128`       | Total Up-side pool at terminal time (stroops)                                |
| 7        | `pool_down`         | `i128`       | Total Down-side pool at terminal time (stroops)                              |
| 8        | `participant_count` | `u32`        | Total unique user participants                                               |
| 9        | `total_pot`         | `i128`       | Total accumulated round pot (stroops)                                        |
| 10       | `fee_amount`        | `i128`       | Protocol fees collected (stroops), `0` for non-competitive paths             |
| 11       | `settled_at_ledger` | `u32`        | Ledger sequence number when the round was archived                           |
| 12       | `confidence`        | `Option<u32>` | Oracle confidence in basis points (`None` for cancel / fallback; staged value for void) |

For dispute-enabled rounds, competitive settlement is staged before this
terminal summary is emitted. The archive status additionally uses `3` =
`Voided` when the permissionless refund path is selected.

### `("round", "pending")`

Emitted after a valid oracle result is staged and all payouts and protocol fees
are deferred for the configured dispute window.

| Position | Field                | Type   | Description                                      |
|----------|----------------------|--------|--------------------------------------------------|
| 0        | `round_id`           | `u64`  | Round awaiting a terminal dispute decision       |
| 1        | `final_price`        | `u128` | Validated oracle settlement price                 |
| 2        | `resolved_at_ledger` | `u32`  | Ledger where the oracle result was staged         |
| 3        | `deadline_ledger`    | `u32`  | First ledger where finalization is permitted      |

### `("round", "voided")`

Emitted when any caller voids a staged round strictly before its deadline. Each
participant is credited exactly their recorded stake and the protocol fee is
zero.

| Position | Field               | Type   | Description                              |
|----------|---------------------|--------|------------------------------------------|
| 0        | `round_id`          | `u64`  | Voided round                             |
| 1        | `participant_count` | `u32`  | Number of refunded participants          |
| 2        | `total_refund`      | `i128` | Sum of full-stake refunds in stroops      |

### `("round", "finalized")`

Emitted when any caller finalizes a staged round at or after its frozen
deadline. The standard settlement and fee policy has completed before emission.

| Position | Field               | Type   | Description                              |
|----------|---------------------|--------|------------------------------------------|
| 0        | `round_id`          | `u64`  | Finalized round                          |
| 1        | `final_price`       | `u128` | Staged oracle settlement price           |
| 2        | `participant_count` | `u32`  | Number of settled participants           |
| 3        | `fee_amount`        | `i128` | Protocol fee collected in stroops        |

Emitted once per participant during round resolution after that participant's settlement
outcome is known. Indexers can use these events to reconstruct the complete participant-level
result of a round without replaying contract storage reads.

| Position | Field          | Type      | Description                                               |
|----------|----------------|-----------|-----------------------------------------------------------|
| 0        | `round_id`     | `u64`     | Round that produced the participant outcome               |
| 1        | `mode`         | `u32`     | Round mode: `0` = UpDown, `1` = Precision                 |
| 2        | `user`         | `Address` | Participant address                                       |
| 3        | `gross_payout` | `i128`    | Amount credited to pending winnings, in stroops           |
| 4        | `outcome_type` | `u32`     | `0` = win, `1` = loss, `2` = refund, `3` = void           |

`gross_payout` is `0` for losses. For refunds, it equals the participant's refunded stake.
For wins, it equals the full pending payout credited by the resolver, including returned
stake and any profit share.

---

### `("outcome", "loss")`

*Additive change added by Issue #168 — schema version stays at **v1**
(additive events do not trigger a version bump per the versioning policy
at the top of this file).*

Emitted per losing participant whenever a round settles competitively
(Issue #168).  Complements the implicit "winner" signal from pending-winnings
accumulation so that
analytics, user notifications, and indexers can detect losses without
inferring them from the absence of payout events.

The payload shape is unified across both modes; the `mode` field selects which
metadata field is meaningful:

- **UpDown mode (`mode = 0`):** `side` is the user's losing direction
  (`0` = Up, `1` = Down). `predicted_price` is fixed at `0`.
- **Precision mode (`mode = 1`):** `predicted_price` is the user's guess in the
  4-decimal price scale. `side` is fixed at `0`. Participants who only
  committed (and did not reveal) carry `predicted_price = 0` because the
  guess is unknowable on-chain until reveal.

Emitted for every participant who placed a bet/prediction and was on the
losing side of a competitive settlement. **Not** emitted for refund paths
(price-unchanged, one-sided pool, min-participants fallback, admin
cancellation, or Precision rounds where **nobody revealed** and all
commitments are refunded) — those cases use their respective refund
outcomes instead. When ≥1 Precision prediction is revealed, unrevealed
commitments forfeit to the pot and **do** emit this loss event
(`predicted_price = 0`).

| Position | Field            | Type      | Description                                                              |
|----------|------------------|-----------|--------------------------------------------------------------------------|
| 0        | `user`           | `Address` | Address of the losing participant                                        |
| 1        | `round_id`       | `u64`     | Round the loss occurred in                                               |
| 2        | `mode`           | `u32`     | Round mode: `0` = UpDown, `1` = Precision                                |
| 3        | `amount`         | `i128`    | Stake amount the user committed (in stroops); the amount they lose       |
| 4        | `side`           | `u32`     | UpDown losing side (`0` = Up, `1` = Down). `0` for Precision mode        |
| 5        | `predicted_price`| `u128`    | Precision guess (4 decimal places). `0` for UpDown mode or unrevealed   |

---

### `("round", "cancelled")`

Emitted when an admin explicitly cancels an active round. All stakes are refunded.

| Position | Field       | Type   | Description                                             |
|----------|-------------|--------|---------------------------------------------------------|
| 0        | `round_id`  | `u64`  | Round that was cancelled                                |
| 1        | `reason`    | `u32`  | Admin-supplied reason code (application-defined)        |
| 2        | `pool_up`   | `i128` | Total Up-side pool at cancellation time (in stroops)    |
| 3        | `pool_down` | `i128` | Total Down-side pool at cancellation time (in stroops)  |

---

### `("round", "fallback")`

Emitted when a round ends below the configured minimum-participants threshold.
All stakes are refunded; no competitive settlement occurs.

| Position | Field               | Type  | Description                                         |
|----------|---------------------|-------|-----------------------------------------------------|
| 0        | `round_id`          | `u64` | Round that triggered the fallback                   |
| 1        | `participant_count` | `u32` | Actual number of participants at resolution time    |
| 2        | `min_required`      | `u32` | Configured minimum that was not met                 |

---

### `("pool", "onesided")`

Emitted when a prediction round settles as a one-sided (degenerate) market (Issue #270).
Triggered when bets/predictions were placed on only one side (e.g., UP only or DOWN only).
Applies the configured deterministic settlement policy (`OneSidedPolicy::Refund` default).

| Position | Field            | Type   | Description                                                              |
|----------|------------------|--------|--------------------------------------------------------------------------|
| 0        | `round_id`       | `u64`  | Round that was settled as one-sided                                      |
| 1        | `policy_code`    | `u32`  | Policy applied: `0` = Refund, `1` = Void, `2` = CarryForward              |
| 2        | `affected_side`  | `u32`  | Side containing positions: `0` = Up, `1` = Down, `2` = Empty             |
| 3        | `refund_amount`  | `i128` | Total stake amount refunded across all participants (in stroops)         |
| 4        | `carry_amount`   | `i128` | Total stake amount carried forward to next round (in stroops)            |
| 5        | `pool_up`        | `i128` | Total Up-side pool at settlement time (in stroops)                       |
| 6        | `pool_down`      | `i128` | Total Down-side pool at settlement time (in stroops)                     |

---

### `("round", "summary")`

Emitted when a round is resolved, cancelled, or refunded. Contains compact settlement data.

| Position | Field               | Type   | Description                                                           |
|----------|---------------------|--------|-----------------------------------------------------------------------|
| 0        | `round_id`          | `u64`  | Round identifier                                                      |
| 1        | `mode`              | `u32`  | Round mode: `0` = UpDown, `1` = Precision                             |
| 2        | `price_start`       | `u128` | Opening price at round start (4 dec.)                                 |
| 3        | `price_final`       | `u128` | Settlement price (or `0` for administrative cancellation) (4 dec.)    |
| 4        | `participant_count` | `u32`  | Total unique user participants in the round                           |
| 5        | `total_pot`         | `i128` | Total accumulated round pot (in stroops)                              |
| 6        | `fee_amount`        | `i128` | Total protocol fees collected from the round pot (in stroops)         |
| 7        | `status`            | `u32`  | Round status: `0` = Resolved, `1` = Cancelled, `2` = FallbackRefund   |
| 8        | `fee_model`         | `u32`  | Fee incidence model: `0` = FeeOnPot, `1` = FeeOnWinnings (Issue #268) |

---


### `("claim", "winnings")`

Emitted when a user successfully claims pending winnings.

| Position | Field    | Type      | Description                             |
|----------|-----------|-----------|-----------------------------------------|
| 0        | `user`   | `Address` | User who claimed                        |
| 1        | `amount` | `i128`    | Amount credited to balance (in stroops) |

---

### `("cashout", "early")`

Emitted when a user exits an UpDown round early (PROTOCOL_SPEC I14).
Not to be confused with `("oracle", "early")`, which concerns oracle rotation.

| Position | Field      | Type      | Description                                                        |
|----------|------------|-----------|--------------------------------------------------------------------|
| 0        | `user`     | `Address` | User who cashed out                                                |
| 1        | `round_id` | `u64`     | Monotonic `Round.round_id` (not `start_ledger`)                    |
| 2        | `side`     | `u32`     | Side of the exited position: `0` = Up, `1` = Down                  |
| 3        | `stake`    | `i128`    | Full stake removed from the side's pool, in stroops                |
| 4        | `cashout`  | `i128`    | Amount credited to pending winnings: `stake - forfeit`, in stroops |
| 5        | `forfeit`  | `i128`    | Penalty kept by the protocol: `floor(stake × penalty_bps / 10_000)`, in stroops |

`cashout + forfeit == stake` always holds. `penalty_bps` is the value set by
`set_early_cashout_bps`. `forfeit` can be `0` if the stake is too small for the
penalty to round up to one stroop.

**Emitted by**: `cash_out_early`. Only allowed in the Running phase
(`bet_end_ledger <= ledger < end_ledger`) of an UpDown round.

**Emission order** within the call (`("cashout","early")` is always last):

1. `("ins", "fee_coll")`: only when `forfeit > 0` and the insurance split
   routes a non-zero share to the fund.
2. `("protocol", "fee_coll")`: only when `forfeit > 0`. `fee_amount` is the
   ops share of the forfeit and `bps_active` echoes `penalty_bps`.
3. `("payout", "outcome")` with `outcome_type = 2` (refund) and
   `gross_payout = cashout`.
4. `("cashout", "early")`.

**Golden tests**: `tests::event_order_golden::golden_cashout_early_*`.

---

### `("mint", "initial")`

Emitted when a new user mints their one-time initial vXLM allocation.

| Position | Field    | Type      | Description                             |
|----------|-----------|-----------|-----------------------------------------|
| 0        | `user`   | `Address` | User who received the allocation        |
| 1        | `amount` | `i128`    | Minted amount (always 10 000 000 000 stroops = 1 000 vXLM) |

---


### `("config", "updated")`

Emitted for every admin configuration mutation when a value is actually written, including immediate setters and timelocked changes when they are applied. This is the canonical audit event for reconstructing configuration history from events alone.

| Position | Field       | Type                  | Description                                      |
|----------|-------------|-----------------------|--------------------------------------------------|
| 0        | `kind`      | `ConfigChangeKind`    | Configuration key that changed.                  |
| 1        | `old_value` | `ConfigChangePayload` | Value observed immediately before the mutation.  |
| 2        | `new_value` | `ConfigChangePayload` | Value written by the mutation.                   |

Example payload for a windows update: `(Windows, Windows(6, 12), Windows(10, 20))`.

`ConfigChangeKind` values currently include `Windows`, `MaxStake`, `MaxUserRoundExposure`, `MaxPendingWinnings`, `OracleStaleThreshold`, `OracleMaxDeviationBps`, `ProtocolFeeBps`, `MinParticipants`, `MaxPrecisionParticipants`, `MintLimit`, `ArchiveRetention`, `CloseBufferLedgers`, and `OracleQuorum`.

---

### `("windows", "updated")`

Emitted when the admin reconfigures the bet and run window lengths.

| Position | Field                | Type  | Description                                  |
|----------|----------------------|-------|----------------------------------------------|
| 0        | `bet_window_ledgers` | `u32` | New bet-acceptance window in ledger counts    |
| 1        | `run_window_ledgers` | `u32` | New round-duration window in ledger counts    |

---

#### `("action", "rejct")` — Diagnostic rejected-action event (Issue #196)

Emitted when a privileged action (admin or oracle) is rejected due to an
auth failure, paused contract, invalid state, or validation error. Enables
operators to diagnose failed privileged transactions from on-chain events
without relying on off-chain error logs.

**Privacy**: the payload contains only the `actor` Address, an `action`
Symbol, and a numeric `reason` code (a `ContractError` variant). No
personally identifiable information, financial amounts, or internal state
is exposed. Operators can match reason codes against the `ContractError`
enum variants in `contracts/src/errors.rs`.

| Position | Field    | Type      | Description                                                        |
|----------|----------|-----------|--------------------------------------------------------------------|
| 0        | `actor`  | `Address` | Address of the authenticated caller whose action was rejected       |
| 1        | `action` | `Symbol`  | Short name of the privileged action (e.g. `"create"`, `"resolve"`) |
| 2        | `reason` | `u32`     | Numeric error code matching a `ContractError` variant               |

**Example action symbols**: `"create"`, `"resolve"`, `"cancel"`, `"migrate"`,
`"withdraw"`, `"hbeat"`, `"arm_ovr"`, `"set_arch"`, `"sched"`,
`"cncl_cfg"`, `"min_par"`, `"max_prec"`, `"mint_lim"`.

**Reason codes** are the integer values of `ContractError` — see
`contracts/src/errors.rs`.

---

---

## `("oracle", "multisum")` — Multi-feed settlement summary (Issue #262)

Emitted when `resolve_round_multi` successfully computes the median price and
passes quorum. Provides a compact summary of the multi-feed resolution before
round settlement proceeds.

| Position | Field               | Type   | Description                                               |
|----------|---------------------|--------|-----------------------------------------------------------|
| 0        | `round_id`          | `u64`  | Round that was resolved                                   |
| 1        | `observation_count` | `u32`  | Total number of feed observations in the payload           |
| 2        | `survivor_count`    | `u32`  | Observations that passed outlier rejection                |
| 3        | `median_price`      | `u128` | Computed median settlement price (4 decimal places)       |
| 4        | `quorum_threshold`  | `u32`  | Configured quorum threshold that was satisfied            |

---

## `("oracle", "nofed")` — Multi-feed quorum failure (Issue #262)

Emitted when `resolve_round_multi` fails because too few observations survived
outlier rejection to meet the configured quorum threshold.

| Position | Field               | Type   | Description                                               |
|----------|---------------------|--------|-----------------------------------------------------------|
| 0        | `round_id`          | `u64`  | Round that failed settlement                              |
| 1        | `median_price`      | `u128` | Computed median price (4 decimal places)                  |
| 2        | `survivor_count`    | `u32`  | Observations that passed outlier rejection                |
| 3        | `quorum_threshold`  | `u32`  | Configured quorum threshold that was NOT met              |

---

## `("oracle", "quorum")` — Quorum config updated (Issue #262)

Emitted when the admin sets or clears the multi-feed oracle quorum
configuration. Emitted both via the direct setter and via timelocked config
application.

| Position | Field                  | Type   | Description                                               |
|----------|------------------------|--------|-----------------------------------------------------------|
| 0        | `min_observations`     | `u32`  | Minimum observations per multi-feed payload (0 if cleared)|
| 1        | `quorum_threshold`     | `u32`  | Minimum surviving observations for quorum (0 if cleared)  |
| 2        | `outlier_threshold_bps`| `u32`  | Max deviation from median before outlier rejection        |

---

## `("oracle", "committee")` — Committee settlement summary (Issue #946)

Emitted by `resolve_round_committee` after the stake-weighted median passed
the stake quorum and the deviation guard, right before the round settles.

| Position | Field               | Type   | Description                                               |
|----------|---------------------|--------|-----------------------------------------------------------|
| 0        | `round_id`          | `u64`  | Monotonic round id that settled                           |
| 1        | `report_count`      | `u32`  | Reports in the payload                                    |
| 2        | `participating`     | `i128` | Stake of the counted (active, de-duplicated) reports      |
| 3        | `total_active`      | `i128` | Total stake of active committee members                   |
| 4        | `median_price`      | `u128` | Stake-weighted median settlement price                    |

---

## `("oracle", "nocmte")` — Committee quorum failure (Issue #946)

Emitted by `resolve_round_committee` when the reporting stake is below the
committee quorum. The call then fails with `InsufficientOracleQuorum` (75), so
the event is visible in simulation and diagnostics only; ledger state is
unchanged and the round stays open (retry, or `cancel_round` to refund).

| Position | Field               | Type   | Description                                               |
|----------|---------------------|--------|-----------------------------------------------------------|
| 0        | `round_id`          | `u64`  | Round that failed settlement                              |
| 1        | `participating`     | `i128` | Stake of the counted reports                              |
| 2        | `total_active`      | `i128` | Total stake of active committee members                   |
| 3        | `quorum_bps`        | `u32`  | Committee quorum that was NOT met                         |

---

## Committee registry events (Issue #946)

All are emitted by admin-only entrypoints. Topic 0 is `"cmte"`.

| Topics | Data | Emitted by |
|--------|------|------------|
| `("cmte", "member")` | `(feeder: Address, stake: i128, active: bool)` | `set_committee_member` (insert or update) |
| `("cmte", "removed")` | `(feeder: Address,)` | `remove_committee_member` |
| `("cmte", "slash")` | `(feeder: Address, slashed: i128, remaining: i128, active: bool)` | `slash_committee_member` |
| `("cmte", "quorum")` | `(quorum_bps: u32,)` | `set_committee_quorum_bps` |

---

## `("collat", "token")` — Real-token collateral enabled (Issue #947)

Emitted once by `set_collateral_token` when the admin switches the contract
from virtual balances to a SEP-41 token before the first round.

| Position | Field   | Type      | Description                          |
|----------|---------|-----------|--------------------------------------|
| 0        | `token` | `Address` | SEP-41 token used as collateral      |

---

## `("oracle", "heartbeat")`

Emitted when the oracle records an on-chain liveness heartbeat.

| Position | Field       | Type  | Description                                                  |
|----------|-------------|-------|--------------------------------------------------------------|
| 0        | `timestamp` | `u64` | Unix epoch seconds when the heartbeat was recorded on-chain  |
| 1        | `status`    | `u32` | Oracle status: `0` = active, `1` = degraded, `2` = offline  |

---

## Oracle rotation events (two-step with mandatory delay)

Oracle rotation uses a two-step flow with a **mandatory 1-hour delay**
(`MIN_ROTATION_DELAY_SECONDS = 3_600`) between proposal and acceptance.
This prevents quiet takeovers — even with admin key compromise, operators
have a full hour to observe the proposal and react.

### `("oracle", "propose")`

Emitted when the admin proposes a new oracle address with an expiry window.

| Position | Field         | Type      | Description                                            |
|----------|---------------|-----------|--------------------------------------------------------|
| 0        | `new_oracle`  | `Address` | Proposed new oracle address                            |
| 1        | `expires_at`  | `u64`     | Unix timestamp when the proposal expires               |

### `("oracle", "accept")`

Emitted when a pending rotation proposal is successfully accepted (after the
mandatory delay has elapsed and before expiry).

| Position | Field             | Type      | Description                               |
|----------|-------------------|-----------|-------------------------------------------|
| 0        | `previous_oracle` | `Address` | Oracle address before the rotation         |
| 1        | `new_oracle`      | `Address` | New oracle address after the rotation      |

### `("oracle", "cancel")`

Emitted when the admin cancels a pending rotation proposal.

| Position | Field         | Type      | Description                                      |
|----------|---------------|-----------|--------------------------------------------------|
| 0        | `new_oracle`  | `Address` | The proposed oracle address that was cancelled    |

### `("oracle", "expired")`

Emitted when an expired proposal is cleaned up (auto-clean in
`get_oracle_rotation_proposal` or during `accept_oracle_rotation`).

| Position | Field         | Type  | Description                                      |
|----------|---------------|-------|--------------------------------------------------|
| 0        | `new_oracle`  | `Address` | The proposed oracle address that expired       |
| 1        | `proposed_at` | `u64` | Unix timestamp when the proposal was created      |
| 2        | `expires_at`  | `u64` | Unix timestamp when the proposal expired          |

### `("oracle", "early")`

Emitted when an attempt to accept a rotation proposal is rejected because the
mandatory delay (`MIN_ROTATION_DELAY_SECONDS`) has not yet elapsed.

| Position | Field           | Type  | Description                                          |
|----------|-----------------|-------|------------------------------------------------------|
| 0        | `new_oracle`    | `Address` | The proposed oracle address                       |
| 1        | `current_ts`    | `u64` | Current ledger timestamp at rejection time            |
| 2        | `earliest_accept` | `u64` | Timestamp at which acceptance will be allowed       |

---

### `("mode", "transition")`

Emitted when the contract's emergency runtime mode is changed by the admin.

| Position | Field      | Type  | Description                                                         |
|----------|------------|-------|---------------------------------------------------------------------|
| 0        | `old_mode` | `u32` | Previous runtime mode: `0` = Normal, `1` = ClaimsOnly, `2` = Paused |
| 1        | `new_mode` | `u32` | New runtime mode: `0` = Normal, `1` = ClaimsOnly, `2` = Paused      |

---

## Example decode mappings

### JavaScript / TypeScript example: filter for losses

```typescript
import { xdr, scValToNative } from "@stellar/stellar-sdk";

function decodeOutcomeLoss(contractEvent: xdr.DiagnosticEvent) {
  const topics = contractEvent.event().body().v0().topics();
  const ns = scValToNative(topics[0]);
  const action = scValToNative(topics[1]);
  if (ns !== "outcome" || action !== "loss") return null;
  const data = scValToNative(contractEvent.event().body().v0().data());
  // [user, round_id, mode, amount, side, predicted_price]
  return { type: "loss", ...data };
}
```

---

### JavaScript / TypeScript (Stellar SDK)

```typescript
import { xdr, scValToNative } from "@stellar/stellar-sdk";

function decodeEvent(contractEvent: xdr.DiagnosticEvent) {
  const topics = contractEvent.event().body().v0().topics();
  const ns = scValToNative(topics[0]) as string;    // e.g. "round"
  const action = scValToNative(topics[1]) as string; // e.g. "created"
  const data = scValToNative(contractEvent.event().body().v0().data());
  return { ns, action, data };
}
```

### Rust (soroban-sdk test utilities)

```rust
use soroban_sdk::{symbol_short, testutils::{Events, TryIntoVal}, Env};

let events = env.events().all();
let resolved = events.iter().find(|(_, topics, _)| {
    topics.get(0).and_then(|t| t.try_into_val(&env).ok()) == Some(symbol_short!("round"))
        && topics.get(1).and_then(|t| t.try_into_val(&env).ok()) == Some(symbol_short!("summary"))
});
```

---

## `("protocol", "fee_coll")` — Competitive-settlement fee accrual

Emitted by every competitive-settlement path (UpDown indexed/legacy, Precision
indexed/legacy) when the protocol fee is enabled (Issue #162). NOT emitted on
refund / cancel / fallback paths — those return users' full stake and the
treasury stays flat.

| Field              | Type          | Description                                                          |
|--------------------|---------------|----------------------------------------------------------------------|
| `round_id`         | `u64`         | The id of the settled round.                                          |
| `fee_amount`       | `i128`        | Stroops routed to the on-chain treasury this round.                   |
| `treasury_balance` | `i128`        | Cumulative treasury balance AFTER this round's credit.                |
| `bps_active`       | `u32`         | The fee's bps that produced `fee_amount` (echoes storage).            |
| `fee_model`        | `u32`         | Fee incidence model: `0` = FeeOnPot, `1` = FeeOnWinnings (Issue #268).|

**Topics**: `("protocol", "fee_coll")`
**Source contracts**: `VirtualTokenContract`
**Emitted by**: `_record_winnings_indexed`, `_record_winnings_legacy`,
`_resolve_precision_mode`, `_resolve_precision_legacy`, and `cash_out_early`
(for the early-exit forfeit; see [`("cashout", "early")`](#cashout-early)).
When an insurance split is configured, `("ins", "fee_coll")` is emitted
immediately before this event for the same fee (see
[Insurance fund events](#insurance-fund-events-issue-367)).

The conservation invariant
`Σ payout_i + fee_amount == total_pot` holds for every emission. In the
UpDown pathological case `fee > losing_pool` (very thin losing-side
liquidity near the bps cap, FeeOnPot model only) the spillover is deducted
from `winning_pool` so the invariant still holds and winners receive only
their residual principal — documented inline in `_apply_protocol_fee_updown`.

Under `FeeOnWinnings` (Issue #268) the fee is calculated only on the net
profit (losing_pool in UpDown; pot - winner_stakes in Precision), so
winners always retain their full principal and the spillover guard is never
triggered.

---

## `("protocol", "fee_bps_set")` — Timelocked fee schedule applied

Emitted exactly once when a previously-scheduled `ProtocolFeeBps` change
passes its `activation_ledger` and is written to storage (Issue #162).

| Field   | Type          | Description                                              |
|---------|---------------|----------------------------------------------------------|
| `bps`   | `Option<u32>` | New fee (None = fee disabled; Some(bps) = active).       |

**Topics**: `("protocol", "fee_bps_set")`
**Source contracts**: `VirtualTokenContract`
**Emitted by**: `_apply_config_payload` arm for `ConfigChangeKind::ProtocolFeeBps`.

---

## `("protocol", "fee_withdrawn")` — Treasury drain to recipient

Emitted when the admin drains accumulated fees to an on-chain recipient
(Issue #162). Recipient receives the credited amount through the existing
`PendingWinnings` → `claim_winnings` flow used by competitive payouts and
refunds, so no new authorization surface is added.

| Field           | Type     | Description                                              |
|-----------------|----------|----------------------------------------------------------|
| `recipient`     | `Address`| The credited account.                                    |
| `amount`        | `i128`   | Stroops transferred out of the treasury this call.       |
| `new_treasury`  | `i128`   | Treasury balance after withdrawal.                       |

**Topics**: `("protocol", "fee_withdrawn")`
**Source contracts**: `VirtualTokenContract`
**Emitted by**: `withdraw_protocol_fee`.

---

## `("template", "set")` — Round template stored

Emitted when the admin stores or overwrites the round-creation blueprint
used by `create_next_from_template`.

| Field         | Type          | Description                                    |
|---------------|---------------|-------------------------------------------------|
| `start_price` | `u128`        | Starting price the next round will use.         |
| `mode`        | `u32`         | Round mode: `0` = UpDown, `1` = Precision.       |

**Topics**: `("template", "set")`
**Source contracts**: `VirtualTokenContract`
**Emitted by**: `set_round_template`.

---

## `("template", "cleared")` — Round template removed

Emitted when the admin clears the configured round template.

| Field     | Type  | Description                                  |
|-----------|-------|-----------------------------------------------|
| `ledger`  | `u32` | Ledger sequence number at which it was cleared.|

**Topics**: `("template", "cleared")`
**Source contracts**: `VirtualTokenContract`
**Emitted by**: `clear_round_template`.

---

## `("template", "applied")` — Next round created from template

Emitted when `create_next_from_template` successfully creates a round from
the stored blueprint. Always accompanied by a `("round", "created")` event
from the underlying `create_round` call.

| Field         | Type   | Description                                   |
|---------------|--------|------------------------------------------------|
| `round_id`    | `u64`  | Id of the newly created round.                  |
| `start_price` | `u128` | Starting price used (from the template).        |
| `mode`        | `u32`  | Round mode used: `0` = UpDown, `1` = Precision. |

**Topics**: `("template", "applied")`
**Source contracts**: `VirtualTokenContract`
**Emitted by**: `create_next_from_template`.

---

## `("season", "reset")` — Leaderboard season archived and advanced

Emitted when the admin resets the active leaderboard season. The ending
season's bounded rankings are frozen into a permanent `SeasonArchive` before
the season id advances; per-user season stats (`SeasonUserStats`) for the
ended season are never deleted and remain independently queryable.

| Field               | Type  | Description                                          |
|---------------------|-------|-------------------------------------------------------|
| `season_id`         | `u32` | Id of the season that was just archived.               |
| `new_season_id`     | `u32` | Id of the newly-active season (`season_id + 1`).        |
| `ended_at_ledger`    | `u32` | Ledger sequence number at which the season ended.       |
| `participant_count` | `u32` | Distinct addresses present in the archived rankings.    |

**Topics**: `("season", "reset")`
**Source contracts**: `VirtualTokenContract`
**Emitted by**: `reset_leaderboard_season`.
**Golden test**: `tests::event_order_golden::golden_season_reset_*`.

---

## Governance events (dual approval, Issue #272)

All governance events use topic0 `"gov"`. Payload fields are positional and
pinned by `tests::event_order_golden` (Issue #568): adding, removing or
reordering a field is a breaking change for indexers.

`action_code` values: `0` PauseProtocol, `1` UnpauseProtocol,
`2` SetProtocolFeeBps, `3` WithdrawProtocolFee, `4` SetTreasuryAddress,
`5` SetAdmin, `6` SetOracle, `7` WithdrawInsuranceFund,
`8` SetInsuranceSplitBps, `9` SetInsuranceCoverageBps.

### `("gov", "appr_set")` — Secondary approver configured

| Position | Field      | Type      |
|----------|------------|-----------|
| 0        | `admin`    | `Address` |
| 1        | `approver` | `Address` |

**Emitted by**: `set_gov_approver`.

### `("gov", "proposed")` — Proposal created

| Position | Field               | Type      | Description                                                   |
|----------|---------------------|-----------|---------------------------------------------------------------|
| 0        | `proposal_id`       | `u64`     | Monotonic id (starts at 1).                                   |
| 1        | `proposer`          | `Address` | Admin or approver who proposed.                               |
| 2        | `action_code`       | `u32`     | See table above.                                              |
| 3        | `expires_at_ledger` | `u32`     | `created_at_ledger + ttl`; `ttl` is `custom_ttl` or `get_gov_proposal_ttl()`. |

**Emitted by**: `propose_gov_action`.

### `("gov", "approved")` — Proposal approved

| Position | Field         | Type      |
|----------|---------------|-----------|
| 0        | `proposal_id` | `u64`     |
| 1        | `approver`    | `Address` |

**Emitted by**: `approve_gov_proposal`.

### `("gov", "executed")` — Proposal executed

| Position | Field         | Type      |
|----------|---------------|-----------|
| 0        | `proposal_id` | `u64`     |
| 1        | `executor`    | `Address` |
| 2        | `action_code` | `u32`     |

Always the **last** event of `execute_gov_proposal`. Side-effect events of the
action are emitted first, in the same invocation; e.g. `PauseProtocol` /
`UnpauseProtocol` emit `("mode", "transition")` immediately before `executed`.

### `("gov", "cancel")` — Proposal cancelled

| Position | Field         | Type      |
|----------|---------------|-----------|
| 0        | `proposal_id` | `u64`     |
| 1        | `canceller`   | `Address` |

**Emitted by**: `cancel_gov_proposal` (from `Pending`, `Approved` or `Expired`).

### `("gov", "expired")` — Proposal found expired

| Position | Field            | Type  |
|----------|------------------|-------|
| 0        | `proposal_id`    | `u64` |
| 1        | `current_ledger` | `u32` |

Published by `approve_gov_proposal` / `execute_gov_proposal` right before they
return `ProposalExpired`. Because the call fails, the host rolls the event
back, so **it never reaches the ledger** today. Indexers should derive expiry
from `expires_at_ledger` in `("gov", "proposed")` instead.

---

## Constitution amendment events (Issue #363)

All constitution events use topic0 `"const"`. Lifecycle and error codes are
described in [GOVERNANCE.md](../GOVERNANCE.md#constitution-amendments-issue-363).
Failed calls emit nothing that reaches the ledger.

### `("const", "estab")` — Constitution established

| Position | Field                    | Type   | Description                                  |
|----------|--------------------------|--------|----------------------------------------------|
| 0        | `veto_window_ledgers`    | `u32`  | Veto window length; `0` = same ledger only   |
| 1        | `timelock_ledgers`       | `u32`  | Delay after the veto window before activation |
| 2        | `dual_approval_required` | `bool` | Stored flag (not yet enforced)               |

**Emitted by**: `establish_constitution` (once per contract).

### `("const", "amend")` — Amendment proposed

| Position | Field                 | Type      | Description                                       |
|----------|-----------------------|-----------|---------------------------------------------------|
| 0        | `amendment_id`        | `u64`     | Monotonic id (starts at 1)                        |
| 1        | `proposer`            | `Address` | Admin or approver                                 |
| 2        | `parameter_name`      | `Symbol`  | Parameter the amendment targets                   |
| 3        | `veto_deadline`       | `u32`     | Last ledger a veto is accepted (inclusive)        |
| 4        | `activation_deadline` | `u32`     | Activation is allowed from `activation_deadline + 1` |

The proposed `new_value` is not in the event; read it with `get_amendment`.

**Emitted by**: `propose_amendment`.

### `("const", "vetoed")` — Amendment vetoed

| Position | Field          | Type      |
|----------|----------------|-----------|
| 0        | `amendment_id` | `u64`     |
| 1        | `vetoer`       | `Address` |

**Emitted by**: `veto_amendment`.

### `("const", "actv")` — Amendment activated

| Position | Field          | Type      | Description               |
|----------|----------------|-----------|---------------------------|
| 0        | `amendment_id` | `u64`     |                           |
| 1        | `activator`    | `Address` |                           |
| 2        | `ledger`       | `u32`     | Ledger of the activation  |

**Emitted by**: `activate_amendment`.

**Tests**: `tests::governance::test_amendment_*`, `test_constitution_*`.

---

## Insurance fund events (Issue #367)

All insurance events use topic0 `"ins"`. Amounts are in stroops and basis
points are out of `10_000`. Every `env.events().publish` in
`contracts/src/insurance.rs` is listed here.

| Topic                   | Emitted by                                                   | Changes fund balance |
|-------------------------|--------------------------------------------------------------|----------------------|
| `("ins", "split")`      | `set_insurance_split_bps`, governance `SetInsuranceSplitBps`  | no                   |
| `("ins", "covcfg")`     | `set_insurance_coverage_bps`, governance `SetInsuranceCoverageBps` | no              |
| `("ins", "evlist")`     | `set_insurance_eligible_events`                              | no                   |
| `("ins", "fee_coll")`   | protocol fee collection (settlement and early cash-out)      | +                    |
| `("ins", "coverage")`   | `cancel_round` with an eligible reason                       | −                    |
| `("ins", "topup")`      | `top_up_insurance_fund`                                      | +                    |
| `("ins", "withdraw")`   | `withdraw_insurance_fund`, governance `WithdrawInsuranceFund` | −                   |

A monitor can rebuild the fund balance from `fee_coll`, `coverage`, `topup`
and `withdraw` alone. Each of these carries the balance after the change as
its last field.

### `("ins", "split")` — Fee split changed

| Position | Field     | Type  | Description                                  |
|----------|-----------|-------|----------------------------------------------|
| 0        | `old_bps` | `u32` | Previous share of protocol fees sent to the fund |
| 1        | `new_bps` | `u32` | New share (max `5_000`)                      |

### `("ins", "covcfg")` — Coverage ratio changed

| Position | Field     | Type  | Description                                       |
|----------|-----------|-------|---------------------------------------------------|
| 0        | `old_bps` | `u32` | Previous coverage paid per refunded stake         |
| 1        | `new_bps` | `u32` | New coverage (max `10_000`)                       |

### `("ins", "evlist")` — Eligible cancel reasons replaced

| Position | Field   | Type  | Description                                      |
|----------|---------|-------|--------------------------------------------------|
| 0        | `count` | `u32` | Number of entries in the new whitelist           |

The payload is a one-element tuple holding the list length, not the list. Read
the entries with `get_insurance_eligible_events`. Discriminants:
`0` OracleOutage, `1` OracleDeviation, `2` FallbackRefund. They correspond to
`cancel_round` reasons `1`, `2` and `3`.

### `("ins", "fee_coll")` — Fee share credited to the fund

| Position | Field              | Type   | Description                          |
|----------|--------------------|--------|--------------------------------------|
| 0        | `round_id`         | `u64`  | Round whose fee was split            |
| 1        | `insurance_amount` | `i128` | `floor(fee × split_bps / 10_000)`     |
| 2        | `new_fund_balance` | `i128` | Fund balance after the credit         |

Emitted only when the split is non-zero and the share rounds up to at least
one stroop. It is always immediately followed by `("protocol", "fee_coll")`
for the same fee, whose `fee_amount` is the remaining ops share.

### `("ins", "coverage")` — Coverage paid on an eligible cancel

| Position | Field              | Type   | Description                                         |
|----------|--------------------|--------|-----------------------------------------------------|
| 0        | `round_id`         | `u64`  | Cancelled round                                     |
| 1        | `distributed`      | `i128` | Amount taken from the fund, capped at its balance   |
| 2        | `new_fund_balance` | `i128` | Fund balance after the payout                       |

Emitted inside `cancel_round` when the reason is whitelisted, `coverage_bps > 0`
and the fund is non-empty. `distributed` is shared across participants
pro rata to stake and credited to pending winnings, on top of their refunds.

### `("ins", "topup")` — Admin funded the pool

| Position | Field              | Type      | Description                           |
|----------|--------------------|-----------|---------------------------------------|
| 0        | `admin`            | `Address` | Admin whose vXLM balance was debited  |
| 1        | `amount`           | `i128`    | Amount added                          |
| 2        | `new_fund_balance` | `i128`    | Fund balance after the top-up         |

### `("ins", "withdraw")` — Fund withdrawn

| Position | Field              | Type      | Description                            |
|----------|--------------------|-----------|----------------------------------------|
| 0        | `recipient`        | `Address` | Credited via pending winnings          |
| 1        | `amount`           | `i128`    | Amount withdrawn                       |
| 2        | `new_fund_balance` | `i128`    | Fund balance after the withdrawal      |

There are two paths with the same payload. The direct path,
`withdraw_insurance_fund`, is only available while no governance approver is
set; otherwise it returns `GovUnauthorized`. The governance path
(`WithdrawInsuranceFund`, action code `7`) is followed in the same call by
`("gov", "executed")`.

**Golden tests**: `tests::event_order_golden::golden_insurance_*`, plus
`golden_cashout_early_down_with_insurance_split` for `fee_coll`.

---

## `("storage", "touch")` — Batch TTL extension

| Position | Field     | Type  | Description                                                   |
|----------|-----------|-------|---------------------------------------------------------------|
| 0        | `touched` | `u32` | Allowlisted keys that existed and had their TTL extended.     |
| 1        | `skipped` | `u32` | Allowlisted keys that were absent from storage (no-op).       |

Emitted once per successful call, including an empty batch (`(0, 0)`).
A non-allowlisted key aborts the call, so no `touch` event is emitted.

**Emitted by**: `batch_touch_ttl`.
**Golden test**: `tests::event_order_golden::golden_storage_touch_*`.

---

## `("oracle", "hblocked")` — Heartbeat health gate blocked settlement

Emitted when `resolve_round` is blocked by the heartbeat health gate in strict mode
(Issue #264). The round remains active; the oracle or admin must address the heartbeat
state before retrying.

| Position | Field       | Type   | Description                                    |
|----------|-------------|--------|------------------------------------------------|
| 0        | `round_id`  | `u64`  | Round id that was blocked from settlement       |

**Topics**: `("oracle", "hblocked")`
**Source contracts**: `VirtualTokenContract`
**Emitted by**: `resolve_round` (heartbeat health gate, strict mode).

---

## `("oracle", "hoverride")` — Heartbeat health gate override consumed

Emitted when the admin-armed heartbeat health override is consumed during
`resolve_round`, allowing settlement to proceed past the gate (Issue #264).

| Position | Field       | Type   | Description                                    |
|----------|-------------|--------|------------------------------------------------|
| 0        | `round_id`  | `u64`  | Round id for which the override was consumed    |

**Topics**: `("oracle", "hoverride")`
**Source contracts**: `VirtualTokenContract`
**Emitted by**: `resolve_round` (heartbeat health gate override path).

---

---

## Field units quick reference

| Concept        | Unit       | Scale factor | Example                              |
|----------------|------------|--------------|--------------------------------------|
| Token amount   | stroops    | × 10 000 000 | 1 vXLM = `10_000_000`               |
| XLM price      | 4 dec.     | × 10 000     | 0.2297 XLM = `2297`                 |
| Duration       | ledgers    | ~5 s/ledger  | 12 ledgers ≈ 60 seconds             |
| Timestamp      | Unix epoch | seconds      | `1_700_000_000` = 2023-11-14 ~22:13 |

---

## Dispute staging event cross-reference (Schema v3)

Dispute staging (`set_dispute_ledgers`, `void_round`, `finalize_round`) relies on the following canonical events under `CURRENT_SCHEMA_VERSION = 3`:

- `("round", "pending")` — emitted when `resolve_round`, `resolve_round_multi`, or `resolve_round_committee` stages a `PendingOutcome` (`dispute_ledgers > 0`).
- `("round", "voided")` — emitted when `void_round` refunds all participants before `deadline_ledger`.
- `("round", "finalized")` — emitted when `finalize_round` completes settlement at or after `deadline_ledger`.
- `("config", "updated")` — emitted by `set_dispute_ledgers` and timelocked `apply_config_change` with `ConfigChangeKind::DisputeLedgers`, `ConfigChangePayload::DisputeLedgers(old)`, and `ConfigChangePayload::DisputeLedgers(new)`.
- `("round", "summary")` and `("payout", "outcome")` — emitted on terminal `void_round` / `finalize_round`; note that in `contracts/src/types.rs`, `RoundArchiveStatus::Voided = 3` and `UserOutcomeType::Void = 4` (`Cancel = 3`).
