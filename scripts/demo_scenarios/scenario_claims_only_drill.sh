#!/usr/bin/env bash
#
# scenario_claims_only_drill.sh — Emergency drill: ClaimsOnly incident mode.
#
# Mirrors docs/EMERGENCY_DRILL.md and docs/STATUS_CODES.md:
#   1. Place bets successfully in Normal mode.
#   2. Switch runtime mode to ClaimsOnly with set_runtime_mode(1).
#   3. Assert that place_bet is rejected with ContractPaused (#22).
#   4. Assert that claim_winnings succeeds while ClaimsOnly is active.
#   5. Restore Normal mode after the drill.
#
# The in-flight round created before the incident is resolved *inside*
# ClaimsOnly, exercising the operator rule "settlement and in-flight claims
# remain available". If any intermediate step fails, the shared cleanup trap
# restores Normal mode before tearing the deployment down.
#
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
SCENARIO_NAME="ClaimsOnly-Drill"

# Scenario-specific parameters
START_PRICE=15000000        # 1.5 (7 decimals)
RESOLVE_PRICE=16500000      # 1.65 — price went UP, Alice wins
BET_AMOUNT=500000000        # 500 vXLM
BET_AMOUNT_BOB=300000000    # 300 vXLM
RECOVERY_BET_AMOUNT=100000000 # 100 vXLM

# shellcheck source=scripts/demo_scenarios/lib.sh
source "$SCRIPT_DIR/lib.sh"

# ── 1. Bootstrap ─────────────────────────────────────────────────────────────
preflight
start_network
create_identities
deploy_contract
RESTORE_NORMAL_ON_EXIT=1
initialize
mint_tokens

# Keep the oracle live so get_protocol_health reports CLAIMS_ONLY (6) instead
# of escalating to MULTIPLE_ISSUES (5) on a stale heartbeat.
step "update_oracle_heartbeat (status 0 = active)"
invoke "$ORACLE_ID" update_oracle_heartbeat --status 0

# ── 2. Baseline: Normal mode with an active round ───────────────────────────
step "Baseline runtime mode (Normal = 0)"
assert_runtime_mode_eq "0" "before drill"

step "create_round (mode 0 = Up/Down)"
invoke "$ADMIN_ID" create_round --start_price "$START_PRICE" --mode 0

ROUND_JSON="$(read_only "$ADMIN_ID" get_active_round)"
ROUND_START_LEDGER="$(echo "$ROUND_JSON" | jq -r '.start_ledger')"
ROUND_END_LEDGER="$(echo "$ROUND_JSON" | jq -r '.end_ledger')"
echo "active round: start_ledger=$ROUND_START_LEDGER end_ledger=$ROUND_END_LEDGER"

assert_protocol_status_eq "Active" "Normal mode with an active round"
assert_health_status_code_eq "0" "HEALTHY"

step "Alice bets 500 vXLM UP (Normal mode)"
ALICE_BET="$(invoke "$ALICE_ID" place_bet --user "$ALICE_ADDR" --amount "$BET_AMOUNT" --side Up)"
assert_event "$ALICE_BET" '"bet"},{"symbol":"placed"'

step "Bob bets 300 vXLM DOWN (Normal mode)"
BOB_BET="$(invoke "$BOB_ID" place_bet --user "$BOB_ADDR" --amount "$BET_AMOUNT_BOB" --side Down)"
assert_event "$BOB_BET" '"bet"},{"symbol":"placed"'

# ── 3. Incident: enter ClaimsOnly ───────────────────────────────────────────
step "set_runtime_mode(1) — enter ClaimsOnly"
invoke "$ADMIN_ID" set_runtime_mode --mode 1

assert_runtime_mode_eq "1" "ClaimsOnly active"
assert_protocol_status_eq "ClaimsOnly" "ClaimsOnly incident"
assert_not_paused "ClaimsOnly is not FullyPaused"
assert_health_status_code_eq "6" "CLAIMS_ONLY"

# ── 4. New bets must be rejected ────────────────────────────────────────────
step "place_bet must fail in ClaimsOnly (ContractPaused / #22)"
assert_invoke_fails 'Error\(Contract, #22\)|ContractPaused|#22' "$ALICE_ID" \
  place_bet --user "$ALICE_ADDR" --amount "$BET_AMOUNT" --side Up

# ── 5. In-flight settlement and claims remain available ─────────────────────
wait_for_round_end "$ROUND_END_LEDGER"

step "resolve_round while ClaimsOnly (settlement allowed)"
if ! RESOLVE_OUT="$(resolve_with_oracle "$RESOLVE_PRICE" "$ROUND_START_LEDGER" 1)"; then
  echo "$RESOLVE_OUT"
  fail "resolve_round failed while ClaimsOnly"
  exit 1
fi
assert_event "$RESOLVE_OUT" '"round"},{"symbol":"summary"'
assert_event "$RESOLVE_OUT" '"round"},{"symbol":"resolved"'

assert_runtime_mode_eq "1" "still ClaimsOnly after settlement"

# UP won: Alice's payout includes Bob's losing stake.
assert_pending_winnings_gt "$ALICE_ADDR" "$BET_AMOUNT" "Alice payout available in ClaimsOnly"
assert_pending_winnings_eq "$BOB_ADDR" 0 "Bob lost in ClaimsOnly"

step "claim_winnings while ClaimsOnly (allowed)"
CLAIM_OUT="$(invoke "$ALICE_ID" claim_winnings --user "$ALICE_ADDR")"
assert_event "$CLAIM_OUT" '"claim"},{"symbol":"winnings"'
assert_pending_winnings_eq "$ALICE_ADDR" 0 "Alice pending cleared after claim"
assert_balance_gt "$ALICE_ADDR" 1000000000 "Alice balance grew after claim"
assert_runtime_mode_eq "1" "still ClaimsOnly after claim"

# ── 6. Recovery: restore Normal mode ────────────────────────────────────────
step "set_runtime_mode(0) — restore Normal"
invoke "$ADMIN_ID" set_runtime_mode --mode 0
NORMAL_MODE_RESTORED=1

assert_runtime_mode_eq "0" "Normal restored"
assert_not_paused "Normal is not paused"
# STATUS_CODES.md maps Normal + no active round to ClaimsOnly (idle), so the
# global status is ClaimsOnly while the runtime mode itself is Normal.
assert_protocol_status_eq "ClaimsOnly" "Normal idle (no active round)"
assert_health_status_code_eq "4" "NO_ACTIVE_ROUND"

# ── 7. Prove trading is open again ─────────────────────────────────────────
step "create_round after recovery + place a bet"
invoke "$ADMIN_ID" create_round --start_price "$START_PRICE" --mode 0
ROUND2_JSON="$(read_only "$ADMIN_ID" get_active_round)"
ROUND2_ID="$(echo "$ROUND2_JSON" | jq -r '.round_id')"
echo "recovery round_id=$ROUND2_ID"

RECOVERY_BET="$(invoke "$ALICE_ID" place_bet --user "$ALICE_ADDR" --amount "$RECOVERY_BET_AMOUNT" --side Up)"
assert_event "$RECOVERY_BET" '"bet"},{"symbol":"placed"'
assert_protocol_status_eq "Active" "Normal trading restored"

step "SUCCESS — ClaimsOnly emergency drill completed"
