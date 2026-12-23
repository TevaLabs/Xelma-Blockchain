# Operator Playbook: Dispute Window, Void, and Finalize

> **Issue #974.** How to monitor rounds that settle into a dispute window
> (`dispute_ledgers > 0`), decide between `void_round` and `finalize_round`,
> and run a keeper that closes pending outcomes before they create UX or
> accounting confusion.
>
> Behaviour is defined by [`contracts/src/settlement.rs`](../contracts/src/settlement.rs)
> (`_settle_round_with_price`, `void_round`, `finalize_round`) and
> [`contracts/src/config.rs`](../contracts/src/config.rs) (`set_dispute_ledgers`).

Conventions:

```bash
export NET=testnet                 # or mainnet
export CID=<CONTRACT_ID>
export KEEPER=<keeper identity>    # any funded account; void/finalize are permissionless
export ADMIN=<admin identity>      # only needed for config changes

invoke() { stellar contract invoke --id "$CID" --network "$NET" --source "$KEEPER" -- "$@"; }
admin()  { stellar contract invoke --id "$CID" --network "$NET" --source "$ADMIN"  -- "$@"; }
view()   { stellar contract invoke --id "$CID" --network "$NET" --source "$KEEPER" --send=no -- "$@"; }
```

Error numbers are `ContractError` discriminants from
[`contracts/src/errors.rs`](../contracts/src/errors.rs); the CLI surfaces them as
`Error(Contract, #N)`.

---

## 1. What the dispute window does

When `dispute_ledgers > 0`, a valid oracle resolution does **not** pay out
immediately. Instead:

1. Oracle result is validated (same auth/freshness/nonce/deviation/heartbeat gates as normal resolution).
2. The round is stored as a `PendingOutcome` (`round_id`, `final_price`, `confidence`, `resolved_at_ledger`, `deadline_ledger`).
3. `ActiveRound` is cleared; round position storage is kept until terminal action.
4. Event `("round", "pending")` is emitted.
5. Before `deadline_ledger`: anyone may call `void_round(round_id)` to refund every participant their exact recorded stake (no fee).
6. At or after `deadline_ledger`: anyone may call `finalize_round(round_id)` to apply normal settlement/fees and emit the terminal summary.

When `dispute_ledgers == 0` (default), settlement completes immediately and no pending outcome is created.

### State / timing

| Item | Meaning |
|---|---|
| `dispute_ledgers` | Window length in ledgers. `0` = disabled. Max `MAX_DISPUTE_LEDGERS` (see config). |
| `resolved_at_ledger` | Ledger when oracle result was staged. |
| `deadline_ledger` | `resolved_at_ledger + dispute_ledgers`. |
| `void_round` allowed | `current_ledger < deadline_ledger` (strictly before deadline). |
| `finalize_round` allowed | `current_ledger >= deadline_ledger` (deadline is allowed). |

The deadline is frozen at resolve time. Changing `dispute_ledgers` later affects only future resolutions.

---

## 2. Commands (step by step)

### 2.1 Check dispute configuration

```bash
view get_dispute_ledgers
```

Expected: `0` (disabled) or a positive ledger count.

To enable/change (admin, immediate; see config bounds):

```bash
admin set_dispute_ledgers --ledgers 120   # ~10 min at 5s/ledger
view get_dispute_ledgers
```

Failure mode: `#23 WindowOutOfRange` when above `MAX_DISPUTE_LEDGERS`.

### 2.2 Detect a pending (disputed) round

There is no `get_pending_outcome` query. Use events and deterministic simulation.

**Index events (preferred):**

```bash
# Example: inspect recent contract events and filter round/pending, round/voided, round/finalized
stellar events --id "$CID" --network "$NET" --start-ledger <CURSOR> --output json
```

Watch for:
- `("round", "pending")` -> round is awaiting void/finalize decision.
- `("round", "voided")` -> round was voided (terminal).
- `("round", "finalized")` -> round was finalized (terminal).
- `("round", "summary")` -> canonical terminal archive record.

See [EVENT_SCHEMA.md](EVENT_SCHEMA.md) for payload positions.

**Manual / keeper simulation (source of truth):**

```bash
# Replace ROUND_ID with the round from round/pending event.
# Simulate finalize first (no --send means simulation in this wrapper).
stellar contract invoke --id "$CID" --network "$NET" --source "$KEEPER" --send=no -- \
  finalize_round --round_id <ROUND_ID>
```

Interpretation:
- Simulation succeeds: deadline reached; safe to submit real finalize.
- `Error(Contract, #16)` (`RoundNotEnded`): dispute window still open; do not finalize yet.
- `Error(Contract, #10)` (`NoActiveRound`): no pending outcome for that round (already finalized/voided, or never pending).
- `Error(Contract, #22)` (`ContractPaused`): contract is fully paused.

```bash
# Simulate void (only for incident response before deadline).
stellar contract invoke --id "$CID" --network "$NET" --source "$KEEPER" --send=no -- \
  void_round --round_id <ROUND_ID>
```

Interpretation:
- Simulation succeeds: window is still open; submitting will refund all stakes.
- `Error(Contract, #27)` (`RoundNotCancellable`): no pending outcome, or deadline already reached/passed.
- `Error(Contract, #22)` (`ContractPaused`): contract is fully paused.

### 2.3 Finalize after the deadline (normal keeper path)

Run once the deadline has passed:

```bash
# 1. Confirm pending round id from round/pending event.
# 2. Simulate.
stellar contract invoke --id "$CID" --network "$NET" --source "$KEEPER" --send=no -- \
  finalize_round --round_id <ROUND_ID>

# 3. Submit.
invoke finalize_round --round_id <ROUND_ID>
```

Expected events on success (same transaction / round lifecycle):
- `("round", "settled")` per participant (payout/refund records)
- `("round", "finalized")`
- `("round", "summary")` with status `Resolved`

Post-check:
- Re-simulating `finalize_round` returns `#10 NoActiveRound` (pending outcome removed).
- Round appears in archive queries (`get_archived_round` / `get_recent_archived_rounds`).

### 2.4 Void before the deadline (incident path)

Use only when the staged result must not be finalized (bad oracle result under dispute policy, operator incident decision). Voiding refunds full stakes and charges no protocol fee.

```bash
# 1. Simulate while still before deadline.
stellar contract invoke --id "$CID" --network "$NET" --source "$KEEPER" --send=no -- \
  void_round --round_id <ROUND_ID>

# 2. Submit before deadline.
invoke void_round --round_id <ROUND_ID>
```

Expected events on success:
- participant settlement/refund records as emitted by void path
- `("round", "voided")`
- `("round", "summary")` with status `Voided`

Post-check:
- Re-simulating `void_round` or `finalize_round` returns `#27` / `#10` respectively (no pending outcome).

---

## 3. Failure modes

| Symptom / error | Meaning | Operator action |
|---|---|---|
| `#16 RoundNotEnded` on `finalize_round` | Dispute window is still open (`current_ledger < deadline_ledger`). | Wait until deadline; keep monitoring. Do not spam retries. |
| `#10 NoActiveRound` on `finalize_round` | No pending outcome for `round_id` (already finalized/voided, wrong id, or never disputed). | Confirm round id from events; check archive/summary. |
| `#27 RoundNotCancellable` on `void_round` | No pending outcome, or void attempted at/after deadline. | If deadline passed, use `finalize_round`. If missing, confirm round state. |
| `#22 ContractPaused` | Runtime mode is `FullyPaused`. | Follow incident/pause runbook; finalize/void after mode allows (not paused). |
| `#23 WindowOutOfRange` on `set_dispute_ledgers` | Ledger count above max. | Use a value within allowed range. |
| `#20 RoundAlreadyActive` / active round present after resolve | Not a dispute bug; new round may already be active while old round is pending. | Track pending outcomes separately from `ActiveRound`. |
| Pending outcome never finalized | Keeper down or no monitoring. Users cannot receive settled payouts/fees accounting until finalize. | Run finalize keeper; alert on pending age. |
| Pending outcome voided unexpectedly | Any account can void before deadline. | Treat `round/voided` as high-severity audit event; investigate signer and oracle input. |
| `DisputeWindowExpired` (`#91`) / `ClaimLocked` (`#92`) in `ContractError` | Reserved error codes for dispute-window flows. Current settlement returns `#27` for void-outside-window/missing and `#16` for finalize-too-early; clients should handle both names/codes defensively. | Map by code and message; do not assume only one code across contract versions. |

---

## 4. Metrics and SLOs (keeper / monitoring)

Minimum signals to capture:

| Metric / signal | Source | Alert suggestion |
|---|---|---|
| `xelma_pending_outcome_count` | index `round/pending` minus terminal `round/voided`/`round/finalized` | > 0 for longer than expected window + grace |
| `xelma_pending_outcome_age_ledgers` | `current_ledger - resolved_at_ledger` from pending event | warn when past deadline; crit when past deadline + SLA |
| `xelma_finalize_latency_ledgers` | finalize ledger - `deadline_ledger` | SLO: finalize within N ledgers after deadline (e.g. 60 ledgers / ~5 min) |
| `xelma_void_events_total` | count `round/voided` | any unexpected void pages ops/security |
| `xelma_dispute_ledgers` | `get_dispute_ledgers` | config drift alert |
| `xelma_contract_paused` / health code | `scripts/health_probe/health_probe.sh` | existing CRIT/WARN rules |

Suggested SLOs:
- **Detection:** pending outcome detected within 1 poll interval (<= 60s) of `round/pending`.
- **Finalize:** 99% of pending rounds finalized within 60 ledgers after `deadline_ledger` when contract is not paused.
- **Escalation:** any pending round older than `deadline_ledger + 120` ledgers triggers on-call.

### Health probe hook

`scripts/health_probe/health_probe.sh` reports `get_protocol_health` (pause/oracle/round/schema). It does **not** currently expose pending dispute outcomes. Use it as the base liveness signal, and add a dispute-outcome watcher:

```bash
# Base health (existing)
scripts/health_probe/health_probe.sh "$CID" --network "$NET" --json

# Dispute watch (event-driven): alert if any round/pending has no matching
# round/finalized or round/voided after deadline_ledger + grace.
stellar events --id "$CID" --network "$NET" --start-ledger <CURSOR> --output json \
  | jq -r '.[] | select(.topic|tostring|test("round"))'
```

If you need a single exit-code gate, wrap the event check in a small cron job that exits non-zero when overdue pending outcomes exist (see `scripts/health_probe/README.md` for integration patterns).

---

## 5. Void vs finalize checklist

Use this checklist before taking action:

- [ ] Confirm `round_id` from `("round", "pending")` event payload.
- [ ] Record `final_price`, `resolved_at_ledger`, `deadline_ledger` from the event.
- [ ] Check contract mode/health (`health_probe.sh`, `get_contract_runtime_mode` if needed).
- [ ] Confirm current ledger is before deadline for `void_round`, or at/after deadline for `finalize_round`.
- [ ] Simulate the intended call with `--send=no`.
- [ ] For **finalize**: ensure oracle result is accepted as correct; no active incident requires refund.
- [ ] For **void**: incident owner has approved full-stake refund; understand that winners and losers both receive only stake back and protocol fee is zero.
- [ ] Submit the call once.
- [ ] Verify terminal event: `("round", "finalized")` or `("round", "voided")`.
- [ ] Verify `("round", "summary")` status is `Resolved` (finalize) or `Voided` (void).
- [ ] Confirm pending outcome is gone (re-simulation returns `#10`/`#27`).
- [ ] Update incident/ops log with tx hash, round id, decision, and operator.

**Decision rule of thumb:**
- Default: **finalize** at/after deadline.
- Exception: **void** only before deadline when there is a validated reason to cancel the staged result and refund stakes.

---

## 6. Links

- Event schema: [EVENT_SCHEMA.md](EVENT_SCHEMA.md) (`round/pending`, `round/voided`, `round/finalized`, `round/summary`)
- Settlement implementation: [`contracts/src/settlement.rs`](../contracts/src/settlement.rs)
- Config (`dispute_ledgers`): [`contracts/src/config.rs`](../contracts/src/config.rs)
- Error codes: [`contracts/src/errors.rs`](../contracts/src/errors.rs), [CONTRACT_ERRORS.md](CONTRACT_ERRORS.md)
- Related ops playbooks: [OPS_ARCHIVE_RECLAIM_PLAYBOOK.md](OPS_ARCHIVE_RECLAIM_PLAYBOOK.md), [ORACLE_OPERATOR_RUNBOOK.md](ORACLE_OPERATOR_RUNBOOK.md)
- Deployment/monitoring: [DEPLOYMENT_RUNBOOK.md](DEPLOYMENT_RUNBOOK.md)
- Health probe: [`scripts/health_probe/README.md`](../scripts/health_probe/README.md)
