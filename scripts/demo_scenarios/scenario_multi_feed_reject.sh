#!/usr/bin/env bash
#
# scenario_multi_feed_reject.sh — Demo: multi-feed oracle rejection classes.
#
# Demonstrates operator-visible failure branches for resolve_round_multi:
#   - TooFewObservations (ContractError #72)
#   - DuplicateOracleSource (ContractError #74)
#
# The script expects these calls to fail and exits 0 only when the expected
# contract error codes are observed.
#
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
SCENARIO_NAME="Multi-Feed-Reject"

START_PRICE=15000000        # 1.5 (7 decimals)
BET_AMOUNT=500000000        # 500 vXLM
BET_AMOUNT_BOB=300000000    # 300 vXLM

# shellcheck source=scripts/demo_scenarios/lib.sh
source "$SCRIPT_DIR/lib.sh"

assert_contract_error() {
  local output="$1" code="$2" label="$3"
  if echo "$output" | grep -q "Error(Contract, #${code})"; then
    ok "$label rejected with ContractError #${code}"
  else
    fail "$label did not surface ContractError #${code}"
    echo "  output: $output"
  fi
}

resolve_multi_expect_error() {
  local label="$1" prices_json="$2" sources_json="$3" expected_code="$4" nonce="$5"
  local ts payload out
  ts=$(( $(date +%s) - 10 ))
  payload="$(jq -nc \
    --argjson prices "$prices_json" \
    --argjson sources "$sources_json" \
    --argjson timestamp "$ts" \
    --argjson round_id "$ROUND_START_LEDGER" \
    --argjson nonce "$nonce" \
    --arg network_id "$NETWORK_ID_HEX" \
    --arg contract_addr "$CONTRACT_ID" \
    '{prices: $prices, sources: $sources, timestamp: $timestamp, round_id: $round_id, nonce: $nonce, network_id: $network_id, contract_addr: $contract_addr}')"
  echo "payload ($label): $payload"
  out="$(invoke "$ORACLE_ID" resolve_round_multi --payload "$payload" 2>&1 || true)"
  assert_contract_error "$out" "$expected_code" "$label"
}

# ── 1. Bootstrap ─────────────────────────────────────────────────────────────
preflight
start_network
create_identities
deploy_contract
initialize
mint_tokens

# ── 2. Configure quorum so rejection paths are reachable ─────────────────────
step "set_oracle_quorum_config (min=3, quorum=2, outlier_bps=500)"
QUORUM_CFG="$(jq -nc '{min_observations: 3, quorum_threshold: 2, outlier_threshold_bps: 500}')"
invoke "$ADMIN_ID" set_oracle_quorum_config --cfg "$QUORUM_CFG"

# ── 3. Create round and place bets (keeps round realistic) ───────────────────
step "create_round (mode 0 = Up/Down)"
invoke "$ADMIN_ID" create_round --start_price "$START_PRICE" --mode 0
ROUND_JSON="$(read_only "$ADMIN_ID" get_active_round)"
ROUND_START_LEDGER="$(echo "$ROUND_JSON" | jq -r '.start_ledger')"
ROUND_END_LEDGER="$(echo "$ROUND_JSON" | jq -r '.end_ledger')"
echo "active round: start_ledger=$ROUND_START_LEDGER end_ledger=$ROUND_END_LEDGER"

step "place bets"
ALICE_BET="$(invoke "$ALICE_ID" place_bet --user "$ALICE_ADDR" --amount "$BET_AMOUNT" --side Up)"
assert_event "$ALICE_BET" '"bet"},{"symbol":"placed"'
BOB_BET="$(invoke "$BOB_ID" place_bet --user "$BOB_ADDR" --amount "$BET_AMOUNT_BOB" --side Down)"
assert_event "$BOB_BET" '"bet"},{"symbol":"placed"'

wait_for_round_end "$ROUND_END_LEDGER"

# ── 4. Expected failure: TooFewObservations (#72) ───────────────────────────
step "reject: TooFewObservations when observations < min_observations"
resolve_multi_expect_error \
  "too-few-observations" \
  '["16500000","16480000"]' \
  '[0,1]' \
  72 \
  1

# ── 5. Expected failure: DuplicateOracleSource (#74) ─────────────────────────
step "reject: DuplicateOracleSource when source ids repeat"
resolve_multi_expect_error \
  "duplicate-oracle-source" \
  '["16500000","16490000","16510000"]' \
  '[0,1,1]' \
  74 \
  2

# ── 6. Control: valid multi-feed resolves successfully ───────────────────────
step "control: valid multi-feed payload resolves"
RESOLVE_OUT="$(resolve_with_oracle_multi "$ROUND_START_LEDGER" 3)" || true
if echo "$RESOLVE_OUT" | grep -q '"oracle"},{"symbol":"multisum"'; then
  ok "valid multi-feed payload accepted after rejection cases"
else
  fail "valid multi-feed payload did not resolve after rejection cases"
  echo "  output: $RESOLVE_OUT"
fi

assert_no_active_round
