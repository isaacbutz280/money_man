//! Ignore-bucket ("Vope") definitions for schema v2.
//!
//! Ordinary envelopes live in [`crate::envelope::Envelope`] (the flat
//! `envelopes` map). The `Vope` type below is the **special Ignore bucket**:
//! it keeps the Phase 2 shape — a stable reserved `id`, `name`, persisted
//! `budget`/`actual_amount`, `transaction_ids` (reference order) and
//! `allocations` (positionally parallel to `transaction_ids`) — because the
//! Ignore bucket is not part of the envelopes map and never migrates to the
//! transaction-side allocation model.
//!
//! The Ignore bucket has id [`IGNORE_BUCKET_ID`] and name `Ignore`. It is not
//! an ordinary envelope: it is stored in a dedicated `ignore` slot of the
//! portfolio and is excluded from holdings/budget sums.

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

/// The special Ignore bucket (Phase 2 shape; see module docs).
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
    /// Builds a new empty bucket with the given stable id, name and budget.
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
