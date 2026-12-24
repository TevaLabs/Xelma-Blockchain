// SPDX-License-Identifier: MIT
//! Stake-Weighted Oracle Committee Module
//!
//! Provides cryptoeconomic security for price oracle feeds: feeder registration,
//! stake-weighted quorum checking, stake-weighted median aggregation, and slashing hooks for equivocation.
//!
//! # Aggregation (Issue #945)
//!
//! [`OracleCommittee::aggregate_reports`] computes the **stake-weighted median**:
//!
//! 1. Keep one report per feeder (the first one; later duplicates are ignored so
//!    a feeder cannot double-count its stake) and only reports whose feeder is an
//!    *active* committee member. Reports from unknown or inactive feeders carry
//!    no weight.
//! 2. Sort the surviving reports by price (ascending).
//! 3. Walk the sorted list accumulating stake. The median is the first price at
//!    which the cumulative stake reaches half of the participating stake
//!    (`2 * cumulative >= participating`). If the cumulative stake lands
//!    *exactly* on half and a higher price follows, the median is the midpoint
//!    of the two (the even-split case of an ordinary median).
//!
//! Quorum is `participating_stake * 10_000 >= total_active_stake * quorum_bps`
//! (evaluated as `participating >= ceil(total * bps / 10_000)` so it cannot overflow).
//! Worked examples live in `docs/ORACLE_COMMITTEE.md` and are pinned by the
//! unit tests at the bottom of this file.

use crate::admin::{_ensure_not_paused, _require_supported_schema};
use crate::common::{_emit_action_rejected, _extend_persistent_ttl};
use crate::errors::ContractError;
use crate::types::{DataKeyCore, DataKeyExt};
use soroban_sdk::{contracttype, symbol_short, Address, BytesN, Env, Vec};

/// Default committee quorum: two thirds of active stake (6 600 bps).
pub const DEFAULT_COMMITTEE_QUORUM_BPS: u32 = 6_600;
/// Upper bound on registered members; keeps aggregation cost bounded.
pub const MAX_COMMITTEE_MEMBERS: u32 = 32;

/// Member registration record for an oracle feeder
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CommitteeMember {
    pub feeder: Address,
    pub stake: i128,
    pub active: bool,
    pub registered_at: u64,
}

/// Price report submitted by an oracle feeder
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FeederReport {
    pub feeder: Address,
    pub price: i128,
    pub timestamp: u64,
}

/// Settlement payload for `resolve_round_committee` (Issue #946).
///
/// The envelope fields mirror `MultiFeedPayload` and are checked the same way
/// (round binding, network/contract binding, timestamp window, nonce). Every
/// report must be authorised by its feeder.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CommitteePayload {
    pub reports: Vec<FeederReport>,
    pub round_id: u32,
    pub nonce: u64,
    pub network_id: BytesN<32>,
    pub contract_addr: Address,
    pub timestamp: u64,
}

/// Aggregated oracle result
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AggregatedOraclePrice {
    /// Stake-weighted median price; `0` when no active member reported.
    pub price: i128,
    /// Stake of the active members whose reports were counted.
    pub total_stake_weight: i128,
    pub quorum_reached: bool,
}

/// Stake-Weighted Oracle Committee
pub struct OracleCommittee;

impl OracleCommittee {
    /// Calculate the stake-weighted median price from feeder reports.
    ///
    /// # Errors
    ///
    /// [`ContractError::InvalidAmount`] when `reports` is empty, a counted
    /// report carries a non-positive price, an active member has a
    /// non-positive stake, the committee has no active stake, or
    /// `required_quorum_bps > 10_000`. [`ContractError::Overflow`] if stake
    /// sums overflow `i128`.
    pub fn aggregate_reports(
        env: &Env,
        reports: &Vec<FeederReport>,
        members: &Vec<CommitteeMember>,
        required_quorum_bps: u32,
    ) -> Result<AggregatedOraclePrice, ContractError> {
        if reports.is_empty() || required_quorum_bps > 10_000 {
            return Err(ContractError::InvalidAmount);
        }

        let mut total_active_stake: i128 = 0;
        for member in members.iter() {
            if member.active {
                if member.stake <= 0 {
                    return Err(ContractError::InvalidAmount);
                }
                total_active_stake = total_active_stake
                    .checked_add(member.stake)
                    .ok_or(ContractError::Overflow)?;
            }
        }
        if total_active_stake == 0 {
            return Err(ContractError::InvalidAmount);
        }

        // (price, stake) of counted reports, kept sorted by price (insertion
        // sort: committees are small and bounded by the caller).
        let mut weighted: Vec<(i128, i128)> = Vec::new(env);
        let mut counted_feeders: Vec<Address> = Vec::new(env);
        let mut participating_stake: i128 = 0;

        for report in reports.iter() {
            if counted_feeders.contains(&report.feeder) {
                continue;
            }
            let Some(member) = members
                .iter()
                .find(|m| m.feeder == report.feeder && m.active)
            else {
                continue;
            };
            if report.price <= 0 {
                return Err(ContractError::InvalidAmount);
            }
            counted_feeders.push_back(report.feeder.clone());
            participating_stake = participating_stake
                .checked_add(member.stake)
                .ok_or(ContractError::Overflow)?;

            let mut at = weighted.len();
            for (index, (price, _)) in weighted.iter().enumerate() {
                if report.price < price {
                    at = index as u32;
                    break;
                }
            }
            weighted.insert(at, (report.price, member.stake));
        }

        let price = Self::weighted_median(&weighted, participating_stake)?;

        let required = Self::required_stake(total_active_stake, required_quorum_bps);
        let quorum_reached = participating_stake > 0 && participating_stake >= required;

        Ok(AggregatedOraclePrice {
            price,
            total_stake_weight: participating_stake,
            quorum_reached,
        })
    }

    /// `ceil(total * bps / 10_000)` without overflowing, so that
    /// `participating >= required` is exactly `participating * 10_000 >= total * bps`.
    pub fn required_stake(total_active_stake: i128, quorum_bps: u32) -> i128 {
        let bps = quorum_bps as i128;
        let whole = (total_active_stake / 10_000) * bps;
        let rest = (total_active_stake % 10_000) * bps;
        whole + (rest + 9_999) / 10_000
    }

    /// Weighted median of `(price, stake)` pairs sorted by price.
    fn weighted_median(
        sorted: &Vec<(i128, i128)>,
        total_stake: i128,
    ) -> Result<i128, ContractError> {
        if sorted.is_empty() || total_stake <= 0 {
            return Ok(0);
        }
        let mut cumulative: i128 = 0;
        for index in 0..sorted.len() {
            let (price, stake) = sorted.get(index).ok_or(ContractError::Overflow)?;
            cumulative = cumulative
                .checked_add(stake)
                .ok_or(ContractError::Overflow)?;
            let doubled = cumulative.checked_mul(2).ok_or(ContractError::Overflow)?;
            if doubled == total_stake {
                if let Some((next_price, _)) = sorted.get(index + 1) {
                    // Midpoint without overflowing on large prices.
                    return Ok(price + (next_price - price) / 2);
                }
                return Ok(price);
            }
            if doubled > total_stake {
                return Ok(price);
            }
        }
        // Unreachable: cumulative ends at total_stake.
        Err(ContractError::Overflow)
    }

    /// Slash a feeder for equivocation or malicious price report
    pub fn slash_feeder(
        _env: &Env,
        member: &mut CommitteeMember,
        slash_amount: i128,
    ) -> Result<i128, ContractError> {
        if slash_amount <= 0 {
            return Err(ContractError::InvalidAmount);
        }
        let actual_slash = member.stake.min(slash_amount);
        member.stake = member.stake.saturating_sub(actual_slash);
        if member.stake == 0 {
            member.active = false;
        }
        Ok(actual_slash)
    }
}

// ─── Registry (Issue #946) ────────────────────────────────────────────────────

fn members_key() -> DataKeyCore {
    DataKeyCore::Ext(DataKeyExt::CommitteeMembers)
}

fn quorum_key() -> DataKeyCore {
    DataKeyCore::Ext(DataKeyExt::CommitteeQuorumBps)
}

/// Loads the authenticated admin, rejecting while paused.
fn require_admin(env: &Env, action: soroban_sdk::Symbol) -> Result<Address, ContractError> {
    _require_supported_schema(env)?;
    let admin: Address = env
        .storage()
        .persistent()
        .get(&DataKeyCore::Admin)
        .ok_or(ContractError::AdminNotSet)?;
    admin.require_auth();
    _ensure_not_paused(env).inspect_err(|&e| _emit_action_rejected(env, &admin, action, e))?;
    Ok(admin)
}

/// Registered committee members (active and inactive).
pub fn get_committee_members(env: &Env) -> Vec<CommitteeMember> {
    let key = members_key();
    if env.storage().persistent().has(&key) {
        _extend_persistent_ttl(env, &key);
    }
    env.storage()
        .persistent()
        .get(&key)
        .unwrap_or(Vec::new(env))
}

/// Committee quorum in basis points of active stake.
pub fn get_committee_quorum_bps(env: &Env) -> u32 {
    env.storage()
        .persistent()
        .get(&quorum_key())
        .unwrap_or(DEFAULT_COMMITTEE_QUORUM_BPS)
}

fn save_members(env: &Env, members: &Vec<CommitteeMember>) {
    let key = members_key();
    env.storage().persistent().set(&key, members);
    _extend_persistent_ttl(env, &key);
}

/// Registers a feeder or updates its stake/active flag (admin only).
///
/// `stake` must be positive; at most [`MAX_COMMITTEE_MEMBERS`] feeders may be
/// registered. `registered_at` is kept on update. Emits `(cmte, member)`.
pub fn set_committee_member(
    env: &Env,
    feeder: Address,
    stake: i128,
    active: bool,
) -> Result<(), ContractError> {
    let admin = require_admin(env, symbol_short!("cmte_set"))?;
    if stake <= 0 {
        _emit_action_rejected(
            env,
            &admin,
            symbol_short!("cmte_set"),
            ContractError::InvalidAmount,
        );
        return Err(ContractError::InvalidAmount);
    }
    let mut members = get_committee_members(env);
    let existing = members.iter().position(|m| m.feeder == feeder);
    match existing {
        Some(index) => {
            let mut member = members.get(index as u32).ok_or(ContractError::Overflow)?;
            member.stake = stake;
            member.active = active;
            members.set(index as u32, member);
        }
        None => {
            if members.len() >= MAX_COMMITTEE_MEMBERS {
                _emit_action_rejected(
                    env,
                    &admin,
                    symbol_short!("cmte_set"),
                    ContractError::InvalidAmount,
                );
                return Err(ContractError::InvalidAmount);
            }
            members.push_back(CommitteeMember {
                feeder: feeder.clone(),
                stake,
                active,
                registered_at: env.ledger().timestamp(),
            });
        }
    }
    save_members(env, &members);
    #[allow(deprecated)]
    env.events().publish(
        (symbol_short!("cmte"), symbol_short!("member")),
        (feeder, stake, active),
    );
    Ok(())
}

/// Removes a feeder from the registry (admin only). Emits `(cmte, removed)`.
pub fn remove_committee_member(env: &Env, feeder: Address) -> Result<(), ContractError> {
    let admin = require_admin(env, symbol_short!("cmte_rm"))?;
    let mut members = get_committee_members(env);
    let Some(index) = members.iter().position(|m| m.feeder == feeder) else {
        _emit_action_rejected(
            env,
            &admin,
            symbol_short!("cmte_rm"),
            ContractError::InvalidAmount,
        );
        return Err(ContractError::InvalidAmount);
    };
    members.remove(index as u32);
    save_members(env, &members);
    #[allow(deprecated)]
    env.events()
        .publish((symbol_short!("cmte"), symbol_short!("removed")), (feeder,));
    Ok(())
}

/// Slashes a feeder's registered stake (admin only), deactivating it at zero.
/// Returns the amount actually slashed. Emits `(cmte, slash)`.
pub fn slash_committee_member(
    env: &Env,
    feeder: Address,
    amount: i128,
) -> Result<i128, ContractError> {
    let admin = require_admin(env, symbol_short!("cmte_sl"))?;
    let mut members = get_committee_members(env);
    let Some(index) = members.iter().position(|m| m.feeder == feeder) else {
        _emit_action_rejected(
            env,
            &admin,
            symbol_short!("cmte_sl"),
            ContractError::InvalidAmount,
        );
        return Err(ContractError::InvalidAmount);
    };
    let mut member = members.get(index as u32).ok_or(ContractError::Overflow)?;
    let slashed = OracleCommittee::slash_feeder(env, &mut member, amount)?;
    let (remaining, active) = (member.stake, member.active);
    members.set(index as u32, member);
    save_members(env, &members);
    #[allow(deprecated)]
    env.events().publish(
        (symbol_short!("cmte"), symbol_short!("slash")),
        (feeder, slashed, remaining, active),
    );
    Ok(slashed)
}

/// Sets the committee quorum in basis points, `1..=10_000` (admin only).
/// Emits `(cmte, quorum)`.
pub fn set_committee_quorum_bps(env: &Env, bps: u32) -> Result<(), ContractError> {
    let admin = require_admin(env, symbol_short!("cmte_q"))?;
    if bps == 0 || bps > 10_000 {
        _emit_action_rejected(
            env,
            &admin,
            symbol_short!("cmte_q"),
            ContractError::InvalidAmount,
        );
        return Err(ContractError::InvalidAmount);
    }
    env.storage().persistent().set(&quorum_key(), &bps);
    _extend_persistent_ttl(env, &quorum_key());
    #[allow(deprecated)]
    env.events()
        .publish((symbol_short!("cmte"), symbol_short!("quorum")), (bps,));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use soroban_sdk::testutils::Address as _;

    fn member(env: &Env, stake: i128, active: bool) -> CommitteeMember {
        CommitteeMember {
            feeder: Address::generate(env),
            stake,
            active,
            registered_at: 0,
        }
    }

    fn report(member: &CommitteeMember, price: i128) -> FeederReport {
        FeederReport {
            feeder: member.feeder.clone(),
            price,
            timestamp: 0,
        }
    }

    fn aggregate(
        env: &Env,
        members: &[CommitteeMember],
        reports: &[FeederReport],
        quorum_bps: u32,
    ) -> Result<AggregatedOraclePrice, ContractError> {
        let mut m = Vec::new(env);
        for x in members {
            m.push_back(x.clone());
        }
        let mut r = Vec::new(env);
        for x in reports {
            r.push_back(x.clone());
        }
        OracleCommittee::aggregate_reports(env, &r, &m, quorum_bps)
    }

    /// Worked example 1 in docs/ORACLE_COMMITTEE.md (odd split).
    #[test]
    fn weighted_median_worked_example_odd() {
        let env = Env::default();
        let a = member(&env, 10, true);
        let b = member(&env, 30, true);
        let c = member(&env, 20, true);
        let reports = [report(&a, 100), report(&b, 105), report(&c, 110)];
        let out = aggregate(&env, &[a, b, c], &reports, 6_600).unwrap();
        // Sorted: 100(10) 105(30) 110(20); total 60, half 30; cumulative 10, 40 -> 105.
        assert_eq!(out.price, 105);
        assert_eq!(out.total_stake_weight, 60);
        assert!(out.quorum_reached);
    }

    /// Worked example 2: a heavy feeder pulls the median off the plain median.
    #[test]
    fn weighted_median_follows_stake_not_head_count() {
        let env = Env::default();
        let a = member(&env, 10, true);
        let b = member(&env, 10, true);
        let whale = member(&env, 50, true);
        let reports = [report(&a, 100), report(&b, 101), report(&whale, 120)];
        let out = aggregate(&env, &[a, b, whale], &reports, 5_000).unwrap();
        // Unweighted median would be 101; weighted: 10, 20, 70 of 70 -> 120.
        assert_eq!(out.price, 120);
    }

    /// Worked example 3: cumulative stake lands exactly on half -> midpoint.
    #[test]
    fn weighted_median_even_split_takes_midpoint() {
        let env = Env::default();
        let a = member(&env, 25, true);
        let b = member(&env, 25, true);
        let c = member(&env, 50, true);
        let reports = [report(&c, 110), report(&a, 100), report(&b, 104)];
        let out = aggregate(&env, &[a, b, c], &reports, 6_600).unwrap();
        // Sorted: 100(25) 104(25) 110(50); cumulative 50 == half of 100 -> (104+110)/2.
        assert_eq!(out.price, 107);
    }

    /// The first report is the old behaviour; it must no longer win.
    #[test]
    fn report_order_does_not_change_the_median() {
        let env = Env::default();
        let a = member(&env, 10, true);
        let b = member(&env, 10, true);
        let c = member(&env, 10, true);
        let forward = [report(&a, 300), report(&b, 100), report(&c, 200)];
        let backward = [report(&c, 200), report(&b, 100), report(&a, 300)];
        let members = [a, b, c];
        assert_eq!(
            aggregate(&env, &members, &forward, 5_000).unwrap().price,
            200
        );
        assert_eq!(
            aggregate(&env, &members, &backward, 5_000).unwrap().price,
            200
        );
    }

    #[test]
    fn single_reporter_is_its_own_median() {
        let env = Env::default();
        let a = member(&env, 10, true);
        let b = member(&env, 90, true);
        let out = aggregate(&env, &[a.clone(), b], &[report(&a, 123)], 6_600).unwrap();
        assert_eq!(out.price, 123);
        assert_eq!(out.total_stake_weight, 10);
        assert!(!out.quorum_reached, "10 of 100 stake is below 66%");
    }

    #[test]
    fn inactive_and_unknown_feeders_carry_no_weight() {
        let env = Env::default();
        let a = member(&env, 40, true);
        let b = member(&env, 40, true);
        let retired = member(&env, 1_000, false);
        let stranger = member(&env, 1_000, true);
        let reports = [
            report(&a, 100),
            report(&b, 102),
            report(&retired, 999),
            report(&stranger, 999),
        ];
        let out = aggregate(&env, &[a, b, retired], &reports, 10_000).unwrap();
        assert_eq!(out.price, 101);
        assert_eq!(out.total_stake_weight, 80);
        assert!(
            out.quorum_reached,
            "inactive stake does not count toward the total"
        );
    }

    #[test]
    fn duplicate_reports_count_once() {
        let env = Env::default();
        let a = member(&env, 10, true);
        let b = member(&env, 30, true);
        let reports = [
            report(&a, 100),
            report(&a, 100),
            report(&a, 100),
            report(&b, 200),
        ];
        let out = aggregate(&env, &[a, b], &reports, 5_000).unwrap();
        assert_eq!(out.total_stake_weight, 40);
        assert_eq!(out.price, 200);
    }

    #[test]
    fn quorum_bps_gates_quorum_reached() {
        let env = Env::default();
        let a = member(&env, 66, true);
        let b = member(&env, 34, true);
        let reports = [report(&a, 100)];
        let members = [a, b];
        assert!(
            aggregate(&env, &members, &reports, 6_600)
                .unwrap()
                .quorum_reached
        );
        assert!(
            !aggregate(&env, &members, &reports, 6_601)
                .unwrap()
                .quorum_reached
        );
        assert!(
            aggregate(&env, &members, &reports, 0)
                .unwrap()
                .quorum_reached
        );
        assert_eq!(
            OracleCommittee::required_stake(3, 6_600),
            2,
            "1.98 rounds up"
        );
        assert_eq!(OracleCommittee::required_stake(100, 6_601), 67);
        assert_eq!(
            OracleCommittee::required_stake(i128::MAX, 10_000),
            i128::MAX
        );
    }

    #[test]
    fn no_counted_reports_misses_quorum_with_zero_price() {
        let env = Env::default();
        let a = member(&env, 10, true);
        let stranger = member(&env, 10, true);
        let out = aggregate(&env, &[a], &[report(&stranger, 100)], 0).unwrap();
        assert_eq!(out.price, 0);
        assert_eq!(out.total_stake_weight, 0);
        assert!(!out.quorum_reached);
    }

    #[test]
    fn invalid_inputs_return_invalid_amount() {
        let env = Env::default();
        let a = member(&env, 10, true);
        assert_eq!(
            aggregate(&env, core::slice::from_ref(&a), &[], 5_000),
            Err(ContractError::InvalidAmount)
        );
        assert_eq!(
            aggregate(&env, &[member(&env, 10, false)], &[report(&a, 1)], 5_000),
            Err(ContractError::InvalidAmount),
            "no active stake"
        );
        assert_eq!(
            aggregate(&env, core::slice::from_ref(&a), &[report(&a, 0)], 5_000),
            Err(ContractError::InvalidAmount)
        );
        assert_eq!(
            aggregate(&env, core::slice::from_ref(&a), &[report(&a, -5)], 5_000),
            Err(ContractError::InvalidAmount)
        );
        assert_eq!(
            aggregate(&env, core::slice::from_ref(&a), &[report(&a, 1)], 10_001),
            Err(ContractError::InvalidAmount)
        );
        assert_eq!(
            aggregate(&env, &[member(&env, 0, true)], &[report(&a, 1)], 5_000),
            Err(ContractError::InvalidAmount)
        );
    }

    #[test]
    fn large_stakes_and_prices_do_not_overflow_silently() {
        let env = Env::default();
        let a = member(&env, i128::MAX / 2, true);
        let b = member(&env, i128::MAX / 2, true);
        let reports = [report(&a, i128::MAX - 1), report(&b, i128::MAX - 3)];
        let out = aggregate(&env, &[a.clone(), b.clone()], &reports, 10_000).unwrap();
        assert_eq!(out.price, i128::MAX - 2);
        assert!(out.quorum_reached);
        // A third member pushes the stake total past i128::MAX: reported, not wrapped.
        let c = member(&env, 10, true);
        assert_eq!(
            aggregate(&env, &[a, b, c], &reports, 5_000),
            Err(ContractError::Overflow)
        );
    }

    #[test]
    fn slash_deactivates_at_zero_and_rejects_non_positive() {
        let env = Env::default();
        let mut m = member(&env, 10, true);
        assert_eq!(OracleCommittee::slash_feeder(&env, &mut m, 4), Ok(4));
        assert!(m.active);
        assert_eq!(OracleCommittee::slash_feeder(&env, &mut m, 100), Ok(6));
        assert_eq!(m.stake, 0);
        assert!(!m.active);
        assert_eq!(
            OracleCommittee::slash_feeder(&env, &mut m, 0),
            Err(ContractError::InvalidAmount)
        );
    }
}
