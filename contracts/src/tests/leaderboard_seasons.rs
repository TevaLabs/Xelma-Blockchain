// SPDX-License-Identifier: MIT
//! Tests for seasonal leaderboards: season-scoped stats independent of the
//! lifetime leaderboard, archive-on-reset, scoped queries, and boundaries.

use crate::contract::{VirtualTokenContract, VirtualTokenContractClient};
use crate::errors::ContractError;
use soroban_sdk::{
    testutils::{Address as _, Ledger as _},
    Address, Env,
};

fn setup_contract(env: &Env) -> (VirtualTokenContractClient<'_>, Address, Address, Address) {
    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(env, &contract_id);
    let admin = Address::generate(env);
    let oracle = Address::generate(env);

    env.mock_all_auths();
    client.initialize(&admin, &oracle);

    (client, contract_id, admin, oracle)
}

fn win(env: &Env, contract_id: &Address, user: &Address) {
    env.as_contract(contract_id, || {
        VirtualTokenContract::_update_stats_win(env, user.clone()).unwrap();
    });
}

fn lose(env: &Env, contract_id: &Address, user: &Address) {
    env.as_contract(contract_id, || {
        VirtualTokenContract::_update_stats_loss(env, user.clone()).unwrap();
    });
}

// ─── Defaults ─────────────────────────────────────────────────────────────────

#[test]
fn test_season_defaults_to_one_and_starts_empty() {
    let env = Env::default();
    let (client, _cid, _admin, _oracle) = setup_contract(&env);

    assert_eq!(client.get_current_season_id(), 1);
    assert_eq!(client.get_season_leaderboard_by_wins(&1, &0, &10).len(), 0);
    assert_eq!(
        client.get_season_leaderboard_by_streak(&1, &0, &10).len(),
        0
    );

    let alice = Address::generate(&env);
    let stats = client.get_season_user_stats(&1, &alice);
    assert_eq!(stats.total_wins, 0);
    assert_eq!(stats.total_losses, 0);
    assert_eq!(stats.current_streak, 0);
    assert_eq!(stats.best_streak, 0);
}

// ─── Season-scoped stats independent of lifetime stats ────────────────────────

#[test]
fn test_season_stats_track_alongside_lifetime_stats() {
    let env = Env::default();
    let (client, contract_id, _admin, _oracle) = setup_contract(&env);
    let alice = Address::generate(&env);

    win(&env, &contract_id, &alice);
    win(&env, &contract_id, &alice);
    lose(&env, &contract_id, &alice);

    let lifetime = client.get_user_stats(&alice);
    let season = client.get_season_user_stats(&1, &alice);

    assert_eq!(lifetime.total_wins, 2);
    assert_eq!(lifetime.total_losses, 1);
    assert_eq!(lifetime.best_streak, 2);
    assert_eq!(lifetime.current_streak, 0);

    // With only season 1 ever active, season-scoped and lifetime counters
    // agree exactly — the two ledgers are independent, not linked.
    assert_eq!(season.total_wins, lifetime.total_wins);
    assert_eq!(season.total_losses, lifetime.total_losses);
    assert_eq!(season.best_streak, lifetime.best_streak);
    assert_eq!(season.current_streak, lifetime.current_streak);
}

// ─── Ordering and pagination ──────────────────────────────────────────────────

#[test]
fn test_season_leaderboard_ordering_and_pagination() {
    let env = Env::default();
    let (client, contract_id, _admin, _oracle) = setup_contract(&env);

    let alice = Address::generate(&env);
    let bob = Address::generate(&env);
    let carol = Address::generate(&env);

    for _ in 0..3 {
        win(&env, &contract_id, &alice);
    }
    for _ in 0..5 {
        win(&env, &contract_id, &bob);
    }
    for _ in 0..2 {
        win(&env, &contract_id, &carol);
    }

    let page = client.get_season_leaderboard_by_wins(&1, &0, &10);
    assert_eq!(page.len(), 3);
    assert_eq!(page.get(0).unwrap().user, bob);
    assert_eq!(page.get(0).unwrap().wins, 5);
    assert_eq!(page.get(1).unwrap().user, alice);
    assert_eq!(page.get(1).unwrap().wins, 3);
    assert_eq!(page.get(2).unwrap().user, carol);
    assert_eq!(page.get(2).unwrap().wins, 2);

    // offset 1, limit 1 -> Alice only.
    let page = client.get_season_leaderboard_by_wins(&1, &1, &1);
    assert_eq!(page.len(), 1);
    assert_eq!(page.get(0).unwrap().user, alice);
}

// ─── Archive on reset, scoped queries, lifetime untouched ──────────────────────

/// Covers all three acceptance criteria at once: archives are preserved,
/// queries stay scoped to the season they name, and the lifetime leaderboard
/// is never wiped by a season reset.
#[test]
fn test_reset_season_archives_scopes_queries_and_preserves_lifetime_history() {
    let env = Env::default();
    let (client, contract_id, _admin, _oracle) = setup_contract(&env);

    let alice = Address::generate(&env);
    let bob = Address::generate(&env);

    for _ in 0..3 {
        win(&env, &contract_id, &alice);
    }
    for _ in 0..5 {
        win(&env, &contract_id, &bob);
    }

    let new_season_id = client.reset_leaderboard_season();
    assert_eq!(new_season_id, 2);
    assert_eq!(client.get_current_season_id(), 2);

    // Archive preserved: season 1's frozen ranking is retrievable directly...
    let archive = client
        .get_season_archive(&1)
        .expect("season 1 must be archived");
    assert_eq!(archive.season_id, 1);
    assert_eq!(archive.participant_count, 2);
    assert_eq!(archive.wins.len(), 2);
    assert_eq!(archive.wins.get(0).unwrap().user, bob);
    assert_eq!(archive.wins.get(0).unwrap().wins, 5);
    assert_eq!(archive.wins.get(1).unwrap().user, alice);
    assert_eq!(archive.wins.get(1).unwrap().wins, 3);

    // ...and transparently through the same paginated query used for the
    // live leaderboard, now routed to the frozen snapshot.
    let season1_page = client.get_season_leaderboard_by_wins(&1, &0, &10);
    assert_eq!(season1_page.len(), 2);
    assert_eq!(season1_page.get(0).unwrap().user, bob);
    assert_eq!(season1_page.get(0).unwrap().wins, 5);

    // Queries scoped: the new active season starts completely empty.
    let season2_page = client.get_season_leaderboard_by_wins(&2, &0, &10);
    assert_eq!(season2_page.len(), 0);

    // A fresh win in season 2 only affects season 2's ranking and stats —
    // season 1's frozen numbers for the same user are untouched.
    win(&env, &contract_id, &alice);
    assert_eq!(client.get_season_user_stats(&2, &alice).total_wins, 1);
    assert_eq!(client.get_season_user_stats(&1, &alice).total_wins, 3);

    let season2_page = client.get_season_leaderboard_by_wins(&2, &0, &10);
    assert_eq!(season2_page.len(), 1);
    assert_eq!(season2_page.get(0).unwrap().user, alice);
    assert_eq!(season2_page.get(0).unwrap().wins, 1);

    // Lifetime history is never wiped by the reset: it reflects every win
    // across both seasons combined (Bob=5, Alice=3+1=4).
    let (items, _cursor) = client.get_leaderboard_by_wins(&None, &10);
    assert_eq!(items.len(), 2);
    assert_eq!(items.get(0).unwrap().user, bob);
    assert_eq!(items.get(0).unwrap().stats.total_wins, 5);
    assert_eq!(items.get(1).unwrap().user, alice);
    assert_eq!(items.get(1).unwrap().stats.total_wins, 4);
}

// ─── Boundary tests ────────────────────────────────────────────────────────────

#[test]
fn test_season_boundary_unknown_and_zero_season_ids_return_empty() {
    let env = Env::default();
    let (client, _cid, _admin, _oracle) = setup_contract(&env);

    // Season 0 never existed (seasons start at 1).
    assert_eq!(client.get_season_leaderboard_by_wins(&0, &0, &10).len(), 0);
    assert_eq!(
        client.get_season_leaderboard_by_streak(&0, &0, &10).len(),
        0
    );
    assert!(client.get_season_archive(&0).is_none());

    // A season far beyond anything ever reset.
    assert_eq!(
        client.get_season_leaderboard_by_wins(&999, &0, &10).len(),
        0
    );
    assert!(client.get_season_archive(&999).is_none());
}

#[test]
fn test_season_boundary_reset_with_zero_participants() {
    let env = Env::default();
    let (client, _cid, _admin, _oracle) = setup_contract(&env);

    // Nobody has ever won or lost — reset must still succeed and advance.
    let new_season_id = client.reset_leaderboard_season();
    assert_eq!(new_season_id, 2);

    let archive = client
        .get_season_archive(&1)
        .expect("empty season must still archive");
    assert_eq!(archive.participant_count, 0);
    assert_eq!(archive.wins.len(), 0);
    assert_eq!(archive.streak.len(), 0);
}

#[test]
fn test_season_boundary_pagination_offset_at_and_beyond_total() {
    let env = Env::default();
    let (client, contract_id, _admin, _oracle) = setup_contract(&env);

    let alice = Address::generate(&env);
    win(&env, &contract_id, &alice);

    // offset == total -> empty, not an error.
    assert_eq!(client.get_season_leaderboard_by_wins(&1, &1, &10).len(), 0);
    // offset beyond total -> empty.
    assert_eq!(client.get_season_leaderboard_by_wins(&1, &50, &10).len(), 0);
    // limit larger than remaining entries returns only what exists.
    assert_eq!(client.get_season_leaderboard_by_wins(&1, &0, &100).len(), 1);
}

#[test]
fn test_season_boundary_consecutive_resets_keep_independent_archives() {
    let env = Env::default();
    let (client, contract_id, _admin, _oracle) = setup_contract(&env);

    // Season 1: nobody plays.
    assert_eq!(client.reset_leaderboard_season(), 2);

    // Season 2: Bob wins once.
    let bob = Address::generate(&env);
    win(&env, &contract_id, &bob);
    assert_eq!(client.reset_leaderboard_season(), 3);

    assert_eq!(client.get_current_season_id(), 3);

    // Both prior archives remain independently correct — the second reset
    // must not have overwritten or merged into the first.
    let archive1 = client.get_season_archive(&1).unwrap();
    assert_eq!(archive1.participant_count, 0);
    assert_eq!(archive1.wins.len(), 0);

    let archive2 = client.get_season_archive(&2).unwrap();
    assert_eq!(archive2.participant_count, 1);
    assert_eq!(archive2.wins.get(0).unwrap().user, bob);
    assert_eq!(archive2.wins.get(0).unwrap().wins, 1);

    // Season 3 (active) is empty.
    assert_eq!(client.get_season_leaderboard_by_wins(&3, &0, &10).len(), 0);
}

// ─── Epoch mint budget is season-independent (Issue #980) ─────────────────────

/// Mirrors `common::EPOCH_LEDGERS` — the faucet budget rolls with the epoch,
/// never with the leaderboard season.
const EPOCH_LEDGERS: u32 = 1440;
/// vXLM handed to every first-time minter by `mint_initial`.
const MINT_INITIAL_AMOUNT: i128 = 1000_0000000;

/// Amount already consumed from the current epoch's faucet budget
/// (`EpMintCsm`, temporary storage).
fn epoch_consumed(env: &Env, contract_id: &Address) -> i128 {
    env.as_contract(contract_id, || {
        env.storage()
            .temporary()
            .get(&soroban_sdk::symbol_short!("EpMintCsm"))
            .unwrap_or(0)
    })
}

#[test]
fn test_season_reset_does_not_clear_epoch_mint_budget() {
    let env = Env::default();
    let (client, contract_id, _admin, _oracle) = setup_contract(&env);

    // Two mints of headroom.
    client.set_epoch_mint_budget(&(2 * MINT_INITIAL_AMOUNT));
    client.mint_initial(&Address::generate(&env));
    client.mint_initial(&Address::generate(&env));
    assert_eq!(
        client.get_epoch_mint_budget(),
        2 * MINT_INITIAL_AMOUNT,
        "budget should be stored as configured"
    );
    assert_eq!(
        epoch_consumed(&env, &contract_id),
        2 * MINT_INITIAL_AMOUNT,
        "both mints should be charged to the current epoch"
    );

    // Season resets archive rankings only. They must not hand out a fresh
    // faucet allowance inside the same epoch.
    client.reset_leaderboard_season();
    client.reset_leaderboard_season();
    assert_eq!(client.get_current_season_id(), 3);

    assert_eq!(
        client.get_epoch_mint_budget(),
        2 * MINT_INITIAL_AMOUNT,
        "season reset must not rewrite the admin-owned epoch budget"
    );
    assert_eq!(
        epoch_consumed(&env, &contract_id),
        2 * MINT_INITIAL_AMOUNT,
        "season reset must not clear or rewind the epoch mint counter"
    );

    // Still exhausted: resetting the season is not a way around the cap.
    let user = Address::generate(&env);
    let exhausted = match client.try_mint_initial(&user) {
        Err(Ok(e)) => e,
        _ => panic!("resetting the season must not reopen the exhausted faucet"),
    };
    assert_eq!(
        exhausted,
        soroban_sdk::Error::from_contract_error(ContractError::EpochBudgetExceeded as u32)
    );

    // Only crossing an epoch boundary rolls the counter — that part is intended.
    env.ledger().with_mut(|li| {
        li.sequence_number += EPOCH_LEDGERS;
    });
    assert_eq!(client.mint_initial(&user), MINT_INITIAL_AMOUNT);
    assert_eq!(epoch_consumed(&env, &contract_id), MINT_INITIAL_AMOUNT);

    // …and another season reset on top of the new epoch still does not roll it.
    client.reset_leaderboard_season();
    assert_eq!(
        epoch_consumed(&env, &contract_id),
        MINT_INITIAL_AMOUNT,
        "season reset in a new epoch must not reset that epoch's consumption"
    );
}
