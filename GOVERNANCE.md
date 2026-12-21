# Governance

## Maintainer Roles

- **Core Maintainers**: own contract correctness, release quality, and incident response.
- **Bindings Maintainers**: own TypeScript bindings and parity checks.
- **Ops Maintainers**: own CI workflows and release automation.

## Decision Policy

- Routine changes: majority approval by active maintainers in the affected area.
- Security-sensitive or breaking changes: require explicit sign-off from a core maintainer.
- In urgent incidents, a core maintainer may temporarily pause normal process to ship a patch.

## Review SLAs

- Initial triage target: within 2 business days.
- PR review target for standard changes: within 3 business days.
- High-priority incident/security fixes: as soon as practical.

## Escalation

If a review stalls, open a comment tagging relevant owners from `CODEOWNERS` and include:

1. What is blocked
2. Current risk level
3. Requested decision and deadline

## Release Authority

Only maintainers listed for contract and workflow paths may approve release-impacting changes.

## On-Chain Governance (Contract)

The contract has two governance mechanisms. Both accept only the two
authorized keys: the admin and the secondary approver (`set_gov_approver`).

### Dual-approval proposals (Issue #272)

`propose_gov_action` → `approve_gov_proposal` → `execute_gov_proposal`. The
approval must come from the *other* authorized key: a proposer cannot approve
their own proposal, and execution requires an approval. A proposal past
`expires_at_ledger` can no longer be approved or executed.

### Constitution amendments (Issue #363)

1. `establish_constitution(veto_window_ledgers, timelock_ledgers, dual_approval_required)`
   is admin-only and can be called once; a second call returns `AlreadyInitialized`.
2. `propose_amendment(proposer, parameter_name, new_value)` records a `Pending`
   amendment with `veto_deadline = now + veto_window` and
   `activation_deadline = veto_deadline + timelock`.
3. `veto_amendment` is allowed while `now <= veto_deadline` (inclusive; with a
   `0` window that is only the proposal ledger). `Vetoed` is terminal.
4. `activate_amendment` is allowed once `now > activation_deadline`. `Activated` is terminal.

`get_amendment` is a read-only view. It reports a `Pending` amendment whose
timelock has elapsed as `ActivationReady`, but the stored status stays
`Pending`. Before #948 the view stored `Expired` at that point, so reading an
amendment blocked its activation. `Expired` is currently never produced.

Known gaps:
- `dual_approval_required` is stored but not yet enforced. Amendments activate
  with one authorized signature.
- Activation only records the status change. It does not yet apply
  `new_value` to the named parameter.

### Error codes

| Code | Error              | Returned when                                                                       |
|------|--------------------|-------------------------------------------------------------------------------------|
| 80   | `ProposalNotFound` | Unknown proposal or amendment id.                                                   |
| 81   | `ProposalExpired`  | Approving or executing a proposal past `expires_at_ledger`.                         |
| 82   | `GovInvalidState`  | Wrong state or timing: self-approval, executing without an approval, vetoing after the window, activating before the timelock, acting on a terminal amendment, or proposing before a constitution exists. |
| 83   | `GovUnauthorized`  | Caller is neither the admin nor the approver.                                       |

Events are documented in [docs/EVENT_SCHEMA.md](docs/EVENT_SCHEMA.md)
(`"gov"` and `"const"` sections). Run the suite with:

```bash
cargo test --package xelma-contract --lib tests::governance -- --nocapture
```
### Insurance fund withdrawals (WithdrawInsuranceFund)

- When a governance approver is configured (set_gov_approver), direct calls to withdraw_insurance_fund are rejected with GovUnauthorized (code 83).
- Withdrawals must go through the dual-approval proposal pipeline (propose_gov_action -> pprove_gov_proposal -> execute_gov_proposal), preserving InsFundBal solvency and emitting ("ins", "withdraw") with (recipient, amount, new_fund_balance).
