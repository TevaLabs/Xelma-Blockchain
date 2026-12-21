// SPDX-License-Identifier: MIT
//! Tests for storage TTL rent policy enforcement (Issue #142).

use super::config_helpers::apply_max_stake;
use crate::common::{TTL_BUMP_AMOUNT, TTL_BUMP_THRESHOLD};
use crate::contract::{VirtualTokenContract, VirtualTokenContractClient};
use crate::storage;
use crate::types::{BetSide, DataKeyCore, DataKeyScoped, OraclePayload};
use soroban_sdk::testutils::storage::Persistent as _;
use soroban_sdk::testutils::{Address as _, Ledger as _};
use soroban_sdk::{Address, Env, Vec};

#[test]
fn test_schema_version_and_admin_ttl_extended_on_interaction() {
    let env = Env::default();
    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);
    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);

    env.mock_all_auths();

    // Initialize the contract
    client.initialize(&admin, &oracle);

    // SchemaVersion and Admin are long-lived keys.
    // Verify they are extended to BUMP_AMOUNT (518_400 ledgers)
    let schema_ttl = env.as_contract(&contract_id, || {
        env.storage()
            .persistent()
            .get_ttl(&DataKeyCore::SchemaVersion)
    });
    assert!(schema_ttl >= 518_400);

    let admin_ttl = env.as_contract(&contract_id, || {
        env.storage().persistent().get_ttl(&DataKeyCore::Admin)
    });
    assert!(admin_ttl >= 518_400);
}

#[test]
fn test_balance_ttl_extended_on_mint_and_query() {
    let env = Env::default();
    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);
    let user = Address::generate(&env);

    env.mock_all_auths();

    // Call mint_initial, which writes to user's Balance
    client.mint_initial(&user);

    // Verify balance key is extended to BUMP_AMOUNT
    let balance_ttl = env.as_contract(&contract_id, || {
        env.storage()
            .persistent()
            .get_ttl(&DataKeyScoped::Balance(user.clone()))
    });
    assert!(balance_ttl >= 518_400);

    // Query balance, which also reads and extends TTL
    client.balance(&user);
    let balance_ttl_after = env.as_contract(&contract_id, || {
        env.storage()
            .persistent()
            .get_ttl(&DataKeyScoped::Balance(user.clone()))
    });
    assert!(balance_ttl_after >= 518_400);
}

#[test]
fn test_paused_and_configs_ttl_extended_on_calls() {
    let env = Env::default();
    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);
    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);

    env.mock_all_auths();
    client.initialize(&admin, &oracle);

    // Set and get max stake to trigger TTL extensions
    apply_max_stake(&env, &client, Some(100_000_000_000));
    client.get_max_stake();

    let max_stake_ttl = env.as_contract(&contract_id, || {
        env.storage().persistent().get_ttl(&DataKeyCore::MaxStake)
    });
    assert!(max_stake_ttl >= 518_400);

    // Paused config key checked in ensure_not_paused
    let paused_ttl = env.as_contract(&contract_id, || {
        env.storage().persistent().get_ttl(&DataKeyCore::Paused)
    });
    assert!(paused_ttl >= 518_400);
}

#[test]
fn test_oracle_and_heartbeat_ttl_extended() {
    let env = Env::default();
    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);
    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);

    env.mock_all_auths();
    client.initialize(&admin, &oracle);

    // Trigger heartbeat which updates OracleHeartbeat
    client.update_oracle_heartbeat(&0u32); // status 0 (online)

    let heartbeat_ttl = env.as_contract(&contract_id, || {
        env.storage()
            .persistent()
            .get_ttl(&DataKeyCore::OracleHeartbeat)
    });
    assert!(heartbeat_ttl >= 518_400);

    let oracle_ttl = env.as_contract(&contract_id, || {
        env.storage().persistent().get_ttl(&DataKeyCore::Oracle)
    });
    assert!(oracle_ttl >= 518_400);
}

#[test]
fn test_batch_touch_ttl_touches_allowlisted_keys() {
    let env = Env::default();
    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);
    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);

    env.mock_all_auths();
    client.initialize(&admin, &oracle);

    // Build a list of allowlisted keys that should exist after init.
    let keys: Vec<DataKeyCore> = Vec::from_array(
        &env,
        [
            DataKeyCore::Admin,
            DataKeyCore::Oracle,
            DataKeyCore::SchemaVersion,
            DataKeyCore::Paused,
            DataKeyCore::BetWindowLedgers,
            DataKeyCore::RunWindowLedgers,
        ],
    );

    let touched = client.batch_touch_ttl(&keys);
    assert_eq!(touched, 6, "all 6 keys exist and should be touched");

    // Verify each key now has a fresh TTL
    for key in keys.iter() {
        let ttl = env.as_contract(&contract_id, || env.storage().persistent().get_ttl(&key));
        assert!(
            ttl >= 518_400,
            "TTL for key should be bumped to at least BUMP_AMOUNT"
        );
    }
}

#[test]
fn test_batch_touch_ttl_skips_absent_keys() {
    let env = Env::default();
    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);
    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);

    env.mock_all_auths();
    client.initialize(&admin, &oracle);

    // Include keys that are allowlisted but not yet set (e.g., CloseBufferLedgers,
    // MaxStake — not set by initialize).
    let keys: Vec<DataKeyCore> = Vec::from_array(
        &env,
        [
            DataKeyCore::Admin,
            DataKeyCore::CloseBufferLedgers, // not set during init
            DataKeyCore::MaxStake,           // not set during init
        ],
    );

    let touched = client.batch_touch_ttl(&keys);
    // Only Admin exists; CloseBufferLedgers and MaxStake are absent from storage.
    assert_eq!(touched, 1, "only Admin exists among the supplied keys");
}

#[test]
fn test_batch_touch_ttl_rejects_non_allowlisted_key() {
    let env = Env::default();
    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);
    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);

    env.mock_all_auths();
    client.initialize(&admin, &oracle);

    // ActiveRound is NOT in the allowlist (it is ephemeral round state).
    let keys: Vec<DataKeyCore> = Vec::from_array(&env, [DataKeyCore::ActiveRound]);

    let result = client.try_batch_touch_ttl(&keys);
    assert!(result.is_err(), "non-allowlisted key should be rejected");
}

#[test]
fn test_batch_touch_ttl_rejects_paused_contract() {
    let env = Env::default();
    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);
    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);

    env.mock_all_auths();
    client.initialize(&admin, &oracle);
    client.pause_contract();

    let keys: Vec<DataKeyCore> = Vec::from_array(&env, [DataKeyCore::Admin]);
    let result = client.try_batch_touch_ttl(&keys);
    assert!(
        result.is_err(),
        "batch_touch_ttl should fail when contract is paused"
    );
}

// ── PendingOutcome (dispute-window settlement) TTL lifecycle ───────────────
//
// While a round sits inside its dispute window, its staged settlement (the
// "pending outcome") is persisted under `DataKeyScoped::PendingOutcome(round_id)`.
// The helpers `write_pending_outcome`, `read_pending_outcome` and
// `remove_pending_outcome` in `storage.rs` own that key's lifecycle. These
// tests pin the documented behaviour: the key is bumped on write and read,
// survives the whole dispute window, and is removed by both terminal actions
// (`void_round` and `finalize_round`).

fn pending_outcome_key(round_id: u64) -> DataKeyScoped {
    DataKeyScoped::PendingOutcome(round_id)
}

fn pending_outcome_exists(env: &Env, contract_id: &Address, round_id: u64) -> bool {
    env.as_contract(contract_id, || {
        env.storage()
            .persistent()
            .has(&pending_outcome_key(round_id))
    })
}

fn pending_outcome_ttl(env: &Env, contract_id: &Address, round_id: u64) -> u32 {
    env.as_contract(contract_id, || {
        env.storage()
            .persistent()
            .get_ttl(&pending_outcome_key(round_id))
    })
}

fn round_key_exists(env: &Env, contract_id: &Address, round_id: u64) -> bool {
    env.as_contract(contract_id, || {
        env.storage()
            .persistent()
            .has(&DataKeyScoped::RoundParticipants(round_id))
    })
}

/// Resolves a two-bettor round with a non-zero dispute window, leaving its
/// pending outcome staged for `void_round` / `finalize_round`.
fn setup_pending_outcome(
    env: &Env,
    dispute_ledgers: u32,
) -> (
    VirtualTokenContractClient<'_>,
    Address,
    Address,
    Address,
    u64,
) {
    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(env, &contract_id);
    let admin = Address::generate(env);
    let oracle = Address::generate(env);
    let alice = Address::generate(env);
    let bob = Address::generate(env);
    env.mock_all_auths();

    client.initialize(&admin, &oracle);
    client.update_oracle_heartbeat(&0u32);
    client.set_dispute_ledgers(&dispute_ledgers);
    client.mint_initial(&alice);
    client.mint_initial(&bob);
    client.create_round(&1_000u128, &None);
    client.place_bet(&alice, &60i128, &BetSide::Up);
    client.place_bet(&bob, &40i128, &BetSide::Down);

    let round = client.get_active_round().unwrap();
    env.ledger()
        .with_mut(|ledger| ledger.sequence_number = round.end_ledger);
    client.resolve_round(&OraclePayload {
        price: 2_000,
        timestamp: env.ledger().timestamp(),
        round_id: round.start_ledger,
        nonce: 1,
        network_id: env.ledger().network_id(),
        contract_addr: contract_id.clone(),
        confidence: None,
        attestation: None,
    });

    (client, contract_id, alice, bob, round.round_id)
}

#[test]
fn test_pending_outcome_ttl_extended_on_write() {
    let env = Env::default();
    let (_client, contract_id, _alice, _bob, round_id) = setup_pending_outcome(&env, 10);

    assert!(
        pending_outcome_exists(&env, &contract_id, round_id),
        "resolve_round must stage a pending outcome during the dispute window"
    );
    assert!(
        pending_outcome_ttl(&env, &contract_id, round_id) >= TTL_BUMP_AMOUNT,
        "write_pending_outcome must bump the pending outcome TTL"
    );
}

#[test]
fn test_pending_outcome_read_preserves_bumped_ttl() {
    let env = Env::default();
    let (_client, contract_id, _alice, _bob, round_id) = setup_pending_outcome(&env, 10);

    env.ledger().with_mut(|ledger| ledger.sequence_number += 1);
    let read = env.as_contract(&contract_id, || {
        storage::read_pending_outcome(&env, round_id)
    });
    assert!(
        read.is_some(),
        "the staged pending outcome must be readable"
    );

    assert!(pending_outcome_exists(&env, &contract_id, round_id));
    let read_ttl = pending_outcome_ttl(&env, &contract_id, round_id);
    assert!(
        read_ttl > TTL_BUMP_THRESHOLD,
        "a read must leave the pending outcome TTL healthy, got {read_ttl}"
    );
    assert!(
        read_ttl >= TTL_BUMP_AMOUNT - 1,
        "a read must not shorten the pending outcome TTL, got {read_ttl}"
    );
}

#[test]
fn test_pending_outcome_ttl_extended_on_read() {
    let env = Env::default();
    let (_client, contract_id, _alice, _bob, round_id) = setup_pending_outcome(&env, 5);

    // Advance until the remaining TTL is below the bump threshold but the
    // entry is still live.
    let decay = TTL_BUMP_AMOUNT - TTL_BUMP_THRESHOLD + 200;
    env.ledger()
        .with_mut(|ledger| ledger.sequence_number += decay);

    let decayed_ttl = pending_outcome_ttl(&env, &contract_id, round_id);
    assert!(
        decayed_ttl < TTL_BUMP_THRESHOLD,
        "expected the pending outcome TTL to decay below the threshold, got {decayed_ttl}"
    );

    let read = env.as_contract(&contract_id, || {
        storage::read_pending_outcome(&env, round_id)
    });
    assert!(
        read.is_some(),
        "the decayed pending outcome must still be readable"
    );

    let refreshed_ttl = pending_outcome_ttl(&env, &contract_id, round_id);
    assert!(
        refreshed_ttl >= TTL_BUMP_AMOUNT,
        "a read must refresh a decayed pending outcome TTL, got {refreshed_ttl}"
    );
}

#[test]
fn test_pending_outcome_persists_through_dispute_window() {
    let env = Env::default();
    let (client, contract_id, _alice, _bob, round_id) = setup_pending_outcome(&env, 20);

    // Half-way through the dispute window the outcome must still be present,
    // with a healthy TTL and the round's participant list intact.
    env.ledger().with_mut(|ledger| ledger.sequence_number += 10);
    assert!(pending_outcome_exists(&env, &contract_id, round_id));
    assert!(pending_outcome_ttl(&env, &contract_id, round_id) > TTL_BUMP_THRESHOLD);
    assert!(
        round_key_exists(&env, &contract_id, round_id),
        "participants must remain claimable during the dispute window"
    );

    // At the deadline the outcome becomes finalizable and is removed.
    env.ledger().with_mut(|ledger| ledger.sequence_number += 10);
    client.finalize_round(&round_id);

    assert!(!pending_outcome_exists(&env, &contract_id, round_id));
}

#[test]
fn test_pending_outcome_removed_after_void() {
    let env = Env::default();
    let (client, contract_id, _alice, _bob, round_id) = setup_pending_outcome(&env, 10);
    assert!(pending_outcome_exists(&env, &contract_id, round_id));

    client.void_round(&round_id);

    assert!(
        !pending_outcome_exists(&env, &contract_id, round_id),
        "void_round must remove the terminal pending outcome"
    );
    assert!(
        !round_key_exists(&env, &contract_id, round_id),
        "void_round must clean up the round's participant list"
    );
}

#[test]
fn test_pending_outcome_removed_after_finalize() {
    let env = Env::default();
    let (client, contract_id, _alice, _bob, round_id) = setup_pending_outcome(&env, 5);
    assert!(pending_outcome_exists(&env, &contract_id, round_id));

    env.ledger().with_mut(|ledger| ledger.sequence_number += 5);
    client.finalize_round(&round_id);

    assert!(
        !pending_outcome_exists(&env, &contract_id, round_id),
        "finalize_round must remove the terminal pending outcome"
    );
    assert!(
        !round_key_exists(&env, &contract_id, round_id),
        "finalize_round must clean up the round's participant list"
    );
}

#[test]
fn test_create_round_uses_static_last_start_ledger_key() {
    let env = Env::default();
    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);
    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);

    env.mock_all_auths();
    client.initialize(&admin, &oracle);

    env.ledger().with_mut(|ledger| {
        ledger.sequence_number = 42;
        ledger.timestamp = 100;
    });
    client.create_round(&1_000u128, &None);

    let last_start = env.as_contract(&contract_id, || {
        env.storage()
            .persistent()
            .get::<_, u32>(&DataKeyScoped::LastRoundStartLedger)
    });
    assert_eq!(last_start, Some(42));

    let ttl = env.as_contract(&contract_id, || {
        env.storage()
            .persistent()
            .get_ttl(&DataKeyScoped::LastRoundStartLedger)
    });
    assert!(ttl >= TTL_BUMP_AMOUNT);

    // A ledger-dependent key cannot be included in a real transaction's
    // footprint reliably, so the legacy marker must stay unused.
    let legacy_written = env.as_contract(&contract_id, || {
        env.storage()
            .persistent()
            .has(&DataKeyScoped::RoundStartLedger(42))
    });
    assert!(
        !legacy_written,
        "legacy RoundStartLedger marker must not be written"
    );

    // Same-ledger replacement is still rejected by the static guard.
    client.cancel_round(&0u32);
    assert_eq!(
        client.try_create_round(&1_000u128, &None),
        Err(Ok(crate::ContractError::RoundStartLedgerReused))
    );

    // Advancing the ledger allows a replacement and refreshes the marker.
    env.ledger().with_mut(|ledger| ledger.sequence_number = 43);
    client.create_round(&1_000u128, &None);
    let refreshed = env.as_contract(&contract_id, || {
        env.storage()
            .persistent()
            .get::<_, u32>(&DataKeyScoped::LastRoundStartLedger)
    });
    assert_eq!(refreshed, Some(43));
}
