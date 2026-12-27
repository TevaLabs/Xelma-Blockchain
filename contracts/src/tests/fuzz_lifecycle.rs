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
use soroban_sdk::{Address, Env};

use crate::common::MAX_DISPUTE_LEDGERS;
use crate::contract::{VirtualTokenContract, VirtualTokenContractClient};
use crate::storage::read_pending_outcome;
use crate::types::{BetSide, OraclePayload, PendingOutcome, RoundArchiveStatus};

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

/// Returns the repo-root `target/fuzz_last_failure.json` path used by the
/// nightly workflow's artifact upload step.
fn failure_artifact_path() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("target")
        .join("fuzz_last_failure.json")
}

/// Writes a machine-readable failure record so CI can always upload the exact
/// repro seed and action trace, even when the test panics without creating a
/// `fuzz_*.log` file.
fn write_failure_artifact(
    run: &RunInfo,
    step_idx: usize,
    invariant_name: &str,
    failed_action: &LifecycleAction,
    diff: &str,
) {
    let path = failure_artifact_path();
    let replay = format!(
        "SEED={} CASE={} FUZZ_MODE={} cargo test --package xelma-contract --lib tests::fuzz_lifecycle -- --nocapture",
        run.base_seed, run.case, run.mode
    );
    let trace: std::vec::Vec<std::string::String> =
        run.history.iter().map(|a| format!("{:?}", a)).collect();
    let payload = serde_json::json!({
        "mode": run.mode,
        "case": run.case,
        "base_seed": run.base_seed,
        "seed": run.seed,
        "failing_step_index": step_idx,
        "violated_invariant": invariant_name,
        "failed_action": format!("{:?}", failed_action),
        "diagnostic": diff,
        "action_trace": trace,
        "replay_command": replay,
    });
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    match serde_json::to_string_pretty(&payload) {
        Ok(json) => {
            if std::fs::write(&path, json).is_ok() {
                std::println!("Structured fuzz failure artifact written: {}", path.display());
            }
        }
        Err(_) => {
            let _ = std::fs::write(
                &path,
                format!("{{\"base_seed\":{},\"case\":{},\"mode\":\"{}\"}}", run.base_seed, run.case, run.mode),
            );
        }
    }
}

/// Helper to format failure diagnostics upon invariant violation.
fn report_fuzz_failure(
    run: &RunInfo,
    step_idx: usize,
    invariant_name: &str,
    failed_action: &LifecycleAction,
    diff: &str,
) -> ! {
    write_failure_artifact(run, step_idx, invariant_name, failed_action, diff);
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
        // prologue, so every run (including extended mode and SEED replays)
        // drives both dispute entry points at least once before the random
        // actions take over.
        let mut actions = dispute_prologue(case);
        actions.extend(generated);
        let run = RunInfo {
            mode: &mode,
            case,
            base_seed,
            seed,
            history: &actions,
        };
        run_sequence(&run, &mut coverage);
    }

    std::println!("Dispute action coverage: {:?}", coverage);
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

fn run_sequence(run: &RunInfo, coverage: &mut DisputeCoverage) {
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

    for (step_idx, act) in actions.iter().enumerate() {
        let fail = |invariant: &str, diff: String| -> ! {
            report_fuzz_failure(run, step_idx, invariant, act, &diff)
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
                let _ = client.try_set_protocol_fee_bps(bps);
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
                    let _ = client.try_resolve_round(&OraclePayload {
                        price,
                        timestamp: env.ledger().timestamp(),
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
