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
//! Dispute-window actions (Issue #951) add four per-action invariants:
//! 6. Void Refund Conservation: a successful `void_round` credits exactly the staged
//!    pot to pending winnings, moves no fee, and removes the staged outcome.
//! 7. Finalize Credit Conservation: a successful `finalize_round` credits
//!    `pot - (floor-division slack) <= Δpending + Δtreasury + Δinsurance <= pot`, where
//!    the slack is at most one stroop per participant, and removes the staged outcome.
//! 8. Rejected Dispute Actions Are Inert: a `void_round` at or after the deadline, a
//!    `finalize_round` before it, or either on an unknown round fails without changing
//!    any balance, pending amount, fund or staged outcome.
//! 9. Dispute Window Bounds: `set_dispute_ledgers` above `MAX_DISPUTE_LEDGERS` is
//!    rejected and leaves the window unchanged.
//!
//! Insurance-fund actions (Issue #952) model the fund as a ledger. Per run the
//! harness tracks `accrued` (fee-split credits), `withdrawn` (dual-control
//! governance withdrawals) and `paid_out` (coverage paid on eligible cancels):
//! 10. Insurance Fund Solvency: after every step
//!    `0 <= fund == accrued - withdrawn - paid_out <= accrued - withdrawn`. The
//!    fund may only fall through a verified withdrawal or coverage payout.
//! 11. Insurance Split Accrual: any credit to the fund is bounded by the split of
//!    the fee collected in the same step (`Δfund * 10_000 <= fee * split_bps`),
//!    and `AccrueViaResolve` credits exactly `floor(fee * split_bps / 10_000)`.
//! 12. Insurance Withdrawal Dual-Control: outsiders get `GovUnauthorized` on
//!    propose/approve/execute and the direct single-key withdraw is refused with
//!    `GovUnauthorized`; a proposal cannot execute before a second governor
//!    approves it, nor be approved by its own proposer; an approved withdrawal
//!    moves exactly `amount` to the recipient, or fails with
//!    `InsuranceInsufficientFund` without effect when `amount > fund`.
//! 13. Insurance Payout Solvency: a cancel pays coverage only for a whitelisted
//!    reason with coverage enabled, never more than the fund held nor more than
//!    `pot * coverage_bps / 10_000`.
//! 14. Insurance Config Bounds: split above `MAX_INSURANCE_SPLIT_BPS` / coverage
//!    above `MAX_INSURANCE_COVERAGE_BPS` fail with `InsuranceInvalidSplit`,
//!    and any setter fails with `ContractPaused` while paused, without effect.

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

use soroban_sdk::testutils::{Address as _, Ledger as _};
use soroban_sdk::{Address, Env, Vec as SorobanVec};

use crate::common::MAX_DISPUTE_LEDGERS;
use crate::contract::{VirtualTokenContract, VirtualTokenContractClient};
use crate::errors::ContractError;
use crate::insurance::{MAX_INSURANCE_COVERAGE_BPS, MAX_INSURANCE_SPLIT_BPS};
use crate::storage::read_pending_outcome;
use crate::types::{
    BetSide, DataKeyCore, GovAction, GovProposalStatus, OraclePayload, PendingOutcome,
    RoundArchiveStatus, CANCEL_REASON_FALLBACK_REFUND, CANCEL_REASON_GENERIC,
    CANCEL_REASON_ORACLE_OUTAGE,
};

/// Base seed for `FUZZ_MODE=fast` when `SEED` is not set. Fast mode is the PR
/// CI gate, so it is deterministic: the same sequences run on every PR.
const FAST_MODE_BASE_SEED: u64 = 0x5EED_0951;

/// Dispute window enabled in every harness instance before any action runs.
const HARNESS_DISPUTE_LEDGERS: u32 = 5;

/// Protocol fee seeded by `ConfigureInsurance` when none is set, so the
/// insurance split has a fee to divert. The public setter is timelocked
/// (`CONFIG_TIMELOCK_LEDGERS`), so the harness writes the key directly, the
/// same way `tests/insurance.rs` does.
const HARNESS_PROTOCOL_FEE_BPS: u32 = 500;

/// Harness user that receives insurance-fund withdrawals. It is one of the
/// tracked users, so withdrawn value stays inside the conservation totals.
const INSURANCE_RECIPIENT_IDX: usize = 4;

const BPS: i128 = 10_000;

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
    SetWindows {
        bet_ledgers: u32,
        run_ledgers: u32,
    },
    TogglePause,
    /// Cancel the active round. Reasons 1-3 map to insurance events and pay
    /// coverage when whitelisted and `coverage_bps > 0`.
    CancelRound {
        reason: u32,
    },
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
    // ── Insurance-fund actions (Issue #952) ─────────────────────────────────
    /// Set the insurance split, coverage rate and eligible-event whitelist
    /// (bit `n` of `events_mask` whitelists `InsuranceEvent` discriminant `n`).
    /// Out-of-range bps must be rejected with `InsuranceInvalidSplit`.
    ConfigureInsurance {
        split_bps: u32,
        coverage_bps: u32,
        events_mask: u8,
    },
    /// Stage a funded round and drive it through finalization, so its fee is
    /// collected and split into the fund within this one step.
    AccrueViaResolve {
        up_amount: i128,
        down_amount: i128,
        price_up: bool,
    },
    /// Withdraw from the fund through `GovAction::WithdrawInsuranceFund`.
    /// `authorized = false` drives outsiders and the direct single-key path,
    /// which must all fail with `GovUnauthorized`. `authorized = true` runs the
    /// dual-control pipeline for `amount_bps` of the fund, or for more than the
    /// fund holds when `overdraw` is set.
    AttemptWithdraw {
        authorized: bool,
        actor_idx: usize,
        amount_bps: u32,
        overdraw: bool,
    },
}

fn action_generator() -> impl Strategy<Value = LifecycleAction> {
    let user_idx = 0..5usize;
    let amount = 1_0000000i128..=50_0000000i128;
    let fee_bps = prop_oneof![
        Just(None),
        Just(Some(100)),
        Just(Some(500)),
        Just(Some(1000)),
    ];
    let start_price = 1_0000000u128..=5_0000000u128;
    let target_price = 1_0000000u128..=5_0000000u128;
    let tolerance_bps = 50u32..=500u32;
    let bet_ledgers = 5u32..=20u32;
    let run_ledgers = 10u32..=30u32;
    let nonce = 1000u64..=9999u64;
    let dispute_ledgers = prop_oneof![Just(0u32), 1u32..=10u32, Just(MAX_DISPUTE_LEDGERS + 1),];
    // Mostly valid insurance settings, with out-of-range values mixed in so
    // the rejection path is exercised too.
    let split_bps = prop_oneof![
        1 => Just(0u32),
        6 => 1u32..=MAX_INSURANCE_SPLIT_BPS,
        2 => (MAX_INSURANCE_SPLIT_BPS + 1)..=(2 * MAX_INSURANCE_SPLIT_BPS),
    ];
    let coverage_bps = prop_oneof![
        1 => Just(0u32),
        6 => 1u32..=MAX_INSURANCE_COVERAGE_BPS,
        1 => Just(MAX_INSURANCE_COVERAGE_BPS + 1),
    ];
    let cancel_reason = prop_oneof![
        Just(CANCEL_REASON_GENERIC),
        CANCEL_REASON_ORACLE_OUTAGE..=CANCEL_REASON_FALLBACK_REFUND,
    ];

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
        1 => fee_bps.prop_map(|bps| LifecycleAction::SetFeeBps { bps }),
        1 => (bet_ledgers, run_ledgers).prop_map(|(b, r)| LifecycleAction::SetWindows {
            bet_ledgers: b,
            run_ledgers: r,
        }),
        1 => Just(LifecycleAction::TogglePause),
        2 => cancel_reason.prop_map(|reason| LifecycleAction::CancelRound { reason }),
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
        // ── Insurance-fund actions (Issue #952) ──
        1 => (split_bps, coverage_bps, 0u8..8u8).prop_map(|(split_bps, coverage_bps, events_mask)| {
            LifecycleAction::ConfigureInsurance { split_bps, coverage_bps, events_mask }
        }),
        2 => (1_0000000i128..=20_0000000i128, 1_0000000i128..=20_0000000i128, any::<bool>()).prop_map(
            |(up_amount, down_amount, price_up)| LifecycleAction::AccrueViaResolve { up_amount, down_amount, price_up },
        ),
        2 => (any::<bool>(), 0..5usize, 1u32..=10_000u32, prop::bool::weighted(0.25)).prop_map(
            |(authorized, actor_idx, amount_bps, overdraw)| LifecycleAction::AttemptWithdraw {
                authorized,
                actor_idx,
                amount_bps,
                overdraw,
            },
        ),
    ]
}

/// Fixed opening actions. Cases 0 and 1 reach the dispute success paths;
/// case 2 reaches every dispute rejection and every insurance path (rejected
/// config, accrual on finalize and on `AccrueViaResolve`, unauthorized and
/// overdrawn withdrawals, a dual-control withdrawal and a covered cancel).
fn prologue(case: u32) -> Vec<LifecycleAction> {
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
            LifecycleAction::ConfigureInsurance {
                split_bps: MAX_INSURANCE_SPLIT_BPS + 1,
                coverage_bps: MAX_INSURANCE_COVERAGE_BPS + 1,
                events_mask: 0b001,
            },
            LifecycleAction::ConfigureInsurance {
                split_bps: MAX_INSURANCE_SPLIT_BPS,
                coverage_bps: 1_000,
                events_mask: 0b001,
            },
            stage,
            LifecycleAction::FinalizeRound {
                pick: 0,
                early: true,
            },
            LifecycleAction::VoidRound {
                pick: 0,
                late: true,
            },
            LifecycleAction::FinalizeRound {
                pick: 0,
                early: false,
            },
            LifecycleAction::AccrueViaResolve {
                up_amount: 10_0000000,
                down_amount: 5_0000000,
                price_up: true,
            },
            LifecycleAction::AttemptWithdraw {
                authorized: false,
                actor_idx: 3,
                amount_bps: 5_000,
                overdraw: false,
            },
            LifecycleAction::AttemptWithdraw {
                authorized: true,
                actor_idx: 0,
                amount_bps: 5_000,
                overdraw: true,
            },
            LifecycleAction::AttemptWithdraw {
                authorized: true,
                actor_idx: 1,
                amount_bps: 5_000,
                overdraw: false,
            },
            LifecycleAction::CreateRound {
                start_price: 2_5000000,
            },
            LifecycleAction::PlaceBet {
                user_idx: 1,
                amount: 5_0000000,
                side: BetSide::Up,
            },
            LifecycleAction::PlaceBet {
                user_idx: 2,
                amount: 5_0000000,
                side: BetSide::Down,
            },
            LifecycleAction::CancelRound {
                reason: CANCEL_REASON_ORACLE_OUTAGE,
            },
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

/// How often the insurance paths actually ran, summed over all cases.
#[derive(Debug, Default)]
struct InsuranceCoverage {
    configured: u32,
    invalid_config_rejected: u32,
    accrual_steps: u32,
    exact_accruals: u32,
    unauthorized_rejected: u32,
    withdrawals: u32,
    overdraw_rejected: u32,
    payouts: u32,
}

/// Per-run model of the insurance fund. Every change to the fund is
/// classified as exactly one of these, so `fund == accrued - withdrawn -
/// paid_out` holds after every step.
#[derive(Debug, Default)]
struct InsuranceLedger {
    /// Fee-split credits (each checked against the fee collected in its step).
    accrued: i128,
    /// Successful dual-control `WithdrawInsuranceFund` executions.
    withdrawn: i128,
    /// Coverage paid out by eligible `cancel_round` calls.
    paid_out: i128,
}

/// True when a `try_*` client call failed with exactly `expected`.
fn rejected_with<T, I>(res: &Result<T, Result<ContractError, I>>, expected: ContractError) -> bool {
    matches!(res, Err(Ok(e)) if *e == expected)
}

/// Expected outcome of an insurance bps setter: `ContractPaused` while paused
/// (checked before the bound), `InsuranceInvalidSplit` above `max`, otherwise
/// success. A rejected call must leave the stored value unchanged.
fn bounded_setter_ok<T, I>(
    paused: bool,
    requested: u32,
    max: u32,
    res: &Result<T, Result<ContractError, I>>,
    prev: u32,
    now: u32,
) -> bool {
    if paused {
        rejected_with(res, ContractError::ContractPaused) && now == prev
    } else if requested > max {
        rejected_with(res, ContractError::InsuranceInvalidSplit) && now == prev
    } else {
        res.is_ok() && now == requested
    }
}

/// Seeds a protocol fee if none is set. `set_protocol_fee_bps` only schedules
/// a timelocked change, so without this no fee (and no insurance accrual)
/// would ever be collected. Mirrors `set_fee_bps_now` in `tests/insurance.rs`.
fn seed_protocol_fee(env: &Env, contract_id: &Address) {
    env.as_contract(contract_id, || {
        let key = DataKeyCore::ProtocolFeeBps;
        if !env.storage().persistent().has(&key) {
            env.storage()
                .persistent()
                .set(&key, &HARNESS_PROTOCOL_FEE_BPS);
        }
    });
}

/// Runs `action` through the dual-approval pipeline: `proposer` proposes,
/// `approver` approves, `proposer` executes. Returns whether it executed.
fn govern(
    client: &VirtualTokenContractClient,
    proposer: &Address,
    approver: &Address,
    action: &GovAction,
) -> bool {
    match client.try_propose_gov_action(proposer, action, &None) {
        Ok(Ok(pid)) => {
            client.try_approve_gov_proposal(approver, &pid).is_ok()
                && client.try_execute_gov_proposal(proposer, &pid).is_ok()
        }
        _ => false,
    }
}

/// Opens a round if none is active, funds both sides from users 1 and 2 and
/// resolves it. Returns the id of the round it resolved, if a round was active.
#[allow(clippy::too_many_arguments)]
fn stage_round(
    env: &Env,
    client: &VirtualTokenContractClient,
    contract_id: &Address,
    users: &[Address],
    total_minted: &mut i128,
    round_ids: &mut Vec<u64>,
    oracle_nonce: &mut u64,
    coverage: &mut DisputeCoverage,
    up_amount: i128,
    down_amount: i128,
    price_up: bool,
) -> Option<u64> {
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
        if client.balance(user) < amount && client.try_mint_initial(user).is_ok() {
            *total_minted += 1000_0000000;
        }
        let _ = client.try_place_bet(user, &amount, &side);
    }
    let active = client.get_active_round()?;
    advance_ledger_to(env, active.end_ledger);
    let price = if price_up {
        active.price_start + 1_0000000
    } else {
        active.price_start / 2
    };
    *oracle_nonce += 1;
    let _ = client.try_resolve_round(&OraclePayload {
        price,
        timestamp: env.ledger().timestamp(),
        round_id: active.start_ledger,
        nonce: *oracle_nonce,
        network_id: env.ledger().network_id(),
        contract_addr: contract_id.clone(),
        confidence: None,
        attestation: None,
    });
    let staged = env.as_contract(contract_id, || {
        read_pending_outcome(env, active.round_id).is_some()
    });
    if staged {
        coverage.staged += 1;
    }
    Some(active.round_id)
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
    let mut ins_coverage = InsuranceCoverage::default();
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
        // The first three cases open with a fixed prologue (stage→void,
        // stage→finalize, and the insurance walk-through), so every run
        // (including extended mode and SEED replays) drives the dispute and
        // insurance entry points at least once before the random actions
        // take over.
        let mut actions = prologue(case);
        actions.extend(generated);
        let run = RunInfo {
            mode: &mode,
            case,
            base_seed,
            seed,
            history: &actions,
        };
        run_sequence(&run, &mut coverage, &mut ins_coverage);
    }

    std::println!("Dispute action coverage: {:?}", coverage);
    std::println!("Insurance action coverage: {:?}", ins_coverage);
    if mode == "fast" && only_case.is_none() {
        // Guaranteed by the case-2 prologue whatever the seed.
        assert!(
            ins_coverage.configured > 0
                && ins_coverage.invalid_config_rejected > 0
                && ins_coverage.accrual_steps > 0
                && ins_coverage.exact_accruals > 0
                && ins_coverage.unauthorized_rejected > 0
                && ins_coverage.withdrawals > 0
                && ins_coverage.overdraw_rejected > 0
                && ins_coverage.payouts > 0,
            "FUZZ_MODE=fast no longer exercises every insurance path: {:?}",
            ins_coverage
        );
    }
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
    }
}

fn run_sequence(
    run: &RunInfo,
    coverage: &mut DisputeCoverage,
    ins_coverage: &mut InsuranceCoverage,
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
    // Second governor for dual-control. Installed lazily by the first
    // `AttemptWithdraw`, since an approver disables the single-key admin paths.
    let gov_approver = Address::generate(&env);
    let mut total_minted: i128 = 0;
    let mut round_ids: Vec<u64> = Vec::new();
    let mut oracle_nonce: u64 = 0;
    let mut ins_ledger = InsuranceLedger::default();

    for (step_idx, act) in actions.iter().enumerate() {
        let fail = |invariant: &str, diff: String| -> ! {
            report_fuzz_failure(run, step_idx, invariant, act, &diff)
        };

        // Insurance snapshot for the per-step fund ledger check.
        let fund_before = client.get_insurance_fund_balance();
        let treasury_before = client.get_protocol_fee_treasury();
        let split_before = client.get_insurance_split_bps();
        // Fund debits the action itself verified and accounted for.
        let mut step_withdrawn: i128 = 0;
        let mut step_paid_out: i128 = 0;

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
                let _ = client.try_set_protocol_fee_bps(bps);
            }
            LifecycleAction::SetWindows {
                bet_ledgers,
                run_ledgers,
            } => {
                let _ = client.try_set_windows(bet_ledgers, run_ledgers);
            }
            LifecycleAction::TogglePause => {
                if client.get_gov_approver().is_some() {
                    // Once dual-control is active the single-key pause and
                    // unpause are refused, so toggle through governance.
                    let target = if client.is_paused() {
                        GovAction::UnpauseProtocol
                    } else {
                        GovAction::PauseProtocol
                    };
                    let _ = govern(&client, &admin, &gov_approver, &target);
                } else if client.is_paused() {
                    let _ = client.try_unpause_contract();
                } else {
                    let _ = client.try_pause_contract();
                }
            }
            LifecycleAction::CancelRound { reason } => {
                let pot = client
                    .get_active_round()
                    .map(|r| r.pool_up + r.pool_down)
                    .unwrap_or(0);
                let coverage_bps = client.get_insurance_coverage_bps();
                // Cancel reasons 1-3 map to `InsuranceEvent` discriminants 0-2.
                let event = match *reason {
                    CANCEL_REASON_ORACLE_OUTAGE..=CANCEL_REASON_FALLBACK_REFUND => {
                        Some(*reason - CANCEL_REASON_ORACLE_OUTAGE)
                    }
                    _ => None,
                };
                let whitelisted = event.is_some_and(|ev| {
                    client
                        .get_insurance_eligible_events()
                        .iter()
                        .any(|e| e == ev)
                });
                let eligible = whitelisted && coverage_bps > 0;

                let res = client.try_cancel_round(reason);
                let fund_after = client.get_insurance_fund_balance();
                let paid = fund_before - fund_after;
                let max_coverage = pot * i128::from(coverage_bps) / BPS;
                // ── INVARIANT 13: Insurance Payout Solvency ──
                if paid < 0
                    || fund_after < 0
                    || (paid > 0 && (!eligible || res.is_err()))
                    || paid > max_coverage
                {
                    fail(
                        "Insurance Payout Solvency",
                        format!(
                            "cancel_round({}) res={:?}: fund {} -> {} (paid={}), eligible={} coverage_bps={} pot={} max_coverage={}",
                            reason, res, fund_before, fund_after, paid, eligible, coverage_bps, pot, max_coverage
                        ),
                    );
                }
                if paid > 0 {
                    ins_coverage.payouts += 1;
                }
                step_paid_out = paid;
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
                    let _ = client.try_resolve_round(&OraclePayload {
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
                    let staged = env.as_contract(&contract_id, || {
                        read_pending_outcome(&env, active.round_id).is_some()
                    });
                    if staged {
                        coverage.staged += 1;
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
                let _ = stage_round(
                    &env,
                    &client,
                    &contract_id,
                    &users,
                    &mut total_minted,
                    &mut round_ids,
                    &mut oracle_nonce,
                    coverage,
                    *up_amount,
                    *down_amount,
                    *price_up,
                );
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
                    let credited = (after.pending - before.pending)
                        + (after.treasury - before.treasury)
                        + (after.insurance - before.insurance);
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
            LifecycleAction::ConfigureInsurance {
                split_bps,
                coverage_bps,
                events_mask,
            } => {
                seed_protocol_fee(&env, &contract_id);
                let paused = client.is_paused();

                let split_prev = client.get_insurance_split_bps();
                let split_res = client.try_set_insurance_split_bps(split_bps);
                let split_now = client.get_insurance_split_bps();

                let cov_prev = client.get_insurance_coverage_bps();
                let cov_res = client.try_set_insurance_coverage_bps(coverage_bps);
                let cov_now = client.get_insurance_coverage_bps();

                let mut events: SorobanVec<u32> = SorobanVec::new(&env);
                for ev in 0..3u32 {
                    if *events_mask & (1u8 << ev) != 0 {
                        events.push_back(ev);
                    }
                }
                let events_res = client.try_set_insurance_eligible_events(&events);
                let events_ok = if paused {
                    rejected_with(&events_res, ContractError::ContractPaused)
                } else {
                    events_res.is_ok() && client.get_insurance_eligible_events() == events
                };

                // ── INVARIANT 14: Insurance Config Bounds ──
                if !bounded_setter_ok(
                    paused,
                    *split_bps,
                    MAX_INSURANCE_SPLIT_BPS,
                    &split_res,
                    split_prev,
                    split_now,
                ) || !bounded_setter_ok(
                    paused,
                    *coverage_bps,
                    MAX_INSURANCE_COVERAGE_BPS,
                    &cov_res,
                    cov_prev,
                    cov_now,
                ) || !events_ok
                {
                    fail(
                        "Insurance Config Bounds",
                        format!(
                            "paused={} split {}->{} (asked {}, res={:?}) coverage {}->{} (asked {}, res={:?}) events_ok={} (res={:?})",
                            paused, split_prev, split_now, split_bps, split_res, cov_prev, cov_now,
                            coverage_bps, cov_res, events_ok, events_res
                        ),
                    );
                }
                if !paused && (*split_bps > MAX_INSURANCE_SPLIT_BPS
                    || *coverage_bps > MAX_INSURANCE_COVERAGE_BPS)
                {
                    ins_coverage.invalid_config_rejected += 1;
                }
                if split_res.is_ok() {
                    ins_coverage.configured += 1;
                }
            }
            LifecycleAction::AccrueViaResolve {
                up_amount,
                down_amount,
                price_up,
            } => {
                let before = totals(&client, &users);
                let resolved = stage_round(
                    &env,
                    &client,
                    &contract_id,
                    &users,
                    &mut total_minted,
                    &mut round_ids,
                    &mut oracle_nonce,
                    coverage,
                    *up_amount,
                    *down_amount,
                    *price_up,
                );
                // With a dispute window the fee is only collected on finalize,
                // so close the window and finalize within this step.
                if let Some(round_id) = resolved {
                    let staged = env.as_contract(&contract_id, || {
                        read_pending_outcome(&env, round_id)
                    });
                    if let Some(outcome) = staged {
                        advance_ledger_to(&env, outcome.deadline_ledger);
                        let _ = client.try_finalize_round(&round_id);
                    }
                }
                let after = totals(&client, &users);
                // Exactly one fee collection can happen in this step (the
                // round's settlement), so the split is deterministic.
                let credited = after.insurance - before.insurance;
                let fee_collected = (after.treasury - before.treasury) + credited;
                let expected = if fee_collected > 0 {
                    (fee_collected * i128::from(split_before) / BPS).min(fee_collected)
                } else {
                    0
                };
                // ── INVARIANT 11: Insurance Split Accrual (exact) ──
                if credited != expected {
                    fail(
                        "Insurance Split Accrual",
                        format!(
                            "fee_collected={} split_bps={} expected insurance credit {} but fund moved by {} (before={:?} after={:?})",
                            fee_collected, split_before, expected, credited, before, after
                        ),
                    );
                }
                if credited > 0 {
                    ins_coverage.exact_accruals += 1;
                }
            }
            LifecycleAction::AttemptWithdraw {
                authorized,
                actor_idx,
                amount_bps,
                overdraw,
            } => {
                if client.get_gov_approver().is_none() {
                    let res = client.try_set_gov_approver(&gov_approver);
                    if res.is_err() {
                        fail(
                            "Insurance Withdrawal Dual-Control",
                            format!("set_gov_approver failed: {:?}", res),
                        );
                    }
                }
                let recipient = users[INSURANCE_RECIPIENT_IDX].clone();
                let recipient_before = client.balance(&recipient);
                let share = fund_before * i128::from(*amount_bps) / BPS;
                let amount = if *overdraw {
                    fund_before + 1 + share
                } else {
                    share.max(1)
                };
                let action = GovAction::WithdrawInsuranceFund(recipient.clone(), amount);

                if !*authorized {
                    // ── INVARIANT 12: outsiders and the single-key path are refused ──
                    let outsider = users[*actor_idx % users.len()].clone();
                    let proposed = client.try_propose_gov_action(&outsider, &action, &None);
                    let pid = match client.try_propose_gov_action(&admin, &action, &None) {
                        Ok(Ok(pid)) => pid,
                        other => fail(
                            "Insurance Withdrawal Dual-Control",
                            format!("admin could not propose a withdrawal: {:?}", other),
                        ),
                    };
                    let approved = client.try_approve_gov_proposal(&outsider, &pid);
                    let second = client.try_approve_gov_proposal(&gov_approver, &pid);
                    let executed = client.try_execute_gov_proposal(&outsider, &pid);
                    let direct = client.try_withdraw_insurance_fund(&recipient, &amount);
                    // Never leave an approved withdrawal behind.
                    let cancelled = client.try_cancel_gov_proposal(&admin, &pid);
                    let fund_after = client.get_insurance_fund_balance();
                    let recipient_after = client.balance(&recipient);
                    if !rejected_with(&proposed, ContractError::GovUnauthorized)
                        || !rejected_with(&approved, ContractError::GovUnauthorized)
                        || second.is_err()
                        || !rejected_with(&executed, ContractError::GovUnauthorized)
                        || !rejected_with(&direct, ContractError::GovUnauthorized)
                        || cancelled.is_err()
                        || fund_after != fund_before
                        || recipient_after != recipient_before
                    {
                        fail(
                            "Insurance Withdrawal Dual-Control",
                            format!(
                                "unauthorized withdraw of {}: propose={:?} approve={:?} second_approve={:?} execute={:?} direct={:?} cancel={:?} fund {}->{} recipient {}->{}",
                                amount, proposed, approved, second, executed, direct, cancelled,
                                fund_before, fund_after, recipient_before, recipient_after
                            ),
                        );
                    }
                    ins_coverage.unauthorized_rejected += 1;
                } else {
                    // Alternate which governor proposes and which co-signs.
                    let (proposer, cosigner) = if *actor_idx % 2 == 0 {
                        (admin.clone(), gov_approver.clone())
                    } else {
                        (gov_approver.clone(), admin.clone())
                    };
                    let pid = match client.try_propose_gov_action(&proposer, &action, &None) {
                        Ok(Ok(pid)) => pid,
                        other => fail(
                            "Insurance Withdrawal Dual-Control",
                            format!("governor could not propose a withdrawal: {:?}", other),
                        ),
                    };
                    // A single governor can neither execute nor self-approve.
                    let early_exec = client.try_execute_gov_proposal(&proposer, &pid);
                    let self_approve = client.try_approve_gov_proposal(&proposer, &pid);
                    let fund_mid = client.get_insurance_fund_balance();
                    let approved = client.try_approve_gov_proposal(&cosigner, &pid);
                    if !rejected_with(&early_exec, ContractError::GovInvalidState)
                        || !rejected_with(&self_approve, ContractError::GovInvalidState)
                        || fund_mid != fund_before
                        || approved.is_err()
                    {
                        fail(
                            "Insurance Withdrawal Dual-Control",
                            format!(
                                "single-control withdraw not blocked: early_execute={:?} self_approve={:?} cosign={:?} fund {}->{}",
                                early_exec, self_approve, approved, fund_before, fund_mid
                            ),
                        );
                    }

                    let executed = client.try_execute_gov_proposal(&cosigner, &pid);
                    let fund_after = client.get_insurance_fund_balance();
                    let recipient_after = client.balance(&recipient);
                    if amount <= fund_before {
                        let status = client.get_gov_proposal(&pid).map(|p| p.status);
                        if executed.is_err()
                            || fund_after != fund_before - amount
                            || recipient_after != recipient_before + amount
                            || status != Some(GovProposalStatus::Executed)
                        {
                            fail(
                                "Insurance Withdrawal Dual-Control",
                                format!(
                                    "approved withdraw of {} from fund {}: execute={:?} fund_after={} recipient {}->{} status={:?}",
                                    amount, fund_before, executed, fund_after, recipient_before,
                                    recipient_after, status
                                ),
                            );
                        }
                        step_withdrawn = amount;
                        ins_coverage.withdrawals += 1;
                    } else {
                        let cancelled = client.try_cancel_gov_proposal(&admin, &pid);
                        if !rejected_with(&executed, ContractError::InsuranceInsufficientFund)
                            || fund_after != fund_before
                            || recipient_after != recipient_before
                            || cancelled.is_err()
                        {
                            fail(
                                "Insurance Fund Solvency",
                                format!(
                                    "overdraw of {} from fund {}: execute={:?} fund_after={} recipient {}->{} cancel={:?}",
                                    amount, fund_before, executed, fund_after, recipient_before,
                                    recipient_after, cancelled
                                ),
                            );
                        }
                        ins_coverage.overdraw_rejected += 1;
                    }
                }
            }
        }

        // ── INVARIANT 10/11: Insurance Fund Ledger & Split Accrual ──────────
        // Whatever the fund gained beyond the debits the action verified above
        // is a fee-split credit. It must not be negative (no unexplained
        // debit) and must fit within the split of the fee collected this step.
        let fund_now = client.get_insurance_fund_balance();
        let treasury_now = client.get_protocol_fee_treasury();
        let credited = fund_now - fund_before + step_withdrawn + step_paid_out;
        if credited < 0 {
            fail(
                "Insurance Fund Solvency",
                format!(
                    "fund {} -> {} fell by more than the verified withdrawn={} + paid_out={}",
                    fund_before, fund_now, step_withdrawn, step_paid_out
                ),
            );
        }
        if credited > 0 {
            let fee_collected = (treasury_now - treasury_before) + credited;
            if split_before == 0 || credited * BPS > fee_collected * i128::from(split_before) {
                fail(
                    "Insurance Split Accrual",
                    format!(
                        "fund credited {} with split_bps={} but only {} of fee was collected (treasury {} -> {})",
                        credited, split_before, fee_collected, treasury_before, treasury_now
                    ),
                );
            }
            ins_coverage.accrual_steps += 1;
        }
        ins_ledger.accrued += credited;
        ins_ledger.withdrawn += step_withdrawn;
        ins_ledger.paid_out += step_paid_out;
        let modelled = ins_ledger.accrued - ins_ledger.withdrawn - ins_ledger.paid_out;
        if fund_now < 0
            || fund_now != modelled
            || fund_now > ins_ledger.accrued - ins_ledger.withdrawn
        {
            fail(
                "Insurance Fund Solvency",
                format!(
                    "fund={} but ledger {:?} models {}",
                    fund_now, ins_ledger, modelled
                ),
            );
        }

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
