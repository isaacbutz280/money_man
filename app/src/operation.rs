//! Phase 5: envelope-transfer and balance-adjustment operations.
//!
//! The public entry points live on [`crate::Account`]
//! (`transfer_between_envelopes` / `adjust_envelope_balance`); this module
//! carries the typed error they report. Money moves use checked arithmetic
//! only, and every refusal happens before any state changes, so a refused
//! operation leaves the account exactly as it was.

use std::fmt;

/// Errors reported by the Phase 5 envelope operations. Typed and panic-free;
/// every variant maps to one validation rule enforced up front.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OperationError {
    /// The envelope id is not a known ordinary envelope (the Ignore bucket
    /// does not participate in transfers or adjustments).
    UnknownEnvelope(String),
    /// Transfer endpoints must be two different envelopes.
    SameEnvelope,
    /// Transfer amounts must be strictly positive minor units.
    NonPositiveAmount,
    /// Adjustment deltas are signed but never zero.
    ZeroDelta,
    /// `performed_by` names a user that is not in the account's user table.
    UnknownUser(String),
    /// A balance move would overflow i64 minor units.
    Overflow,
}

impl fmt::Display for OperationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownEnvelope(id) => write!(f, "unknown envelope {:?}", id),
            Self::SameEnvelope => write!(f, "transfer endpoints must differ"),
            Self::NonPositiveAmount => write!(f, "transfer amount must be positive"),
            Self::ZeroDelta => write!(f, "adjustment delta must be non-zero"),
            Self::UnknownUser(username) => write!(f, "unknown user {:?}", username),
            Self::Overflow => write!(f, "balance move would overflow i64 minor units"),
        }
    }
}

impl std::error::Error for OperationError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_messages_are_stable() {
        assert_eq!(
            OperationError::UnknownEnvelope("groceries".to_string()).to_string(),
            "unknown envelope \"groceries\""
        );
        assert_eq!(
            OperationError::SameEnvelope.to_string(),
            "transfer endpoints must differ"
        );
        assert_eq!(
            OperationError::NonPositiveAmount.to_string(),
            "transfer amount must be positive"
        );
        assert_eq!(
            OperationError::ZeroDelta.to_string(),
            "adjustment delta must be non-zero"
        );
        assert_eq!(
            OperationError::UnknownUser("bob".to_string()).to_string(),
            "unknown user \"bob\""
        );
        assert_eq!(
            OperationError::Overflow.to_string(),
            "balance move would overflow i64 minor units"
        );
    }
}
