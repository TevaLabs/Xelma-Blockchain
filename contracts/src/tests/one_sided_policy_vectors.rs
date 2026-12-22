// SPDX-License-Identifier: MIT
//! Loads the checked-in golden vectors from
//! `contracts/test_vectors/one_sided_policy.json` and verifies that on-chain
//! `OneSidedPolicy` settlement matches the pinned numeric remainder math.
//!
//! Unlike `tests::resolution::golden` (inline literal expectations), this
//! module treats the JSON file as the source of truth so auditors can diff
//! the one-sided Refund / Void / CarryForward accounting offline. See
//! `contracts/test_vectors/README.md` for the regeneration procedure and
//! `PROTOCOL_SPEC.md` I8 for the conservation rule.

use crate::contract::{VirtualTokenContract, VirtualTokenContractClient};
use crate::settlement::_apply_one_sided_policy;
use crate::tests::reference_model::ref_refund_settle;
use crate::types::{
    BetSide, DataKeyCore, OneSidedPolicy, OracleHeartbeatRecord, OraclePayload, Round,
};
use serde::{Deserialize, Serialize};
use soroban_sdk::testutils::{Address as _, Events, Ledger as _};
use soroban_sdk::{symbol_short, Address, Env, TryIntoVal};
use std::string::String;
use std::vec::Vec as StdVec;

const VECTORS_PATH: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/test_vectors/one_sided_policy.json"
);
const VECTORS_JSON: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/test_vectors/one_sided_policy.json"
));

#[derive(Deserialize, Serialize)]
struct VectorFile {
    #[serde(rename = "$schema_note")]
    schema_note: String,
    cases: StdVec<PolicyCase>,
}

#[derive(Deserialize, Serialize)]
struct PolicyCase {
    name: String,
    policy: String,
    policy_code: u32,
    round_id: u64,
    pool_up: i128,
    pool_down: i128,
    stakes: StdVec<i128>,
    expected: PolicyExpectation,
}

#[derive(Deserialize, Serialize, Clone)]
struct PolicyExpectation {
    affected_side: u32,
    refund_amount: i128,
    carry_amount: i128,
    pending_winnings: StdVec<i128>,
}

fn load_vectors() -> VectorFile {
    serde_json::from_str(VECTORS_JSON)
        .expect("contracts/test_vectors/one_sided_policy.json must parse as VectorFile")
}

fn policy_from_code(code: u32) -> OneSidedPolicy {
    match code {
        0 => OneSidedPolicy::Refund,
        1 => OneSidedPolicy::Void,
        2 => OneSidedPolicy::CarryForward,
        _ => panic!("unknown OneSidedPolicy code {code}"),
    }
}

fn setup_test_env() -> (Env, VirtualTokenContractClient<'static>, Address, Address) {
    let env = Env::default();
    let contract_id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &contract_id);
    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);

    env.mock_all_auths();
    client.initialize(&admin, &oracle);

    (env, client, admin, oracle)
}

fn setup_case_round(
    env: &Env,
    client: &VirtualTokenContractClient<'_>,
    case: &PolicyCase,
) -> (soroban_sdk::Vec<Address>, Round) {
    assert!(
        !(case.pool_up > 0 && case.pool_down > 0),
        "case '{}': golden must describe a one-sided or empty pool",
        case.name
    );

    client.create_round(&10_000_000, &None);

    let side = if case.pool_up > 0 {
        Some(BetSide::Up)
    } else if case.pool_down > 0 {
        Some(BetSide::Down)
    } else {
        None
    };

    let mut participants = soroban_sdk::Vec::new(env);
    for stake in &case.stakes {
        let user = Address::generate(env);
        client.mint_initial(&user);
        if let Some(ref side) = side {
            client.place_bet(&user, stake, side);
        }
        participants.push_back(user);
    }

    let round: Round = client
        .get_active_round()
        .unwrap_or_else(|| panic!("case '{}': active round missing", case.name));
    assert_eq!(
        round.round_id, case.round_id,
        "case '{}': round_id",
        case.name
    );
    assert_eq!(round.pool_up, case.pool_up, "case '{}': pool_up", case.name);
    assert_eq!(
        round.pool_down, case.pool_down,
        "case '{}': pool_down",
        case.name
    );

    (participants, round)
}

fn decode_onesided_event(
    env: &Env,
    case: &PolicyCase,
    round: &Round,
) -> (u64, u32, u32, i128, i128, i128, i128) {
    let events = env.events().all();
    let mut newest_onesided_data = None;
    for entry in events.iter() {
        let (_contract, topics, data) = entry;
        if topics.len() == 2
            && topics.get(0).unwrap().try_into_val(env) == Ok(symbol_short!("pool"))
            && topics.get(1).unwrap().try_into_val(env) == Ok(symbol_short!("onesided"))
        {
            newest_onesided_data = Some(data);
            break;
        }
    }
    let data = newest_onesided_data
        .unwrap_or_else(|| panic!("case '{}': onesided event missing", case.name));
    let decoded: (u64, u32, u32, i128, i128, i128, i128) = data.try_into_val(env).unwrap();
    assert_eq!(
        decoded.0, round.round_id,
        "case '{}': event round_id",
        case.name
    );
    assert_eq!(
        decoded.1, case.policy_code,
        "case '{}': event policy_code",
        case.name
    );
    assert_eq!(
        decoded.5, case.pool_up,
        "case '{}': event pool_up",
        case.name
    );
    assert_eq!(
        decoded.6, case.pool_down,
        "case '{}': event pool_down",
        case.name
    );
    decoded
}

fn pending_winnings_of(
    client: &VirtualTokenContractClient<'_>,
    participants: &soroban_sdk::Vec<Address>,
) -> StdVec<i128> {
    let mut pending_winnings = StdVec::new();
    for user in participants.iter() {
        pending_winnings.push(client.get_pending_winnings(&user));
    }
    pending_winnings
}

fn apply_case_on_chain(
    env: &Env,
    client: &VirtualTokenContractClient<'_>,
    case: &PolicyCase,
) -> PolicyExpectation {
    let (participants, round) = setup_case_round(env, client, case);

    let policy = policy_from_code(case.policy_code);
    let (_, _, affected_side, refund_amount, carry_amount, _, _) =
        env.as_contract(&client.address, || {
            _apply_one_sided_policy(env, &round, policy, &participants, &None)
                .unwrap_or_else(|e| panic!("case '{}': policy failed: {:?}", case.name, e));
            decode_onesided_event(env, case, &round)
        });

    PolicyExpectation {
        affected_side,
        refund_amount,
        carry_amount,
        pending_winnings: pending_winnings_of(client, &participants),
    }
}

#[test]
fn golden_vectors_one_sided_policy() {
    for case in load_vectors().cases {
        assert_eq!(
            case.policy_code,
            policy_from_code(case.policy_code) as u32,
            "case '{}': policy name/code mismatch",
            case.name
        );
        let pool_total = case.pool_up.saturating_add(case.pool_down);
        let (expected_refund, expected_carry) = if case.policy == "CarryForward" {
            (0, pool_total)
        } else {
            (pool_total, 0)
        };
        assert_eq!(
            case.expected.refund_amount, expected_refund,
            "case '{}': refund_amount split",
            case.name
        );
        assert_eq!(
            case.expected.carry_amount, expected_carry,
            "case '{}': carry_amount split",
            case.name
        );
        let stakes_total: i128 = case.stakes.iter().sum();
        assert_eq!(
            stakes_total, pool_total,
            "case '{}': stakes must equal pools",
            case.name
        );
        let (ref_sum, ref_fee) = ref_refund_settle(&case.stakes);
        assert_eq!(ref_fee, 0, "case '{}': reference fee", case.name);
        assert_eq!(
            ref_sum, pool_total,
            "case '{}': reference refund sum",
            case.name
        );
        assert_eq!(
            case.expected.pending_winnings.iter().sum::<i128>(),
            pool_total,
            "case '{}': golden conservation",
            case.name
        );
        assert_eq!(
            case.expected.refund_amount + case.expected.carry_amount,
            pool_total,
            "case '{}': golden remainder accounting",
            case.name
        );

        let (env, client, _admin, _oracle) = setup_test_env();
        let observed = apply_case_on_chain(&env, &client, &case);
        assert_eq!(
            observed.affected_side, case.expected.affected_side,
            "case '{}': affected_side",
            case.name
        );
        assert_eq!(
            observed.refund_amount, case.expected.refund_amount,
            "case '{}': refund_amount",
            case.name
        );
        assert_eq!(
            observed.carry_amount, case.expected.carry_amount,
            "case '{}': carry_amount",
            case.name
        );
        assert_eq!(
            observed.pending_winnings, case.expected.pending_winnings,
            "case '{}': pending_winnings",
            case.name
        );
    }
}

/// Proves the default on-chain `resolve_round` path produces the exact
/// `("pool", "onesided")` event and pending winnings pinned by the Refund
/// golden case (the same inputs as the CarryForward case, with the other
/// policy's remainder split).
#[test]
fn golden_default_resolve_round_matches_refund_case() {
    let case = load_vectors()
        .cases
        .into_iter()
        .find(|c| c.name == "refund_up_only_two_stakes")
        .expect("refund golden case");

    let (env, client, _admin, _oracle) = setup_test_env();
    let (participants, round) = setup_case_round(&env, &client, &case);

    env.ledger().with_mut(|li| {
        li.sequence_number = 12;
    });
    env.as_contract(&client.address, || {
        env.storage().persistent().set(
            &DataKeyCore::OracleHeartbeat,
            &OracleHeartbeatRecord {
                timestamp: env.ledger().timestamp(),
                status: 0,
            },
        );
    });
    client.resolve_round(&OraclePayload {
        price: 20_000_000,
        timestamp: env.ledger().timestamp(),
        round_id: round.start_ledger,
        nonce: 1u64,
        network_id: env.ledger().network_id(),
        contract_addr: client.address.clone(),
        confidence: None,
        attestation: None,
    });

    let (_, _, affected_side, refund_amount, carry_amount, _, _) =
        decode_onesided_event(&env, &case, &round);
    assert_eq!(affected_side, case.expected.affected_side, "affected_side");
    assert_eq!(refund_amount, case.expected.refund_amount, "refund_amount");
    assert_eq!(carry_amount, case.expected.carry_amount, "carry_amount");
    assert_eq!(
        pending_winnings_of(&client, &participants),
        case.expected.pending_winnings,
        "pending_winnings"
    );
}

/// Not a check - overwrites `contracts/test_vectors/one_sided_policy.json`
/// with every `expected` field recomputed from the current on-chain
/// `_apply_one_sided_policy` implementation, keeping declared inputs
/// (`name`, `policy`, `policy_code`, `round_id`, pools, stakes) untouched.
///
/// ```sh
/// cargo test --package xelma-contract --lib \
///   tests::one_sided_policy_vectors::regenerate_vectors_file \
///   --locked -- --ignored --nocapture
/// ```
///
/// Review the resulting `git diff` carefully before committing.
#[test]
#[ignore = "overwrites contracts/test_vectors/one_sided_policy.json; run deliberately, see doc comment"]
fn regenerate_vectors_file() {
    let mut vectors = load_vectors();

    for case in &mut vectors.cases {
        let (env, client, _admin, _oracle) = setup_test_env();
        case.expected = apply_case_on_chain(&env, &client, case);
    }

    let rendered = serde_json::to_string_pretty(&vectors).expect("VectorFile must serialize");
    std::fs::write(VECTORS_PATH, rendered + "\n")
        .unwrap_or_else(|e| panic!("failed to write {}: {}", VECTORS_PATH, e));
    std::eprintln!("Regenerated {}", VECTORS_PATH);
}
