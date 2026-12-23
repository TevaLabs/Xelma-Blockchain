// SPDX-License-Identifier: MIT
//! Tests for optional participant access control (Issue #274).

use crate::contract::{VirtualTokenContract, VirtualTokenContractClient};
use crate::errors::ContractError;
use crate::types::{AccessState, BetSide, DataKeyScoped};
use soroban_sdk::{
    symbol_short,
    testutils::{Address as _, Events, Ledger as _},
    Address, Env, IntoVal, TryIntoVal,
};

fn setup() -> (Env, VirtualTokenContractClient<'static>, Address, Address) {
    let env = Env::default();
    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);
    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    env.mock_all_auths();
    client.initialize(&admin, &oracle);
    (env, client, admin, oracle)
}

/// `test_default_open` — without any access-control configuration the
/// contract behaves exactly as before: any user may mint and bet.
#[test]
fn test_default_open_unconfigured() {
    let (env, client, _admin, _oracle) = setup();
    let user = Address::generate(&env);

    assert!(!client.is_access_control_enabled());
    assert_eq!(client.get_access_state(&user), AccessState::Open);

    client.mint_initial(&user);
    client.create_round(&1_0000000, &None);
    client.place_bet(&user, &100_0000000, &BetSide::Up);
    assert_eq!(client.balance(&user), 900_0000000);
}

/// `test_denylist_overrides` — a denylisted address is blocked regardless of
/// allowlist mode (it is an emergency block that works on open deployments).
#[test]
fn test_denylist_blocks_bet_in_open_mode() {
    let (env, client, _admin, _oracle) = setup();
    let user = Address::generate(&env);

    // Mint and fund while the deployment is still open.
    client.mint_initial(&user);
    assert_eq!(client.get_access_state(&user), AccessState::Open);

    client.add_denylisted(&user);
    assert!(client.is_denylisted(&user));
    assert_eq!(client.get_access_state(&user), AccessState::Denylisted);

    client.create_round(&1_0000000, &None);
    let result = client.try_place_bet(&user, &100_0000000, &BetSide::Up);
    assert_eq!(result, Err(Ok(ContractError::AccessDenied)));
    assert_eq!(ContractError::AccessDenied as u32, 79);
}

/// `test_allowlist_enforced` — once allowlist mode is enabled, only allowlisted
/// addresses may mint / bet; everyone else is refused with `AccessDenied`.
#[test]
fn test_allowlist_mode_restricts_participation() {
    let (env, client, _admin, _oracle) = setup();
    let alice = Address::generate(&env);
    let bob = Address::generate(&env);

    client.set_access_control_enabled(&true);
    assert!(client.is_access_control_enabled());

    client.add_allowlisted(&alice);
    assert!(client.is_allowlisted(&alice));
    assert_eq!(client.get_access_state(&alice), AccessState::Allowlisted);
    assert_eq!(client.get_access_state(&bob), AccessState::Open);

    // Alice can mint and fund; Bob is not allowlisted, so minting is refused.
    client.mint_initial(&alice);
    let mint_result = client.try_mint_initial(&bob);
    assert!(mint_result.is_err(), "non-allowlisted mint must fail");

    client.create_round(&1_0000000, &None);
    client.place_bet(&alice, &100_0000000, &BetSide::Up);

    // Bob is not allowlisted → denied even though not on any list.
    let bet_result = client.try_place_bet(&bob, &100_0000000, &BetSide::Up);
    assert_eq!(bet_result, Err(Ok(ContractError::AccessDenied)));
}

/// `test_allowlist_gates_precision_flows` — precision predictions and
/// commit-reveal commitments are gated the same way as Up/Down bets.
#[test]
fn test_allowlist_gates_precision_and_commit() {
    let (env, client, _admin, _oracle) = setup();
    let alice = Address::generate(&env);
    let bob = Address::generate(&env);

    client.set_access_control_enabled(&true);
    client.add_allowlisted(&alice);
    client.mint_initial(&alice);

    client.create_round(&1_0000000, &Some(1));

    // Allowed user succeeds.
    client.place_precision_prediction(&alice, &125_0000000, &1_1000000);

    // Non-allowlisted user is refused on both precision entrypoints.
    let predict = client.try_place_precision_prediction(&bob, &75_0000000, &1_0000000);
    assert_eq!(predict, Err(Ok(ContractError::AccessDenied)));
    let commit = client.try_commit_prediction(
        &bob,
        &soroban_sdk::BytesN::from_array(&env, &[7; 32]),
        &75_0000000,
    );
    assert_eq!(commit, Err(Ok(ContractError::AccessDenied)));
}

/// `test_denylist_wins_over_allowlist` — adding an allowlisted address to the
/// denylist flips its policy state and blocks it, because the denylist always
/// takes precedence.
#[test]
fn test_denylist_wins_over_allowlist() {
    let (env, client, _admin, _oracle) = setup();
    let user = Address::generate(&env);

    client.set_access_control_enabled(&true);
    client.add_allowlisted(&user);
    assert_eq!(client.get_access_state(&user), AccessState::Allowlisted);

    // Fund while allowlisted, then the admin bans the user.
    client.mint_initial(&user);
    client.add_denylisted(&user);
    assert_eq!(client.get_access_state(&user), AccessState::Denylisted);
    assert!(
        !client.is_allowlisted(&user),
        "conflicting allowlist marker cleared"
    );

    client.create_round(&1_5000000, &None);
    let result = client.try_place_bet(&user, &50_0000000, &BetSide::Down);
    assert_eq!(result, Err(Ok(ContractError::AccessDenied)));
}

/// #838: if both markers exist in storage (e.g. legacy data written before
/// the admin setters cleared the opposite list), the denylist still wins and
/// the bet is blocked — in allowlist mode and in open mode.
#[test]
fn test_both_listed_bet_blocked_denylist_wins() {
    let (env, client, _admin, _oracle) = setup();
    let user = Address::generate(&env);
    client.mint_initial(&user);
    env.as_contract(&client.address, || {
        let storage = env.storage().persistent();
        storage.set(&DataKeyScoped::Allowlisted(user.clone()), &true);
        storage.set(&DataKeyScoped::Denylisted(user.clone()), &true);
    });
    assert!(client.is_allowlisted(&user));
    assert!(client.is_denylisted(&user));
    assert_eq!(client.get_access_state(&user), AccessState::Denylisted);

    client.create_round(&1_5000000, &None);
    for enabled in [true, false] {
        client.set_access_control_enabled(&enabled);
        let result = client.try_place_bet(&user, &50_0000000, &BetSide::Up);
        assert_eq!(result, Err(Ok(ContractError::AccessDenied)));
    }
}

/// `test_admin_only_mutations` — non-admins cannot toggle the mode or mutate
/// either list; every require_auth is enforced.
#[test]
fn test_admin_only_mutations_enforced() {
    let env = Env::default();
    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);
    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    let attacker = Address::generate(&env);

    // Only mock admin auth for `initialize`.
    env.mock_auths(&[soroban_sdk::testutils::MockAuth {
        address: &admin,
        invoke: &soroban_sdk::testutils::MockAuthInvoke {
            contract: &contract_id,
            fn_name: "initialize",
            args: (&admin, &oracle).into_val(&env),
            sub_invokes: &[],
        },
    }]);
    client.initialize(&admin, &oracle);

    // No auth is mocked for these mutations → admin.require_auth() fails.
    assert!(client.try_set_access_control_enabled(&true).is_err());
    assert!(client.try_add_allowlisted(&attacker).is_err());
    assert!(client.try_remove_allowlisted(&attacker).is_err());
    assert!(client.try_add_denylisted(&attacker).is_err());
    assert!(client.try_remove_denylisted(&attacker).is_err());
}

/// `test_list_update_events` — every mutation publishes an `("access", …)`
/// event carrying the affected address and reconciliation flag.
#[test]
fn test_list_update_events_emitted() {
    let (env, client, _admin, _oracle) = setup();
    let user = Address::generate(&env);

    client.set_access_control_enabled(&true);
    assert!(has_access_event(&env, &symbol_short!("mode")));

    client.add_allowlisted(&user);
    assert!(has_access_event(&env, &symbol_short!("allow_add")));

    client.add_denylisted(&user); // reconciles (clears allowlist marker)
    assert!(has_access_event(&env, &symbol_short!("deny_add")));

    client.remove_denylisted(&user);
    assert!(has_access_event(&env, &symbol_short!("deny_rm")));

    // allowlist marker was reconciled away by the deny; removal is a no-op.
    client.remove_allowlisted(&user);
    assert!(!has_access_event(&env, &symbol_short!("allow_rm")));
}

fn has_access_event(env: &Env, detail: &soroban_sdk::Symbol) -> bool {
    for (_, topics, _data) in env.events().all().iter() {
        if topics.get(0).is_some() {
            let first: soroban_sdk::Symbol = topics.get(0).unwrap().try_into_val(env).unwrap();
            if first == symbol_short!("access") {
                let d: soroban_sdk::Symbol = topics.get(1).unwrap().try_into_val(env).unwrap();
                if &d == detail {
                    return true;
                }
            }
        }
    }
    false
}

/// `test_removal_is_idempotent` — removing an address that is not present
/// succeeds as a no-op, so operator reconciliation scripts stay simple.
#[test]
fn test_removal_is_idempotent_and_does_not_emit() {
    let (env, client, _admin, _oracle) = setup();
    let user = Address::generate(&env);

    client.remove_allowlisted(&user);
    client.remove_denylisted(&user);

    let events = env.events().all();
    for (_, topics, _data) in events.iter() {
        if topics.get(0).is_some() {
            let first: soroban_sdk::Symbol = topics.get(0).unwrap().try_into_val(&env).unwrap();
            if first == symbol_short!("access") {
                panic!("no-access-mutation should emit no access event");
            }
        }
    }
}

/// `test_allowlist_gates_cashout` — the early cash-out entrypoint
/// is also gated by access control, so a non-allowlisted user cannot
/// cash out even in an active UpDown round.
#[test]
fn test_allowlist_gates_cashout() {
    let (env, client, _admin, _oracle) = setup();
    let alice = Address::generate(&env);
    let bob = Address::generate(&env);

    client.set_access_control_enabled(&true);
    client.add_allowlisted(&alice);
    client.mint_initial(&alice);

    client.create_round(&1_0000000, &None);
    client.place_bet(&alice, &100_0000000, &BetSide::Up);

    // Advance into the Running phase.
    env.ledger().with_mut(|li| {
        li.sequence_number = 8;
    });

    // Non-allowlisted user is refused on early cash-out.
    let cashout = client.try_cash_out_early(&bob);
    assert_eq!(cashout, Err(Ok(ContractError::AccessDenied)));
}

/// `test_denylist_blocks_cashout` — a denylisted address is blocked
/// from early cash-out regardless of mode.
#[test]
fn test_denylist_blocks_cashout() {
    let (env, client, _admin, _oracle) = setup();
    let user = Address::generate(&env);

    client.set_access_control_enabled(&true);
    client.add_allowlisted(&user);
    client.mint_initial(&user);

    client.create_round(&1_0000000, &None);
    client.place_bet(&user, &100_0000000, &BetSide::Up);

    env.ledger().with_mut(|li| {
        li.sequence_number = 8;
    });

    client.add_denylisted(&user);
    assert_eq!(client.get_access_state(&user), AccessState::Denylisted);

    let cashout = client.try_cash_out_early(&user);
    assert_eq!(cashout, Err(Ok(ContractError::AccessDenied)));
}

/// `test_protocol_health_reports_access_mode` — enabling allowlist mode is
/// surfaced as the informational `ACCESS_RESTRICTED` (7) status code when the
/// rest of the protocol is otherwise healthy.
#[test]
fn test_protocol_health_reports_access_mode() {
    let (_env, client, _admin, _oracle) = setup();

    // Heartbeat so the oracle is live (otherwise status stays ORACLE_STALE).
    client.update_oracle_heartbeat(&0);
    client.create_round(&1_0000000, &None);

    let before = client.get_protocol_health();
    assert_ne!(
        before.status_code, 7,
        "should not be restricted before enabling"
    );

    client.set_access_control_enabled(&true);
    let after = client.get_protocol_health();
    assert_eq!(
        after.status_code, 7,
        "allowlist mode should surface ACCESS_RESTRICTED"
    );
}

// ─── Full Access-Control Matrix Lock Tests (Issue #993) ──────────────────────

const EXPECTED_ACCESS_DENIED_CODE: u32 = ContractError::AccessDenied as u32;

fn assert_mint_denied(
    res: Result<
        Result<i128, soroban_sdk::Error>,
        Result<soroban_sdk::Error, soroban_sdk::InvokeError>,
    >,
    label: &str,
) {
    assert_eq!(
        res,
        Err(Ok(soroban_sdk::Error::from_contract_error(
            EXPECTED_ACCESS_DENIED_CODE
        ))),
        "{label}: expected AccessDenied (79) on mint_initial"
    );
}

fn configure_user_access(
    env: &Env,
    client: &VirtualTokenContractClient<'_>,
    user: &Address,
    allowlist_enabled: bool,
    allowlisted: bool,
    denylisted: bool,
) {
    client.set_access_control_enabled(&allowlist_enabled);
    if allowlisted && denylisted {
        // Admin setters clear the opposing list; write both markers directly to
        // reproduce legacy/conflicting storage state (#838).
        env.as_contract(&client.address, || {
            let storage = env.storage().persistent();
            storage.set(&DataKeyScoped::Allowlisted(user.clone()), &true);
            storage.set(&DataKeyScoped::Denylisted(user.clone()), &true);
        });
    } else if allowlisted {
        client.add_allowlisted(user);
    } else if denylisted {
        client.add_denylisted(user);
    }
}

/// Locks today's behavior across the full `(allowlist_enabled, allowlisted, denylisted)`
/// matrix for `mint_initial`, Up/Down + Precision + Commit/Reveal betting, `cash_out_early`,
/// `claim_winnings`, and `claim_many` (Issue #993).
#[test]
fn test_access_control_matrix_mint_bet_claim_cashout() {
    struct MatrixRow {
        name: &'static str,
        allowlist_enabled: bool,
        allowlisted: bool,
        denylisted: bool,
        expect_gate_allowed: bool,
    }

    let rows = [
        MatrixRow {
            name: "open_default_unlisted",
            allowlist_enabled: false,
            allowlisted: false,
            denylisted: false,
            expect_gate_allowed: true,
        },
        MatrixRow {
            name: "open_allowlisted",
            allowlist_enabled: false,
            allowlisted: true,
            denylisted: false,
            expect_gate_allowed: true,
        },
        MatrixRow {
            name: "open_denylisted",
            allowlist_enabled: false,
            allowlisted: false,
            denylisted: true,
            expect_gate_allowed: false,
        },
        MatrixRow {
            name: "allowlist_enabled_allowlisted",
            allowlist_enabled: true,
            allowlisted: true,
            denylisted: false,
            expect_gate_allowed: true,
        },
        MatrixRow {
            name: "allowlist_enabled_not_allowlisted",
            allowlist_enabled: true,
            allowlisted: false,
            denylisted: false,
            expect_gate_allowed: false,
        },
        MatrixRow {
            name: "allowlist_enabled_denylisted",
            allowlist_enabled: true,
            allowlisted: false,
            denylisted: true,
            expect_gate_allowed: false,
        },
        MatrixRow {
            name: "open_both_listed_denylist_wins",
            allowlist_enabled: false,
            allowlisted: true,
            denylisted: true,
            expect_gate_allowed: false,
        },
        MatrixRow {
            name: "allowlist_enabled_both_listed_denylist_wins",
            allowlist_enabled: true,
            allowlisted: true,
            denylisted: true,
            expect_gate_allowed: false,
        },
    ];

    for row in rows.iter() {
        // 1. Mint + Up/Down bet + Cashout + Claim (claim_winnings & claim_many)
        let (env, client, _admin, _oracle) = setup();
        let user = Address::generate(&env);
        let counterparty = Address::generate(&env);

        // Pre-seed user and counterparty with funds & pending winnings before
        // applying the row's access restriction so excluded rows can still be
        // tested for cashout (with a real position) and claims (with real pending).
        client.mint_initial(&counterparty);
        client.set_early_cashout_bps(&Some(500));

        // Pre-round 1: give `user` a real UpDown position and `counterparty` a Down position
        // when testing excluded rows; for allowed rows, let `user` mint & bet under the row state.
        if row.expect_gate_allowed {
            configure_user_access(
                &env,
                &client,
                &user,
                row.allowlist_enabled,
                row.allowlisted,
                row.denylisted,
            );
            let minted = client.try_mint_initial(&user);
            assert_eq!(
                minted,
                Ok(Ok(1000_0000000)),
                "{}: mint_initial should succeed",
                row.name
            );
            assert_eq!(client.balance(&user), 1000_0000000);

            client.create_round(&1_0000000, &None);
            assert_eq!(
                client.try_place_bet(&user, &100_0000000, &BetSide::Up),
                Ok(Ok(())),
                "{}: place_bet should succeed",
                row.name
            );

            // Running phase: early cashout succeeds
            env.ledger().with_mut(|li| {
                li.sequence_number = 7;
            });
            assert_eq!(
                client.try_cash_out_early(&user),
                Ok(Ok(())),
                "{}: cash_out_early should succeed",
                row.name
            );
            // 100 vXLM minus 5% (5 vXLM) penalty = 95 vXLM pending
            assert_eq!(client.get_pending_winnings(&user), 95_0000000);
            assert_eq!(
                client.try_claim_winnings(&user),
                Ok(Ok(95_0000000)),
                "{}: claim_winnings should succeed",
                row.name
            );
            assert_eq!(client.balance(&user), 995_0000000);

            // Cancel remaining round so we can test claim_many and Precision paths cleanly
            client.cancel_round(&0);
            let mut batch = soroban_sdk::Vec::new(&env);
            batch.push_back(user.clone());
            assert_eq!(
                client.try_claim_many(&batch),
                Ok(Ok(soroban_sdk::vec![&env, 0])),
                "{}: claim_many should succeed",
                row.name
            );
        } else {
            // Fresh excluded user: mint_initial is rejected with AccessDenied
            let fresh_excluded = Address::generate(&env);
            configure_user_access(
                &env,
                &client,
                &fresh_excluded,
                row.allowlist_enabled,
                row.allowlisted,
                row.denylisted,
            );
            assert_mint_denied(client.try_mint_initial(&fresh_excluded), row.name);
            assert_eq!(client.balance(&fresh_excluded), 0);

            // Also test a user who minted and placed a bet while open, then became excluded
            client.set_access_control_enabled(&false);
            client.mint_initial(&user);
            client.create_round(&1_0000000, &None);
            client.place_bet(&user, &100_0000000, &BetSide::Up);

            // Apply restriction mid-round
            configure_user_access(
                &env,
                &client,
                &user,
                row.allowlist_enabled,
                row.allowlisted,
                row.denylisted,
            );

            // Repeat mint_initial on already-funded excluded user is ALSO rejected
            assert_mint_denied(client.try_mint_initial(&user), row.name);

            // New bet is rejected with AccessDenied
            assert_eq!(
                client.try_place_bet(&fresh_excluded, &50_0000000, &BetSide::Up),
                Err(Ok(ContractError::AccessDenied)),
                "{}: place_bet must return AccessDenied",
                row.name
            );

            // Running phase: cash_out_early is rejected with AccessDenied even for existing position holder
            env.ledger().with_mut(|li| {
                li.sequence_number = 7;
            });
            assert_eq!(
                client.try_cash_out_early(&user),
                Err(Ok(ContractError::AccessDenied)),
                "{}: cash_out_early must return AccessDenied for existing position",
                row.name
            );
            assert_eq!(
                client.try_cash_out_early(&fresh_excluded),
                Err(Ok(ContractError::AccessDenied)),
                "{}: cash_out_early must return AccessDenied before PositionNotFound",
                row.name
            );

            // Cancel the round -> user's 100 vXLM stake becomes pending refund.
            // Both claim_winnings and claim_many are UNGATED and must still succeed!
            client.cancel_round(&0);
            assert_eq!(client.get_pending_winnings(&user), 100_0000000);
            assert_eq!(
                client.try_claim_winnings(&user),
                Ok(Ok(100_0000000)),
                "{}: claim_winnings must remain allowed when excluded",
                row.name
            );
            assert_eq!(client.balance(&user), 1000_0000000);

            // Also verify claim_many succeeds for excluded users with pending winnings
            env.as_contract(&client.address, || {
                env.storage().persistent().set(
                    &DataKeyScoped::PendingWinnings(user.clone()),
                    &25_0000000i128,
                );
            });
            let mut batch = soroban_sdk::Vec::new(&env);
            batch.push_back(user.clone());
            assert_eq!(
                client.try_claim_many(&batch),
                Ok(Ok(soroban_sdk::vec![&env, 25_0000000])),
                "{}: claim_many must remain allowed when excluded",
                row.name
            );
            assert_eq!(client.balance(&user), 1025_0000000);
        }

        // 2. Precision entrypoints (`place_precision_prediction`, `predict_price`,
        // `commit_prediction`, `reveal_prediction`) in a fresh ledger
        let (env_p, client_p, _admin_p, _oracle_p) = setup();
        let user_p = Address::generate(&env_p);
        client_p.mint_initial(&user_p);
        client_p.create_round(&1_0000000, &Some(1));

        // Pre-commit before restricting so we can also lock `reveal_prediction`
        let salt = soroban_sdk::BytesN::from_array(
            &env_p,
            &[
                1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23,
                24, 25, 26, 27, 28, 29, 30, 31, 32,
            ],
        );
        let predicted_price = 1_2340000u128;
        let mut preimage = soroban_sdk::Bytes::new(&env_p);
        use soroban_sdk::xdr::ToXdr;
        preimage.append(&predicted_price.to_xdr(&env_p));
        preimage.append(&salt.clone().to_xdr(&env_p));
        let commit_hash: soroban_sdk::BytesN<32> = env_p.crypto().sha256(&preimage).into();
        client_p.commit_prediction(&user_p, &commit_hash, &50_0000000);

        let user_p2 = Address::generate(&env_p);
        let user_p3 = Address::generate(&env_p);
        client_p.mint_initial(&user_p2);
        client_p.mint_initial(&user_p3);
        configure_user_access(
            &env_p,
            &client_p,
            &user_p,
            row.allowlist_enabled,
            row.allowlisted,
            row.denylisted,
        );
        configure_user_access(
            &env_p,
            &client_p,
            &user_p2,
            row.allowlist_enabled,
            row.allowlisted,
            row.denylisted,
        );
        configure_user_access(
            &env_p,
            &client_p,
            &user_p3,
            row.allowlist_enabled,
            row.allowlisted,
            row.denylisted,
        );

        let pred_res = client_p.try_place_precision_prediction(&user_p2, &50_0000000, &1_1000000);
        let alias_res = client_p.try_predict_price(&user_p3, &1_1500000, &50_0000000);
        let dummy_hash = soroban_sdk::BytesN::from_array(&env_p, &[9u8; 32]);
        let user_p4 = Address::generate(&env_p);
        configure_user_access(
            &env_p,
            &client_p,
            &user_p4,
            row.allowlist_enabled,
            row.allowlisted,
            row.denylisted,
        );
        let commit_res = client_p.try_commit_prediction(&user_p4, &dummy_hash, &50_0000000);

        env_p.ledger().with_mut(|li| {
            li.sequence_number = 7;
        });
        let reveal_res = client_p.try_reveal_prediction(&user_p, &predicted_price, &salt);

        if row.expect_gate_allowed {
            assert_eq!(
                pred_res,
                Ok(Ok(())),
                "{}: place_precision_prediction",
                row.name
            );
            assert_eq!(alias_res, Ok(Ok(())), "{}: predict_price", row.name);
            // user_p4 has 0 balance so fails at InsufficientBalance, proving access gate passed
            assert_eq!(
                commit_res,
                Err(Ok(ContractError::InsufficientBalance)),
                "{}: commit_prediction passes gate",
                row.name
            );
            assert_eq!(reveal_res, Ok(Ok(())), "{}: reveal_prediction", row.name);
        } else {
            assert_eq!(
                pred_res,
                Err(Ok(ContractError::AccessDenied)),
                "{}: place_precision_prediction must return AccessDenied",
                row.name
            );
            assert_eq!(
                alias_res,
                Err(Ok(ContractError::AccessDenied)),
                "{}: predict_price must return AccessDenied",
                row.name
            );
            assert_eq!(
                commit_res,
                Err(Ok(ContractError::AccessDenied)),
                "{}: commit_prediction must return AccessDenied",
                row.name
            );
            assert_eq!(
                reveal_res,
                Err(Ok(ContractError::AccessDenied)),
                "{}: reveal_prediction must return AccessDenied",
                row.name
            );
        }
    }
}

/// Locks uninitialized (pre-`initialize`) access-control behavior:
/// default storage is open (`AccessControlEnabled == false`), so `mint_initial`
/// succeeds, `claim_winnings`/`claim_many` succeed (returning 0), and betting/cashout
/// pass the access gate and fail on missing round/config rather than `AccessDenied`.
#[test]
fn test_access_control_uninitialized_contract_behavior() {
    let env = Env::default();
    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);
    let user = Address::generate(&env);
    env.mock_all_auths();

    assert!(!client.is_access_control_enabled());
    assert_eq!(client.get_access_state(&user), AccessState::Open);

    // Mint succeeds even before `initialize`
    assert_eq!(client.try_mint_initial(&user), Ok(Ok(1000_0000000)));
    assert_eq!(client.balance(&user), 1000_0000000);

    // Betting and cashout pass `_enforce_access_control` and fail at downstream checks
    assert_eq!(
        client.try_place_bet(&user, &100_0000000, &BetSide::Up),
        Err(Ok(ContractError::NoActiveRound))
    );
    assert_eq!(
        client.try_cash_out_early(&user),
        Err(Ok(ContractError::EarlyCashoutDisabled))
    );

    // Claims succeed with 0 pending
    assert_eq!(client.try_claim_winnings(&user), Ok(Ok(0)));
    let mut batch = soroban_sdk::Vec::new(&env);
    batch.push_back(user);
    assert_eq!(
        client.try_claim_many(&batch),
        Ok(Ok(soroban_sdk::vec![&env, 0]))
    );
}

/// Locks that `Admin` and `Oracle` receive no implicit exemption from
/// `_enforce_access_control`: when allowlist mode is enabled without adding
/// them (or when denylisted), mint, bet, and cashout fail with `AccessDenied`,
/// while `claim_winnings` and `claim_many` remain allowed.
#[test]
fn test_access_control_admin_and_oracle_have_no_exemption() {
    let (env, client, admin, oracle) = setup();
    client.set_early_cashout_bps(&Some(500));

    // In open mode, admin and oracle can mint and bet like any other user.
    assert_eq!(client.try_mint_initial(&admin), Ok(Ok(1000_0000000)));
    assert_eq!(client.try_mint_initial(&oracle), Ok(Ok(1000_0000000)));

    client.create_round(&1_0000000, &None);
    client.place_bet(&admin, &100_0000000, &BetSide::Up);
    client.place_bet(&oracle, &100_0000000, &BetSide::Down);

    // Enable allowlist mode without allowlisting admin or oracle.
    client.set_access_control_enabled(&true);
    assert_mint_denied(client.try_mint_initial(&admin), "admin_not_allowlisted");
    assert_mint_denied(client.try_mint_initial(&oracle), "oracle_not_allowlisted");

    env.ledger().with_mut(|li| {
        li.sequence_number = 7;
    });
    assert_eq!(
        client.try_cash_out_early(&admin),
        Err(Ok(ContractError::AccessDenied))
    );
    assert_eq!(
        client.try_cash_out_early(&oracle),
        Err(Ok(ContractError::AccessDenied))
    );

    // Cancel round -> admin and oracle can still claim refunds despite not being allowlisted.
    client.cancel_round(&0);
    assert_eq!(client.try_claim_winnings(&admin), Ok(Ok(100_0000000)));
    let mut oracle_batch = soroban_sdk::Vec::new(&env);
    oracle_batch.push_back(oracle.clone());
    assert_eq!(
        client.try_claim_many(&oracle_batch),
        Ok(Ok(soroban_sdk::vec![&env, 100_0000000]))
    );

    // Denylisting admin or oracle blocks them even in open mode.
    client.set_access_control_enabled(&false);
    client.add_denylisted(&admin);
    client.add_denylisted(&oracle);
    assert_mint_denied(client.try_mint_initial(&admin), "admin_denylisted");
    assert_mint_denied(client.try_mint_initial(&oracle), "oracle_denylisted");

    env.ledger().with_mut(|li| {
        li.sequence_number = 20;
    });
    client.create_round(&1_0000000, &None);
    assert_eq!(
        client.try_place_bet(&admin, &50_0000000, &BetSide::Up),
        Err(Ok(ContractError::AccessDenied))
    );
    assert_eq!(
        client.try_place_bet(&oracle, &50_0000000, &BetSide::Down),
        Err(Ok(ContractError::AccessDenied))
    );
}

/// Locks that `mint_initial` checks `_enforce_access_control` before its
/// idempotent existing-balance return, and that neither `mint_initial` nor
/// `claim_winnings` can credit a different address than the gated/authenticated caller.
#[test]
fn test_access_control_repeat_mint_blocked_and_no_recipient_mismatch() {
    let (env, client, _admin, _oracle) = setup();
    let alice = Address::generate(&env);
    let bob = Address::generate(&env);

    client.mint_initial(&alice);
    assert_eq!(client.balance(&alice), 1000_0000000);
    assert_eq!(client.balance(&bob), 0);

    // Repeat call while open returns existing balance idempotently.
    assert_eq!(client.try_mint_initial(&alice), Ok(Ok(1000_0000000)));

    // Once denylisted, even a repeat mint_initial call panics with AccessDenied.
    client.add_denylisted(&alice);
    assert_mint_denied(client.try_mint_initial(&alice), "repeat_mint_denylisted");

    // Claiming for alice never alters bob's balance.
    env.as_contract(&client.address, || {
        env.storage().persistent().set(
            &DataKeyScoped::PendingWinnings(alice.clone()),
            &50_0000000i128,
        );
    });
    assert_eq!(client.try_claim_winnings(&alice), Ok(Ok(50_0000000)));
    assert_eq!(client.balance(&alice), 1050_0000000);
    assert_eq!(client.balance(&bob), 0);
}
