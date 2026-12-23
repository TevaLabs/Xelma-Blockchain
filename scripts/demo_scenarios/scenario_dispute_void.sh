#!/usr/bin/env bash
#
# scenario_dispute_void.sh — Demo scenario: dispute window staging, early
# finalize rejection, permissionless void with exact stake refunds, and
# next-ledger round recreation (RoundStartLedger uniqueness).
#
# Flow:
#   initialize -> mint (Alice, Bob) -> set_dispute_ledgers (30)
#   -> create_round (Mode 0 Up/Down) -> Alice bets 500 UP, Bob bets 300 DOWN
#   -> wait for end_ledger -> resolve_round (stages PendingOutcome)
#   -> early finalize_round rejected (locked during dispute window)
#   -> permissionless void_round (clears PendingOutcome, queues exact refunds)
#   -> Alice & Bob claim full stake refunds -> archive status == Voided
#   -> wait for next ledger -> create_round succeeds with fresh start_ledger
#
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
SCENARIO_NAME="Dispute-Window-Void"

# Scenario-specific parameters
START_PRICE=15000000        # 1.5 (7 decimals)
RESOLVE_PRICE=16500000      # 1.65 — staged UP outcome before void
BET_AMOUNT=500000000        # 500 vXLM
BET_AMOUNT_BOB=300000000    # 300 vXLM
DISPUTE_LEDGERS=30          # wide enough to exercise early finalize + void

# shellcheck source=scripts/demo_scenarios/lib.sh
source "$SCRIPT_DIR/lib.sh"

# ── 1. Bootstrap ─────────────────────────────────────────────────────────────
preflight
start_network
create_identities
deploy_contract
initialize
mint_tokens

# ── 2. Configure dispute window ──────────────────────────────────────────────
step "set_dispute_ledgers (ledgers=$DISPUTE_LEDGERS)"
invoke "$ADMIN_ID" set_dispute_ledgers --ledgers "$DISPUTE_LEDGERS"
CONFIGURED_DISPUTE="$(read_only "$ADMIN_ID" get_dispute_ledgers | tr -d '"')"
if [[ "$CONFIGURED_DISPUTE" -eq "$DISPUTE_LEDGERS" ]]; then
  ok "dispute_ledgers=$CONFIGURED_DISPUTE"
else
  fail "expected dispute_ledgers=$DISPUTE_LEDGERS, got $CONFIGURED_DISPUTE"
fi

# ── 3. Create round 1 and place bets ─────────────────────────────────────────
step "create_round (mode 0 = Up/Down)"
invoke "$ADMIN_ID" create_round --start_price "$START_PRICE" --mode 0

ROUND_JSON="$(read_only "$ADMIN_ID" get_active_round)"
ROUND_ID="$(echo "$ROUND_JSON" | jq -r '.round_id')"
ROUND_START_LEDGER="$(echo "$ROUND_JSON" | jq -r '.start_ledger')"
ROUND_END_LEDGER="$(echo "$ROUND_JSON" | jq -r '.end_ledger')"
echo "active round: round_id=$ROUND_ID start_ledger=$ROUND_START_LEDGER end_ledger=$ROUND_END_LEDGER"
assert_round_phase_eq "1" "Betting phase"

step "Alice bets 500 vXLM UP; Bob bets 300 vXLM DOWN"
ALICE_BET="$(invoke "$ALICE_ID" place_bet --user "$ALICE_ADDR" --amount "$BET_AMOUNT" --side Up)"
assert_event "$ALICE_BET" '"bet"},{"symbol":"placed"'
BOB_BET="$(invoke "$BOB_ID" place_bet --user "$BOB_ADDR" --amount "$BET_AMOUNT_BOB" --side Down)"
assert_event "$BOB_BET" '"bet"},{"symbol":"placed"'

# ── 4. Wait for round end & resolve into PendingOutcome ──────────────────────
wait_for_round_end "$ROUND_END_LEDGER"

step "resolve_round (stages PendingOutcome during dispute window)"
RESOLVE_OUT="$(resolve_with_oracle "$RESOLVE_PRICE" "$ROUND_START_LEDGER" 1)"
assert_event "$RESOLVE_OUT" '"round"},{"symbol":"pending"'

# Payouts must remain locked (0 pending winnings) until finalized or voided.
assert_pending_winnings_eq "$ALICE_ADDR" 0 "Alice pending winnings locked during dispute window"
assert_pending_winnings_eq "$BOB_ADDR" 0 "Bob pending winnings locked during dispute window"

# ── 5. Early finalize_round must fail during dispute window ──────────────────
step "Verify early finalize_round is rejected during dispute window"
set +e
EARLY_FINALIZE_OUT="$(invoke "$ALICE_ID" finalize_round --round_id "$ROUND_ID")"
EARLY_FINALIZE_RC=$?
set -e
if [[ "$EARLY_FINALIZE_RC" -ne 0 ]]; then
  ok "early finalize_round rejected while dispute window is open"
else
  fail "expected early finalize_round to fail during dispute window, but succeeded: $EARLY_FINALIZE_OUT"
fi

# ── 6. Permissionless void_round clears PendingOutcome & queues refunds ──────
step "Permissionless void_round (invoked by Alice)"
VOID_OUT="$(invoke "$ALICE_ID" void_round --round_id "$ROUND_ID")"
assert_event "$VOID_OUT" '"round"},{"symbol":"voided"'

# Verify PendingOutcome is cleared (finalize_round now rejects with NoActiveRound)
# and void_round replay is rejected (RoundNotCancellable).
set +e
POST_VOID_FINALIZE="$(invoke "$ALICE_ID" finalize_round --round_id "$ROUND_ID")"
POST_VOID_FINALIZE_RC=$?
REPLAY_VOID="$(invoke "$BOB_ID" void_round --round_id "$ROUND_ID")"
REPLAY_VOID_RC=$?
set -e
if [[ "$POST_VOID_FINALIZE_RC" -ne 0 ]]; then
  ok "PendingOutcome cleared: finalize_round rejected after void"
else
  fail "expected finalize_round to fail after void: $POST_VOID_FINALIZE"
fi
if [[ "$REPLAY_VOID_RC" -ne 0 ]]; then
  ok "void_round replay rejected"
else
  fail "expected second void_round to fail: $REPLAY_VOID"
fi

# ── 7. Assert exact stake refunds & Voided archive ───────────────────────────
step "Assert exact refunds and Voided round archive"
assert_pending_winnings_eq "$ALICE_ADDR" "$BET_AMOUNT" "Alice exact stake refunded"
assert_pending_winnings_eq "$BOB_ADDR" "$BET_AMOUNT_BOB" "Bob exact stake refunded"

ALICE_CLAIM="$(invoke "$ALICE_ID" claim_winnings --user "$ALICE_ADDR")"
assert_event "$ALICE_CLAIM" '"claim"},{"symbol":"winnings"'
BOB_CLAIM="$(invoke "$BOB_ID" claim_winnings --user "$BOB_ADDR")"
assert_event "$BOB_CLAIM" '"claim"},{"symbol":"winnings"'

assert_balance_eq "$ALICE_ADDR" 1000000000 "Alice balance restored to initial 1000 vXLM"
assert_balance_eq "$BOB_ADDR" 1000000000 "Bob balance restored to initial 1000 vXLM"

ARCHIVE="$(read_only "$ALICE_ID" get_archived_round --round_id "$ROUND_ID")"
if echo "$ARCHIVE" | jq -e '.status == "Voided"' >/dev/null 2>&1; then
  ok "round archived with Voided status"
else
  fail "round archive missing or not Voided: $ARCHIVE"
fi

# ── 8. Recreate next round on a later ledger (RoundStartLedger uniqueness) ───
step "Create next round on a subsequent ledger"
NEXT_LEDGER=$(( ROUND_START_LEDGER + 1 ))
wait_for_round_end "$NEXT_LEDGER"

invoke "$ADMIN_ID" create_round --start_price "$START_PRICE" --mode 0
NEXT_ROUND_JSON="$(read_only "$ADMIN_ID" get_active_round)"
NEXT_ROUND_ID="$(echo "$NEXT_ROUND_JSON" | jq -r '.round_id')"
NEXT_START_LEDGER="$(echo "$NEXT_ROUND_JSON" | jq -r '.start_ledger')"
if [[ "$NEXT_ROUND_ID" -gt "$ROUND_ID" && "$NEXT_START_LEDGER" -gt "$ROUND_START_LEDGER" ]]; then
  ok "recreated round_id=$NEXT_ROUND_ID at unique start_ledger=$NEXT_START_LEDGER"
else
  fail "recreated round did not advance round_id/start_ledger: $NEXT_ROUND_JSON"
fi

step "SUCCESS — Dispute-window void and recreate scenario completed"
