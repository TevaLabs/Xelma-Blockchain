// SPDX-License-Identifier: MIT
//! Tests for round mode flag and separate prediction storage.

use super::config_helpers::{apply_max_stake, apply_max_user_exposure, apply_windows};
use crate::contract::{VirtualTokenContract, VirtualTokenContractClient};
use crate::errors::ContractError;
use crate::types::{
    BetSide, DataKeyCore, DataKeyScoped, OraclePayload, PrecisionCommitment, PrecisionPrediction,
    RoundMode, UserPosition,
};
use soroban_sdk::{
    symbol_short,
    testutils::{Address as _, Events, Ledger as _},
    Address, BytesN, Env, TryIntoVal, Vec,
};

/// Salt satisfying on-chain minimum entropy (non-zero, non-constant).
fn test_salt(env: &Env, seed: u8) -> BytesN<32> {
    let mut bytes = [0u8; 32];
    let mut i = 0;
    while i < 32 {
        bytes[i] = seed.wrapping_add(i as u8).wrapping_mul(17).wrapping_add(3);
        i += 1;
    }
    bytes[0] = seed | 0x80;
    bytes[31] = seed ^ 0x5A;
    BytesN::from_array(env, &bytes)
}

#[test]
fn test_create_round_default_mode() {
    let env = Env::default();
    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);

    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);

    env.mock_all_auths();

    client.initialize(&admin, &oracle);
    client.update_oracle_heartbeat(&0u32);

    // Create round without specifying mode (should default to UpDown)
    client.create_round(&1_0000000, &None);

    let round = client.get_active_round().unwrap();
    assert_eq!(round.mode, RoundMode::UpDown);
}

#[test]
fn test_create_round_updown_mode_explicit() {
    let env = Env::default();
    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);

    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);

    env.mock_all_auths();

    client.initialize(&admin, &oracle);
    client.update_oracle_heartbeat(&0u32);

    // Create round with explicit Up/Down mode (0)
    client.create_round(&1_0000000, &Some(0));

    let round = client.get_active_round().unwrap();
    assert_eq!(round.mode, RoundMode::UpDown);
}

#[test]
fn test_create_round_precision_mode() {
    let env = Env::default();
    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);

    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);

    env.mock_all_auths();

    client.initialize(&admin, &oracle);
    client.update_oracle_heartbeat(&0u32);

    // Create round with Precision mode (1)
    client.create_round(&1_0000000, &Some(1));

    let round = client.get_active_round().unwrap();
    assert_eq!(round.mode, RoundMode::Precision);
}

#[test]
fn test_create_round_invalid_mode() {
    let env = Env::default();
    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);

    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);

    env.mock_all_auths();

    client.initialize(&admin, &oracle);
    client.update_oracle_heartbeat(&0u32);

    // Try to create round with invalid mode (2)
    let result = client.try_create_round(&1_0000000, &Some(2));
    assert_eq!(result, Err(Ok(ContractError::InvalidMode)));
}

#[test]
fn test_place_bet_on_updown_mode() {
    let env = Env::default();
    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);

    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    let user = Address::generate(&env);

    env.mock_all_auths();

    client.initialize(&admin, &oracle);
    client.update_oracle_heartbeat(&0u32);
    client.mint_initial(&user);

    // Create Up/Down round
    client.create_round(&1_0000000, &Some(0));

    // Place bet should work
    client.place_bet(&user, &100_0000000, &BetSide::Up);

    let position = client.get_user_position(&user).unwrap();
    assert_eq!(position.amount, 100_0000000);
    assert_eq!(position.side, BetSide::Up);
}

#[test]
fn test_place_bet_on_precision_mode_fails() {
    let env = Env::default();
    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);

    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    let user = Address::generate(&env);

    env.mock_all_auths();

    client.initialize(&admin, &oracle);
    client.update_oracle_heartbeat(&0u32);
    client.mint_initial(&user);

    // Create Precision round
    client.create_round(&1_0000000, &Some(1));

    // A valid Precision prediction first: precision stakes never touch the
    // Up/Down pools, so the round's pools stay at zero.
    client.place_precision_prediction(&user, &100_0000000, &2297);
    let round = client.get_active_round().expect("round must be active");
    assert_eq!(round.pool_up, 0);
    assert_eq!(round.pool_down, 0);

    let balance_before = client.balance(&user);
    assert_eq!(balance_before, 900_0000000);

    // place_bet should fail on Precision mode
    let result = client.try_place_bet(&user, &100_0000000, &BetSide::Up);
    assert_eq!(result, Err(Ok(ContractError::WrongModeForPrediction)));

    // The mode guard fires before any write: pools, balance, and the
    // Up/Down position store are all untouched (Issue #662).
    let round = client.get_active_round().expect("round must be active");
    assert_eq!(
        round.pool_up, 0,
        "pool_up must be unchanged after rejection"
    );
    assert_eq!(
        round.pool_down, 0,
        "pool_down must be unchanged after rejection"
    );
    assert!(
        client.get_user_position(&user).is_none(),
        "no Up/Down position may be written on a wrong-mode bet"
    );
    assert_eq!(
        client.balance(&user),
        balance_before,
        "rejected wrong-mode bet must not move balance"
    );
}

#[test]
fn test_place_precision_prediction_on_precision_mode() {
    let env = Env::default();
    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);

    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    let user = Address::generate(&env);

    env.mock_all_auths();

    client.initialize(&admin, &oracle);
    client.update_oracle_heartbeat(&0u32);
    client.mint_initial(&user);

    // Create Precision round
    client.create_round(&1_0000000, &Some(1));

    // Place precision prediction (predicted price: 0.2297 scaled to 4 decimals = 2297)
    client.place_precision_prediction(&user, &100_0000000, &2297);

    // Verify the prediction was stored
    let prediction = client.get_user_precision_prediction(&user).unwrap();
    assert_eq!(prediction.amount, 100_0000000);
    assert_eq!(prediction.predicted_price, 2297);

    // Verify balance was deducted
    assert_eq!(client.balance(&user), 900_0000000);
}

#[test]
fn test_place_precision_prediction_on_updown_mode_fails() {
    let env = Env::default();
    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);

    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    let user = Address::generate(&env);

    env.mock_all_auths();

    client.initialize(&admin, &oracle);
    client.update_oracle_heartbeat(&0u32);
    client.mint_initial(&user);

    // Create Up/Down round
    client.create_round(&1_0000000, &Some(0));

    // place_precision_prediction should fail on Up/Down mode
    let result = client.try_place_precision_prediction(&user, &100_0000000, &2297);
    assert_eq!(result, Err(Ok(ContractError::WrongModeForPrediction)));
}

#[test]
fn test_precision_prediction_already_bet() {
    let env = Env::default();
    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);

    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    let user = Address::generate(&env);

    env.mock_all_auths();

    client.initialize(&admin, &oracle);
    client.update_oracle_heartbeat(&0u32);
    client.mint_initial(&user);

    // Create Precision round
    client.create_round(&1_0000000, &Some(1));

    // First prediction succeeds
    client.place_precision_prediction(&user, &100_0000000, &2297);

    // Second prediction should fail
    let result = client.try_place_precision_prediction(&user, &50_0000000, &2500);
    assert_eq!(result, Err(Ok(ContractError::AlreadyBet)));
}

#[test]
fn test_get_precision_predictions() {
    let env = Env::default();
    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);

    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    let alice = Address::generate(&env);
    let bob = Address::generate(&env);

    env.mock_all_auths();

    client.initialize(&admin, &oracle);
    client.update_oracle_heartbeat(&0u32);
    client.mint_initial(&alice);
    client.mint_initial(&bob);

    // Create Precision round
    client.create_round(&1_0000000, &Some(1));

    // Multiple users place predictions
    client.place_precision_prediction(&alice, &100_0000000, &2297);
    client.place_precision_prediction(&bob, &150_0000000, &2500);

    // Get all predictions
    let predictions = client.get_precision_predictions();
    assert_eq!(predictions.len(), 2);

    // Verify both predictions exist regardless of order
    let mut found_alice = false;
    let mut found_bob = false;

    for pred in predictions.iter() {
        if pred.user == alice {
            assert_eq!(pred.amount, 100_0000000);
            assert_eq!(pred.predicted_price, 2297);
            found_alice = true;
        } else if pred.user == bob {
            assert_eq!(pred.amount, 150_0000000);
            assert_eq!(pred.predicted_price, 2500);
            found_bob = true;
        }
    }

    assert!(found_alice, "Alice's prediction not found");
    assert!(found_bob, "Bob's prediction not found");
}

#[test]
fn test_get_updown_positions() {
    let env = Env::default();
    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);

    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    let alice = Address::generate(&env);
    let bob = Address::generate(&env);

    env.mock_all_auths();

    client.initialize(&admin, &oracle);
    client.update_oracle_heartbeat(&0u32);
    client.mint_initial(&alice);
    client.mint_initial(&bob);

    // Create Up/Down round
    client.create_round(&1_0000000, &Some(0));

    // Multiple users place bets
    client.place_bet(&alice, &100_0000000, &BetSide::Up);
    client.place_bet(&bob, &150_0000000, &BetSide::Down);

    // Get all positions
    let positions = client.get_updown_positions();
    assert_eq!(positions.len(), 2);

    // Verify alice's position
    let alice_pos = positions.get(alice.clone()).unwrap();
    assert_eq!(alice_pos.amount, 100_0000000);
    assert_eq!(alice_pos.side, BetSide::Up);

    // Verify bob's position
    let bob_pos = positions.get(bob.clone()).unwrap();
    assert_eq!(bob_pos.amount, 150_0000000);
    assert_eq!(bob_pos.side, BetSide::Down);
}

#[test]
fn test_precision_insufficient_balance() {
    let env = Env::default();
    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);

    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    let user = Address::generate(&env);

    env.mock_all_auths();

    client.initialize(&admin, &oracle);
    client.update_oracle_heartbeat(&0u32);
    client.mint_initial(&user); // Has 1000 vXLM

    // Create Precision round
    client.create_round(&1_0000000, &Some(1));

    // Try to bet more than balance
    let result = client.try_place_precision_prediction(&user, &2000_0000000, &2297);
    assert_eq!(result, Err(Ok(ContractError::InsufficientBalance)));
}

#[test]
fn test_precision_round_ended() {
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

    // Create Precision round (default bet window is 6 ledgers)
    client.create_round(&1_0000000, &Some(1));

    // Advance ledger past bet window (bet closes at ledger 6)
    env.ledger().with_mut(|li| {
        li.sequence_number = 6;
    });

    // Try to place prediction after bet window closed
    let result = client.try_place_precision_prediction(&user, &100_0000000, &2297);
    assert_eq!(result, Err(Ok(ContractError::RoundEnded)));
}

#[test]
fn test_precision_invalid_amount() {
    let env = Env::default();
    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);

    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    let user = Address::generate(&env);

    env.mock_all_auths();

    client.initialize(&admin, &oracle);
    client.update_oracle_heartbeat(&0u32);
    client.mint_initial(&user);

    // Create Precision round
    client.create_round(&1_0000000, &Some(1));

    // Try to bet 0 amount
    let result = client.try_place_precision_prediction(&user, &0, &2297);
    assert_eq!(result, Err(Ok(ContractError::InvalidBetAmount)));

    // Try to bet negative amount
    let result = client.try_place_precision_prediction(&user, &-100, &2297);
    assert_eq!(result, Err(Ok(ContractError::InvalidBetAmount)));
}

#[test]
fn test_predict_price_alias() {
    let env = Env::default();
    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);

    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    let user = Address::generate(&env);

    env.mock_all_auths();

    client.initialize(&admin, &oracle);
    client.update_oracle_heartbeat(&0u32);
    client.mint_initial(&user);

    // Create Precision round
    client.create_round(&1_0000000, &Some(1));

    // Use predict_price function (alias with different parameter order)
    client.predict_price(&user, &2297, &100_0000000);

    // Verify the prediction was stored
    let prediction = client.get_user_precision_prediction(&user).unwrap();
    assert_eq!(prediction.amount, 100_0000000);
    assert_eq!(prediction.predicted_price, 2297);

    // Verify balance was deducted
    assert_eq!(client.balance(&user), 900_0000000);
}

#[test]
fn test_predict_price_valid_scales() {
    let env = Env::default();
    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);

    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);

    env.mock_all_auths();

    client.initialize(&admin, &oracle);
    client.update_oracle_heartbeat(&0u32);

    // Test various valid price scales (4 decimal places)
    let test_cases = [
        1u128,        // 0.0001 XLM
        2297u128,     // 0.2297 XLM
        10000u128,    // 1.0000 XLM
        50000u128,    // 5.0000 XLM
        99999999u128, // 9999.9999 XLM (max valid)
    ];

    for price in test_cases.iter() {
        let user = Address::generate(&env);
        client.mint_initial(&user);

        // If a previous round is still active, resolve it before creating a new one
        if let Some(round) = client.get_active_round() {
            env.ledger().with_mut(|li| {
                li.sequence_number = round.end_ledger;
            });
            client.resolve_round(&OraclePayload {
                price: round.price_start,
                timestamp: env.ledger().timestamp(),
                round_id: round.start_ledger,
                nonce: 1u64,
                network_id: env.ledger().network_id(),
                contract_addr: contract_id.clone(),
                confidence: None,
                attestation: None,
            });
        }

        // Create new Precision round for each test case

        client.create_round(&1_0000000, &Some(1));

        // Should succeed with valid price scale
        client.predict_price(&user, price, &100_0000000);

        let prediction = client.get_user_precision_prediction(&user).unwrap();
        assert_eq!(prediction.predicted_price, *price);

        // Clean up for next iteration
        env.ledger().with_mut(|li| {
            li.sequence_number += 20;
        });
    }
}

#[test]
fn test_predict_price_invalid_scale() {
    let env = Env::default();
    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);

    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    let user = Address::generate(&env);

    env.mock_all_auths();

    client.initialize(&admin, &oracle);
    client.update_oracle_heartbeat(&0u32);
    client.mint_initial(&user);

    // Create Precision round
    client.create_round(&1_0000000, &Some(1));

    // Try to predict with price exceeding max scale (> 9999.9999)
    let result = client.try_predict_price(&user, &100_000_000, &100_0000000);
    assert_eq!(result, Err(Ok(ContractError::InvalidPrice)));

    // Try with extremely large value
    let result = client.try_predict_price(&user, &999_999_999_999, &100_0000000);
    assert_eq!(result, Err(Ok(ContractError::InvalidPrice)));
}

#[test]
fn test_predict_price_event_emission() {
    let env = Env::default();
    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);

    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    let user = Address::generate(&env);

    env.mock_all_auths();

    client.initialize(&admin, &oracle);
    client.update_oracle_heartbeat(&0u32);
    client.mint_initial(&user);

    // Create Precision round at ledger 0
    client.create_round(&1_0000000, &Some(1));
    let _round = client.get_active_round().unwrap();

    // Place prediction
    client.predict_price(&user, &2297, &100_0000000);

    // Verify event was emitted
    let events = env.events().all();
    assert!(!events.is_empty());

    // Find the prediction event
    // Event format: (contract_address, topics_vec, data_val)
    // Topics should contain ("predict", "price")
    let prediction_event = events.iter().find(|e| {
        let (_contract, topics, _data) = e;
        topics.len() == 2
            && topics.get(0).unwrap().try_into_val(&env) == Ok(symbol_short!("predict"))
            && topics.get(1).unwrap().try_into_val(&env) == Ok(symbol_short!("price"))
    });

    assert!(prediction_event.is_some(), "Prediction event not found");
}

#[test]
fn test_all_events_for_updown_round() {
    let env = Env::default();
    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);

    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    let user1 = Address::generate(&env);
    let user2 = Address::generate(&env);

    env.mock_all_auths();

    // 1. Initialize (no event expected)
    client.initialize(&admin, &oracle);
    client.update_oracle_heartbeat(&0u32);

    // 2. Mint initial tokens - should emit mint event
    client.mint_initial(&user1);
    let events = env.events().all();
    let mint_event = events.iter().find(|e| {
        let (_contract, topics, _data) = e;
        topics.len() == 2
            && topics.get(0).unwrap().try_into_val(&env) == Ok(symbol_short!("mint"))
            && topics.get(1).unwrap().try_into_val(&env) == Ok(symbol_short!("initial"))
    });
    assert!(mint_event.is_some(), "First mint should emit event");

    client.mint_initial(&user2);
    let events = env.events().all();
    let mint_event = events.iter().find(|e| {
        let (_contract, topics, _data) = e;
        topics.len() == 2
            && topics.get(0).unwrap().try_into_val(&env) == Ok(symbol_short!("mint"))
            && topics.get(1).unwrap().try_into_val(&env) == Ok(symbol_short!("initial"))
    });
    assert!(mint_event.is_some(), "Second mint should emit event");

    // 3. Create round - should emit round created event
    client.create_round(&1_0000000, &Some(0));

    let events = env.events().all();
    let round_event = events.iter().find(|e| {
        let (_contract, topics, _data) = e;
        topics.len() == 2
            && topics.get(0).unwrap().try_into_val(&env) == Ok(symbol_short!("round"))
            && topics.get(1).unwrap().try_into_val(&env) == Ok(symbol_short!("created"))
    });
    assert!(
        round_event.is_some(),
        "Round created event should be emitted"
    );

    // 4. Place bets - should emit bet placed events
    client.place_bet(&user1, &100_0000000, &BetSide::Up);
    let events = env.events().all();
    let bet_event = events.iter().find(|e| {
        let (_contract, topics, _data) = e;
        topics.len() == 2
            && topics.get(0).unwrap().try_into_val(&env) == Ok(symbol_short!("bet"))
            && topics.get(1).unwrap().try_into_val(&env) == Ok(symbol_short!("placed"))
    });
    assert!(bet_event.is_some(), "First bet should emit event");

    client.place_bet(&user2, &150_0000000, &BetSide::Down);
    let events = env.events().all();
    let bet_event = events.iter().find(|e| {
        let (_contract, topics, _data) = e;
        topics.len() == 2
            && topics.get(0).unwrap().try_into_val(&env) == Ok(symbol_short!("bet"))
            && topics.get(1).unwrap().try_into_val(&env) == Ok(symbol_short!("placed"))
    });
    assert!(bet_event.is_some(), "Second bet should emit event");

    // 5. Resolve round - should emit round summary event
    let round = client.get_active_round().unwrap();
    env.ledger().with_mut(|li| {
        li.sequence_number = round.end_ledger;
    });

    client.resolve_round(&OraclePayload {
        price: 1_5000000, // Price went up
        timestamp: env.ledger().timestamp(),
        round_id: round.start_ledger,
        nonce: 1u64,
        network_id: env.ledger().network_id(),
        contract_addr: contract_id.clone(),
        confidence: None,
        attestation: None,
    });

    let events = env.events().all();
    let resolved_event = events.iter().find(|e| {
        let (_contract, topics, _data) = e;
        topics.len() == 2
            && topics.get(0).unwrap().try_into_val(&env) == Ok(symbol_short!("round"))
            && topics.get(1).unwrap().try_into_val(&env) == Ok(symbol_short!("summary"))
    });
    assert!(
        resolved_event.is_some(),
        "Round summary event should be emitted"
    );

    // 6. Claim winnings - should emit claim event
    client.claim_winnings(&user1);

    let events = env.events().all();
    let claim_event = events.iter().find(|e| {
        let (_contract, topics, _data) = e;
        topics.len() == 2
            && topics.get(0).unwrap().try_into_val(&env) == Ok(symbol_short!("claim"))
            && topics.get(1).unwrap().try_into_val(&env) == Ok(symbol_short!("winnings"))
    });
    assert!(
        claim_event.is_some(),
        "Claim winnings event should be emitted"
    );
}

#[test]
fn test_all_events_for_precision_round() {
    let env = Env::default();
    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);

    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    let user1 = Address::generate(&env);
    let user2 = Address::generate(&env);
    let user3 = Address::generate(&env);

    env.mock_all_auths();

    client.initialize(&admin, &oracle);
    client.update_oracle_heartbeat(&0u32);
    client.mint_initial(&user1);
    env.events().all();
    client.mint_initial(&user2);
    env.events().all();
    client.mint_initial(&user3);
    env.events().all();

    // Create Precision mode round
    client.create_round(&2_0000000, &Some(1));

    let events = env.events().all();
    let round_event = events.iter().find(|e| {
        let (_contract, topics, _data) = e;
        topics.len() == 2
            && topics.get(0).unwrap().try_into_val(&env) == Ok(symbol_short!("round"))
            && topics.get(1).unwrap().try_into_val(&env) == Ok(symbol_short!("created"))
    });
    assert!(
        round_event.is_some(),
        "Round created event should be emitted"
    );

    // Place predictions - should emit prediction events
    client.predict_price(&user1, &2_2000000, &100_0000000);
    let events = env.events().all();
    let prediction_event = events.iter().find(|e| {
        let (_contract, topics, _data) = e;
        topics.len() == 2
            && topics.get(0).unwrap().try_into_val(&env) == Ok(symbol_short!("predict"))
            && topics.get(1).unwrap().try_into_val(&env) == Ok(symbol_short!("price"))
    });
    assert!(
        prediction_event.is_some(),
        "First prediction should emit event"
    );

    client.predict_price(&user2, &2_3000000, &150_0000000);
    let events = env.events().all();
    let prediction_event = events.iter().find(|e| {
        let (_contract, topics, _data) = e;
        topics.len() == 2
            && topics.get(0).unwrap().try_into_val(&env) == Ok(symbol_short!("predict"))
            && topics.get(1).unwrap().try_into_val(&env) == Ok(symbol_short!("price"))
    });
    assert!(
        prediction_event.is_some(),
        "Second prediction should emit event"
    );

    client.predict_price(&user3, &2_4000000, &200_0000000);
    let events = env.events().all();
    let prediction_event = events.iter().find(|e| {
        let (_contract, topics, _data) = e;
        topics.len() == 2
            && topics.get(0).unwrap().try_into_val(&env) == Ok(symbol_short!("predict"))
            && topics.get(1).unwrap().try_into_val(&env) == Ok(symbol_short!("price"))
    });
    assert!(
        prediction_event.is_some(),
        "Third prediction should emit event"
    );

    // Resolve round
    let round = client.get_active_round().unwrap();
    env.ledger().with_mut(|li| {
        li.sequence_number = round.end_ledger;
    });

    client.resolve_round(&OraclePayload {
        price: 2_2500000, // Closest to user2's prediction
        timestamp: env.ledger().timestamp(),
        round_id: round.start_ledger,
        nonce: 1u64,
        network_id: env.ledger().network_id(),
        contract_addr: contract_id.clone(),
        confidence: None,
        attestation: None,
    });

    let events = env.events().all();
    let resolved_event = events.iter().find(|e| {
        let (_contract, topics, _data) = e;
        topics.len() == 2
            && topics.get(0).unwrap().try_into_val(&env) == Ok(symbol_short!("round"))
            && topics.get(1).unwrap().try_into_val(&env) == Ok(symbol_short!("summary"))
    });
    assert!(
        resolved_event.is_some(),
        "Round resolved event should be emitted"
    );

    // Winner claims
    client.claim_winnings(&user2);

    let events = env.events().all();
    let claim_event = events.iter().find(|e| {
        let (_contract, topics, _data) = e;
        topics.len() == 2
            && topics.get(0).unwrap().try_into_val(&env) == Ok(symbol_short!("claim"))
            && topics.get(1).unwrap().try_into_val(&env) == Ok(symbol_short!("winnings"))
    });
    assert!(
        claim_event.is_some(),
        "Claim winnings event should be emitted"
    );
}

#[test]
fn test_windows_update_event() {
    let env = Env::default();
    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);

    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);

    env.mock_all_auths();

    client.initialize(&admin, &oracle);
    client.update_oracle_heartbeat(&0u32);

    // Update windows - should emit windows updated event
    apply_windows(&env, &client, 10, 30);

    let windows_events = env
        .events()
        .all()
        .iter()
        .filter(|e| {
            let (_contract, topics, _data) = e;
            topics.len() == 2
                && topics.get(0).unwrap().try_into_val(&env) == Ok(symbol_short!("windows"))
                && topics.get(1).unwrap().try_into_val(&env) == Ok(symbol_short!("updated"))
        })
        .count();
    assert_eq!(windows_events, 1, "Should have 1 windows updated event");
}

// ─── Economic controls for precision mode (Issue #113) ────────────────────────

#[test]
fn test_precision_prediction_exceeds_max_stake_fails() {
    let env = Env::default();
    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);

    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    let user = Address::generate(&env);

    env.mock_all_auths();
    client.initialize(&admin, &oracle);
    client.update_oracle_heartbeat(&0u32);
    client.mint_initial(&user);
    apply_max_stake(&env, &client, Some(50_0000000i128));
    client.create_round(&1_0000000, &Some(1));

    let result = client.try_place_precision_prediction(&user, &100_0000000, &2297u128);
    assert_eq!(result, Err(Ok(ContractError::StakeExceedsMax)));
}

#[test]
fn test_precision_prediction_at_max_stake_boundary_succeeds() {
    let env = Env::default();
    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);

    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    let user = Address::generate(&env);

    env.mock_all_auths();
    client.initialize(&admin, &oracle);
    client.update_oracle_heartbeat(&0u32);
    client.mint_initial(&user);
    apply_max_stake(&env, &client, Some(100_0000000i128));
    client.create_round(&1_0000000, &Some(1));

    // Exactly at cap — must succeed
    client.place_precision_prediction(&user, &100_0000000, &2297u128);
    assert_eq!(client.balance(&user), 900_0000000);
}

#[test]
fn test_precision_prediction_exposure_cap_exceeded_fails() {
    let env = Env::default();
    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);

    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    let user = Address::generate(&env);

    env.mock_all_auths();
    client.initialize(&admin, &oracle);
    client.update_oracle_heartbeat(&0u32);
    client.mint_initial(&user);
    apply_max_user_exposure(&env, &client, Some(75_0000000i128));
    client.create_round(&1_0000000, &Some(1));

    let result = client.try_place_precision_prediction(&user, &80_0000000, &2297u128);
    assert_eq!(result, Err(Ok(ContractError::ExposureCapExceeded)));
}

#[test]
fn test_updown_bet_counts_precision_commitment_toward_exposure_cap() {
    let env = Env::default();
    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);

    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    let user = Address::generate(&env);

    env.mock_all_auths();
    client.initialize(&admin, &oracle);
    client.update_oracle_heartbeat(&0u32);
    client.mint_initial(&user);
    apply_max_user_exposure(&env, &client, Some(100_0000000i128));
    client.create_round(&1_0000000, &Some(0));

    let round = client.get_active_round().unwrap();
    let commitment = PrecisionCommitment {
        hash: BytesN::from_array(&env, &[9u8; 32]),
        amount: 75_0000000,
        revealed: false,
    };
    env.as_contract(&contract_id, || {
        env.storage().persistent().set(
            &DataKeyScoped::PrecisionCommitment(round.round_id, user.clone()),
            &commitment,
        );
    });

    let result = client.try_place_bet(&user, &30_0000000, &BetSide::Up);
    assert_eq!(result, Err(Ok(ContractError::ExposureCapExceeded)));
}

#[test]
fn test_precision_prediction_counts_updown_position_toward_exposure_cap() {
    let env = Env::default();
    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);

    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    let user = Address::generate(&env);

    env.mock_all_auths();
    client.initialize(&admin, &oracle);
    client.update_oracle_heartbeat(&0u32);
    client.mint_initial(&user);
    apply_max_user_exposure(&env, &client, Some(100_0000000i128));
    client.create_round(&1_0000000, &Some(1));

    let round = client.get_active_round().unwrap();
    let position = UserPosition {
        amount: 75_0000000,
        side: BetSide::Up,
    };
    env.as_contract(&contract_id, || {
        env.storage().persistent().set(
            &DataKeyScoped::Position(round.round_id, user.clone()),
            &position,
        );
    });

    let result = client.try_place_precision_prediction(&user, &30_0000000, &2297u128);
    assert_eq!(result, Err(Ok(ContractError::ExposureCapExceeded)));
}

#[test]
fn test_commit_prediction_counts_precision_prediction_toward_exposure_cap() {
    let env = Env::default();
    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);

    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    let user = Address::generate(&env);

    env.mock_all_auths();
    client.initialize(&admin, &oracle);
    client.update_oracle_heartbeat(&0u32);
    client.mint_initial(&user);
    apply_max_user_exposure(&env, &client, Some(100_0000000i128));
    client.create_round(&1_0000000, &Some(1));

    let round = client.get_active_round().unwrap();
    let prediction = PrecisionPrediction {
        user: user.clone(),
        predicted_price: 2297,
        amount: 75_0000000,
    };
    env.as_contract(&contract_id, || {
        env.storage().persistent().set(
            &DataKeyScoped::PrecisionPosition(round.round_id, user.clone()),
            &prediction,
        );
    });

    let result =
        client.try_commit_prediction(&user, &BytesN::from_array(&env, &[11u8; 32]), &30_0000000);
    assert_eq!(result, Err(Ok(ContractError::ExposureCapExceeded)));
}

#[test]
fn test_caps_disabled_precision_prediction_succeeds() {
    let env = Env::default();
    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);

    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    let user = Address::generate(&env);

    env.mock_all_auths();
    client.initialize(&admin, &oracle);
    client.update_oracle_heartbeat(&0u32);
    client.mint_initial(&user);
    // No caps configured — large bet allowed
    client.create_round(&1_0000000, &Some(1));
    client.place_precision_prediction(&user, &500_0000000, &2297u128);
    assert_eq!(client.balance(&user), 500_0000000);
}

#[test]
fn test_default_precision_participant_cap_allows_predictions_below_cap() {
    let env = Env::default();
    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);

    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    let user = Address::generate(&env);

    env.mock_all_auths();
    client.initialize(&admin, &oracle);
    client.update_oracle_heartbeat(&0u32);
    client.mint_initial(&user);

    assert_eq!(client.get_max_precision_participants(), 1_000);

    client.create_round(&1_0000000, &Some(1));
    client.place_precision_prediction(&user, &100_0000000, &2297u128);

    assert!(client.get_user_precision_prediction(&user).is_some());
}

#[test]
fn test_custom_precision_participant_cap_boundary_and_over_cap() {
    let env = Env::default();
    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);

    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    let user1 = Address::generate(&env);
    let user2 = Address::generate(&env);
    let user3 = Address::generate(&env);

    env.mock_all_auths();
    client.initialize(&admin, &oracle);
    client.update_oracle_heartbeat(&0u32);
    client.set_max_precision_participants(&2u32);
    client.mint_initial(&user1);
    client.mint_initial(&user2);
    client.mint_initial(&user3);
    client.create_round(&1_0000000, &Some(1));

    client.place_precision_prediction(&user1, &100_0000000, &2297u128);
    client.place_precision_prediction(&user2, &100_0000000, &2298u128);

    let result = client.try_place_precision_prediction(&user3, &100_0000000, &2299u128);
    assert_eq!(result, Err(Ok(ContractError::PrecisionCapExceeded)));
    assert_eq!(client.balance(&user3), 1000_0000000);
    assert!(client.get_user_precision_prediction(&user3).is_none());
}

#[test]
fn test_set_max_precision_participants_validation() {
    let env = Env::default();
    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);

    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);

    env.mock_all_auths();
    client.initialize(&admin, &oracle);
    client.update_oracle_heartbeat(&0u32);

    let zero = client.try_set_max_precision_participants(&0u32);
    assert_eq!(zero, Err(Ok(ContractError::InvalidPrecisionCap)));

    let too_high = client.try_set_max_precision_participants(&10_001u32);
    assert_eq!(too_high, Err(Ok(ContractError::InvalidPrecisionCap)));

    client.set_max_precision_participants(&3u32);
    assert_eq!(client.get_max_precision_participants(), 3u32);
}

#[test]
fn test_precision_commit_reveal_happy_path() {
    use soroban_sdk::xdr::ToXdr;
    use soroban_sdk::{Bytes, BytesN};

    let env = Env::default();
    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);

    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    let user = Address::generate(&env);

    env.mock_all_auths();
    client.initialize(&admin, &oracle);
    client.update_oracle_heartbeat(&0u32);
    client.mint_initial(&user);
    client.create_round(&1_0000000, &Some(1));

    let price = 2297u128;
    let salt = test_salt(&env, 9);
    let mut preimage = Bytes::new(&env);
    preimage.append(&price.to_xdr(&env));
    preimage.append(&salt.clone().to_xdr(&env));
    let hash = env.crypto().sha256(&preimage);

    let committed_hash: BytesN<32> = hash.into();
    client.commit_prediction(&user, &committed_hash, &100_0000000);
    assert_eq!(client.balance(&user), 900_0000000);

    env.ledger().with_mut(|li| {
        li.sequence_number = 7;
    });

    client.reveal_prediction(&user, &price, &salt);

    let prediction = client.get_user_precision_prediction(&user).unwrap();
    assert_eq!(prediction.amount, 100_0000000);
    assert_eq!(prediction.predicted_price, price);
}

#[test]
fn test_precision_commit_reveal_already_revealed() {
    use soroban_sdk::xdr::ToXdr;
    use soroban_sdk::{Bytes, BytesN};

    let env = Env::default();
    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);

    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    let user = Address::generate(&env);

    env.mock_all_auths();
    client.initialize(&admin, &oracle);
    client.update_oracle_heartbeat(&0u32);
    client.mint_initial(&user);
    client.create_round(&1_0000000, &Some(1));

    let price = 2297u128;
    let salt = test_salt(&env, 9);
    let mut preimage = Bytes::new(&env);
    preimage.append(&price.to_xdr(&env));
    preimage.append(&salt.clone().to_xdr(&env));
    let hash = env.crypto().sha256(&preimage);

    let committed_hash: BytesN<32> = hash.into();
    client.commit_prediction(&user, &committed_hash, &100_0000000);

    env.ledger().with_mut(|li| {
        li.sequence_number = 7;
    });

    client.reveal_prediction(&user, &price, &salt.clone());

    let result = client.try_reveal_prediction(&user, &price, &salt);
    assert_eq!(result, Err(Ok(ContractError::AlreadyRevealed)));
}

#[test]
fn test_precision_commit_reveal_hash_mismatch() {
    use soroban_sdk::xdr::ToXdr;
    use soroban_sdk::{Bytes, BytesN};

    let env = Env::default();
    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);

    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    let user = Address::generate(&env);

    env.mock_all_auths();
    client.initialize(&admin, &oracle);
    client.update_oracle_heartbeat(&0u32);
    client.mint_initial(&user);
    client.create_round(&1_0000000, &Some(1));

    let price = 2297u128;
    let salt = test_salt(&env, 9);
    let mut preimage = Bytes::new(&env);
    preimage.append(&price.to_xdr(&env));
    preimage.append(&salt.clone().to_xdr(&env));
    let hash = env.crypto().sha256(&preimage);

    let committed_hash: BytesN<32> = hash.into();
    client.commit_prediction(&user, &committed_hash, &100_0000000);

    env.ledger().with_mut(|li| {
        li.sequence_number = 7;
    });

    let result = client.try_reveal_prediction(&user, &2500, &salt.clone());
    assert_eq!(result, Err(Ok(ContractError::HashMismatch)));

    let wrong_salt = test_salt(&env, 8);
    let result = client.try_reveal_prediction(&user, &price, &wrong_salt);
    assert_eq!(result, Err(Ok(ContractError::HashMismatch)));
}

#[test]
fn test_precision_commit_reveal_invalid_window_early() {
    use soroban_sdk::xdr::ToXdr;
    use soroban_sdk::{Bytes, BytesN};

    let env = Env::default();
    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);

    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    let user = Address::generate(&env);

    env.mock_all_auths();
    client.initialize(&admin, &oracle);
    client.update_oracle_heartbeat(&0u32);
    client.mint_initial(&user);
    client.create_round(&1_0000000, &Some(1));

    let price = 2297u128;
    let salt = test_salt(&env, 9);
    let mut preimage = Bytes::new(&env);
    preimage.append(&price.to_xdr(&env));
    preimage.append(&salt.clone().to_xdr(&env));
    let hash = env.crypto().sha256(&preimage);

    let committed_hash: BytesN<32> = hash.into();
    client.commit_prediction(&user, &committed_hash, &100_0000000);

    // Keep sequence number at 0 (betting window is open)
    let result = client.try_reveal_prediction(&user, &price, &salt);
    assert_eq!(result, Err(Ok(ContractError::InvalidRevealWindow)));
}

#[test]
fn test_precision_commit_reveal_invalid_window_late() {
    use soroban_sdk::xdr::ToXdr;
    use soroban_sdk::{Bytes, BytesN};

    let env = Env::default();
    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);

    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    let user = Address::generate(&env);

    env.mock_all_auths();
    client.initialize(&admin, &oracle);
    client.update_oracle_heartbeat(&0u32);
    client.mint_initial(&user);
    client.create_round(&1_0000000, &Some(1));

    let price = 2297u128;
    let salt = test_salt(&env, 9);
    let mut preimage = Bytes::new(&env);
    preimage.append(&price.to_xdr(&env));
    preimage.append(&salt.clone().to_xdr(&env));
    let hash = env.crypto().sha256(&preimage);

    let committed_hash: BytesN<32> = hash.into();
    client.commit_prediction(&user, &committed_hash, &100_0000000);

    // Move past end of round (sequence >= 12)
    env.ledger().with_mut(|li| {
        li.sequence_number = 12;
    });

    let result = client.try_reveal_prediction(&user, &price, &salt);
    assert_eq!(result, Err(Ok(ContractError::InvalidRevealWindow)));
}

#[test]
fn test_precision_commit_reveal_commitment_not_found() {
    let env = Env::default();
    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);

    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    let user = Address::generate(&env);

    env.mock_all_auths();
    client.initialize(&admin, &oracle);
    client.update_oracle_heartbeat(&0u32);
    client.mint_initial(&user);
    client.create_round(&1_0000000, &Some(1));

    env.ledger().with_mut(|li| {
        li.sequence_number = 7;
    });

    // Reveal without commit
    let salt = test_salt(&env, 9);
    let result = client.try_reveal_prediction(&user, &2297, &salt);
    assert_eq!(result, Err(Ok(ContractError::CommitmentNotFound)));
}

#[test]
fn test_precision_commit_reveal_double_bet_fails() {
    use soroban_sdk::xdr::ToXdr;
    use soroban_sdk::{Bytes, BytesN};

    let env = Env::default();
    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);

    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    let user = Address::generate(&env);

    env.mock_all_auths();
    client.initialize(&admin, &oracle);
    client.update_oracle_heartbeat(&0u32);
    client.mint_initial(&user);
    client.create_round(&1_0000000, &Some(1));

    let price = 2297u128;
    let salt = test_salt(&env, 9);
    let mut preimage = Bytes::new(&env);
    preimage.append(&price.to_xdr(&env));
    preimage.append(&salt.clone().to_xdr(&env));
    let hash = env.crypto().sha256(&preimage);

    let committed_hash: BytesN<32> = hash.into();
    client.commit_prediction(&user, &committed_hash, &100_0000000);

    // Trying to place a direct prediction now should fail with AlreadyBet
    let result = client.try_place_precision_prediction(&user, &50_0000000, &2297);
    assert_eq!(result, Err(Ok(ContractError::AlreadyBet)));
}

#[test]
fn test_precision_commit_rejects_zero_commitment_hash() {
    let env = Env::default();
    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);

    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    let user = Address::generate(&env);

    env.mock_all_auths();
    client.initialize(&admin, &oracle);
    client.update_oracle_heartbeat(&0u32);
    client.mint_initial(&user);
    client.create_round(&1_0000000, &Some(1));

    let zero = BytesN::from_array(&env, &[0u8; 32]);
    let result = client.try_commit_prediction(&user, &zero, &100_0000000);
    assert_eq!(result, Err(Ok(ContractError::InvalidPrice)));
}

#[test]
fn test_precision_reveal_rejects_low_entropy_salt() {
    use soroban_sdk::xdr::ToXdr;
    use soroban_sdk::Bytes;

    let env = Env::default();
    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);

    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    let user = Address::generate(&env);

    env.mock_all_auths();
    client.initialize(&admin, &oracle);
    client.update_oracle_heartbeat(&0u32);
    client.mint_initial(&user);
    client.create_round(&1_0000000, &Some(1));

    let price = 2297u128;
    let salt = test_salt(&env, 9);
    let mut preimage = Bytes::new(&env);
    preimage.append(&price.to_xdr(&env));
    preimage.append(&salt.clone().to_xdr(&env));
    let hash: BytesN<32> = env.crypto().sha256(&preimage).into();
    client.commit_prediction(&user, &hash, &100_0000000);

    env.ledger().with_mut(|li| {
        li.sequence_number = 7;
    });

    let zero_salt = BytesN::from_array(&env, &[0u8; 32]);
    assert_eq!(
        client.try_reveal_prediction(&user, &price, &zero_salt),
        Err(Ok(ContractError::InvalidPrice))
    );
}

#[test]
fn test_precision_predictions_page_ordering_matches_full_read() {
    let env = Env::default();
    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);
    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    let alice = Address::generate(&env);
    let bob = Address::generate(&env);
    let carol = Address::generate(&env);
    env.mock_all_auths();
    client.initialize(&admin, &oracle);
    client.update_oracle_heartbeat(&0u32);
    client.mint_initial(&alice);
    client.mint_initial(&bob);
    client.mint_initial(&carol);

    client.create_round(&1_0000000, &Some(1));
    client.place_precision_prediction(&alice, &100_0000000, &2297);
    client.place_precision_prediction(&bob, &150_0000000, &2500);
    client.place_precision_prediction(&carol, &200_0000000, &2600);

    // A full page (offset 0, limit >= total) must return the same set of
    // users as the unpaginated full-read method.
    let page = client.get_precision_predictions_page(&0, &10);
    let full = client.get_precision_predictions();
    assert_eq!(page.len(), full.len());
    assert_eq!(page.len(), 3);

    let mut page_users: soroban_sdk::Vec<Address> = soroban_sdk::Vec::new(&env);
    for p in page.iter() {
        page_users.push_back(p.user.clone());
    }
    // Page must be sorted ascending by address (deterministic order).
    for i in 1..page_users.len() {
        assert!(
            page_users.get(i - 1).unwrap() < page_users.get(i).unwrap(),
            "page must be sorted in ascending address order"
        );
    }
}

#[test]
fn test_precision_predictions_page_respects_offset_and_limit() {
    let env = Env::default();
    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);
    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    let alice = Address::generate(&env);
    let bob = Address::generate(&env);
    let carol = Address::generate(&env);
    env.mock_all_auths();
    client.initialize(&admin, &oracle);
    client.update_oracle_heartbeat(&0u32);
    client.mint_initial(&alice);
    client.mint_initial(&bob);
    client.mint_initial(&carol);

    client.create_round(&1_0000000, &Some(1));
    client.place_precision_prediction(&alice, &100_0000000, &2297);
    client.place_precision_prediction(&bob, &150_0000000, &2500);
    client.place_precision_prediction(&carol, &200_0000000, &2600);

    // limit=1 must return exactly one entry per page, and consecutive pages
    // (offset 0, 1, 2) must together cover all three participants with no
    // overlap and no gaps.
    let page0 = client.get_precision_predictions_page(&0, &1);
    let page1 = client.get_precision_predictions_page(&1, &1);
    let page2 = client.get_precision_predictions_page(&2, &1);

    assert_eq!(page0.len(), 1);
    assert_eq!(page1.len(), 1);
    assert_eq!(page2.len(), 1);

    let u0 = page0.get(0).unwrap().user;
    let u1 = page1.get(0).unwrap().user;
    let u2 = page2.get(0).unwrap().user;

    assert_ne!(u0, u1);
    assert_ne!(u1, u2);
    assert_ne!(u0, u2);
    assert!(
        u0 < u1 && u1 < u2,
        "pages must be in ascending address order"
    );
}

#[test]
fn test_precision_predictions_page_offset_past_end_is_empty() {
    let env = Env::default();
    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);
    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    let alice = Address::generate(&env);
    env.mock_all_auths();
    client.initialize(&admin, &oracle);
    client.update_oracle_heartbeat(&0u32);
    client.mint_initial(&alice);

    client.create_round(&1_0000000, &Some(1));
    client.place_precision_prediction(&alice, &100_0000000, &2297);

    // offset == total must yield an empty page, not an error.
    let page_at_end = client.get_precision_predictions_page(&1, &10);
    assert_eq!(page_at_end.len(), 0);

    // offset far past total must also yield an empty page.
    let page_far_past = client.get_precision_predictions_page(&999, &10);
    assert_eq!(page_far_past.len(), 0);
}

#[test]
fn test_precision_predictions_page_zero_limit_is_empty() {
    let env = Env::default();
    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);
    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    let alice = Address::generate(&env);
    env.mock_all_auths();
    client.initialize(&admin, &oracle);
    client.update_oracle_heartbeat(&0u32);
    client.mint_initial(&alice);

    client.create_round(&1_0000000, &Some(1));
    client.place_precision_prediction(&alice, &100_0000000, &2297);

    let page = client.get_precision_predictions_page(&0, &0);
    assert_eq!(page.len(), 0);
}

#[test]
fn test_precision_predictions_page_no_active_round_is_empty() {
    let env = Env::default();
    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);
    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    env.mock_all_auths();
    client.initialize(&admin, &oracle);
    client.update_oracle_heartbeat(&0u32);

    // No round created at all.
    let page = client.get_precision_predictions_page(&0, &10);
    assert_eq!(page.len(), 0);
}

#[test]
fn test_updown_positions_page_respects_offset_and_limit() {
    let env = Env::default();
    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);
    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    let alice = Address::generate(&env);
    let bob = Address::generate(&env);
    let carol = Address::generate(&env);
    env.mock_all_auths();
    client.initialize(&admin, &oracle);
    client.update_oracle_heartbeat(&0u32);
    client.mint_initial(&alice);
    client.mint_initial(&bob);
    client.mint_initial(&carol);

    client.create_round(&1_0000000, &Some(0));
    client.place_bet(&alice, &100_0000000, &BetSide::Up);
    client.place_bet(&bob, &150_0000000, &BetSide::Down);
    client.place_bet(&carol, &200_0000000, &BetSide::Up);

    let full_page = client.get_updown_positions_page(&0, &10);
    assert_eq!(full_page.len(), 3);

    let mut page_users: soroban_sdk::Vec<Address> = soroban_sdk::Vec::new(&env);
    for (user, _pos) in full_page.iter() {
        page_users.push_back(user.clone());
    }
    for i in 1..page_users.len() {
        assert!(
            page_users.get(i - 1).unwrap() < page_users.get(i).unwrap(),
            "page must be sorted in ascending address order"
        );
    }

    // Single-entry pages must partition the full set with no overlap.
    let page0 = client.get_updown_positions_page(&0, &1);
    let page1 = client.get_updown_positions_page(&1, &1);
    let page2 = client.get_updown_positions_page(&2, &1);
    assert_eq!(page0.len(), 1);
    assert_eq!(page1.len(), 1);
    assert_eq!(page2.len(), 1);

    let (u0, pos0) = page0.get(0).unwrap();
    let (u1, _) = page1.get(0).unwrap();
    let (u2, _) = page2.get(0).unwrap();
    assert!(u0 < u1 && u1 < u2);

    // Verify the position data itself is correct, not just the address.
    if u0 == alice {
        assert_eq!(pos0.amount, 100_0000000);
        assert_eq!(pos0.side, BetSide::Up);
    } else if u0 == bob {
        assert_eq!(pos0.amount, 150_0000000);
        assert_eq!(pos0.side, BetSide::Down);
    } else if u0 == carol {
        assert_eq!(pos0.amount, 200_0000000);
        assert_eq!(pos0.side, BetSide::Up);
    }
}

#[test]
fn test_updown_positions_page_offset_past_end_is_empty() {
    let env = Env::default();
    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);
    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    let alice = Address::generate(&env);
    env.mock_all_auths();
    client.initialize(&admin, &oracle);
    client.update_oracle_heartbeat(&0u32);
    client.mint_initial(&alice);

    client.create_round(&1_0000000, &Some(0));
    client.place_bet(&alice, &100_0000000, &BetSide::Up);

    let page_at_end = client.get_updown_positions_page(&1, &10);
    assert_eq!(page_at_end.len(), 0);

    let page_far_past = client.get_updown_positions_page(&500, &10);
    assert_eq!(page_far_past.len(), 0);
}

#[test]
fn test_updown_positions_page_zero_limit_is_empty() {
    let env = Env::default();
    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);
    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    let alice = Address::generate(&env);
    env.mock_all_auths();
    client.initialize(&admin, &oracle);
    client.update_oracle_heartbeat(&0u32);
    client.mint_initial(&alice);

    client.create_round(&1_0000000, &Some(0));
    client.place_bet(&alice, &100_0000000, &BetSide::Up);

    let page = client.get_updown_positions_page(&0, &0);
    assert_eq!(page.len(), 0);
}

#[test]
fn test_updown_positions_page_no_active_round_is_empty() {
    let env = Env::default();
    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);
    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    env.mock_all_auths();
    client.initialize(&admin, &oracle);
    client.update_oracle_heartbeat(&0u32);

    let page = client.get_updown_positions_page(&0, &10);
    assert_eq!(page.len(), 0);
}

#[test]
fn test_precision_predictions_page_limit_is_capped_at_max_page_size() {
    let env = Env::default();
    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);
    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    let alice = Address::generate(&env);
    let bob = Address::generate(&env);
    env.mock_all_auths();
    client.initialize(&admin, &oracle);
    client.update_oracle_heartbeat(&0u32);
    client.mint_initial(&alice);
    client.mint_initial(&bob);

    client.create_round(&1_0000000, &Some(1));
    client.place_precision_prediction(&alice, &100_0000000, &2297);
    client.place_precision_prediction(&bob, &150_0000000, &2500);

    // Requesting an enormous limit must not panic or attempt to over-read;
    // it should simply be capped and return at most the available entries
    // (which here is fewer than MAX_PAGE_SIZE anyway, so this also proves
    // the cap doesn't break normal small-round behavior).
    let page = client.get_precision_predictions_page(&0, &1_000_000);
    assert_eq!(page.len(), 2);
}

// ============================================================================
// MODE ALTERNATION REGRESSION TESTS (Issue #259)
// ============================================================================
// Verify that stale position data does not persist across mode switches.
// The unified repository API (storage.rs) ensures clean_round_storage and
// clean_user_positions remove ALL mode-specific keys regardless of which
// mode is active.

#[test]
fn test_alternation_updown_after_precision_no_stale_data() {
    let env = Env::default();
    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);

    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    let alice = Address::generate(&env);
    let bob = Address::generate(&env);

    env.mock_all_auths();
    client.initialize(&admin, &oracle);
    client.mint_initial(&alice);
    client.mint_initial(&bob);

    // --- Step 1: Run a Precision round ---
    client.create_round(&2000, &Some(1));
    let precision_round_id = client.get_last_round_id();
    client.place_precision_prediction(&alice, &100_0000000, &2297);
    client.place_precision_prediction(&bob, &150_0000000, &2300);

    env.ledger().with_mut(|li| li.sequence_number = 12);
    client.resolve_round(&OraclePayload {
        price: 2298,
        timestamp: env.ledger().timestamp(),
        round_id: client
            .get_active_round()
            .map(|r| r.start_ledger)
            .unwrap_or(0),
        nonce: 1u64,
        network_id: env.ledger().network_id(),
        contract_addr: contract_id.clone(),
        confidence: None,
        attestation: None,
    });

    // --- Step 2: Run an UpDown round (mode switch) ---
    client.create_round(&1_5000000, &None);
    let updown_round_id = client.get_last_round_id();
    client.place_bet(&alice, &100_0000000, &BetSide::Up);
    client.place_bet(&bob, &50_0000000, &BetSide::Down);

    env.ledger().with_mut(|li| li.sequence_number = 25);
    client.resolve_round(&OraclePayload {
        price: 2_0000000,
        timestamp: env.ledger().timestamp(),
        round_id: client
            .get_active_round()
            .map(|r| r.start_ledger)
            .unwrap_or(0),
        nonce: 2u64,
        network_id: env.ledger().network_id(),
        contract_addr: contract_id.clone(),
        confidence: None,
        attestation: None,
    });

    // --- Step 3: Verify no stale Precision data leaks into UpDown round ---
    // Use as_contract to check raw storage
    env.as_contract(&contract_id, || {
        // Stale PrecisionPosition from the first round should be cleared
        let stale_pred_key = DataKeyScoped::PrecisionPosition(precision_round_id, alice.clone());
        let has_stale_pred = env.storage().persistent().has(&stale_pred_key);
        assert!(
            !has_stale_pred,
            "Precision position from round {} should have been cleared after resolution",
            precision_round_id
        );

        // Stale PrecisionCommitment from the first round should be cleared
        let stale_commit_key =
            DataKeyScoped::PrecisionCommitment(precision_round_id, alice.clone());
        let has_stale_commit = env.storage().persistent().has(&stale_commit_key);
        assert!(
            !has_stale_commit,
            "Precision commitment from round {} should have been cleared",
            precision_round_id
        );

        // Stale Position from the UpDown round should be cleared
        let stale_pos_key = DataKeyScoped::Position(updown_round_id, alice.clone());
        let has_stale_pos = env.storage().persistent().has(&stale_pos_key);
        assert!(
            !has_stale_pos,
            "Position from round {} should have been cleared after resolution",
            updown_round_id
        );

        // Legacy keys should also be cleared
        let has_legacy_updown = env
            .storage()
            .persistent()
            .has(&DataKeyCore::UpDownPositions);
        assert!(
            !has_legacy_updown,
            "Legacy UpDownPositions should be cleared"
        );

        let has_legacy_precision = env
            .storage()
            .persistent()
            .has(&DataKeyCore::PrecisionPositions);
        assert!(
            !has_legacy_precision,
            "Legacy PrecisionPositions should be cleared"
        );
    });
}

#[test]
fn test_alternation_precision_after_updown_no_stale_data() {
    let env = Env::default();
    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);

    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    let alice = Address::generate(&env);

    env.mock_all_auths();
    client.initialize(&admin, &oracle);
    client.mint_initial(&alice);

    // --- Step 1: Run an UpDown round ---
    client.create_round(&1_0000000, &None);
    let updown_round_id = client.get_last_round_id();
    client.place_bet(&alice, &100_0000000, &BetSide::Up);

    env.ledger().with_mut(|li| li.sequence_number = 12);
    client.resolve_round(&OraclePayload {
        price: 1_5000000,
        timestamp: env.ledger().timestamp(),
        round_id: client
            .get_active_round()
            .map(|r| r.start_ledger)
            .unwrap_or(0),
        nonce: 1u64,
        network_id: env.ledger().network_id(),
        contract_addr: contract_id.clone(),
        confidence: None,
        attestation: None,
    });

    // --- Step 2: Run a Precision round (mode switch) ---
    client.create_round(&2000, &Some(1));
    let precision_round_id = client.get_last_round_id();
    client.place_precision_prediction(&alice, &100_0000000, &2297);

    env.ledger().with_mut(|li| li.sequence_number = 25);
    client.resolve_round(&OraclePayload {
        price: 2298,
        timestamp: env.ledger().timestamp(),
        round_id: client
            .get_active_round()
            .map(|r| r.start_ledger)
            .unwrap_or(0),
        nonce: 2u64,
        network_id: env.ledger().network_id(),
        contract_addr: contract_id.clone(),
        confidence: None,
        attestation: None,
    });

    // --- Step 3: Verify no stale UpDown data leaks into Precision round ---
    env.as_contract(&contract_id, || {
        let stale_pos_key = DataKeyScoped::Position(updown_round_id, alice.clone());
        let has_stale_pos = env.storage().persistent().has(&stale_pos_key);
        assert!(
            !has_stale_pos,
            "Position from round {} should have been cleared after resolution",
            updown_round_id
        );

        let stale_pred_key = DataKeyScoped::PrecisionPosition(precision_round_id, alice.clone());
        let has_stale_pred = env.storage().persistent().has(&stale_pred_key);
        assert!(
            !has_stale_pred,
            "Precision position from round {} should have been cleared",
            precision_round_id
        );
    });
}

#[test]
fn test_alternation_cancel_clears_both_modes() {
    let env = Env::default();
    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);

    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    let alice = Address::generate(&env);

    env.mock_all_auths();
    client.initialize(&admin, &oracle);
    client.mint_initial(&alice);

    // Run a Precision round then cancel it
    client.create_round(&2000, &Some(1));
    let round_id = client.get_last_round_id();
    client.place_precision_prediction(&alice, &100_0000000, &2297);

    client.cancel_round(&42u32);

    // Verify all position keys are cleared after cancellation
    env.as_contract(&contract_id, || {
        let pred_key = DataKeyScoped::PrecisionPosition(round_id, alice.clone());
        assert!(!env.storage().persistent().has(&pred_key));

        let commit_key = DataKeyScoped::PrecisionCommitment(round_id, alice.clone());
        assert!(!env.storage().persistent().has(&commit_key));

        // Cross-mode key should also be absent (never set, but verify no phantom data)
        let pos_key = DataKeyScoped::Position(round_id, alice.clone());
        assert!(!env.storage().persistent().has(&pos_key));

        // Round participants should be cleared
        let participants_key = DataKeyScoped::RoundParticipants(round_id);
        assert!(!env.storage().persistent().has(&participants_key));
    });
}

#[test]
fn test_alternation_three_round_cycle_no_stale_data() {
    let env = Env::default();
    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);

    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    let alice = Address::generate(&env);

    env.mock_all_auths();
    client.initialize(&admin, &oracle);
    client.mint_initial(&alice);

    let mut round_ids: Vec<u64> = Vec::new(&env);

    // Round 1: Precision
    client.create_round(&2000, &Some(1));
    round_ids.push_back(client.get_last_round_id());
    client.place_precision_prediction(&alice, &100_0000000, &2100);
    env.ledger().with_mut(|li| li.sequence_number = 12);
    client.resolve_round(&OraclePayload {
        price: 2100,
        timestamp: env.ledger().timestamp(),
        round_id: client
            .get_active_round()
            .map(|r| r.start_ledger)
            .unwrap_or(0),
        nonce: 1u64,
        network_id: env.ledger().network_id(),
        contract_addr: contract_id.clone(),
        confidence: None,
        attestation: None,
    });

    // Round 2: UpDown
    client.create_round(&1_5000000, &None);
    round_ids.push_back(client.get_last_round_id());
    client.place_bet(&alice, &100_0000000, &BetSide::Up);
    env.ledger().with_mut(|li| li.sequence_number = 25);
    client.resolve_round(&OraclePayload {
        price: 2_0000000,
        timestamp: env.ledger().timestamp(),
        round_id: client
            .get_active_round()
            .map(|r| r.start_ledger)
            .unwrap_or(0),
        nonce: 2u64,
        network_id: env.ledger().network_id(),
        contract_addr: contract_id.clone(),
        confidence: None,
        attestation: None,
    });

    // Round 3: Precision again
    client.create_round(&3000, &Some(1));
    round_ids.push_back(client.get_last_round_id());
    client.place_precision_prediction(&alice, &100_0000000, &3000);
    env.ledger().with_mut(|li| li.sequence_number = 38);
    client.resolve_round(&OraclePayload {
        price: 3000,
        timestamp: env.ledger().timestamp(),
        round_id: client
            .get_active_round()
            .map(|r| r.start_ledger)
            .unwrap_or(0),
        nonce: 3u64,
        network_id: env.ledger().network_id(),
        contract_addr: contract_id.clone(),
        confidence: None,
        attestation: None,
    });

    // Verify NO stale data from any round
    env.as_contract(&contract_id, || {
        for i in 0..round_ids.len() {
            if let Some(rid) = round_ids.get(i) {
                let pos_key = DataKeyScoped::Position(rid, alice.clone());
                let pred_key = DataKeyScoped::PrecisionPosition(rid, alice.clone());
                let commit_key = DataKeyScoped::PrecisionCommitment(rid, alice.clone());
                let participants_key = DataKeyScoped::RoundParticipants(rid);

                assert!(
                    !env.storage().persistent().has(&pos_key),
                    "Stale Position({}, _) after 3-round cycle",
                    rid
                );
                assert!(
                    !env.storage().persistent().has(&pred_key),
                    "Stale PrecisionPosition({}, _) after 3-round cycle",
                    rid
                );
                assert!(
                    !env.storage().persistent().has(&commit_key),
                    "Stale PrecisionCommitment({}, _) after 3-round cycle",
                    rid
                );
                assert!(
                    !env.storage().persistent().has(&participants_key),
                    "Stale RoundParticipants({}) after 3-round cycle",
                    rid
                );
            }
        }
    });
}

// ─── Issue #798: mode guard leaves pools unchanged ───────────────────────────
//
// `place_bet` checks the round mode before the window, balance and
// duplicate-bet checks and before any write, and every Precision route
// (`place_precision_prediction`, `predict_price`, `commit_prediction`,
// `reveal_prediction`) does the same on Up/Down rounds. So a wrong-mode
// call fails with `WrongModeForPrediction` in every phase of the round and
// writes nothing.

/// An Up/Down bet on a Precision round is rejected with
/// `WrongModeForPrediction` on both sides and in every phase (bet window,
/// reveal-only window, after `end_ledger`), for a user with no prior stake.
/// Nothing in the ledger changes, and the existing Precision prediction and
/// pool stats are untouched.
#[test]
fn test_wrong_mode_updown_bet_on_precision_round_every_phase_leaves_storage_unchanged() {
    use super::ledger_snapshot::assert_ledger_unchanged;

    let env = Env::default();
    env.mock_all_auths();
    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);

    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    let predictor = Address::generate(&env);
    let bettor = Address::generate(&env);
    client.initialize(&admin, &oracle);
    client.update_oracle_heartbeat(&0u32);
    client.mint_initial(&predictor);
    client.mint_initial(&bettor);
    client.create_round(&1_0000000, &Some(1));
    client.place_precision_prediction(&predictor, &100_0000000, &1_2000000);

    let round = client.get_active_round().expect("round must be active");
    assert_eq!(round.mode, RoundMode::Precision);
    let stats = client.get_round_pool_stats().expect("active round stats");
    let bettor_balance = client.balance(&bettor);

    let phases = [
        ("bet window", round.start_ledger),
        ("last bet ledger", round.bet_end_ledger - 1),
        ("reveal-only window", round.bet_end_ledger),
        ("after end_ledger", round.end_ledger),
    ];
    for (phase, ledger) in phases {
        env.ledger().with_mut(|li| li.sequence_number = ledger);
        for side in [BetSide::Up, BetSide::Down] {
            let r = assert_ledger_unchanged(&env, phase, || {
                client.try_place_bet(&bettor, &100_0000000, &side)
            });
            assert_eq!(
                r,
                Err(Ok(ContractError::WrongModeForPrediction)),
                "{phase}: {side:?} bet on a Precision round"
            );
        }
    }

    let after = client.get_active_round().expect("round must be active");
    assert_eq!(after, round, "round (incl. pool_up/pool_down) unchanged");
    assert_eq!(after.pool_up, 0);
    assert_eq!(after.pool_down, 0);
    assert_eq!(client.get_round_pool_stats(), Some(stats));
    assert_eq!(client.balance(&bettor), bettor_balance);
    assert!(client.get_user_position(&bettor).is_none());
    assert!(client.get_updown_positions().is_empty());
    assert_eq!(
        client
            .get_user_precision_prediction(&predictor)
            .expect("existing prediction survives")
            .amount,
        100_0000000
    );
}

/// The reverse direction: every Precision route on an Up/Down round with
/// funded pools is rejected with `WrongModeForPrediction`, and `pool_up` /
/// `pool_down` keep their exact values.
#[test]
fn test_wrong_mode_precision_routes_on_updown_round_keep_pools_unchanged() {
    use super::ledger_snapshot::assert_ledger_unchanged;

    let env = Env::default();
    env.mock_all_auths();
    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);

    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    let up = Address::generate(&env);
    let down = Address::generate(&env);
    let predictor = Address::generate(&env);
    client.initialize(&admin, &oracle);
    client.update_oracle_heartbeat(&0u32);
    client.mint_initial(&up);
    client.mint_initial(&down);
    client.mint_initial(&predictor);
    client.create_round(&1_0000000, &None);
    client.place_bet(&up, &100_0000000, &BetSide::Up);
    client.place_bet(&down, &40_0000000, &BetSide::Down);

    let round = client.get_active_round().expect("round must be active");
    assert_eq!(round.mode, RoundMode::UpDown);
    assert_eq!(round.pool_up, 100_0000000);
    assert_eq!(round.pool_down, 40_0000000);
    let predictor_balance = client.balance(&predictor);

    for (phase, ledger) in [
        ("bet window", round.start_ledger),
        ("after bet_end", round.bet_end_ledger),
    ] {
        env.ledger().with_mut(|li| li.sequence_number = ledger);

        let r = assert_ledger_unchanged(&env, "place_precision_prediction", || {
            client.try_place_precision_prediction(&predictor, &50_0000000, &1_1000000)
        });
        assert_eq!(r, Err(Ok(ContractError::WrongModeForPrediction)), "{phase}");

        let r = assert_ledger_unchanged(&env, "predict_price", || {
            client.try_predict_price(&predictor, &1_1000000, &50_0000000)
        });
        assert_eq!(r, Err(Ok(ContractError::WrongModeForPrediction)), "{phase}");

        let hash = BytesN::from_array(&env, &[7u8; 32]);
        let r = assert_ledger_unchanged(&env, "commit_prediction", || {
            client.try_commit_prediction(&predictor, &hash, &50_0000000)
        });
        assert_eq!(r, Err(Ok(ContractError::WrongModeForPrediction)), "{phase}");

        let salt = test_salt(&env, 9);
        let r = assert_ledger_unchanged(&env, "reveal_prediction", || {
            client.try_reveal_prediction(&predictor, &1_1000000, &salt)
        });
        assert_eq!(r, Err(Ok(ContractError::WrongModeForPrediction)), "{phase}");
    }

    let after = client.get_active_round().expect("round must be active");
    assert_eq!(after, round);
    assert_eq!(after.pool_up, 100_0000000, "pool_up unchanged");
    assert_eq!(after.pool_down, 40_0000000, "pool_down unchanged");
    assert_eq!(client.balance(&predictor), predictor_balance);
    assert!(client.get_user_precision_prediction(&predictor).is_none());
    assert!(client.get_precision_predictions().is_empty());
}

/// Precision commit/place vs `reveal_prediction` across `close_buffer`
/// soft-close boundaries:
/// - In soft-close (`bet_end - close_buffer <= ledger < bet_end`),
///   `place_precision_prediction` and `commit_prediction` fail with
///   `BettingClosed`, while `reveal_prediction` fails with
///   `InvalidRevealWindow` (soft-close does NOT open reveals early).
/// - At `bet_end_ledger`, bets/commits fail with `RoundEnded` and
///   `reveal_prediction` succeeds.
/// - At `end_ledger`, `reveal_prediction` fails with `InvalidRevealWindow`.
/// - No pool or storage mutation occurs on any rejected call.
#[test]
fn test_precision_reveal_window_vs_close_buffer_soft_close() {
    use super::ledger_snapshot::assert_ledger_unchanged;
    use soroban_sdk::xdr::ToXdr;

    let env = Env::default();
    env.mock_all_auths();
    env.ledger().with_mut(|li| li.sequence_number = 10);

    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);

    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    let committer = Address::generate(&env);
    let late_user = Address::generate(&env);

    client.initialize(&admin, &oracle);
    client.update_oracle_heartbeat(&0u32);
    client.mint_initial(&committer);
    client.mint_initial(&late_user);

    // start = 10, bet_end = 18, end = 26, close_buffer = 3 -> soft-close = [15, 18)
    apply_windows(&env, &client, 8, 16);
    client.set_close_buffer_ledgers(&3);
    client.create_round(&1_0000000, &Some(1));

    let price = 2297u128;
    let salt = test_salt(&env, 42);
    let mut preimage = soroban_sdk::Bytes::new(&env);
    preimage.append(&price.to_xdr(&env));
    preimage.append(&salt.clone().to_xdr(&env));
    let commit_hash: BytesN<32> = env.crypto().sha256(&preimage).into();

    // Commit during open betting window (ledger 14 == close_ledger - 1)
    env.ledger().with_mut(|li| li.sequence_number = 14);
    client.commit_prediction(&committer, &commit_hash, &100_0000000);

    // Table of rejected ledgers for reveal_prediction before reveal window
    // and their corresponding bet/commit error codes.
    let pre_reveal_cases: &[(&str, u32, Option<ContractError>)] = &[
        ("open betting (close_ledger - 1)", 14, None),
        ("soft-close start (close_ledger)", 15, Some(ContractError::BettingClosed)),
        ("soft-close end (bet_end - 1)", 17, Some(ContractError::BettingClosed)),
    ];

    for &(label, ledger, expected_bet_err) in pre_reveal_cases {
        env.ledger().with_mut(|li| li.sequence_number = ledger);

        let rev = assert_ledger_unchanged(&env, label, || {
            client.try_reveal_prediction(&committer, &price, &salt)
        });
        assert_eq!(rev, Err(Ok(ContractError::InvalidRevealWindow)), "{label}");
        assert!(client.get_user_precision_prediction(&committer).is_none());

        if let Some(bet_err) = expected_bet_err {
            let direct = assert_ledger_unchanged(&env, label, || {
                client.try_place_precision_prediction(&late_user, &50_0000000, &price)
            });
            assert_eq!(direct, Err(Ok(bet_err)), "{label}: direct");

            let commit = assert_ledger_unchanged(&env, label, || {
                client.try_commit_prediction(&late_user, &commit_hash, &50_0000000)
            });
            assert_eq!(commit, Err(Ok(bet_err)), "{label}: commit");
        }
    }

    // At bet_end_ledger (18): bets/commits fail with RoundEnded, reveal succeeds.
    env.ledger().with_mut(|li| li.sequence_number = 18);
    let direct = assert_ledger_unchanged(&env, "at bet_end", || {
        client.try_place_precision_prediction(&late_user, &50_0000000, &price)
    });
    assert_eq!(direct, Err(Ok(ContractError::RoundEnded)));

    let commit = assert_ledger_unchanged(&env, "at bet_end", || {
        client.try_commit_prediction(&late_user, &commit_hash, &50_0000000)
    });
    assert_eq!(commit, Err(Ok(ContractError::RoundEnded)));

    client.reveal_prediction(&committer, &price, &salt);
    let pred = client
        .get_user_precision_prediction(&committer)
        .expect("reveal at bet_end_ledger must succeed");
    assert_eq!(pred.predicted_price, price);
    assert_eq!(pred.amount, 100_0000000);

    // At end_ledger (26): reveal window is closed -> InvalidRevealWindow, no mutation.
    env.ledger().with_mut(|li| li.sequence_number = 26);
    let late_rev = assert_ledger_unchanged(&env, "at end_ledger", || {
        client.try_reveal_prediction(&late_user, &price, &salt)
    });
    assert_eq!(late_rev, Err(Ok(ContractError::InvalidRevealWindow)));

    let round = client.get_active_round().expect("round still active");
    assert_eq!(round.pool_up, 0);
    assert_eq!(round.pool_down, 0);
    assert_eq!(client.balance(&late_user), 1000_0000000);
}
