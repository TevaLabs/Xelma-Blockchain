#!/usr/bin/env bash
#
# scenario_cancel_refund.sh — Demo scenario: Admin cancels an active round
# and every participant receives a full-stake, zero-fee refund.
#
# Flow:
#   initialize → mint (Alice, Bob) → create_round (Mode 0 Up/Down)
#   → Alice bets 500 vXLM UP → Bob bets 300 vXLM DOWN
#   → Admin calls cancel_round(reason=0)
#   → Assert active round cleared, pool state reset/archived as Cancelled,
#     zero protocol fee taken, pending refunds == full stakes
#   → Alice & Bob claim refunds (exact balance restoration & conservation)
#   → Second claim_winnings call is an idempotent no-op returning 0
#
# Assertions:
#   1. Every bettor's stake is fully refunded (before-bet == after-claim;
#      after-bet == before-bet - stake; zero cancellation fee).
#   2. Pool and round state after cancel: no active round, get_round_pool_stats
#      returns null, is_round_cancelled == true, get_round_status == Cancelled,
#      and archived round summary has status == Cancelled with zero treasury fee delta.
#   3. A second refund claim is an idempotent no-op returning 0 with unchanged balance.
#   4. Total conservation: sum refunded == sum staked.
#
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
SCENARIO_NAME="Cancel-Refund"

# Scenario-specific parameters
START_PRICE=15000000        # 1.5 (4/7 decimals scale used across demos)
BET_AMOUNT=500000000        # 500_000_000 stroops (Alice UP)
BET_AMOUNT_BOB=300000000    # 300_000_000 stroops (Bob DOWN)
CANCEL_REASON=0

# shellcheck source=scripts/demo_scenarios/lib.sh
source "$SCRIPT_DIR/lib.sh"

# ── 1. Bootstrap ─────────────────────────────────────────────────────────────
preflight
start_network
create_identities
deploy_contract
initialize
mint_tokens

ALICE_BAL_BEFORE="$(read_only "$ALICE_ID" balance --user "$ALICE_ADDR" | tr -d '"')"
BOB_BAL_BEFORE="$(read_only "$BOB_ID" balance --user "$BOB_ADDR" | tr -d '"')"
TREASURY_BEFORE="$(read_only "$ADMIN_ID" get_protocol_fee_treasury | tr -d '"')"
echo "pre-bet balances: Alice=$ALICE_BAL_BEFORE Bob=$BOB_BAL_BEFORE treasury=$TREASURY_BEFORE"

# ── 2. Create Up/Down round ─────────────────────────────────────────────────
step "create_round (mode 0 = Up/Down)"
invoke "$ADMIN_ID" create_round --start_price "$START_PRICE" --mode 0

ROUND_JSON="$(read_only "$ADMIN_ID" get_active_round)"
ROUND_ID="$(echo "$ROUND_JSON" | jq -r '.round_id')"
ROUND_START_LEDGER="$(echo "$ROUND_JSON" | jq -r '.start_ledger')"
ROUND_END_LEDGER="$(echo "$ROUND_JSON" | jq -r '.end_ledger')"
if [[ -z "$ROUND_ID" || "$ROUND_ID" == "null" ]]; then
  echo "ERROR: failed to read active round_id"
  exit 1
fi
echo "active round: round_id=$ROUND_ID start_ledger=$ROUND_START_LEDGER end_ledger=$ROUND_END_LEDGER"

assert_round_phase_eq "1" "Betting phase"

# ── 3. Place bets on both sides ─────────────────────────────────────────────
step "Alice bets $BET_AMOUNT UP"
ALICE_BET="$(invoke "$ALICE_ID" place_bet --user "$ALICE_ADDR" --amount "$BET_AMOUNT" --side Up)"
assert_event "$ALICE_BET" '"bet"},{"symbol":"placed"'

step "Bob bets $BET_AMOUNT_BOB DOWN"
BOB_BET="$(invoke "$BOB_ID" place_bet --user "$BOB_ADDR" --amount "$BET_AMOUNT_BOB" --side Down)"
assert_event "$BOB_BET" '"bet"},{"symbol":"placed"'

EXPECTED_ALICE_AFTER_BET=$((ALICE_BAL_BEFORE - BET_AMOUNT))
EXPECTED_BOB_AFTER_BET=$((BOB_BAL_BEFORE - BET_AMOUNT_BOB))
assert_balance_eq "$ALICE_ADDR" "$EXPECTED_ALICE_AFTER_BET" "Alice balance debited by stake"
assert_balance_eq "$BOB_ADDR" "$EXPECTED_BOB_AFTER_BET" "Bob balance debited by stake"

ALICE_BAL_AFTER_BET="$(read_only "$ALICE_ID" balance --user "$ALICE_ADDR" | tr -d '"')"
BOB_BAL_AFTER_BET="$(read_only "$BOB_ID" balance --user "$BOB_ADDR" | tr -d '"')"

POOL_STATS_BEFORE="$(read_only "$ADMIN_ID" get_round_pool_stats)"
if echo "$POOL_STATS_BEFORE" | jq -e \
  --arg up "$BET_AMOUNT" --arg down "$BET_AMOUNT_BOB" \
  '.total_up_stake == $up and .total_down_stake == $down and .up_participant_count == 1 and .down_participant_count == 1' \
  >/dev/null 2>&1; then
  ok "pre-cancel pool stats match stakes (up=$BET_AMOUNT, down=$BET_AMOUNT_BOB)"
else
  fail "pre-cancel pool stats mismatch: $POOL_STATS_BEFORE"
fi

# ── 4. Cancel active round (admin authority) ────────────────────────────────
step "cancel_round (admin cancels active round, reason=$CANCEL_REASON)"
CANCEL_OUT="$(invoke "$ADMIN_ID" cancel_round --reason "$CANCEL_REASON")"
assert_event "$CANCEL_OUT" '"round"},{"symbol":"summary"'

# ── 5. Assert post-cancel pool/round state ──────────────────────────────────
step "Post-cancel state assertions"

assert_no_active_round

POOL_STATS_AFTER="$(read_only "$ADMIN_ID" get_round_pool_stats | tr -d '\n')"
if [[ "$POOL_STATS_AFTER" == "null" || -z "$POOL_STATS_AFTER" ]]; then
  ok "get_round_pool_stats is null after cancel (active pools cleared)"
else
  fail "expected null pool stats after cancel, got: $POOL_STATS_AFTER"
fi

IS_CANCELLED="$(read_only "$ADMIN_ID" is_round_cancelled --round_id "$ROUND_ID" | tr -d '"')"
if [[ "$IS_CANCELLED" == "true" ]]; then
  ok "is_round_cancelled($ROUND_ID) == true"
else
  fail "expected is_round_cancelled($ROUND_ID) == true, got: $IS_CANCELLED"
fi

ROUND_STATUS="$(read_only "$ADMIN_ID" get_round_status --round_id "$ROUND_ID" | tr -d '"')"
if [[ "$ROUND_STATUS" == "Cancelled" ]]; then
  ok "get_round_status($ROUND_ID) == Cancelled"
else
  fail "expected get_round_status($ROUND_ID) == Cancelled, got: $ROUND_STATUS"
fi

ARCHIVE="$(read_only "$ALICE_ID" get_archived_round --round_id "$ROUND_ID")"
if echo "$ARCHIVE" | jq -e '.status == "Cancelled"' >/dev/null 2>&1; then
  ok "round archived with Cancelled status"
else
  fail "round archive missing or not Cancelled: $ARCHIVE"
fi

TREASURY_AFTER="$(read_only "$ADMIN_ID" get_protocol_fee_treasury | tr -d '"')"
if [[ -n "$TREASURY_AFTER" && -n "$TREASURY_BEFORE" && "$TREASURY_AFTER" == "$TREASURY_BEFORE" ]]; then
  ok "protocol fee treasury unchanged ($TREASURY_AFTER == $TREASURY_BEFORE, zero fee on cancel)"
else
  fail "expected zero fee on cancel, treasury changed $TREASURY_BEFORE -> $TREASURY_AFTER"
fi

# ── 6. Assert full-stake refunds and claim behavior ─────────────────────────
step "Refund claim assertions"

assert_pending_winnings_eq "$ALICE_ADDR" "$BET_AMOUNT" "Alice pending refund == full stake"
assert_pending_winnings_eq "$BOB_ADDR" "$BET_AMOUNT_BOB" "Bob pending refund == full stake"

ALICE_CLAIM_OUT="$(invoke "$ALICE_ID" claim_winnings --user "$ALICE_ADDR")"
assert_event "$ALICE_CLAIM_OUT" '"claim"},{"symbol":"winnings"'
assert_balance_eq "$ALICE_ADDR" "$ALICE_BAL_BEFORE" "Alice balance restored to pre-bet balance"
assert_pending_winnings_eq "$ALICE_ADDR" 0 "Alice pending cleared after claim"

BOB_CLAIM_OUT="$(invoke "$BOB_ID" claim_winnings --user "$BOB_ADDR")"
assert_event "$BOB_CLAIM_OUT" '"claim"},{"symbol":"winnings"'
assert_balance_eq "$BOB_ADDR" "$BOB_BAL_BEFORE" "Bob balance restored to pre-bet balance"
assert_pending_winnings_eq "$BOB_ADDR" 0 "Bob pending cleared after claim"

# Second refund claim must be an idempotent no-op returning 0
step "Second refund claim idempotency assertions"

ALICE_SECOND_CLAIM="$(invoke "$ALICE_ID" claim_winnings --user "$ALICE_ADDR" | tail -n1 | tr -d '"')"
if [[ "$ALICE_SECOND_CLAIM" == "0" ]]; then
  ok "Alice second claim_winnings is a no-op returning 0"
else
  fail "expected Alice second claim_winnings to return 0, got: $ALICE_SECOND_CLAIM"
fi
assert_balance_eq "$ALICE_ADDR" "$ALICE_BAL_BEFORE" "Alice balance unchanged after second claim"

BOB_SECOND_CLAIM="$(invoke "$BOB_ID" claim_winnings --user "$BOB_ADDR" | tail -n1 | tr -d '"')"
if [[ "$BOB_SECOND_CLAIM" == "0" ]]; then
  ok "Bob second claim_winnings is a no-op returning 0"
else
  fail "expected Bob second claim_winnings to return 0, got: $BOB_SECOND_CLAIM"
fi
assert_balance_eq "$BOB_ADDR" "$BOB_BAL_BEFORE" "Bob balance unchanged after second claim"

# ── 7. Total conservation check ─────────────────────────────────────────────
step "Conservation check (sum refunded == sum staked)"

ALICE_BAL_FINAL="$(read_only "$ALICE_ID" balance --user "$ALICE_ADDR" | tr -d '"')"
BOB_BAL_FINAL="$(read_only "$BOB_ID" balance --user "$BOB_ADDR" | tr -d '"')"

TOTAL_STAKED=$((BET_AMOUNT + BET_AMOUNT_BOB))
ALICE_REFUNDED=$((ALICE_BAL_FINAL - ALICE_BAL_AFTER_BET))
BOB_REFUNDED=$((BOB_BAL_FINAL - BOB_BAL_AFTER_BET))
TOTAL_REFUNDED=$((ALICE_REFUNDED + BOB_REFUNDED))

if [[ "$TOTAL_REFUNDED" -eq "$TOTAL_STAKED" ]]; then
  ok "conservation: total refunded ($TOTAL_REFUNDED) == total staked ($TOTAL_STAKED)"
else
  fail "conservation mismatch: total refunded ($TOTAL_REFUNDED) != total staked ($TOTAL_STAKED)"
fi

step "SUCCESS — Cancel-Refund scenario completed"
