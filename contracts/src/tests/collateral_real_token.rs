// SPDX-License-Identifier: MIT
//! RealToken collateral wiring (Issue #947).
//!
//! Stakes are pulled from the user's wallet on bet/commit, claims are paid out
//! of escrow, protocol fees are transferred to the withdrawal recipient, and a
//! rejected token transfer reverts the whole call with no state change.

use crate::contract::{VirtualTokenContract, VirtualTokenContractClient};
use crate::errors::ContractError;
use crate::oracle_committee::{CommitteePayload, FeederReport};
use crate::types::BetSide;
use soroban_sdk::{
    contract, contractimpl, symbol_short,
    testutils::{Address as _, Ledger as _},
    token::{StellarAssetClient, TokenClient},
    Address, BytesN, Env, Vec,
};

/// Token whose transfers can be switched to fail, per direction.
#[contract]
pub struct FlakyToken;

#[contractimpl]
impl FlakyToken {
    /// `mode`: 0 = accept all, 1 = reject everything, 2 = reject transfers
    /// whose `from` is `escrow` (payouts and fees).
    pub fn configure(env: Env, mode: u32, escrow: Address) {
        env.storage().instance().set(&symbol_short!("mode"), &mode);
        env.storage()
            .instance()
            .set(&symbol_short!("escrow"), &escrow);
    }

    pub fn transfer(env: Env, from: Address, _to: Address, _amount: i128) {
        let mode: u32 = env
            .storage()
            .instance()
            .get(&symbol_short!("mode"))
            .unwrap_or(0);
        let escrow: Option<Address> = env.storage().instance().get(&symbol_short!("escrow"));
        if mode == 1 || (mode == 2 && escrow == Some(from)) {
            panic!("transfer rejected");
        }
    }
}

struct Setup<'a> {
    env: Env,
    contract_id: Address,
    client: VirtualTokenContractClient<'a>,
    admin: Address,
    feeders: [Address; 2],
}

fn base<'a>() -> Setup<'a> {
    let env = Env::default();
    env.mock_all_auths();
    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);
    let admin = Address::generate(&env);
    client.initialize(&admin, &Address::generate(&env));
    let feeders = [Address::generate(&env), Address::generate(&env)];
    for feeder in feeders.iter() {
        client.set_committee_member(feeder, &1, &true);
    }
    Setup {
        env,
        contract_id,
        client,
        admin,
        feeders,
    }
}

fn sac(s: &Setup) -> Address {
    let issuer = Address::generate(&s.env);
    s.env.register_stellar_asset_contract_v2(issuer).address()
}

fn settle(s: &Setup, price: i128) {
    s.env.ledger().with_mut(|li| li.sequence_number = 12);
    let mut reports = Vec::new(&s.env);
    for feeder in s.feeders.iter() {
        reports.push_back(FeederReport {
            feeder: feeder.clone(),
            price,
            timestamp: s.env.ledger().timestamp(),
        });
    }
    s.client.resolve_round_committee(&CommitteePayload {
        reports,
        round_id: s.client.get_active_round().unwrap().start_ledger,
        nonce: 1,
        network_id: s.env.ledger().network_id(),
        contract_addr: s.contract_id.clone(),
        timestamp: s.env.ledger().timestamp(),
    });
}

#[test]
fn virtual_mode_is_the_default() {
    let s = base();
    assert_eq!(s.client.get_collateral_token(), None);
    let user = Address::generate(&s.env);
    s.client.mint_initial(&user);
    s.client.create_round(&1_0000000u128, &None);
    s.client.place_bet(&user, &100_0000000, &BetSide::Up);
    assert_eq!(
        s.client.balance(&user),
        900_0000000,
        "internal balance debited as before"
    );
}

#[test]
fn real_token_bets_escrow_tokens_and_claims_pay_them_out() {
    let s = base();
    let token = sac(&s);
    let (tokens, issuer) = (
        TokenClient::new(&s.env, &token),
        StellarAssetClient::new(&s.env, &token),
    );
    s.client.set_collateral_token(&token);
    assert_eq!(s.client.get_collateral_token(), Some(token.clone()));

    let alice = Address::generate(&s.env);
    let bob = Address::generate(&s.env);
    issuer.mint(&alice, &1_000);
    issuer.mint(&bob, &1_000);

    s.client.create_round(&1_0000000u128, &None);
    s.client.place_bet(&alice, &300, &BetSide::Up);
    s.client.place_bet(&bob, &100, &BetSide::Down);

    assert_eq!(tokens.balance(&alice), 700);
    assert_eq!(tokens.balance(&bob), 900);
    assert_eq!(
        tokens.balance(&s.contract_id),
        400,
        "stakes escrowed in the contract"
    );
    assert_eq!(
        s.client.balance(&alice),
        0,
        "internal balance is not used in RealToken mode"
    );
    let round = s.client.get_active_round().unwrap();
    assert_eq!((round.pool_up, round.pool_down), (300, 100));

    settle(&s, 1_5000000);
    assert_eq!(s.client.get_pending_winnings(&alice), 400);
    assert_eq!(s.client.claim_winnings(&alice), 400);
    assert_eq!(tokens.balance(&alice), 1_100);
    assert_eq!(tokens.balance(&s.contract_id), 0);
    assert_eq!(s.client.get_pending_winnings(&alice), 0);
    assert_eq!(
        s.client.claim_winnings(&alice),
        0,
        "second claim is a no-op"
    );
}

#[test]
fn claim_many_pays_every_user_in_tokens() {
    let s = base();
    let token = sac(&s);
    let (tokens, issuer) = (
        TokenClient::new(&s.env, &token),
        StellarAssetClient::new(&s.env, &token),
    );
    s.client.set_collateral_token(&token);
    let users = [Address::generate(&s.env), Address::generate(&s.env)];
    for user in users.iter() {
        issuer.mint(user, &500);
    }
    s.client.create_round(&1_0000000u128, &None);
    s.client.place_bet(&users[0], &200, &BetSide::Up);
    s.client.place_bet(&users[1], &200, &BetSide::Up);
    // One-sided round: both get their stake back through pending winnings.
    settle(&s, 1_5000000);

    let mut batch = Vec::new(&s.env);
    batch.push_back(users[0].clone());
    batch.push_back(users[1].clone());
    let paid = s.client.claim_many(&batch);
    assert_eq!(paid.iter().sum::<i128>(), 400);
    assert_eq!(tokens.balance(&users[0]) + tokens.balance(&users[1]), 1_000);
    assert_eq!(tokens.balance(&s.contract_id), 0);
}

#[test]
fn precision_and_commit_paths_also_lock_tokens() {
    let s = base();
    let token = sac(&s);
    let (tokens, issuer) = (
        TokenClient::new(&s.env, &token),
        StellarAssetClient::new(&s.env, &token),
    );
    s.client.set_collateral_token(&token);
    let user = Address::generate(&s.env);
    let committer = Address::generate(&s.env);
    issuer.mint(&user, &1_000);
    issuer.mint(&committer, &1_000);

    s.client.create_round(&1_0000000u128, &Some(1));
    s.client
        .place_precision_prediction(&user, &250, &1_0500000u128);
    s.client
        .commit_prediction(&committer, &BytesN::from_array(&s.env, &[7u8; 32]), &125);
    assert_eq!(tokens.balance(&user), 750);
    assert_eq!(tokens.balance(&committer), 875);
    assert_eq!(tokens.balance(&s.contract_id), 375);
}

#[test]
fn rejected_lock_reverts_the_bet_without_any_state_change() {
    let s = base();
    let token = sac(&s);
    let (tokens, issuer) = (
        TokenClient::new(&s.env, &token),
        StellarAssetClient::new(&s.env, &token),
    );
    s.client.set_collateral_token(&token);
    let poor = Address::generate(&s.env);
    issuer.mint(&poor, &10);
    s.client.create_round(&1_0000000u128, &None);

    let result = s.client.try_place_bet(&poor, &100, &BetSide::Up);
    assert_eq!(result, Err(Ok(ContractError::CollateralTransferFailed)));

    let round = s.client.get_active_round().unwrap();
    assert_eq!((round.pool_up, round.pool_down), (0, 0), "pools untouched");
    assert_eq!(
        s.client.get_user_position(&poor),
        None,
        "no position written"
    );
    assert_eq!(tokens.balance(&poor), 10);
    assert_eq!(tokens.balance(&s.contract_id), 0);
    // The same user can bet once the wallet is funded: no stale duplicate-bet marker.
    issuer.mint(&poor, &100);
    s.client.place_bet(&poor, &100, &BetSide::Up);
}

#[test]
fn rejected_payout_keeps_pending_winnings_claimable() {
    let s = base();
    let token = s.env.register(FlakyToken, ());
    let flaky = FlakyTokenClient::new(&s.env, &token);
    s.client.set_collateral_token(&token);

    let alice = Address::generate(&s.env);
    s.client.create_round(&1_0000000u128, &None);
    s.client.place_bet(&alice, &300, &BetSide::Up);
    settle(&s, 1_5000000);
    assert_eq!(s.client.get_pending_winnings(&alice), 300);

    flaky.configure(&2, &s.contract_id);
    assert_eq!(
        s.client.try_claim_winnings(&alice),
        Err(Ok(ContractError::CollateralTransferFailed))
    );
    assert_eq!(
        s.client.get_pending_winnings(&alice),
        300,
        "pending slot restored by the revert"
    );

    flaky.configure(&0, &s.contract_id);
    assert_eq!(s.client.claim_winnings(&alice), 300);
    assert_eq!(s.client.get_pending_winnings(&alice), 0);
}

#[test]
fn rejected_lock_on_a_failing_token_reverts_too() {
    let s = base();
    let token = s.env.register(FlakyToken, ());
    FlakyTokenClient::new(&s.env, &token).configure(&1, &s.contract_id);
    s.client.set_collateral_token(&token);
    let user = Address::generate(&s.env);
    s.client.create_round(&1_0000000u128, &None);
    assert_eq!(
        s.client.try_place_bet(&user, &50, &BetSide::Down),
        Err(Ok(ContractError::CollateralTransferFailed))
    );
    assert_eq!(s.client.get_active_round().unwrap().pool_down, 0);
}

#[test]
fn protocol_fee_withdrawal_transfers_tokens_and_reverts_on_failure() {
    let s = base();
    let token = s.env.register(FlakyToken, ());
    let flaky = FlakyTokenClient::new(&s.env, &token);
    s.client.set_collateral_token(&token);
    crate::tests::config_helpers::apply_protocol_fee_bps(&s.env, &s.client, Some(500));

    let (alice, bob) = (Address::generate(&s.env), Address::generate(&s.env));
    s.client.create_round(&1_0000000u128, &None);
    s.client.place_bet(&alice, &1_000, &BetSide::Up);
    s.client.place_bet(&bob, &1_000, &BetSide::Down);
    settle(&s, 1_5000000);
    let treasury = s.client.get_protocol_fee_treasury();
    assert!(treasury > 0);

    let recipient = Address::generate(&s.env);
    flaky.configure(&2, &s.contract_id);
    assert_eq!(
        s.client.try_withdraw_protocol_fee(&recipient, &treasury),
        Err(Ok(ContractError::CollateralTransferFailed))
    );
    assert_eq!(
        s.client.get_protocol_fee_treasury(),
        treasury,
        "treasury debit reverted"
    );

    flaky.configure(&0, &s.contract_id);
    assert_eq!(
        s.client.withdraw_protocol_fee(&recipient, &treasury),
        treasury
    );
    assert_eq!(s.client.get_protocol_fee_treasury(), 0);
    assert_eq!(
        s.client.balance(&recipient),
        0,
        "paid in tokens, not internal balance"
    );
}

#[test]
fn collateral_token_is_one_shot_and_only_before_the_first_round() {
    let s = base();
    let token = sac(&s);
    s.client.set_collateral_token(&token);
    assert_eq!(
        s.client
            .try_set_collateral_token(&Address::generate(&s.env)),
        Err(Ok(ContractError::CollateralModeLocked))
    );

    let late = base();
    late.client.create_round(&1_0000000u128, &None);
    assert_eq!(
        late.client
            .try_set_collateral_token(&Address::generate(&late.env)),
        Err(Ok(ContractError::CollateralModeLocked))
    );
    let _ = late.admin;
}

#[test]
fn insurance_top_up_and_withdrawal_move_tokens() {
    let s = base();
    let token = sac(&s);
    let (tokens, issuer) = (
        TokenClient::new(&s.env, &token),
        StellarAssetClient::new(&s.env, &token),
    );
    s.client.set_collateral_token(&token);
    issuer.mint(&s.admin, &1_000);

    s.client.top_up_insurance_fund(&600);
    assert_eq!(
        tokens.balance(&s.admin),
        400,
        "top-up pulled from the admin wallet"
    );
    assert_eq!(tokens.balance(&s.contract_id), 600);
    assert_eq!(s.client.get_insurance_fund_balance(), 600);
    assert_eq!(s.client.balance(&s.admin), 0, "no internal balance needed");

    let recipient = Address::generate(&s.env);
    assert_eq!(s.client.withdraw_insurance_fund(&recipient, &250), 250);
    assert_eq!(tokens.balance(&recipient), 250);
    assert_eq!(tokens.balance(&s.contract_id), 350);
    assert_eq!(s.client.get_insurance_fund_balance(), 350);
    assert_eq!(
        s.client.balance(&recipient),
        0,
        "paid in tokens, not internal balance"
    );
}

#[test]
fn rejected_insurance_transfers_revert_the_fund_update() {
    let s = base();
    let token = s.env.register(FlakyToken, ());
    let flaky = FlakyTokenClient::new(&s.env, &token);
    s.client.set_collateral_token(&token);

    flaky.configure(&1, &s.contract_id);
    assert_eq!(
        s.client.try_top_up_insurance_fund(&100),
        Err(Ok(ContractError::CollateralTransferFailed))
    );
    assert_eq!(
        s.client.get_insurance_fund_balance(),
        0,
        "fund credit reverted"
    );

    flaky.configure(&2, &s.contract_id);
    s.client.top_up_insurance_fund(&100);
    assert_eq!(s.client.get_insurance_fund_balance(), 100);
    assert_eq!(
        s.client
            .try_withdraw_insurance_fund(&Address::generate(&s.env), &100),
        Err(Ok(ContractError::CollateralTransferFailed))
    );
    assert_eq!(
        s.client.get_insurance_fund_balance(),
        100,
        "fund debit reverted"
    );
}

#[test]
fn expired_pending_winnings_are_reclaimed_in_tokens() {
    let s = base();
    let token = sac(&s);
    let (tokens, issuer) = (
        TokenClient::new(&s.env, &token),
        StellarAssetClient::new(&s.env, &token),
    );
    s.client.set_collateral_token(&token);
    crate::tests::config_helpers::apply_pending_winnings_expiry(&s.env, &s.client, 500);

    // Escrowed tokens backing an unclaimed pending balance.
    let user = Address::generate(&s.env);
    issuer.mint(&s.contract_id, &700);
    let written_at = s.env.ledger().sequence();
    s.env.as_contract(&s.contract_id, || {
        s.env.storage().persistent().set(
            &crate::types::DataKey::PendingWinnings(user.clone()),
            &700i128,
        );
        s.env.storage().persistent().set(
            &crate::types::PendingWinningsUpdatedAtKey(user.clone()),
            &written_at,
        );
    });
    s.env
        .ledger()
        .with_mut(|li| li.sequence_number = written_at + 501);

    assert_eq!(s.client.reclaim_expired_pending_winnings(&user), 700);
    assert_eq!(
        tokens.balance(&s.admin),
        700,
        "reclaimed funds paid to the admin in tokens"
    );
    assert_eq!(tokens.balance(&s.contract_id), 0);
    assert_eq!(s.client.balance(&s.admin), 0);
    assert_eq!(s.client.get_pending_winnings(&user), 0);
}
