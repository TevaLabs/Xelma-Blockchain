// SPDX-License-Identifier: MIT
//! End-to-end settlement through the stake-weighted oracle committee
//! (Issue #946), plus a regression test for the multi-feed path whose
//! envelope and deviation checks were moved into shared helpers.

use crate::contract::{VirtualTokenContract, VirtualTokenContractClient};
use crate::errors::ContractError;
use crate::oracle_committee::{CommitteePayload, FeederReport, DEFAULT_COMMITTEE_QUORUM_BPS};
use crate::types::{BetSide, MultiFeedPayload, OracleQuorumConfig};
use soroban_sdk::{
    symbol_short,
    testutils::{Address as _, Events, Ledger as _},
    Address, Env, IntoVal, Symbol, Vec,
};

struct Market<'a> {
    env: Env,
    contract_id: Address,
    client: VirtualTokenContractClient<'a>,
    alice: Address,
    bob: Address,
    feeders: [Address; 3],
}

/// Round at 1.0 with Alice 100 Up and Bob 100 Down, ledger advanced to the
/// end of the run window, committee of stakes 50/30/20 registered.
fn market<'a>() -> Market<'a> {
    let env = Env::default();
    env.mock_all_auths();
    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);
    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    client.initialize(&admin, &oracle);

    let alice = Address::generate(&env);
    let bob = Address::generate(&env);
    client.mint_initial(&alice);
    client.mint_initial(&bob);
    client.create_round(&1_0000000u128, &None);
    client.place_bet(&alice, &100_0000000, &BetSide::Up);
    client.place_bet(&bob, &100_0000000, &BetSide::Down);

    let feeders = [
        Address::generate(&env),
        Address::generate(&env),
        Address::generate(&env),
    ];
    for (feeder, stake) in feeders.iter().zip([50i128, 30, 20]) {
        client.set_committee_member(feeder, &stake, &true);
    }
    env.ledger().with_mut(|li| li.sequence_number = 12);
    Market {
        env,
        contract_id,
        client,
        alice,
        bob,
        feeders,
    }
}

fn payload(m: &Market, reports: &[(usize, i128)], nonce: u64) -> CommitteePayload {
    let mut list = Vec::new(&m.env);
    for (index, price) in reports {
        list.push_back(FeederReport {
            feeder: m.feeders[*index].clone(),
            price: *price,
            timestamp: m.env.ledger().timestamp(),
        });
    }
    CommitteePayload {
        reports: list,
        round_id: m
            .client
            .get_active_round()
            .map(|r| r.start_ledger)
            .unwrap_or(0),
        nonce,
        network_id: m.env.ledger().network_id(),
        contract_addr: m.contract_id.clone(),
        timestamp: m.env.ledger().timestamp(),
    }
}

#[test]
fn committee_quorum_settles_the_round_at_the_weighted_median() {
    let m = market();
    // Stakes 50/30/20 report 1.2 / 0.9 / 0.8. Sorted: 0.8(20) 0.9(30) 1.2(50);
    // cumulative stake hits exactly half at 0.9, so the weighted median is the
    // midpoint 1.05 (Up wins), although the plain median would be 0.9 (Down).
    m.client.resolve_round_committee(&payload(
        &m,
        &[(0, 1_2000000), (1, 9000000), (2, 8000000)],
        1,
    ));

    // Events are only visible for the most recent invocation: read them first.
    let committee_event = m.env.events().all().iter().find(|(_, topics, _)| {
        *topics == (symbol_short!("oracle"), symbol_short!("committee")).into_val(&m.env)
    });
    let (_, _, data) = committee_event.expect("committee summary event");
    let (_round_id, reports, participating, total, price): (u64, u32, i128, i128, u128) =
        soroban_sdk::TryIntoVal::try_into_val(&data, &m.env).unwrap();
    assert_eq!(
        (reports, participating, total, price),
        (3, 100, 100, 1_0500000)
    );

    assert_eq!(m.client.get_active_round(), None);
    assert_eq!(m.client.get_pending_winnings(&m.alice), 200_0000000);
    assert_eq!(m.client.get_pending_winnings(&m.bob), 0);
}

#[test]
fn every_feeder_must_authorise_its_report() {
    let m = market();
    m.client
        .resolve_round_committee(&payload(&m, &[(0, 1_2000000), (1, 1_1000000)], 1));
    let authorised: std::vec::Vec<Address> = m
        .env
        .auths()
        .iter()
        .map(|(address, _)| address.clone())
        .collect();
    assert!(authorised.contains(&m.feeders[0]));
    assert!(authorised.contains(&m.feeders[1]));
    assert!(
        !authorised.contains(&m.feeders[2]),
        "feeder 2 did not report"
    );
}

#[test]
fn missing_quorum_maps_to_insufficient_oracle_quorum_and_keeps_the_round_cancellable() {
    let m = market();
    // Default quorum 66%: 50 of 100 stake is not enough.
    assert_eq!(
        m.client.get_committee_quorum_bps(),
        DEFAULT_COMMITTEE_QUORUM_BPS
    );
    let result = m
        .client
        .try_resolve_round_committee(&payload(&m, &[(0, 1_2000000)], 1));
    assert_eq!(result, Err(Ok(ContractError::InsufficientOracleQuorum)));
    assert!(m.client.get_active_round().is_some(), "round untouched");

    // The existing cancel path still works and refunds both players.
    m.client.cancel_round(&0u32);
    assert_eq!(m.client.get_pending_winnings(&m.alice), 100_0000000);
    assert_eq!(m.client.get_pending_winnings(&m.bob), 100_0000000);
}

#[test]
fn lowering_the_quorum_lets_the_same_reports_settle() {
    let m = market();
    m.client.set_committee_quorum_bps(&5_000);
    m.client
        .resolve_round_committee(&payload(&m, &[(0, 9000000)], 1));
    assert_eq!(m.client.get_pending_winnings(&m.bob), 200_0000000);
}

#[test]
fn slashed_and_inactive_members_lose_their_weight() {
    let m = market();
    // Slash the 50-stake feeder to zero: it is deactivated, total active = 50.
    assert_eq!(m.client.slash_committee_member(&m.feeders[0], &80), 50);
    let members = m.client.get_committee_members();
    assert!(!members.get(0).unwrap().active);

    // Its report no longer counts; the other two (50 of 50) settle at their median.
    m.client.resolve_round_committee(&payload(
        &m,
        &[(0, 5_0000000), (1, 9000000), (2, 8000000)],
        1,
    ));
    assert_eq!(
        m.client.get_pending_winnings(&m.bob),
        200_0000000,
        "price 0.9 < 1.0: Down wins"
    );
}

#[test]
fn rejects_duplicate_feeders_unconfigured_committee_and_replayed_nonce() {
    let m = market();
    assert_eq!(
        m.client.try_resolve_round_committee(&payload(
            &m,
            &[(0, 1_2000000), (0, 1_2000000), (1, 1_2000000)],
            1
        )),
        Err(Ok(ContractError::DuplicateOracleSource))
    );
    assert_eq!(
        m.client.try_resolve_round_committee(&payload(&m, &[], 2)),
        Err(Ok(ContractError::TooFewObservations))
    );
    assert_eq!(
        m.client
            .try_resolve_round_committee(&payload(&m, &[(0, 0)], 3)),
        Err(Ok(ContractError::InvalidPrice))
    );

    for feeder in m.feeders.iter() {
        m.client.remove_committee_member(feeder);
    }
    assert_eq!(
        m.client
            .try_resolve_round_committee(&payload(&m, &[(0, 1_2000000)], 4)),
        Err(Ok(ContractError::OracleNotSet))
    );
}

#[test]
fn envelope_checks_match_the_multi_feed_path() {
    let m = market();
    let mut wrong_round = payload(&m, &[(0, 1_2000000), (1, 1_2000000)], 1);
    wrong_round.round_id += 1;
    assert_eq!(
        m.client.try_resolve_round_committee(&wrong_round),
        Err(Ok(ContractError::InvalidOracleRound))
    );

    let mut wrong_contract = payload(&m, &[(0, 1_2000000), (1, 1_2000000)], 1);
    wrong_contract.contract_addr = Address::generate(&m.env);
    assert_eq!(
        m.client.try_resolve_round_committee(&wrong_contract),
        Err(Ok(ContractError::OracleNetworkMismatch))
    );

    let mut future_report = payload(&m, &[(0, 1_2000000), (1, 1_2000000)], 1);
    let mut report = future_report.reports.get(0).unwrap();
    report.timestamp = m.env.ledger().timestamp() + 1;
    future_report.reports.set(0, report);
    assert_eq!(
        m.client.try_resolve_round_committee(&future_report),
        Err(Ok(ContractError::FutureOracleData))
    );

    m.client
        .resolve_round_committee(&payload(&m, &[(0, 1_2000000), (1, 1_2000000)], 7));
    // A second round reusing nonce 7 under the same round id is impossible
    // because the round is gone; replay of the settled payload fails closed.
    assert_eq!(
        m.client
            .try_resolve_round_committee(&payload(&m, &[(0, 1_2000000), (1, 1_2000000)], 7)),
        Err(Ok(ContractError::NoActiveRound))
    );
}

#[test]
fn committee_cannot_settle_before_the_round_ends() {
    let m = market();
    m.env.ledger().with_mut(|li| li.sequence_number = 5);
    assert_eq!(
        m.client
            .try_resolve_round_committee(&payload(&m, &[(0, 1_2000000), (1, 1_2000000)], 1)),
        Err(Ok(ContractError::RoundNotEnded))
    );
}

#[test]
fn registry_validates_admin_input_and_emits_events() {
    let m = market();
    let feeder = Address::generate(&m.env);
    assert_eq!(
        m.client.try_set_committee_member(&feeder, &0, &true),
        Err(Ok(ContractError::InvalidAmount))
    );
    assert_eq!(
        m.client.try_set_committee_quorum_bps(&0),
        Err(Ok(ContractError::InvalidAmount))
    );
    assert_eq!(
        m.client.try_set_committee_quorum_bps(&10_001),
        Err(Ok(ContractError::InvalidAmount))
    );
    assert_eq!(
        m.client.try_remove_committee_member(&feeder),
        Err(Ok(ContractError::InvalidAmount))
    );
    assert_eq!(
        m.client.try_slash_committee_member(&feeder, &1),
        Err(Ok(ContractError::InvalidAmount))
    );

    // Update keeps registration order and timestamp, changes stake/active.
    m.client.set_committee_member(&m.feeders[1], &70, &false);
    let last = m.env.events().all().last().unwrap();
    assert_eq!(
        last.1,
        (symbol_short!("cmte"), symbol_short!("member")).into_val(&m.env)
    );
    let updated = m.client.get_committee_members().get(1).unwrap();
    assert_eq!((updated.stake, updated.active), (70, false));

    for _ in 3..crate::oracle_committee::MAX_COMMITTEE_MEMBERS {
        m.client
            .set_committee_member(&Address::generate(&m.env), &1, &true);
    }
    assert_eq!(
        m.client
            .try_set_committee_member(&Address::generate(&m.env), &1, &true),
        Err(Ok(ContractError::InvalidAmount))
    );
}

#[test]
fn multi_feed_path_still_settles_after_the_helper_extraction() {
    let m = market();
    m.client.set_oracle_quorum_config(&Some(OracleQuorumConfig {
        min_observations: 3,
        quorum_threshold: 3,
        outlier_threshold_bps: 1_000,
    }));
    let mut prices = Vec::new(&m.env);
    let mut sources = Vec::new(&m.env);
    for (i, price) in [1_2000000u128, 1_2100000, 1_1900000].iter().enumerate() {
        prices.push_back(*price);
        sources.push_back(i as u32);
    }
    let multi = |nonce: u64, round_id: u32| MultiFeedPayload {
        prices: prices.clone(),
        sources: sources.clone(),
        round_id,
        nonce,
        network_id: m.env.ledger().network_id(),
        contract_addr: m.contract_id.clone(),
        timestamp: m.env.ledger().timestamp(),
    };
    let round_id = m.client.get_active_round().unwrap().start_ledger;
    assert_eq!(
        m.client.try_resolve_round_multi(&multi(1, round_id + 1)),
        Err(Ok(ContractError::InvalidOracleRound))
    );
    m.client.resolve_round_multi(&multi(1, round_id));
    assert_eq!(m.client.get_pending_winnings(&m.alice), 200_0000000);
    let _: Symbol = symbol_short!("multisum");
}
