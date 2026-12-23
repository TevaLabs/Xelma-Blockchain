// SPDX-License-Identifier: MIT
//! Tests for the bounded, all-or-nothing `claim_many` batch claim API (Issue #277).

use crate::contract::{VirtualTokenContract, VirtualTokenContractClient};
use crate::errors::ContractError;
use crate::types::DataKey;
use soroban_sdk::xdr::ContractEventType;
use soroban_sdk::{
    contract, contractimpl, symbol_short,
    testutils::{Address as _, MockAuth, MockAuthInvoke},
    Address, Env, IntoVal, Vec,
};

/// `claim_many`'s hard cap, mirrored here so the "over cap" test stays in
/// sync with the contract without importing a private constant.
const MAX_CLAIM_BATCH_SIZE: u32 = 50;

fn setup() -> (Env, Address, VirtualTokenContractClient<'static>) {
    let env = Env::default();
    env.mock_all_auths();
    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);
    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    client.initialize(&admin, &oracle);
    (env, contract_id, client)
}

/// Directly writes a user's pending winnings, bypassing the full bet/resolve
/// flow so these tests can focus purely on `claim_many`'s batch semantics.
fn set_pending(env: &Env, contract_id: &Address, user: &Address, amount: i128) {
    env.as_contract(contract_id, || {
        env.storage()
            .persistent()
            .set(&DataKey::PendingWinnings(user.clone()), &amount);
    });
}

fn get_pending(env: &Env, contract_id: &Address, user: &Address) -> i128 {
    env.as_contract(contract_id, || {
        env.storage()
            .persistent()
            .get(&DataKey::PendingWinnings(user.clone()))
            .unwrap_or(0)
    })
}

/// Directly writes a user's balance, used to stage overflow conditions.
fn set_balance(env: &Env, contract_id: &Address, user: &Address, amount: i128) {
    env.as_contract(contract_id, || {
        env.storage()
            .persistent()
            .set(&DataKey::Balance(user.clone()), &amount);
    })
}

/// Counts the contract events recorded by the host, split into
/// `(committed, from_failed_call)`.
///
/// The host keeps events emitted by an invocation that later failed, but marks
/// them with `failed_call = true` so they stay out of the committed event
/// stream. `Events::all()` drops that flag, which would make a rolled-back
/// batch look like it published claim events, so the host events are read
/// directly here.
fn contract_event_counts(env: &Env) -> (usize, usize) {
    let mut committed = 0usize;
    let mut failed = 0usize;
    for event in env.host().get_events().unwrap().0.iter() {
        if event.event.type_ != ContractEventType::Contract {
            continue;
        }
        if event.failed_call {
            failed += 1;
        } else {
            committed += 1;
        }
    }
    (committed, failed)
}

#[test]
fn test_claim_many_happy_path_multiple_users() {
    let (env, contract_id, client) = setup();

    let alice = Address::generate(&env);
    let bob = Address::generate(&env);
    let carol = Address::generate(&env);
    set_pending(&env, &contract_id, &alice, 100);
    set_pending(&env, &contract_id, &bob, 250);
    set_pending(&env, &contract_id, &carol, 0); // no pending winnings

    let mut users: Vec<Address> = Vec::new(&env);
    users.push_back(alice.clone());
    users.push_back(bob.clone());
    users.push_back(carol.clone());

    let amounts = client.claim_many(&users);

    assert_eq!(amounts.len(), 3);
    assert_eq!(amounts.get(0).unwrap(), 100);
    assert_eq!(amounts.get(1).unwrap(), 250);
    assert_eq!(amounts.get(2).unwrap(), 0); // no-op, not an error

    assert_eq!(client.balance(&alice), 100);
    assert_eq!(client.balance(&bob), 250);
    assert_eq!(client.balance(&carol), 0);

    // Pending winnings slots are cleared for claimed users.
    assert_eq!(get_pending(&env, &contract_id, &alice), 0);
    assert_eq!(get_pending(&env, &contract_id, &bob), 0);

    // A second claim in a new batch is a safe no-op (already claimed).
    let amounts_again = client.claim_many(&users);
    assert_eq!(amounts_again.get(0).unwrap(), 0);
    assert_eq!(amounts_again.get(1).unwrap(), 0);
}

#[test]
fn test_claim_many_empty_batch_returns_empty_vec() {
    let (env, _contract_id, client) = setup();
    let users: Vec<Address> = Vec::new(&env);
    let amounts = client.claim_many(&users);
    assert_eq!(amounts.len(), 0);
}

#[test]
fn test_claim_many_rejects_batch_over_cap() {
    let (env, contract_id, client) = setup();

    let mut users: Vec<Address> = Vec::new(&env);
    for _ in 0..(MAX_CLAIM_BATCH_SIZE + 1) {
        let user = Address::generate(&env);
        set_pending(&env, &contract_id, &user, 10);
        users.push_back(user);
    }
    assert_eq!(users.len(), MAX_CLAIM_BATCH_SIZE + 1);

    let result = client.try_claim_many(&users);
    assert_eq!(result, Err(Ok(ContractError::ClaimBatchTooLarge)));

    // No user's pending winnings should have been touched.
    for i in 0..users.len() {
        let user = users.get(i).unwrap();
        assert_eq!(get_pending(&env, &contract_id, &user), 10);
    }
}

#[test]
fn test_claim_many_accepts_batch_exactly_at_cap() {
    let (env, contract_id, client) = setup();

    let mut users: Vec<Address> = Vec::new(&env);
    for _ in 0..MAX_CLAIM_BATCH_SIZE {
        let user = Address::generate(&env);
        set_pending(&env, &contract_id, &user, 1);
        users.push_back(user);
    }

    let amounts = client.claim_many(&users);
    assert_eq!(amounts.len(), MAX_CLAIM_BATCH_SIZE);
    for i in 0..amounts.len() {
        assert_eq!(amounts.get(i).unwrap(), 1);
    }
}

#[test]
fn test_claim_many_rejects_duplicate_address() {
    let (env, contract_id, client) = setup();

    let alice = Address::generate(&env);
    let bob = Address::generate(&env);
    set_pending(&env, &contract_id, &alice, 100);
    set_pending(&env, &contract_id, &bob, 100);

    let mut users: Vec<Address> = Vec::new(&env);
    users.push_back(alice.clone());
    users.push_back(bob.clone());
    users.push_back(alice.clone()); // duplicate

    let result = client.try_claim_many(&users);
    assert_eq!(result, Err(Ok(ContractError::DuplicateClaimAddress)));

    // Neither user should have been paid out — the whole batch is rejected
    // before any mutation happens.
    assert_eq!(get_pending(&env, &contract_id, &alice), 100);
    assert_eq!(get_pending(&env, &contract_id, &bob), 100);
    assert_eq!(client.balance(&alice), 0);
    assert_eq!(client.balance(&bob), 0);
}

#[test]
fn test_claim_many_rejects_when_fully_paused() {
    let (env, contract_id, client) = setup();

    let alice = Address::generate(&env);
    set_pending(&env, &contract_id, &alice, 100);

    client.pause_contract();

    let mut users: Vec<Address> = Vec::new(&env);
    users.push_back(alice.clone());

    let result = client.try_claim_many(&users);
    assert_eq!(result, Err(Ok(ContractError::ContractPaused)));
    assert_eq!(get_pending(&env, &contract_id, &alice), 100);
}

// ─── Mid-batch failure: all-or-nothing rollback (Issue #973) ─────────────────
//
// `claim_many` applies each user's effects (pending-winnings removal, balance
// credit, event publication) as it walks the batch. A failure on a later
// address must undo the effects already applied to earlier addresses. These
// tests pin the host-level guarantee instead of assuming it: storage writes are
// discarded, and events published in the failed frame are flagged
// `failed_call`, so they never reach the committed event stream.
//
// `Env::as_contract` (used by the storage helpers below) starts a fresh
// recording context in the test host, so event counts are sampled immediately
// after the call under test, before any helper performs a direct storage read.

/// Second address overflows `balance + pending` after the first address was
/// already fully processed (pending cleared, balance credited, event
/// published). The whole batch must roll back.
#[test]
fn test_claim_many_mid_batch_overflow_rolls_back_earlier_claims() {
    let (env, contract_id, client) = setup();

    let alice = Address::generate(&env);
    let bob = Address::generate(&env);
    set_pending(&env, &contract_id, &alice, 100);
    set_balance(&env, &contract_id, &alice, 5);
    set_pending(&env, &contract_id, &bob, 1);
    set_balance(&env, &contract_id, &bob, i128::MAX); // 1 + i128::MAX overflows

    let mut users: Vec<Address> = Vec::new(&env);
    users.push_back(alice.clone());
    users.push_back(bob.clone());

    let result = client.try_claim_many(&users);
    assert_eq!(result, Err(Ok(ContractError::PayoutOverflow)));

    let (committed, failed) = contract_event_counts(&env);
    assert_eq!(committed, 0, "a failed batch commits no claim event");
    assert_eq!(
        failed, 1,
        "alice's event was published before bob failed and is flagged failed_call"
    );

    // Alice was processed before bob failed — her effects must be gone.
    assert_eq!(
        get_pending(&env, &contract_id, &alice),
        100,
        "alice pending winnings must be restored after the batch fails"
    );
    assert_eq!(
        client.balance(&alice),
        5,
        "alice balance must be unchanged after the batch fails"
    );

    // Bob's own state is untouched as well.
    assert_eq!(get_pending(&env, &contract_id, &bob), 1);
    assert_eq!(client.balance(&bob), i128::MAX);
}

/// Second address never authorizes the batch. The first address was already
/// paid out before `user.require_auth()` failed for bob, so this exercises the
/// same rollback path for an authorization failure rather than an overflow.
#[test]
fn test_claim_many_mid_batch_auth_failure_rolls_back_earlier_claims() {
    let env = Env::default();
    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);
    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);

    env.mock_auths(&[MockAuth {
        address: &admin,
        invoke: &MockAuthInvoke {
            contract: &contract_id,
            fn_name: "initialize",
            args: (&admin, &oracle).into_val(&env),
            sub_invokes: &[],
        },
    }]);
    client.initialize(&admin, &oracle);

    let alice = Address::generate(&env);
    let bob = Address::generate(&env);
    set_pending(&env, &contract_id, &alice, 100);
    set_balance(&env, &contract_id, &alice, 5);
    set_pending(&env, &contract_id, &bob, 250);

    let mut users: Vec<Address> = Vec::new(&env);
    users.push_back(alice.clone());
    users.push_back(bob.clone());

    // Only alice signs this batch; bob's authorization is missing.
    env.mock_auths(&[MockAuth {
        address: &alice,
        invoke: &MockAuthInvoke {
            contract: &contract_id,
            fn_name: "claim_many",
            args: (&users,).into_val(&env),
            sub_invokes: &[],
        },
    }]);

    let result = client.try_claim_many(&users);
    assert!(
        result.is_err(),
        "batch must fail when a later address has not authorized the claim"
    );

    let (committed, failed) = contract_event_counts(&env);
    assert_eq!(
        committed, 0,
        "an authorization failure commits no claim event"
    );
    assert_eq!(
        failed, 1,
        "alice's event was published before bob failed and is flagged failed_call"
    );

    assert_eq!(
        get_pending(&env, &contract_id, &alice),
        100,
        "alice pending winnings must be restored when bob's auth fails"
    );
    assert_eq!(
        client.balance(&alice),
        5,
        "alice balance must be unchanged when bob's auth fails"
    );
    assert_eq!(get_pending(&env, &contract_id, &bob), 250);
    assert_eq!(client.balance(&bob), 0);
}

/// A duplicate of the second distinct address is rejected during the up-front
/// checks, before the loop applies any effect. This keeps the pre-existing
/// all-or-nothing duplicate validation (Issue #277) pinned.
#[test]
fn test_claim_many_duplicate_second_address_rejected_before_effects() {
    let (env, contract_id, client) = setup();

    let alice = Address::generate(&env);
    let bob = Address::generate(&env);
    set_pending(&env, &contract_id, &alice, 100);
    set_pending(&env, &contract_id, &bob, 250);

    let mut users: Vec<Address> = Vec::new(&env);
    users.push_back(alice.clone());
    users.push_back(bob.clone());
    users.push_back(bob.clone()); // duplicate of the second address

    let result = client.try_claim_many(&users);
    assert_eq!(result, Err(Ok(ContractError::DuplicateClaimAddress)));

    let (committed, failed) = contract_event_counts(&env);
    assert_eq!(committed, 0, "a rejected duplicate batch emits no event");
    assert_eq!(failed, 0, "no user was processed before the rejection");

    assert_eq!(get_pending(&env, &contract_id, &alice), 100);
    assert_eq!(get_pending(&env, &contract_id, &bob), 250);
    assert_eq!(client.balance(&alice), 0);
    assert_eq!(client.balance(&bob), 0);
}

/// Positive control for the event assertions in the rollback tests: the same
/// staged batch that fails on overflow commits one claim event per paid user
/// when the overflow condition is removed.
#[test]
fn test_claim_many_successful_batch_commits_one_event_per_user() {
    let (env, contract_id, client) = setup();

    let alice = Address::generate(&env);
    let bob = Address::generate(&env);
    set_pending(&env, &contract_id, &alice, 100);
    set_balance(&env, &contract_id, &alice, 5);
    set_pending(&env, &contract_id, &bob, 250);

    let mut users: Vec<Address> = Vec::new(&env);
    users.push_back(alice.clone());
    users.push_back(bob.clone());

    let amounts = client.claim_many(&users);

    let (committed, failed) = contract_event_counts(&env);
    assert_eq!(committed, 2, "one committed claim event per paid user");
    assert_eq!(failed, 0, "a successful batch has no failed-call events");

    assert_eq!(amounts.get(0).unwrap(), 100);
    assert_eq!(amounts.get(1).unwrap(), 250);
    assert_eq!(client.balance(&alice), 105);
    assert_eq!(client.balance(&bob), 250);
    assert_eq!(get_pending(&env, &contract_id, &alice), 0);
    assert_eq!(get_pending(&env, &contract_id, &bob), 0);
}

/// Token that tracks balances and rejects payouts to one configured address.
/// Used to fail the batch on a later address while an earlier address has
/// already been paid in tokens.
#[contract]
pub struct PayoutRejectingToken;

#[contractimpl]
impl PayoutRejectingToken {
    pub fn configure(env: Env, blocked: Address) {
        env.storage()
            .instance()
            .set(&symbol_short!("blocked"), &blocked);
    }

    pub fn mint(env: Env, to: Address, amount: i128) {
        let key = (symbol_short!("bal"), to);
        let current: i128 = env.storage().persistent().get(&key).unwrap_or(0);
        env.storage().persistent().set(&key, &(current + amount));
    }

    pub fn balance(env: Env, id: Address) -> i128 {
        env.storage()
            .persistent()
            .get(&(symbol_short!("bal"), id))
            .unwrap_or(0)
    }

    pub fn transfer(env: Env, from: Address, to: Address, amount: i128) {
        let blocked: Option<Address> = env.storage().instance().get(&symbol_short!("blocked"));
        if blocked == Some(to.clone()) {
            panic!("payout rejected");
        }
        let (from_key, to_key) = ((symbol_short!("bal"), from), (symbol_short!("bal"), to));
        let from_balance: i128 = env.storage().persistent().get(&from_key).unwrap_or(0);
        let to_balance: i128 = env.storage().persistent().get(&to_key).unwrap_or(0);
        if from_balance < amount {
            panic!("insufficient balance");
        }
        env.storage()
            .persistent()
            .set(&from_key, &(from_balance - amount));
        env.storage()
            .persistent()
            .set(&to_key, &(to_balance + amount));
    }
}

/// In RealToken mode the per-address Interaction is a real cross-contract
/// token transfer. A failure on a later address must also revert the token
/// transfers already paid to earlier addresses, so the escrow and the users'
/// wallets stay consistent with the still-unclaimed `PendingWinnings`.
#[test]
fn test_claim_many_real_token_mid_batch_failure_reverts_token_payouts() {
    let (env, contract_id, client) = setup();

    let alice = Address::generate(&env);
    let bob = Address::generate(&env);
    let token_id = env.register(PayoutRejectingToken, ());
    let token = PayoutRejectingTokenClient::new(&env, &token_id);
    token.configure(&bob);
    client.set_collateral_token(&token_id);
    token.mint(&contract_id, &1_000);

    set_pending(&env, &contract_id, &alice, 100);
    set_pending(&env, &contract_id, &bob, 250);

    let mut users: Vec<Address> = Vec::new(&env);
    users.push_back(alice.clone());
    users.push_back(bob.clone());

    let result = client.try_claim_many(&users);
    assert_eq!(result, Err(Ok(ContractError::CollateralTransferFailed)));

    let (committed, failed) = contract_event_counts(&env);
    assert_eq!(committed, 0, "a failed batch commits no claim event");
    assert_eq!(
        failed, 1,
        "alice's claim event was published before bob's payout failed"
    );

    assert_eq!(
        token.balance(&alice),
        0,
        "alice's token payout must be reverted with the batch"
    );
    assert_eq!(
        token.balance(&contract_id),
        1_000,
        "escrow must be untouched after the reverted batch"
    );
    assert_eq!(
        get_pending(&env, &contract_id, &alice),
        100,
        "alice must still be able to claim after the batch fails"
    );
    assert_eq!(get_pending(&env, &contract_id, &bob), 250);

    // Retry once the token accepts the payout: the batch now pays both users.
    token.configure(&Address::generate(&env));
    client.claim_many(&users);
    assert_eq!(token.balance(&alice), 100);
    assert_eq!(token.balance(&bob), 250);
    assert_eq!(token.balance(&contract_id), 650);
    assert_eq!(get_pending(&env, &contract_id, &alice), 0);
    assert_eq!(get_pending(&env, &contract_id, &bob), 0);
}
