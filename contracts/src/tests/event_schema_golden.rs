// SPDX-License-Identifier: MIT
//! Indexer golden fixture for EVENT_SCHEMA v1 (Issue #852).
//!
//! `contracts/test_vectors/event_schema_v1.json` pins, for every canonical
//! event, the topic pair and the ordered `(name, type)` payload fields that
//! indexers decode positionally. This module loads that fixture and checks it
//! from both directions so consumers cannot silently drift:
//!
//! 1. **Docs ↔ fixture** — every fixture event has a section in
//!    `docs/EVENT_SCHEMA.md` whose table lists the same field names and types
//!    in the same order; legacy events must be flagged "legacy" in their
//!    heading.
//! 2. **Contract ↔ fixture** — driving the contract emits an event with that
//!    topic pair whose payload has the fixture's arity and per-position types.
//!    Legacy events must *not* be emitted.
//!
//! A failure here is a breaking event-schema change: update the fixture,
//! `docs/EVENT_SCHEMA.md` and `CHANGELOG.md` together.

use crate::contract::{VirtualTokenContract, VirtualTokenContractClient};
use crate::types::{BetSide, ConfigChangeKind};
use serde::Deserialize;
use soroban_sdk::{
    testutils::{Address as _, Events as _, Ledger as _},
    Address, Env, Symbol, TryFromVal, Val, Vec as SorobanVec,
};
use std::string::{String, ToString};
use std::vec::Vec;

const FIXTURE_JSON: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/test_vectors/event_schema_v1.json"
));
const EVENT_SCHEMA_MD: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../docs/EVENT_SCHEMA.md"
));

#[derive(Deserialize)]
struct Fixture {
    schema_version: String,
    events: Vec<FixtureEvent>,
}

#[derive(Deserialize)]
struct FixtureEvent {
    topics: [String; 2],
    status: String,
    scenario: Option<String>,
    fields: Vec<FixtureField>,
}

#[derive(Deserialize)]
struct FixtureField {
    name: String,
    #[serde(rename = "type")]
    ty: String,
}

fn fixture() -> Fixture {
    serde_json::from_str(FIXTURE_JSON).expect("event_schema_v1.json must parse")
}

fn pair(e: &FixtureEvent) -> String {
    std::format!("(\"{}\", \"{}\")", e.topics[0], e.topics[1])
}

// ─── Docs ↔ fixture ──────────────────────────────────────────────────────────

/// Returns the doc section (heading line + body up to the next heading) whose
/// heading mentions `("a", "b")`.
fn doc_section(pair: &str) -> Option<Vec<&'static str>> {
    let lines: Vec<&str> = EVENT_SCHEMA_MD.lines().collect();
    let start = lines
        .iter()
        .position(|l| l.starts_with('#') && l.contains(pair))?;
    let mut section = Vec::new();
    section.push(lines[start]);
    for l in &lines[start + 1..] {
        if l.starts_with("## ") || l.starts_with("### ") {
            break;
        }
        section.push(*l);
    }
    Some(section)
}

/// Extracts ordered `(name, type)` rows from the first markdown table of a
/// section. Handles both `| Position | Field | Type | …` and
/// `| Field | Type | …` layouts.
fn doc_fields(section: &[&str]) -> Vec<(String, String)> {
    let strip = |c: &str| c.trim().trim_matches('`').to_string();
    let mut rows = Vec::new();
    let mut in_table = false;
    for line in section {
        let t = line.trim();
        if !t.starts_with('|') {
            if in_table {
                break;
            }
            continue;
        }
        in_table = true;
        let cells: Vec<&str> = t.trim_matches('|').split('|').collect();
        let first = cells[0].trim();
        let is_header = first.eq_ignore_ascii_case("position") || first.eq_ignore_ascii_case("field");
        let is_separator = first.chars().all(|c| c == '-' || c == ' ' || c == ':');
        if is_header || is_separator {
            continue;
        }
        if first.chars().all(|c| c.is_ascii_digit()) {
            rows.push((strip(cells[1]), strip(cells[2])));
        } else {
            rows.push((strip(cells[0]), strip(cells[1])));
        }
    }
    rows
}

#[test]
fn test_fixture_is_v1_and_matches_doc_version() {
    let f = fixture();
    assert_eq!(f.schema_version, "v1");
    assert!(
        EVENT_SCHEMA_MD.contains("Current schema version: **v1**"),
        "docs/EVENT_SCHEMA.md must declare the same schema version as the fixture"
    );

    let mut seen = Vec::new();
    for e in &f.events {
        let p = pair(e);
        assert!(!seen.contains(&p), "duplicate fixture entry for {}", p);
        seen.push(p);
        assert!(
            e.status == "canonical" || e.status == "legacy",
            "unknown status {:?}",
            e.status
        );
    }
}

#[test]
fn test_fixture_matches_event_schema_doc() {
    for e in fixture().events {
        let p = pair(&e);
        let section = doc_section(&p)
            .unwrap_or_else(|| panic!("docs/EVENT_SCHEMA.md has no section for {}", p));

        if e.status == "legacy" {
            assert!(
                section[0].to_lowercase().contains("legacy"),
                "{} is legacy in the fixture; its docs heading must say so",
                p
            );
            continue;
        }

        let expected: Vec<(String, String)> = e
            .fields
            .iter()
            .map(|f| (f.name.clone(), f.ty.clone()))
            .collect();
        assert_eq!(
            doc_fields(&section),
            expected,
            "docs table for {} drifted from the golden fixture",
            p
        );
    }
}

// ─── Contract ↔ fixture ──────────────────────────────────────────────────────

fn type_matches(env: &Env, val: &Val, ty: &str) -> bool {
    match ty {
        "u32" => u32::try_from_val(env, val).is_ok(),
        "u64" => u64::try_from_val(env, val).is_ok(),
        "u128" => u128::try_from_val(env, val).is_ok(),
        "i128" => i128::try_from_val(env, val).is_ok(),
        "Address" => Address::try_from_val(env, val).is_ok(),
        "ConfigChangeKind" => ConfigChangeKind::try_from_val(env, val).is_ok(),
        other => panic!("fixture uses unsupported type {:?}", other),
    }
}

/// Payloads of every event with the given topic pair from the last invocation.
fn emitted(env: &Env, a: &str, b: &str) -> Vec<SorobanVec<Val>> {
    let (a, b) = (Symbol::new(env, a), Symbol::new(env, b));
    let mut out = Vec::new();
    for (_contract, topics, data) in env.events().all().iter() {
        if topics.len() == 2
            && Symbol::try_from_val(env, &topics.get(0).unwrap()) == Ok(a.clone())
            && Symbol::try_from_val(env, &topics.get(1).unwrap()) == Ok(b.clone())
        {
            out.push(SorobanVec::<Val>::try_from_val(env, &data).expect("payload is a tuple"));
        }
    }
    out
}

fn setup() -> (Env, Address, VirtualTokenContractClient<'static>) {
    let env = Env::default();
    env.mock_all_auths();
    env.ledger().with_mut(|li| li.sequence_number = 100);
    let id = env.register(VirtualTokenContract, ());
    let client = VirtualTokenContractClient::new(&env, &id);
    let admin = Address::generate(&env);
    let oracle = Address::generate(&env);
    client.initialize(&admin, &oracle);
    client.update_oracle_heartbeat(&0u32);
    (env, admin, client)
}

/// Runs one scenario and returns the env whose last invocation emitted the
/// event under test.
fn run_scenario(name: &str) -> Env {
    let (env, _admin, client) = setup();
    match name {
        "mint_initial" => {
            client.mint_initial(&Address::generate(&env));
        }
        "create_round" => {
            client.create_round(&1_0000000, &None);
        }
        "place_bet" => {
            let user = Address::generate(&env);
            client.mint_initial(&user);
            client.create_round(&1_0000000, &None);
            client.place_bet(&user, &10_0000000, &BetSide::Up);
        }
        "cancel_round" => {
            client.create_round(&1_0000000, &None);
            client.cancel_round(&0u32);
        }
        "config_sched" => {
            client.schedule_windows(&10, &20);
        }
        "config_applied" => {
            client.schedule_windows(&10, &20);
            let at = client
                .get_pending_config_change(&ConfigChangeKind::Windows)
                .unwrap()
                .activation_ledger;
            env.ledger().with_mut(|li| li.sequence_number = at);
            client.apply_scheduled_changes(&ConfigChangeKind::Windows);
        }
        "config_cancel" => {
            client.schedule_windows(&10, &20);
            client.cancel_config_change(&ConfigChangeKind::Windows);
        }
        "template_applied" => {
            client.set_round_template(&2_0000000, &None);
            client.create_next_from_template();
        }
        other => panic!("unknown scenario {:?} in fixture", other),
    }
    env
}

#[test]
fn test_contract_emits_events_matching_golden_fixture() {
    let mut covered = 0;
    for e in fixture().events {
        let Some(scenario) = e.scenario.as_deref() else {
            continue;
        };
        let env = run_scenario(scenario);
        let events = emitted(&env, &e.topics[0], &e.topics[1]);

        if e.status == "legacy" {
            assert!(
                events.is_empty(),
                "legacy event {} must no longer be emitted (scenario {})",
                pair(&e),
                scenario
            );
            continue;
        }

        assert_eq!(
            events.len(),
            1,
            "scenario {:?} must emit exactly one {}",
            scenario,
            pair(&e)
        );
        let payload = &events[0];
        assert_eq!(
            payload.len() as usize,
            e.fields.len(),
            "{} payload arity drifted from the golden fixture",
            pair(&e)
        );
        for (i, field) in e.fields.iter().enumerate() {
            let v = payload.get(i as u32).unwrap();
            assert!(
                type_matches(&env, &v, &field.ty),
                "{} field {} (`{}`) is not a {}",
                pair(&e),
                i,
                field.name,
                field.ty
            );
        }
        covered += 1;
    }
    assert!(covered >= 8, "expected live coverage of the canonical events");
}

/// The fixture is only useful if it stays complete: any event whose topic pair
/// is documented as a first-class `###` heading and emitted by the contract
/// must be listed. This guards the most consumed events against being dropped
/// from the fixture.
#[test]
fn test_fixture_lists_core_indexer_events() {
    let listed: Vec<String> = fixture().events.iter().map(pair).collect();
    for core in [
        ("round", "created"),
        ("round", "summary"),
        ("bet", "placed"),
        ("claim", "winnings"),
        ("mint", "initial"),
        ("config", "applied"),
    ] {
        let p = std::format!("(\"{}\", \"{}\")", core.0, core.1);
        assert!(listed.contains(&p), "golden fixture is missing {}", p);
    }
}
