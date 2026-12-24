// SPDX-License-Identifier: MIT
//! Adversarial boundary tests for every paginated query (Issues #574, #972).
//!
//! The contract exposes the following entrypoints that accept `limit` and/or
//! `offset` parameters. Each one must reject `limit == 0` and
//! `limit > MAX_PAGE_SIZE` with `ContractError::PageSizeExceeded` (code 94)
//! before scanning storage, and must accept `limit == MAX_PAGE_SIZE`:
//!
//! Cursor-based queries (queries.rs):
//! - `get_precision_predictions_cursor(cursor, limit)`
//! - `get_updown_positions_cursor(cursor, limit)`
//! - `get_leaderboard_by_wins(cursor, limit)`
//! - `get_leaderboard_by_streak(cursor, limit)`
//!
//! Offset/limit queries (queries.rs):
//! - `get_precision_predictions_page(offset, limit)`
//! - `get_updown_positions_page(offset, limit)`
//! - `get_user_archive_history(user, offset, limit)`
//! - `get_recent_archived_rounds(limit)`
//!
//! Season leaderboard queries (leaderboard.rs):
//! - `get_season_leaderboard_by_wins(season_id, offset, limit)`
//! - `get_season_leaderboard_by_streak(season_id, offset, limit)`

use crate::common::MAX_PAGE_SIZE;
use crate::contract::VirtualTokenContract;
use crate::errors::ContractError;
use crate::leaderboard::{
    get_season_leaderboard_by_streak, get_season_leaderboard_by_wins,
};
use crate::queries::{
    get_leaderboard_by_streak, get_leaderboard_by_wins, get_precision_predictions_cursor,
    get_precision_predictions_page, get_recent_archived_rounds, get_updown_positions_cursor,
    get_updown_positions_page, get_user_archive_history,
};
use soroban_sdk::testutils::Address as _;
use soroban_sdk::{Address, Env};

#[test]
fn paginated_queries_reject_zero_and_over_limit_before_scanning_storage() {
    let env = Env::default();
    let user = Address::generate(&env);
    let invalid_limits = [0, MAX_PAGE_SIZE + 1, u32::MAX];

    for limit in invalid_limits {
        assert!(matches!(
            get_precision_predictions_cursor(env.clone(), None, limit),
            Err(ContractError::PageSizeExceeded)
        ));
        assert!(matches!(
            get_updown_positions_cursor(env.clone(), None, limit),
            Err(ContractError::PageSizeExceeded)
        ));
        assert!(matches!(
            get_leaderboard_by_wins(env.clone(), None, limit),
            Err(ContractError::PageSizeExceeded)
        ));
        assert!(matches!(
            get_leaderboard_by_streak(env.clone(), None, limit),
            Err(ContractError::PageSizeExceeded)
        ));
        assert!(matches!(
            get_precision_predictions_page(env.clone(), 0, limit),
            Err(ContractError::PageSizeExceeded)
        ));
        assert!(matches!(
            get_updown_positions_page(env.clone(), 0, limit),
            Err(ContractError::PageSizeExceeded)
        ));
        assert!(matches!(
            get_user_archive_history(env.clone(), user.clone(), 0, limit),
            Err(ContractError::PageSizeExceeded)
        ));
        assert!(matches!(
            get_recent_archived_rounds(env.clone(), limit),
            Err(ContractError::PageSizeExceeded)
        ));
        assert!(matches!(
            get_season_leaderboard_by_wins(env.clone(), 1, 0, limit),
            Err(ContractError::PageSizeExceeded)
        ));
        assert!(matches!(
            get_season_leaderboard_by_streak(env.clone(), 1, 0, limit),
            Err(ContractError::PageSizeExceeded)
        ));
    }
}

#[test]
fn paginated_queries_accept_exactly_max_page_size() {
    let env = Env::default();
    let user = Address::generate(&env);
    let contract_id = env.register(VirtualTokenContract, ());

    env.as_contract(&contract_id, || {
        assert!(get_precision_predictions_cursor(env.clone(), None, MAX_PAGE_SIZE).is_ok());
        assert!(get_updown_positions_cursor(env.clone(), None, MAX_PAGE_SIZE).is_ok());
        assert!(get_leaderboard_by_wins(env.clone(), None, MAX_PAGE_SIZE).is_ok());
        assert!(get_leaderboard_by_streak(env.clone(), None, MAX_PAGE_SIZE).is_ok());
        assert!(get_precision_predictions_page(env.clone(), 0, MAX_PAGE_SIZE).is_ok());
        assert!(get_updown_positions_page(env.clone(), 0, MAX_PAGE_SIZE).is_ok());
        assert!(get_user_archive_history(env.clone(), user, 0, MAX_PAGE_SIZE).is_ok());
        assert!(get_recent_archived_rounds(env.clone(), MAX_PAGE_SIZE).is_ok());
        assert!(get_season_leaderboard_by_wins(env.clone(), 1, 0, MAX_PAGE_SIZE).is_ok());
        assert!(get_season_leaderboard_by_streak(env.clone(), 1, 0, MAX_PAGE_SIZE).is_ok());
    });
}
