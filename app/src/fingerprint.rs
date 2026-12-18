//! Transaction fingerprinting (Phase 2b).
//!
//! Transaction identity is a content fingerprint, not a sequential or
//! time-based id. The same fingerprint function is used for migrated legacy
//! rows and (later) CSV-imported rows, so a purchase is the same
//! transaction no matter which path brought it in.
//!
//! Id format: `bank:v1:<sha256 hex, lowercase>`.
//! Hashed payload: `v1|<YYYY-MM-DD>|<description>|<amount_minor>` where
//! `<description>` is trimmed and has runs of whitespace collapsed to a
//! single space. Case is preserved (a description difference is a different
//! transaction).

use chrono::NaiveDate;
use sha2::{Digest, Sha256};

use crate::money::Money;

/// Prefix for all fingerprint transaction ids.
pub const ID_PREFIX: &str = "bank:v1";

/// Trim and collapse runs of whitespace to a single space. Case preserved.
pub fn normalize_description(description: &str) -> String {
    description.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Deterministic content-fingerprint id for a transaction.
///
/// Identical (date, description, amount) rows are the same transaction by
/// design; this function is the single source of that identity.
pub fn transaction_id(date: NaiveDate, description: &str, amount: Money) -> String {
    let desc = normalize_description(description);
    let payload = format!(
        "v1|{}|{}|{}",
        date.format("%Y-%m-%d"),
        desc,
        amount.minor_units()
    );
    let digest = Sha256::digest(payload.as_bytes());
    let hex: String = digest.iter().map(|b| format!("{:02x}", b)).collect();
    format!("{}:{}", ID_PREFIX, hex)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(y: i32, m: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, day).unwrap()
    }

    fn money(minor: i64) -> Money {
        Money::from_minor_units(minor)
    }

    #[test]
    fn normalize_collapses_whitespace_runs_and_trims() {
        assert_eq!(normalize_description("  Local   Market  "), "Local Market");
        assert_eq!(normalize_description("Local\t\tMarket\n"), "Local Market");
        assert_eq!(normalize_description("no-change"), "no-change");
        assert_eq!(normalize_description(""), "");
        assert_eq!(normalize_description("   "), "");
        // Case is preserved, not folded.
        assert_eq!(normalize_description("FIXTURE   Store"), "FIXTURE Store");
    }

    #[test]
    fn same_inputs_give_same_id() {
        let a = transaction_id(d(2024, 1, 18), "Local Market", money(-2890));
        let b = transaction_id(d(2024, 1, 18), "Local Market", money(-2890));
        assert_eq!(a, b);
        // Whitespace normalization makes formatting variants identical.
        let c = transaction_id(d(2024, 1, 18), "  Local   Market ", money(-2890));
        assert_eq!(a, c);
    }

    #[test]
    fn different_amount_date_description_give_different_ids() {
        let base = transaction_id(d(2024, 1, 18), "Local Market", money(-2890));
        let other_amount = transaction_id(d(2024, 1, 18), "Local Market", money(-2891));
        let other_date = transaction_id(d(2024, 1, 19), "Local Market", money(-2890));
        let other_desc = transaction_id(d(2024, 1, 18), "Local Markets", money(-2890));
        assert_ne!(base, other_amount);
        assert_ne!(base, other_date);
        assert_ne!(base, other_desc);
    }

    #[test]
    fn case_differences_give_different_ids() {
        let upper = transaction_id(d(2024, 1, 18), "Local Market", money(-2890));
        let lower = transaction_id(d(2024, 1, 18), "local market", money(-2890));
        assert_ne!(upper, lower);
    }

    #[test]
    fn known_answer_matches_sha256_of_payload() {
        // `printf '%s' 'v1|2024-01-18|Local Market|-2890' | sha256sum`
        let id = transaction_id(d(2024, 1, 18), "Local Market", money(-2890));
        assert_eq!(
            id,
            "bank:v1:0b23c078066962192535143fab45491442b67d55db0a73408fb0f8da6ec3984e"
        );
    }

    #[test]
    fn id_format_is_prefix_lower_hex() {
        let id = transaction_id(d(2024, 6, 1), "X", money(0));
        assert!(id.starts_with("bank:v1:"));
        let hex = &id["bank:v1:".len()..];
        assert_eq!(hex.len(), 64);
        assert!(hex
            .chars()
            .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c)));
    }
}
