// SPDX-License-Identifier: MIT
//! Dispute-window economic griefing attacks — repeated `void_round` after `resolve_round`
//! (Issue #976).
//!
//! Models an attacker (losing bettor or uninvolved third party) who exploits the
//! permissionless `void_round` entrypoint during an open dispute window to force
//! repeated stake refunds across consecutive rounds, starving protocol fee
//! collection and insurance fund accrual.
//!
//! ## Measured economic effects
//!
//! 1. **Refund conservation** — every voided round credits participants their exact
//!    original stake (`total_refund == pool_total`, zero inflation, zero theft).
//! 2. **Fee starvation** — protocol treasury collects `0` fees on every voided round
//!    (vs. positive fees on a finalized baseline round).
//! 3. **Insurance isolation & accrual starvation** — `void_round` does **not** drain
//!    or churn the insurance fund (coverage payouts only trigger via `cancel_round`
//!    for whitelisted `InsuranceEvent` reasons), so solvency is preserved; however,
//!    because protocol fees are deferred and never collected on voided rounds,
//!    insurance fee accrual is also reduced to `0`.
//! 4. **Replay & expiry guards** — a second `void_round` on the same round and any
//!    `void_round` at or after `deadline_ledger` fail with `RoundNotCancellable`,
//!    and `finalize_round` after void fails with `NoActiveRound`.
//!
//! ## Accepted residual risk
//!
//! Because `void_round` is permissionless and requires no dispute bond or quorum,
//! a losing participant (or external griefer) can deterministically void every
//! unfavorable round whenever `dispute_ledgers > 0` at zero protocol-level stake
//! cost (paying only Soroban transaction fees). Operators should keep
//! `dispute_ledgers == 0` in production until a bonded or role-gated dispute
//! mechanism is introduced.

use super::super::config_helpers::apply_protocol_fee_bps;
use super::{emit_result, oracle_payload, setup_contract};
use crate::errors::ContractError;
use crate::types::{BetSide, InsuranceEvent, RoundArchiveStatus};
use soroban_sdk::{
    testutils::{Address as _, Ledger as _},
    vec, Address, Env,
};

/// Repeatedly resolves and voids consecutive UpDown rounds during a long dispute
/// window, comparing cumulative refunds, protocol treasury fees, and insurance
/// fund balance against a finalized control round.
#[test]
fn test_dispute_repeated_void_round_economic_grief() {
    let env = Env::default();
    let (client, contract_id, admin, _oracle) = setup_contract(&env);

    // Configure 5% protocol fee, 20% insurance fee split, 10% insurance coverage
    // for all whitelisted cancel events, and a long dispute window (50 ledgers).
    apply_protocol_fee_bps(&env, &client, Some(500u32));
    client.set_insurance_split_bps(&2_000u32);
    client.set_insurance_coverage_bps(&1_000u32);
    client.set_insurance_eligible_events(&vec![
        &env,
        InsuranceEvent::OracleOutage as u32,
        InsuranceEvent::OracleDeviation as u32,
        InsuranceEvent::FallbackRefund as u32,
    ]);
    client.set_dispute_ledgers(&50u32);

    // Seed insurance fund so we can verify void_round does not drain/churn it.
    client.mint_initial(&admin);
    let initial_insurance_seed: i128 = 100_0000000;
    client.top_up_insurance_fund(&initial_insurance_seed);
    assert_eq!(client.get_insurance_fund_balance(), initial_insurance_seed);

    let alice = Address::generate(&env);
    let bob = Address::generate(&env);
    client.mint_initial(&alice);
    client.mint_initial(&bob);

    let stake_alice: i128 = 600;
    let stake_bob: i128 = 400;
    let pot: i128 = stake_alice + stake_bob;

    // ── Control round: resolve -> let dispute window expire -> finalize ──
    let mut next_ledger: u32 = 10;
    let mut nonce: u64 = 1;
    env.ledger().with_mut(|li| {
        li.sequence_number = next_ledger;
        li.timestamp = 1_000;
    });

    client.create_round(&1_000u128, &None);
    let control_round = client.get_active_round().unwrap();
    client.place_bet(&alice, &stake_alice, &BetSide::Up);
    client.place_bet(&bob, &stake_bob, &BetSide::Down);

    env.ledger().with_mut(|li| {
        li.sequence_number = control_round.end_ledger;
        li.timestamp += 60;
    });
    client.resolve_round(&oracle_payload(
        &env,
        &contract_id,
        2_000u128,
        control_round.start_ledger,
        nonce,
    ));
    nonce += 1;

    // While inside the dispute window, fees and insurance accrual are deferred.
    assert_eq!(client.get_protocol_fee_treasury(), 0);
    assert_eq!(client.get_insurance_fund_balance(), initial_insurance_seed);
    assert_eq!(client.get_pending_winnings(&alice), 0);

    // Advance to the exact deadline: late void_round must be blocked.
    env.ledger().with_mut(|li| {
        li.sequence_number += 50;
        li.timestamp += 250;
    });
    assert_eq!(
        client.try_void_round(&control_round.round_id),
        Err(Ok(ContractError::RoundNotCancellable))
    );

    client.finalize_round(&control_round.round_id);
    let baseline_treasury_fee = client.get_protocol_fee_treasury();
    let baseline_insurance_accrual = client.get_insurance_fund_balance() - initial_insurance_seed;
    // 5% of 1_000 = 50 total fee -> 20% (10) to insurance, 80% (40) to ops treasury.
    assert_eq!(baseline_treasury_fee, 40);
    assert_eq!(baseline_insurance_accrual, 10);
    assert_eq!(client.get_pending_winnings(&alice), 950);
    assert_eq!(client.get_pending_winnings(&bob), 0);
    assert_eq!(client.claim_winnings(&alice), 950);

    // ── Adversarial grief loop: N consecutive resolve -> void_round cycles ──
    const GRIEF_ROUNDS: usize = 5;
    let treasury_before_grief = client.get_protocol_fee_treasury();
    let insurance_before_grief = client.get_insurance_fund_balance();
    let alice_bal_before = client.balance(&alice);
    let bob_bal_before = client.balance(&bob);

    let mut cumulative_refunds: i128 = 0;
    next_ledger = env.ledger().sequence() + 1;

    for i in 0..GRIEF_ROUNDS {
        env.ledger().with_mut(|li| {
            li.sequence_number = next_ledger;
            li.timestamp += 10;
        });

        client.create_round(&1_000u128, &None);
        let round = client.get_active_round().unwrap();
        client.place_bet(&alice, &stake_alice, &BetSide::Up);
        client.place_bet(&bob, &stake_bob, &BetSide::Down);

        // Resolve at end_ledger with Up winning (Bob would lose, Alice would win 950).
        env.ledger().with_mut(|li| {
            li.sequence_number = round.end_ledger;
            li.timestamp += 60;
        });
        client.resolve_round(&oracle_payload(
            &env,
            &contract_id,
            2_000u128,
            round.start_ledger,
            nonce,
        ));
        nonce += 1;

        // Griefer calls permissionless void_round at varying offsets inside the window.
        let offset = (i as u32) * 5;
        env.ledger().with_mut(|li| {
            li.sequence_number += offset;
            li.timestamp += (offset as u64) * 5;
        });
        client.void_round(&round.round_id);

        // Replay and post-void finalize guards must hold.
        assert_eq!(
            client.try_void_round(&round.round_id),
            Err(Ok(ContractError::RoundNotCancellable))
        );
        assert_eq!(
            client.try_finalize_round(&round.round_id),
            Err(Ok(ContractError::NoActiveRound))
        );
        assert_eq!(
            client.get_archived_round(&round.round_id).unwrap().status,
            RoundArchiveStatus::Voided
        );

        // Exact stake refunds; zero protocol fee; zero insurance drain or accrual.
        let alice_refund = client.claim_winnings(&alice);
        let bob_refund = client.claim_winnings(&bob);
        assert_eq!(alice_refund, stake_alice);
        assert_eq!(bob_refund, stake_bob);
        assert_eq!(alice_refund + bob_refund, pot);
        cumulative_refunds += alice_refund + bob_refund;

        assert_eq!(client.get_protocol_fee_treasury(), treasury_before_grief);
        assert_eq!(client.get_insurance_fund_balance(), insurance_before_grief);

        next_ledger = env.ledger().sequence() + 1;
    }

    // Aggregate economic measurements across the grief campaign.
    let treasury_delta = client.get_protocol_fee_treasury() - treasury_before_grief;
    let insurance_delta = client.get_insurance_fund_balance() - insurance_before_grief;
    let forgone_treasury_fees = baseline_treasury_fee * (GRIEF_ROUNDS as i128);
    let forgone_insurance_accrual = baseline_insurance_accrual * (GRIEF_ROUNDS as i128);

    assert_eq!(cumulative_refunds, pot * (GRIEF_ROUNDS as i128));
    assert_eq!(treasury_delta, 0);
    assert_eq!(insurance_delta, 0);
    assert!(forgone_treasury_fees > 0);
    assert!(forgone_insurance_accrual > 0);
    // Neither honest winner nor griefer lost principal: griefer achieved free-option
    // griefing at zero protocol-level cost while denying Alice 5 * 350 = 1_750 profit.
    assert_eq!(client.balance(&alice), alice_bal_before);
    assert_eq!(client.balance(&bob), bob_bal_before);

    emit_result(
        "dispute_repeated_void_grief",
        "pass",
        "exact stake refund conservation + no insurance drain + RoundNotCancellable replay/expiry guard",
        "permissionless unbonded void_round allows free-option griefing and fee/insurance accrual starvation while dispute_ledgers > 0 (accepted)",
        "medium",
        false,
    );
}

/// Repeatedly resolves and voids consecutive Precision rounds during an open
/// dispute window, verifying exact stake refunds, zero protocol fee collection,
/// and strict isolation of the insurance fund.
#[test]
fn test_dispute_void_round_precision_refund_and_insurance_isolation() {
    let env = Env::default();
    let (client, contract_id, admin, _oracle) = setup_contract(&env);

    apply_protocol_fee_bps(&env, &client, Some(500u32));
    client.set_insurance_split_bps(&2_000u32);
    client.set_insurance_coverage_bps(&1_000u32);
    client.set_insurance_eligible_events(&vec![
        &env,
        InsuranceEvent::OracleOutage as u32,
        InsuranceEvent::OracleDeviation as u32,
        InsuranceEvent::FallbackRefund as u32,
    ]);
    client.set_dispute_ledgers(&30u32);

    client.mint_initial(&admin);
    let insurance_seed: i128 = 50_0000000;
    client.top_up_insurance_fund(&insurance_seed);

    let alice = Address::generate(&env);
    let bob = Address::generate(&env);
    client.mint_initial(&alice);
    client.mint_initial(&bob);

    let alice_bal_before = client.balance(&alice);
    let bob_bal_before = client.balance(&bob);
    let treasury_before = client.get_protocol_fee_treasury();

    const PRECISION_GRIEF_ROUNDS: usize = 3;
    let mut next_ledger: u32 = 10;
    let mut nonce: u64 = 1;
    let mut cumulative_refunds: i128 = 0;

    for _ in 0..PRECISION_GRIEF_ROUNDS {
        env.ledger().with_mut(|li| {
            li.sequence_number = next_ledger;
            li.timestamp += 10;
        });

        client.create_round(&1_000u128, &Some(1u32));
        let round = client.get_active_round().unwrap();
        client.place_precision_prediction(&alice, &750i128, &1_050u128);
        client.place_precision_prediction(&bob, &250i128, &900u128);

        env.ledger().with_mut(|li| {
            li.sequence_number = round.end_ledger;
            li.timestamp += 60;
        });
        client.resolve_round(&oracle_payload(
            &env,
            &contract_id,
            1_050u128,
            round.start_ledger,
            nonce,
        ));
        nonce += 1;

        // Permissionless void during the open dispute window.
        client.void_round(&round.round_id);

        assert_eq!(
            client.try_void_round(&round.round_id),
            Err(Ok(ContractError::RoundNotCancellable))
        );
        assert_eq!(
            client.try_finalize_round(&round.round_id),
            Err(Ok(ContractError::NoActiveRound))
        );
        assert_eq!(
            client.get_archived_round(&round.round_id).unwrap().status,
            RoundArchiveStatus::Voided
        );

        let alice_refund = client.claim_winnings(&alice);
        let bob_refund = client.claim_winnings(&bob);
        assert_eq!(alice_refund, 750);
        assert_eq!(bob_refund, 250);
        cumulative_refunds += alice_refund + bob_refund;

        assert_eq!(client.get_protocol_fee_treasury(), treasury_before);
        assert_eq!(client.get_insurance_fund_balance(), insurance_seed);

        next_ledger = env.ledger().sequence() + 1;
    }

    assert_eq!(cumulative_refunds, 1_000 * (PRECISION_GRIEF_ROUNDS as i128));
    assert_eq!(client.balance(&alice), alice_bal_before);
    assert_eq!(client.balance(&bob), bob_bal_before);
    assert_eq!(client.get_protocol_fee_treasury(), treasury_before);
    assert_eq!(client.get_insurance_fund_balance(), insurance_seed);

    emit_result(
        "dispute_void_precision_grief",
        "pass",
        "exact precision stake refund + zero insurance drain + RoundNotCancellable",
        "permissionless unbonded void_round starves precision fees/insurance accrual during open dispute windows (accepted)",
        "medium",
        false,
    );
}
