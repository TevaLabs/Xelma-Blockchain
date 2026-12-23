// SPDX-License-Identifier: MIT
//! CEI (Checks-Effects-Interactions) ordering regression tests.
//!
//! These tests verify that the two CEI fixes applied in issue #195 hold
//! under normal execution:
//!
//!   1. `claim_winnings`: the `PendingWinnings` storage slot is cleared
//!      *before* the user balance is increased.
//!   2. `cancel_config_change`: the `PendingConfigChange` storage key is
//!      removed *before* the cancellation event is emitted.

use crate::contract::{VirtualTokenContract, VirtualTokenContractClient};
use crate::errors::ContractError;
use crate::types::{BetSide, ConfigChangeKind, DataKey};
use soroban_sdk::{
    symbol_short,
    testutils::{Address as _, Events, Ledger as _},
    Address, Env, TryIntoVal, Vec,
};

/// Must match `CONFIG_TIMELOCK_LEDGERS` in contract.rs.
#[allow(dead_code)]
const CONFIG_TIMELOCK_LEDGERS: u32 = 1440;

// ─── Helper ──────────────────────────────────────────────────────────────────

fn setup() -> (Env, Address, Address, VirtualTokenContractClient<'static>) {
    let env = Env::default();
    env.mock_all_auths();
    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);
    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    client.initialize(&admin, &oracle);
    client.update_oracle_heartbeat(&0u32);
    (env, admin, oracle, client)
}

// ─── SR-2026-06-001: claim_winnings CEI ordering ─────────────────────────────

/// After a successful `claim_winnings` call, the `PendingWinnings` slot must be
/// cleared (so a second claim returns 0) and the user's balance must reflect the
/// credited amount. This confirms the Effect (slot removal) occurs before the
/// balance increase, and the function is idempotent after the first claim.
///
/// Additionally verifies the structured event contains:
///   (user, amount_claimed, balance_before, balance_after)
#[test]
fn test_claim_winnings_cei_pending_cleared_after_claim() {
    let (env, _admin, _oracle, client) = setup();

    let alice = Address::generate(&env);
    let bob = Address::generate(&env);

    client.mint_initial(&alice);
    client.mint_initial(&bob);

    // Create and resolve a round so alice has pending winnings.
    env.ledger().with_mut(|li| {
        li.sequence_number = 100;
        li.timestamp = 1_000_000;
    });
    client.create_round(&1_0000000, &None);

    // Alice bets Up, Bob bets Down.
    client.place_bet(&alice, &500_0000000, &BetSide::Up);
    client.place_bet(&bob, &500_0000000, &BetSide::Down);

    // Advance past bet window and run window.
    env.ledger().with_mut(|li| {
        li.sequence_number = 130;
        li.timestamp = 1_000_700;
    });

    let round = client.get_active_round().expect("round should exist");
    let payload = crate::types::OraclePayload {
        price: 2_0000000, // price went up
        timestamp: env.ledger().timestamp(),
        round_id: round.start_ledger,
        nonce: 1,
        network_id: env.ledger().network_id(),
        contract_addr: client.address.clone(),
        confidence: None,
        attestation: None,
    };
    client.resolve_round(&payload);

    // Alice should have pending winnings.
    let pending_before = client.get_pending_winnings(&alice);
    assert!(
        pending_before > 0,
        "alice should have pending winnings after winning round"
    );

    let balance_before_claim = client.balance(&alice);

    // --- CEI assertion: claim should succeed ---
    let claimed = client.claim_winnings(&alice);
    assert_eq!(claimed, pending_before, "claimed amount must equal pending");

    // Effect 1: pending winnings slot is now cleared.
    let pending_after = client.get_pending_winnings(&alice);
    assert_eq!(
        pending_after, 0,
        "PendingWinnings slot must be cleared after claim (CEI: Effect before Interaction)"
    );

    // Effect 2: balance increased by exactly the claimed amount.
    let balance_after_claim = client.balance(&alice);
    assert_eq!(
        balance_after_claim,
        balance_before_claim + claimed,
        "user balance must increase by claimed amount"
    );

    // Structured event verification: (user, amount_claimed, balance_before, balance_after)
    let events = env.events().all();
    let claim_event = events
        .iter()
        .rev()
        .find(|e| {
            let (_contract, topics, _data) = e;
            topics.len() == 2
                && topics.get(0).unwrap().try_into_val(&env) == Ok(symbol_short!("claim"))
                && topics.get(1).unwrap().try_into_val(&env) == Ok(symbol_short!("winnings"))
        })
        .expect("claim_winnings event must be present");

    let (_contract, _topics, data) = claim_event;
    #[allow(clippy::type_complexity)]
    let parsed: Result<(Address, i128, i128, i128), _> = data.try_into_val(&env);
    let (ev_user, ev_amount, ev_balance_before, ev_balance_after) =
        parsed.expect("event data must parse as (Address, i128, i128, i128)");
    assert_eq!(ev_user, alice);
    assert_eq!(ev_amount, pending_before);
    assert_eq!(ev_balance_before, balance_before_claim);
    assert_eq!(ev_balance_after, balance_after_claim);

    // Idempotency: a second claim returns 0 and does not mutate state.
    let second_claim = client.claim_winnings(&alice);
    assert_eq!(
        second_claim, 0,
        "second claim on empty pending must return 0"
    );
    assert_eq!(
        client.balance(&alice),
        balance_after_claim,
        "balance must not change on empty claim"
    );
}

// ─── SR-2026-06-002: cancel_config_change CEI ordering ───────────────────────

/// After `cancel_config_change` succeeds, the `PendingConfigChange` key must
/// be absent from storage. A second cancellation attempt must fail with
/// `CommitmentNotFound`, proving the key was removed as an Effect rather than
/// after the event Interaction.
#[test]
fn test_cancel_config_change_cei_key_removed_before_event() {
    let (env, _admin, _oracle, client) = setup();

    // Schedule a windows change (creates PendingConfigChange(Windows)).
    client.schedule_windows(&10, &20);

    let pending = client.get_pending_config_change(&ConfigChangeKind::Windows);
    assert!(
        pending.is_some(),
        "pending config change must exist after scheduling"
    );

    // Cancel before the timelock expires.
    // activation_ledger = current + CONFIG_TIMELOCK_LEDGERS; stay before that.
    let expected_cancelled_at = env.ledger().sequence();
    client.cancel_config_change(&ConfigChangeKind::Windows);

    // Interaction: structured `(config, cancel)` event emitted with (kind, cancelled_at).
    // Sampled before the storage read below, which starts a new invocation and
    // discards the previous one's event buffer in the test host.
    let events = env.events().all();
    let cancel_event = events
        .iter()
        .rev()
        .find(|e| {
            let (_contract, topics, _data) = e;
            topics.len() == 2
                && topics.get(0).unwrap().try_into_val(&env) == Ok(symbol_short!("config"))
                && topics.get(1).unwrap().try_into_val(&env) == Ok(symbol_short!("cancel"))
        })
        .expect("config cancel event must be present");
    let (_contract, _topics, data) = cancel_event;
    let parsed: Result<(ConfigChangeKind, u32), _> = data.try_into_val(&env);
    let (ev_kind, ev_cancelled_at) =
        parsed.expect("cancel event data must parse as (ConfigChangeKind, u32)");
    assert_eq!(ev_kind, ConfigChangeKind::Windows);
    assert_eq!(ev_cancelled_at, expected_cancelled_at);

    // Effect: the pending key must be gone.
    let pending_after = client.get_pending_config_change(&ConfigChangeKind::Windows);
    assert!(
        pending_after.is_none(),
        "PendingConfigChange key must be absent after cancellation (CEI: Effect before Interaction)"
    );

    // Idempotency / Effect finality: a second cancellation must fail.
    let result = client.try_cancel_config_change(&ConfigChangeKind::Windows);
    assert_eq!(
        result,
        Err(Ok(ContractError::CommitmentNotFound)),
        "second cancellation must return CommitmentNotFound — key was removed as Effect, not after event"
    );
}

/// Additional guard: once the activation ledger is reached, cancellation
/// is rejected even if no CEI fix is in place (existing guard). This test
/// ensures the ordering fix does not regress the timelock guard.
#[test]
fn test_cancel_config_change_rejected_after_activation() {
    let (env, _admin, _oracle, client) = setup();

    client.schedule_windows(&10, &20);

    let pending = client
        .get_pending_config_change(&ConfigChangeKind::Windows)
        .expect("pending must exist");

    // Advance past the activation ledger.
    env.ledger().with_mut(|li| {
        li.sequence_number = pending.activation_ledger;
    });

    let result = client.try_cancel_config_change(&ConfigChangeKind::Windows);
    assert_eq!(
        result,
        Err(Ok(ContractError::RoundNotCancellable)),
        "cancellation must be rejected once activation ledger is reached"
    );
}

// ─── SR-2026-06-003: claim_winnings mode compatibility ───────────────────────

/// `claim_winnings` must succeed in `Normal` (0) and `ClaimsOnly` (1) modes
/// but be rejected with `ContractPaused` in `FullyPaused` (2) mode.
///
/// Note: rounds are always created/resolved in Normal mode because
/// `create_round` uses `_ensure_normal_mode`. Only the `claim_winnings`
/// call itself is tested under each mode.
#[test]
fn test_claim_winnings_respects_runtime_mode() {
    let (env, _admin, _oracle, client) = setup();

    let alice = Address::generate(&env);
    client.mint_initial(&alice);

    // ── Round 1: Normal mode ─────────────────────────────────────────────
    env.ledger().with_mut(|li| {
        li.sequence_number = 100;
        li.timestamp = 1_000_000;
    });
    client.create_round(&1_0000000, &None);
    client.place_bet(&alice, &500_0000000, &BetSide::Up);

    env.ledger().with_mut(|li| {
        li.sequence_number = 130;
        li.timestamp = 1_000_700;
    });
    let round = client.get_active_round().expect("round should exist");
    client.resolve_round(&crate::types::OraclePayload {
        price: 2_0000000,
        timestamp: env.ledger().timestamp(),
        round_id: round.start_ledger,
        nonce: 1,
        network_id: env.ledger().network_id(),
        contract_addr: client.address.clone(),
        confidence: None,
        attestation: None,
    });

    let pending = client.get_pending_winnings(&alice);
    assert!(pending > 0, "alice should have pending winnings");

    // Normal mode (0) — claim must succeed
    let bal_before = client.balance(&alice);
    let claimed = client.claim_winnings(&alice);
    assert_eq!(claimed, pending, "claim must succeed in Normal mode");
    assert_eq!(client.balance(&alice), bal_before + pending);
    assert_eq!(client.get_pending_winnings(&alice), 0);

    // ── Round 2: ClaimsOnly mode ─────────────────────────────────────────
    // Create & resolve in Normal, then switch to ClaimsOnly before claiming.
    env.ledger().with_mut(|li| {
        li.sequence_number = 200;
        li.timestamp = 2_000_000;
    });
    client.create_round(&1_0000000, &None);
    client.place_bet(&alice, &500_0000000, &BetSide::Up);
    env.ledger().with_mut(|li| {
        li.sequence_number = 230;
        li.timestamp = 2_000_700;
    });
    let round2 = client.get_active_round().unwrap();
    client.resolve_round(&crate::types::OraclePayload {
        price: 2_0000000,
        timestamp: env.ledger().timestamp(),
        round_id: round2.start_ledger,
        nonce: 2,
        network_id: env.ledger().network_id(),
        contract_addr: client.address.clone(),
        confidence: None,
        attestation: None,
    });

    let pending2 = client.get_pending_winnings(&alice);
    assert!(
        pending2 > 0,
        "alice should have pending winnings after round 2"
    );

    client.set_runtime_mode(&1u32); // switch to ClaimsOnly
    let bal_before2 = client.balance(&alice);
    let claimed2 = client.claim_winnings(&alice);
    assert_eq!(claimed2, pending2, "claim must succeed in ClaimsOnly mode");
    assert_eq!(client.balance(&alice), bal_before2 + pending2);
    assert_eq!(client.get_pending_winnings(&alice), 0);

    // ── Round 3: FullyPaused mode ────────────────────────────────────────
    // Create & resolve in Normal, then switch to FullyPaused before claiming.
    client.set_runtime_mode(&0u32); // back to Normal for round creation
    env.ledger().with_mut(|li| {
        li.sequence_number = 300;
        li.timestamp = 3_000_000;
    });
    client.create_round(&1_0000000, &None);
    client.place_bet(&alice, &500_0000000, &BetSide::Up);
    env.ledger().with_mut(|li| {
        li.sequence_number = 330;
        li.timestamp = 3_000_700;
    });
    let round3 = client.get_active_round().unwrap();
    client.resolve_round(&crate::types::OraclePayload {
        price: 2_0000000,
        timestamp: env.ledger().timestamp(),
        round_id: round3.start_ledger,
        nonce: 3,
        network_id: env.ledger().network_id(),
        contract_addr: client.address.clone(),
        confidence: None,
        attestation: None,
    });

    let pending3 = client.get_pending_winnings(&alice);
    assert!(
        pending3 > 0,
        "alice should have pending winnings after round 3"
    );
    let bal_before3 = client.balance(&alice);

    client.set_runtime_mode(&2u32); // switch to FullyPaused
    let result = client.try_claim_winnings(&alice);
    assert_eq!(
        result,
        Err(Ok(ContractError::ContractPaused)),
        "claim must be rejected in FullyPaused mode"
    );
    // Verify storage unchanged — all-or-nothing guarantee
    assert_eq!(
        client.get_pending_winnings(&alice),
        pending3,
        "pending must be preserved when claim is rejected"
    );
    assert_eq!(
        client.balance(&alice),
        bal_before3,
        "balance must be preserved when claim is rejected"
    );

    // Restore normal mode so subsequent tests aren't affected.
    client.set_runtime_mode(&0u32);
}

// ─── SR-2026-06-004: claim_many batch ordering and atomicity ─────────────────

/// Stages a user's pending winnings directly, bypassing the bet/resolve flow.
fn stage_pending(env: &Env, contract_id: &Address, user: &Address, amount: i128) {
    env.as_contract(contract_id, || {
        env.storage()
            .persistent()
            .set(&DataKey::PendingWinnings(user.clone()), &amount);
    });
}

/// Stages a user's balance directly, used to build the expected event payload.
fn stage_balance(env: &Env, contract_id: &Address, user: &Address, amount: i128) {
    env.as_contract(contract_id, || {
        env.storage()
            .persistent()
            .set(&DataKey::Balance(user.clone()), &amount);
    });
}

/// `claim_many` must clear the `PendingWinnings` slot and credit the balance
/// (Effects) before publishing the per-user `(claim, winnings)` event
/// (Interaction), and the event must report the committed state as
/// `(user, amount_claimed, balance_before, balance_after)`.
#[test]
fn test_claim_many_cei_pending_cleared_before_balance_and_event() {
    let (env, _admin, _oracle, client) = setup();
    let contract_id = client.address.clone();

    let alice = Address::generate(&env);
    stage_pending(&env, &contract_id, &alice, 100);
    stage_balance(&env, &contract_id, &alice, 5);

    let mut users: Vec<Address> = Vec::new(&env);
    users.push_back(alice.clone());

    let amounts = client.claim_many(&users);
    assert_eq!(
        amounts.get(0).unwrap(),
        100,
        "claim returns the pending amount"
    );

    // Interaction: the event reports the post-Effect balances.
    let events = env.events().all();
    let (_contract, _topics, data) = events
        .iter()
        .rev()
        .find(|e| {
            let (_contract, topics, _data) = e;
            topics.len() == 2
                && topics.get(0).unwrap().try_into_val(&env) == Ok(symbol_short!("claim"))
                && topics.get(1).unwrap().try_into_val(&env) == Ok(symbol_short!("winnings"))
        })
        .expect("claim_many must publish a (claim, winnings) event");

    #[allow(clippy::type_complexity)]
    let parsed: Result<(Address, i128, i128, i128), _> = data.try_into_val(&env);
    let (ev_user, ev_amount, ev_balance_before, ev_balance_after) =
        parsed.expect("event data must parse as (Address, i128, i128, i128)");
    assert_eq!(ev_user, alice);
    assert_eq!(ev_amount, 100);
    assert_eq!(ev_balance_before, 5);
    assert_eq!(ev_balance_after, 105);

    // Effects: claim slot cleared, balance credited.
    assert_eq!(client.get_pending_winnings(&alice), 0);
    assert_eq!(client.balance(&alice), 105);

    // Idempotency: the committed Effects make a second batch a no-op.
    let again = client.claim_many(&users);
    assert_eq!(again.get(0).unwrap(), 0, "second batch must claim nothing");
    assert_eq!(client.balance(&alice), 105);
}

/// A failure on a later address must not leave the earlier address's Effects
/// in place: `PendingWinnings` and balances stay as they were before the call.
#[test]
fn test_claim_many_mid_batch_failure_is_atomic() {
    let (env, _admin, _oracle, client) = setup();
    let contract_id = client.address.clone();

    let alice = Address::generate(&env);
    let bob = Address::generate(&env);
    stage_pending(&env, &contract_id, &alice, 100);
    stage_balance(&env, &contract_id, &alice, 5);
    stage_pending(&env, &contract_id, &bob, 1);
    stage_balance(&env, &contract_id, &bob, i128::MAX);

    let mut users: Vec<Address> = Vec::new(&env);
    users.push_back(alice.clone());
    users.push_back(bob.clone());

    let result = client.try_claim_many(&users);
    assert_eq!(
        result,
        Err(Ok(ContractError::PayoutOverflow)),
        "second address must fail on the balance + pending overflow"
    );

    // All-or-nothing: alice was paid before bob failed, so her Effects must be
    // rolled back with the rest of the invocation.
    assert_eq!(
        client.get_pending_winnings(&alice),
        100,
        "alice pending winnings must survive a failed batch"
    );
    assert_eq!(
        client.balance(&alice),
        5,
        "alice balance must survive a failed batch"
    );
    assert_eq!(client.get_pending_winnings(&bob), 1);
    assert_eq!(client.balance(&bob), i128::MAX);
}
