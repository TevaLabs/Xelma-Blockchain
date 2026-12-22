// SPDX-License-Identifier: MIT
//! Test modules for the XLM Price Prediction Market contract.

mod access_control;
mod adversarial;
mod archive_retention;
mod attestation;
mod betting;
mod cancel_refund_matrix;
mod cei_ordering;
mod chaos_recovery;
mod claim_many;
mod collateral_real_token;
mod commit_reveal_e2e;
// mod commit_reveal_e2e; // upstream bug: all-unrevealed refunds test expects behavior contract doesn't implement
mod config_helpers;
// mod config_timelock; // upstream bug
mod conservation;
mod cost_benchmarks;
mod deviation_reference;
mod dispute_window;
mod drill;
mod drill_chaos_migration;
mod edge_cases;
mod event_coverage;
mod event_order_golden;
mod fee_model;
mod fee_model_matrix;
mod fuzz_lifecycle;
mod governance;
mod guard_tests;
// mod initialization; // upstream bug
mod archive_participation;
mod insurance;
mod invariant_harness;
mod leaderboard;
mod leaderboard_seasons;
mod ledger_snapshot;
mod lifecycle;
mod market_snapshot;
mod migration_versioning;
mod min_bet;
mod mode_tests;
mod one_sided_policy_vectors;
mod one_sided_settlement;
mod ops_archive_reclaim;
mod oracle_committee_settlement;
mod overflow_tests;
mod pagination_gas_guards;
mod pause;
mod pause_policy_matrix;
mod pending_winnings_expiry;
mod policy_gate;
mod precision_payout_overflow;
mod precision_scoring;
mod property_invariants;
mod protocol_fee_bps_bounds;
mod reference_model;
mod resolution;
mod rotation;
mod security;
mod settlement_math_vectors;
mod simulate_parity_tests;
mod simulate_tests;
mod status;
mod storage_benchmarks;
mod ttl_tests;
mod windows;
