//! Phase 3c tests — archive migration (opening balance + archive mode).
//!
//! Safety rules (enforced throughout):
//! * Sanitized fixtures and temp dirs only — never the live account file or
//!   any `*.bak`.
//! * Temp files live under `/tmp/moneyman_phase3c_*` and are removed.

use std::path::PathBuf;

use app::assign::AssignSpec;
use app::money::Money;
use app::Account;

// ---- helpers ------------------------------------------------------------

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "moneyman_phase3c_{}_{}_{}",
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

fn now_utc() -> chrono::DateTime<chrono::Utc> {
    chrono::DateTime::parse_from_rfc3339("2024-03-01T12:00:00+00:00")
        .expect("valid rfc3339")
        .with_timezone(&chrono::Utc)
}

/// Empty v2 account JSON with a caller-supplied `envelopes` map.
fn account_json(envelopes: &str) -> String {
    format!(
        r#"{{"schema_version":2,"name":"Phase 3c Test","date":"Today","users":{{}},"envelopes":{envelopes},"ignore":{{"id":"system:ignore","name":"Ignore","budget_minor":0,"actual_amount_minor":0,"transaction_ids":[],"allocations":[]}},"transactions":{{}},"pending_transaction_ids":[],"undo_stack":[]}}"#
    )
}

/// One envelope with a non-zero opening balance equal to its persisted actual
/// (so the balance identity `actual == opening + allocations` holds at rest).
fn envelope_json(id: &str, name: &str, budget_minor: i64, opening_minor: i64) -> String {
    format!(
        r#""{id}":{{"name":"{name}","budget_minor":{budget},"actual_amount_minor":{actual},"opening_balance_minor":{opening},"transaction_ids":[]}}"#,
        id = id,
        name = name,
        budget = budget_minor,
        actual = opening_minor,
        opening = opening_minor,
    )
}

fn open_account(dir: &std::path::Path, envelopes: &str) -> Account {
    let path = dir.join("acc.json");
    std::fs::write(&path, account_json(envelopes)).expect("write account");
    Account::open(path).expect("open account")
}

/// Every envelope's persisted balance must equal `opening + allocations`
/// (i.e. `validate_balances` reports a zero difference everywhere).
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

// ---- Step 1: opening balance + balance identity -------------------------

#[test]
fn opening_balance_identity_holds_through_assignment_lifecycle() {
    let dir = temp_dir("opening_identity");
    // Two envelopes, each opening == actual == $50.00, no allocations yet.
    let envelopes = format!(
        "{{{},{}}}",
        envelope_json("groceries", "Groceries", 40000, 5000),
        envelope_json("dining", "Dining", 30000, 5000),
    );
    let mut acc = open_account(&dir, &envelopes);
    assert_balance_identity(&acc, "at rest");

    // One pending transaction: -$5.00.
    let csv_path = dir.join("tx.csv");
    std::fs::write(
        &csv_path,
        "Date,Description,Amount\n03/01/2024,Coffee Shop,-5.00\n",
    )
    .expect("write csv");
    let report = acc.import_csv(&csv_path).expect("import");
    assert_eq!(report.imported, 1);
    let tx_id = acc.pending_ids()[0].clone();

    // Assign fully to Groceries.
    acc.assign_transaction_v2(
        &tx_id,
        AssignSpec::Even(vec!["groceries".to_string()]),
        None,
        None,
        now_utc(),
    )
    .expect("assign");
    assert_balance_identity(&acc, "after assign");

    // Reassign to a two-way split (Groceries + Dining).
    acc.reassign_transaction(
        &tx_id,
        AssignSpec::Even(vec!["groceries".to_string(), "dining".to_string()]),
        None,
        None,
        now_utc(),
    )
    .expect("reassign");
    assert_balance_identity(&acc, "after reassign");

    // Unassign: transaction returns to pending, allocations cleared.
    acc.unassign_transaction(&tx_id, None, now_utc())
        .expect("unassign");
    assert_balance_identity(&acc, "after unassign");

    // Undo the unassign: transaction returns to its assigned split state.
    acc.undo_last().expect("undo");
    assert_balance_identity(&acc, "after undo");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn opening_balance_zero_is_omitted_from_wire_format() {
    // A zero opening balance must not appear in the serialized envelope, so
    // preserve-style output stays byte-identical to the pre-Phase-3c shape.
    let dir = temp_dir("opening_zero_wire");
    let envelopes = format!("{{{}}}", envelope_json("groceries", "Groceries", 40000, 0));
    let acc = open_account(&dir, &envelopes);
    let json = serde_json::to_string(&acc).expect("serialize");
    assert!(
        !json.contains("opening_balance_minor"),
        "zero opening balance must be omitted: {json}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn opening_balance_nonzero_round_trips_through_save_open() {
    let dir = temp_dir("opening_roundtrip");
    let envelopes = format!("{{{},{}}}", envelope_json("groceries", "Groceries", 40000, 5000), envelope_json("zero", "Zero", 1000, 0));
    let mut acc = open_account(&dir, &envelopes);
    acc.save().expect("save");
    let reopened = Account::open(dir.join("acc.json")).expect("reopen");
    let vopes = reopened.get_portfolio().view_vopes();
    assert_eq!(
        vopes.get("groceries").expect("groceries").opening_balance_minor,
        Money::from_minor_units(5000)
    );
    assert_eq!(
        vopes.get("zero").expect("zero").opening_balance_minor,
        Money::ZERO
    );
    let _ = std::fs::remove_dir_all(&dir);
}