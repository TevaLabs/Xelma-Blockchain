# Compatibility Policy

This document defines the protocol-level semantic versioning policy for Xelma contract ABI, storage layout, and event schema changes. It gives contributors and integrators clear rules for classifying impact and communicating migration expectations.

---

## Versioning Model

Xelma follows [Semantic Versioning 2.0](https://semver.org):

| Version component | When to bump | Trigger examples |
|---|---|---|
| **MAJOR** | Breaking change | Removed/renamed public entry point, storage key removed or retyped, event topic changed |
| **MINOR** | Backward-compatible addition | New public entry point, new optional storage key, new event topic alongside existing ones |
| **PATCH** | Bug fix with no observable ABI/storage/event change | Internal logic correction, bounds tightened, error message clarified |

---

## What Counts as a Breaking Change

### ABI (contract entry points)
| Change | Breaking? |
|---|---|
| Remove a public function | Yes — MAJOR |
| Rename a public function | Yes — MAJOR |
| Add or remove a required parameter | Yes — MAJOR |
| Add an optional parameter (with sensible default) | No — MINOR |
| Add a new public function | No — MINOR |
| Change a return type | Yes — MAJOR |
| Remove or rename a dispute entrypoint (`void_round`, `finalize_round`, `set_dispute_ledgers`, `get_dispute_ledgers`) | Yes — MAJOR |
| Change authorization, deadline rules, or refund/settlement semantics of a dispute entrypoint | Yes — MAJOR |
| Add a new dispute entrypoint | No — MINOR |

### Storage layout
| Change | Breaking? |
|---|---|
| Remove a `DataKey` variant | Yes — MAJOR |
| Rename a `DataKey` variant | Yes — MAJOR |
| Change the value type stored under an existing key | Yes — MAJOR |
| Add a new `DataKey` variant | No — MINOR |
| Add a new field to a stored struct (with serialization compat) | See note |
| Remove or re-key `DataKeyScoped::PendingOutcome(u64)` or dispute-window (`DisputeLedgers`) storage | Yes — MAJOR |
| Change `PendingOutcome` struct fields or persistence tier (persistent storage) | Yes — MAJOR |
| Add a new optional dispute storage key without altering `PendingOutcome` | No — MINOR |

> **Note on struct field additions:** Soroban encodes contract types as XDR. Adding a field to a `#[contracttype]` struct changes its XDR encoding and is therefore a MAJOR change unless the old encoding can still be decoded (e.g. via a migration path documented in `MIGRATION.md`).

### Events
| Change | Breaking? |
|---|---|
| Change an existing event topic string | Yes — MAJOR |
| Remove an existing event | Yes — MAJOR |
| Add a new event | No — MINOR |
| Add a field to an existing event payload | Yes — MAJOR (consumers expecting fixed arity will break) |
| Remove a field from an existing event payload | Yes — MAJOR |
| Change dispute event topics (`("round", "pending")`, `("round", "voided")`, `("round", "finalized")`) or payloads | Yes — MAJOR |
| Add a new dispute event or an optional field on an additive dispute surface | No — MINOR |

### Errors
| Change | Breaking? |
|---|---|
| Remove a `ContractError` variant | Yes — MAJOR |
| Renumber a `ContractError` variant | Yes — MAJOR |
| Add a new `ContractError` variant | No — MINOR |
| Change which error a code path returns | MAJOR if callers check the specific variant |

---

## Release Checklist

Before merging a PR that includes contract changes, the author must annotate their diff against this matrix:

- [ ] Identify every ABI, storage, or event change in the PR.
- [ ] Classify each change as MAJOR / MINOR / PATCH using the tables above.
- [ ] Set the PR title prefix accordingly: `feat!` (MAJOR), `feat` (MINOR), `fix` (PATCH).
- [ ] Update `Cargo.toml` version to reflect the highest-severity change.
- [ ] If MAJOR: add a migration section to `MIGRATION.md` describing how existing deployments should upgrade.
- [ ] If MAJOR: confirm that bindings are regenerated (`npm run build` in `bindings/`) and parity tests pass (`npm run test:parity`).

---

## Common Scenarios

### Adding a new validation error to an existing function

**Example:** `create_round` now returns `StartPriceTooHigh` instead of `InvalidPrice` for oversized prices.

**Classification:** MAJOR — callers that match `InvalidPrice` will no longer match the new path.

**Migration:** Document the new variant in release notes; integrators must handle the new error code.

---

### Adding a new optional config entry point (`set_max_stake`)

**Classification:** MINOR — new callable function, no existing behavior changed.

**Migration:** None required. Integrators may opt in.

---

### Adding a one-sided pool event (`pool/onesided`)

**Classification:** MINOR — new event emitted in a previously silent code path; existing event listeners are unaffected.

**Migration:** None required. Indexers may subscribe to the new topic.

---

### Oracle committee settlement and real-token collateral (#946, #947)

**Classification:** MINOR. The change adds entrypoints
(`resolve_round_committee`, `set/remove/slash_committee_member`,
`set/get_committee_quorum_bps`, `get_committee_members`,
`set/get_collateral_token`), adds `DataKeyExt` variants (`CommitteeMembers`,
`CommitteeQuorumBps`, `CollateralToken`), adds event topics (`cmte/*`,
`oracle/committee`, `oracle/nocmte`, `collat/token`) and adds the
`ContractError` variants `CollateralTransferFailed` (103) and
`CollateralModeLocked` (104). No existing signature, key, event or error code
changed. Virtual-balance deployments behave exactly as before.

**Migration:** None required. See [`MIGRATION.md`](./MIGRATION.md#oracle-committee-registry-and-real-token-collateral-946-947).

---

### Removing the legacy `UpDownPositions` storage key

**Classification:** MAJOR — any reader relying on the legacy key will find it absent.

**Migration:** Document the cutover ledger height. Integrators must migrate before that height.

---

### Dispute staging storage and surface (`CURRENT_SCHEMA_VERSION = 3`)

Under on-chain storage schema version **3** (`CURRENT_SCHEMA_VERSION: u32 = 3` in `contracts/src/common.rs`), the dispute staging surface consists of:

- **Entrypoints (`contracts/src/contract.rs`):** `set_dispute_ledgers(ledgers: u32)`, `get_dispute_ledgers() -> u32`, `void_round(round_id: u64)`, `finalize_round(round_id: u64)`, timelocked `ConfigChangeKind::DisputeLedgers` updates, and staging inside `resolve_round` / `resolve_round_multi` / `resolve_round_committee` when `dispute_ledgers > 0`.
- **Storage (`contracts/src/types.rs`, `contracts/src/storage.rs`, `contracts/src/config.rs`):** `DataKeyScoped::PendingOutcome(u64)` storing `PendingOutcome` (`round`, `final_price`, `confidence`, `resolved_at_ledger`, `deadline_ledger`) in **persistent** storage with `TTL_BUMP_THRESHOLD` / `TTL_BUMP_AMOUNT` refresh on read/write; `"DisputeLedgers"` persistent `Symbol` (and `DataKeyCore::DisputeLedgers` / `DataKeyScoped::PendingConfigChange(ConfigChangeKind::DisputeLedgers)`); plus round-scoped `RoundParticipants(round_id)` and user position keys retained until `_clear_dispute_round_storage` runs on `void_round` or `finalize_round`.
- **Events (`contracts/src/settlement.rs`, `contracts/src/config.rs`):** `("round", "pending")`, `("round", "voided")`, `("round", "finalized")`, `("round", "summary")` (`RoundArchiveStatus::Voided = 3`), `("payout", "outcome")` (`UserOutcomeType::Void = 4`), and `("config", "updated")` (`ConfigChangeKind::DisputeLedgers`).

**MAJOR examples (breaking under schema v3):**
- Removing or renaming `void_round` or `finalize_round`, or changing `void_round` from permissionless to admin-only.
- Changing deadline semantics (e.g. allowing `void_round` at or after `deadline_ledger`, or allowing `finalize_round` before `deadline_ledger`).
- Removing, re-keying, or changing the value type or fields of `DataKeyScoped::PendingOutcome(u64)` / `PendingOutcome` (breaks XDR decoding on schema v3).
- Changing the topic or positional payload fields of `("round", "pending")`, `("round", "voided")`, or `("round", "finalized")`.

**MINOR examples (backward-compatible under schema v3):**
- Adding a new read-only query entrypoint such as `get_pending_outcome(round_id)` or a new optional dispute hook without altering `void_round` / `finalize_round`.
- Emitting an additive dispute event (e.g. a new `("round", "disputed")` topic) or adding an optional field on a new additive dispute surface while leaving existing topics unchanged.
- Adding a new optional dispute storage key without modifying `PendingOutcome`.

**PATCH examples:**
- Documentation clarifications or internal refactors (such as `_clear_dispute_round_storage` cleanup ordering) that preserve the ABI, storage layout, events, and observable semantics.

---

## Maintainer Notes

- The canonical ABI surface is the set of `pub fn` items in `contracts/src/contract.rs`.
- The canonical storage schema is the `DataKey` enum in `contracts/src/types.rs`.
- The canonical event schema is the `env.events().publish(…)` calls in `contracts/src/contract.rs`, with topics and payloads documented inline.
- When in doubt, treat a change as MAJOR. It is cheaper to bump a version than to strand an integrator.
