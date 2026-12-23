//! Undo operations (Phase 4): public types and errors for undoing
//! assignments.
//!
//! The mutation itself lives in [`crate::portfolio::Portfolio::undo_last_entry`]
//! (it needs the portfolio's private collections); this module defines the
//! public surface: [`UndoError`], [`UndoSummary`] (what
//! [`crate::Account::peek_undo`] reports) and [`UndoOutcome`].
//!
//! Semantics (see docs §16): only the TOP entry of the undo stack can be
//! undone; success pops it; there is no redo. An entry is *stale* when the
//! transaction's current state or allocations no longer match the entry's
//! recorded "after" state — then nothing changes. Notes are deliberately
//! not a conflict: a note edited after the operation is restored to the
//! entry's `before_note` only if the current note still equals the entry's
//! `after_note`. Phase 5 transfer/adjustment entries have no lifecycle
//! state: their staleness check is that the canonical record still exists
//! and still describes the entry; undoing one removes the record entirely.

use crate::money::Money;
use crate::portfolio::TxState;
use std::fmt;

/// Why an undo could not be performed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UndoError {
    /// The undo stack is empty.
    NothingToUndo,
    /// The top entry cannot be undone: it predates Phase 4 (no state
    /// information — we never guess) or is an entry kind undo does not
    /// handle.
    UnsupportedEntry,
    /// The entry references a transaction that is not in the canonical
    /// collection.
    UnknownTransaction(String),
    /// The entry (or one of its allocations) references an envelope that
    /// does not exist.
    UnknownEnvelope(String),
    /// The account changed since the operation was recorded: the
    /// transaction's current state or allocations do not match the entry's
    /// recorded "after" state. Nothing was changed.
    StaleUndo,
    /// Reverting the entry would overflow a money balance. Nothing was
    /// changed.
    Overflow,
}

impl fmt::Display for UndoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            UndoError::NothingToUndo => write!(f, "nothing to undo: the undo stack is empty"),
            UndoError::UnsupportedEntry => write!(
                f,
                "this undo entry cannot be undone (missing state information or unsupported kind)"
            ),
            UndoError::UnknownTransaction(id) => {
                write!(f, "undo entry references unknown transaction {id:?}")
            }
            UndoError::UnknownEnvelope(id) => {
                write!(f, "undo entry references unknown envelope {id:?}")
            }
            UndoError::StaleUndo => write!(
                f,
                "the account changed since this operation; the undo entry is stale"
            ),
            UndoError::Overflow => write!(f, "undo would overflow a money balance"),
        }
    }
}

impl std::error::Error for UndoError {}

/// Which kind of operation an [`UndoSummary`] reverts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UndoKind {
    /// An assignment (or ignore) of a bank transaction.
    Assignment,
    /// A transfer between two envelopes (Phase 5).
    Transfer,
    /// A balance adjustment on one envelope (Phase 5).
    Adjustment,
}

/// Summary of the topmost undo entry, for `Account::peek_undo`.
///
/// Covers assignments, transfers and adjustments (Phase 6a step 0):
/// [`description`](UndoSummary::description) is human-readable text built
/// from the canonical record and the envelope names (e.g.
/// `Assigned Market $-42.10 to Groceries`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UndoSummary {
    /// Which operation the entry reverts.
    pub kind: UndoKind,
    /// Canonical transaction id the entry refers to.
    pub transaction_id: String,
    /// Human-readable summary of what undoing will revert.
    pub description: String,
    /// Transaction date (ISO-8601, from the canonical record).
    pub date: String,
    /// Transaction amount (signed delta for adjustments, positive for
    /// transfers).
    pub amount: Money,
    /// Lifecycle states for assignment entries; `None` for transfer and
    /// adjustment entries (those records are removed on undo — there is no
    /// lifecycle state to restore).
    pub state_before: Option<TxState>,
    pub state_after: Option<TxState>,
    /// `(envelope name, amount)` pairs the operation allocated to, in
    /// envelope-id order (empty for ignore entries; from/to for transfers;
    /// the single envelope and its delta for adjustments).
    pub envelopes_after: Vec<(String, Money)>,
    /// User who performed the operation, if known.
    pub performed_by: Option<String>,
    /// ISO-8601 timestamp of the operation.
    pub performed_at: String,
}

/// What a successful `Account::undo_last` restored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UndoOutcome {
    /// Canonical transaction id that was reverted.
    pub transaction_id: String,
    /// State the transaction is back in. `None` for Phase 5 transfer and
    /// adjustment undos: the canonical record is removed entirely, so there
    /// is no lifecycle state to restore.
    pub restored_state: Option<TxState>,
}
