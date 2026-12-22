// SPDX-License-Identifier: MIT
//! Tests for configurable betting and execution windows.

use super::config_helpers::apply_windows;
use crate::contract::{VirtualTokenContract, VirtualTokenContractClient};
use crate::errors::ContractError;
use crate::types::{BetSide, OraclePayload, RoundPhase};
use soroban_sdk::{
    testutils::{Address as _, Ledger as _},
    Address, BytesN, Env, IntoVal,
};

const MAX_BET_WINDOW_LEDGERS: u32 = 1_440;
const MAX_RUN_WINDOW_LEDGERS: u32 = 2_880;

/// `sha256(price.to_xdr() || salt.to_xdr())` — the digest the production
/// `reveal_prediction` path recomputes and compares against the commitment
/// stored at commit time (mirrors `commit_reveal_e2e::make_commitment`).
fn make_commitment(env: &Env, price: u128, salt: &BytesN<32>) -> BytesN<32> {
    use soroban_sdk::xdr::ToXdr;
    let mut preimage = soroban_sdk::Bytes::new(env);
    preimage.append(&price.to_xdr(env));
    preimage.append(&salt.clone().to_xdr(env));
    env.crypto().sha256(&preimage).into()
}

/// Non-zero, non-constant salt that satisfies the contract's minimum
/// entropy check (`salt_has_minimum_entropy`).
fn boundary_test_salt(env: &Env) -> BytesN<32> {
    let mut bytes = [0x5Au8; 32];
    bytes[0] = 0xA5;
    BytesN::from_array(env, &bytes)
}

#[test]
fn test_set_windows_admin_only() {
    let env = Env::default();
    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);

    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);

    env.mock_all_auths();

    // Initialize contract
    client.initialize(&admin, &oracle);
    client.update_oracle_heartbeat(&0u32);

    // Admin can set windows
    client.set_windows(&10, &20);

    // Note: Testing non-admin access is complex in Soroban test environment
    // The require_auth() call will fail if the caller doesn't match admin
    // This is tested implicitly through the admin requirement in the function
}

#[test]
fn test_set_windows_fails_without_admin_auth() {
    let env = Env::default();
    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);

    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);

    // Initialize contract with explicit auth instead of mock_all_auths
    env.mock_auths(&[soroban_sdk::testutils::MockAuth {
        address: &admin,
        invoke: &soroban_sdk::testutils::MockAuthInvoke {
            contract: &contract_id,
            fn_name: "initialize",
            args: (&admin, &oracle).into_val(&env),
            sub_invokes: &[],
        },
    }]);
    client.initialize(&admin, &oracle);
    client.update_oracle_heartbeat(&0u32);

    // Attempting to set windows without admin auth
    let result = client.try_set_windows(&10, &20);
    assert!(result.is_err());
}

#[test]
fn test_set_windows_fails_with_wrong_auth() {
    let env = Env::default();
    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);

    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    let malicious_user = Address::generate(&env);

    env.mock_all_auths();
    client.initialize(&admin, &oracle);
    client.update_oracle_heartbeat(&0u32);

    // We only provide auth for malicious_user, but the contract expects admin auth
    env.mock_auths(&[soroban_sdk::testutils::MockAuth {
        address: &malicious_user,
        invoke: &soroban_sdk::testutils::MockAuthInvoke {
            contract: &contract_id,
            fn_name: "set_windows",
            args: (10u32, 20u32).into_val(&env),
            sub_invokes: &[],
        },
    }]);

    let result = client.try_set_windows(&10, &20);
    assert!(result.is_err());
}

#[test]
fn test_set_windows_positive_values() {
    let env = Env::default();
    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);

    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);

    env.mock_all_auths();

    client.initialize(&admin, &oracle);
    client.update_oracle_heartbeat(&0u32);

    // Zero values should fail
    let result = client.try_set_windows(&0, &12);
    assert_eq!(result, Err(Ok(ContractError::InvalidDuration)));

    let result = client.try_set_windows(&6, &0);
    assert_eq!(result, Err(Ok(ContractError::InvalidDuration)));

    // Valid values should succeed
    client.set_windows(&10, &20);
}

#[test]
fn test_set_windows_bet_must_be_less_than_run() {
    let env = Env::default();
    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);

    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);

    env.mock_all_auths();

    client.initialize(&admin, &oracle);
    client.update_oracle_heartbeat(&0u32);

    // bet_ledgers >= run_ledgers should fail
    let result = client.try_set_windows(&12, &12);
    assert_eq!(result, Err(Ok(ContractError::InvalidDuration)));

    let result = client.try_set_windows(&15, &10);
    assert_eq!(result, Err(Ok(ContractError::InvalidDuration)));

    // Valid: bet < run
    client.set_windows(&6, &12);
}

#[test]
fn test_set_windows_respects_max_bounds() {
    let env = Env::default();
    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);

    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);

    env.mock_all_auths();
    client.initialize(&admin, &oracle);
    client.update_oracle_heartbeat(&0u32);

    // Inclusive max bounds are accepted.
    client.set_windows(&MAX_BET_WINDOW_LEDGERS, &MAX_RUN_WINDOW_LEDGERS);

    // Off-by-one on either field is rejected with explicit bound error.
    let result = client.try_set_windows(&(MAX_BET_WINDOW_LEDGERS + 1), &MAX_RUN_WINDOW_LEDGERS);
    assert_eq!(result, Err(Ok(ContractError::WindowOutOfRange)));

    let result = client.try_set_windows(&MAX_BET_WINDOW_LEDGERS, &(MAX_RUN_WINDOW_LEDGERS + 1));
    assert_eq!(result, Err(Ok(ContractError::WindowOutOfRange)));
}

#[test]
fn test_set_windows_does_not_mutate_state_on_validation_failure() {
    let env = Env::default();
    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);

    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);

    env.mock_all_auths();
    client.initialize(&admin, &oracle);
    client.update_oracle_heartbeat(&0u32);
    apply_windows(&env, &client, 20, 40);

    let result = client.try_set_windows(&41, &40);
    assert_eq!(result, Err(Ok(ContractError::InvalidDuration)));

    client.create_round(&1_0000000, &None);
    let round = client.get_active_round().expect("Round should exist");
    assert_eq!(round.bet_end_ledger, 20);
    assert_eq!(round.end_ledger, 40);
}

#[test]
fn test_set_close_buffer_ledgers_rejects_out_of_range() {
    let env = Env::default();
    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);

    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);

    env.mock_all_auths();
    client.initialize(&admin, &oracle);
    client.update_oracle_heartbeat(&0u32);

    let result = client.try_set_close_buffer_ledgers(&(MAX_BET_WINDOW_LEDGERS + 1));
    assert_eq!(result, Err(Ok(ContractError::WindowOutOfRange)));
}

#[test]
fn test_close_buffer_rejects_bets_in_final_window() {
    let env = Env::default();
    env.ledger().with_mut(|li| {
        li.sequence_number = 0;
    });

    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);

    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    let user_a = Address::generate(&env);
    let user_b = Address::generate(&env);

    env.mock_all_auths();

    client.initialize(&admin, &oracle);
    client.update_oracle_heartbeat(&0u32);
    client.mint_initial(&user_a);
    client.mint_initial(&user_b);

    apply_windows(&env, &client, 6, 12);
    client.set_close_buffer_ledgers(&2);
    client.create_round(&1_0000000, &None);

    env.ledger().with_mut(|li| {
        li.sequence_number = 3;
    });
    client.place_bet(&user_a, &50_0000000, &BetSide::Up);

    // Close buffer freezes at ledger 4 (bet_end=6, close_buffer=2)
    env.ledger().with_mut(|li| {
        li.sequence_number = 4;
    });
    let result = client.try_place_bet(&user_b, &50_0000000, &BetSide::Down);
    assert_eq!(result, Err(Ok(ContractError::BettingClosed)));

    // At bet_end_ledger, the error should be RoundEnded
    env.ledger().with_mut(|li| {
        li.sequence_number = 6;
    });
    let result = client.try_place_bet(&user_b, &50_0000000, &BetSide::Down);
    assert_eq!(result, Err(Ok(ContractError::RoundEnded)));
}

#[test]
fn test_close_buffer_distinct_error_boundary() {
    let env = Env::default();
    env.ledger().with_mut(|li| {
        li.sequence_number = 0;
    });

    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);

    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    let user_a = Address::generate(&env);
    let user_b = Address::generate(&env);
    let user_c = Address::generate(&env);

    env.mock_all_auths();

    client.initialize(&admin, &oracle);
    client.mint_initial(&user_a);
    client.mint_initial(&user_b);
    client.mint_initial(&user_c);

    // bet_end=6, close_buffer=3, close_ledger=3
    apply_windows(&env, &client, 6, 12);
    client.set_close_buffer_ledgers(&3);
    client.create_round(&1_0000000, &None);

    // Ledger 2: before close buffer — bets accepted
    env.ledger().with_mut(|li| li.sequence_number = 2);
    client.place_bet(&user_a, &50_0000000, &BetSide::Up);

    // Ledger 3: at close buffer edge — BettingClosed
    env.ledger().with_mut(|li| li.sequence_number = 3);
    let result = client.try_place_bet(&user_b, &50_0000000, &BetSide::Down);
    assert_eq!(result, Err(Ok(ContractError::BettingClosed)));

    // Ledger 5: still in buffer zone — BettingClosed
    env.ledger().with_mut(|li| li.sequence_number = 5);
    let result = client.try_place_bet(&user_b, &50_0000000, &BetSide::Down);
    assert_eq!(result, Err(Ok(ContractError::BettingClosed)));

    // Ledger 6: at bet_end_ledger — RoundEnded
    env.ledger().with_mut(|li| li.sequence_number = 6);
    let result = client.try_place_bet(&user_c, &50_0000000, &BetSide::Down);
    assert_eq!(result, Err(Ok(ContractError::RoundEnded)));
}

#[test]
fn test_close_buffer_precision_prediction_distinct_error() {
    let env = Env::default();
    env.ledger().with_mut(|li| {
        li.sequence_number = 0;
    });

    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);

    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    let user = Address::generate(&env);

    env.mock_all_auths();

    client.initialize(&admin, &oracle);
    client.mint_initial(&user);

    apply_windows(&env, &client, 6, 12);
    client.set_close_buffer_ledgers(&2);
    client.create_round(&1_0000000, &Some(1));

    // Ledger 4: close buffer freezes — BettingClosed for precision
    env.ledger().with_mut(|li| li.sequence_number = 4);
    let result = client.try_place_precision_prediction(&user, &50_0000000, &2297);
    assert_eq!(result, Err(Ok(ContractError::BettingClosed)));

    // Ledger 6: bet window ended — RoundEnded
    env.ledger().with_mut(|li| li.sequence_number = 6);
    let result = client.try_place_precision_prediction(&user, &50_0000000, &2297);
    assert_eq!(result, Err(Ok(ContractError::RoundEnded)));
}

#[test]
fn test_close_buffer_commit_prediction_distinct_error() {
    let env = Env::default();
    env.ledger().with_mut(|li| {
        li.sequence_number = 0;
    });

    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);

    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    let user = Address::generate(&env);

    env.mock_all_auths();

    client.initialize(&admin, &oracle);
    client.mint_initial(&user);

    apply_windows(&env, &client, 6, 12);
    client.set_close_buffer_ledgers(&2);
    client.create_round(&1_0000000, &Some(1));

    let hash = BytesN::from_array(&env, &[7; 32]);

    // Ledger 4: close buffer freezes — BettingClosed for commit
    env.ledger().with_mut(|li| li.sequence_number = 4);
    let result = client.try_commit_prediction(&user, &hash, &50_0000000);
    assert_eq!(result, Err(Ok(ContractError::BettingClosed)));

    // Ledger 6: bet window ended — RoundEnded
    env.ledger().with_mut(|li| li.sequence_number = 6);
    let result = client.try_commit_prediction(&user, &hash, &50_0000000);
    assert_eq!(result, Err(Ok(ContractError::RoundEnded)));
}

#[test]
fn test_create_round_uses_configured_windows() {
    let env = Env::default();
    env.ledger().with_mut(|li| {
        li.sequence_number = 100;
    });

    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);

    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);

    env.mock_all_auths();

    client.initialize(&admin, &oracle);
    client.update_oracle_heartbeat(&0u32);

    // Set custom windows
    apply_windows(&env, &client, 10, 20);

    // Create round
    let start_price: u128 = 1_0000000;
    client.create_round(&start_price, &None);

    let round = client.get_active_round().expect("Round should exist");

    // Verify windows are applied
    assert_eq!(round.start_ledger, 100);
    assert_eq!(round.bet_end_ledger, 110); // 100 + 10
    assert_eq!(round.end_ledger, 120); // 100 + 20
}

#[test]
fn test_create_round_uses_default_windows() {
    let env = Env::default();
    env.ledger().with_mut(|li| {
        li.sequence_number = 50;
    });

    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);

    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);

    env.mock_all_auths();

    client.initialize(&admin, &oracle);
    client.update_oracle_heartbeat(&0u32);

    // Don't set custom windows, use defaults
    let start_price: u128 = 1_0000000;
    client.create_round(&start_price, &None);

    let round = client.get_active_round().expect("Round should exist");

    // Verify default windows (6 and 12) are applied
    assert_eq!(round.start_ledger, 50);
    assert_eq!(round.bet_end_ledger, 56); // 50 + 6
    assert_eq!(round.end_ledger, 62); // 50 + 12
}

#[test]
fn test_betting_closes_at_bet_end_ledger() {
    let env = Env::default();
    env.ledger().with_mut(|li| {
        li.sequence_number = 0;
    });

    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);

    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    let user = Address::generate(&env);

    env.mock_all_auths();

    client.initialize(&admin, &oracle);
    client.update_oracle_heartbeat(&0u32);
    client.mint_initial(&user);

    // Set windows: bet closes at ledger 6, round ends at ledger 12
    apply_windows(&env, &client, 6, 12);

    // Create round
    client.create_round(&1_0000000, &None);

    // Betting should work before bet_end_ledger
    env.ledger().with_mut(|li| {
        li.sequence_number = 5;
    });
    client.place_bet(&user, &100_0000000, &BetSide::Up);

    // Betting should fail at bet_end_ledger
    env.ledger().with_mut(|li| {
        li.sequence_number = 6;
    });
    let result = client.try_place_bet(&user, &50_0000000, &BetSide::Down);
    assert_eq!(result, Err(Ok(ContractError::RoundEnded)));

    // Betting should fail after bet_end_ledger
    env.ledger().with_mut(|li| {
        li.sequence_number = 10;
    });
    let result = client.try_place_bet(&user, &50_0000000, &BetSide::Down);
    assert_eq!(result, Err(Ok(ContractError::RoundEnded)));
}

#[test]
fn test_resolution_only_allowed_after_run_ledgers() {
    let env = Env::default();
    env.ledger().with_mut(|li| {
        li.sequence_number = 0;
    });

    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);

    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    let user = Address::generate(&env);

    env.mock_all_auths();

    client.initialize(&admin, &oracle);
    client.update_oracle_heartbeat(&0u32);
    client.mint_initial(&user);

    // Set windows: bet closes at ledger 6, round ends at ledger 12
    apply_windows(&env, &client, 6, 12);

    // Create round
    client.create_round(&1_0000000, &None);

    // User places bet
    client.place_bet(&user, &100_0000000, &BetSide::Up);

    // Advance past bet window but before run window
    env.ledger().with_mut(|li| {
        li.sequence_number = 10;
    });

    // Resolution should fail before end_ledger
    let result = client.try_resolve_round(&OraclePayload {
        price: 1_5000000,
        timestamp: env.ledger().timestamp(),
        round_id: 0,
        nonce: 1u64,
        network_id: env.ledger().network_id(),
        contract_addr: contract_id.clone(),
        confidence: None,
        attestation: None,
    });
    assert_eq!(result, Err(Ok(ContractError::RoundNotEnded)));

    // Advance to end_ledger
    env.ledger().with_mut(|li| {
        li.sequence_number = 12;
    });

    // Resolution should succeed
    client.resolve_round(&OraclePayload {
        price: 1_5000000,
        timestamp: env.ledger().timestamp(),
        round_id: 0,
        nonce: 1u64,
        network_id: env.ledger().network_id(),
        contract_addr: contract_id.clone(),
        confidence: None,
        attestation: None,
    });

    // Round should be cleared
    assert_eq!(client.get_active_round(), None);
}

#[test]
fn test_precision_prediction_respects_bet_window() {
    let env = Env::default();
    env.ledger().with_mut(|li| {
        li.sequence_number = 0;
    });

    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);

    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    let user = Address::generate(&env);

    env.mock_all_auths();

    client.initialize(&admin, &oracle);
    client.update_oracle_heartbeat(&0u32);
    client.mint_initial(&user);

    // Set windows
    apply_windows(&env, &client, 6, 12);

    // Create round in Precision mode
    client.create_round(&1_0000000, &Some(1));

    // Prediction should work before bet_end_ledger
    env.ledger().with_mut(|li| {
        li.sequence_number = 5;
    });
    client.place_precision_prediction(&user, &100_0000000, &2297);

    // Prediction should fail at bet_end_ledger
    env.ledger().with_mut(|li| {
        li.sequence_number = 6;
    });
    let result = client.try_place_precision_prediction(&user, &50_0000000, &2300);
    assert_eq!(result, Err(Ok(ContractError::RoundEnded)));
}

#[test]
fn test_place_precision_prediction_fails_without_user_auth() {
    let env = Env::default();
    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);

    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    let user = Address::generate(&env);

    // Setup with explicit auth
    env.mock_auths(&[soroban_sdk::testutils::MockAuth {
        address: &admin,
        invoke: &soroban_sdk::testutils::MockAuthInvoke {
            contract: &contract_id,
            fn_name: "initialize",
            args: (&admin, &oracle).into_val(&env),
            sub_invokes: &[],
        },
    }]);
    client.initialize(&admin, &oracle);
    client.update_oracle_heartbeat(&0u32);

    env.mock_auths(&[soroban_sdk::testutils::MockAuth {
        address: &user,
        invoke: &soroban_sdk::testutils::MockAuthInvoke {
            contract: &contract_id,
            fn_name: "mint_initial",
            args: (&user,).into_val(&env),
            sub_invokes: &[],
        },
    }]);
    client.mint_initial(&user);

    env.mock_auths(&[soroban_sdk::testutils::MockAuth {
        address: &admin,
        invoke: &soroban_sdk::testutils::MockAuthInvoke {
            contract: &contract_id,
            fn_name: "create_round",
            args: (1_0000000u128, Some(1u32)).into_val(&env),
            sub_invokes: &[],
        },
    }]);
    client.create_round(&1_0000000, &Some(1));

    // Attempt to place precision prediction without user auth
    let result = client.try_place_precision_prediction(&user, &100_0000000, &2297);
    assert!(result.is_err());
}

// ─── Issue #119: start-price bounds ─────────────────────────────────────────

#[test]
fn test_create_round_rejects_zero_start_price() {
    let env = Env::default();
    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);

    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    env.mock_all_auths();
    client.initialize(&admin, &oracle);
    client.update_oracle_heartbeat(&0u32);

    let result = client.try_create_round(&0u128, &None);
    assert_eq!(result, Err(Ok(ContractError::InvalidStartPrice)));
}

#[test]
fn test_create_round_rejects_price_above_max() {
    let env = Env::default();
    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);

    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    env.mock_all_auths();
    client.initialize(&admin, &oracle);
    client.update_oracle_heartbeat(&0u32);

    // MAX_START_PRICE = 1_000_000_000_000_000_000; one above must fail
    let result = client.try_create_round(&1_000_000_000_000_000_001u128, &None);
    assert_eq!(result, Err(Ok(ContractError::InvalidStartPrice)));
}

#[test]
fn test_create_round_accepts_boundary_prices() {
    let env = Env::default();
    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);

    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    env.mock_all_auths();
    client.initialize(&admin, &oracle);
    client.update_oracle_heartbeat(&0u32);

    // Minimum allowed price (1)
    client.create_round(&1u128, &None);
    assert!(client.get_active_round().is_some());

    // Cancel to allow a second round
    client.cancel_round(&0u32);

    // A ledger sequence backs at most one round (oracle payloads bind to
    // `Round.start_ledger`), so advance before creating the replacement.
    env.ledger().with_mut(|li| {
        li.sequence_number += 1;
    });

    // Maximum allowed price
    client.create_round(&1_000_000_000_000_000_000u128, &None);
    assert!(client.get_active_round().is_some());
}

#[test]
fn test_get_round_phase_no_active_round() {
    let env = Env::default();
    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);

    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    env.mock_all_auths();
    client.initialize(&admin, &oracle);
    client.update_oracle_heartbeat(&0u32);

    let result = client.try_get_round_phase();
    assert_eq!(result, Err(Ok(ContractError::NoActiveRound)));
}

#[test]
fn test_get_round_phase_boundary_ledgers() {
    let env = Env::default();
    env.ledger().with_mut(|li| {
        li.sequence_number = 100;
    });

    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);

    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    env.mock_all_auths();
    client.initialize(&admin, &oracle);
    client.update_oracle_heartbeat(&0u32);

    apply_windows(&env, &client, 10, 20);
    client.create_round(&1_0000000u128, &None);

    // start=100, bet_end=110, end=120
    env.ledger().with_mut(|li| li.sequence_number = 109);
    assert_eq!(client.get_round_phase(), RoundPhase::Betting);

    env.ledger().with_mut(|li| li.sequence_number = 110);
    assert_eq!(client.get_round_phase(), RoundPhase::Running);

    env.ledger().with_mut(|li| li.sequence_number = 119);
    assert_eq!(client.get_round_phase(), RoundPhase::Running);

    env.ledger().with_mut(|li| li.sequence_number = 120);
    assert_eq!(client.get_round_phase(), RoundPhase::Resolvable);
}

#[test]
fn test_get_round_phase_default_windows() {
    let env = Env::default();
    env.ledger().with_mut(|li| {
        li.sequence_number = 50;
    });

    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);

    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    env.mock_all_auths();
    client.initialize(&admin, &oracle);
    client.update_oracle_heartbeat(&0u32);
    client.create_round(&1_0000000u128, &None);

    // default: bet_end=56, end=62
    env.ledger().with_mut(|li| li.sequence_number = 55);
    assert_eq!(client.get_round_phase(), RoundPhase::Betting);

    env.ledger().with_mut(|li| li.sequence_number = 56);
    assert_eq!(client.get_round_phase(), RoundPhase::Running);

    env.ledger().with_mut(|li| li.sequence_number = 62);
    assert_eq!(client.get_round_phase(), RoundPhase::Resolvable);
}

// ─── Issue #668: bet-window boundary ledgers (off-by-one) ───────────────────

/// `commit_prediction` must be accepted at `bet_end_ledger - 1` (the last
/// betting ledger) and rejected with `RoundEnded` exactly at
/// `bet_end_ledger`, without mutating the rejected caller's balance.
#[test]
fn test_commit_prediction_boundary_at_bet_end_minus_one_and_bet_end() {
    let env = Env::default();
    env.ledger().with_mut(|li| {
        li.sequence_number = 0;
    });

    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);

    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    let user_a = Address::generate(&env);
    let user_b = Address::generate(&env);

    env.mock_all_auths();

    client.initialize(&admin, &oracle);
    client.update_oracle_heartbeat(&0u32);
    client.mint_initial(&user_a);
    client.mint_initial(&user_b);

    // start_ledger = 0 ⇒ bet_end_ledger = 6, end_ledger = 12
    apply_windows(&env, &client, 6, 12);
    client.create_round(&1_0000000, &Some(1));

    let hash_a = BytesN::from_array(&env, &[7u8; 32]);
    let hash_b = BytesN::from_array(&env, &[8u8; 32]);

    // bet_end_ledger - 1 = 5: last ledger of the bet window — accepted.
    env.ledger().with_mut(|li| li.sequence_number = 5);
    client.commit_prediction(&user_a, &hash_a, &50_0000000);
    assert_eq!(client.balance(&user_a), 1000_0000000 - 50_0000000);

    // bet_end_ledger = 6: the reveal window opens and the commit window
    // closes on the same ledger — off-by-one must reject here.
    env.ledger().with_mut(|li| li.sequence_number = 6);
    let result = client.try_commit_prediction(&user_b, &hash_b, &50_0000000);
    assert_eq!(result, Err(Ok(ContractError::RoundEnded)));
    assert_eq!(
        client.balance(&user_b),
        1000_0000000,
        "rejected commit must not move balance"
    );
}

/// The reveal window opens exactly at `bet_end_ledger` (Issue #668): a
/// reveal at `bet_end_ledger - 1` fails with `InvalidRevealWindow` and
/// writes no prediction; the identical reveal succeeds at
/// `bet_end_ledger` itself.
#[test]
fn test_reveal_window_opens_exactly_at_bet_end_ledger() {
    let env = Env::default();
    env.ledger().with_mut(|li| {
        li.sequence_number = 0;
    });

    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);

    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    let user = Address::generate(&env);

    env.mock_all_auths();

    client.initialize(&admin, &oracle);
    client.update_oracle_heartbeat(&0u32);
    client.mint_initial(&user);

    // start_ledger = 0 ⇒ bet_end_ledger = 6, end_ledger = 12
    apply_windows(&env, &client, 6, 12);
    client.create_round(&1_0000000, &Some(1));

    let price = 2297u128;
    let salt = boundary_test_salt(&env);
    let hash = make_commitment(&env, price, &salt);
    client.commit_prediction(&user, &hash, &50_0000000);
    assert_eq!(client.balance(&user), 1000_0000000 - 50_0000000);

    // bet_end_ledger - 1 = 5: still the betting window — reveal rejected,
    // no prediction written, commitment left intact.
    env.ledger().with_mut(|li| li.sequence_number = 5);
    let result = client.try_reveal_prediction(&user, &price, &salt);
    assert_eq!(result, Err(Ok(ContractError::InvalidRevealWindow)));
    assert!(client.get_user_precision_prediction(&user).is_none());

    // bet_end_ledger = 6: reveal window opens — the same reveal succeeds.
    env.ledger().with_mut(|li| li.sequence_number = 6);
    client.reveal_prediction(&user, &price, &salt);
    let prediction = client.get_user_precision_prediction(&user).unwrap();
    assert_eq!(prediction.predicted_price, price);
    assert_eq!(prediction.amount, 50_0000000);
}

// ─── Close-buffer soft-close vs reveal_prediction window boundaries ──────────

/// Expected outcome for bet/commit entrypoints (`place_bet`,
/// `place_precision_prediction`, `commit_prediction`) at a given ledger.
fn expected_bet_outcome(
    bet_end: u32,
    close_buffer: u32,
    ledger: u32,
) -> Result<(), ContractError> {
    let close_ledger = bet_end.saturating_sub(close_buffer);
    if ledger >= bet_end {
        Err(ContractError::RoundEnded)
    } else if close_buffer > 0 && ledger >= close_ledger {
        Err(ContractError::BettingClosed)
    } else {
        Ok(())
    }
}

/// Expected outcome for `reveal_prediction` at a given ledger.
/// Soft-close (`bet_end - close_buffer <= ledger < bet_end`) MUST NOT open
/// reveals early: only `bet_end <= ledger < end_ledger` is accepted.
fn expected_reveal_outcome(bet_end: u32, end_ledger: u32, ledger: u32) -> Result<(), ContractError> {
    if ledger < bet_end || ledger >= end_ledger {
        Err(ContractError::InvalidRevealWindow)
    } else {
        Ok(())
    }
}

/// Verifies `place_bet` (UpDown), `place_precision_prediction`,
/// `commit_prediction`, and `reveal_prediction` at `ledger` for a round with
/// `(start_ledger, bet_window, run_window, close_buffer)`.
/// Asserts exact error codes and zero pool/storage mutation on every reject.
fn assert_window_boundaries_for_case(
    start_ledger: u32,
    bet_window: u32,
    run_window: u32,
    close_buffer: u32,
    ledger: u32,
) {
    use super::ledger_snapshot::assert_ledger_unchanged;

    let bet_end = start_ledger + bet_window;
    let end_ledger = start_ledger + run_window;

    // 1. UpDown mode: place_bet
    {
        let env = Env::default();
        env.mock_all_auths();
        env.ledger().with_mut(|li| li.sequence_number = start_ledger);

        let contract_id = env.register(VirtualTokenContract, ());
        let client = VirtualTokenContractClient::new(&env, &contract_id);
        let admin = Address::generate(&env);
        let oracle = Address::generate(&env);
        let user = Address::generate(&env);

        client.initialize(&admin, &oracle);
        client.update_oracle_heartbeat(&0u32);
        client.mint_initial(&user);
        apply_windows(&env, &client, bet_window, run_window);
        client.set_close_buffer_ledgers(&close_buffer);
        client.create_round(&1_0000000, &None);

        let round_before = client.get_active_round().unwrap();
        let balance_before = client.balance(&user);

        env.ledger().with_mut(|li| li.sequence_number = ledger);
        match expected_bet_outcome(bet_end, close_buffer, ledger) {
            Ok(()) => {
                client.place_bet(&user, &50_0000000, &BetSide::Up);
                let round_after = client.get_active_round().unwrap();
                assert_eq!(round_after.pool_up, 50_0000000);
                assert_eq!(round_after.pool_down, 0);
            }
            Err(expected_err) => {
                let res = assert_ledger_unchanged(&env, "place_bet reject", || {
                    client.try_place_bet(&user, &50_0000000, &BetSide::Up)
                });
                assert_eq!(
                    res,
                    Err(Ok(expected_err)),
                    "place_bet(start={start_ledger}, bet={bet_window}, buf={close_buffer}, ledger={ledger})"
                );
                let round_after = client.get_active_round().unwrap();
                assert_eq!(round_after, round_before, "pools must not mutate on reject");
                assert_eq!(client.balance(&user), balance_before);
            }
        }
    }

    // 2. Precision mode: place_precision_prediction, commit_prediction, reveal_prediction
    {
        let env = Env::default();
        env.mock_all_auths();
        env.ledger().with_mut(|li| li.sequence_number = start_ledger);

        let contract_id = env.register(VirtualTokenContract, ());
        let client = VirtualTokenContractClient::new(&env, &contract_id);
        let admin = Address::generate(&env);
        let oracle = Address::generate(&env);
        let direct_user = Address::generate(&env);
        let commit_user = Address::generate(&env);
        let reveal_user = Address::generate(&env);

        client.initialize(&admin, &oracle);
        client.update_oracle_heartbeat(&0u32);
        client.mint_initial(&direct_user);
        client.mint_initial(&commit_user);
        client.mint_initial(&reveal_user);
        apply_windows(&env, &client, bet_window, run_window);
        // Create round with close_buffer = 0 first only if close_buffer >= bet_window,
        // so `reveal_user` can legitimately commit at `start_ledger` before we apply
        // `close_buffer` to test the soft-close vs reveal boundary.
        client.create_round(&1_0000000, &Some(1));

        let price = 2297u128;
        let salt = boundary_test_salt(&env);
        let reveal_hash = make_commitment(&env, price, &salt);
        client.commit_prediction(&reveal_user, &reveal_hash, &50_0000000);

        // Now apply the target close_buffer for the boundary checks.
        client.set_close_buffer_ledgers(&close_buffer);

        env.ledger().with_mut(|li| li.sequence_number = ledger);

        // 2a. place_precision_prediction
        let round_before = client.get_active_round().unwrap();
        let direct_bal_before = client.balance(&direct_user);
        match expected_bet_outcome(bet_end, close_buffer, ledger) {
            Ok(()) => {
                client.place_precision_prediction(&direct_user, &50_0000000, &price);
                assert!(client.get_user_precision_prediction(&direct_user).is_some());
            }
            Err(expected_err) => {
                let res = assert_ledger_unchanged(&env, "place_precision_prediction reject", || {
                    client.try_place_precision_prediction(&direct_user, &50_0000000, &price)
                });
                assert_eq!(
                    res,
                    Err(Ok(expected_err)),
                    "place_precision_prediction(start={start_ledger}, bet={bet_window}, buf={close_buffer}, ledger={ledger})"
                );
                assert_eq!(client.get_active_round().unwrap(), round_before);
                assert_eq!(client.balance(&direct_user), direct_bal_before);
            }
        }

        // 2b. commit_prediction
        let round_before = client.get_active_round().unwrap();
        let commit_bal_before = client.balance(&commit_user);
        let commit_hash = BytesN::from_array(&env, &[9u8; 32]);
        match expected_bet_outcome(bet_end, close_buffer, ledger) {
            Ok(()) => {
                client.commit_prediction(&commit_user, &commit_hash, &50_0000000);
                assert_eq!(client.balance(&commit_user), commit_bal_before - 50_0000000);
            }
            Err(expected_err) => {
                let res = assert_ledger_unchanged(&env, "commit_prediction reject", || {
                    client.try_commit_prediction(&commit_user, &commit_hash, &50_0000000)
                });
                assert_eq!(
                    res,
                    Err(Ok(expected_err)),
                    "commit_prediction(start={start_ledger}, bet={bet_window}, buf={close_buffer}, ledger={ledger})"
                );
                assert_eq!(client.get_active_round().unwrap(), round_before);
                assert_eq!(client.balance(&commit_user), commit_bal_before);
            }
        }

        // 2c. reveal_prediction
        let round_before = client.get_active_round().unwrap();
        let reveal_bal_before = client.balance(&reveal_user);
        match expected_reveal_outcome(bet_end, end_ledger, ledger) {
            Ok(()) => {
                client.reveal_prediction(&reveal_user, &price, &salt);
                let pred = client
                    .get_user_precision_prediction(&reveal_user)
                    .expect("valid reveal must store prediction");
                assert_eq!(pred.predicted_price, price);
                assert_eq!(pred.amount, 50_0000000);
            }
            Err(expected_err) => {
                let res = assert_ledger_unchanged(&env, "reveal_prediction reject", || {
                    client.try_reveal_prediction(&reveal_user, &price, &salt)
                });
                assert_eq!(
                    res,
                    Err(Ok(expected_err)),
                    "reveal_prediction(start={start_ledger}, bet={bet_window}, run={run_window}, buf={close_buffer}, ledger={ledger})"
                );
                assert_eq!(client.get_active_round().unwrap(), round_before);
                assert_eq!(client.balance(&reveal_user), reveal_bal_before);
                assert!(client.get_user_precision_prediction(&reveal_user).is_none());
            }
        }
    }
}

/// Table-driven boundary matrix over `(start_ledger, bet_window, run_window, close_buffer)`:
/// tests every inclusive/exclusive transition point (`start`, `close_ledger - 1`,
/// `close_ledger`, `bet_end - 1`, `bet_end`, `end - 1`, `end`, `end + 1`).
#[test]
fn test_window_boundaries_close_buffer_and_reveal_table() {
    let configs: &[(u32, u32, u32, u32)] = &[
        // (start_ledger, bet_window, run_window, close_buffer)
        (0, 6, 12, 0),    // no soft-close
        (0, 6, 12, 1),    // 1-ledger soft-close
        (0, 6, 12, 3),    // half-window soft-close
        (0, 6, 12, 5),    // only ledger 0 open
        (0, 6, 12, 6),    // close_buffer == bet_window (entire bet window soft-closed)
        (10, 8, 16, 2),   // non-zero start_ledger
        (50, 10, 20, 12), // close_buffer > bet_window (saturating_sub)
    ];

    for &(start, bet_w, run_w, buf) in configs {
        let bet_end = start + bet_w;
        let end = start + run_w;
        let close_ledger = bet_end.saturating_sub(buf);

        let mut candidate_ledgers = [
            start,
            close_ledger.saturating_sub(1).max(start),
            close_ledger.max(start),
            bet_end.saturating_sub(1).max(start),
            bet_end,
            end.saturating_sub(1),
            end,
            end + 1,
        ];
        candidate_ledgers.sort_unstable();

        let mut prev = None;
        for ledger in candidate_ledgers {
            if prev == Some(ledger) {
                continue;
            }
            prev = Some(ledger);
            assert_window_boundaries_for_case(start, bet_w, run_w, buf, ledger);
        }
    }
}

mod proptest_windows {
    extern crate std;

    use super::assert_window_boundaries_for_case;
    use proptest::prelude::*;

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(32))]

        /// Property test over `(start_ledger, bet_window, extra_run, close_buffer, ledger_offset)`:
        /// verifies `BettingClosed` vs `RoundEnded` vs `InvalidRevealWindow` vs `Ok`
        /// and zero storage/pool mutation on every rejected call.
        #[test]
        fn proptest_window_boundaries_close_buffer_and_reveal(
            start_ledger in 0u32..500,
            bet_window in 2u32..40,
            extra_run in 1u32..40,
            close_buffer in 0u32..45,
            ledger_offset in 0u32..90,
        ) {
            let run_window = bet_window + extra_run;
            let ledger = start_ledger + ledger_offset;
            assert_window_boundaries_for_case(
                start_ledger,
                bet_window,
                run_window,
                close_buffer,
                ledger,
            );
        }
    }
}
