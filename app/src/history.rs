//! Envelope history query (Phase 5 step 4): display-ready rows for the GUI.
//!
//! [`crate::portfolio::Portfolio::envelope_history`] (implemented there,
//! since it owns the collections) resolves an envelope's transaction index
//! into [`HistoryRow`]s: one row per indexed record, in `(date, id)` order,
//! each carrying its signed balance impact on the queried envelope and a
//! running balance. On validation-clean files the final row's running
//! balance reconciles with the envelope's persisted `actual_amount`.
//!
//! The Ignore bucket is not an envelope and has no history rows here.

use crate::money::Money;
use std::fmt;

/// What kind of canonical record a history row came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HistoryKind {
    /// A bank transaction with an allocation to the queried envelope.
    Bank,
    /// An envelope transfer touching the queried envelope.
    Transfer,
    /// A balance adjustment to the queried envelope.
    Adjustment,
}

impl fmt::Display for HistoryKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HistoryKind::Bank => write!(f, "bank"),
            HistoryKind::Transfer => write!(f, "transfer"),
            HistoryKind::Adjustment => write!(f, "adjustment"),
        }
    }
}

/// Why an envelope history query failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HistoryError {
    /// No envelope with that id exists (the Ignore bucket is not an
    /// envelope and is not covered by the query).
    UnknownEnvelope(String),
    /// The envelope's index references a transaction that is not in the
    /// canonical collection, or a bank record that carries no allocation for
    /// the queried envelope. Structural validation rejects both; the query
    /// refuses rather than guessing.
    DanglingReference {
        /// The id the index (or the record) could not resolve.
        transaction_id: String,
        /// The envelope the query was made for.
        envelope_id: String,
    },
    /// Accumulating the running balance would overflow a money value.
    /// Nothing was produced.
    Overflow,
}

impl fmt::Display for HistoryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HistoryError::UnknownEnvelope(id) => {
                write!(f, "no envelope with id {id:?}")
            }
            HistoryError::DanglingReference {
                transaction_id,
                envelope_id,
            } => write!(
                f,
                "envelope {envelope_id:?} references transaction {transaction_id:?}, \
                 which is missing or does not reference the envelope"
            ),
            HistoryError::Overflow => {
                write!(f, "envelope history running balance would overflow")
            }
        }
    }
}

impl std::error::Error for HistoryError {}

/// One display-ready row of an envelope's history.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryRow {
    /// Canonical transaction id.
    pub transaction_id: String,
    /// Kind of the record the row came from.
    pub kind: HistoryKind,
    /// Record date.
    pub date: chrono::NaiveDate,
    /// Description as stored on the record.
    pub description: String,
    /// Signed balance impact on the queried envelope (positive = inflow):
    /// the bank allocation amount, the transfer amount with sign, or the
    /// adjustment delta.
    pub amount: Money,
    /// Running balance after this row: the envelope's opening balance plus
    /// every row up to and including this one. On validation-clean files the
    /// last row's `balance_after` equals the envelope's `actual_amount`.
    pub balance_after: Money,
    /// Note stored on the record, or `None` when it carries none
    /// (Phase 6c).
    pub note: Option<String>,
    /// Who acted on the record: the user's display name, else username,
    /// else the raw user id. `None` when the record is unattributed, or
    /// when the query was made without access to the account's user table
    /// (see [`crate::Portfolio::envelope_history`]).
    pub actor: Option<String>,
    /// When the action happened: the allocation's `assigned_at` or the
    /// record's `performed_at`, parsed as UTC. `None` when unknown or not
    /// parseable as RFC 3339.
    pub at: Option<chrono::DateTime<chrono::Utc>>,
    /// How many envelopes the bank transaction was split across: for bank
    /// rows the number of allocations on the record (at least 1), for
    /// transfers and adjustments always 1.
    pub split_count: usize,
    /// The full bank amount when `split_count > 1` (the pre-split total);
    /// `None` for unsplit rows and for every non-bank kind.
    pub total_amount: Option<Money>,
    /// For transfer rows: the display NAME of the other envelope (falls
    /// back to the other envelope's id when it is no longer in the
    /// account). `None` for every other kind.
    pub counterparty: Option<String>,
}
