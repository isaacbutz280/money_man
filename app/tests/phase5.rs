//! Phase 5 tests. Step 1: the `balance_adjustment` transaction variant,
//! generated-id schemes for runtime records (`transfer:<unix>-<n>` /
//! `adjust:<unix>-<n>`), structural validation of transfers and adjustments,
//! and the balance identity including transfer/adjustment terms.

use app::money::Money;
use app::portfolio::UndoEntry;
use app::transaction::{self, Transaction};
use app::{Account, AccountError};
use std::path::{Path, PathBuf};

// ---- helpers (copied/adapted from app/tests/phase4.rs) -----------------

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "money_man_phase5_{}_{}_{}",
        tag,
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

/// v2 account JSON with caller-supplied `users`, `envelopes` and
/// `transactions` (default `{}`), `pending_transaction_ids` and
/// `undo_stack` (default `[]`).
fn account_json(users: &str, envelopes: &str, transactions: &str, undo_stack: &str) -> String {
    format!(
        r#"{{"schema_version":2,"name":"Test Account","date":"Today","users":{users},"envelopes":{envelopes},"ignore":{{"id":"system:ignore","name":"Ignore","budget_minor":0,"actual_amount_minor":0,"transaction_ids":[],"allocations":[]}},"transactions":{transactions},"pending_transaction_ids":[],"undo_stack":{undo_stack}}}"#
    )
}

fn write_and_open(dir: &Path, json: &str) -> Result<Account, AccountError> {
    let path = dir.join("acc.json");
    std::fs::write(&path, json).expect("write account");
    Account::open(path)
}

fn open_ok(dir: &Path, json: &str) -> Account {
    write_and_open(dir, json).expect("account must open")
}

/// Opens the account expecting structural validation to reject it, and
/// returns the issue strings.
fn open_expect_invalid(dir: &Path, json: &str) -> Vec<String> {
    match write_and_open(dir, json) {
        Err(AccountError::InvalidAccount { issues, .. }) => issues,
        Ok(_) => panic!("expected InvalidAccount, got Ok(account)"),
        Err(other) => panic!("expected InvalidAccount, got {:?}", other),
    }
}

fn envelope_json(name: &str, budget: i64, actual: i64, tx_ids: &[&str]) -> String {
    let ids: Vec<String> = tx_ids.iter().map(|id| format!("\"{id}\"")).collect();
    format!(
        r#"{{"name":"{name}","budget_minor":{budget},"actual_amount_minor":{actual},"transaction_ids":[{ids}]}}"#,
        name = name,
        budget = budget,
        actual = actual,
        ids = ids.join(",")
    )
}

/// An `envelope_transfer` record in wire form. `performed_by` of `None`
/// serializes as JSON `null` (anonymous), `Some(user)` as a string.
fn transfer_json(
    date: &str,
    desc: &str,
    amount_minor: i64,
    from: &str,
    to: &str,
    performed_by: Option<&str>,
) -> String {
    let by = match performed_by {
        None => "null".to_string(),
        Some(u) => format!("\"{u}\""),
    };
    format!(
        r#"{{"type":"envelope_transfer","date":"{date}","description":"{desc}","amount_minor":{amount},"from_envelope_id":"{from}","to_envelope_id":"{to}","performed_by":{by},"performed_at":"2024-03-01T12:00:00+00:00","note":null}}"#,
        date = date,
        desc = desc,
        amount = amount_minor,
        from = from,
        to = to,
        by = by
    )
}

/// A `balance_adjustment` record in wire form. `performed_by` of `None`
/// serializes as JSON `null` (anonymous), `Some(user)` as a string.
fn adjustment_json(
    date: &str,
    desc: &str,
    amount_minor: i64,
    envelope: &str,
    performed_by: Option<&str>,
) -> String {
    let by = match performed_by {
        None => "null".to_string(),
        Some(u) => format!("\"{u}\""),
    };
    format!(
        r#"{{"type":"balance_adjustment","date":"{date}","description":"{desc}","amount_minor":{amount},"envelope_id":"{envelope}","performed_by":{by},"performed_at":"2024-03-01T12:00:00+00:00","note":null}}"#,
        date = date,
        desc = desc,
        amount = amount_minor,
        envelope = envelope,
        by = by
    )
}

const TWO_ENVELOPES: &str = r#"{"groceries":{"name":"Groceries","budget_minor":40000,"actual_amount_minor":0,"transaction_ids":[]},"gas":{"name":"Gas","budget_minor":15000,"actual_amount_minor":0,"transaction_ids":[]}}"#;

fn assert_clean(acc: &Account) {
    let report = app::validation::validate_account(acc);
    assert!(report.is_clean(), "account must be validation-clean: {report}");
}

fn assert_balance_identity(acc: &Account, context: &str) {
    for diag in app::validation::validate_balances(acc) {
        assert_eq!(
            diag.difference,
            Money::ZERO,
            "balance identity broken for {} ({context}): persisted {} != recomputed {}",
            diag.vope_id,
            diag.persisted,
            diag.recomputed
        );
    }
}

// ---- Step 1: balance_adjustment variant --------------------------------

#[test]
fn balance_adjustment_round_trips_and_validates_clean() {
    let dir = temp_dir("adjust_roundtrip");
    let tx_id = "adjust:1700000000-1";
    let json = account_json(
        "{}",
        &format!(
            r#"{{"groceries":{},"gas":{{"name":"Gas","budget_minor":15000,"actual_amount_minor":0,"transaction_ids":[]}}}}"#,
            envelope_json("Groceries", 40000, 5000, &[tx_id])
        ),
        &format!(
            r#"{{"{tx_id}":{tx}}}"#,
            tx = adjustment_json("2024-03-01", "Correction", 5000, "groceries", None)
        ),
        "[]",
    );
    let acc = open_ok(&dir, &json);
    assert_clean(&acc);

    let tx = acc.get_transaction(tx_id).expect("tx exists");
    match tx {
        Transaction::BalanceAdjustment(a) => {
            assert_eq!(a.date.to_string(), "2024-03-01");
            assert_eq!(a.description, "Correction");
            assert_eq!(a.amount, Money::from_minor_units(5000));
            assert_eq!(a.envelope_id, "groceries");
            assert_eq!(a.performed_by, None);
            assert_eq!(a.performed_at, "2024-03-01T12:00:00+00:00");
            assert_eq!(a.note, None);
        }
        other => panic!("expected a balance adjustment, got {:?}", other),
    }
    assert_eq!(
        tx.generated_id_prefix(),
        Some("adjust"),
        "adjustments are keyed by generated ids"
    );
    assert_eq!(
        transaction::parse_generated_id("adjust", tx_id),
        Some((1700000000, 1))
    );
    // The adjustment term counts toward the envelope's expected balance.
    assert_balance_identity(&acc, "adjustment round trip");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn balance_adjustment_negative_delta_round_trips() {
    let dir = temp_dir("adjust_negative");
    let tx_id = "adjust:1700000000-2";
    let json = account_json(
        "{}",
        &format!(
            r#"{{"groceries":{},"gas":{{"name":"Gas","budget_minor":15000,"actual_amount_minor":0,"transaction_ids":[]}}}}"#,
            envelope_json("Groceries", 40000, -3000, &[tx_id])
        ),
        &format!(
            r#"{{"{tx_id}":{tx}}}"#,
            tx = adjustment_json("2024-03-02", "Fee correction", -3000, "groceries", None)
        ),
        "[]",
    );
    let acc = open_ok(&dir, &json);
    assert_clean(&acc);
    assert_balance_identity(&acc, "negative adjustment");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn zero_adjustment_is_rejected() {
    let dir = temp_dir("adjust_zero");
    let tx_id = "adjust:1700000000-3";
    let json = account_json(
        "{}",
        &format!(
            r#"{{"groceries":{},"gas":{{"name":"Gas","budget_minor":15000,"actual_amount_minor":0,"transaction_ids":[]}}}}"#,
            envelope_json("Groceries", 40000, 0, &[tx_id])
        ),
        &format!(
            r#"{{"{tx_id}":{tx}}}"#,
            tx = adjustment_json("2024-03-01", "Nothing", 0, "groceries", None)
        ),
        "[]",
    );
    let issues = open_expect_invalid(&dir, &json);
    assert!(
        issues.iter().any(|s| s.contains("zero_delta")),
        "issues: {:?}",
        issues
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn adjustment_unknown_envelope_is_rejected() {
    let dir = temp_dir("adjust_unknown_env");
    let tx_id = "adjust:1700000000-4";
    let json = account_json(
        "{}",
        TWO_ENVELOPES,
        &format!(
            r#"{{"{tx_id}":{tx}}}"#,
            tx = adjustment_json("2024-03-01", "Ghost", 500, "nonexistent", None)
        ),
        "[]",
    );
    let issues = open_expect_invalid(&dir, &json);
    assert!(
        issues
            .iter()
            .any(|s| s.contains("unknown_envelope") && s.contains("nonexistent")),
        "issues: {:?}",
        issues
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn adjustment_missing_index_reference_is_rejected() {
    let dir = temp_dir("adjust_missing_index");
    let tx_id = "adjust:1700000000-5";
    // The adjustment exists but no envelope indexes it.
    let json = account_json(
        "{}",
        TWO_ENVELOPES,
        &format!(
            r#"{{"{tx_id}":{tx}}}"#,
            tx = adjustment_json("2024-03-01", "Orphan", 500, "groceries", None)
        ),
        "[]",
    );
    let issues = open_expect_invalid(&dir, &json);
    assert!(
        issues
            .iter()
            .any(|s| s.contains("missing_index_reference") && s.contains("Orphan")),
        "issues: {:?}",
        issues
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn adjustment_under_malformed_id_is_rejected() {
    let dir = temp_dir("adjust_bad_id");
    // A fingerprint-style key is not a well-formed adjustment id.
    let tx_id = "a1b2c3d4e5f60718293a4b5c6d7e8f90a1b2c3d4e5f60718293a4b5c6d7e8f90";
    let json = account_json(
        "{}",
        &format!(
            r#"{{"groceries":{},"gas":{{"name":"Gas","budget_minor":15000,"actual_amount_minor":0,"transaction_ids":[]}}}}"#,
            envelope_json("Groceries", 40000, 500, &[tx_id])
        ),
        &format!(
            r#"{{"{tx_id}":{tx}}}"#,
            tx = adjustment_json("2024-03-01", "BadKey", 500, "groceries", None)
        ),
        "[]",
    );
    let issues = open_expect_invalid(&dir, &json);
    assert!(
        issues
            .iter()
            .any(|s| s.contains("transaction_id_malformed") && s.contains(tx_id)),
        "issues: {:?}",
        issues
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn envelope_indexing_unrelated_adjustment_is_rejected() {
    let dir = temp_dir("adjust_wrong_index");
    let tx_id = "adjust:1700000000-6";
    // The adjustment targets groceries, but the gas envelope indexes it.
    let json = account_json(
        "{}",
        &format!(
            r#"{{"groceries":{},"gas":{{"name":"Gas","budget_minor":15000,"actual_amount_minor":0,"transaction_ids":["{tx_id}"]}}}}"#,
            envelope_json("Groceries", 40000, 500, &[tx_id])
        ),
        &format!(
            r#"{{"{tx_id}":{tx}}}"#,
            tx = adjustment_json("2024-03-01", "Target", 500, "groceries", None)
        ),
        "[]",
    );
    let issues = open_expect_invalid(&dir, &json);
    assert!(
        issues
            .iter()
            .any(|s| s.contains("index_reference_mismatch") && s.contains("Gas")),
        "issues: {:?}",
        issues
    );
    let _ = std::fs::remove_dir_all(&dir);
}

// ---- Step 1: transfer structural validation ---------------------------

#[test]
fn transfer_with_null_performed_by_is_clean() {
    let dir = temp_dir("transfer_null_user");
    let tx_id = "transfer:1700000000-1";
    let json = account_json(
        "{}",
        &format!(
            r#"{{"groceries":{},"gas":{{"name":"Gas","budget_minor":15000,"actual_amount_minor":2000,"transaction_ids":["{tx_id}"]}}}}"#,
            envelope_json("Groceries", 40000, -2000, &[tx_id])
        ),
        &format!(
            r#"{{"{tx_id}":{tx}}}"#,
            tx = transfer_json("2024-03-01", "Shift to gas", 2000, "groceries", "gas", None)
        ),
        "[]",
    );
    let acc = open_ok(&dir, &json);
    assert_clean(&acc);
    match acc.get_transaction(tx_id).expect("tx exists") {
        Transaction::EnvelopeTransfer(t) => {
            assert_eq!(t.performed_by, None, "anonymous transfer stays null");
            assert_eq!(t.from_envelope_id, "groceries");
            assert_eq!(t.to_envelope_id, "gas");
        }
        other => panic!("expected a transfer, got {:?}", other),
    }
    // Transfer terms count toward both endpoints' expected balances.
    assert_balance_identity(&acc, "transfer terms");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn transfer_string_performed_by_deserializes_as_some() {
    let dir = temp_dir("transfer_user");
    let tx_id = "transfer:1700000000-2";
    let users = r#"{"alice":{"username":"alice","display_name":"Alice"}}"#;
    let json = account_json(
        users,
        &format!(
            r#"{{"groceries":{},"gas":{{"name":"Gas","budget_minor":15000,"actual_amount_minor":2000,"transaction_ids":["{tx_id}"]}}}}"#,
            envelope_json("Groceries", 40000, -2000, &[tx_id])
        ),
        &format!(
            r#"{{"{tx_id}":{tx}}}"#,
            tx = transfer_json("2024-03-01", "Shift to gas", 2000, "groceries", "gas", Some("alice"))
        ),
        "[]",
    );
    let acc = open_ok(&dir, &json);
    assert_clean(&acc);
    match acc.get_transaction(tx_id).expect("tx exists") {
        Transaction::EnvelopeTransfer(t) => {
            assert_eq!(t.performed_by.as_deref(), Some("alice"));
        }
        other => panic!("expected a transfer, got {:?}", other),
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn transfer_unknown_user_is_rejected() {
    let dir = temp_dir("transfer_unknown_user");
    let tx_id = "transfer:1700000000-3";
    let json = account_json(
        "{}",
        &format!(
            r#"{{"groceries":{},"gas":{{"name":"Gas","budget_minor":15000,"actual_amount_minor":2000,"transaction_ids":["{tx_id}"]}}}}"#,
            envelope_json("Groceries", 40000, -2000, &[tx_id])
        ),
        &format!(
            r#"{{"{tx_id}":{tx}}}"#,
            tx = transfer_json("2024-03-01", "Shift", 2000, "groceries", "gas", Some("ghost"))
        ),
        "[]",
    );
    let issues = open_expect_invalid(&dir, &json);
    assert!(
        issues
            .iter()
            .any(|s| s.contains("unknown_user") && s.contains("ghost")),
        "issues: {:?}",
        issues
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn zero_transfer_amount_is_rejected() {
    let dir = temp_dir("transfer_zero");
    let tx_id = "transfer:1700000000-4";
    let json = account_json(
        "{}",
        &format!(
            r#"{{"groceries":{},"gas":{{"name":"Gas","budget_minor":15000,"actual_amount_minor":0,"transaction_ids":["{tx_id}"]}}}}"#,
            envelope_json("Groceries", 40000, 0, &[tx_id])
        ),
        &format!(
            r#"{{"{tx_id}":{tx}}}"#,
            tx = transfer_json("2024-03-01", "Nothing", 0, "groceries", "gas", None)
        ),
        "[]",
    );
    let issues = open_expect_invalid(&dir, &json);
    assert!(
        issues
            .iter()
            .any(|s| s.contains("nonpositive_transfer_amount")),
        "issues: {:?}",
        issues
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn negative_transfer_amount_is_rejected() {
    let dir = temp_dir("transfer_negative");
    let tx_id = "transfer:1700000000-5";
    let json = account_json(
        "{}",
        &format!(
            r#"{{"groceries":{},"gas":{{"name":"Gas","budget_minor":15000,"actual_amount_minor":0,"transaction_ids":["{tx_id}"]}}}}"#,
            envelope_json("Groceries", 40000, 0, &[tx_id])
        ),
        &format!(
            r#"{{"{tx_id}":{tx}}}"#,
            tx = transfer_json("2024-03-01", "Backwards", -500, "groceries", "gas", None)
        ),
        "[]",
    );
    let issues = open_expect_invalid(&dir, &json);
    assert!(
        issues
            .iter()
            .any(|s| s.contains("nonpositive_transfer_amount")),
        "issues: {:?}",
        issues
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn same_envelope_transfer_is_rejected() {
    let dir = temp_dir("transfer_same_env");
    let tx_id = "transfer:1700000000-6";
    let json = account_json(
        "{}",
        &format!(
            r#"{{"groceries":{},"gas":{{"name":"Gas","budget_minor":15000,"actual_amount_minor":0,"transaction_ids":[]}}}}"#,
            envelope_json("Groceries", 40000, 0, &[tx_id])
        ),
        &format!(
            r#"{{"{tx_id}":{tx}}}"#,
            tx = transfer_json("2024-03-01", "Self", 500, "groceries", "groceries", None)
        ),
        "[]",
    );
    let issues = open_expect_invalid(&dir, &json);
    assert!(
        issues.iter().any(|s| s.contains("same_envelope")),
        "issues: {:?}",
        issues
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn transfer_unknown_envelope_is_rejected() {
    let dir = temp_dir("transfer_unknown_env");
    let tx_id = "transfer:1700000000-7";
    let json = account_json(
        "{}",
        &format!(
            r#"{{"groceries":{},"gas":{{"name":"Gas","budget_minor":15000,"actual_amount_minor":0,"transaction_ids":["{tx_id}"]}}}}"#,
            envelope_json("Groceries", 40000, 0, &[tx_id])
        ),
        &format!(
            r#"{{"{tx_id}":{tx}}}"#,
            tx = transfer_json("2024-03-01", "Ghost", 500, "groceries", "nonexistent", None)
        ),
        "[]",
    );
    let issues = open_expect_invalid(&dir, &json);
    assert!(
        issues
            .iter()
            .any(|s| s.contains("unknown_envelope") && s.contains("nonexistent")),
        "issues: {:?}",
        issues
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn transfer_missing_index_reference_is_rejected() {
    let dir = temp_dir("transfer_missing_index");
    let tx_id = "transfer:1700000000-8";
    // Both envelopes exist but neither indexes the transfer.
    let json = account_json(
        "{}",
        TWO_ENVELOPES,
        &format!(
            r#"{{"{tx_id}":{tx}}}"#,
            tx = transfer_json("2024-03-01", "Orphan", 500, "groceries", "gas", None)
        ),
        "[]",
    );
    let issues = open_expect_invalid(&dir, &json);
    let missing: Vec<&String> = issues
        .iter()
        .filter(|s| s.contains("missing_index_reference") && s.contains("Orphan"))
        .collect();
    assert_eq!(
        missing.len(),
        2,
        "both endpoints must report a missing index reference, issues: {:?}",
        issues
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn envelope_indexing_unrelated_transfer_is_rejected() {
    let dir = temp_dir("transfer_wrong_index");
    let tx_id = "transfer:1700000000-9";
    // The transfer moves groceries -> gas, but a third envelope indexes it.
    let json = account_json(
        "{}",
        &format!(
            r#"{{"groceries":{},"gas":{{"name":"Gas","budget_minor":15000,"actual_amount_minor":2000,"transaction_ids":["{tx_id}"]}},"savings":{{"name":"Savings","budget_minor":20000,"actual_amount_minor":0,"transaction_ids":["{tx_id}"]}}}}"#,
            envelope_json("Groceries", 40000, -2000, &[tx_id])
        ),
        &format!(
            r#"{{"{tx_id}":{tx}}}"#,
            tx = transfer_json("2024-03-01", "Shift", 2000, "groceries", "gas", None)
        ),
        "[]",
    );
    let issues = open_expect_invalid(&dir, &json);
    assert!(
        issues
            .iter()
            .any(|s| s.contains("index_reference_mismatch") && s.contains("Savings")),
        "issues: {:?}",
        issues
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn transfer_under_fingerprint_key_is_rejected() {
    let dir = temp_dir("transfer_bad_id");
    // A bank-fingerprint-style key is not a well-formed transfer id.
    let tx_id = "f1e2d3c4b5a60718293a4b5c6d7e8f90a1b2c3d4e5f60718293a4b5c6d7e8f90";
    let json = account_json(
        "{}",
        &format!(
            r#"{{"groceries":{},"gas":{{"name":"Gas","budget_minor":15000,"actual_amount_minor":2000,"transaction_ids":["{tx_id}"]}}}}"#,
            envelope_json("Groceries", 40000, -2000, &[tx_id])
        ),
        &format!(
            r#"{{"{tx_id}":{tx}}}"#,
            tx = transfer_json("2024-03-01", "BadKey", 2000, "groceries", "gas", None)
        ),
        "[]",
    );
    let issues = open_expect_invalid(&dir, &json);
    assert!(
        issues
            .iter()
            .any(|s| s.contains("transaction_id_malformed") && s.contains(tx_id)),
        "issues: {:?}",
        issues
    );
    let _ = std::fs::remove_dir_all(&dir);
}

// ---- Step 1: generated-id parsing --------------------------------------

#[test]
fn parse_generated_id_scheme() {
    assert_eq!(
        transaction::parse_generated_id("transfer", "transfer:1700000000-3"),
        Some((1700000000, 3))
    );
    assert_eq!(
        transaction::parse_generated_id("adjust", "adjust:1-1"),
        Some((1, 1))
    );
    // Wrong prefix, missing part, zero/negative n, non-numeric parts,
    // and bank fingerprints all fail to parse.
    assert_eq!(transaction::parse_generated_id("transfer", "adjust:1-1"), None);
    assert_eq!(transaction::parse_generated_id("transfer", "transfer:1"), None);
    assert_eq!(transaction::parse_generated_id("transfer", "transfer:1-0"), None);
    assert_eq!(transaction::parse_generated_id("transfer", "transfer:x-1"), None);
    assert_eq!(
        transaction::parse_generated_id("transfer", "f1e2d3c4b5a60718293a4b5c6d7e8f90"),
        None
    );
    let bank = Transaction::Bank(app::transaction::BankTransaction {
        date: "2024-03-01".parse().expect("date"),
        description: "x".into(),
        amount: Money::ZERO,
        note: None,
        allocations: Default::default(),
    });
    assert_eq!(bank.generated_id_prefix(), None);
}

// ---- Step 1: undo transfer placeholder compatibility -------------------

#[test]
fn undo_transfer_placeholder_deserializes_and_validates() {
    let dir = temp_dir("undo_placeholder");
    let json = account_json(
        "{}",
        TWO_ENVELOPES,
        "{}",
        r#"[{"kind":"transfer","from_envelope_id":"groceries","to_envelope_id":"gas","amount_minor":1000}]"#,
    );
    let acc = open_ok(&dir, &json);
    assert_clean(&acc);
    match acc.get_portfolio().view_undo_stack().last().expect("entry") {
        UndoEntry::Transfer {
            from_envelope_id,
            to_envelope_id,
            amount,
        } => {
            assert_eq!(from_envelope_id, "groceries");
            assert_eq!(to_envelope_id, "gas");
            assert_eq!(*amount, Money::from_minor_units(1000));
        }
        other => panic!("expected the transfer placeholder, got {:?}", other),
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn undo_transfer_placeholder_same_envelope_is_rejected() {
    let dir = temp_dir("undo_placeholder_same");
    let json = account_json(
        "{}",
        TWO_ENVELOPES,
        "{}",
        r#"[{"kind":"transfer","from_envelope_id":"groceries","to_envelope_id":"groceries","amount_minor":1000}]"#,
    );
    let issues = open_expect_invalid(&dir, &json);
    assert!(
        issues.iter().any(|s| s.contains("same_envelope")),
        "issues: {:?}",
        issues
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn undo_transfer_placeholder_zero_amount_is_rejected() {
    let dir = temp_dir("undo_placeholder_zero");
    let json = account_json(
        "{}",
        TWO_ENVELOPES,
        "{}",
        r#"[{"kind":"transfer","from_envelope_id":"groceries","to_envelope_id":"gas","amount_minor":0}]"#,
    );
    let issues = open_expect_invalid(&dir, &json);
    assert!(
        issues
            .iter()
            .any(|s| s.contains("nonpositive_transfer_amount")),
        "issues: {:?}",
        issues
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn undo_transfer_placeholder_unknown_envelope_is_rejected() {
    let dir = temp_dir("undo_placeholder_unknown");
    let json = account_json(
        "{}",
        TWO_ENVELOPES,
        "{}",
        r#"[{"kind":"transfer","from_envelope_id":"groceries","to_envelope_id":"ghost","amount_minor":1000}]"#,
    );
    let issues = open_expect_invalid(&dir, &json);
    assert!(
        issues.iter().any(|s| s.contains("undo_unknown_envelope")),
        "issues: {:?}",
        issues
    );
    let _ = std::fs::remove_dir_all(&dir);
}

// ---- Step 1: balance identity with both term kinds ---------------------

#[test]
fn balance_identity_includes_transfer_and_adjustment_terms() {
    let dir = temp_dir("identity_terms");
    let tx_id = "transfer:1700000000-10";
    let adj_id = "adjust:1700000001-1";
    // groceries: -2000 (transfer out) + 500 (adjustment) => persisted -1500.
    // gas: +2000 (transfer in) => persisted 2000.
    let json = account_json(
        "{}",
        &format!(
            r#"{{"groceries":{},"gas":{{"name":"Gas","budget_minor":15000,"actual_amount_minor":2000,"transaction_ids":["{tx_id}"]}}}}"#,
            envelope_json("Groceries", 40000, -1500, &[tx_id, adj_id])
        ),
        &format!(
            r#"{{"{tx_id}":{tx},"{adj_id}":{adj}}}"#,
            tx = transfer_json("2024-03-01", "Shift", 2000, "groceries", "gas", None),
            adj = adjustment_json("2024-03-02", "Correction", 500, "groceries", None)
        ),

        "[]",
    );
    let acc = open_ok(&dir, &json);
    assert_clean(&acc);
    assert_balance_identity(&acc, "transfer + adjustment terms");
    let _ = std::fs::remove_dir_all(&dir);
}