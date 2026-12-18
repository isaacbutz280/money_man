//! Envelope ("Vope") definitions for schema v2.
//!
//! An envelope has:
//!
//! * a **stable id** (`id`) that is independent of its display name, so
//!   renaming an envelope never breaks references,
//! * its display `name` (typos and all — the migration preserves names
//!   verbatim, e.g. `"Mortgate"`),
//! * a persisted `budget` and persisted `actual_amount` (both exact minor
//!   units; actual balances are persisted, never recomputed at startup),
//! * `transaction_ids`: references into the portfolio's canonical transaction
//!   collection (one entry per referenced transaction, in reference order),
//! * `allocations`: the per-envelope share of each referenced transaction,
//!   positionally parallel to `transaction_ids`.
//!
//! A split across N envelopes is therefore **one** canonical transaction plus
//! **N** allocations; envelope transaction records are never cloned.
//!
//! The special Ignore bucket is a `Vope` with id [`IGNORE_BUCKET_ID`] and name
//! `Ignore`. It is not an ordinary envelope: it is stored in a dedicated
//! `ignore` slot of the portfolio and is excluded from holdings/budget sums.

use crate::money::Money;
use serde::{Deserialize, Serialize};

/// The reserved internal id of the Ignore bucket. Recognized spellings in
/// legacy files (`Ignore`, `Ignored`, `ignore`) are all migrated into exactly
/// one bucket with this id and the user-facing name `Ignore`.
pub const IGNORE_BUCKET_ID: &str = "system:ignore";

/// The user-facing name of the Ignore bucket in schema v2.
pub const IGNORE_BUCKET_NAME: &str = "Ignore";

/// One envelope's share of a canonical transaction.
///
/// `transaction_id` references a record in
/// [`crate::portfolio::Portfolio::transactions`]; `amount` is the portion of
/// that record's amount assigned to this envelope. The sum of allocations
/// across all referencing envelopes should equal the canonical amount; when it
/// does not (e.g. legacy splits that did not divide evenly), the discrepancy is
/// preserved and reported, never silently repaired.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Allocation {
    /// Id of the canonical transaction this allocation belongs to.
    pub transaction_id: String,
    /// This envelope's share, in minor units. Serialized as `amount_minor`.
    #[serde(rename = "amount_minor")]
    pub amount: Money,
}

/// A budgeting envelope ("Vope").
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Vope {
    /// Stable, name-independent identifier.
    pub id: String,
    /// Display name (preserved verbatim from source data, typos included).
    pub name: String,
    /// Persisted monthly budget, exact minor units. Serialized as
    /// `budget_minor`.
    #[serde(rename = "budget_minor")]
    pub budget: Money,
    /// Persisted actual balance, exact minor units. Serialized as
    /// `actual_amount_minor`. Persisted as-is; startup never recalculates it.
    #[serde(rename = "actual_amount_minor")]
    pub actual_amount: Money,
    /// Ids of canonical transactions this envelope references, in reference
    /// order (no transaction data is stored here).
    #[serde(default)]
    pub transaction_ids: Vec<String>,
    /// Per-envelope allocations, positionally parallel to `transaction_ids`.
    #[serde(default)]
    pub allocations: Vec<Allocation>,
}

impl Vope {
    /// Builds a new empty envelope with the given stable id, name and budget.
    pub fn new(id: String, name: String, budget: Money) -> Vope {
        Vope {
            id,
            name,
            budget,
            actual_amount: Money::ZERO,
            transaction_ids: Vec::new(),
            allocations: Vec::new(),
        }
    }

    /// Sets the persisted actual balance (crate-internal; used by migration
    /// to restore legacy balances verbatim).
    pub(crate) fn with_actual(mut self, actual: Money) -> Vope {
        self.actual_amount = actual;
        self
    }

    /// Builds the special Ignore bucket: reserved id, canonical user-facing
    /// name, zero budget, empty history.
    pub fn ignore_bucket() -> Vope {
        Vope {
            id: IGNORE_BUCKET_ID.to_string(),
            name: IGNORE_BUCKET_NAME.to_string(),
            budget: Money::ZERO,
            actual_amount: Money::ZERO,
            transaction_ids: Vec::new(),
            allocations: Vec::new(),
        }
    }

    /// `true` if this envelope is the special Ignore bucket.
    pub fn is_ignore_bucket(&self) -> bool {
        self.id == IGNORE_BUCKET_ID
    }

    /// Appends a reference + allocation pair (kept positionally parallel).
    pub(crate) fn push_allocation(&mut self, transaction_id: String, amount: Money) {
        self.transaction_ids.push(transaction_id.clone());
        self.allocations.push(Allocation {
            transaction_id,
            amount,
        });
    }
}
