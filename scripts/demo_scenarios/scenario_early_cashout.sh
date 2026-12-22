#!/usr/bin/env bash
#
# scenario_early_cashout.sh — Demo: early cash-out conservation path (Issue #957).
#
# Alice exits her Up/Down position during the Running phase. Part of her
# stake is forfeited to the protocol (fee treasury, plus the insurance fund
# if an insurance split is configured); the rest is credited to her pending
# winnings. The full stake leaves the pool, so conservation holds exactly:
#
#   forfeit = stake * early_cashout_bps / 10_000     (floor)
#   cashout = stake - forfeit
#   cashout + forfeit == stake
#
# Timelock note: `set_early_cashout_bps` is NOT timelocked — it writes
# `EarlyCashoutBps` immediately (unlike `set_windows`, `set_min_bet`, etc.,
# which go through `_schedule_config_change` and CONFIG_TIMELOCK_LEDGERS).
# The demo therefore enables the feature right before creating the round.
# The bet/run windows ARE timelocked, so this scenario runs on the default
# windows (6-ledger betting window, 12-ledger round) and polls the ledger
# every second to land `cash_out_early` inside [bet_end_ledger, end_ledger).
#
# Flow:
#   initialize → mint (Alice, Bob) → set_early_cashout_bps(500 = 5%)
#   → create_round (Mode 0 Up/Down)
#   → Alice bets 500 vXLM UP → Bob bets 300 vXLM DOWN
#   → wait for Running phase → Alice cash_out_early
#   → Alice claims her cash-out → wait for round end
#   → Oracle resolves → one-sided (only Bob left) → Bob refunded
#
# Assertions:
#   - get_early_cashout_bps == 500 after the admin enables it
#   - Round phase == 2 (Running) when the cash-out is submitted
#   - (cashout, early) event emitted, carrying stake / cashout / forfeit
#   - cashout + forfeit == stake (exact, no dust lost)
#   - Alice pending winnings increased by exactly `cashout`
#   - Treasury (+ insurance fund) increased by exactly `forfeit`
#   - pool_up decreased by the full stake, pool_down unchanged
#   - Alice's position removed; a second cash-out is rejected
#   - Alice's balance after claiming == starting balance - forfeit
#   - After resolution Alice has no pending winnings from the round,
#     Bob is refunded his full stake, archive shows pool_up == 0
#
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
SCENARIO_NAME="Early-Cashout"

# Scenario-specific parameters
START_PRICE=15000000        # 1.5 (7 decimals)
RESOLVE_PRICE=16500000      # 1.65 — irrelevant to payouts: round is one-sided after the cash-out
BET_AMOUNT=500000000        # 500 vXLM (Alice, UP — cashes out early)
BET_AMOUNT_BOB=300000000    # 300 vXLM (Bob, DOWN — stays in)
EARLY_CASHOUT_BPS=500       # 5% penalty (contract max is 1000 bps)

# Expected split of Alice's stake
EXPECTED_FORFEIT=$((BET_AMOUNT * EARLY_CASHOUT_BPS / 10000))   # 25000000
EXPECTED_CASHOUT=$((BET_AMOUNT - EXPECTED_FORFEIT))            # 475000000

# shellcheck source=scripts/demo_scenarios/lib.sh
source "$SCRIPT_DIR/lib.sh"

# ── Local helpers ────────────────────────────────────────────────────────────
current_ledger() {
  stellar ledger latest --network "$NETWORK" | sed -n 's/^Sequence: //p'
}

# Block until the ledger enters the Running window [bet_end, end).
# Exits non-zero with a clear message if the window has already been missed.
wait_for_running_window() {
  local bet_end="$1" end="$2"
  step "Waiting for Running window [$bet_end, $end)"
  for _ in $(seq 1 120); do
    local cur
    cur="$(current_ledger)"
    if [[ -n "$cur" ]]; then
      if [[ "$cur" -ge "$end" ]]; then
        fail "missed Running window: ledger $cur >= end_ledger $end (bets landed too late or RPC is slow)"
        exit 1
      fi
      if [[ "$cur" -ge "$bet_end" ]]; then
        echo "  reached ledger $cur (Running)"
        return
      fi
    fi
    sleep 1
  done
  fail "timed out waiting for bet_end_ledger $bet_end"
  exit 1
}

# True if the integer $2 appears as a whole number in $1.
contains_int() {
  echo "$1" | grep -Eq "(^|[^0-9])$2([^0-9]|\$)"
}

read_int() {
  # read_int <fn> [args...] — read-only call returning an i128/u32, quotes stripped
  read_only "$ALICE_ID" "$@" | tr -d '"[:space:]'
}

# ── 1. Bootstrap ─────────────────────────────────────────────────────────────
preflight
start_network
create_identities
deploy_contract
initialize
mint_tokens

# ── 2. Enable early cash-out (immediate, not timelocked) ────────────────────
step "set_early_cashout_bps ($EARLY_CASHOUT_BPS bps)"
EC_OUT="$(invoke "$ADMIN_ID" set_early_cashout_bps --bps "$EARLY_CASHOUT_BPS")"
assert_event "$EC_OUT" '"config"},{"symbol":"ec_bps"'

EC_BPS="$(read_int get_early_cashout_bps)"
if [[ "$EC_BPS" == "$EARLY_CASHOUT_BPS" ]]; then
  ok "get_early_cashout_bps == $EARLY_CASHOUT_BPS"
else
  fail "get_early_cashout_bps returned '$EC_BPS', expected $EARLY_CASHOUT_BPS"
fi

# Baseline snapshot, taken before create_round so the short betting/running
# windows are not spent on reads. place_bet does not touch pending winnings,
# the fee treasury or the insurance fund, so these stay valid until cash-out.
step "Baseline snapshot"
ALICE_BAL_START="$(read_int balance --user "$ALICE_ADDR")"
ALICE_PENDING_BEFORE="$(read_int get_pending_winnings --user "$ALICE_ADDR")"
TREASURY_BEFORE="$(read_int get_protocol_fee_treasury)"
INSURANCE_BEFORE="$(read_int get_insurance_fund_balance)"
echo "Alice balance=$ALICE_BAL_START pending=$ALICE_PENDING_BEFORE treasury=$TREASURY_BEFORE insurance=$INSURANCE_BEFORE"

# ── 3. Create Up/Down round ─────────────────────────────────────────────────
step "create_round (mode 0 = Up/Down)"
invoke "$ADMIN_ID" create_round --start_price "$START_PRICE" --mode 0

# ── 4. Place bets (must land inside the betting window) ─────────────────────
step "Alice bets $BET_AMOUNT UP"
ALICE_BET="$(invoke "$ALICE_ID" place_bet --user "$ALICE_ADDR" --amount "$BET_AMOUNT" --side Up)"
assert_event "$ALICE_BET" '"bet"},{"symbol":"placed"'

step "Bob bets $BET_AMOUNT_BOB DOWN"
BOB_BET="$(invoke "$BOB_ID" place_bet --user "$BOB_ADDR" --amount "$BET_AMOUNT_BOB" --side Down)"
assert_event "$BOB_BET" '"bet"},{"symbol":"placed"'

# ── 5. Pre-cash-out snapshot ────────────────────────────────────────────────
step "Pre-cash-out snapshot"
ROUND_JSON="$(read_only "$ADMIN_ID" get_active_round)"
ROUND_ID="$(echo "$ROUND_JSON" | jq -r '.round_id')"
ROUND_START_LEDGER="$(echo "$ROUND_JSON" | jq -r '.start_ledger')"
ROUND_BET_END_LEDGER="$(echo "$ROUND_JSON" | jq -r '.bet_end_ledger')"
ROUND_END_LEDGER="$(echo "$ROUND_JSON" | jq -r '.end_ledger')"
POOL_UP_BEFORE="$(echo "$ROUND_JSON" | jq -r '.pool_up')"
POOL_DOWN_BEFORE="$(echo "$ROUND_JSON" | jq -r '.pool_down')"
echo "round_id=$ROUND_ID start=$ROUND_START_LEDGER bet_end=$ROUND_BET_END_LEDGER end=$ROUND_END_LEDGER"
echo "pool_up=$POOL_UP_BEFORE pool_down=$POOL_DOWN_BEFORE"

if [[ "$POOL_UP_BEFORE" -eq "$BET_AMOUNT" && "$POOL_DOWN_BEFORE" -eq "$BET_AMOUNT_BOB" ]]; then
  ok "pools before cash-out: up=$POOL_UP_BEFORE down=$POOL_DOWN_BEFORE"
else
  fail "unexpected pools before cash-out: up=$POOL_UP_BEFORE down=$POOL_DOWN_BEFORE"
fi

# ── 6. Cash out early during the Running phase ──────────────────────────────
wait_for_running_window "$ROUND_BET_END_LEDGER" "$ROUND_END_LEDGER"
assert_round_phase_eq "2" "Running phase"

step "Alice cash_out_early"
if ! CASHOUT_OUT="$(invoke "$ALICE_ID" cash_out_early --user "$ALICE_ADDR")"; then
  echo "$CASHOUT_OUT"
  fail "cash_out_early rejected (InvalidPhaseForCashout if the Running window was missed)"
  exit 1
fi
assert_event "$CASHOUT_OUT" '"cashout"},{"symbol":"early"'

# Event payload: (user, round_id, side, stake, cashout, forfeit). The exact
# i128 rendering differs between stellar CLI versions, so check that each
# amount appears as a whole number on the event line.
CASHOUT_EVENT="$(echo "$CASHOUT_OUT" | grep -F '"cashout"},{"symbol":"early"' | head -n1 || true)"
echo "event: $CASHOUT_EVENT"
if contains_int "$CASHOUT_EVENT" "$BET_AMOUNT" \
  && contains_int "$CASHOUT_EVENT" "$EXPECTED_CASHOUT" \
  && contains_int "$CASHOUT_EVENT" "$EXPECTED_FORFEIT"; then
  ok "cash-out event carries stake=$BET_AMOUNT cashout=$EXPECTED_CASHOUT forfeit=$EXPECTED_FORFEIT"
else
  fail "cash-out event payload missing stake/cashout/forfeit amounts"
fi

# ── 7. Conservation assertions (from on-chain state) ────────────────────────
step "Conservation assertions"
ROUND_JSON_AFTER="$(read_only "$ADMIN_ID" get_active_round)"
POOL_UP_AFTER="$(echo "$ROUND_JSON_AFTER" | jq -r '.pool_up')"
POOL_DOWN_AFTER="$(echo "$ROUND_JSON_AFTER" | jq -r '.pool_down')"
ALICE_BAL_AFTER_CASHOUT="$(read_int balance --user "$ALICE_ADDR")"
ALICE_PENDING_AFTER="$(read_int get_pending_winnings --user "$ALICE_ADDR")"
TREASURY_AFTER="$(read_int get_protocol_fee_treasury)"
INSURANCE_AFTER="$(read_int get_insurance_fund_balance)"

CASHOUT_OBSERVED=$((ALICE_PENDING_AFTER - ALICE_PENDING_BEFORE))
FORFEIT_OBSERVED=$(( (TREASURY_AFTER - TREASURY_BEFORE) + (INSURANCE_AFTER - INSURANCE_BEFORE) ))
echo "pending delta=$CASHOUT_OBSERVED  treasury delta=$((TREASURY_AFTER - TREASURY_BEFORE))  insurance delta=$((INSURANCE_AFTER - INSURANCE_BEFORE))"

if [[ "$CASHOUT_OBSERVED" -eq "$EXPECTED_CASHOUT" ]]; then
  ok "Alice pending winnings +$CASHOUT_OBSERVED == expected cashout $EXPECTED_CASHOUT"
else
  fail "Alice pending delta $CASHOUT_OBSERVED != expected cashout $EXPECTED_CASHOUT"
fi

if [[ "$FORFEIT_OBSERVED" -eq "$EXPECTED_FORFEIT" ]]; then
  ok "treasury + insurance +$FORFEIT_OBSERVED == expected forfeit $EXPECTED_FORFEIT"
else
  fail "treasury + insurance delta $FORFEIT_OBSERVED != expected forfeit $EXPECTED_FORFEIT"
fi

if [[ $((CASHOUT_OBSERVED + FORFEIT_OBSERVED)) -eq "$BET_AMOUNT" ]]; then
  ok "conservation: cashout $CASHOUT_OBSERVED + forfeit $FORFEIT_OBSERVED == stake $BET_AMOUNT"
else
  fail "conservation broken: cashout $CASHOUT_OBSERVED + forfeit $FORFEIT_OBSERVED != stake $BET_AMOUNT"
fi

if [[ "$POOL_UP_AFTER" -eq $((POOL_UP_BEFORE - BET_AMOUNT)) ]]; then
  ok "pool_up decreased by full stake: $POOL_UP_BEFORE → $POOL_UP_AFTER"
else
  fail "pool_up $POOL_UP_AFTER != $POOL_UP_BEFORE - $BET_AMOUNT"
fi

if [[ "$POOL_DOWN_AFTER" -eq "$POOL_DOWN_BEFORE" ]]; then
  ok "pool_down unchanged ($POOL_DOWN_AFTER)"
else
  fail "pool_down changed: $POOL_DOWN_BEFORE → $POOL_DOWN_AFTER"
fi

if [[ "$ALICE_BAL_AFTER_CASHOUT" -eq $((ALICE_BAL_START - BET_AMOUNT)) ]]; then
  ok "balance == start - stake: cash-out credited to pending winnings, not balance"
else
  fail "Alice balance $ALICE_BAL_AFTER_CASHOUT != $ALICE_BAL_START - $BET_AMOUNT"
fi

ALICE_POS="$(read_only "$ALICE_ID" get_user_position --user "$ALICE_ADDR" | tr -d '[:space:]')"
if [[ "$ALICE_POS" == "null" || -z "$ALICE_POS" ]]; then
  ok "Alice position removed from the round"
else
  fail "Alice position still present: $ALICE_POS"
fi

step "Second cash_out_early is rejected"
if SECOND_OUT="$(invoke "$ALICE_ID" cash_out_early --user "$ALICE_ADDR")"; then
  echo "$SECOND_OUT"
  fail "second cash_out_early unexpectedly succeeded"
else
  ok "second cash_out_early rejected (no position left)"
fi

# ── 8. Claim the cash-out ───────────────────────────────────────────────────
step "Alice claims her cash-out"
CLAIM_OUT="$(invoke "$ALICE_ID" claim_winnings --user "$ALICE_ADDR")"
assert_event "$CLAIM_OUT" '"claim"},{"symbol":"winnings"'
assert_pending_winnings_eq "$ALICE_ADDR" 0 "Alice pending cleared after claim"
assert_balance_eq "$ALICE_ADDR" $((ALICE_BAL_START - EXPECTED_FORFEIT)) "Alice net cost == forfeit only"

# ── 9. Resolve the round (one-sided after the cash-out) ─────────────────────
wait_for_round_end "$ROUND_END_LEDGER"

step "resolve_round (only Bob's DOWN position remains → one-sided refund)"
if RESOLVE_OUT="$(resolve_with_oracle "$RESOLVE_PRICE" "$ROUND_START_LEDGER" 1)"; then
  assert_event "$RESOLVE_OUT" '"pool"},{"symbol":"onesided"'
  assert_event "$RESOLVE_OUT" '"round"},{"symbol":"resolved"'
else
  echo "$RESOLVE_OUT"
  fail "resolve_round failed"
fi

step "Post-resolution assertions"
assert_pending_winnings_eq "$ALICE_ADDR" 0 "cashed-out Alice gets nothing from settlement"
assert_pending_winnings_eq "$BOB_ADDR" "$BET_AMOUNT_BOB" "Bob refunded his full stake"

ARCHIVE="$(read_only "$ALICE_ID" get_archived_round --round_id "$ROUND_ID")"
if echo "$ARCHIVE" | jq -e '.status == "Resolved"' >/dev/null 2>&1; then
  ok "round archived with Resolved status"
else
  fail "round archive missing or not Resolved"
fi
ARCHIVE_POOL_UP="$(echo "$ARCHIVE" | jq -r '.pool_up // empty')"
ARCHIVE_PARTICIPANTS="$(echo "$ARCHIVE" | jq -r '.participant_count // empty')"
if [[ "$ARCHIVE_POOL_UP" == "0" && "$ARCHIVE_PARTICIPANTS" == "1" ]]; then
  ok "archive reflects cash-out: pool_up=0, participant_count=1"
else
  fail "archive pool_up=$ARCHIVE_POOL_UP participant_count=$ARCHIVE_PARTICIPANTS (expected 0 / 1)"
fi

TOTAL_POT=$((BET_AMOUNT + BET_AMOUNT_BOB))
echo "  pot $TOTAL_POT = Alice cashout $EXPECTED_CASHOUT + forfeit $EXPECTED_FORFEIT + Bob refund $BET_AMOUNT_BOB"

step "SUCCESS — Early-cashout scenario completed"
