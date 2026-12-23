//! Dedicated legacy (v1) file representation — Phase 2 migration input only.
//!
//! The pre-Phase-2 account file (`acc.json`) was unversioned and stored:
//!
//! * envelope amounts as floats (`{"amount": 400.0}`),
//! * transactions as pipe-delimited display strings
//!   (`"2023-01-12 | Split Vendor Co | $-30.00"`),
//! * budgets/holdings as cached float totals.
//!
//! This module models that format *exactly* so the migration path can
//! deserialize it into typed values without ever feeding legacy floats into
//! the current model. Nothing in the current (v2) model references these
//! types; they exist solely as the migration's input representation and must
//! not be used to open or save accounts.
//!
//! The legacy format is **recognized by absence of `schema_version`**. The
//! v1 file layout was:
//!
//! ```json
//! {
//!   "port": {
//!     "envelopes": [ { "name": "...", "budget": {"amount": 0.0},
//!                      "actual_amount": {"amount": 0.0},
//!                      "transactions": ["YYYY-MM-DD | desc | $-1.00"] } ],
//!     "ignored":  { ...same shape... },
//!     "budgeted": {"amount": 0.0},
//!     "holdings": {"amount": 0.0}
//!   },
//!   "name": "...", "date": "...", "path": "..."
//! }
//! ```

use crate::money::{Money, MoneyError};
use chrono::NaiveDate;
use lazy_static::lazy_static;
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::{error, fmt};

/// A legacy float amount wrapper (`{"amount": <float>}`).
///
/// Read as `f64` (never `f32`): the legacy files were written from f64
/// literals, and reading them back as f32 would introduce an avoidable
/// second rounding step before the migration converts to minor units.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct LegacyDollar {
    pub amount: f64,
}

/// A legacy transaction string container. In v1 files transactions were stored
/// verbatim as display strings inside each envelope's `transactions` array.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LegacyVope {
    pub name: String,
    pub budget: LegacyDollar,
    pub actual_amount: LegacyDollar,
    pub transactions: Vec<String>,
}

/// Legacy portfolio block (`port`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LegacyPortfolio {
    pub envelopes: Vec<LegacyVope>,
    pub ignored: LegacyVope,
    pub budgeted: LegacyDollar,
    pub holdings: LegacyDollar,
}

/// A complete legacy account file. Note there is intentionally **no**
/// `schema_version` field: legacy files are identified by its absence.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LegacyAccount {
    pub port: LegacyPortfolio,
    pub name: String,
    pub date: String,
    pub path: String,
}

/// A successfully parsed legacy transaction string, with the amount converted
/// to exact minor units (rounded half-away-from-zero beyond two decimals —
/// see [`Money::from_legacy_decimal_str`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LegacyTransaction {
    pub date: NaiveDate,
    pub desc: String,
    pub amount: Money,
}

/// Why a legacy transaction string could not be migrated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LegacyTxError {
    /// The string did not match the pipe-delimited display format.
    NotPipeFormat(String),
    /// The date part matched the shape but is not a real calendar date
    /// (e.g. `2024-02-30`).
    InvalidDate(String),
    /// The amount could not be converted (bad syntax or overflow).
    Amount(MoneyError),
}

impl fmt::Display for LegacyTxError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LegacyTxError::NotPipeFormat(s) => {
                write!(
                    f,
                    "transaction string is not in legacy pipe format: {:?}",
                    s
                )
            }
            LegacyTxError::InvalidDate(s) => {
                write!(f, "transaction date is not a valid calendar date: {:?}", s)
            }
            LegacyTxError::Amount(e) => write!(f, "transaction amount is invalid: {}", e),
        }
    }
}

impl error::Error for LegacyTxError {}

lazy_static! {
    /// The legacy transaction display grammar. Deliberately strict: the
    /// migration must not guess at malformed input.
    static ref LEGACY_TX_RE: Regex =
        Regex::new(r"^(\d{4}-\d{2}-\d{2}) \| ([^\|]+) \| \$(-?[0-9]+\.[0-9]+)$").unwrap();
}

/// Parses one legacy transaction display string.
///
/// Grammar: `YYYY-MM-DD | <description without pipes> | $<amount>`, where the
/// amount carries a decimal point and at least one decimal digit (may exceed
/// two decimals; rounding policy is documented on [`Money`]).
///
/// Returns a typed error for anything malformed — the migration records these
/// as un-migratable records; it never invents content.
pub fn parse_legacy_transaction(s: &str) -> Result<LegacyTransaction, LegacyTxError> {
    let captures = LEGACY_TX_RE
        .captures(s)
        .ok_or_else(|| LegacyTxError::NotPipeFormat(s.to_string()))?;
    let date_str = &captures[1];
    let desc = captures[2].to_string();
    let amount_str = &captures[3];

    let date = NaiveDate::parse_from_str(date_str, "%Y-%m-%d")
        .map_err(|_| LegacyTxError::InvalidDate(s.to_string()))?;
    let amount = Money::from_legacy_decimal_str(amount_str).map_err(LegacyTxError::Amount)?;

    Ok(LegacyTransaction { date, desc, amount })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_well_formed_legacy_string() {
        let t = parse_legacy_transaction("2023-01-12 | Split Vendor Co | $-30.00").unwrap();
        assert_eq!(t.date.to_string(), "2023-01-12");
        assert_eq!(t.desc, "Split Vendor Co");
        assert_eq!(t.amount.minor_units(), -3000);
    }

    #[test]
    fn rejects_malformed_strings() {
        assert!(matches!(
            parse_legacy_transaction("not a transaction"),
            Err(LegacyTxError::NotPipeFormat(_))
        ));
        assert!(matches!(
            parse_legacy_transaction("2024-02-30 | Bad Date | $-1.00"),
            Err(LegacyTxError::InvalidDate(_))
        ));
        assert!(matches!(
            parse_legacy_transaction("2024-01-01 | Bad | $abc"),
            Err(LegacyTxError::NotPipeFormat(_))
        ));
    }

    #[test]
    fn legacy_file_shape_deserializes() {
        let json = r#"{
            "port": {
                "envelopes": [
                    {"name": "E", "budget": {"amount": 100.0},
                     "actual_amount": {"amount": -5.5},
                     "transactions": ["2023-01-01 | X | $-5.50"]}
                ],
                "ignored": {"name": "Ignore", "budget": {"amount": 0.0},
                             "actual_amount": {"amount": 0.0}, "transactions": []},
                "budgeted": {"amount": 100.0},
                "holdings": {"amount": -5.5}
            },
            "name": "A", "date": "D", "path": "/tmp/a.json"
        }"#;
        let acc: LegacyAccount = serde_json::from_str(json).unwrap();
        assert_eq!(
            acc.port.envelopes[0].transactions[0],
            "2023-01-01 | X | $-5.50"
        );
        assert_eq!(acc.port.envelopes[0].budget.amount, 100.0);
    }
}
