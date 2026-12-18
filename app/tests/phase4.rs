//! Phase 4 tests. Step 1: undo entries record enough state to undo
//! assignments (states, notes), old Phase 3 entries still deserialize, and
//! validation catches inconsistent undo entries.

use app::assign::AssignSpec;
use app::money::Money;
use app::portfolio::{TxState, UndoEntry};
use app::transaction::Transaction;
use app::Account;
use std::path::{Path, PathBuf};

// ---- helpers (copied/adapted from app/tests/phase3.rs) -----------------

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "money_man_phase4_{}_{}_{}",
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

/// v2 account JSON with a caller-supplied `undo_stack` (default `[]`).
fn v2_account_json_with_undo(
    envelopes: &str,
    transactions: &str,
    pending: &str,
    undo_stack: &str,
) -> String {
    format!(
        r#"{{"schema_version":2,"name":"Test Account","date":"Today","users":{{}},"envelopes":{envelopes},"ignore":{{"id":"system:ignore","name":"Ignore","budget_minor":0,"actual_amount_minor":0,"transaction_ids":[],"allocations":[]}},"transactions":{transactions},"pending_transaction_ids":{pending},"undo_stack":{undo_stack}}}"#
    )
}

fn open_empty_account(dir: &Path) -> Account {
    let path = dir.join("acc.json");
    std::fs::write(
        &path,
        v2_account_json_with_undo("{}", "{}", "[]", "[]"),
    )
    .expect("write account");
    Account::open(path).expect("open empty account")
}

fn assert_clean(acc: &Account) {
    let report = app::validation::validate_account(acc);
    assert!(report.is_clean(), "account must be validation-clean: {report}");
}

fn account_with_envelopes(dir: &Path, envelopes: &[(&str, i64)]) -> Account {
    let mut acc = open_empty_account(dir);
    for (name, budget) in envelopes {
        acc.get_portfolio_mut()
            .add_vope(name, Money::from_minor_units(*budget))
            .expect("add envelope");
    }
    acc
}

fn import_lines(acc: &mut Account, dir: &Path, name: &str, lines: &[&str]) -> Vec<String> {
    let mut csv = String::from("Date,Description,Amount\n");
    for line in lines {
        csv.push_str(line);
        csv.push('\n');
    }
    let path = dir.join(name);
    std::fs::write(&path, csv).expect("write csv");
    acc.import_csv(&path).expect("import");
    acc.pending_ids().to_vec()
}

fn bank_allocs(
    acc: &Account,
    id: &str,
) -> std::collections::BTreeMap<String, app::transaction::EnvelopeAllocation> {
    match acc.get_transaction(id).expect("tx exists") {
        Transaction::Bank(b) => b.allocations.clone(),
        _ => panic!("expected a bank transaction"),
    }
}

fn bank_note(acc: &Account, id: &str) -> Option<String> {
    match acc.get_transaction(id).expect("tx exists") {
        Transaction::Bank(b) => b.note.clone(),
        _ => panic!("expected a bank transaction"),
    }
}

fn snapshot(acc: &Account) -> String {
    serde_json::to_string(acc).expect("serialize account")
}

fn now_utc() -> chrono::DateTime<chrono::Utc> {
    chrono::DateTime::parse_from_rfc3339("2024-03-01T12:00:00+00:00")
        .expect("valid rfc3339")
        .with_timezone(&chrono::Utc)
}

fn bank_tx_json(date: &str, desc: &str, amount_minor: i64, allocations: &str) -> String {
    format!(
        r#"{{"type":"bank","date":"{date}","description":"{desc}","amount_minor":{amount},"note":null,"allocations":{allocations}}}"#,
        date = date,
        desc = desc,
        amount = amount_minor,
        allocations = allocations
    )
}

/// The single entry on the stack as an `Assignment` (panics otherwise).
fn last_assignment(acc: &Account) -> (
    String,
    Option<TxState>,
    Option<TxState>,
    std::collections::BTreeMap<String, Money>,
    std::collections::BTreeMap<String, Money>,
    Option<String>,
    Option<String>,
) {
    match acc.get_portfolio().view_undo_stack().last().expect("entry") {
        UndoEntry::Assignment {
            transaction_id,
            before_state,
            after_state,
            before_allocations,
            after_allocations,
            before_note,
            after_note,
            ..
        } => (
            transaction_id.clone(),
            *before_state,
            *after_state,
            before_allocations.clone(),
            after_allocations.clone(),
            before_note.clone(),
            after_note.clone(),
        ),
        _ => panic!("expected an assignment entry"),
    }
}

// ---- Step 1 tests --------------------------------------------------------

#[test]
fn undo_entry_records_state_and_note_for_single_assignment() {
    let dir = temp_dir("entry_single");
    let mut acc = account_with_envelopes(&dir, &[("Groceries", 0)]);
    acc.add_user("u1", "u1", "U One").expect("add user");
    let env_id = "groceries".to_string();
    let ids = import_lines(&mut acc, &dir, "a.csv", &["01/15/2024,LUNCH,-10.00"]);
    assert_eq!(ids.len(), 1);
    let id = ids[0].clone();
    assert_eq!(acc.tx_state(&id), Some(TxState::Pending));

    acc.assign_transaction_v2(
        &id,
        AssignSpec::Even(vec![env_id.clone()]),
        Some("u1"),
        Some("lunch".to_string()),
        now_utc(),
    )
    .expect("assign");

    assert_eq!(acc.tx_state(&id), Some(TxState::Assigned));
    let (
        tx,
        before_state,
        after_state,
        before_allocs,
        after_allocs,
        before_note,
        after_note,
    ) = last_assignment(&acc);
    assert_eq!(tx, id);
    assert_eq!(before_state, Some(TxState::Pending));
    assert_eq!(after_state, Some(TxState::Assigned));
    assert!(before_allocs.is_empty());
    assert_eq!(
        after_allocs.get(&env_id).copied(),
        Some(Money::from_minor_units(-1000))
    );
    assert_eq!(before_note, None);
    assert_eq!(after_note.as_deref(), Some("lunch"));
    let entry = acc.get_portfolio().view_undo_stack().last().unwrap();
    match entry {
        UndoEntry::Assignment { performed_by, .. } => {
            assert_eq!(performed_by.as_deref(), Some("u1"));
        }
        _ => unreachable!(),
    }
    assert_clean(&acc);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn undo_entry_records_split_allocations() {
    let dir = temp_dir("entry_split");
    let mut acc = account_with_envelopes(&dir, &[("Food", 0), ("Fun", 0), ("Bills", 0)]);
    let ids = import_lines(&mut acc, &dir, "a.csv", &["01/15/2024,SPLIT ME,-9.00"]);
    let id = ids[0].clone();
    acc.assign_transaction_v2(
        &id,
        AssignSpec::Even(vec!["food".into(), "fun".into(), "bills".into()]),
        None,
        None,
        now_utc(),
    )
    .expect("split");

    let (tx, before_state, after_state, before_allocs, after_allocs, _, _) =
        last_assignment(&acc);
    assert_eq!(tx, id);
    assert_eq!(before_state, Some(TxState::Pending));
    assert_eq!(after_state, Some(TxState::Assigned));
    assert!(before_allocs.is_empty());
    assert_eq!(after_allocs.len(), 3);
    let sum: Money = after_allocs
        .values()
        .fold(Money::ZERO, |acc, a| acc + *a);
    assert_eq!(sum, Money::from_minor_units(-900));
    for env in ["food", "fun", "bills"] {
        assert_eq!(
            after_allocs.get(env).copied(),
            Some(Money::from_minor_units(-300)),
            "envelope {env}"
        );
    }
    assert_clean(&acc);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn undo_entry_records_ignore_path() {
    let dir = temp_dir("entry_ignore");
    let mut acc = account_with_envelopes(&dir, &[("Groceries", 0)]);
    let ids = import_lines(&mut acc, &dir, "a.csv", &["01/15/2024,NOPE,-2.50"]);
    let id = ids[0].clone();
    acc.assign_transaction_v2(
        &id,
        AssignSpec::Ignore,
        None,
        Some("not real".to_string()),
        now_utc(),
    )
    .expect("ignore");

    assert_eq!(acc.tx_state(&id), Some(TxState::Ignored));
    assert!(bank_allocs(&acc, &id).is_empty());
    let (tx, before_state, after_state, before_allocs, after_allocs, before_note, after_note) =
        last_assignment(&acc);
    assert_eq!(tx, id);
    assert_eq!(before_state, Some(TxState::Pending));
    assert_eq!(after_state, Some(TxState::Ignored));
    assert!(before_allocs.is_empty());
    assert!(after_allocs.is_empty());
    assert_eq!(before_note, None);
    assert_eq!(after_note.as_deref(), Some("not real"));
    assert_clean(&acc);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn undo_entry_captures_notes_around_assignment() {
    let dir = temp_dir("entry_notes");
    let mut acc = account_with_envelopes(&dir, &[("Groceries", 0)]);
    let ids = import_lines(
        &mut acc,
        &dir,
        "a.csv",
        &["01/15/2024,ONE,-1.00", "01/16/2024,TWO,-2.00"],
    );
    // Tx one: pre-existing note, assignment leaves the note untouched.
    acc.set_note(&ids[0], Some("old note".to_string())).expect("note");
    acc.assign_transaction_v2(
        &ids[0],
        AssignSpec::Even(vec!["groceries".into()]),
        None,
        None,
        now_utc(),
    )
    .expect("assign 1");
    let (_, _, _, _, _, before_note, after_note) = last_assignment(&acc);
    assert_eq!(before_note.as_deref(), Some("old note"));
    assert_eq!(after_note.as_deref(), Some("old note"));

    // Tx two: pre-existing note replaced by the assignment note.
    acc.set_note(&ids[1], Some("old two".to_string())).expect("note");
    acc.assign_transaction_v2(
        &ids[1],
        AssignSpec::Even(vec!["groceries".into()]),
        None,
        Some("new note".to_string()),
        now_utc(),
    )
    .expect("assign 2");
    let (_, _, _, _, _, before_note, after_note) = last_assignment(&acc);
    assert_eq!(before_note.as_deref(), Some("old two"));
    assert_eq!(after_note.as_deref(), Some("new note"));
    assert_eq!(bank_note(&acc, &ids[1]).as_deref(), Some("new note"));
    assert_clean(&acc);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn old_format_undo_entry_still_deserializes() {
    // Raw Phase 3 shape: no state or note fields.
    let json = r#"{"kind":"assignment","transaction_id":"bank:v1:abc","performed_by":null,"performed_at":"2024-01-01T00:00:00+00:00","before_allocations":{},"after_allocations":{"groceries":-500}}"#;
    let entry: UndoEntry = serde_json::from_str(json).expect("old entry deserializes");
    match entry {
        UndoEntry::Assignment {
            before_state,
            after_state,
            before_note,
            after_note,
            after_allocations,
            ..
        } => {
            assert_eq!(before_state, None);
            assert_eq!(after_state, None);
            assert_eq!(before_note, None);
            assert_eq!(after_note, None);
            assert_eq!(after_allocations.len(), 1);
        }
        _ => panic!("expected assignment variant"),
    }

    // A whole account carrying an old-format entry still opens and is clean.
    let dir = temp_dir("old_entry_account");
    let date = chrono::NaiveDate::from_ymd_opt(2024, 1, 15).expect("date");
    let amount = Money::from_minor_units(-500);
    let id = app::fingerprint::transaction_id(date, "Old Entry", amount);
    let envelopes = format!(
        r#"{{"groceries":{{"name":"Groceries","budget_minor":0,"actual_amount_minor":-500,"transaction_ids":[{id:?}]}}}}"#
    );
    let tx = format!(
        r#""{id}":{{"type":"bank","date":"2024-01-15","description":"Old Entry","amount_minor":-500,"note":null,"allocations":{{"groceries":{{"amount_minor":-500,"assigned_by":null,"assigned_at":null}}}}}}"#
    );
    let undo = format!(
        r#"[{{"kind":"assignment","transaction_id":{id:?},"performed_by":null,"performed_at":"2024-01-16T00:00:00+00:00","before_allocations":{{}},"after_allocations":{{"groceries":-500}}}}]"#
    );
    let path = dir.join("acc.json");
    std::fs::write(
        &path,
        v2_account_json_with_undo(&envelopes, &format!("{{{tx}}}"), "[]", &undo),
    )
    .expect("write account");
    let acc = Account::open(path).expect("old-format entry must not block open");
    assert_clean(&acc);
    assert_eq!(acc.get_portfolio().view_undo_stack().len(), 1);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Writes an account whose only undo entry is the supplied JSON and asserts
/// `Account::open` refuses it with the given error code.
fn assert_undo_entry_rejected(envelopes: &str, transactions: &str, undo_entry: &str, code: &str) {
    let dir = temp_dir("undo_validation");
    let path = dir.join("acc.json");
    std::fs::write(
        &path,
        v2_account_json_with_undo(envelopes, transactions, "[]", &format!("[{undo_entry}]")),
    )
    .expect("write account");
    let err = Account::open(path).expect_err("inconsistent undo entry must be refused");
    assert!(
        err.to_string().contains(code),
        "expected {code} in error, got: {err}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn validation_catches_undo_unknown_transaction() {
    // Envelope + assigned tx are valid; the undo entry points at a ghost tx.
    let date = chrono::NaiveDate::from_ymd_opt(2024, 1, 15).expect("date");
    let amount = Money::from_minor_units(-500);
    let id = app::fingerprint::transaction_id(date, "Real Tx", amount);
    let envelopes = format!(
        r#"{{"groceries":{{"name":"Groceries","budget_minor":0,"actual_amount_minor":-500,"transaction_ids":[{id:?}]}}}}"#
    );
    let tx = format!(
        r#""{id}":{{"type":"bank","date":"2024-01-15","description":"Real Tx","amount_minor":-500,"note":null,"allocations":{{"groceries":{{"amount_minor":-500,"assigned_by":null,"assigned_at":null}}}}}}"#
    );
    let undo = r#"{"kind":"assignment","transaction_id":"bank:v1:0000ghost","performed_by":null,"performed_at":"2024-01-16T00:00:00+00:00","before_state":"pending","after_state":"assigned","before_allocations":{},"after_allocations":{"groceries":-500},"before_note":null,"after_note":null}"#;
    assert_undo_entry_rejected(&envelopes, &format!("{{{tx}}}"), undo, "undo_unknown_transaction");
}

#[test]
fn validation_catches_undo_unknown_envelope() {
    let date = chrono::NaiveDate::from_ymd_opt(2024, 1, 15).expect("date");
    let amount = Money::from_minor_units(-500);
    let id = app::fingerprint::transaction_id(date, "Real Tx", amount);
    let envelopes = format!(
        r#"{{"groceries":{{"name":"Groceries","budget_minor":0,"actual_amount_minor":-500,"transaction_ids":[{id:?}]}}}}"#
    );
    let tx = format!(
        r#""{id}":{{"type":"bank","date":"2024-01-15","description":"Real Tx","amount_minor":-500,"note":null,"allocations":{{"groceries":{{"amount_minor":-500,"assigned_by":null,"assigned_at":null}}}}}}"#
    );
    let undo = format!(
        r#"{{"kind":"assignment","transaction_id":{id:?},"performed_by":null,"performed_at":"2024-01-16T00:00:00+00:00","before_state":"pending","after_state":"assigned","before_allocations":{{}},"after_allocations":{{"ghost-envelope":-500}},"before_note":null,"after_note":null}}"#
    );
    assert_undo_entry_rejected(&envelopes, &format!("{{{tx}}}"), &undo, "undo_unknown_envelope");
}

#[test]
fn validation_catches_assigned_entry_without_allocations() {
    let date = chrono::NaiveDate::from_ymd_opt(2024, 1, 15).expect("date");
    let amount = Money::from_minor_units(-500);
    let id = app::fingerprint::transaction_id(date, "Real Tx", amount);
    let envelopes = format!(
        r#"{{"groceries":{{"name":"Groceries","budget_minor":0,"actual_amount_minor":-500,"transaction_ids":[{id:?}]}}}}"#
    );
    let tx = format!(
        r#""{id}":{{"type":"bank","date":"2024-01-15","description":"Real Tx","amount_minor":-500,"note":null,"allocations":{{"groceries":{{"amount_minor":-500,"assigned_by":null,"assigned_at":null}}}}}}"#
    );
    let undo = format!(
        r#"{{"kind":"assignment","transaction_id":{id:?},"performed_by":null,"performed_at":"2024-01-16T00:00:00+00:00","before_state":"pending","after_state":"assigned","before_allocations":{{}},"after_allocations":{{}},"before_note":null,"after_note":null}}"#
    );
    assert_undo_entry_rejected(
        &envelopes,
        &format!("{{{tx}}}"),
        &undo,
        "undo_assigned_without_allocations",
    );
}

#[test]
fn validation_catches_pending_or_ignored_entry_with_allocations() {
    let date = chrono::NaiveDate::from_ymd_opt(2024, 1, 15).expect("date");
    let amount = Money::from_minor_units(-500);
    let id = app::fingerprint::transaction_id(date, "Real Tx", amount);
    let envelopes = format!(
        r#"{{"groceries":{{"name":"Groceries","budget_minor":0,"actual_amount_minor":-500,"transaction_ids":[{id:?}]}}}}"#
    );
    let tx = format!(
        r#""{id}":{{"type":"bank","date":"2024-01-15","description":"Real Tx","amount_minor":-500,"note":null,"allocations":{{"groceries":{{"amount_minor":-500,"assigned_by":null,"assigned_at":null}}}}}}"#
    );
    let undo_pending = format!(
        r#"{{"kind":"assignment","transaction_id":{id:?},"performed_by":null,"performed_at":"2024-01-16T00:00:00+00:00","before_state":"pending","after_state":"pending","before_allocations":{{}},"after_allocations":{{"groceries":-500}},"before_note":null,"after_note":null}}"#
    );
    assert_undo_entry_rejected(
        &envelopes,
        &format!("{{{tx}}}"),
        &undo_pending,
        "undo_state_with_allocations",
    );
    let undo_ignored = format!(
        r#"{{"kind":"assignment","transaction_id":{id:?},"performed_by":null,"performed_at":"2024-01-16T00:00:00+00:00","before_state":"pending","after_state":"ignored","before_allocations":{{}},"after_allocations":{{"groceries":-500}},"before_note":null,"after_note":null}}"#
    );
    assert_undo_entry_rejected(
        &envelopes,
        &format!("{{{tx}}}"),
        &undo_ignored,
        "undo_state_with_allocations",
    );
}

#[test]
fn tx_state_derives_pending_assigned_ignored() {
    let dir = temp_dir("tx_state");
    let mut acc = account_with_envelopes(&dir, &[("Groceries", 0)]);
    let ids = import_lines(
        &mut acc,
        &dir,
        "a.csv",
        &["01/15/2024,A,-1.00", "01/16/2024,B,-2.00", "01/17/2024,C,-3.00"],
    );
    assert_eq!(acc.tx_state(&ids[0]), Some(TxState::Pending));
    assert_eq!(acc.tx_state(&ids[1]), Some(TxState::Pending));
    assert_eq!(acc.tx_state(&ids[2]), Some(TxState::Pending));

    acc.assign_transaction_v2(&ids[0], AssignSpec::Even(vec!["groceries".into()]), None, None, now_utc())
        .expect("assign");
    assert_eq!(acc.tx_state(&ids[0]), Some(TxState::Assigned));

    acc.assign_transaction_v2(&ids[1], AssignSpec::Ignore, None, None, now_utc())
        .expect("ignore");
    assert_eq!(acc.tx_state(&ids[1]), Some(TxState::Ignored));

    assert_eq!(acc.tx_state(&ids[2]), Some(TxState::Pending));
    assert_eq!(acc.tx_state("bank:v1:nope"), None);
    assert_clean(&acc);
    let _ = std::fs::remove_dir_all(&dir);
}