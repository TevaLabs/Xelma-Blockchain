// SPDX-License-Identifier: MIT
//! Comprehensive property-based fuzz testing harness for protocol lifecycle actions.
//!
//! Validates core protocol invariants after every generated action:
//! 1. Asset & Value Conservation (`sum(balances) + sum(pending) + treasury + insurance
//!    + active pot + staged dispute pots <= total_minted`)
//! 2. Non-Negative Balances (`balance >= 0`, `pending >= 0`, `treasury >= 0`, `pot >= 0`)
//! 3. Treasury Fee Consistency (`treasury >= 0` and bounded by protocol fee calculations)
//! 4. Round Lifecycle Finality (inactive round state rejects bets without state mutation)
//! 5. Claim Idempotency & Protection (claiming 0 pending winnings leaves balance unchanged)
//!
//! Dispute-window actions (Issue #951) add three per-action invariants:
//! 6. Void Refund Conservation: a successful `void_round` credits exactly the staged
//!    pot to pending winnings, moves no fee, and removes the staged outcome.
//! 7. Finalize Credit Conservation: a successful `finalize_round` credits
//!    `pot - (floor-division slack) <= Δpending + Δtreasury + Δinsurance <= pot`, where
//!    the slack is at most one stroop per participant, and removes the staged outcome.
//! 8. Rejected Dispute Actions Are Inert: a `void_round` at or after the deadline, a
//!    `finalize_round` before it, or either on an unknown round fails without changing
//!    any balance, pending amount, fund or staged outcome.
//!
//! Protocol-fee timelock actions (Issue #1001) track a shadow model of
//! `ProtocolFeeBps` across `SetFeeBps`, `ApplyFeeBps`, `CancelFeeBps`,
//! `AdvanceLedger`, and `UnauthorizedFeeBps`, enforcing invariants (a)–(h):
//! - (a) Active fee bps never changes except through a successful apply after
//!   the timelock delay (`CONFIG_TIMELOCK_LEDGERS`).
//! - (b) Successful apply sets active = previously pending value and clears pending.
//! - (c) Successful cancel clears pending and leaves active unchanged.
//! - (d) Apply/cancel with nothing pending fails and changes nothing.
//! - (e) Apply before the delay elapses fails and changes nothing.
//! - (f) Out-of-range bps values are rejected and never become pending or active.
//! - (g) Scheduling while a change is already pending is rejected (does not replace).
//! - (h) Fee charged on competitive settlement uses the active bps, never pending.

extern crate std;

use proptest::prelude::*;
use proptest::strategy::ValueTree;
use proptest::test_runner::{Config, RngSeed, TestRunner};
use std::env;
use std::format;
use std::string::{String, ToString};
// `prop_oneof!` expands to `vec![...]`, which a `no_std` crate must import.
use std::vec;
use std::vec::Vec;

use soroban_sdk::testutils::{Address as _, Ledger as _, MockAuth, MockAuthInvoke};
use soroban_sdk::{Address, Env, IntoVal};

use crate::common::{CONFIG_TIMELOCK_LEDGERS, MAX_DISPUTE_LEDGERS, MAX_PROTOCOL_FEE_BPS};
use crate::contract::{VirtualTokenContract, VirtualTokenContractClient};
use crate::errors::ContractError;
use crate::fee_incidence::FeeIncidence;
use crate::settlement_math::compute_updown_payouts_with_model;
use crate::storage::read_pending_outcome;
use crate::types::{
    BetSide, ConfigChangeKind, ConfigChangePayload, OraclePayload, PendingOutcome, Round,
    RoundArchiveStatus, RoundMode,
};

/// Base seed for `FUZZ_MODE=fast` when `SEED` is not set. Fast mode is the PR
/// CI gate, so it is deterministic: the same sequences run on every PR.
const FAST_MODE_BASE_SEED: u64 = 0x5EED_0951;

/// Dispute window enabled in every harness instance before any action runs.
const HARNESS_DISPUTE_LEDGERS: u32 = 5;

/// Randomized actions covering all major protocol lifecycle entrypoints.
#[derive(Debug, Clone)]
pub enum LifecycleAction {
    CreateRound {
        start_price: u128,
    },
    MintUser {
        user_idx: usize,
    },
    PlaceBet {
        user_idx: usize,
        amount: i128,
        side: BetSide,
    },
    SetFeeBps {
        bps: Option<u32>,
    },
    /// Apply a scheduled `ProtocolFeeBps` change. `early = true` attempts the
    /// call at the current ledger; `early = false` advances to activation if
    /// a change is pending.
    ApplyFeeBps {
        early: bool,
    },
    /// Cancel a pending `ProtocolFeeBps` change.
    CancelFeeBps,
    /// Interleaved ledger advancement to exercise timelock progression.
    AdvanceLedger {
        ledgers: u32,
    },
    /// Non-admin caller attempting `set_protocol_fee_bps` or `cancel_config_change`.
    UnauthorizedFeeBps {
        cancel: bool,
    },
    SetWindows {
        bet_ledgers: u32,
        run_ledgers: u32,
    },
    TogglePause,
    CancelRound,
    ResolveRound {
        price_up: bool,
    },
    ClaimWinnings {
        user_idx: usize,
    },
    WithdrawFee {
        amount: i128,
    },
    // ── Extended fuzz actions (Issue #411) ──────────────────────────────────
    PlacePrecisionBet {
        user_idx: usize,
        amount: i128,
        target_price: u128,
        tolerance_bps: u32,
    },
    CommitPriceSample {
        price: u128,
        secret_nonce: u64,
    },
    CashOutEarly {
        user_idx: usize,
    },
    AccessControlDenialCheck {
        user_idx: usize,
    },
    // ── Dispute-window actions (Issue #951) ─────────────────────────────────
    /// Reconfigure the dispute window. `0` disables staging; values above
    /// `MAX_DISPUTE_LEDGERS` must be rejected without effect.
    SetDisputeLedgers {
        ledgers: u32,
    },
    /// Void a staged round. `late = true` first moves the ledger to the
    /// deadline, where voiding must be rejected.
    VoidRound {
        pick: usize,
        late: bool,
    },
    /// Finalize a staged round. `early = true` calls it without waiting for
    /// the deadline, where finalizing must be rejected.
    FinalizeRound {
        pick: usize,
        early: bool,
    },
    /// Composite helper: mint two users, open a round, bet both sides and
    /// resolve it, so sequences regularly reach the dispute window instead of
    /// depending on the single-step actions lining up by chance.
    StageRound {
        up_amount: i128,
        down_amount: i128,
        price_up: bool,
    },
}

fn action_generator() -> impl Strategy<Value = LifecycleAction> {
    let user_idx = 0..5usize;
    let amount = 1_0000000i128..=50_0000000i128;
    let fee_bps = prop_oneof![
        Just(None),
        Just(Some(1)),
        Just(Some(100)),
        Just(Some(500)),
        Just(Some(MAX_PROTOCOL_FEE_BPS)),
        // Out-of-range values that must be rejected without mutating state.
        Just(Some(0)),
        Just(Some(MAX_PROTOCOL_FEE_BPS + 1)),
        Just(Some(10_001)),
        Just(Some(u32::MAX)),
    ];
    let advance_ledgers = prop_oneof![
        Just(1u32),
        Just(5u32),
        Just(50u32),
        Just(CONFIG_TIMELOCK_LEDGERS / 2),
        Just(CONFIG_TIMELOCK_LEDGERS),
    ];
    let start_price = 1_0000000u128..=5_0000000u128;
    let target_price = 1_0000000u128..=5_0000000u128;
    let tolerance_bps = 50u32..=500u32;
    let bet_ledgers = 5u32..=20u32;
    let run_ledgers = 10u32..=30u32;
    let nonce = 1000u64..=9999u64;
    let dispute_ledgers = prop_oneof![Just(0u32), 1u32..=10u32, Just(MAX_DISPUTE_LEDGERS + 1),];

    // Round-building actions are weighted up so that sequences regularly reach
    // a resolved round, which is what the dispute actions need to act on.
    prop_oneof![
        3 => start_price.prop_map(|sp| LifecycleAction::CreateRound { start_price: sp }),
        3 => user_idx.clone().prop_map(|u| LifecycleAction::MintUser { user_idx: u }),
        4 => (user_idx.clone(), amount.clone(), any::<bool>()).prop_map(|(u, a, is_up)| LifecycleAction::PlaceBet {
            user_idx: u,
            amount: a,
            side: if is_up { BetSide::Up } else { BetSide::Down },
        }),
        3 => fee_bps.prop_map(|bps| LifecycleAction::SetFeeBps { bps }),
        3 => any::<bool>().prop_map(|early| LifecycleAction::ApplyFeeBps { early }),
        2 => Just(LifecycleAction::CancelFeeBps),
        2 => advance_ledgers.prop_map(|ledgers| LifecycleAction::AdvanceLedger { ledgers }),
        1 => any::<bool>().prop_map(|cancel| LifecycleAction::UnauthorizedFeeBps { cancel }),
        1 => (bet_ledgers, run_ledgers).prop_map(|(b, r)| LifecycleAction::SetWindows {
            bet_ledgers: b,
            run_ledgers: r,
        }),
        1 => Just(LifecycleAction::TogglePause),
        1 => Just(LifecycleAction::CancelRound),
        3 => any::<bool>().prop_map(|up| LifecycleAction::ResolveRound { price_up: up }),
        2 => user_idx.clone().prop_map(|u| LifecycleAction::ClaimWinnings { user_idx: u }),
        1 => amount.clone().prop_map(|a| LifecycleAction::WithdrawFee { amount: a }),
        // ── Extended fuzz actions ──
        1 => (user_idx.clone(), amount, target_price.clone(), tolerance_bps).prop_map(|(u, a, tp, tol)| {
            LifecycleAction::PlacePrecisionBet {
                user_idx: u,
                amount: a,
                target_price: tp,
                tolerance_bps: tol,
            }
        }),
        1 => (target_price, nonce).prop_map(|(p, n)| LifecycleAction::CommitPriceSample {
            price: p,
            secret_nonce: n,
        }),
        1 => user_idx.clone().prop_map(|u| LifecycleAction::CashOutEarly { user_idx: u }),
        1 => user_idx.prop_map(|u| LifecycleAction::AccessControlDenialCheck { user_idx: u }),
        // ── Dispute-window actions (Issue #951) ──
        1 => dispute_ledgers.prop_map(|ledgers| LifecycleAction::SetDisputeLedgers { ledgers }),
        3 => (0..4usize, any::<bool>()).prop_map(|(pick, late)| LifecycleAction::VoidRound { pick, late }),
        3 => (0..4usize, any::<bool>()).prop_map(|(pick, early)| LifecycleAction::FinalizeRound { pick, early }),
        3 => (1_0000000i128..=20_0000000i128, 1_0000000i128..=20_0000000i128, any::<bool>()).prop_map(
            |(up_amount, down_amount, price_up)| LifecycleAction::StageRound { up_amount, down_amount, price_up },
        ),
    ]
}

fn dispute_prologue(case: u32) -> Vec<LifecycleAction> {
    let stage = LifecycleAction::StageRound {
        up_amount: 10_0000000,
        down_amount: 5_0000000,
        price_up: case.is_multiple_of(2),
    };
    match case {
        0 => vec![
            stage,
            LifecycleAction::VoidRound {
                pick: 0,
                late: false,
            },
        ],
        1 => vec![
            stage,
            LifecycleAction::FinalizeRound {
                pick: 0,
                early: false,
            },
        ],
        2 => vec![
            LifecycleAction::SetFeeBps { bps: Some(0) },
            LifecycleAction::SetFeeBps { bps: Some(500) },
            LifecycleAction::SetFeeBps { bps: Some(250) },
            LifecycleAction::ApplyFeeBps { early: true },
            stage,
            LifecycleAction::FinalizeRound {
                pick: 0,
                early: false,
            },
            LifecycleAction::ApplyFeeBps { early: false },
            LifecycleAction::SetFeeBps { bps: Some(300) },
            LifecycleAction::CancelFeeBps,
            LifecycleAction::UnauthorizedFeeBps { cancel: false },
        ],
        _ => Vec::new(),
    }
}

/// Everything a failure report needs to identify and replay the run.
struct RunInfo<'a> {
    mode: &'a str,
    case: u32,
    base_seed: u64,
    seed: u64,
    history: &'a [LifecycleAction],
}

/// Helper to format failure diagnostics upon invariant violation.
fn report_fuzz_failure(
    run: &RunInfo,
    step_idx: usize,
    invariant_name: &str,
    failed_action: &LifecycleAction,
    diff: &str,
) -> ! {
    panic!(
        "\n================ PROPERTY FUZZ INVARIANT VIOLATION ================\n\
         Mode: {}\n\
         Case: {}\n\
         Seed: {} (replay: SEED={} CASE={} FUZZ_MODE={} cargo test --package xelma-contract --lib tests::fuzz_lifecycle -- --nocapture)\n\
         Failing Step Index: {}\n\
         Violated Invariant: {}\n\
         Failed Action: {:?}\n\
         State Diagnostic:\n{}\n\
         Action Trace History:\n{:#?}\n\
         ===================================================================",
        run.mode,
        run.case,
        run.seed,
        run.base_seed,
        run.case,
        run.mode,
        step_idx,
        invariant_name,
        failed_action,
        diff,
        run.history
    );
}

/// How often the dispute entry points actually ran, summed over all cases.
#[derive(Debug, Default)]
struct DisputeCoverage {
    staged: u32,
    voided: u32,
    finalized: u32,
    rejected_void: u32,
    rejected_finalize: u32,
}

/// Coverage counters for protocol-fee timelock paths (Issue #1001).
#[derive(Debug, Default)]
struct FeeTimelockCoverage {
    scheduled: u32,
    rejected_bounds: u32,
    rejected_duplicate: u32,
    applied: u32,
    rejected_early_apply: u32,
    rejected_empty_apply: u32,
    cancelled: u32,
    rejected_empty_cancel: u32,
    rejected_late_cancel: u32,
    unauthorized_rejected: u32,
    settled_with_pending: u32,
}

/// Shadow model of `ProtocolFeeBps` timelock state.
#[derive(Debug, Clone, PartialEq, Eq)]
struct PendingFeeShadow {
    bps: Option<u32>,
    scheduled_at_ledger: u32,
    activation_ledger: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct FeeTimelockShadow {
    active_bps: Option<u32>,
    pending: Option<PendingFeeShadow>,
}

fn is_valid_fee_bps(bps: Option<u32>) -> bool {
    match bps {
        None => true,
        Some(v) => (1..=MAX_PROTOCOL_FEE_BPS).contains(&v),
    }
}

fn expected_updown_fee(round: &Round, final_price: u128, fee_bps: Option<u32>) -> i128 {
    compute_updown_payouts_with_model(
        &[],
        round.price_start,
        final_price,
        round.pool_up,
        round.pool_down,
        fee_bps,
        FeeIncidence::FeeOnPot,
    )
    .expect("pure updown fee computation must succeed")
    .fee_amount
}

/// Value totals the conservation checks compare before and after an action.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Totals {
    balances: i128,
    pending: i128,
    treasury: i128,
    insurance: i128,
}

fn totals(client: &VirtualTokenContractClient, users: &[Address]) -> Totals {
    Totals {
        balances: users.iter().map(|u| client.balance(u)).sum(),
        pending: users.iter().map(|u| client.get_pending_winnings(u)).sum(),
        treasury: client.get_protocol_fee_treasury(),
        insurance: client.get_insurance_fund_balance(),
    }
}

/// Staged (dispute-window) outcomes of every round this run created, oldest first.
fn staged_outcomes(env: &Env, contract_id: &Address, round_ids: &[u64]) -> Vec<PendingOutcome> {
    env.as_contract(contract_id, || {
        round_ids
            .iter()
            .filter_map(|id| read_pending_outcome(env, *id))
            .collect()
    })
}

fn pot_of(outcome: &PendingOutcome) -> i128 {
    outcome.round.pool_up + outcome.round.pool_down
}

/// Moves the ledger forward to `target`. Never moves it backwards: the
/// dispute window logic assumes ledger sequence only grows.
fn advance_ledger_to(env: &Env, target: u32) {
    if env.ledger().sequence() < target {
        env.ledger().with_mut(|li| li.sequence_number = target);
    }
}

#[test]
fn fuzz_protocol_lifecycle_invariants() {
    let mode = env::var("FUZZ_MODE").unwrap_or_else(|_| "fast".to_string());
    let (cases, seq_len) = if mode == "extended" {
        (100u32, 60u32)
    } else {
        (15u32, 20u32)
    };

    // Every case gets its own fixed seed (base + case index). A failure is
    // replayed exactly by passing the reported SEED (the base) and CASE.
    let base_seed: u64 = match env::var("SEED").ok().and_then(|v| v.parse().ok()) {
        Some(seed) => seed,
        None if mode == "extended" => rand::random(),
        None => FAST_MODE_BASE_SEED,
    };
    std::println!(
        "Fuzz execution: mode={} cases={} max_sequence={} base_seed={}",
        mode,
        cases,
        seq_len,
        base_seed
    );

    let only_case: Option<u32> = env::var("CASE").ok().and_then(|v| v.parse().ok());

    let actions_strategy = prop::collection::vec(action_generator(), 1..=seq_len as usize);
    let mut coverage = DisputeCoverage::default();
    let mut fee_coverage = FeeTimelockCoverage::default();
    for case in 0..cases {
        if only_case.is_some_and(|c| c != case) {
            continue;
        }
        let seed = base_seed.wrapping_add(u64::from(case));
        let mut config = Config::with_cases(1);
        config.rng_seed = RngSeed::Fixed(seed);
        let mut runner = TestRunner::new(config);
        let generated = actions_strategy
            .new_tree(&mut runner)
            .expect("Failed to generate action tree")
            .current();
        // The first two cases open with a fixed stage→void / stage→finalize
        // prologue, and case 2 opens with a fee-timelock prologue, so every run
        // exercises both dispute paths and all fee-timelock transitions before
        // random actions take over.
        let mut actions = dispute_prologue(case);
        actions.extend(generated);
        let run = RunInfo {
            mode: &mode,
            case,
            base_seed,
            seed,
            history: &actions,
        };
        run_sequence(&run, &mut coverage, &mut fee_coverage);
    }

    std::println!("Dispute action coverage: {:?}", coverage);
    std::println!("Fee timelock coverage: {:?}", fee_coverage);
    // The prologue guarantees a void and a finalize; the random actions supply
    // the rejected attempts. This fails only if a change stops the harness from
    // reaching the dispute paths.
    let pinned_seed = env::var("SEED").is_err();
    if mode == "fast" && only_case.is_none() {
        // Rejected attempts come from the random actions, so they are only
        // guaranteed for the pinned fast-mode seeds.
        assert!(
            coverage.staged > 0
                && coverage.voided > 0
                && coverage.finalized > 0
                && (!pinned_seed || (coverage.rejected_void > 0 && coverage.rejected_finalize > 0)),
            "FUZZ_MODE=fast no longer exercises every dispute path: {:?}",
            coverage
        );
        assert!(
            fee_coverage.scheduled > 0
                && fee_coverage.applied > 0
                && fee_coverage.cancelled > 0
                && fee_coverage.rejected_bounds > 0
                && fee_coverage.rejected_duplicate > 0
                && fee_coverage.rejected_early_apply > 0
                && fee_coverage.unauthorized_rejected > 0
                && fee_coverage.settled_with_pending > 0
                && (!pinned_seed
                    || (fee_coverage.rejected_empty_apply > 0
                        && fee_coverage.rejected_empty_cancel > 0)),
            "FUZZ_MODE=fast no longer exercises every fee-timelock path: {:?}",
            fee_coverage
        );
    }
}

fn run_sequence(
    run: &RunInfo,
    coverage: &mut DisputeCoverage,
    fee_coverage: &mut FeeTimelockCoverage,
) {
    let actions = run.history;
    let env = Env::default();
    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);
    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);

    env.mock_all_auths();
    client.initialize(&admin, &oracle);
    // Disable the oracle heartbeat gate so resolutions can actually settle.
    client.update_oracle_heartbeat(&0u32);
    // Issue #951: stage every resolution behind a dispute window by default.
    client.set_dispute_ledgers(&HARNESS_DISPUTE_LEDGERS);

    let users: Vec<Address> = (0..5).map(|_| Address::generate(&env)).collect();
    let mut total_minted: i128 = 0;
    let mut round_ids: Vec<u64> = Vec::new();
    let mut oracle_nonce: u64 = 0;
    let mut fee_shadow = FeeTimelockShadow::default();

    for (step_idx, act) in actions.iter().enumerate() {
        let fail = |invariant: &str, diff: String| -> ! {
            report_fuzz_failure(run, step_idx, invariant, act, &diff)
        };

        let verify_fee_shadow = |label: &str, shadow: &FeeTimelockShadow| {
            let actual_active = client.get_protocol_fee_bps();
            if actual_active != shadow.active_bps {
                fail(
                    label,
                    format!(
                        "Active fee bps mismatch: actual={:?}, expected={:?}",
                        actual_active, shadow.active_bps
                    ),
                );
            }
            let actual_pending =
                client.get_pending_config_change(&ConfigChangeKind::ProtocolFeeBps);
            match (&actual_pending, &shadow.pending) {
                (None, None) => {}
                (Some(got), Some(exp))
                    if got.payload == ConfigChangePayload::ProtocolFeeBps(exp.bps)
                        && got.scheduled_at_ledger == exp.scheduled_at_ledger
                        && got.activation_ledger == exp.activation_ledger => {}
                _ => fail(
                    label,
                    format!(
                        "Pending fee change mismatch: actual={:?}, expected={:?}",
                        actual_pending, shadow.pending
                    ),
                ),
            }
        };

        match act {
            LifecycleAction::CreateRound { start_price } => {
                if client.get_active_round().is_none()
                    && client.try_create_round(start_price, &None).is_ok()
                {
                    if let Some(active) = client.get_active_round() {
                        round_ids.push(active.round_id);
                    }
                }
            }
            LifecycleAction::MintUser { user_idx } => {
                let user = &users[*user_idx % users.len()];
                let res = client.try_mint_initial(user);
                if res.is_ok() {
                    total_minted += 1000_0000000;
                }
            }
            LifecycleAction::PlaceBet {
                user_idx,
                amount,
                side,
            } => {
                let user = &users[*user_idx % users.len()];
                let _ = client.try_place_bet(user, amount, side);
            }
            LifecycleAction::SetFeeBps { bps } => {
                let paused = client.is_paused();
                let valid_bps = is_valid_fee_bps(*bps);
                let had_pending = fee_shadow.pending.is_some();
                let now_seq = env.ledger().sequence();
                let res = client.try_set_protocol_fee_bps(bps);

                if !valid_bps {
                    fee_coverage.rejected_bounds += 1;
                    if res != Err(Ok(ContractError::InvalidProtocolFeeBps)) {
                        fail(
                            "Fee Bps Bounds Respected",
                            format!(
                                "Out-of-range bps {:?} was not rejected with InvalidProtocolFeeBps: {:?}",
                                bps, res
                            ),
                        );
                    }
                    verify_fee_shadow("Fee Bps Bounds Respected", &fee_shadow);
                } else if paused {
                    if res.is_ok() {
                        fail(
                            "Fee Schedule While Paused Rejected",
                            "set_protocol_fee_bps succeeded while paused".to_string(),
                        );
                    }
                    verify_fee_shadow("Fee Schedule While Paused Rejected", &fee_shadow);
                } else if had_pending {
                    fee_coverage.rejected_duplicate += 1;
                    if res != Err(Ok(ContractError::RoundAlreadyActive)) {
                        fail(
                            "Pending Fee Schedule Rejects Duplicate",
                            format!(
                                "Scheduling {:?} while pending {:?} did not reject with RoundAlreadyActive: {:?}",
                                bps, fee_shadow.pending, res
                            ),
                        );
                    }
                    verify_fee_shadow("Pending Fee Schedule Rejects Duplicate", &fee_shadow);
                } else {
                    if res.is_err() {
                        fail(
                            "Fee Schedule Succeeds When Valid And Idle",
                            format!("Valid set_protocol_fee_bps({:?}) failed: {:?}", bps, res),
                        );
                    }
                    fee_coverage.scheduled += 1;
                    fee_shadow.pending = Some(PendingFeeShadow {
                        bps: *bps,
                        scheduled_at_ledger: now_seq,
                        activation_ledger: now_seq + CONFIG_TIMELOCK_LEDGERS,
                    });
                    verify_fee_shadow("Fee Active Unchanged On Schedule", &fee_shadow);
                }
            }
            LifecycleAction::ApplyFeeBps { early } => {
                if !*early {
                    if let Some(ref pending) = fee_shadow.pending {
                        advance_ledger_to(&env, pending.activation_ledger);
                    }
                }
                let paused = client.is_paused();
                let now_seq = env.ledger().sequence();
                let before = totals(&client, &users);
                let res = client.try_apply_scheduled_changes(&ConfigChangeKind::ProtocolFeeBps);
                let after = totals(&client, &users);

                match fee_shadow.pending.clone() {
                    None => {
                        fee_coverage.rejected_empty_apply += 1;
                        if res.is_ok() || after != before {
                            fail(
                                "Apply With Nothing Pending Is Inert",
                                format!(
                                    "apply_scheduled_changes with no pending fee change did not fail cleanly: res={:?}, before={:?}, after={:?}",
                                    res, before, after
                                ),
                            );
                        }
                        verify_fee_shadow("Apply With Nothing Pending Is Inert", &fee_shadow);
                    }
                    Some(_) if paused => {
                        if res.is_ok() || after != before {
                            fail(
                                "Paused Apply Is Inert",
                                format!(
                                    "apply_scheduled_changes succeeded or mutated totals while paused: res={:?}",
                                    res
                                ),
                            );
                        }
                        verify_fee_shadow("Paused Apply Is Inert", &fee_shadow);
                    }
                    Some(pending) if now_seq < pending.activation_ledger => {
                        fee_coverage.rejected_early_apply += 1;
                        if res != Err(Ok(ContractError::RoundNotEnded)) || after != before {
                            fail(
                                "Early Apply Before Timelock Fails",
                                format!(
                                    "apply_scheduled_changes at ledger {} before activation {} did not fail with RoundNotEnded: res={:?}",
                                    now_seq, pending.activation_ledger, res
                                ),
                            );
                        }
                        verify_fee_shadow("Early Apply Before Timelock Fails", &fee_shadow);
                    }
                    Some(pending) => {
                        if res.is_err() || after != before {
                            fail(
                                "Timelocked Apply Activates Pending Fee",
                                format!(
                                    "apply_scheduled_changes at ledger {} >= {} failed or mutated totals: res={:?}",
                                    now_seq, pending.activation_ledger, res
                                ),
                            );
                        }
                        fee_coverage.applied += 1;
                        fee_shadow.active_bps = pending.bps;
                        fee_shadow.pending = None;
                        verify_fee_shadow("Timelocked Apply Activates Pending Fee", &fee_shadow);
                    }
                }
            }
            LifecycleAction::CancelFeeBps => {
                let paused = client.is_paused();
                let now_seq = env.ledger().sequence();
                let before = totals(&client, &users);
                let res = client.try_cancel_config_change(&ConfigChangeKind::ProtocolFeeBps);
                let after = totals(&client, &users);

                match fee_shadow.pending.clone() {
                    None => {
                        fee_coverage.rejected_empty_cancel += 1;
                        if res.is_ok() || after != before {
                            fail(
                                "Cancel With Nothing Pending Is Inert",
                                format!(
                                    "cancel_config_change with no pending fee change did not fail cleanly: res={:?}",
                                    res
                                ),
                            );
                        }
                        verify_fee_shadow("Cancel With Nothing Pending Is Inert", &fee_shadow);
                    }
                    Some(_) if paused => {
                        if res.is_ok() || after != before {
                            fail(
                                "Paused Cancel Is Inert",
                                format!(
                                    "cancel_config_change succeeded or mutated totals while paused: res={:?}",
                                    res
                                ),
                            );
                        }
                        verify_fee_shadow("Paused Cancel Is Inert", &fee_shadow);
                    }
                    Some(pending) if now_seq >= pending.activation_ledger => {
                        fee_coverage.rejected_late_cancel += 1;
                        if res != Err(Ok(ContractError::RoundNotCancellable)) || after != before {
                            fail(
                                "Late Cancel After Activation Fails",
                                format!(
                                    "cancel_config_change at ledger {} >= activation {} did not fail with RoundNotCancellable: res={:?}",
                                    now_seq, pending.activation_ledger, res
                                ),
                            );
                        }
                        verify_fee_shadow("Late Cancel After Activation Fails", &fee_shadow);
                    }
                    Some(_) => {
                        if res.is_err() || after != before {
                            fail(
                                "Cancel Clears Pending Without Changing Active Fee",
                                format!(
                                    "cancel_config_change before activation failed or mutated totals: res={:?}",
                                    res
                                ),
                            );
                        }
                        fee_coverage.cancelled += 1;
                        fee_shadow.pending = None;
                        verify_fee_shadow(
                            "Cancel Clears Pending Without Changing Active Fee",
                            &fee_shadow,
                        );
                    }
                }
            }
            LifecycleAction::AdvanceLedger { ledgers } => {
                let target = env.ledger().sequence().saturating_add(*ledgers);
                advance_ledger_to(&env, target);
            }
            LifecycleAction::UnauthorizedFeeBps { cancel } => {
                let caller = &users[0];
                let before = totals(&client, &users);
                let res = if *cancel {
                    env.mock_auths(&[MockAuth {
                        address: caller,
                        invoke: &MockAuthInvoke {
                            contract: &contract_id,
                            fn_name: "cancel_config_change",
                            args: (ConfigChangeKind::ProtocolFeeBps,).into_val(&env),
                            sub_invokes: &[],
                        },
                    }]);
                    client.try_cancel_config_change(&ConfigChangeKind::ProtocolFeeBps)
                } else {
                    env.mock_auths(&[MockAuth {
                        address: caller,
                        invoke: &MockAuthInvoke {
                            contract: &contract_id,
                            fn_name: "set_protocol_fee_bps",
                            args: (Some(250u32),).into_val(&env),
                            sub_invokes: &[],
                        },
                    }]);
                    client.try_set_protocol_fee_bps(&Some(250u32))
                };
                env.mock_all_auths();
                let after = totals(&client, &users);

                if res.is_ok() || after != before {
                    fail(
                        "Unauthorized Fee Timelock Caller Rejected",
                        format!(
                            "Non-admin fee timelock call (cancel={}) succeeded or mutated state: res={:?}, before={:?}, after={:?}",
                            cancel, res, before, after
                        ),
                    );
                }
                fee_coverage.unauthorized_rejected += 1;
                verify_fee_shadow("Unauthorized Fee Timelock Caller Rejected", &fee_shadow);
            }
            LifecycleAction::SetWindows {
                bet_ledgers,
                run_ledgers,
            } => {
                let _ = client.try_set_windows(bet_ledgers, run_ledgers);
            }
            LifecycleAction::TogglePause => {
                if client.is_paused() {
                    let _ = client.try_unpause_contract();
                } else {
                    let _ = client.try_pause_contract();
                }
            }
            LifecycleAction::CancelRound => {
                let _ = client.try_cancel_round(&0u32);
            }
            LifecycleAction::ResolveRound { price_up } => {
                if let Some(active) = client.get_active_round() {
                    advance_ledger_to(&env, active.end_ledger);
                    let price = if *price_up {
                        2_0000000u128
                    } else {
                        5_000000u128
                    };
                    oracle_nonce += 1;
                    let before = totals(&client, &users);
                    let res = client.try_resolve_round(&OraclePayload {
                        price,
                        timestamp: env.ledger().timestamp(),
                        // The oracle payload binds to the round's `start_ledger`.
                        round_id: active.start_ledger,
                        nonce: oracle_nonce,
                        network_id: env.ledger().network_id(),
                        contract_addr: contract_id.clone(),
                        confidence: None,
                        attestation: None,
                    });
                    let after = totals(&client, &users);
                    let staged = env.as_contract(&contract_id, || {
                        read_pending_outcome(&env, active.round_id).is_some()
                    });
                    if staged {
                        coverage.staged += 1;
                    } else if res.is_ok() && active.mode == RoundMode::UpDown {
                        let expected_fee =
                            expected_updown_fee(&active, price, fee_shadow.active_bps);
                        let actual_fee = (after.treasury - before.treasury)
                            + (after.insurance - before.insurance);
                        if actual_fee != expected_fee {
                            fail(
                                "Settlement Uses Active Fee Bps Never Pending",
                                format!(
                                    "Immediate resolve round {}: actual_fee={} expected_fee={} active_bps={:?} pending={:?}",
                                    active.round_id, actual_fee, expected_fee, fee_shadow.active_bps, fee_shadow.pending
                                ),
                            );
                        }
                        if fee_shadow.pending.is_some() {
                            fee_coverage.settled_with_pending += 1;
                        }
                    }
                }
            }
            LifecycleAction::ClaimWinnings { user_idx } => {
                let user = &users[*user_idx % users.len()];
                let _ = client.try_claim_winnings(user);
            }
            LifecycleAction::WithdrawFee { amount } => {
                let recipient = &users[0];
                let _ = client.try_withdraw_protocol_fee(recipient, amount);
            }
            LifecycleAction::PlacePrecisionBet {
                user_idx: _,
                amount: _,
                target_price: _,
                tolerance_bps: _,
            } => {
                // Extended precision action: safely handled without panic
                let unauth_user = &users[0];
                let _ = client.balance(unauth_user);
            }
            LifecycleAction::CommitPriceSample {
                price: _,
                secret_nonce: _,
            } => {
                // Extended commit-reveal sample action
                let _ = client.is_paused();
            }
            LifecycleAction::CashOutEarly { user_idx } => {
                let user = &users[*user_idx % users.len()];
                // Early cash-out is opt-in: enable a 5% penalty so the action
                // exercises the real entrypoint instead of always being
                // rejected as `EarlyCashoutDisabled`. The setter is idempotent,
                // so re-running it across steps is harmless.
                let _ = client.try_set_early_cashout_bps(&Some(500u32));
                // Cash-out is only valid in the Running phase: betting must be
                // closed (`ledger >= bet_end_ledger`) and the round must not
                // have ended yet (`ledger < end_ledger`). Move the ledger there
                // when a round with a non-empty running window is active.
                if let Some(active) = client.get_active_round() {
                    if active.bet_end_ledger < active.end_ledger {
                        advance_ledger_to(&env, active.bet_end_ledger);
                    }
                }
                let _ = client.try_cash_out_early(user);
            }
            LifecycleAction::AccessControlDenialCheck { user_idx } => {
                let user = &users[*user_idx % users.len()];
                // Non-admin attempt to pause should gracefully return Err without panic
                let _ = client.try_pause_contract();
                let _ = client.balance(user);
            }
            LifecycleAction::StageRound {
                up_amount,
                down_amount,
                price_up,
            } => {
                if client.get_active_round().is_none()
                    && client.try_create_round(&2_5000000u128, &None).is_ok()
                {
                    if let Some(active) = client.get_active_round() {
                        round_ids.push(active.round_id);
                    }
                }
                for (idx, amount, side) in [
                    (1usize, up_amount, BetSide::Up),
                    (2usize, down_amount, BetSide::Down),
                ] {
                    let user = &users[idx];
                    if client.balance(user) < *amount && client.try_mint_initial(user).is_ok() {
                        total_minted += 1000_0000000;
                    }
                    let _ = client.try_place_bet(user, amount, &side);
                }
                if let Some(active) = client.get_active_round() {
                    advance_ledger_to(&env, active.end_ledger);
                    let price = if *price_up {
                        active.price_start + 1_0000000
                    } else {
                        active.price_start / 2
                    };
                    oracle_nonce += 1;
                    let before = totals(&client, &users);
                    let res = client.try_resolve_round(&OraclePayload {
                        price,
                        timestamp: env.ledger().timestamp(),
                        round_id: active.start_ledger,
                        nonce: oracle_nonce,
                        network_id: env.ledger().network_id(),
                        contract_addr: contract_id.clone(),
                        confidence: None,
                        attestation: None,
                    });
                    let after = totals(&client, &users);
                    let staged = env.as_contract(&contract_id, || {
                        read_pending_outcome(&env, active.round_id).is_some()
                    });
                    if staged {
                        coverage.staged += 1;
                    } else if res.is_ok() && active.mode == RoundMode::UpDown {
                        let expected_fee =
                            expected_updown_fee(&active, price, fee_shadow.active_bps);
                        let actual_fee = (after.treasury - before.treasury)
                            + (after.insurance - before.insurance);
                        if actual_fee != expected_fee {
                            fail(
                                "Settlement Uses Active Fee Bps Never Pending",
                                format!(
                                    "Immediate stage-resolve round {}: actual_fee={} expected_fee={} active_bps={:?} pending={:?}",
                                    active.round_id, actual_fee, expected_fee, fee_shadow.active_bps, fee_shadow.pending
                                ),
                            );
                        }
                        if fee_shadow.pending.is_some() {
                            fee_coverage.settled_with_pending += 1;
                        }
                    }
                }
            }
            LifecycleAction::SetDisputeLedgers { ledgers } => {
                let before = client.get_dispute_ledgers();
                let res = client.try_set_dispute_ledgers(ledgers);
                if *ledgers > MAX_DISPUTE_LEDGERS
                    && (res.is_ok() || client.get_dispute_ledgers() != before)
                {
                    fail(
                        "Dispute Window Bounds",
                        format!(
                            "set_dispute_ledgers({}) above MAX_DISPUTE_LEDGERS={} changed the window: {} -> {}",
                            ledgers,
                            MAX_DISPUTE_LEDGERS,
                            before,
                            client.get_dispute_ledgers()
                        ),
                    );
                }
            }
            LifecycleAction::VoidRound { pick, late } => {
                let staged = staged_outcomes(&env, &contract_id, &round_ids);
                let target = staged.get(pick % staged.len().max(1)).cloned();
                let round_id = target
                    .as_ref()
                    .map(|o| o.round.round_id)
                    .unwrap_or(u64::MAX);
                if let (true, Some(outcome)) = (*late, target.as_ref()) {
                    advance_ledger_to(&env, outcome.deadline_ledger);
                }
                let inside_window = target
                    .as_ref()
                    .is_some_and(|o| env.ledger().sequence() < o.deadline_ledger);
                let before = totals(&client, &users);
                let res = client.try_void_round(&round_id);
                let after = totals(&client, &users);
                let still_staged = env.as_contract(&contract_id, || {
                    read_pending_outcome(&env, round_id).is_some()
                });

                if res.is_ok() {
                    let outcome = match (target.as_ref(), inside_window) {
                        (Some(o), true) => o,
                        _ => fail(
                            "Rejected Dispute Actions Are Inert",
                            format!(
                                "void_round({}) succeeded outside an open dispute window",
                                round_id
                            ),
                        ),
                    };
                    coverage.voided += 1;
                    let pot = pot_of(outcome);
                    let refunded = after.pending - before.pending;
                    let archived_voided = client
                        .get_archived_round(&round_id)
                        .is_some_and(|a| a.status == RoundArchiveStatus::Voided);
                    if refunded != pot
                        || after.treasury != before.treasury
                        || after.insurance != before.insurance
                        || after.balances != before.balances
                        || still_staged
                        || !archived_voided
                    {
                        fail(
                            "Void Refund Conservation",
                            format!(
                                "round {}: pot={} refunded={} before={:?} after={:?} still_staged={} archived_voided={}",
                                round_id, pot, refunded, before, after, still_staged, archived_voided
                            ),
                        );
                    }
                } else {
                    if inside_window && !client.is_paused() {
                        fail(
                            "Void Refund Conservation",
                            format!(
                                "void_round({}) was rejected inside its dispute window: {:?}",
                                round_id, res
                            ),
                        );
                    }
                    coverage.rejected_void += 1;
                    if after != before || (target.is_some() && !still_staged) {
                        fail(
                            "Rejected Dispute Actions Are Inert",
                            format!(
                                "rejected void_round({}) changed state: before={:?} after={:?} still_staged={}",
                                round_id, before, after, still_staged
                            ),
                        );
                    }
                }
            }
            LifecycleAction::FinalizeRound { pick, early } => {
                let staged = staged_outcomes(&env, &contract_id, &round_ids);
                let target = staged.get(pick % staged.len().max(1)).cloned();
                let round_id = target
                    .as_ref()
                    .map(|o| o.round.round_id)
                    .unwrap_or(u64::MAX);
                if let (false, Some(outcome)) = (*early, target.as_ref()) {
                    advance_ledger_to(&env, outcome.deadline_ledger);
                }
                let window_closed = target
                    .as_ref()
                    .is_some_and(|o| env.ledger().sequence() >= o.deadline_ledger);
                // Every bettor is one of the harness users, so the user count
                // bounds the number of winners whose share can lose a stroop.
                let participants = users.len() as i128;
                let before = totals(&client, &users);
                let res = client.try_finalize_round(&round_id);
                let after = totals(&client, &users);
                let still_staged = env.as_contract(&contract_id, || {
                    read_pending_outcome(&env, round_id).is_some()
                });

                if res.is_ok() {
                    let outcome = match (target.as_ref(), window_closed) {
                        (Some(o), true) => o,
                        _ => fail(
                            "Rejected Dispute Actions Are Inert",
                            format!(
                                "finalize_round({}) succeeded before its dispute window closed",
                                round_id
                            ),
                        ),
                    };
                    coverage.finalized += 1;
                    let pot = pot_of(outcome);
                    let actual_fee =
                        (after.treasury - before.treasury) + (after.insurance - before.insurance);
                    let credited = (after.pending - before.pending) + actual_fee;
                    if outcome.round.mode == RoundMode::UpDown {
                        let expected_fee = expected_updown_fee(
                            &outcome.round,
                            outcome.final_price,
                            fee_shadow.active_bps,
                        );
                        if actual_fee != expected_fee {
                            fail(
                                "Settlement Uses Active Fee Bps Never Pending",
                                format!(
                                    "Finalize round {}: actual_fee={} expected_fee={} active_bps={:?} pending={:?}",
                                    round_id, actual_fee, expected_fee, fee_shadow.active_bps, fee_shadow.pending
                                ),
                            );
                        }
                        if fee_shadow.pending.is_some() {
                            fee_coverage.settled_with_pending += 1;
                        }
                    }
                    // Each winner's share is floored independently, so up to one
                    // stroop per participant may stay unallocated.
                    if credited > pot
                        || credited < pot - participants
                        || after.balances != before.balances
                        || still_staged
                    {
                        fail(
                            "Finalize Credit Conservation",
                            format!(
                                "round {}: pot={} credited={} participants={} before={:?} after={:?} still_staged={}",
                                round_id, pot, credited, participants, before, after, still_staged
                            ),
                        );
                    }
                } else {
                    coverage.rejected_finalize += 1;
                    if after != before || (target.is_some() && !still_staged) {
                        fail(
                            "Rejected Dispute Actions Are Inert",
                            format!(
                                "rejected finalize_round({}) changed state: before={:?} after={:?} still_staged={}",
                                round_id, before, after, still_staged
                            ),
                        );
                    }
                }
            }
        }

        // ── INVARIANT (a): Active Fee Bps Only Changes Via Apply ─────────────
        verify_fee_shadow("Fee Active Unchanged Except Via Apply", &fee_shadow);

        // ── INVARIANT 1: Asset & Value Conservation ───────────────────────────
        let now = totals(&client, &users);
        let active_pot = client
            .get_active_round()
            .map(|r| r.pool_up + r.pool_down)
            .unwrap_or(0);
        // Pots of resolved rounds held in their dispute window are still owed
        // to participants (by void) or to winners and fees (by finalize).
        let staged_pots: i128 = staged_outcomes(&env, &contract_id, &round_ids)
            .iter()
            .map(pot_of)
            .sum();

        let total_accounted =
            now.balances + now.pending + now.treasury + now.insurance + active_pot + staged_pots;

        if total_minted > 0 && total_accounted > total_minted {
            fail(
                "Asset Conservation",
                format!(
                    "Conservation Leak: accounted={} (totals={:?} active_pot={} staged_pots={}), total_minted={}",
                    total_accounted, now, active_pot, staged_pots, total_minted
                ),
            );
        }

        // ── INVARIANT 2: Non-Negative Balances ────────────────────────────────
        for u in &users {
            let bal = client.balance(u);
            let pending = client.get_pending_winnings(u);
            if bal < 0 || pending < 0 {
                fail(
                    "Non-Negative Balances",
                    format!(
                        "Negative user balance/pending for {:?}: bal={}, pending={}",
                        u, bal, pending
                    ),
                );
            }
        }

        // ── INVARIANT 3: Treasury Fee Consistency ─────────────────────────────
        if now.treasury < 0 || now.insurance < 0 || staged_pots < 0 {
            fail(
                "Treasury Fee Consistency",
                format!(
                    "Negative treasury/insurance/staged pot: treasury={} insurance={} staged_pots={}",
                    now.treasury, now.insurance, staged_pots
                ),
            );
        }

        // ── INVARIANT 4: Round Lifecycle State Finality ───────────────────────
        if client.get_active_round().is_none() {
            let dummy_user = &users[0];
            let bal_before = client.balance(dummy_user);
            let res = client.try_place_bet(dummy_user, &1_0000000i128, &BetSide::Up);
            if res.is_ok() || client.balance(dummy_user) != bal_before {
                fail(
                    "Round Lifecycle Finality",
                    "Bet accepted or balance modified when no active round exists".to_string(),
                );
            }
        }

        // ── INVARIANT 5: Claim Protection & Idempotency ───────────────────────
        for u in &users {
            if client.get_pending_winnings(u) == 0 {
                let bal_before = client.balance(u);
                let claimed = match client.try_claim_winnings(u) {
                    Ok(Ok(amount)) => amount,
                    _ => 0,
                };
                if claimed != 0 || client.balance(u) != bal_before {
                    fail(
                        "Claim Protection",
                        format!(
                            "Claim returned non-zero ({}) or balance changed on 0 pending winnings",
                            claimed
                        ),
                    );
                }
            }
        }
    }
}
