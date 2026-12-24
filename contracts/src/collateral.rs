// SPDX-License-Identifier: MIT
//! Collateral Adapter Module (SAC / Token Collateral Integration)
//!
//! Provides abstract collateral operations for escrow, release, payout, and protocol fee collection.
//! Supports both Virtual Mode (internal balances for testing/demo) and Real Mode (Stellar Asset Contract / Soroban token).
//!
//! # Wiring (Issue #947)
//!
//! The mode is chosen by `DataKeyExt::CollateralToken`: unset = Virtual (the
//! default, behaviour unchanged), set = RealToken. It can be set once, by the
//! admin, on a fresh deployment (no round ever created) — see
//! [`set_collateral_token`]. In RealToken mode the contract moves tokens at
//! every point where value enters or leaves it:
//!
//! | Path | Call | Direction |
//! | --- | --- | --- |
//! | `place_bet`, `place_precision_prediction`, `commit_prediction` | [`CollateralAdapter::lock`] | user → contract |
//! | `claim_winnings`, `claim_many` (winnings, refunds, cash-outs all accrue as pending) | [`CollateralAdapter::payout`] | contract → user |
//! | `withdraw_protocol_fee`, governance fee withdrawal | [`CollateralAdapter::collect_fee`] | contract → treasury recipient |
//! | `top_up_insurance_fund` | [`CollateralAdapter::lock`] | admin → contract |
//! | `withdraw_insurance_fund`, governance insurance withdrawal | [`CollateralAdapter::payout`] | contract → recipient |
//! | `reclaim_expired_pending_winnings` | [`CollateralAdapter::payout`] | contract → admin |
//!
//! Each call is the **last** state-relevant step of its entrypoint (CEI): all
//! checks and storage effects come first, and a rejected transfer returns
//! [`ContractError::CollateralTransferFailed`], which makes Soroban discard
//! every storage write of the invocation. See `docs/CEI_AUDIT.md`.

use crate::admin::{_ensure_not_paused, _require_supported_schema};
use crate::common::{_emit_action_rejected, _extend_persistent_ttl};
use crate::errors::ContractError;
use crate::types::{DataKeyCore, DataKeyExt};
use soroban_sdk::{symbol_short, Address, Env, IntoVal, Symbol, Val};

/// Mode of operation for collateral management
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CollateralMode {
    /// Virtual internal balance accounting
    Virtual,
    /// Real Stellar Asset Contract (SAC) token transfers
    RealToken,
}

/// Collateral management trait enforcing Checks-Effects-Interactions (CEI) discipline
pub trait CollateralAdapter {
    /// Escrow collateral from user into contract custody
    fn lock(&self, env: &Env, from: &Address, amount: i128) -> Result<(), ContractError>;

    /// Release escrowed collateral back to user
    fn release(&self, env: &Env, to: &Address, amount: i128) -> Result<(), ContractError>;

    /// Pay out winnings from contract pool to user
    fn payout(&self, env: &Env, to: &Address, amount: i128) -> Result<(), ContractError>;

    /// Transfer protocol fee to treasury
    fn collect_fee(&self, env: &Env, treasury: &Address, amount: i128)
        -> Result<(), ContractError>;
}

/// Concrete implementation of CollateralAdapter supporting both Virtual and Real Token modes
pub struct StandardCollateralAdapter {
    pub mode: CollateralMode,
    pub token_address: Option<Address>,
}

impl StandardCollateralAdapter {
    pub fn virtual_mode() -> Self {
        Self {
            mode: CollateralMode::Virtual,
            token_address: None,
        }
    }

    pub fn real_mode(token_address: Address) -> Self {
        Self {
            mode: CollateralMode::RealToken,
            token_address: Some(token_address),
        }
    }
}

impl CollateralAdapter for StandardCollateralAdapter {
    fn lock(&self, env: &Env, from: &Address, amount: i128) -> Result<(), ContractError> {
        if amount <= 0 {
            return Err(ContractError::InvalidAmount);
        }

        match self.mode {
            CollateralMode::Virtual => {
                // Internal balance check & effect
                Ok(())
            }
            CollateralMode::RealToken => {
                let token_addr = self
                    .token_address
                    .as_ref()
                    .ok_or(ContractError::InvalidAmount)?;
                let contract_addr = env.current_contract_address();
                token_transfer(env, token_addr, from, &contract_addr, amount)
            }
        }
    }

    fn release(&self, env: &Env, to: &Address, amount: i128) -> Result<(), ContractError> {
        if amount <= 0 {
            return Err(ContractError::InvalidAmount);
        }

        match self.mode {
            CollateralMode::Virtual => Ok(()),
            CollateralMode::RealToken => {
                let token_addr = self
                    .token_address
                    .as_ref()
                    .ok_or(ContractError::InvalidAmount)?;
                let contract_addr = env.current_contract_address();
                token_transfer(env, token_addr, &contract_addr, to, amount)
            }
        }
    }

    fn payout(&self, env: &Env, to: &Address, amount: i128) -> Result<(), ContractError> {
        self.release(env, to, amount)
    }

    fn collect_fee(
        &self,
        env: &Env,
        treasury: &Address,
        amount: i128,
    ) -> Result<(), ContractError> {
        self.release(env, treasury, amount)
    }
}

/// `token.transfer(from, to, amount)`, mapping any failure of the token
/// contract (panic, error, missing auth) to `CollateralTransferFailed`
/// instead of trapping, so the caller's `Err` rolls the invocation back.
fn token_transfer(
    env: &Env,
    token: &Address,
    from: &Address,
    to: &Address,
    amount: i128,
) -> Result<(), ContractError> {
    let args: soroban_sdk::Vec<Val> = (from, to, amount).into_val(env);
    match env.try_invoke_contract::<(), soroban_sdk::Error>(
        token,
        &Symbol::new(env, "transfer"),
        args,
    ) {
        Ok(Ok(())) => Ok(()),
        _ => Err(ContractError::CollateralTransferFailed),
    }
}

fn token_key() -> DataKeyCore {
    DataKeyCore::Ext(DataKeyExt::CollateralToken)
}

/// The configured collateral token, if RealToken mode is enabled.
pub fn get_collateral_token(env: &Env) -> Option<Address> {
    let key = token_key();
    let token: Option<Address> = env.storage().persistent().get(&key);
    if token.is_some() {
        _extend_persistent_ttl(env, &key);
    }
    token
}

/// The adapter for RealToken mode, or `None` in Virtual mode. Entry points
/// keep their existing internal-balance logic when this is `None`.
pub fn real_token_adapter(env: &Env) -> Option<StandardCollateralAdapter> {
    get_collateral_token(env).map(StandardCollateralAdapter::real_mode)
}

/// Enables RealToken collateral mode with `token` (admin only, one-shot).
///
/// Allowed only while no round has ever been created, so internal balances
/// and pending winnings accrued in Virtual mode can never be paid out in
/// real tokens. Returns `CollateralModeLocked` otherwise. Emits
/// `(collat, token)`.
pub fn set_collateral_token(env: &Env, token: Address) -> Result<(), ContractError> {
    _require_supported_schema(env)?;
    let admin: Address = env
        .storage()
        .persistent()
        .get(&DataKeyCore::Admin)
        .ok_or(ContractError::AdminNotSet)?;
    admin.require_auth();
    _ensure_not_paused(env)
        .inspect_err(|&e| _emit_action_rejected(env, &admin, symbol_short!("collat"), e))?;

    let storage = env.storage().persistent();
    let rounds_exist =
        storage.has(&DataKeyCore::LastRoundId) || storage.has(&DataKeyCore::ActiveRound);
    if storage.has(&token_key()) || rounds_exist {
        _emit_action_rejected(
            env,
            &admin,
            symbol_short!("collat"),
            ContractError::CollateralModeLocked,
        );
        return Err(ContractError::CollateralModeLocked);
    }
    storage.set(&token_key(), &token);
    _extend_persistent_ttl(env, &token_key());
    #[allow(deprecated)]
    env.events()
        .publish((symbol_short!("collat"), symbol_short!("token")), (token,));
    Ok(())
}
