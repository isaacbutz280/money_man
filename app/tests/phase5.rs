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
    assert!(
        report.is_clean(),
        "account must be validation-clean: {report}"
    );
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
            tx = transfer_json(
                "2024-03-01",
                "Shift to gas",
                2000,
                "groceries",
                "gas",
                Some("alice")
            )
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
            tx = transfer_json(
                "2024-03-01",
                "Shift",
                2000,
                "groceries",
                "gas",
                Some("ghost")
            )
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
    assert_eq!(
        transaction::parse_generated_id("transfer", "adjust:1-1"),
        None
    );
    assert_eq!(
        transaction::parse_generated_id("transfer", "transfer:1"),
        None
    );
    assert_eq!(
        transaction::parse_generated_id("transfer", "transfer:1-0"),
        None
    );
    assert_eq!(
        transaction::parse_generated_id("transfer", "transfer:x-1"),
        None
    );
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
            transaction_id,
            performed_by,
            performed_at,
        } => {
            assert_eq!(from_envelope_id, "groceries");
            assert_eq!(to_envelope_id, "gas");
            assert_eq!(*amount, Money::from_minor_units(1000));
            // Placeholder entries carry no record reference or attribution.
            assert_eq!(transaction_id, &None);
            assert_eq!(performed_by, &None);
            assert_eq!(performed_at, &None);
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
// ---- Step 2: transfer and adjustment operations -------------------------

use app::operation::OperationError;
use chrono::{DateTime, TimeZone, Utc};

fn fixed_now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2024, 3, 1, 12, 0, 0).unwrap()
}

/// An envelope with an explicit opening balance, so the balance identity
/// (`persisted == opening + terms`) holds after runtime operations.
fn envelope_json_open(
    name: &str,
    budget: i64,
    actual: i64,
    opening: i64,
    tx_ids: &[&str],
) -> String {
    let ids: Vec<String> = tx_ids.iter().map(|id| format!("\"{id}\"")).collect();
    format!(
        r#"{{"name":"{name}","budget_minor":{budget},"actual_amount_minor":{actual},"opening_balance_minor":{opening},"transaction_ids":[{ids}]}}"#,
        name = name,
        budget = budget,
        actual = actual,
        opening = opening,
        ids = ids.join(",")
    )
}

fn op_envelopes() -> String {
    format!(
        r#"{{"groceries":{},"gas":{}}}"#,
        envelope_json_open("Groceries", 40000, 40000, 40000, &[]),
        envelope_json_open("Gas", 15000, 5000, 5000, &[])
    )
}

fn op_users() -> &'static str {
    r#"{"alice":{"username":"alice","display_name":"Alice"}}"#
}

#[test]
fn transfer_operation_moves_balances_indexes_and_persists() {
    let dir = temp_dir("transfer_op");
    let now = fixed_now();
    let mut acc = open_ok(&dir, &account_json(op_users(), &op_envelopes(), "{}", "[]"));
    assert_clean(&acc);

    let tx_id = acc
        .transfer_between_envelopes(
            "groceries",
            "gas",
            Money::from_minor_units(2000),
            Some("alice"),
            Some("  Rent share  ".to_string()),
            now,
        )
        .expect("transfer must succeed");
    assert!(
        tx_id.starts_with(&format!("transfer:{}-", now.timestamp())),
        "generated id: {tx_id}"
    );
    let (unix, n) =
        app::transaction::parse_generated_id("transfer", &tx_id).expect("generated id parses");
    assert_eq!(unix, now.timestamp());
    assert_eq!(n, 1);

    let tx = acc.get_transaction(&tx_id).expect("tx exists");
    match tx {
        Transaction::EnvelopeTransfer(t) => {
            assert_eq!(t.date.to_string(), "2024-03-01");
            assert_eq!(t.description, "Transfer: Groceries -> Gas");
            assert_eq!(t.amount, Money::from_minor_units(2000));
            assert_eq!(t.from_envelope_id, "groceries");
            assert_eq!(t.to_envelope_id, "gas");
            assert_eq!(t.performed_by, Some("alice".to_string()));
            assert_eq!(t.performed_at, now.to_rfc3339());
            assert_eq!(t.note, Some("Rent share".to_string()));
        }
        other => panic!("expected a transfer, got {:?}", other),
    }

    let vopes = acc.get_portfolio().view_vopes();
    assert_eq!(
        vopes["groceries"].actual_amount,
        Money::from_minor_units(38000)
    );
    assert_eq!(vopes["gas"].actual_amount, Money::from_minor_units(7000));
    assert!(vopes["groceries"].transaction_ids.contains(&tx_id));
    assert!(vopes["gas"].transaction_ids.contains(&tx_id));
    assert_clean(&acc);
    assert_balance_identity(&acc, "after transfer");

    // Persistence round-trip: reopen from disk, still clean, balances kept.
    let other = temp_dir("transfer_op_reopen");
    let dest = other.join("acc.json");
    acc.save_as(&dest).expect("save");
    let reopened = Account::open(dest).expect("reopen");
    assert_clean(&reopened);
    assert_eq!(
        reopened.get_portfolio().view_vopes()["groceries"].actual_amount,
        Money::from_minor_units(38000)
    );
    assert_eq!(
        reopened.get_portfolio().view_vopes()["gas"].actual_amount,
        Money::from_minor_units(7000)
    );
    assert!(reopened.get_transaction(&tx_id).is_some());
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&other);
}

#[test]
fn transfer_operation_anonymous_without_note() {
    let dir = temp_dir("transfer_anon");
    let now = fixed_now();
    let mut acc = open_ok(&dir, &account_json(op_users(), &op_envelopes(), "{}", "[]"));
    let tx_id = acc
        .transfer_between_envelopes(
            "groceries",
            "gas",
            Money::from_minor_units(100),
            None,
            None,
            now,
        )
        .expect("anonymous transfer must succeed");
    match acc.get_transaction(&tx_id).expect("tx exists") {
        Transaction::EnvelopeTransfer(t) => {
            assert_eq!(t.performed_by, None);
            assert_eq!(t.note, None);
            assert_eq!(t.performed_at, now.to_rfc3339());
        }
        other => panic!("expected a transfer, got {:?}", other),
    }
    assert_clean(&acc);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn transfer_operation_refusals_leave_state_untouched() {
    let dir = temp_dir("transfer_refuse");
    let now = fixed_now();
    let mut acc = open_ok(&dir, &account_json(op_users(), &op_envelopes(), "{}", "[]"));
    let amount = Money::from_minor_units(2000);

    assert_eq!(
        acc.transfer_between_envelopes("groceries", "groceries", amount, None, None, now),
        Err(OperationError::SameEnvelope)
    );
    assert_eq!(
        acc.transfer_between_envelopes(
            "groceries",
            "gas",
            Money::from_minor_units(0),
            None,
            None,
            now
        ),
        Err(OperationError::NonPositiveAmount)
    );
    assert_eq!(
        acc.transfer_between_envelopes(
            "groceries",
            "gas",
            Money::from_minor_units(-500),
            None,
            None,
            now
        ),
        Err(OperationError::NonPositiveAmount)
    );
    assert_eq!(
        acc.transfer_between_envelopes("nope", "gas", amount, None, None, now),
        Err(OperationError::UnknownEnvelope("nope".to_string()))
    );
    assert_eq!(
        acc.transfer_between_envelopes("groceries", "nope", amount, None, None, now),
        Err(OperationError::UnknownEnvelope("nope".to_string()))
    );
    // The Ignore bucket never participates.
    assert_eq!(
        acc.transfer_between_envelopes("groceries", "system:ignore", amount, None, None, now),
        Err(OperationError::UnknownEnvelope("system:ignore".to_string()))
    );
    assert_eq!(
        acc.transfer_between_envelopes("groceries", "gas", amount, Some("bob"), None, now),
        Err(OperationError::UnknownUser("bob".to_string()))
    );

    let vopes = acc.get_portfolio().view_vopes();
    assert_eq!(
        vopes["groceries"].actual_amount,
        Money::from_minor_units(40000)
    );
    assert_eq!(vopes["gas"].actual_amount, Money::from_minor_units(5000));
    assert!(vopes["groceries"].transaction_ids.is_empty());
    assert!(vopes["gas"].transaction_ids.is_empty());
    assert!(acc.get_portfolio().view_transactions().is_empty());
    assert_clean(&acc);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn transfer_operation_same_second_ids_increment() {
    let dir = temp_dir("transfer_ids");
    let now = fixed_now();
    let mut acc = open_ok(&dir, &account_json(op_users(), &op_envelopes(), "{}", "[]"));
    let first = acc
        .transfer_between_envelopes(
            "groceries",
            "gas",
            Money::from_minor_units(2000),
            None,
            None,
            now,
        )
        .expect("first transfer");
    let second = acc
        .transfer_between_envelopes(
            "gas",
            "groceries",
            Money::from_minor_units(1000),
            None,
            None,
            now,
        )
        .expect("second transfer");
    assert_ne!(first, second);
    assert!(first.ends_with("-1"), "first id: {first}");
    assert!(second.ends_with("-2"), "second id: {second}");

    let vopes = acc.get_portfolio().view_vopes();
    assert_eq!(
        vopes["groceries"].actual_amount,
        Money::from_minor_units(39000)
    );
    assert_eq!(vopes["gas"].actual_amount, Money::from_minor_units(6000));
    assert_clean(&acc);
    assert_balance_identity(&acc, "two same-second transfers");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn transfer_operation_may_push_balance_negative() {
    let dir = temp_dir("transfer_negative");
    let now = fixed_now();
    let envelopes = format!(
        r#"{{"groceries":{},"gas":{}}}"#,
        envelope_json_open("Groceries", 40000, 500, 500, &[]),
        envelope_json_open("Gas", 15000, 0, 0, &[])
    );
    let mut acc = open_ok(&dir, &account_json(op_users(), &envelopes, "{}", "[]"));
    acc.transfer_between_envelopes(
        "groceries",
        "gas",
        Money::from_minor_units(2000),
        None,
        None,
        now,
    )
    .expect("transfer must succeed without a sufficiency rule");
    let vopes = acc.get_portfolio().view_vopes();
    assert_eq!(
        vopes["groceries"].actual_amount,
        Money::from_minor_units(-1500)
    );
    assert_eq!(vopes["gas"].actual_amount, Money::from_minor_units(2000));
    assert_clean(&acc);
    assert_balance_identity(&acc, "negative balance after transfer");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn adjustment_operation_signed_deltas_and_persists() {
    let dir = temp_dir("adjust_op");
    let now = fixed_now();
    let mut acc = open_ok(&dir, &account_json(op_users(), &op_envelopes(), "{}", "[]"));

    let first = acc
        .adjust_envelope_balance(
            "groceries",
            Money::from_minor_units(-2500),
            Some("alice"),
            Some("  Fix  ".to_string()),
            now,
        )
        .expect("negative adjustment must succeed");
    let second = acc
        .adjust_envelope_balance("groceries", Money::from_minor_units(1000), None, None, now)
        .expect("positive adjustment must succeed");
    assert!(first.starts_with(&format!("adjust:{}-", now.timestamp())));
    assert!(first.ends_with("-1"), "first id: {first}");
    assert!(second.ends_with("-2"), "second id: {second}");

    let tx = acc.get_transaction(&first).expect("tx exists");
    match tx {
        Transaction::BalanceAdjustment(a) => {
            assert_eq!(a.date.to_string(), "2024-03-01");
            assert_eq!(a.description, "Balance adjustment: Groceries");
            assert_eq!(a.amount, Money::from_minor_units(-2500));
            assert_eq!(a.envelope_id, "groceries");
            assert_eq!(a.performed_by, Some("alice".to_string()));
            assert_eq!(a.performed_at, now.to_rfc3339());
            assert_eq!(a.note, Some("Fix".to_string()));
        }
        other => panic!("expected an adjustment, got {:?}", other),
    }

    let vopes = acc.get_portfolio().view_vopes();
    assert_eq!(
        vopes["groceries"].actual_amount,
        Money::from_minor_units(38500)
    );
    assert_eq!(vopes["gas"].actual_amount, Money::from_minor_units(5000));
    assert!(vopes["groceries"].transaction_ids.contains(&first));
    assert!(vopes["groceries"].transaction_ids.contains(&second));
    assert_clean(&acc);
    assert_balance_identity(&acc, "after adjustments");

    // Adjustments may also push the balance negative.
    acc.adjust_envelope_balance(
        "groceries",
        Money::from_minor_units(-100000),
        None,
        None,
        now,
    )
    .expect("deep negative adjustment");
    assert_eq!(
        acc.get_portfolio().view_vopes()["groceries"].actual_amount,
        Money::from_minor_units(-61500)
    );
    assert_clean(&acc);
    assert_balance_identity(&acc, "negative balance after adjustment");

    let other = temp_dir("adjust_op_reopen");
    let dest = other.join("acc.json");
    acc.save_as(&dest).expect("save");
    let reopened = Account::open(dest).expect("reopen");
    assert_clean(&reopened);
    assert_eq!(
        reopened.get_portfolio().view_vopes()["groceries"].actual_amount,
        Money::from_minor_units(-61500)
    );
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&other);
}

#[test]
fn adjustment_operation_refusals_leave_state_untouched() {
    let dir = temp_dir("adjust_refuse");
    let now = fixed_now();
    let mut acc = open_ok(&dir, &account_json(op_users(), &op_envelopes(), "{}", "[]"));

    assert_eq!(
        acc.adjust_envelope_balance("groceries", Money::from_minor_units(0), None, None, now),
        Err(OperationError::ZeroDelta)
    );
    assert_eq!(
        acc.adjust_envelope_balance("nope", Money::from_minor_units(500), None, None, now),
        Err(OperationError::UnknownEnvelope("nope".to_string()))
    );
    assert_eq!(
        acc.adjust_envelope_balance(
            "groceries",
            Money::from_minor_units(500),
            Some("bob"),
            None,
            now
        ),
        Err(OperationError::UnknownUser("bob".to_string()))
    );
    assert_eq!(
        acc.adjust_envelope_balance(
            "system:ignore",
            Money::from_minor_units(500),
            None,
            None,
            now
        ),
        Err(OperationError::UnknownEnvelope("system:ignore".to_string()))
    );

    let vopes = acc.get_portfolio().view_vopes();
    assert_eq!(
        vopes["groceries"].actual_amount,
        Money::from_minor_units(40000)
    );
    assert!(acc.get_portfolio().view_transactions().is_empty());
    assert_clean(&acc);
    let _ = std::fs::remove_dir_all(&dir);
}

// ---- Step 3: undo for transfers and adjustments --------------------------

#[test]
fn undo_transfer_reverts_balances_indexes_and_record() {
    let dir = temp_dir("undo_transfer");
    let now = fixed_now();
    let mut acc = open_ok(&dir, &account_json(op_users(), &op_envelopes(), "{}", "[]"));
    let tx_id = acc
        .transfer_between_envelopes(
            "groceries",
            "gas",
            Money::from_minor_units(2000),
            Some("alice"),
            None,
            now,
        )
        .expect("transfer must succeed");
    assert_eq!(acc.get_portfolio().view_undo_stack().len(), 1);

    let outcome = acc.undo_last().expect("undo must succeed");
    assert_eq!(outcome.transaction_id, tx_id);
    // A transfer undo removes the record entirely: no lifecycle state.
    assert_eq!(outcome.restored_state, None);

    let vopes = acc.get_portfolio().view_vopes();
    assert_eq!(
        vopes["groceries"].actual_amount,
        Money::from_minor_units(40000)
    );
    assert_eq!(vopes["gas"].actual_amount, Money::from_minor_units(5000));
    assert!(vopes["groceries"].transaction_ids.is_empty());
    assert!(vopes["gas"].transaction_ids.is_empty());
    assert!(acc.get_transaction(&tx_id).is_none());
    assert!(acc.get_portfolio().view_undo_stack().is_empty());
    assert_clean(&acc);
    assert_balance_identity(&acc, "after transfer undo");

    // The popped stack persists across save/reopen.
    let other = temp_dir("undo_transfer_reopen");
    let dest = other.join("acc.json");
    acc.save_as(&dest).expect("save");
    let reopened = Account::open(dest).expect("reopen");
    assert_clean(&reopened);
    assert!(reopened.get_portfolio().view_undo_stack().is_empty());
    assert_eq!(
        reopened.get_portfolio().view_vopes()["groceries"].actual_amount,
        Money::from_minor_units(40000)
    );
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&other);
}

#[test]
fn undo_adjustment_reverts_signed_deltas() {
    let dir = temp_dir("undo_adjustment");
    let now = fixed_now();
    let mut acc = open_ok(&dir, &account_json(op_users(), &op_envelopes(), "{}", "[]"));

    let pos = acc
        .adjust_envelope_balance(
            "groceries",
            Money::from_minor_units(5000),
            Some("alice"),
            None,
            now,
        )
        .expect("positive adjustment");
    assert_eq!(
        acc.get_portfolio().view_vopes()["groceries"].actual_amount,
        Money::from_minor_units(45000)
    );
    let outcome = acc.undo_last().expect("undo positive");
    assert_eq!(outcome.transaction_id, pos);
    assert_eq!(outcome.restored_state, None);
    assert_eq!(
        acc.get_portfolio().view_vopes()["groceries"].actual_amount,
        Money::from_minor_units(40000)
    );
    assert!(acc.get_transaction(&pos).is_none());

    let neg = acc
        .adjust_envelope_balance("gas", Money::from_minor_units(-2000), None, None, now)
        .expect("negative adjustment");
    assert_eq!(
        acc.get_portfolio().view_vopes()["gas"].actual_amount,
        Money::from_minor_units(3000)
    );
    acc.undo_last().expect("undo negative");
    assert_eq!(
        acc.get_portfolio().view_vopes()["gas"].actual_amount,
        Money::from_minor_units(5000)
    );
    assert!(acc.get_transaction(&neg).is_none());
    assert!(acc.get_portfolio().view_undo_stack().is_empty());
    assert_clean(&acc);
    assert_balance_identity(&acc, "after adjustment undos");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn undo_stack_is_lifo_across_kinds() {
    let dir = temp_dir("undo_lifo");
    let now = fixed_now();
    let mut acc = open_ok(&dir, &account_json(op_users(), &op_envelopes(), "{}", "[]"));
    let tx_id = acc
        .transfer_between_envelopes(
            "groceries",
            "gas",
            Money::from_minor_units(2000),
            None,
            None,
            now,
        )
        .expect("transfer");
    let adj_id = acc
        .adjust_envelope_balance("gas", Money::from_minor_units(-1000), None, None, now)
        .expect("adjustment");
    // groceries 38000; gas 5000 + 2000 - 1000 = 6000.
    assert_eq!(acc.get_portfolio().view_undo_stack().len(), 2);

    // Top of the stack is the adjustment; undoing it reverts only that.
    let outcome = acc.undo_last().expect("undo adjustment");
    assert_eq!(outcome.transaction_id, adj_id);
    assert_eq!(
        acc.get_portfolio().view_vopes()["gas"].actual_amount,
        Money::from_minor_units(7000)
    );
    assert!(acc.get_transaction(&tx_id).is_some());

    let outcome = acc.undo_last().expect("undo transfer");
    assert_eq!(outcome.transaction_id, tx_id);
    assert_eq!(
        acc.get_portfolio().view_vopes()["groceries"].actual_amount,
        Money::from_minor_units(40000)
    );
    assert_eq!(
        acc.get_portfolio().view_vopes()["gas"].actual_amount,
        Money::from_minor_units(5000)
    );
    assert!(acc.get_portfolio().view_undo_stack().is_empty());
    assert_clean(&acc);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn undo_placeholder_transfer_entry_is_unsupported() {
    let dir = temp_dir("undo_placeholder_unsupported");
    let json = account_json(
        "{}",
        &op_envelopes(),
        "{}",
        r#"[{"kind":"transfer","from_envelope_id":"groceries","to_envelope_id":"gas","amount_minor":1000}]"#,
    );
    let mut acc = open_ok(&dir, &json);
    assert_clean(&acc);
    let err = acc
        .undo_last()
        .expect_err("placeholder entry must not be undone");
    assert_eq!(err, app::undo::UndoError::UnsupportedEntry);
    // Nothing changed.
    let vopes = acc.get_portfolio().view_vopes();
    assert_eq!(
        vopes["groceries"].actual_amount,
        Money::from_minor_units(40000)
    );
    assert_eq!(vopes["gas"].actual_amount, Money::from_minor_units(5000));
    assert_eq!(acc.get_portfolio().view_undo_stack().len(), 1);
    assert_clean(&acc);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn undo_transfer_entry_pointing_at_adjustment_record_is_unsupported() {
    let dir = temp_dir("undo_wrong_kind");
    let adj_id = "adjust:1700000000-1";
    let json = account_json(
        "{}",
        &format!(
            r#"{{"groceries":{},"gas":{{"name":"Gas","budget_minor":15000,"actual_amount_minor":5000,"opening_balance_minor":5000,"transaction_ids":[]}}}}"#,
            envelope_json_open("Groceries", 40000, 4500, 4000, &[adj_id])
        ),
        &format!(
            r#"{{"{adj_id}":{}}}"#,
            adjustment_json("2024-03-01", "Correction", 500, "groceries", None)
        ),
        &format!(
            r#"[{{"kind":"transfer","transaction_id":"{adj_id}","from_envelope_id":"groceries","to_envelope_id":"gas","amount_minor":1000}}]"#
        ),
    );
    let mut acc = open_ok(&dir, &json);
    assert_clean(&acc);
    let err = acc
        .undo_last()
        .expect_err("transfer entry on an adjustment record must fail");
    assert_eq!(err, app::undo::UndoError::UnsupportedEntry);
    assert_eq!(
        acc.get_portfolio().view_vopes()["groceries"].actual_amount,
        Money::from_minor_units(4500)
    );
    assert_eq!(acc.get_portfolio().view_undo_stack().len(), 1);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn undo_transfer_stale_when_record_differs_from_entry() {
    let dir = temp_dir("undo_stale_transfer");
    let tx_id = "transfer:1700000000-1";
    // The record moves 2000; the undo entry claims 3000.
    let json = account_json(
        "{}",
        &format!(
            r#"{{"groceries":{},"gas":{{"name":"Gas","budget_minor":15000,"actual_amount_minor":7000,"opening_balance_minor":5000,"transaction_ids":["{tx_id}"]}}}}"#,
            envelope_json_open("Groceries", 40000, 38000, 40000, &[tx_id])
        ),
        &format!(
            r#"{{"{tx_id}":{}}}"#,
            transfer_json("2024-03-01", "Shift", 2000, "groceries", "gas", None)
        ),
        &format!(
            r#"[{{"kind":"transfer","transaction_id":"{tx_id}","from_envelope_id":"groceries","to_envelope_id":"gas","amount_minor":3000}}]"#
        ),
    );
    let mut acc = open_ok(&dir, &json);
    assert_clean(&acc);
    let err = acc.undo_last().expect_err("stale transfer entry must fail");
    assert_eq!(err, app::undo::UndoError::StaleUndo);
    assert_eq!(
        acc.get_portfolio().view_vopes()["groceries"].actual_amount,
        Money::from_minor_units(38000)
    );
    assert_eq!(acc.get_portfolio().view_undo_stack().len(), 1);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn undo_adjustment_stale_when_record_differs_from_entry() {
    let dir = temp_dir("undo_stale_adjustment");
    let adj_id = "adjust:1700000000-1";
    // The record applies +500; the undo entry claims +700.
    let json = account_json(
        "{}",
        &format!(
            r#"{{"groceries":{},"gas":{{"name":"Gas","budget_minor":15000,"actual_amount_minor":5000,"opening_balance_minor":5000,"transaction_ids":[]}}}}"#,
            envelope_json_open("Groceries", 40000, 4500, 4000, &[adj_id])
        ),
        &format!(
            r#"{{"{adj_id}":{}}}"#,
            adjustment_json("2024-03-01", "Correction", 500, "groceries", None)
        ),
        &format!(
            r#"[{{"kind":"adjustment","transaction_id":"{adj_id}","envelope_id":"groceries","amount_minor":700}}]"#
        ),
    );
    let mut acc = open_ok(&dir, &json);
    assert_clean(&acc);
    let err = acc
        .undo_last()
        .expect_err("stale adjustment entry must fail");
    assert_eq!(err, app::undo::UndoError::StaleUndo);
    assert_eq!(
        acc.get_portfolio().view_vopes()["groceries"].actual_amount,
        Money::from_minor_units(4500)
    );
    assert_eq!(acc.get_portfolio().view_undo_stack().len(), 1);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn undo_stack_capped_at_fifty_entries() {
    let dir = temp_dir("undo_cap");
    let now = fixed_now();
    let mut acc = open_ok(&dir, &account_json(op_users(), &op_envelopes(), "{}", "[]"));
    let mut last = String::new();
    for _ in 0..51 {
        last = acc
            .transfer_between_envelopes(
                "groceries",
                "gas",
                Money::from_minor_units(2000),
                None,
                None,
                now,
            )
            .expect("transfer");
    }
    assert_eq!(acc.get_portfolio().view_undo_stack().len(), 50);
    // groceries 40000 - 51*2000 = -62000; gas 5000 + 51*2000 = 107000.
    assert_eq!(
        acc.get_portfolio().view_vopes()["groceries"].actual_amount,
        Money::from_minor_units(-62000)
    );
    assert_eq!(
        acc.get_portfolio().view_vopes()["gas"].actual_amount,
        Money::from_minor_units(107000)
    );
    let outcome = acc.undo_last().expect("undo top");
    assert_eq!(outcome.transaction_id, last);
    assert_eq!(acc.get_portfolio().view_undo_stack().len(), 49);
    assert_eq!(
        acc.get_portfolio().view_vopes()["groceries"].actual_amount,
        Money::from_minor_units(-60000)
    );
    assert_eq!(
        acc.get_portfolio().view_vopes()["gas"].actual_amount,
        Money::from_minor_units(105000)
    );
    assert_clean(&acc);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn peek_undo_summarizes_phase5_entries() {
    let dir = temp_dir("peek_phase5");
    let now = fixed_now();
    let mut acc = open_ok(&dir, &account_json(op_users(), &op_envelopes(), "{}", "[]"));
    acc.transfer_between_envelopes(
        "groceries",
        "gas",
        Money::from_minor_units(2000),
        None,
        None,
        now,
    )
    .expect("transfer");
    // Phase 6a step 0: transfers and adjustments are summarized too, with
    // no lifecycle state (those records are removed on undo).
    let peek = acc.peek_undo().expect("peek after transfer");
    assert_eq!(peek.kind, app::undo::UndoKind::Transfer);
    assert_eq!(peek.state_before, None);
    assert_eq!(peek.state_after, None);
    acc.adjust_envelope_balance("gas", Money::from_minor_units(500), None, None, now)
        .expect("adjustment");
    let peek = acc.peek_undo().expect("peek after adjustment");
    assert_eq!(peek.kind, app::undo::UndoKind::Adjustment);
    assert_eq!(peek.state_before, None);
    assert_eq!(peek.state_after, None);
    let _ = std::fs::remove_dir_all(&dir);
}

// ---- Step 4: envelope history query ---------------------------------------

use app::history::{HistoryError, HistoryKind};

#[test]
fn envelope_history_rows_reconcile_with_persisted_balance() {
    let dir = temp_dir("history_reconcile");
    let bank_date = chrono::NaiveDate::from_ymd_opt(2024, 2, 1).expect("date");
    let bank_amount = Money::from_minor_units(-1500);
    let bank_id = app::fingerprint::transaction_id(bank_date, "Store run", bank_amount);
    let tx_id = "transfer:1700000000-1"; // 2024-03-01, groceries -> gas, 2000
    let adj_id = "adjust:1700000001-1"; // 2024-03-02, groceries +500
                                        // groceries: opening 40000 - 1500 - 2000 + 500 = 37000.
                                        // gas: opening 5000 + 2000 = 7000.
    let bank_json = r#"{"type":"bank","date":"2024-02-01","description":"Store run","amount_minor":-1500,"note":null,"allocations":{"groceries":{"amount_minor":-1500,"assigned_by":null,"assigned_at":null}}}"#;
    let json = account_json(
        "{}",
        &format!(
            r#"{{"groceries":{},"gas":{}}}"#,
            envelope_json_open("Groceries", 40000, 37000, 40000, &[&bank_id, tx_id, adj_id]),
            envelope_json_open("Gas", 15000, 7000, 5000, &[tx_id])
        ),
        &format!(
            r#"{{"{bank_id}":{bank},"{tx_id}":{tx},"{adj_id}":{adj}}}"#,
            bank_id = bank_id,
            bank = bank_json,
            tx_id = tx_id,
            tx = transfer_json("2024-03-01", "Shift", 2000, "groceries", "gas", None),
            adj_id = adj_id,
            adj = adjustment_json("2024-03-02", "Correction", 500, "groceries", None)
        ),
        "[]",
    );
    let acc = open_ok(&dir, &json);
    assert_clean(&acc);
    assert_balance_identity(&acc, "history fixture");

    let port = acc.get_portfolio();
    let rows = port
        .envelope_history("groceries")
        .expect("groceries history");
    assert_eq!(rows.len(), 3);
    // (date, id) order: bank, transfer, adjustment.
    assert_eq!(rows[0].transaction_id, bank_id);
    assert_eq!(rows[0].kind, HistoryKind::Bank);
    assert_eq!(rows[0].date.to_string(), "2024-02-01");
    assert_eq!(rows[0].description, "Store run");
    assert_eq!(rows[0].amount, Money::from_minor_units(-1500));
    assert_eq!(rows[0].balance_after, Money::from_minor_units(38500));
    assert_eq!(rows[1].transaction_id, tx_id);
    assert_eq!(rows[1].kind, HistoryKind::Transfer);
    // Outflow from the queried envelope is negative.
    assert_eq!(rows[1].amount, Money::from_minor_units(-2000));
    assert_eq!(rows[1].balance_after, Money::from_minor_units(36500));
    assert_eq!(rows[2].transaction_id, adj_id);
    assert_eq!(rows[2].kind, HistoryKind::Adjustment);
    assert_eq!(rows[2].amount, Money::from_minor_units(500));
    assert_eq!(rows[2].balance_after, Money::from_minor_units(37000));
    // The last row reconciles with the persisted balance.
    assert_eq!(
        rows.last().expect("rows").balance_after,
        port.view_vopes()["groceries"].actual_amount
    );

    // The receiving side sees the transfer as an inflow.
    let gas_rows = port.envelope_history("gas").expect("gas history");
    assert_eq!(gas_rows.len(), 1);
    assert_eq!(gas_rows[0].transaction_id, tx_id);
    assert_eq!(gas_rows[0].kind, HistoryKind::Transfer);
    assert_eq!(gas_rows[0].amount, Money::from_minor_units(2000));
    assert_eq!(gas_rows[0].balance_after, Money::from_minor_units(7000));
    assert_eq!(
        gas_rows.last().expect("rows").balance_after,
        port.view_vopes()["gas"].actual_amount
    );

    // Unknown envelope; the Ignore bucket is not an envelope.
    let err = port
        .envelope_history("nope")
        .expect_err("unknown envelope must fail");
    assert_eq!(err, HistoryError::UnknownEnvelope("nope".to_string()));
    let err = port
        .envelope_history("system:ignore")
        .expect_err("ignore bucket is not an envelope");
    assert!(matches!(err, HistoryError::UnknownEnvelope(_)));

    // Kind display strings.
    assert_eq!(HistoryKind::Bank.to_string(), "bank");
    assert_eq!(HistoryKind::Transfer.to_string(), "transfer");
    assert_eq!(HistoryKind::Adjustment.to_string(), "adjustment");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn envelope_history_reflects_runtime_operations() {
    let dir = temp_dir("history_runtime");
    let now = fixed_now();
    let later = chrono::Utc.with_ymd_and_hms(2024, 3, 2, 12, 0, 0).unwrap();
    let mut acc = open_ok(&dir, &account_json(op_users(), &op_envelopes(), "{}", "[]"));
    let tx_id = acc
        .transfer_between_envelopes(
            "groceries",
            "gas",
            Money::from_minor_units(2000),
            Some("alice"),
            None,
            now,
        )
        .expect("transfer");
    let adj_id = acc
        .adjust_envelope_balance("gas", Money::from_minor_units(-1000), None, None, later)
        .expect("adjustment");
    assert_clean(&acc);

    let port = acc.get_portfolio();
    let rows = port.envelope_history("gas").expect("gas history");
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].transaction_id, tx_id);
    assert_eq!(rows[0].kind, HistoryKind::Transfer);
    assert_eq!(rows[0].description, "Transfer: Groceries -> Gas");
    assert_eq!(rows[0].amount, Money::from_minor_units(2000));
    assert_eq!(rows[0].balance_after, Money::from_minor_units(7000));
    assert_eq!(rows[1].transaction_id, adj_id);
    assert_eq!(rows[1].kind, HistoryKind::Adjustment);
    assert_eq!(rows[1].description, "Balance adjustment: Gas");
    assert_eq!(rows[1].amount, Money::from_minor_units(-1000));
    assert_eq!(rows[1].balance_after, Money::from_minor_units(6000));
    assert_eq!(
        rows.last().expect("rows").balance_after,
        port.view_vopes()["gas"].actual_amount
    );

    let groc_rows = port
        .envelope_history("groceries")
        .expect("groceries history");
    assert_eq!(groc_rows.len(), 1);
    assert_eq!(groc_rows[0].amount, Money::from_minor_units(-2000));
    assert_eq!(
        groc_rows.last().expect("rows").balance_after,
        port.view_vopes()["groceries"].actual_amount
    );
    let _ = std::fs::remove_dir_all(&dir);
}

// ---- Step 5: stress ---------------------------------------------------------

/// Assert both envelopes' persisted balances equal the expected minor units.
fn assert_balances(acc: &Account, groc: i64, gas: i64, context: &str) {
    let vopes = acc.get_portfolio().view_vopes();
    assert_eq!(
        vopes["groceries"].actual_amount,
        Money::from_minor_units(groc),
        "groceries ({context})"
    );
    assert_eq!(
        vopes["gas"].actual_amount,
        Money::from_minor_units(gas),
        "gas ({context})"
    );
}

#[test]
fn stress_operations_and_undos_maintain_invariants() {
    let dir = temp_dir("stress");
    let mut acc = open_ok(&dir, &account_json(op_users(), &op_envelopes(), "{}", "[]"));

    // Deterministic LCG (no rand dependency).
    let mut seed: u64 = 0x2545_F491_4F6C_DD1D;
    let mut rnd = move || {
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        seed >> 33
    };

    let base = fixed_now();
    // Local expectations in minor units, and a local mirror of the undo
    // stack: (transaction_id, groceries_delta, gas_delta), LIFO.
    let mut groc: i64 = 40000;
    let mut gas: i64 = 5000;
    let mut stack: Vec<(String, i64, i64)> = Vec::new();
    let mut undos = 0usize;
    let mut evicted = 0usize;

    for _ in 0..80 {
        // One operation per round: forward transfer, backward transfer, or
        // adjustment; kind, sign, envelope, actor and timestamp from the LCG.
        let kind = (rnd() % 3) as u32;
        let magnitude = 1 + (rnd() % 5000) as i64;
        let amount = Money::from_minor_units(magnitude);
        let performed_by = if rnd() % 2 == 0 { Some("alice") } else { None };
        let now = base + chrono::TimeDelta::seconds((rnd() % 86400) as i64);
        let (tx_id, dg, dag) = match kind {
            0 => {
                let id = acc
                    .transfer_between_envelopes("groceries", "gas", amount, performed_by, None, now)
                    .expect("transfer forward");
                (id, -magnitude, magnitude)
            }
            1 => {
                let id = acc
                    .transfer_between_envelopes("gas", "groceries", amount, performed_by, None, now)
                    .expect("transfer backward");
                (id, magnitude, -magnitude)
            }
            _ => {
                let negative = rnd() % 2 == 0;
                let delta = if negative {
                    magnitude.checked_neg().expect("neg")
                } else {
                    magnitude
                };
                let env = if rnd() % 2 == 0 { "groceries" } else { "gas" };
                let id = acc
                    .adjust_envelope_balance(
                        env,
                        Money::from_minor_units(delta),
                        performed_by,
                        None,
                        now,
                    )
                    .expect("adjustment");
                if env == "groceries" {
                    (id, delta, 0)
                } else {
                    (id, 0, delta)
                }
            }
        };
        groc = groc.checked_add(dg).expect("counter");
        gas = gas.checked_add(dag).expect("counter");
        stack.push((tx_id, dg, dag));
        // Mirror the production 50-entry cap: the oldest entry is evicted.
        // Evicted operations stay applied; only their undoability is lost.
        while stack.len() > 50 {
            stack.remove(0);
            evicted += 1;
        }
        assert_balances(&acc, groc, gas, "after operation");
        assert_clean(&acc);

        // Occasionally undo the most recent operation (LIFO).
        if rnd() % 4 == 0 && !stack.is_empty() {
            let (tx_id, dg, dag) = stack.pop().expect("local stack");
            let outcome = acc.undo_last().expect("undo");
            assert_eq!(outcome.transaction_id, tx_id);
            assert_eq!(outcome.restored_state, None);
            groc = groc.checked_sub(dg).expect("counter");
            gas = gas.checked_sub(dag).expect("counter");
            undos += 1;
            assert_balances(&acc, groc, gas, "after undo");
            assert_clean(&acc);
        }
    }
    assert_eq!(
        stack.len(),
        80 - undos - evicted,
        "mirror stays in sync with the production stack"
    );

    // Undo everything still undoable. Balances equal the locally tracked
    // effects (evicted operations stay applied); only their records remain.
    while let Some((tx_id, dg, dag)) = stack.pop() {
        let outcome = acc.undo_last().expect("undo");
        assert_eq!(outcome.transaction_id, tx_id);
        groc = groc.checked_sub(dg).expect("counter");
        gas = gas.checked_sub(dag).expect("counter");
        undos += 1;
    }
    assert_balances(&acc, groc, gas, "final");
    assert_eq!(
        acc.get_portfolio().view_transactions().len(),
        evicted,
        "only evicted operations' records remain"
    );
    assert!(acc.get_portfolio().view_undo_stack().is_empty());
    assert_clean(&acc);
    assert_balance_identity(&acc, "after full unwind");
    assert!(
        undos >= 5,
        "the stress run actually exercised undo: {undos}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
