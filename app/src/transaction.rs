//! Canonical transaction records (schema v2).
//!
//! In v2 a transaction is a single canonical record stored once in
//! [`crate::portfolio::Portfolio::transactions`]; envelopes reference records
//! by id and hold per-envelope allocations. The record's *identity* is its
//! content (date, description, amount) — the `id` field is a stable label used
//! for envelope references, not part of equality.
//!
//! Wire format (v2):
//!
//! ```json
//! { "date": "2023-01-12", "desc": "Split Vendor Co", "amount_minor": -3000, "id": "legacy:v1:ab12..." }
//! ```
//!
//! KNOWN-BUG (briefing B10, deferred to Phase 3): `ToString` still returns
//! the historic placeholder `"Test"` and CSV import still coerces unparsable
//! amounts to zero. Both are pinned by regression tests and intentionally out
//! of Phase 2 scope; only the money representation changed.

use crate::money::Money;
use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use std::{
    cmp::Ordering,
    error,
    hash::{Hash, Hasher},
    path,
};

/// A canonical transaction record (schema v2).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Transaction {
    pub date: NaiveDate,
    pub desc: String,
    /// Exact amount in minor units (cents). Serialized as `amount_minor`.
    #[serde(rename = "amount_minor")]
    pub amount: Money,
    /// Stable id used by envelope references. Empty for records that have not
    /// been catalogued yet (freshly parsed, not yet assigned). Structural
    /// validation rejects empty ids inside a persisted account.
    pub id: String,
}

impl Transaction {
    /// Builds a record with an empty id. Ids are attached when the record is
    /// catalogued (see [`crate::portfolio::Portfolio::assign_transaction`] and
    /// [`crate::migration`]).
    pub fn new(date: NaiveDate, desc: String, amount: Money) -> Self {
        Transaction {
            date,
            desc,
            amount,
            id: String::new(),
        }
    }

    /// Builds an already-catalogued record with the given stable id.
    pub fn cataloged(id: String, date: NaiveDate, desc: String, amount: Money) -> Self {
        Transaction {
            date,
            desc,
            amount,
            id,
        }
    }
}

// Identity is content-based: two records with the same date, description and
// amount are the same transaction even if their ids differ. This is what makes
// duplicate merging and re-assignment safe.

impl PartialEq for Transaction {
    fn eq(&self, other: &Self) -> bool {
        self.date == other.date && self.desc == other.desc && self.amount == other.amount
    }
}

impl Eq for Transaction {}

impl Hash for Transaction {
    // Content hash (the Phase 1 `Hash` impl that ignored the amount is gone;
    // content identity makes that bug impossible by construction).
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.date.hash(state);
        self.desc.hash(state);
        self.amount.hash(state);
    }
}

impl PartialOrd for Transaction {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Transaction {
    fn cmp(&self, other: &Self) -> Ordering {
        self.date
            .cmp(&other.date)
            .then(self.desc.cmp(&other.desc))
            .then(self.amount.cmp(&other.amount))
    }
}

/// KNOWN-BUG (briefing B10): historic placeholder; the real display form is
/// [`Display`]... which is intentionally also the placeholder. Phase 3 will
/// give transactions a proper `Display`. Pinned by regression tests.
impl std::fmt::Display for Transaction {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Test")
    }
}

/// Parses a CSV file of `date(mm/dd/yyyy), description, amount` rows into
/// uncatalogued transactions (empty ids; cataloguing happens on assignment).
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
