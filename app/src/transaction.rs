//! Canonical transaction records (schema v2).
//!
//! In v2 a transaction is a single canonical record stored once in
//! [`crate::portfolio::Portfolio::transactions`], keyed by its **fingerprint
//! id** ([`crate::fingerprint::transaction_id`]). The record's *identity* is
//! its content (date, description, amount) — the map key is derived from that
//! content, and structural validation rejects keys that do not match the
//! recomputed fingerprint.
//!
//! Two variants exist (tagged by `"type"`):
//!
//! * `"bank"` — an imported bank transaction. Per-envelope allocation amounts
//!   live here: `allocations[envelope_id] = { amount_minor, assigned_by,
//!   assigned_at }`.
//! * `"envelope_transfer"` — a balance transfer between two envelopes
//!   (Phase 2b: type + serde + validation only; the transfer *operations* that
//!   create these records are Phase 3).
//!
//! Wire format (v2), as values of the account's `transactions` map:
//!
//! ```json
//! { "type": "bank", "date": "2023-01-12", "description": "Split Vendor Co",
//!   "amount_minor": -3000, "note": null,
//!   "allocations": { "groceries": { "amount_minor": -1500, "assigned_by": null, "assigned_at": null } } }
//! ```
//!
//! KNOWN-BUG (briefing B10, deferred to Phase 3): `ToString` still returns
//! the historic placeholder `"Test"` and CSV import still coerces unparsable
//! amounts to zero. Both are pinned by regression tests and intentionally out
//! of Phase 2 scope; only the representation changed.

use crate::{fingerprint, money::Money};
use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use std::{
    cmp::Ordering,
    collections::BTreeMap,
    error,
    hash::{Hash, Hasher},
    path,
};

/// A canonical transaction record (schema v2), tagged by `"type"`.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum Transaction {
    /// An imported bank transaction with per-envelope allocations.
    #[serde(rename = "bank")]
    Bank(BankTransaction),
    /// A balance transfer between two envelopes (Phase 3 operations).
    #[serde(rename = "envelope_transfer")]
    EnvelopeTransfer(EnvelopeTransfer),
}

impl Transaction {
    /// Builds an unallocated bank transaction (freshly parsed / CSV import).
    /// Ids are attached when the record is catalogued (see
    /// [`crate::portfolio::Portfolio::assign_transaction`]).
    pub fn new(date: NaiveDate, desc: String, amount: Money) -> Self {
        Transaction::Bank(BankTransaction {
            date,
            description: desc,
            amount,
            note: None,
            allocations: BTreeMap::new(),
        })
    }

    /// The transaction date.
    pub fn date(&self) -> NaiveDate {
        match self {
            Transaction::Bank(t) => t.date,
            Transaction::EnvelopeTransfer(t) => t.date,
        }
    }

    /// The transaction description.
    pub fn description(&self) -> &str {
        match self {
            Transaction::Bank(t) => &t.description,
            Transaction::EnvelopeTransfer(t) => &t.description,
        }
    }

    /// The transaction amount (exact minor units).
    pub fn amount(&self) -> Money {
        match self {
            Transaction::Bank(t) => t.amount,
            Transaction::EnvelopeTransfer(t) => t.amount,
        }
    }

    /// Mutable access to a bank transaction's allocations map. Returns
    /// `None` for `envelope_transfer` records (which carry no allocations).
    pub(crate) fn bank_allocations_mut(
        &mut self,
    ) -> Option<&mut BTreeMap<String, EnvelopeAllocation>> {
        match self {
            Transaction::Bank(t) => Some(&mut t.allocations),
            Transaction::EnvelopeTransfer(_) => None,
        }
    }

    /// The fingerprint id this record's map key must have (bank variant) or
    /// the id of the transfer's backing record. For bank transactions this is
    /// `fingerprint::transaction_id(date, description, amount)`.
    pub fn fingerprint_id(&self) -> String {
        match self {
            Transaction::Bank(t) => fingerprint::transaction_id(t.date, &t.description, t.amount),
            Transaction::EnvelopeTransfer(t) => {
                fingerprint::transaction_id(t.date, &t.description, t.amount)
            }
        }
    }
}

/// An imported bank transaction.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BankTransaction {
    pub date: NaiveDate,
    pub description: String,
    /// Exact amount in minor units (cents). Serialized as `amount_minor`.
    #[serde(rename = "amount_minor")]
    pub amount: Money,
    /// Free-form user note. `null` when absent.
    #[serde(default)]
    pub note: Option<String>,
    /// Per-envelope allocation amounts, keyed by envelope id. The sum of the
    /// values should equal `amount`; discrepancies are reported, never
    /// silently repaired.
    #[serde(default)]
    pub allocations: BTreeMap<String, EnvelopeAllocation>,
}

/// One envelope's share of a bank transaction.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnvelopeAllocation {
    /// This envelope's share, in minor units. Serialized as `amount_minor`.
    #[serde(rename = "amount_minor")]
    pub amount: Money,
    /// User id of whoever made the assignment (see account `users`), or
    /// `null` when unknown (e.g. migrated records).
    #[serde(default)]
    pub assigned_by: Option<String>,
    /// ISO-8601 timestamp of the assignment, or `null` when unknown.
    #[serde(default)]
    pub assigned_at: Option<String>,
}

/// A balance transfer between two envelopes.
///
/// Phase 2b scope: type + serde + validation only. `performed_by` references
/// an account user id; structural validation rejects unknown user ids.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct EnvelopeTransfer {
    pub date: NaiveDate,
    pub description: String,
    /// Exact amount in minor units (cents). Serialized as `amount_minor`.
    #[serde(rename = "amount_minor")]
    pub amount: Money,
    /// Envelope id the balance moves from.
    pub from_envelope_id: String,
    /// Envelope id the balance moves to.
    pub to_envelope_id: String,
    /// User id of whoever performed the transfer.
    pub performed_by: String,
    /// ISO-8601 timestamp of the transfer.
    pub performed_at: String,
    /// Free-form user note. `null` when absent.
    #[serde(default)]
    pub note: Option<String>,
}

// Identity is content-based: two bank transactions with the same date,
// description and amount are the same transaction (their fingerprint ids are
// equal by construction). Transfers compare on content plus endpoints.

impl PartialEq for Transaction {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Transaction::Bank(a), Transaction::Bank(b)) => {
                a.date == b.date && a.description == b.description && a.amount == b.amount
            }
            (Transaction::EnvelopeTransfer(a), Transaction::EnvelopeTransfer(b)) => {
                a.date == b.date
                    && a.description == b.description
                    && a.amount == b.amount
                    && a.from_envelope_id == b.from_envelope_id
                    && a.to_envelope_id == b.to_envelope_id
            }
            _ => false,
        }
    }
}

impl Eq for Transaction {}

impl Hash for Transaction {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.date().hash(state);
        self.description().hash(state);
        self.amount().hash(state);
        if let Transaction::EnvelopeTransfer(t) = self {
            t.from_envelope_id.hash(state);
            t.to_envelope_id.hash(state);
        }
    }
}

impl PartialOrd for Transaction {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Transaction {
    fn cmp(&self, other: &Self) -> Ordering {
        // Bank transactions sort first; within a variant: date, description,
        // amount, then variant-specific tie-breakers.
        let rank = |t: &Transaction| match t {
            Transaction::Bank(_) => 0u8,
            Transaction::EnvelopeTransfer(_) => 1,
        };
        rank(self)
            .cmp(&rank(other))
            .then(self.date().cmp(&other.date()))
            .then(self.description().cmp(other.description()))
            .then(self.amount().cmp(&other.amount()))
            .then_with(|| match (self, other) {
                (Transaction::EnvelopeTransfer(a), Transaction::EnvelopeTransfer(b)) => {
                    (&a.from_envelope_id, &a.to_envelope_id)
                        .cmp(&(&b.from_envelope_id, &b.to_envelope_id))
                }
                _ => Ordering::Equal,
            })
    }
}

/// KNOWN-BUG (briefing B10): historic placeholder. Phase 3 will give
/// transactions a proper `Display`. Pinned by regression tests.
impl std::fmt::Display for Transaction {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Test")
    }
}

/// Parses a CSV file of `date(mm/dd/yyyy), description, amount` rows into
/// uncatalogued transactions (cataloguing happens on assignment).
///
/// KNOWN-BUG (briefing B10): a malformed date `unwrap()`s (panics); an
/// unparsable amount coerces to `$0.00` via [`parse_csv_amount`]. Both are
/// pinned by regression tests and deferred to Phase 3.
pub fn parse_transactions(path: &path::Path) -> Result<Vec<Transaction>, Box<dyn error::Error>> {
    let mut trans = vec![];

    let mut rdr = csv::Reader::from_path(path)?;

    // For line in csv...
    for result in rdr.records() {
        // Get the record
        let record = result?;

        // csv should be of form:
        // date(mm/dd/yyyy), description, amount
        let date = record[0].to_owned();
        let desc = record[1].to_owned();

        let amount = parse_csv_amount(&record[2]);

        trans.push(Transaction::new(
            chrono::NaiveDate::parse_from_str(&date, "%m/%d/%Y").unwrap(),
            desc,
            amount,
        ));
    }

    Ok(trans)
}

/// Parses a CSV import row's amount column into a [`Money`].
///
/// KNOWN-BUG (briefing B10, deferred to Phase 3): unparsable amounts are
/// coerced to zero with a warning log. Phase 3 will replace CSV error
/// handling entirely. (Unlike the legacy `Dollar::from(&str)`, valid inputs
/// with more than two decimals are *not* silently accepted: they hit this
/// warning path.)
pub(crate) fn parse_csv_amount(raw: &str) -> Money {
    match Money::parse(raw) {
        Ok(m) => m,
        Err(e) => {
            log::warn!(
                "CSV amount {:?} is not usable as money ({}); recording $0.00",
                raw,
                e
            );
            Money::ZERO
        }
    }
}
