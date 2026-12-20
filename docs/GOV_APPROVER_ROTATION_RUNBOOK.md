# Runbook: Rotating the Governance Approver (Dual Control)

> **Issue #1005.** Safe operator sequence for replacing the secondary governance
> approver, and for rotating the admin without breaking dual control.
> Entrypoints: [`contracts/src/governance.rs`](../contracts/src/governance.rs).
> Policy: [GOVERNANCE.md](../GOVERNANCE.md). Deployment context:
> [DEPLOYMENT_RUNBOOK.md](DEPLOYMENT_RUNBOOK.md).

Placeholders only (`<...>`). Never paste secret keys or seed phrases into
tickets, chat or shell history; reference `stellar keys` aliases instead.

```bash
export NET=testnet                  # or mainnet
export CID=<CONTRACT_ID>
export ADMIN=<admin key alias>      # stellar keys alias for the admin
export APPROVER=<approver key alias>
invoke() { stellar contract invoke --id "$CID" --network "$NET" --source "$1" -- "${@:2}"; }
# usage: invoke $ADMIN get_gov_approver
```

---

## 1. How dual control works (what rotation must preserve)

| Fact | Source |
|---|---|
| Two authorized keys: the admin and the approver set by `set_gov_approver`. | `_is_authorized_gov_user` |
| Authorization is checked **live** on every `propose_gov_action`, `approve_gov_proposal`, `execute_gov_proposal`, `cancel_gov_proposal`. | `governance.rs` |
| An approval must come from a key different from the proposer. | `approve` (`proposer == approver` → `#82`) |
| Once an approver is set, direct admin paths `withdraw_insurance_fund`, `withdraw_protocol_fee`, `pause_contract`, `unpause_contract` return `#83 GovUnauthorized`. Only the proposal pipeline works. | `insurance.rs`, `admin.rs`, `config.rs` |
| `set_gov_approver` is **admin-only, immediate, single-signature, no timelock**, and overwrites the previous approver. | `governance.rs` |
| There is **no entrypoint to clear** the approver. Once set, dual control stays on. | `contract.rs` |
| `set_gov_approver` does **not** reject `approver == admin`, and executing `SetAdmin(x)` does **not** reject `x == approver`. | `governance.rs` |
| Default proposal TTL is `100` ledgers (`DEFAULT_GOV_PROPOSAL_TTL_LEDGERS`); an expired proposal cannot be approved or executed. | `common.rs` |

Consequences:

- If admin and approver become the **same address**, nobody can approve anything
  (proposer == approver on every proposal) and the direct paths are closed, so
  `WithdrawInsuranceFund`, `WithdrawProtocolFee`, pause and unpause are stuck
  until the admin sets a distinct approver again (section 5, F1).
- Rotation takes effect immediately, but **proposals already in flight keep
  their state**. A proposal already `Approved` stays approved and either current
  key can execute it. A `Pending` proposal opened by the old approver can be
  approved by the admin (the only check is proposer ≠ approver).

---

## 2. Pre-flight checklist

- [ ] New approver address `<NEW_APPROVER>` is a **different** key from the admin
      and from the old approver, and its signer is confirmed reachable (a test
      signature, not just an address check).
- [ ] Current state recorded:
      ```bash
      invoke $ADMIN get_admin
      invoke $ADMIN get_gov_approver
      invoke $ADMIN get_runtime_mode          # 0 Normal, 1 ClaimsOnly, 2 FullyPaused
      invoke $ADMIN get_gov_proposal_ttl
      ```
- [ ] In-flight proposals inventoried. There is no list entrypoint: collect ids
      from `("gov","proposed")` events, then read each with
      `get_gov_proposal --proposal_id <ID>` and note its `status`
      (`Pending`/`Approved`).
- [ ] If the old approver is suspected compromised, treat every non-terminal
      proposal as hostile (step 3 cancels them).
- [ ] A second operator is on the call; the admin signer and the new-approver
      signer are available for the verification in step 5.

## 3. Rotation sequence (replace approver `B` with `B'`)

Run in this order. Do not skip ahead; each step has a check.

1. **Quiesce in-flight proposals.** For every `Pending` or `Approved` proposal you
   did not intend to carry over, cancel it (either authorized key can):
   ```bash
   invoke $ADMIN cancel_gov_proposal --canceller <ADMIN_ADDR> --proposal_id <ID>
   ```
   Expect `("gov","cancel")`. Proposals you do want must be **executed before**
   rotating (needs the old approver's signature). Do not leave an `Approved`
   proposal open across the rotation.
2. **Rotate.** Admin only:
   ```bash
   invoke $ADMIN set_gov_approver --approver <NEW_APPROVER>
   ```
   Expect `("gov","appr_set")` with `(admin, new_approver)`.
3. **Verify state.**
   ```bash
   invoke $ADMIN get_gov_approver          # must print <NEW_APPROVER>
   ```
4. **Verify the old key is out.** A propose from `B` must fail with `#83`:
   ```bash
   invoke $OLD_APPROVER propose_gov_action --proposer <OLD_APPROVER_ADDR> \
     --action '"PauseProtocol"' --custom_ttl null    # expect Error(Contract, #83)
   ```
5. **Prove dual control end to end without changing state.** Admin proposes a
   throwaway action with a short TTL, the new approver approves it, then it is
   **cancelled, never executed**:
   ```bash
   invoke $ADMIN    propose_gov_action --proposer <ADMIN_ADDR> --action '"PauseProtocol"' --custom_ttl 50   # → <ID>
   invoke $NEW_APPROVER approve_gov_proposal --approver <NEW_APPROVER> --proposal_id <ID>                          # ("gov","approved")
   invoke $ADMIN    cancel_gov_proposal --canceller <ADMIN_ADDR> --proposal_id <ID>                                # ("gov","cancel")
   ```
   Do not execute this proposal: `PauseProtocol` would pause the contract. If the
   approve step fails, go to section 5 before doing anything else.
6. **Record** the old and new approver addresses, ledger, and the `appr_set`
   event in the change log. Retire the old key's access out of band.

## 4. Rotating the admin (`SetAdmin`) with dual control

`SetAdmin` goes through the proposal pipeline, so it needs both keys, and the old
admin loses authority the moment it executes.

1. Confirm the new admin `<NEW_ADMIN>` is **not** the current approver (not
   enforced on-chain).
2. Propose with the admin, approve with the approver, execute:
   ```bash
   invoke $ADMIN    propose_gov_action --proposer <ADMIN_ADDR> --action '{"SetAdmin":"<NEW_ADMIN>"}' --custom_ttl null
   invoke $APPROVER approve_gov_proposal --approver <APPROVER_ADDR> --proposal_id <ID>
   invoke $ADMIN    execute_gov_proposal --executor <ADMIN_ADDR> --proposal_id <ID>
   ```
   Run all three inside the proposal TTL (default 100 ledgers).
3. Verify `get_admin` returns `<NEW_ADMIN>`. From now on `set_gov_approver` needs
   the new admin's signature.
4. **Never rotate both keys in one step.** Finish and verify one rotation, then
   start the other. To swap roles between two existing keys, introduce a
   temporary third key rather than passing through a state where admin ==
   approver.

---

## 5. Failure modes

| # | Symptom | Cause | Recovery |
|---|---|---|---|
| F1 | `approve_gov_proposal` → `#82` for every proposal; direct withdraw/pause → `#83` | admin == approver (same address after `set_gov_approver` or `SetAdmin`) | Admin calls `set_gov_approver --approver <DISTINCT_KEY>` (admin-only, no dual control needed). Then re-run step 5. |
| F2 | `set_gov_approver` succeeded with a wrong or unreachable address | typo, lost signer | Admin calls `set_gov_approver` again with the correct key. Until then no proposal can be approved. |
| F3 | Approver key lost | — | Admin calls `set_gov_approver` with a new key. |
| F4 | Admin key lost | — | **Not recoverable on-chain.** The approver can propose but cannot approve its own proposal, and `set_gov_approver` is admin-only. Treat admin key custody accordingly. |
| F5 | Propose/approve/execute → `#83 GovUnauthorized` | caller is neither current admin nor current approver (e.g. the old approver after rotation) | Use the current key. |
| F6 | Execute or approve → `#81 ProposalExpired` | rotation took longer than the proposal TTL | Re-propose. Raise TTL first with `set_gov_proposal_ttl` if a longer window is needed. |
| F7 | Execute → `#82 GovInvalidState` | proposal not yet `Approved`, or already `Executed`/`Cancelled` | Check `get_gov_proposal`; approve first, or re-propose. |
| F8 | `#80 ProposalNotFound` | wrong id | Re-read ids from `("gov","proposed")` events. |
| F9 | A proposal opened by the old approver is still `Pending` | not cancelled in step 1 | Cancel it. Until cancelled, the admin could approve and execute it. |
| F10 | `set_gov_approver` called by a compromised admin | single-signature entrypoint | Cannot be blocked by dual control. Mitigate with admin key custody and monitoring of `("gov","appr_set")`. |

Error codes: `#80 ProposalNotFound`, `#81 ProposalExpired`, `#82 GovInvalidState`,
`#83 GovUnauthorized` (see [CONTRACT_ERRORS.md](CONTRACT_ERRORS.md)).

## 6. Events to watch

`("gov","appr_set")`, `("gov","proposed")`, `("gov","approved")`,
`("gov","executed")`, `("gov","cancel")`, `("gov","expired")`. Field layouts are in
[EVENT_SCHEMA.md](EVENT_SCHEMA.md).

## 7. Entrypoints and tests

| Entrypoint | Notes |
|---|---|
| `set_gov_approver`, `get_gov_approver` | admin-only set; immediate |
| `set_gov_proposal_ttl`, `get_gov_proposal_ttl` | admin-only; `0` rejected |
| `propose_gov_action`, `approve_gov_proposal`, `execute_gov_proposal`, `cancel_gov_proposal`, `get_gov_proposal` | pipeline |

Tests in [`contracts/src/tests/governance.rs`](../contracts/src/tests/governance.rs):

- `test_proposer_cannot_approve_own_proposal`: proposer ≠ approver rule.
- `test_unauthorized_proposer_and_approver`: `#83` for non-authorized callers.
- `test_proposal_cancellation_lifecycle`: cancel blocks approve/execute.
- `test_protected_action_role_transfers`: `SetAdmin` through the pipeline.
- `test_admin_equal_approver_blocks_dual_control_but_is_recoverable`: pins F1:
  the contract does **not** reject `admin == approver`; it deadlocks approvals
  until the admin resets the approver.

Note: `initialize` rejects `admin == oracle` (`InvalidMode`,
`tests/initialization.rs`), but no on-chain check rejects `admin == approver`.
If one is added later, update F1 and the test above.
