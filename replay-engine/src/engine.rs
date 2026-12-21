// SPDX-License-Identifier: MIT
//! Deterministic replay entrypoint — uses the same settlement math as live settlement.

use crate::errors::ContractError;
use crate::fee_incidence::FeeIncidence;
use crate::math_common::BPS_DENOMINATOR;
use crate::settlement_math::{
    compute_precision_payouts_with_policy_and_model, compute_updown_payouts_with_model,
    PrecisionEntry, PrecisionPayoutPolicy, PrecisionScoringMode, PrecisionScoringPolicy,
    UpDownPosition,
};
use crate::transcript::{
    ArchiveStatus, OutcomeKind, RoundTranscript, TerminalAction, TranscriptError, TranscriptMode,
    TranscriptParticipant,
};

#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize)]
pub struct ReplayPayout {
    pub index: usize,
    pub payout: i128,
    pub outcome: OutcomeKind,
}

#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize)]
pub struct ReplayResult {
    pub archive_status: ArchiveStatus,
    pub total_fee: i128,
    pub payouts: Vec<ReplayPayout>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ReplayError {
    Transcript(TranscriptError),
    Settlement(ContractError),
    OracleRoundMismatch { transcript: u64, oracle: u64 },
}

impl std::fmt::Display for ReplayError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Transcript(e) => write!(f, "{e}"),
            Self::Settlement(e) => write!(f, "settlement math error: {e:?}"),
            Self::OracleRoundMismatch { transcript, oracle } => write!(
                f,
                "oracle.round_id {oracle} != transcript.round_id {transcript}"
            ),
        }
    }
}

impl std::error::Error for ReplayError {}

impl From<TranscriptError> for ReplayError {
    fn from(value: TranscriptError) -> Self {
        Self::Transcript(value)
    }
}

impl From<ContractError> for ReplayError {
    fn from(value: ContractError) -> Self {
        Self::Settlement(value)
    }
}

/// State after applying every recorded early cash-out, before terminal routing.
struct PreparedRound<'a> {
    /// Participants still active at settlement, in canonical index order.
    active: Vec<&'a TranscriptParticipant>,
    /// Cash-out payouts already owed to participants who exited early.
    cashout_payouts: Vec<ReplayPayout>,
    /// Pool totals after deducting every cashed-out position's full stake.
    pool_up: i128,
    pool_down: i128,
    /// Forfeits credited to the protocol fee treasury by cash-outs.
    cashout_fee: i128,
}

/// Recompute round outcomes from a canonical transcript.
pub fn replay_round(transcript: &RoundTranscript) -> Result<ReplayResult, ReplayError> {
    transcript.validate_schema()?;

    if transcript.oracle.round_id != transcript.round_id {
        return Err(ReplayError::OracleRoundMismatch {
            transcript: transcript.round_id,
            oracle: transcript.oracle.round_id,
        });
    }

    let prepared = prepare_round(transcript)?;

    match transcript.terminal {
        TerminalAction::Cancel => replay_full_refund(
            transcript,
            prepared,
            ArchiveStatus::Cancelled,
            OutcomeKind::Void,
        ),
        TerminalAction::Void => replay_full_refund(
            transcript,
            prepared,
            ArchiveStatus::Voided,
            OutcomeKind::Void,
        ),
        TerminalAction::FallbackRefund => replay_full_refund(
            transcript,
            prepared,
            ArchiveStatus::FallbackRefund,
            OutcomeKind::Refund,
        ),
        TerminalAction::Resolve => {
            if let Some(min) = transcript.min_participants {
                if (prepared.active.len() as u32) < min {
                    return replay_full_refund(
                        transcript,
                        prepared,
                        ArchiveStatus::FallbackRefund,
                        OutcomeKind::Refund,
                    );
                }
            }
            replay_resolve(transcript, prepared)
        }
    }
}

/// Apply recorded early cash-outs in execution order.
///
/// Mirrors `cash_out_early` in `contracts/src/betting.rs`: the forfeit is
/// `stake * penalty_bps / 10_000` (floor), the participant receives the
/// remainder as pending winnings, and their full stake is removed from the
/// side pool and from the active participant set.
fn prepare_round<'a>(transcript: &'a RoundTranscript) -> Result<PreparedRound<'a>, ReplayError> {
    let mut pool_up = transcript.pool_up;
    let mut pool_down = transcript.pool_down;
    let mut cashout_fee = 0i128;
    let mut cashout_payouts = Vec::with_capacity(transcript.cashouts.len());
    let mut cashed_out_indices: Vec<usize> = Vec::with_capacity(transcript.cashouts.len());

    for cashout in &transcript.cashouts {
        // validate_schema guarantees the index exists and is unique, and
        // participant indices are 0..len in canonical order.
        let participant = &transcript.participants[cashout.index];
        let stake = participant.amount;
        let forfeit = stake
            .checked_mul(cashout.penalty_bps as i128)
            .ok_or(ContractError::Overflow)?
            / BPS_DENOMINATOR;
        let payout = stake.checked_sub(forfeit).ok_or(ContractError::Overflow)?;

        if participant.side_up.unwrap_or(true) {
            pool_up = pool_up.checked_sub(stake).ok_or(ContractError::Overflow)?;
        } else {
            pool_down = pool_down
                .checked_sub(stake)
                .ok_or(ContractError::Overflow)?;
        }

        cashout_fee = cashout_fee
            .checked_add(forfeit)
            .ok_or(ContractError::Overflow)?;
        cashout_payouts.push(ReplayPayout {
            index: participant.index,
            payout,
            outcome: OutcomeKind::Refund,
        });
        cashed_out_indices.push(participant.index);
    }

    let active = transcript
        .participants
        .iter()
        .filter(|p| !cashed_out_indices.contains(&p.index))
        .collect();

    Ok(PreparedRound {
        active,
        cashout_payouts,
        pool_up,
        pool_down,
        cashout_fee,
    })
}

fn replay_full_refund(
    _transcript: &RoundTranscript,
    prepared: PreparedRound<'_>,
    status: ArchiveStatus,
    outcome: OutcomeKind,
) -> Result<ReplayResult, ReplayError> {
    let mut payouts = prepared.cashout_payouts;
    payouts.extend(prepared.active.iter().map(|p| ReplayPayout {
        index: p.index,
        payout: p.amount,
        outcome,
    }));
    payouts.sort_by_key(|p| p.index);
    Ok(ReplayResult {
        archive_status: status,
        total_fee: prepared.cashout_fee,
        payouts,
    })
}

fn replay_resolve(
    transcript: &RoundTranscript,
    prepared: PreparedRound<'_>,
) -> Result<ReplayResult, ReplayError> {
    let final_price = transcript.final_price;
    // Transcripts recorded before #531 omit `fee_model`; absent means the
    // pre-#268 behaviour, which was always fee-on-pot.
    let fee_model = FeeIncidence::from_code(transcript.fee_model.unwrap_or(0));

    match transcript.mode {
        TranscriptMode::UpDown => {
            let positions: Vec<UpDownPosition> = prepared
                .active
                .iter()
                .map(|p| UpDownPosition {
                    index: p.index,
                    amount: p.amount,
                    side_up: p.side_up.unwrap_or(true),
                })
                .collect();

            // The engine derives the fee itself and applies the price
            // direction. Recomputing it here from `(pool_up, pool_down)`
            // would tax the wrong pool under `FeeOnWinnings`, whose base is
            // the *losing* side (Issue #531).
            let settlement = compute_updown_payouts_with_model(
                &positions,
                transcript.price_start,
                final_price,
                prepared.pool_up,
                prepared.pool_down,
                transcript.fee_bps,
                fee_model,
            )?;
            let entries = settlement.payouts;
            let total_fee = prepared
                .cashout_fee
                .checked_add(settlement.fee_amount)
                .ok_or(ContractError::PayoutOverflow)?;

            let mut payouts = prepared.cashout_payouts;
            payouts.extend(entries.iter().map(|e| ReplayPayout {
                index: e.index,
                payout: e.payout,
                outcome: if e.is_refund {
                    OutcomeKind::Refund
                } else if e.is_winner {
                    OutcomeKind::Win
                } else {
                    OutcomeKind::Loss
                },
            }));
            payouts.sort_by_key(|p| p.index);

            Ok(ReplayResult {
                archive_status: ArchiveStatus::Resolved,
                total_fee,
                payouts,
            })
        }
        TranscriptMode::Precision => {
            let entries: Vec<PrecisionEntry> = prepared
                .active
                .iter()
                .map(|p| PrecisionEntry {
                    index: p.index,
                    predicted_price: p.commit_reveal.predicted_price,
                    amount: p.amount,
                    revealed: p.commit_reveal.revealed,
                })
                .collect();

            let settlement = compute_precision_payouts_with_policy_and_model(
                &entries,
                final_price,
                transcript.fee_bps,
                PrecisionScoringPolicy {
                    mode: PrecisionScoringMode::AbsoluteDistance,
                    confidence_band: None,
                },
                PrecisionPayoutPolicy::Equal,
                fee_model,
            )?;

            let math = settlement.payouts;
            let total_fee = prepared
                .cashout_fee
                .checked_add(settlement.fee_amount)
                .ok_or(ContractError::PayoutOverflow)?;

            let mut payouts = prepared.cashout_payouts;
            payouts.extend(math.iter().map(|e| ReplayPayout {
                index: e.index,
                payout: e.payout,
                outcome: if e.is_refund {
                    OutcomeKind::Refund
                } else if e.is_winner {
                    OutcomeKind::Win
                } else {
                    OutcomeKind::Loss
                },
            }));
            payouts.sort_by_key(|p| p.index);

            Ok(ReplayResult {
                archive_status: ArchiveStatus::Resolved,
                total_fee,
                payouts,
            })
        }
    }
}

/// Build expected outcome block from a replay result (for recording live transcripts).
pub fn replay_to_expected(replay: &ReplayResult) -> crate::transcript::ExpectedOutcome {
    crate::transcript::ExpectedOutcome {
        archive_status: replay.archive_status,
        total_fee: replay.total_fee,
        payouts: replay
            .payouts
            .iter()
            .map(|p| crate::transcript::ExpectedPayout {
                index: p.index,
                payout: p.payout,
                outcome: p.outcome,
            })
            .collect(),
    }
}
