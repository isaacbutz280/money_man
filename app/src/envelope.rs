//! Budget envelope ("Vope") definitions for schema v2 (flat wire shape).
//!
//! An envelope is a small record in the account's `envelopes` map:
//!
//! * its display `name` (typos and all — migration preserves names verbatim,
//!   e.g. `"Mortgate"`),
//! * a persisted `budget` and `actual_amount` (exact minor units; balances are
//!   persisted, never recomputed at startup),
//! * `transaction_ids`: the ids of the canonical transactions allocated to
//!   this envelope, sorted ascending by `(date, id)`.
//!
//! The envelope's **id** is the map key in `Account.envelopes`. It is a slug
//! of the name at creation time (lowercase, non-alphanumerics → `_`, runs
//! collapsed, trimmed; collisions get `_2`, `_3`, ...). The id is stable:
//! renaming an envelope changes only `name`, never the id.
//!
//! Per-envelope allocation amounts live on the transaction side
//! (`transactions[tx_id].allocations[envelope_id]`), not here — an envelope
//! only records *which* transactions reference it.

use crate::money::Money;
use serde::{Deserialize, Serialize};
use std::fmt;

/// A budgeting envelope ("Vope").
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Envelope {
    /// Display name (preserved verbatim from source data, typos included).
    /// Editable; the envelope id (the `envelopes` map key) never changes.
    pub name: String,
    /// Persisted monthly budget, exact minor units. Serialized as
    /// `budget_minor`.
    #[serde(rename = "budget_minor")]
    pub budget: Money,
    /// Persisted actual balance, exact minor units. Serialized as
    /// `actual_amount_minor`. Persisted as-is; startup never recalculates it.
    #[serde(rename = "actual_amount_minor")]
    pub actual_amount: Money,
    /// Opening balance carried over from before the allocation era. The
    /// expected balance is `opening_balance_minor + sum of allocations`
    /// (see [`crate::validation::validate_balances`]). Zero for runtime
    /// envelopes and for the "preserve" migration; the archive migration
    /// stores the legacy actual here. Omitted from the wire format when
    /// zero, so preserve-mode output stays byte-identical.
    #[serde(default, skip_serializing_if = "Money::is_zero")]
    pub opening_balance_minor: Money,
    /// Ids of canonical transactions allocated to this envelope, sorted
    /// ascending by `(date, id)`. No transaction data is stored here.
    #[serde(default)]
    pub transaction_ids: Vec<String>,
}

impl Envelope {
    /// Builds a new empty envelope with the given name and budget. The
    /// opening balance is zero (runtime-created envelopes have no legacy
    /// carry-over).
    pub fn new(name: String, budget: Money) -> Envelope {
        Envelope {
            name,
            budget,
            actual_amount: Money::ZERO,
            opening_balance_minor: Money::ZERO,
            transaction_ids: Vec::new(),
        }
    }

    /// Sets the persisted actual balance (crate-internal; used by migration
    /// to restore legacy balances verbatim).
    pub(crate) fn with_actual(mut self, actual: Money) -> Envelope {
        self.actual_amount = actual;
        self
    }

    /// Sets the opening balance (crate-internal; used by the archive
    /// migration to store the legacy actual as the carry-over).
    pub(crate) fn with_opening_balance(mut self, opening: Money) -> Envelope {
        self.opening_balance_minor = opening;
        self
    }
}

/// Builds the slug used as an envelope id: lowercase, every run of
/// non-alphanumeric characters becomes a single `_`, leading/trailing `_`
/// are trimmed. Examples: `"Gas + Tolls"` → `"gas_tolls"`,
/// `"TV Subs + spotify"` → `"tv_subs_spotify"`.
///
/// Collision handling (`_2`, `_3`, ...) is the caller's job — see
/// [`crate::portfolio::Portfolio::add_vope`] and [`crate::migration`].
pub fn slugify_name(name: &str) -> String {
    let mut slug = String::with_capacity(name.len());
    let mut pending_underscore = false;
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() {
            if pending_underscore && !slug.is_empty() {
                slug.push('_');
            }
            pending_underscore = false;
            slug.push(ch.to_ascii_lowercase());
        } else {
            pending_underscore = true;
        }
    }
    slug
}

/// Errors reported by the Phase 6c envelope-management operations (add,
/// rename, budget, remove) and the account rename. Typed and panic-free;
/// every validation happens before any mutation, so a refused operation
/// leaves the account byte-identical. None of these operations writes an
/// undo entry — see [`crate::Account::remove_envelope`], which clears the
/// whole undo stack instead.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnvelopeError {
    /// The (trimmed) name is empty.
    EmptyName,
    /// Another envelope (or the Ignore bucket) already uses this name,
    /// case-insensitively. Carries the rejected name.
    DuplicateName(String),
    /// A budget must not be negative.
    NegativeBudget,
    /// No ordinary envelope with that id exists (the Ignore bucket is not
    /// an ordinary envelope).
    UnknownEnvelope(String),
    /// The envelope still has a non-zero balance or transactions and so
    /// cannot be deleted.
    NotEmpty,
    /// The operation targeted the Ignore bucket, which is protected.
    /// Carries the attempted action ("rename", "delete", "set the budget
    /// of") for the status bar.
    CannotModifyIgnore { action: &'static str },
    /// A name exceeded the maximum length (used by the account rename).
    NameTooLong { len: usize, max: usize },
}

impl fmt::Display for EnvelopeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyName => write!(f, "name must not be empty"),
            Self::DuplicateName(name) => {
                write!(f, "an envelope named {name:?} already exists")
            }
            Self::NegativeBudget => write!(f, "budget must not be negative"),
            Self::UnknownEnvelope(id) => write!(f, "unknown envelope {id:?}"),
            Self::NotEmpty => write!(
                f,
                "envelope is not empty: it must have a zero balance and no \
                 transactions before it can be deleted"
            ),
            Self::CannotModifyIgnore { action } => {
                write!(f, "cannot {action} the Ignore bucket")
            }
            Self::NameTooLong { len, max } => {
                write!(f, "name must be at most {max} characters (got {len})")
            }
        }
    }
}

impl std::error::Error for EnvelopeError {}

/// Returns a collision-free envelope id derived from `name`: the slug of the
/// name, with `_2`, `_3`, ... appended until `used` does not contain it. An
/// empty slug (name with no alphanumerics) falls back to `"envelope"`.
pub(crate) fn unique_slug_id(name: &str, used: &mut std::collections::HashSet<String>) -> String {
    let base = {
        let s = slugify_name(name);
        if s.is_empty() {
            "envelope".to_string()
        } else {
            s
        }
    };
    let mut candidate = base.clone();
    let mut n = 2u32;
    while used.contains(&candidate) {
        candidate = format!("{}_{}", base, n);
        n += 1;
    }
    used.insert(candidate.clone());
    candidate
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slug_basic() {
        assert_eq!(slugify_name("Groceries"), "groceries");
        assert_eq!(slugify_name("Gas + Tolls"), "gas_tolls");
        assert_eq!(slugify_name("TV Subs + spotify"), "tv_subs_spotify");
        assert_eq!(slugify_name("  Zero   Budget  "), "zero_budget");
        assert_eq!(slugify_name("Mortgate"), "mortgate");
    }

    #[test]
    fn slug_degenerate() {
        assert_eq!(slugify_name("+++"), "");
        assert_eq!(slugify_name(""), "");
    }

    #[test]
    fn unique_slug_collisions() {
        let mut used = std::collections::HashSet::new();
        assert_eq!(unique_slug_id("Groceries", &mut used), "groceries");
        assert_eq!(unique_slug_id("groceries", &mut used), "groceries_2");
        assert_eq!(unique_slug_id("Groceries!", &mut used), "groceries_3");
        assert_eq!(unique_slug_id("+++", &mut used), "envelope");
    }
}
