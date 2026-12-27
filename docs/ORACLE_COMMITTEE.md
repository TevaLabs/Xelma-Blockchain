# Stake-Weighted Oracle Committee & On-Chain Aggregation

## Overview

The **Stake-Weighted Oracle Committee** is an optional settlement path that
replaces trust in a single price signer with a set of registered feeders, each
weighted by stake. A round settles at the **stake-weighted median** of the
feeder reports, and only when the reporting stake reaches a configurable
**quorum**. Slashing reduces a misbehaving feeder's weight and can remove it from
the active set.

The committee path is additive. The legacy single-oracle `resolve_round` and
the multi-feed `resolve_round_multi` are unchanged and keep working; operators
choose a path per resolution.

---

## Storage & Data Types

| Type | Shape | Notes |
| --- | --- | --- |
| `CommitteeMember` | `{ feeder: Address, stake: i128, active: bool, registered_at: u64 }` | `registered_at` is the ledger timestamp of first registration and survives updates. |
| `FeederReport` | `{ feeder: Address, price: i128, timestamp: u64 }` | One price observation, authorised by `feeder`. |
| `CommitteePayload` | `{ reports: Vec<FeederReport>, round_id: u32, nonce: u64, network_id: BytesN<32>, contract_addr: Address, timestamp: u64 }` | Envelope submitted by the oracle to `resolve_round_committee`. |
| `AggregatedOraclePrice` | `{ price: i128, total_stake_weight: i128, quorum_reached: bool }` | `total_stake_weight` is the stake of the counted reports. |

| Storage key | Type | Default |
| --- | --- | --- |
| `DataKeyCore::Ext(DataKeyExt::CommitteeMembers)` | `Vec<CommitteeMember>` | empty (committee path disabled) |
| `DataKeyCore::Ext(DataKeyExt::CommitteeQuorumBps)` | `u32` | `6600` (66%) |

Both keys are persistent, additive (see [`MIGRATION.md`](../MIGRATION.md)) and
TTL-extended on write. The registry holds at most `MAX_COMMITTEE_MEMBERS = 32`
entries.

---

## Aggregation Algorithm

`OracleCommittee::aggregate_reports(env, reports, members, quorum_bps)`:

1. **Active stake.** `total_active = Σ stake` over members with `active == true`.
2. **Filter reports.** A report is *counted* only if its feeder is a registered,
   active member. Inactive and unknown feeders are ignored, and so are repeat
   reports from a feeder that was already counted (the first one wins).
3. **Sort** the counted `(price, stake)` pairs by price.
4. **Stake-weighted median.** Walk the sorted list adding up stake. The median
   is the first price at which `2 × cumulative ≥ participating`, where
   `participating` is the stake of the counted reports:
   - if `2 × cumulative > participating`, that price is the median;
   - if `2 × cumulative == participating` (an exact 50% split) and a higher price
     follows, the median is the midpoint `price + (next − price) / 2`, using
     integer division that rounds toward the lower price.
5. **Quorum.** `quorum_reached = participating > 0 && participating ≥ ceil(total_active × quorum_bps / 10_000)`.
   `OracleCommittee::required_stake` computes the ceiling without overflow, so
   the check is exactly `participating × 10_000 ≥ total_active × quorum_bps`.

The quorum only decides `quorum_reached`. It never changes the median.

If no report is counted, the function returns `price = 0`,
`total_stake_weight = 0`, `quorum_reached = false`.

### Worked examples

These are the exact cases asserted in `contracts/src/oracle_committee.rs` unit
tests and `contracts/src/tests/oracle_committee_settlement.rs`. Prices use 7
decimals (`1_0000000` = 1.00).

| Reports (price @ stake) | Total stake | Cumulative walk | Median |
| --- | ---: | --- | ---: |
| 100 @ 10, 105 @ 30, 110 @ 20 | 60 | 10 → 40 (40×2 > 60) | **105** |
| 100 @ 10, 101 @ 10, 120 @ 50 (whale) | 70 | 10 → 20 → 70 | **120** |
| 100 @ 25, 104 @ 25, 110 @ 50 | 100 | 25 → 50 (exact half) | **(104 + 110) / 2 = 107** |
| 1.00 @ 50, 1.10 @ 50 (stake 20 member silent) | 100 participating of 120 | 50 (exact half) | **1.05** |

The order of reports in the payload does not change the result.

### Quorum examples (default 6 600 bps)

| Active stake | Reporting stake | Required | `quorum_reached` |
| ---: | ---: | ---: | --- |
| 100 (50/30/20) | 80 (50+30) | 66 | true |
| 100 (50/30/20) | 50 | 66 | false |
| 3 | 2 | `ceil(3 × 0.66) = 2` | true |
| 100 at 6 601 bps | 66 | 67 | false |

### `InvalidAmount` paths

No `ContractError` codes changed. `aggregate_reports` returns
`ContractError::InvalidAmount` (code 17) when:

- `reports` is empty;
- `quorum_bps > 10_000`;
- an active member has `stake ≤ 0`;
- the committee has no active stake;
- a counted report has `price ≤ 0` (reports from ignored feeders are not checked).

It returns `ContractError::Overflow` if summing stake overflows `i128`.
`slash_feeder` returns `InvalidAmount` for a slash amount `≤ 0`.

---

## Registry (admin)

All mutators require the admin's auth and a supported schema, and they are
rejected while the contract is paused.

| Entrypoint | Behaviour | Errors |
| --- | --- | --- |
| `set_committee_member(feeder, stake, active)` | Upsert a member. Preserves `registered_at` on update. | `InvalidAmount` if `stake ≤ 0` or the registry already has 32 members |
| `remove_committee_member(feeder)` | Delete a member. | `InvalidAmount` if `feeder` is unknown |
| `slash_committee_member(feeder, amount) -> i128` | Reduce stake by `min(amount, stake)`. A member whose stake reaches 0 is deactivated. Returns the amount slashed. | `InvalidAmount` if `amount ≤ 0` or `feeder` is unknown |
| `set_committee_quorum_bps(bps)` | Set the quorum threshold. | `InvalidAmount` unless `1 ≤ bps ≤ 10_000` |
| `get_committee_members()` | Read the registry. | — |
| `get_committee_quorum_bps()` | Read the threshold (default `6600`). | — |

Stake here is a **weight**: the registry does not move tokens. Bonded,
token-backed stake is out of scope for this release.

---

## Settlement: `resolve_round_committee(payload)`

Checks run in this order. Any error rolls back the whole invocation.

1. `payload.reports` is empty or longer than `MAX_ORACLE_OBSERVATIONS` → `TooFewObservations`; any report price `≤ 0` → `InvalidPrice`.
2. The configured oracle authorises the call (`oracle.require_auth()`), then the pause check runs.
3. No active committee member → `OracleNotSet`; no active round → `NoActiveRound`.
4. The envelope checks are shared with `resolve_round_multi`: `round_id` binding (`InvalidOracleRound`), `network_id` and `contract_addr` (both `OracleNetworkMismatch`), timestamp window and future data, the heartbeat gate in strict mode, nonce consumption, and the round end ledger (`RoundNotEnded`).
5. Per report: `timestamp > now` → `FutureOracleData`; timestamp before the round start minus the allowed skew → `OracleTimestampOutsideWindow`; the same feeder twice → `DuplicateOracleSource`. Each feeder must authorise its report (`feeder.require_auth()`).
6. Aggregate. **No quorum →** emit `("oracle", "nocmte")` and return `InsufficientOracleQuorum` (code 75). Because the invocation fails, nothing is written and no event persists on-chain. Simulation and diagnostics still show the event, and the round stays open, so the admin can retry with more reports or use `cancel_round`, which refunds every participant.
7. Deviation guard (`OracleDeviationExceeded`), identical to the other paths.
8. Emit `("oracle", "committee")`, record a TWAP sample and settle the round through the same `_settle_round_with_price` used by the other paths.

Events are specified in [`docs/EVENT_SCHEMA.md`](./EVENT_SCHEMA.md).

---

## Compatibility

- Additive ABI: new entrypoints and new `contracttype`s only; no signatures
  changed. Per [`COMPATIBILITY_POLICY.md`](../COMPATIBILITY_POLICY.md) this is a
  **MINOR** bump.
- Additive storage: two new `DataKeyExt` variants; no migration needed.
- Legacy `resolve_round` and `resolve_round_multi` remain the default paths
  until operators register a committee.
