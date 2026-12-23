// SPDX-License-Identifier: MIT
//! Comprehensive test suite for Dual-Approval Governance Mechanism (Issue #272)
//! and the on-chain constitution amendment lifecycle (Issue #363, tests #948).

use crate::contract::{VirtualTokenContract, VirtualTokenContractClient};
use crate::errors::ContractError;
use crate::types::{AmendmentStatus, GovAction, GovProposalStatus};
use soroban_sdk::{
    symbol_short,
    testutils::{Address as _, Events as _, Ledger as _},
    Address, Env, Symbol, TryFromVal, Val,
};

fn setup_governance_env() -> (
    Env,
    VirtualTokenContractClient<'static>,
    Address, // Admin / Proposer
    Address, // Secondary Approver
    Address, // Oracle
    Address, // Third Party User
) {
    let env = Env::default();
    env.mock_all_auths();

    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);

    let admin = Address::generate(&env);
    let approver = Address::generate(&env);
    let oracle = Address::generate(&env);
    let user = Address::generate(&env);

    client.initialize(&admin, &oracle);
    client.set_gov_approver(&approver);

    (env, client, admin, approver, oracle, user)
}

#[test]
fn test_successful_proposal_lifecycle_pause_unpause() {
    let (env, client, admin, approver, _oracle, _user) = setup_governance_env();

    assert!(!client.is_paused());

    // 1. Propose pause
    let proposal_id = client.propose_gov_action(&admin, &GovAction::PauseProtocol, &Some(50));
    assert_eq!(proposal_id, 1);

    let prop1 = client.get_gov_proposal(&1).expect("proposal must exist");
    assert_eq!(prop1.proposer, admin);
    assert_eq!(prop1.approver, None);
    assert_eq!(prop1.action, GovAction::PauseProtocol);
    assert_eq!(prop1.status, GovProposalStatus::Pending);
    assert_eq!(prop1.expires_at_ledger, env.ledger().sequence() + 50);

    // 2. Approve pause (by secondary approver)
    client.approve_gov_proposal(&approver, &1);

    let prop2 = client.get_gov_proposal(&1).expect("proposal must exist");
    assert_eq!(prop2.approver, Some(approver.clone()));
    assert_eq!(prop2.status, GovProposalStatus::Approved);

    // 3. Execute pause
    client.execute_gov_proposal(&admin, &1);

    let prop3 = client.get_gov_proposal(&1).expect("proposal must exist");
    assert_eq!(prop3.status, GovProposalStatus::Executed);
    assert!(client.is_paused());

    // 4. Propose unpause
    let proposal2_id = client.propose_gov_action(&approver, &GovAction::UnpauseProtocol, &None);
    assert_eq!(proposal2_id, 2);

    client.approve_gov_proposal(&admin, &2);
    client.execute_gov_proposal(&approver, &2);

    assert!(!client.is_paused());
}

#[test]
fn test_proposer_cannot_approve_own_proposal() {
    let (_env, client, admin, _approver, _oracle, _user) = setup_governance_env();

    let pid = client.propose_gov_action(&admin, &GovAction::PauseProtocol, &None);

    let res = client.try_approve_gov_proposal(&admin, &pid);
    assert_eq!(res, Err(Ok(ContractError::GovInvalidState)));
}

#[test]
fn test_execution_before_approval_fails() {
    let (_env, client, admin, _approver, _oracle, _user) = setup_governance_env();

    let pid = client.propose_gov_action(&admin, &GovAction::PauseProtocol, &None);

    let res = client.try_execute_gov_proposal(&admin, &pid);
    assert_eq!(res, Err(Ok(ContractError::GovInvalidState)));
}

#[test]
fn test_duplicate_approval_fails() {
    let (_env, client, admin, approver, _oracle, _user) = setup_governance_env();

    let pid = client.propose_gov_action(&admin, &GovAction::PauseProtocol, &None);

    client.approve_gov_proposal(&approver, &pid);

    let res = client.try_approve_gov_proposal(&approver, &pid);
    assert_eq!(res, Err(Ok(ContractError::GovInvalidState)));
}

#[test]
fn test_proposal_expiration_handling() {
    let (env, client, admin, approver, _oracle, _user) = setup_governance_env();

    let pid = client.propose_gov_action(&admin, &GovAction::PauseProtocol, &Some(10));
    let initial_ledger = env.ledger().sequence();

    // Advance past expiration ledger
    env.ledger().with_mut(|li| {
        li.sequence_number = initial_ledger + 15;
    });

    // Approval after expiry should fail
    let app_res = client.try_approve_gov_proposal(&approver, &pid);
    assert_eq!(app_res, Err(Ok(ContractError::ProposalExpired)));

    // Query proposal shows Expired status
    let prop = client.get_gov_proposal(&pid).expect("proposal must exist");
    assert_eq!(prop.status, GovProposalStatus::Expired);

    // Execution after expiry should fail
    let exec_res = client.try_execute_gov_proposal(&approver, &pid);
    assert_eq!(exec_res, Err(Ok(ContractError::ProposalExpired)));
}

#[test]
fn test_proposal_cancellation_lifecycle() {
    let (_env, client, admin, approver, _oracle, _user) = setup_governance_env();

    let pid = client.propose_gov_action(&admin, &GovAction::PauseProtocol, &None);

    // Cancel proposal
    client.cancel_gov_proposal(&admin, &pid);

    let prop = client.get_gov_proposal(&pid).expect("proposal must exist");
    assert_eq!(prop.status, GovProposalStatus::Cancelled);

    // Attempt approve cancelled
    let app_res = client.try_approve_gov_proposal(&approver, &pid);
    assert_eq!(app_res, Err(Ok(ContractError::GovInvalidState)));

    // Attempt execute cancelled
    let exec_res = client.try_execute_gov_proposal(&admin, &pid);
    assert_eq!(exec_res, Err(Ok(ContractError::GovInvalidState)));
}

#[test]
fn test_unauthorized_proposer_and_approver() {
    let (_env, client, admin, approver, _oracle, attacker) = setup_governance_env();

    // Attacker proposes -> fails
    let prop_res = client.try_propose_gov_action(&attacker, &GovAction::PauseProtocol, &None);
    assert_eq!(prop_res, Err(Ok(ContractError::GovUnauthorized)));

    // Authorized proposal
    let pid = client.propose_gov_action(&admin, &GovAction::PauseProtocol, &None);

    // Attacker approves -> fails
    let app_res = client.try_approve_gov_proposal(&attacker, &pid);
    assert_eq!(app_res, Err(Ok(ContractError::GovUnauthorized)));

    // Attacker executes -> fails
    client.approve_gov_proposal(&approver, &pid);
    let exec_res = client.try_execute_gov_proposal(&attacker, &pid);
    assert_eq!(exec_res, Err(Ok(ContractError::GovUnauthorized)));
}

#[test]
fn test_protected_action_fee_update_and_withdrawal() {
    let (_env, client, admin, approver, _oracle, recipient) = setup_governance_env();

    // 1. Propose & execute fee update
    let pid1 = client.propose_gov_action(&admin, &GovAction::SetProtocolFeeBps(Some(500)), &None);
    client.approve_gov_proposal(&approver, &pid1);
    client.execute_gov_proposal(&admin, &pid1);

    assert_eq!(client.get_protocol_fee_bps(), Some(500));

    // Direct single-key withdraw should fail when approver set
    let direct_withdraw = client.try_withdraw_protocol_fee(&recipient, &100);
    assert_eq!(direct_withdraw, Err(Ok(ContractError::GovUnauthorized)));

    // 2. Propose & execute fee withdrawal via governance
    let pid2 = client.propose_gov_action(
        &admin,
        &GovAction::WithdrawProtocolFee(recipient.clone(), 0), // 0 amount fails validation
        &None,
    );
    client.approve_gov_proposal(&approver, &pid2);
    let exec_fail = client.try_execute_gov_proposal(&admin, &pid2);
    assert_eq!(exec_fail, Err(Ok(ContractError::InvalidBetAmount)));
}

#[test]
fn test_protected_action_role_transfers() {
    let (_env, client, admin, approver, _oracle, _user) = setup_governance_env();

    let new_admin = Address::generate(&client.env);

    // Propose admin transfer
    let pid = client.propose_gov_action(&admin, &GovAction::SetAdmin(new_admin.clone()), &None);
    client.approve_gov_proposal(&approver, &pid);
    client.execute_gov_proposal(&admin, &pid);

    assert_eq!(client.get_admin(), Some(new_admin));
}

#[test]
fn test_audit_event_emission() {
    let (env, client, admin, approver, _oracle, _user) = setup_governance_env();

    // `env.events().all()` only holds the events of the latest invocation, so
    // each step of the lifecycle is checked right after its call.
    let pid = client.propose_gov_action(&admin, &GovAction::PauseProtocol, &None);
    let proposed: (u64, Address, u32, u32) = single_event(&env, &client, ("gov", "proposed"));
    assert_eq!(
        (proposed.0, proposed.1, proposed.2),
        (pid, admin.clone(), 0u32) // 0 = PauseProtocol
    );

    client.approve_gov_proposal(&approver, &pid);
    let approved: (u64, Address) = single_event(&env, &client, ("gov", "approved"));
    assert_eq!(approved, (pid, approver.clone()));

    client.execute_gov_proposal(&admin, &pid);
    let events = contract_events(&env, &client);
    let (t0, t1, data) = events.last().expect("execute emits events");
    assert_eq!(
        (t0.clone(), t1.clone()),
        (symbol_short!("gov"), symbol_short!("executed")),
        "`executed` is always the last event of execute_gov_proposal"
    );
    let executed = <(u64, Address, u32)>::try_from_val(&env, data).unwrap();
    assert_eq!(executed, (pid, admin, 0u32));
}

// ─── Constitution amendments (Issue #363 APIs, Issue #948) ───────────────────

/// Veto window used by the amendment tests (ledgers).
const VETO: u32 = 10;
/// Timelock used by the amendment tests (ledgers).
const TIMELOCK: u32 = 20;

/// Numeric code of a failed `try_*` call, so tests pin the on-chain value
/// clients see, not just the enum variant name.
fn err_code<T: core::fmt::Debug, E: core::fmt::Debug>(
    res: Result<T, Result<ContractError, E>>,
) -> u32 {
    match res {
        Err(Ok(e)) => e as u32,
        other => panic!("expected a contract error, got {:?}", other),
    }
}

/// Events this contract published in the last invocation, as
/// `(topic0, topic1, data)`.
fn contract_events(
    env: &Env,
    client: &VirtualTokenContractClient,
) -> std::vec::Vec<(Symbol, Symbol, Val)> {
    env.events()
        .all()
        .iter()
        .filter(|(contract, _, _)| *contract == client.address)
        .map(|(_, topics, data)| {
            let t0 = Symbol::try_from_val(env, &topics.get(0).unwrap()).unwrap();
            let t1 = Symbol::try_from_val(env, &topics.get(1).unwrap()).unwrap();
            (t0, t1, data)
        })
        .collect()
}

/// Asserts the last invocation emitted exactly one event, with the given
/// topic pair, and decodes its payload into the exact tuple type `T`.
fn single_event<T: TryFromVal<Env, Val>>(
    env: &Env,
    client: &VirtualTokenContractClient,
    topic: (&str, &str),
) -> T {
    let events = contract_events(env, client);
    assert_eq!(
        events.len(),
        1,
        "expected exactly one event, got {:?}",
        events
    );
    let (t0, t1, data) = &events[0];
    assert_eq!(
        (t0.clone(), t1.clone()),
        (Symbol::new(env, topic.0), Symbol::new(env, topic.1))
    );
    T::try_from_val(env, data)
        .unwrap_or_else(|_| panic!("payload of {:?} does not decode to the pinned tuple", topic))
}

fn no_constitution_events(env: &Env, client: &VirtualTokenContractClient) {
    let leaked: std::vec::Vec<_> = contract_events(env, client)
        .into_iter()
        .filter(|(t0, _, _)| *t0 == symbol_short!("const"))
        .collect();
    assert!(leaked.is_empty(), "failed call leaked events: {:?}", leaked);
}

fn advance_to(env: &Env, ledger: u32) {
    env.ledger().with_mut(|li| li.sequence_number = ledger);
}

#[test]
fn test_gov_error_codes_are_pinned() {
    // These values are part of the client ABI; renumbering is breaking.
    assert_eq!(ContractError::ProposalNotFound as u32, 80);
    assert_eq!(ContractError::ProposalExpired as u32, 81);
    assert_eq!(ContractError::GovInvalidState as u32, 82);
    assert_eq!(ContractError::GovUnauthorized as u32, 83);
}

#[test]
fn test_gov_proposal_paths_return_numeric_codes() {
    let (env, client, admin, approver, _oracle, attacker) = setup_governance_env();

    // 80: unknown proposal id.
    assert_eq!(
        err_code(client.try_approve_gov_proposal(&approver, &999)),
        80
    );
    assert_eq!(err_code(client.try_execute_gov_proposal(&admin, &999)), 80);

    // 83: caller is neither admin nor approver.
    assert_eq!(
        err_code(client.try_propose_gov_action(&attacker, &GovAction::PauseProtocol, &None)),
        83
    );

    // 82: dual approval: the proposer cannot supply the second approval,
    // whichever of the two authorized keys proposed.
    let by_admin = client.propose_gov_action(&admin, &GovAction::PauseProtocol, &Some(10));
    assert_eq!(
        err_code(client.try_approve_gov_proposal(&admin, &by_admin)),
        82
    );
    let by_approver = client.propose_gov_action(&approver, &GovAction::PauseProtocol, &Some(10));
    assert_eq!(
        err_code(client.try_approve_gov_proposal(&approver, &by_approver)),
        82
    );
    // 82: execution still requires the second approval.
    assert_eq!(
        err_code(client.try_execute_gov_proposal(&admin, &by_admin)),
        82
    );
    assert!(!client.is_paused());

    // 81: approving after `expires_at_ledger`.
    let start = env.ledger().sequence();
    advance_to(&env, start + 11);
    assert_eq!(
        err_code(client.try_approve_gov_proposal(&approver, &by_admin)),
        81
    );
    assert_eq!(
        err_code(client.try_execute_gov_proposal(&admin, &by_admin)),
        81
    );
    assert!(!client.is_paused());
}

#[test]
fn test_constitution_established_once_with_event() {
    let (env, client, _admin, _approver, _oracle, _user) = setup_governance_env();
    assert!(client.get_constitution().is_none());

    client.establish_constitution(&VETO, &TIMELOCK, &true);
    let payload: (u32, u32, bool) = single_event(&env, &client, ("const", "estab"));
    assert_eq!(payload, (VETO, TIMELOCK, true));

    let c = client.get_constitution().expect("constitution stored");
    assert_eq!(c.veto_window_ledgers, VETO);
    assert_eq!(c.timelock_ledgers, TIMELOCK);
    assert!(c.dual_approval_required);
    assert_eq!(c.established_at_ledger, env.ledger().sequence());

    // One-time initialization: the rules cannot be rewritten.
    let again = client.try_establish_constitution(&0, &0, &false);
    assert_eq!(again, Err(Ok(ContractError::AlreadyInitialized)));
    assert_eq!(
        client.get_constitution().unwrap().timelock_ledgers,
        TIMELOCK
    );
}

#[test]
fn test_amendment_happy_path_propose_wait_activate() {
    let (env, client, admin, approver, _oracle, _user) = setup_governance_env();
    client.establish_constitution(&VETO, &TIMELOCK, &false);

    let start = env.ledger().sequence();
    let param = Symbol::new(&env, "fee_bps");
    let id = client.propose_amendment(&admin, &param, &250);
    assert_eq!(id, 1);

    let veto_deadline = start + VETO;
    let activation_deadline = veto_deadline + TIMELOCK;
    let proposed: (u64, Address, Symbol, u32, u32) =
        single_event(&env, &client, ("const", "amend"));
    assert_eq!(
        proposed,
        (
            id,
            admin.clone(),
            param.clone(),
            veto_deadline,
            activation_deadline
        )
    );

    let a = client.get_amendment(&id).expect("amendment stored");
    assert_eq!(a.proposer, admin);
    assert_eq!(a.parameter_name, param);
    assert_eq!(a.new_value, 250);
    assert_eq!(a.created_at_ledger, start);
    assert_eq!(a.veto_deadline_ledger, veto_deadline);
    assert_eq!(a.activation_deadline_ledger, activation_deadline);
    assert_eq!(a.status, AmendmentStatus::Pending);

    // Still timelocked at (and before) the activation deadline: 82.
    advance_to(&env, veto_deadline + 1);
    assert_eq!(err_code(client.try_activate_amendment(&admin, &id)), 82);
    advance_to(&env, activation_deadline);
    assert_eq!(err_code(client.try_activate_amendment(&admin, &id)), 82);
    assert_eq!(
        client.get_amendment(&id).unwrap().status,
        AmendmentStatus::Pending
    );

    // Timelock elapsed: reads report ActivationReady and must not block
    // activation (regression: reads used to persist `Expired` here).
    advance_to(&env, activation_deadline + 1);
    assert_eq!(
        client.get_amendment(&id).unwrap().status,
        AmendmentStatus::ActivationReady
    );
    assert_eq!(
        client.get_amendment(&id).unwrap().status,
        AmendmentStatus::ActivationReady
    );

    client.activate_amendment(&approver, &id);
    let activated: (u64, Address, u32) = single_event(&env, &client, ("const", "actv"));
    assert_eq!(activated, (id, approver.clone(), activation_deadline + 1));
    assert_eq!(
        client.get_amendment(&id).unwrap().status,
        AmendmentStatus::Activated
    );

    // Terminal: no second activation, no late veto.
    assert_eq!(err_code(client.try_activate_amendment(&admin, &id)), 82);
    assert_eq!(err_code(client.try_veto_amendment(&admin, &id)), 82);

    // Ids are monotonic.
    assert_eq!(client.propose_amendment(&approver, &param, &300), 2);
}

#[test]
fn test_amendment_veto_inside_window_is_terminal() {
    let (env, client, admin, approver, _oracle, _user) = setup_governance_env();
    client.establish_constitution(&VETO, &TIMELOCK, &false);

    let start = env.ledger().sequence();
    let id = client.propose_amendment(&admin, &Symbol::new(&env, "fee_bps"), &250);

    // The veto deadline itself is still inside the window (inclusive).
    advance_to(&env, start + VETO);
    client.veto_amendment(&approver, &id);
    let vetoed: (u64, Address) = single_event(&env, &client, ("const", "vetoed"));
    assert_eq!(vetoed, (id, approver.clone()));
    assert_eq!(
        client.get_amendment(&id).unwrap().status,
        AmendmentStatus::Vetoed
    );

    // Vetoed -> anything is an invalid transition, even after the timelock.
    assert_eq!(err_code(client.try_veto_amendment(&admin, &id)), 82);
    advance_to(&env, start + VETO + TIMELOCK + 1);
    assert_eq!(err_code(client.try_activate_amendment(&admin, &id)), 82);
    assert_eq!(
        client.get_amendment(&id).unwrap().status,
        AmendmentStatus::Vetoed
    );
}

#[test]
fn test_amendment_veto_after_window_rejected() {
    let (env, client, admin, approver, _oracle, _user) = setup_governance_env();
    client.establish_constitution(&VETO, &TIMELOCK, &false);

    let start = env.ledger().sequence();
    let id = client.propose_amendment(&admin, &Symbol::new(&env, "fee_bps"), &250);

    advance_to(&env, start + VETO + 1);
    assert_eq!(err_code(client.try_veto_amendment(&approver, &id)), 82);
    no_constitution_events(&env, &client);
    assert_eq!(
        client.get_amendment(&id).unwrap().status,
        AmendmentStatus::Pending
    );

    // A missed veto does not stop the amendment from activating later.
    advance_to(&env, start + VETO + TIMELOCK + 1);
    client.activate_amendment(&admin, &id);
    assert_eq!(
        client.get_amendment(&id).unwrap().status,
        AmendmentStatus::Activated
    );
}

#[test]
fn test_amendment_zero_veto_window_still_vetoable_in_same_ledger() {
    let (env, client, admin, approver, _oracle, _user) = setup_governance_env();
    client.establish_constitution(&0, &TIMELOCK, &false);

    let id = client.propose_amendment(&admin, &Symbol::new(&env, "fee_bps"), &1);
    let a = client.get_amendment(&id).unwrap();
    assert_eq!(a.veto_deadline_ledger, a.created_at_ledger);
    assert_eq!(a.activation_deadline_ledger, a.created_at_ledger + TIMELOCK);

    // `0` makes the window a single ledger: the proposal ledger itself.
    client.veto_amendment(&approver, &id);
    assert_eq!(
        client.get_amendment(&id).unwrap().status,
        AmendmentStatus::Vetoed
    );
}

#[test]
fn test_amendment_unauthorized_callers_rejected() {
    let (env, client, admin, _approver, _oracle, attacker) = setup_governance_env();
    client.establish_constitution(&VETO, &TIMELOCK, &false);
    let param = Symbol::new(&env, "fee_bps");

    assert_eq!(
        err_code(client.try_propose_amendment(&attacker, &param, &1)),
        83
    );
    // The `("action","rejct")` event is rolled back with the failed call, so
    // nothing reaches the ledger; and no id was consumed.
    no_constitution_events(&env, &client);
    let id = client.propose_amendment(&admin, &param, &1);
    assert_eq!(id, 1);

    assert_eq!(err_code(client.try_veto_amendment(&attacker, &id)), 83);
    let start = env.ledger().sequence();
    advance_to(&env, start + VETO + TIMELOCK + 1);
    assert_eq!(err_code(client.try_activate_amendment(&attacker, &id)), 83);
    no_constitution_events(&env, &client);
    assert_eq!(
        client.get_amendment(&id).unwrap().status,
        AmendmentStatus::ActivationReady
    );
}

#[test]
fn test_amendment_requires_constitution() {
    let (env, client, admin, _approver, _oracle, _user) = setup_governance_env();
    let res = client.try_propose_amendment(&admin, &Symbol::new(&env, "fee_bps"), &1);
    assert_eq!(err_code(res), 82);
    no_constitution_events(&env, &client);
}

#[test]
fn test_amendment_unknown_id() {
    let (_env, client, admin, approver, _oracle, _user) = setup_governance_env();
    client.establish_constitution(&VETO, &TIMELOCK, &false);

    assert!(client.get_amendment(&42).is_none());
    assert_eq!(err_code(client.try_veto_amendment(&approver, &42)), 80);
    assert_eq!(err_code(client.try_activate_amendment(&admin, &42)), 80);
}

/// Issue #968: the admin address cannot also be the governance approver.
#[test]
fn test_set_gov_approver_rejects_admin_same_key() {
    let env = Env::default();
    env.mock_all_auths();
    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);
    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    client.initialize(&admin, &oracle);

    let res = client.try_set_gov_approver(&admin);
    assert_eq!(err_code(res), ContractError::GovUnauthorized as u32);
    assert_eq!(ContractError::GovUnauthorized as u32, 83);
    assert_eq!(
        client.get_gov_approver(),
        None,
        "admin must not be stored as its own approver"
    );

    // A distinct approver is still accepted.
    let approver = Address::generate(&env);
    assert_ne!(approver, admin);
    client.set_gov_approver(&approver);
    assert_eq!(client.get_gov_approver(), Some(approver));
}

/// Issue #968 positive path: a distinct approver works and dual approval stays
/// functional (proposer cannot self-approve; the other key must approve).
#[test]
fn test_distinct_gov_approver_preserves_dual_approval() {
    let (_env, client, admin, approver, _oracle, _user) = setup_governance_env();
    assert_ne!(admin, approver);
    assert_eq!(client.get_gov_approver(), Some(approver.clone()));

    let pid = client.propose_gov_action(&admin, &GovAction::PauseProtocol, &None);

    // Same proposer key cannot also approve the proposal.
    assert_eq!(
        client.try_approve_gov_proposal(&admin, &pid),
        Err(Ok(ContractError::GovInvalidState))
    );

    // The distinct approver approves; the action then executes.
    client.approve_gov_proposal(&approver, &pid);
    assert_eq!(
        client.get_gov_proposal(&pid).unwrap().status,
        GovProposalStatus::Approved
    );
    client.execute_gov_proposal(&admin, &pid);
    assert!(client.is_paused());
}
