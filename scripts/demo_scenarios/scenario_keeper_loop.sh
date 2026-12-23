#!/usr/bin/env bash
#
# scenario_keeper_loop.sh — Demo scenario: keeper loop after settlement.
#
# Shows the "always-on" operating mode: once a round settles, a keeper holding
# the admin key calls `create_next_from_template` to open the next round
# without re-supplying the start price or mode.
#
# Flow:
#   initialize → mint (Alice, Bob) → set_round_template → create_round
#   → Alice bets UP, Bob bets DOWN → oracle resolves (UP wins)
#   → keeper: create_next_from_template → next round is active
#   → keeper repeats while a round is active: create_next_from_template is
#     rejected (single-active-round guard)
#
# Assertions:
#   - ("template","applied") event emitted by create_next_from_template
#   - the new round id is greater than the settled round id
#   - the new round is active, in the Betting phase, with the template price
#   - the settled round stays archived as Resolved
#   - a second create_next_from_template while a round is active fails
#
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
SCENARIO_NAME="Keeper-Loop"

START_PRICE=15000000        # 1.5 (7 decimals) — also the template price
RESOLVE_PRICE=16500000      # 1.65 — went UP
BET_AMOUNT=500000000        # 500 vXLM
BET_AMOUNT_BOB=300000000    # 300 vXLM

# shellcheck source=scripts/demo_scenarios/lib.sh
source "$SCRIPT_DIR/lib.sh"

# ── 1. Bootstrap ─────────────────────────────────────────────────────────────
preflight
start_network
create_identities
deploy_contract
initialize
mint_tokens

# ── 2. Configure the keeper template and run one round ──────────────────────
step "set_round_template (price=$START_PRICE, mode 0 = Up/Down)"
invoke "$ADMIN_ID" set_round_template --start_price "$START_PRICE" --mode 0

step "create_round (first round, opened by the operator)"
invoke "$ADMIN_ID" create_round --start_price "$START_PRICE" --mode 0

ROUND_JSON="$(read_only "$ADMIN_ID" get_active_round)"
FIRST_ROUND_ID="$(echo "$ROUND_JSON" | jq -r '.round_id // .start_ledger')"
FIRST_START_LEDGER="$(echo "$ROUND_JSON" | jq -r '.start_ledger')"
FIRST_END_LEDGER="$(echo "$ROUND_JSON" | jq -r '.end_ledger')"
echo "first round: id=$FIRST_ROUND_ID start_ledger=$FIRST_START_LEDGER end_ledger=$FIRST_END_LEDGER"

step "Alice bets UP, Bob bets DOWN"
invoke "$ALICE_ID" place_bet --user "$ALICE_ADDR" --amount "$BET_AMOUNT" --side Up >/dev/null
invoke "$BOB_ID" place_bet --user "$BOB_ADDR" --amount "$BET_AMOUNT_BOB" --side Down >/dev/null

wait_for_round_end "$FIRST_END_LEDGER"

step "resolve_round (price went UP)"
RESOLVE_OUT="$(resolve_with_oracle "$RESOLVE_PRICE" "$FIRST_START_LEDGER" 1)"
assert_event "$RESOLVE_OUT" '"round"},{"symbol":"summary"'
assert_no_active_round

# ── 3. Keeper step: open the next round from the template ───────────────────
step "keeper: create_next_from_template"
NEXT_OUT="$(invoke "$ADMIN_ID" create_next_from_template)"
assert_event "$NEXT_OUT" '"template"},{"symbol":"applied"'
assert_event "$NEXT_OUT" '"round"},{"symbol":"created"'

NEXT_JSON="$(read_only "$ADMIN_ID" get_active_round)"
NEXT_ROUND_ID="$(echo "$NEXT_JSON" | jq -r '.round_id // .start_ledger')"
NEXT_PRICE="$(echo "$NEXT_JSON" | jq -r '.price_start')"
echo "next round: id=$NEXT_ROUND_ID price_start=$NEXT_PRICE"

if [[ "$NEXT_ROUND_ID" -gt "$FIRST_ROUND_ID" ]]; then
  ok "next round id $NEXT_ROUND_ID > settled round id $FIRST_ROUND_ID"
else
  fail "next round id $NEXT_ROUND_ID is not greater than $FIRST_ROUND_ID"
fi

if [[ "$NEXT_PRICE" == "$START_PRICE" ]]; then
  ok "next round uses template price $START_PRICE"
else
  fail "next round price $NEXT_PRICE != template price $START_PRICE"
fi

assert_round_phase_eq "1" "Next round is in the Betting phase"

# ── 4. Guard: no overlapping rounds ─────────────────────────────────────────
step "keeper: create_next_from_template while a round is active must fail"
set +e
OVERLAP_OUT="$(invoke "$ADMIN_ID" create_next_from_template)"
OVERLAP_CODE=$?
set -e
if [[ $OVERLAP_CODE -ne 0 ]]; then
  ok "overlapping create_next_from_template rejected"
else
  fail "overlapping create_next_from_template unexpectedly succeeded: $OVERLAP_OUT"
fi

# ── 5. The settled round is untouched ───────────────────────────────────────
step "Settled round remains archived"
ARCHIVE="$(read_only "$ALICE_ID" get_archived_round --round_id "$FIRST_ROUND_ID")"
if echo "$ARCHIVE" | jq -e '.status == "Resolved"' >/dev/null 2>&1; then
  ok "first round archived with Resolved status"
else
  fail "first round archive missing or not Resolved"
fi

step "SUCCESS — keeper-loop scenario completed"
