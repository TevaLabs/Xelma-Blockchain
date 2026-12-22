// SPDX-License-Identifier: MIT
//! Adversarial boundary tests for bounded cursor queries (Issue #574) and
//! page-boundary tests for the position/prediction cursors (Issue #1045).
//!
//! `get_updown_positions_cursor` and `get_precision_predictions_cursor` are not
//! contract entrypoints, so they are called directly inside `as_contract`.

use crate::common::{sort_addresses, MAX_PAGE_SIZE};
use crate::contract::{VirtualTokenContract, VirtualTokenContractClient};
use crate::errors::ContractError;
use crate::queries::{
    get_leaderboard_by_streak, get_leaderboard_by_wins, get_precision_predictions_cursor,
    get_updown_positions_cursor,
};
use crate::types::{BetSide, PrecisionPrediction, UserPosition};
use soroban_sdk::{testutils::Address as _, Address, BytesN, Env, Vec};

const STAKE: i128 = 10_0000000;
const START_PRICE: u128 = 1_0000000;
const UPDOWN: u32 = 0;
const PRECISION: u32 = 1;

type UpDownPage = (Vec<(Address, UserPosition)>, Option<Address>);
type PrecisionPage = (Vec<PrecisionPrediction>, Option<Address>);

fn setup<'a>() -> (Env, VirtualTokenContractClient<'a>) {
    let env = Env::default();
    env.mock_all_auths();
    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);
    client.initialize(&Address::generate(&env), &Address::generate(&env));
    (env, client)
}

/// Generates `n` funded users, returned in the ascending order the cursors use.
fn funded_users(env: &Env, client: &VirtualTokenContractClient, n: u32) -> Vec<Address> {
    let mut users = Vec::new(env);
    for _ in 0..n {
        let user = Address::generate(env);
        client.mint_initial(&user);
        users.push_back(user);
    }
    sort_addresses(users)
}

/// Opens an Up/Down round with `n` bettors.
fn updown_round<'a>(n: u32) -> (Env, VirtualTokenContractClient<'a>, Vec<Address>) {
    let (env, client) = setup();
    let users = funded_users(&env, &client, n);
    client.create_round(&START_PRICE, &Some(UPDOWN));
    for user in users.iter() {
        client.place_bet(&user, &STAKE, &BetSide::Up);
    }
    (env, client, users)
}

/// Opens a Precision round with `n` predictors.
fn precision_round<'a>(n: u32) -> (Env, VirtualTokenContractClient<'a>, Vec<Address>) {
    let (env, client) = setup();
    let users = funded_users(&env, &client, n);
    client.create_round(&START_PRICE, &Some(PRECISION));
    for user in users.iter() {
        client.place_precision_prediction(&user, &STAKE, &START_PRICE);
    }
    (env, client, users)
}

fn updown_page(
    env: &Env,
    client: &VirtualTokenContractClient,
    cursor: Option<Address>,
    limit: u32,
) -> Result<UpDownPage, ContractError> {
    env.as_contract(&client.address, || {
        get_updown_positions_cursor(env.clone(), cursor, limit)
    })
}

fn precision_page(
    env: &Env,
    client: &VirtualTokenContractClient,
    cursor: Option<Address>,
    limit: u32,
) -> Result<PrecisionPage, ContractError> {
    env.as_contract(&client.address, || {
        get_precision_predictions_cursor(env.clone(), cursor, limit)
    })
}

fn updown_users(env: &Env, page: &UpDownPage) -> Vec<Address> {
    let mut users = Vec::new(env);
    for (user, _) in page.0.iter() {
        users.push_back(user);
    }
    users
}

fn precision_users(env: &Env, page: &PrecisionPage) -> Vec<Address> {
    let mut users = Vec::new(env);
    for prediction in page.0.iter() {
        users.push_back(prediction.user);
    }
    users
}

/// Follows `next_cursor` to exhaustion and returns every user in visit order.
fn walk(
    env: &Env,
    mut fetch: impl FnMut(Option<Address>) -> (Vec<Address>, Option<Address>),
) -> Vec<Address> {
    let mut seen = Vec::new(env);
    let mut cursor = None;
    // Bounded so a cursor that fails to advance fails the test instead of hanging.
    for _ in 0..50 {
        let (users, next) = fetch(cursor);
        seen.append(&users);
        if next.is_none() {
            return seen;
        }
        cursor = next;
    }
    panic!("cursor never reached the end");
}

#[test]
fn cursor_queries_reject_zero_and_over_limit_before_scanning_storage() {
    let env = Env::default();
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
    }
}

#[test]
fn cursor_queries_accept_exactly_max_page_size() {
    let (env, client) = setup();

    env.as_contract(&client.address, || {
        assert!(get_precision_predictions_cursor(env.clone(), None, MAX_PAGE_SIZE).is_ok());
        assert!(get_updown_positions_cursor(env.clone(), None, MAX_PAGE_SIZE).is_ok());
        assert!(get_leaderboard_by_wins(env.clone(), None, MAX_PAGE_SIZE).is_ok());
        assert!(get_leaderboard_by_streak(env.clone(), None, MAX_PAGE_SIZE).is_ok());
    });
}

#[test]
fn updown_cursor_first_middle_and_last_page() {
    let (env, client, users) = updown_round(5);

    let first = updown_page(&env, &client, None, 2).unwrap();
    assert_eq!(updown_users(&env, &first), users.slice(0..2));
    assert_eq!(first.1, users.get(1));
    let (_, position) = first.0.get(0).unwrap();
    assert_eq!(position.amount, STAKE);
    assert_eq!(position.side, BetSide::Up);

    let middle = updown_page(&env, &client, first.1, 2).unwrap();
    assert_eq!(updown_users(&env, &middle), users.slice(2..4));
    assert_eq!(middle.1, users.get(3));

    // The last page is short and still returns a cursor; the next call ends it.
    let last = updown_page(&env, &client, middle.1, 2).unwrap();
    assert_eq!(updown_users(&env, &last), users.slice(4..5));
    assert_eq!(last.1, users.get(4));

    let end = updown_page(&env, &client, last.1, 2).unwrap();
    assert_eq!(end, (Vec::new(&env), None));
}

#[test]
fn precision_cursor_first_middle_and_last_page() {
    let (env, client, users) = precision_round(5);

    let first = precision_page(&env, &client, None, 2).unwrap();
    assert_eq!(precision_users(&env, &first), users.slice(0..2));
    assert_eq!(first.1, users.get(1));
    let prediction = first.0.get(0).unwrap();
    assert_eq!(prediction.amount, STAKE);
    assert_eq!(prediction.predicted_price, START_PRICE);

    let middle = precision_page(&env, &client, first.1, 2).unwrap();
    assert_eq!(precision_users(&env, &middle), users.slice(2..4));
    assert_eq!(middle.1, users.get(3));

    let last = precision_page(&env, &client, middle.1, 2).unwrap();
    assert_eq!(precision_users(&env, &last), users.slice(4..5));
    assert_eq!(last.1, users.get(4));

    let end = precision_page(&env, &client, last.1, 2).unwrap();
    assert_eq!(end, (Vec::new(&env), None));
}

#[test]
fn cursors_return_empty_page_without_a_round_or_participants() {
    let (env, client) = setup();
    let stray = Address::generate(&env);

    for cursor in [None, Some(stray)] {
        assert_eq!(
            updown_page(&env, &client, cursor.clone(), 10).unwrap(),
            (Vec::new(&env), None)
        );
        assert_eq!(
            precision_page(&env, &client, cursor, 10).unwrap(),
            (Vec::new(&env), None)
        );
    }

    let (env, client, _) = updown_round(0);
    assert_eq!(
        updown_page(&env, &client, None, 10).unwrap(),
        (Vec::new(&env), None)
    );
    let (env, client, _) = precision_round(0);
    assert_eq!(
        precision_page(&env, &client, None, 10).unwrap(),
        (Vec::new(&env), None)
    );
}

#[test]
fn cursor_past_the_end_returns_empty_page() {
    // The highest address never bets, so it sorts after every participant.
    let (env, client) = setup();
    let users = funded_users(&env, &client, 4);
    let past_end = users.get(3);
    client.create_round(&START_PRICE, &Some(UPDOWN));
    for user in users.slice(0..3).iter() {
        client.place_bet(&user, &STAKE, &BetSide::Down);
    }
    assert_eq!(
        updown_page(&env, &client, past_end, 10).unwrap(),
        (Vec::new(&env), None)
    );

    let (env, client) = setup();
    let users = funded_users(&env, &client, 4);
    let past_end = users.get(3);
    client.create_round(&START_PRICE, &Some(PRECISION));
    for user in users.slice(0..3).iter() {
        client.place_precision_prediction(&user, &STAKE, &START_PRICE);
    }
    assert_eq!(
        precision_page(&env, &client, past_end, 10).unwrap(),
        (Vec::new(&env), None)
    );
}

#[test]
fn cursor_for_a_non_participant_resumes_at_the_next_address() {
    // users[1] is absent from the round; paging from it must not skip users[2].
    let (env, client) = setup();
    let users = funded_users(&env, &client, 4);
    client.create_round(&START_PRICE, &Some(UPDOWN));
    for i in [0, 2, 3] {
        client.place_bet(&users.get(i).unwrap(), &STAKE, &BetSide::Up);
    }
    let page = updown_page(&env, &client, users.get(1), 10).unwrap();
    assert_eq!(updown_users(&env, &page), users.slice(2..4));

    let (env, client) = setup();
    let users = funded_users(&env, &client, 4);
    client.create_round(&START_PRICE, &Some(PRECISION));
    for i in [0, 2, 3] {
        client.place_precision_prediction(&users.get(i).unwrap(), &STAKE, &START_PRICE);
    }
    let page = precision_page(&env, &client, users.get(1), 10).unwrap();
    assert_eq!(precision_users(&env, &page), users.slice(2..4));
}

#[test]
fn over_limit_is_rejected_with_an_active_round() {
    let (env, client, _) = updown_round(2);
    for limit in [0, MAX_PAGE_SIZE + 1, u32::MAX] {
        assert_eq!(
            updown_page(&env, &client, None, limit),
            Err(ContractError::PageSizeExceeded)
        );
    }

    let (env, client, _) = precision_round(2);
    for limit in [0, MAX_PAGE_SIZE + 1, u32::MAX] {
        assert_eq!(
            precision_page(&env, &client, None, limit),
            Err(ContractError::PageSizeExceeded)
        );
    }
}

/// Every participant is visited exactly once, in order, for page sizes that do
/// and do not divide the participant count.
#[test]
fn consecutive_pages_have_no_duplicates_or_gaps() {
    let (env, client, users) = updown_round(7);
    for limit in [1, 2, 3, 7, MAX_PAGE_SIZE] {
        let seen = walk(&env, |cursor| {
            let page = updown_page(&env, &client, cursor, limit).unwrap();
            (updown_users(&env, &page), page.1)
        });
        assert_eq!(seen, users, "updown, limit {limit}");
    }

    let (env, client, users) = precision_round(7);
    for limit in [1, 2, 3, 7, MAX_PAGE_SIZE] {
        let seen = walk(&env, |cursor| {
            let page = precision_page(&env, &client, cursor, limit).unwrap();
            (precision_users(&env, &page), page.1)
        });
        assert_eq!(seen, users, "precision, limit {limit}");
    }
}

/// Unrevealed committers are participants without a stored prediction. A page
/// made up only of them must still advance the cursor, or every later
/// prediction is silently skipped.
#[test]
fn precision_cursor_advances_past_unrevealed_commitments() {
    let (env, client) = setup();
    let users = funded_users(&env, &client, 6);
    client.create_round(&START_PRICE, &Some(PRECISION));
    let mut predictors = Vec::new(&env);
    for (i, user) in users.iter().enumerate() {
        if [0, 1, 3, 5].contains(&i) {
            client.commit_prediction(&user, &BytesN::from_array(&env, &[7; 32]), &STAKE);
        } else {
            client.place_precision_prediction(&user, &STAKE, &START_PRICE);
            predictors.push_back(user);
        }
    }

    let first = precision_page(&env, &client, None, 2).unwrap();
    assert!(first.0.is_empty());
    assert_eq!(first.1, users.get(1));

    for limit in [1, 2, 3, MAX_PAGE_SIZE] {
        let seen = walk(&env, |cursor| {
            let page = precision_page(&env, &client, cursor, limit).unwrap();
            (precision_users(&env, &page), page.1)
        });
        assert_eq!(seen, predictors, "limit {limit}");
    }
}
