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
    std::fs::write(&path, v2_account_json_with_undo("{}", "{}", "[]", "[]"))
        .expect("write account");
    Account::open(path).expect("open empty account")
}

fn assert_clean(acc: &Account) {
    let report = app::validation::validate_account(acc);
    assert!(
        report.is_clean(),
        "account must be validation-clean: {report}"
    );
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
fn last_assignment(
    acc: &Account,
) -> (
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
    let (tx, before_state, after_state, before_allocs, after_allocs, before_note, after_note) =
        last_assignment(&acc);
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

    let (tx, before_state, after_state, before_allocs, after_allocs, _, _) = last_assignment(&acc);
    assert_eq!(tx, id);
    assert_eq!(before_state, Some(TxState::Pending));
    assert_eq!(after_state, Some(TxState::Assigned));
    assert!(before_allocs.is_empty());
    assert_eq!(after_allocs.len(), 3);
    let sum: Money = after_allocs.values().fold(Money::ZERO, |acc, a| acc + *a);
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
    acc.set_note(&ids[0], Some("old note".to_string()))
        .expect("note");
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
    acc.set_note(&ids[1], Some("old two".to_string()))
        .expect("note");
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
    assert_undo_entry_rejected(
        &envelopes,
        &format!("{{{tx}}}"),
        undo,
        "undo_unknown_transaction",
    );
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
    assert_undo_entry_rejected(
        &envelopes,
        &format!("{{{tx}}}"),
        &undo,
        "undo_unknown_envelope",
    );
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
        &[
            "01/15/2024,A,-1.00",
            "01/16/2024,B,-2.00",
            "01/17/2024,C,-3.00",
        ],
    );
    assert_eq!(acc.tx_state(&ids[0]), Some(TxState::Pending));
    assert_eq!(acc.tx_state(&ids[1]), Some(TxState::Pending));
    assert_eq!(acc.tx_state(&ids[2]), Some(TxState::Pending));

    acc.assign_transaction_v2(
        &ids[0],
        AssignSpec::Even(vec!["groceries".into()]),
        None,
        None,
        now_utc(),
    )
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
// ---- Step 2 tests: undo ---------------------------------------------------

/// Opens an account from hand-built v2 JSON (envelopes/transactions/pending/
/// undo_stack) and returns it; the file lives at `dir/acc.json`.
fn open_json_account(
    dir: &Path,
    envelopes: &str,
    transactions: &str,
    pending: &str,
    undo_stack: &str,
) -> Account {
    let path = dir.join("acc.json");
    std::fs::write(
        &path,
        v2_account_json_with_undo(envelopes, transactions, pending, undo_stack),
    )
    .expect("write account");
    Account::open(path).expect("open account")
}

/// One assigned bank transaction + one envelope, with a Phase 4 undo entry
/// describing the assignment. Returns `(account, tx_id, env_id)`.
fn assigned_account_with_entry(
    dir: &Path,
    tag: &str,
    desc: &str,
    amount_minor: i64,
    env_actual: i64,
    alloc_json: &str,
    undo_entry: &str,
) -> (Account, String, String) {
    let date = chrono::NaiveDate::from_ymd_opt(2024, 1, 15).expect("date");
    let amount = Money::from_minor_units(amount_minor);
    let id = app::fingerprint::transaction_id(date, desc, amount);
    let envelopes = format!(
        r#"{{"groceries":{{"name":"Groceries","budget_minor":0,"actual_amount_minor":{env_actual},"transaction_ids":[{id:?}]}}}}"#
    );
    let tx = format!(
        r#""{id}":{{"type":"bank","date":"2024-01-15","description":"{desc}","amount_minor":{amount_minor},"note":null,"allocations":{alloc_json}}}"#
    );
    let acc = open_json_account(
        dir,
        &envelopes,
        &format!("{{{tx}}}"),
        "[]",
        &format!("[{undo_entry}]"),
    );
    let _ = tag;
    (acc, id, "groceries".to_string())
}

#[test]
fn undo_initial_single_assignment_restores_pending_and_envelope() {
    let dir = temp_dir("undo_single");
    let mut acc = account_with_envelopes(&dir, &[("Groceries", 0)]);
    let ids = import_lines(
        &mut acc,
        &dir,
        "a.csv",
        &[
            "01/15/2024,OLD,-1.00",
            "01/16/2024,MID,-10.00",
            "01/17/2024,NEW,-2.00",
        ],
    );
    let mid = ids[1].clone();
    let before = snapshot(&acc);

    acc.assign_transaction_v2(
        &mid,
        AssignSpec::Even(vec!["groceries".into()]),
        None,
        None,
        now_utc(),
    )
    .expect("assign");
    let env = acc
        .get_portfolio()
        .view_vopes()
        .get("groceries")
        .expect("env");
    assert_eq!(env.actual_amount, Money::from_minor_units(-1000));
    assert_eq!(env.transaction_ids, vec![mid.clone()]);

    let outcome = acc.undo_last().expect("undo");
    assert_eq!(outcome.transaction_id, mid);
    assert_eq!(outcome.restored_state, Some(TxState::Pending));

    // Back to pending at the correct sorted (date, id) position.
    assert_eq!(acc.pending_ids(), &ids);
    assert_eq!(acc.tx_state(&mid), Some(TxState::Pending));
    assert!(bank_allocs(&acc, &mid).is_empty());
    let env = acc
        .get_portfolio()
        .view_vopes()
        .get("groceries")
        .expect("env");
    assert_eq!(env.actual_amount, Money::ZERO);
    assert!(env.transaction_ids.is_empty());
    assert!(acc.get_portfolio().view_undo_stack().is_empty());
    // The popped entry leaves the account byte-identical to pre-assignment.
    assert_eq!(snapshot(&acc), before);
    assert_clean(&acc);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn undo_three_way_split_reverts_all_envelopes() {
    let dir = temp_dir("undo_split");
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
    for env in ["food", "fun", "bills"] {
        let e = acc.get_portfolio().view_vopes().get(env).expect("env");
        assert_eq!(e.actual_amount, Money::from_minor_units(-300));
        assert_eq!(e.transaction_ids, vec![id.clone()]);
    }

    acc.undo_last().expect("undo split");
    assert_eq!(acc.tx_state(&id), Some(TxState::Pending));
    assert!(bank_allocs(&acc, &id).is_empty());
    for env in ["food", "fun", "bills"] {
        let e = acc.get_portfolio().view_vopes().get(env).expect("env");
        assert_eq!(e.actual_amount, Money::ZERO, "envelope {env}");
        assert!(e.transaction_ids.is_empty(), "envelope {env} index");
    }
    assert!(acc.get_portfolio().view_undo_stack().is_empty());
    assert_clean(&acc);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn undo_ignore_returns_transaction_to_pending() {
    let dir = temp_dir("undo_ignore");
    let mut acc = account_with_envelopes(&dir, &[("Groceries", 0)]);
    let ids = import_lines(&mut acc, &dir, "a.csv", &["01/15/2024,NOPE,-2.50"]);
    let id = ids[0].clone();
    acc.assign_transaction_v2(&id, AssignSpec::Ignore, None, None, now_utc())
        .expect("ignore");
    let ignore = acc.get_portfolio().view_ignore();
    assert_eq!(ignore.actual_amount, Money::from_minor_units(-250));
    assert_eq!(ignore.transaction_ids, vec![id.clone()]);

    let outcome = acc.undo_last().expect("undo ignore");
    assert_eq!(outcome.restored_state, Some(TxState::Pending));
    let ignore = acc.get_portfolio().view_ignore();
    assert_eq!(ignore.actual_amount, Money::ZERO);
    assert!(ignore.transaction_ids.is_empty());
    assert!(ignore.allocations.is_empty());
    assert_eq!(acc.pending_ids(), &[id.clone()]);
    assert!(bank_allocs(&acc, &id).is_empty());
    assert_clean(&acc);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn undo_is_delta_based_with_manual_balance_adjustment() {
    // Envelope balance was manually adjusted to -13345 (baseline -12345 plus
    // the -1000 allocation). Undo must subtract exactly the allocation and
    // land on -12345, never recompute from scratch.
    let dir = temp_dir("undo_delta");
    let alloc = r#"{"groceries":{"amount_minor":-1000,"assigned_by":null,"assigned_at":null}}"#;
    let entry = r#"{"kind":"assignment","transaction_id":"TX","performed_by":null,"performed_at":"2024-01-16T00:00:00+00:00","before_state":"pending","after_state":"assigned","before_allocations":{},"after_allocations":{"groceries":-1000},"before_note":null,"after_note":null}"#;
    // The entry must reference the real fingerprint id, so build the account
    // through the helper and patch the entry afterwards.
    let (mut acc, id, _) = assigned_account_with_entry(
        &dir,
        "delta",
        "Adjusted",
        -1000,
        -13345,
        alloc,
        &entry.replace(
            "\"TX\"",
            &format!(
                "{:?}",
                app::fingerprint::transaction_id(
                    chrono::NaiveDate::from_ymd_opt(2024, 1, 15).expect("date"),
                    "Adjusted",
                    Money::from_minor_units(-1000),
                )
            ),
        ),
    );
    assert_eq!(
        acc.get_portfolio()
            .view_vopes()
            .get("groceries")
            .expect("env")
            .actual_amount,
        Money::from_minor_units(-13345)
    );
    acc.undo_last().expect("undo");
    assert_eq!(
        acc.get_portfolio()
            .view_vopes()
            .get("groceries")
            .expect("env")
            .actual_amount,
        Money::from_minor_units(-12345)
    );
    assert_eq!(acc.tx_state(&id), Some(TxState::Pending));
    assert_clean(&acc);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn undo_stale_when_allocations_changed_leaves_account_untouched() {
    // The entry claims the transaction is fully in `groceries` (-1000), but
    // the account now shows a different split: undo must refuse and change
    // nothing.
    let dir = temp_dir("undo_stale");
    let date = chrono::NaiveDate::from_ymd_opt(2024, 1, 15).expect("date");
    let amount = Money::from_minor_units(-1000);
    let id = app::fingerprint::transaction_id(date, "Changed", amount);
    let envelopes = format!(
        r#"{{"groceries":{{"name":"Groceries","budget_minor":0,"actual_amount_minor":-600,"transaction_ids":[{id:?}]}},"fun":{{"name":"Fun","budget_minor":0,"actual_amount_minor":-400,"transaction_ids":[{id:?}]}}}}"#
    );
    let tx = format!(
        r#""{id}":{{"type":"bank","date":"2024-01-15","description":"Changed","amount_minor":-1000,"note":null,"allocations":{{"groceries":{{"amount_minor":-600,"assigned_by":null,"assigned_at":null}},"fun":{{"amount_minor":-400,"assigned_by":null,"assigned_at":null}}}}}}"#
    );
    let entry = format!(
        r#"{{"kind":"assignment","transaction_id":{id:?},"performed_by":null,"performed_at":"2024-01-16T00:00:00+00:00","before_state":"pending","after_state":"assigned","before_allocations":{{}},"after_allocations":{{"groceries":-1000}},"before_note":null,"after_note":null}}"#
    );
    let mut acc = open_json_account(
        &dir,
        &envelopes,
        &format!("{{{tx}}}"),
        "[]",
        &format!("[{entry}]"),
    );
    let before = snapshot(&acc);
    let err = acc.undo_last().expect_err("stale undo must fail");
    assert_eq!(err, app::undo::UndoError::StaleUndo);
    assert_eq!(
        snapshot(&acc),
        before,
        "stale undo must not change anything"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn undo_nothing_to_undo_on_empty_stack() {
    let dir = temp_dir("undo_empty");
    let mut acc = account_with_envelopes(&dir, &[("Groceries", 0)]);
    let before = snapshot(&acc);
    let err = acc.undo_last().expect_err("empty stack must fail");
    assert_eq!(err, app::undo::UndoError::NothingToUndo);
    assert_eq!(snapshot(&acc), before);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn undo_old_format_entry_is_unsupported_and_changes_nothing() {
    // A Phase 3 entry (no state information) must be refused, never guessed.
    let dir = temp_dir("undo_old");
    let date = chrono::NaiveDate::from_ymd_opt(2024, 1, 15).expect("date");
    let amount = Money::from_minor_units(-500);
    let id = app::fingerprint::transaction_id(date, "Old Undo", amount);
    let envelopes = format!(
        r#"{{"groceries":{{"name":"Groceries","budget_minor":0,"actual_amount_minor":-500,"transaction_ids":[{id:?}]}}}}"#
    );
    let tx = format!(
        r#""{id}":{{"type":"bank","date":"2024-01-15","description":"Old Undo","amount_minor":-500,"note":null,"allocations":{{"groceries":{{"amount_minor":-500,"assigned_by":null,"assigned_at":null}}}}}}"#
    );
    let entry = format!(
        r#"{{"kind":"assignment","transaction_id":{id:?},"performed_by":null,"performed_at":"2024-01-16T00:00:00+00:00","before_allocations":{{}},"after_allocations":{{"groceries":-500}}}}"#
    );
    let mut acc = open_json_account(
        &dir,
        &envelopes,
        &format!("{{{tx}}}"),
        "[]",
        &format!("[{entry}]"),
    );
    let before = snapshot(&acc);
    let err = acc.undo_last().expect_err("old entry must be unsupported");
    assert_eq!(err, app::undo::UndoError::UnsupportedEntry);
    assert_eq!(snapshot(&acc), before);
    // peek_undo also refuses to summarize it.
    assert!(acc.peek_undo().is_none());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn undo_note_restoration_rules() {
    let dir = temp_dir("undo_notes");
    let mut acc = account_with_envelopes(&dir, &[("Groceries", 0)]);
    let ids = import_lines(
        &mut acc,
        &dir,
        "a.csv",
        &[
            "01/15/2024,ONE,-1.00",
            "01/16/2024,TWO,-2.00",
            "01/17/2024,THREE,-3.00",
        ],
    );

    // (a) note set by the assignment is restored to the before note (none).
    acc.assign_transaction_v2(
        &ids[0],
        AssignSpec::Even(vec!["groceries".into()]),
        None,
        Some("n1".to_string()),
        now_utc(),
    )
    .expect("assign a");
    assert_eq!(bank_note(&acc, &ids[0]).as_deref(), Some("n1"));
    acc.undo_last().expect("undo a");
    assert_eq!(bank_note(&acc, &ids[0]), None);

    // (b) note edited after the operation: current != after_note -> left alone.
    acc.assign_transaction_v2(
        &ids[1],
        AssignSpec::Even(vec!["groceries".into()]),
        None,
        Some("n1".to_string()),
        now_utc(),
    )
    .expect("assign b");
    acc.set_note(&ids[1], Some("edited".to_string()))
        .expect("edit note");
    acc.undo_last().expect("undo b");
    assert_eq!(bank_note(&acc, &ids[1]).as_deref(), Some("edited"));

    // (c) current note still equals after_note -> restored to before_note.
    acc.set_note(&ids[2], Some("pre".to_string()))
        .expect("pre note");
    acc.assign_transaction_v2(
        &ids[2],
        AssignSpec::Even(vec!["groceries".into()]),
        None,
        None, // leaves the note untouched, so after_note == "pre"
        now_utc(),
    )
    .expect("assign c");
    assert_eq!(bank_note(&acc, &ids[2]).as_deref(), Some("pre"));
    acc.undo_last().expect("undo c");
    assert_eq!(bank_note(&acc, &ids[2]).as_deref(), Some("pre"));
    assert_clean(&acc);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn undo_follows_lifo_across_two_assignments() {
    let dir = temp_dir("undo_lifo");
    let mut acc = account_with_envelopes(&dir, &[("Groceries", 0)]);
    let ids = import_lines(
        &mut acc,
        &dir,
        "a.csv",
        &["01/15/2024,A,-1.00", "01/16/2024,B,-2.00"],
    );
    acc.assign_transaction_v2(
        &ids[0],
        AssignSpec::Even(vec!["groceries".into()]),
        None,
        None,
        now_utc(),
    )
    .expect("assign A");
    acc.assign_transaction_v2(
        &ids[1],
        AssignSpec::Even(vec!["groceries".into()]),
        None,
        None,
        now_utc(),
    )
    .expect("assign B");
    // peek shows the most recent (B) first.
    let peek = acc.peek_undo().expect("peek");
    assert_eq!(peek.transaction_id, ids[1]);

    let out1 = acc.undo_last().expect("undo 1");
    assert_eq!(out1.transaction_id, ids[1]);
    assert_eq!(acc.tx_state(&ids[1]), Some(TxState::Pending));
    assert_eq!(acc.tx_state(&ids[0]), Some(TxState::Assigned));

    let out2 = acc.undo_last().expect("undo 2");
    assert_eq!(out2.transaction_id, ids[0]);
    assert_eq!(acc.tx_state(&ids[0]), Some(TxState::Pending));
    assert!(acc.get_portfolio().view_undo_stack().is_empty());
    let env = acc
        .get_portfolio()
        .view_vopes()
        .get("groceries")
        .expect("env");
    assert_eq!(env.actual_amount, Money::ZERO);
    assert!(env.transaction_ids.is_empty());
    assert_clean(&acc);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn undo_stack_persists_and_round_trips_through_save_open() {
    let dir = temp_dir("undo_persist");
    let mut acc = account_with_envelopes(&dir, &[("Groceries", 0)]);
    let ids = import_lines(&mut acc, &dir, "a.csv", &["01/15/2024,P,-5.00"]);
    let id = ids[0].clone();
    acc.assign_transaction_v2(
        &id,
        AssignSpec::Even(vec!["groceries".into()]),
        None,
        Some("keep".to_string()),
        now_utc(),
    )
    .expect("assign");
    acc.save().expect("save");

    // Reopen: the stack (and the assignment) survived.
    let mut acc = Account::open(dir.join("acc.json")).expect("reopen");
    assert_eq!(acc.get_portfolio().view_undo_stack().len(), 1);
    let peek = acc.peek_undo().expect("peek after reopen");
    assert_eq!(peek.transaction_id, id);
    assert_eq!(peek.state_before, Some(TxState::Pending));
    assert_eq!(peek.state_after, Some(TxState::Assigned));

    acc.undo_last().expect("undo after reopen");
    assert_eq!(acc.tx_state(&id), Some(TxState::Pending));
    acc.save().expect("save 2");
    let acc2 = Account::open(dir.join("acc.json")).expect("reopen 2");
    assert_eq!(acc2.tx_state(&id), Some(TxState::Pending));
    assert!(acc2.get_portfolio().view_undo_stack().is_empty());
    assert_clean(&acc2);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn peek_undo_summarizes_top_entry() {
    let dir = temp_dir("peek");
    let mut acc = account_with_envelopes(&dir, &[("Food", 0), ("Fun", 0)]);
    acc.add_user("u1", "u1", "U One").expect("user");
    let ids = import_lines(&mut acc, &dir, "a.csv", &["01/15/2024,PEEK ME,-9.00"]);
    let id = ids[0].clone();
    acc.assign_transaction_v2(
        &id,
        AssignSpec::Weighted(vec![("food".into(), 2), ("fun".into(), 1)]),
        Some("u1"),
        Some("weighted".to_string()),
        now_utc(),
    )
    .expect("assign");
    let peek = acc.peek_undo().expect("peek");
    assert_eq!(peek.transaction_id, id);
    // Phase 6a step 0: description is human-readable undo text.
    assert_eq!(peek.description, "Assigned PEEK ME $-9.00 to Food, Fun");
    assert_eq!(peek.kind, app::undo::UndoKind::Assignment);
    assert_eq!(peek.date, "2024-01-15");
    assert_eq!(peek.amount, Money::from_minor_units(-900));
    assert_eq!(peek.state_before, Some(TxState::Pending));
    assert_eq!(peek.state_after, Some(TxState::Assigned));
    assert_eq!(peek.performed_by.as_deref(), Some("u1"));
    let names: Vec<&str> = peek
        .envelopes_after
        .iter()
        .map(|(n, _)| n.as_str())
        .collect();
    assert_eq!(names, vec!["Food", "Fun"]);
    // -900 weighted 2:1 -> -600 / -300.
    assert_eq!(peek.envelopes_after[0].1, Money::from_minor_units(-600));
    assert_eq!(peek.envelopes_after[1].1, Money::from_minor_units(-300));
    acc.undo_last().expect("undo");
    assert!(acc.peek_undo().is_none());
    let _ = std::fs::remove_dir_all(&dir);
}

// ---- Step 3 tests: reassign / unassign ------------------------------------

#[test]
fn reassign_moves_allocation_between_envelopes() {
    let dir = temp_dir("reassign_move");
    let mut acc = account_with_envelopes(&dir, &[("Groceries", 0), ("Fun", 0)]);
    let ids = import_lines(&mut acc, &dir, "a.csv", &["01/15/2024,MOVE ME,-10.00"]);
    let id = ids[0].clone();
    acc.add_user("u1", "u1", "U One").expect("user");

    acc.assign_transaction_v2(
        &id,
        AssignSpec::Even(vec!["groceries".into()]),
        None,
        None,
        now_utc(),
    )
    .expect("initial assign");
    let out = acc
        .reassign_transaction(
            &id,
            AssignSpec::Weighted(vec![("fun".into(), 1)]),
            Some("u1"),
            None,
            now_utc(),
        )
        .expect("reassign");
    assert_eq!(
        out.allocations,
        vec![("fun".to_string(), Money::from_minor_units(-1000))]
    );
    assert!(!out.ignored);

    // Old envelope fully reverted, new envelope carries the share.
    let g = acc
        .get_portfolio()
        .view_vopes()
        .get("groceries")
        .expect("env");
    assert_eq!(g.actual_amount, Money::ZERO);
    assert!(g.transaction_ids.is_empty());
    let f = acc.get_portfolio().view_vopes().get("fun").expect("env");
    assert_eq!(f.actual_amount, Money::from_minor_units(-1000));
    assert_eq!(f.transaction_ids, vec![id.clone()]);
    let allocs = bank_allocs(&acc, &id);
    assert_eq!(allocs.len(), 1);
    let a = allocs.get("fun").expect("fun allocation");
    assert_eq!(a.amount, Money::from_minor_units(-1000));
    assert_eq!(a.assigned_by.as_deref(), Some("u1"));
    assert_eq!(a.assigned_at.as_deref(), Some("2024-03-01T12:00:00+00:00"));
    // Undo entry: assigned -> assigned, with restoration details.
    let (tid, bs, as_, before, after, _, _) = last_assignment(&acc);
    assert_eq!(tid, id);
    assert_eq!(bs, Some(TxState::Assigned));
    assert_eq!(as_, Some(TxState::Assigned));
    assert_eq!(
        before.get("groceries"),
        Some(&Money::from_minor_units(-1000))
    );
    assert_eq!(after.get("fun"), Some(&Money::from_minor_units(-1000)));
    assert_clean(&acc);

    // Undo restores the groceries allocation (without attribution).
    acc.undo_last().expect("undo reassign");
    assert_eq!(acc.tx_state(&id), Some(TxState::Assigned));
    let g = acc
        .get_portfolio()
        .view_vopes()
        .get("groceries")
        .expect("env");
    assert_eq!(g.actual_amount, Money::from_minor_units(-1000));
    assert_eq!(g.transaction_ids, vec![id.clone()]);
    let f = acc.get_portfolio().view_vopes().get("fun").expect("env");
    assert_eq!(f.actual_amount, Money::ZERO);
    assert!(f.transaction_ids.is_empty());
    let allocs = bank_allocs(&acc, &id);
    assert_eq!(
        allocs.get("groceries").expect("groceries").assigned_by,
        None
    );
    assert_clean(&acc);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn reassign_round_trips_between_assigned_and_ignored() {
    let dir = temp_dir("reassign_ignore_cycle");
    let mut acc = account_with_envelopes(&dir, &[("Groceries", 0)]);
    let ids = import_lines(&mut acc, &dir, "a.csv", &["01/15/2024,CYCLE,-4.00"]);
    let id = ids[0].clone();

    // pending -> ignored
    acc.assign_transaction_v2(&id, AssignSpec::Ignore, None, None, now_utc())
        .expect("ignore");
    // ignored -> assigned
    acc.reassign_transaction(
        &id,
        AssignSpec::Even(vec!["groceries".into()]),
        None,
        None,
        now_utc(),
    )
    .expect("reassign to groceries");
    assert_eq!(acc.tx_state(&id), Some(TxState::Assigned));
    assert!(acc.get_portfolio().view_ignore().transaction_ids.is_empty());
    assert_eq!(acc.get_portfolio().view_ignore().actual_amount, Money::ZERO);
    assert_eq!(
        acc.get_portfolio()
            .view_vopes()
            .get("groceries")
            .expect("env")
            .actual_amount,
        Money::from_minor_units(-400)
    );
    // assigned -> ignored again
    acc.reassign_transaction(&id, AssignSpec::Ignore, None, None, now_utc())
        .expect("reassign to ignore");
    assert_eq!(acc.tx_state(&id), Some(TxState::Ignored));
    let ignore = acc.get_portfolio().view_ignore();
    assert_eq!(ignore.transaction_ids, vec![id.clone()]);
    assert_eq!(ignore.actual_amount, Money::from_minor_units(-400));
    assert!(bank_allocs(&acc, &id).is_empty());
    assert_eq!(
        acc.get_portfolio()
            .view_vopes()
            .get("groceries")
            .expect("env")
            .actual_amount,
        Money::ZERO
    );
    assert_clean(&acc);

    // Unwind all three operations: ignored -> assigned -> ignored -> pending.
    acc.undo_last().expect("undo 1");
    assert_eq!(acc.tx_state(&id), Some(TxState::Assigned));
    assert_eq!(
        bank_allocs(&acc, &id)
            .get("groceries")
            .expect("alloc")
            .amount,
        Money::from_minor_units(-400)
    );
    acc.undo_last().expect("undo 2");
    assert_eq!(acc.tx_state(&id), Some(TxState::Ignored));
    assert_eq!(
        acc.get_portfolio().view_ignore().transaction_ids,
        vec![id.clone()]
    );
    acc.undo_last().expect("undo 3");
    assert_eq!(acc.tx_state(&id), Some(TxState::Pending));
    assert!(acc.get_portfolio().view_ignore().transaction_ids.is_empty());
    assert_eq!(acc.pending_ids(), &[id.clone()]);
    assert_clean(&acc);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn unassign_returns_to_pending_and_undo_restores_assignment() {
    let dir = temp_dir("unassign_basic");
    let mut acc = account_with_envelopes(&dir, &[("Groceries", 0), ("Fun", 0)]);
    let ids = import_lines(&mut acc, &dir, "a.csv", &["01/15/2024,UNASSIGN,-6.00"]);
    let id = ids[0].clone();
    acc.assign_transaction_v2(
        &id,
        AssignSpec::Weighted(vec![("groceries".into(), 1), ("fun".into(), 2)]),
        None,
        None,
        now_utc(),
    )
    .expect("assign");
    // -600 over 1:2 -> -200 / -400.
    assert_eq!(
        acc.get_portfolio()
            .view_vopes()
            .get("groceries")
            .expect("env")
            .actual_amount,
        Money::from_minor_units(-200)
    );

    let out = acc
        .unassign_transaction(&id, None, now_utc())
        .expect("unassign");
    assert_eq!(out.transaction_id, id);
    assert!(out.allocations.is_empty());
    assert!(!out.ignored);
    assert_eq!(acc.pending_ids(), &[id.clone()]);
    assert_eq!(acc.tx_state(&id), Some(TxState::Pending));
    assert!(bank_allocs(&acc, &id).is_empty());
    for env in ["groceries", "fun"] {
        let e = acc.get_portfolio().view_vopes().get(env).expect("env");
        assert_eq!(e.actual_amount, Money::ZERO, "envelope {env}");
        assert!(e.transaction_ids.is_empty(), "envelope {env} index");
    }
    // Undo entry: assigned -> pending, allocations moved to before_*.
    let (tid, bs, as_, before, after, _, _) = last_assignment(&acc);
    assert_eq!(tid, id);
    assert_eq!(bs, Some(TxState::Assigned));
    assert_eq!(as_, Some(TxState::Pending));
    assert_eq!(
        before.get("groceries"),
        Some(&Money::from_minor_units(-200))
    );
    assert_eq!(before.get("fun"), Some(&Money::from_minor_units(-400)));
    assert!(after.is_empty());
    assert_clean(&acc);

    acc.undo_last().expect("undo unassign");
    assert_eq!(acc.tx_state(&id), Some(TxState::Assigned));
    assert!(acc.pending_ids().is_empty());
    let allocs = bank_allocs(&acc, &id);
    assert_eq!(
        allocs.get("groceries").expect("g").amount,
        Money::from_minor_units(-200)
    );
    assert_eq!(
        allocs.get("fun").expect("f").amount,
        Money::from_minor_units(-400)
    );
    assert_eq!(
        acc.get_portfolio()
            .view_vopes()
            .get("groceries")
            .expect("env")
            .transaction_ids,
        vec![id.clone()]
    );
    assert_eq!(
        acc.get_portfolio()
            .view_vopes()
            .get("fun")
            .expect("env")
            .transaction_ids,
        vec![id.clone()]
    );
    assert_clean(&acc);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn unassign_from_ignore_empties_ignore_bucket() {
    let dir = temp_dir("unassign_ignore");
    let mut acc = account_with_envelopes(&dir, &[("Groceries", 0)]);
    let ids = import_lines(&mut acc, &dir, "a.csv", &["01/15/2024,SKIP,-1.00"]);
    let id = ids[0].clone();
    acc.assign_transaction_v2(&id, AssignSpec::Ignore, None, None, now_utc())
        .expect("ignore");
    acc.unassign_transaction(&id, None, now_utc())
        .expect("unassign");
    assert_eq!(acc.pending_ids(), &[id.clone()]);
    let ignore = acc.get_portfolio().view_ignore();
    assert_eq!(ignore.actual_amount, Money::ZERO);
    assert!(ignore.transaction_ids.is_empty());
    assert!(ignore.allocations.is_empty());
    assert_clean(&acc);
    // Undo returns it to the ignore bucket.
    acc.undo_last().expect("undo");
    assert_eq!(acc.tx_state(&id), Some(TxState::Ignored));
    assert_eq!(
        acc.get_portfolio().view_ignore().transaction_ids,
        vec![id.clone()]
    );
    assert!(acc.pending_ids().is_empty());
    assert_clean(&acc);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn reassign_note_rules() {
    let dir = temp_dir("reassign_notes");
    let mut acc = account_with_envelopes(&dir, &[("Groceries", 0), ("Fun", 0)]);
    let ids = import_lines(
        &mut acc,
        &dir,
        "a.csv",
        &[
            "01/15/2024,N1,-1.00",
            "01/16/2024,N2,-2.00",
            "01/17/2024,N3,-3.00",
        ],
    );
    // Assign each with a note, then reassign with the three note modes.
    for (i, note) in [Some("keep".to_string()), Some("clear".to_string()), None]
        .into_iter()
        .enumerate()
    {
        acc.assign_transaction_v2(
            &ids[i],
            AssignSpec::Even(vec!["groceries".into()]),
            None,
            note,
            now_utc(),
        )
        .expect("assign");
    }
    // (a) None leaves the note unchanged.
    acc.reassign_transaction(
        &ids[0],
        AssignSpec::Even(vec!["fun".into()]),
        None,
        None,
        now_utc(),
    )
    .expect("reassign a");
    assert_eq!(bank_note(&acc, &ids[0]).as_deref(), Some("keep"));
    // (b) Some("") clears to None.
    acc.reassign_transaction(
        &ids[1],
        AssignSpec::Even(vec!["fun".into()]),
        None,
        Some("".to_string()),
        now_utc(),
    )
    .expect("reassign b");
    assert_eq!(bank_note(&acc, &ids[1]), None);
    // (c) Some("text") sets.
    acc.reassign_transaction(
        &ids[2],
        AssignSpec::Even(vec!["fun".into()]),
        None,
        Some("fresh".to_string()),
        now_utc(),
    )
    .expect("reassign c");
    assert_eq!(bank_note(&acc, &ids[2]).as_deref(), Some("fresh"));
    // The undo entries recorded the note transitions.
    let (_, _, _, _, _, bn, an) = last_assignment(&acc);
    assert_eq!(bn.as_deref(), None);
    assert_eq!(an.as_deref(), Some("fresh"));
    assert_clean(&acc);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn reassign_and_unassign_reject_wrong_states_and_bad_inputs() {
    let dir = temp_dir("reassign_reject");
    let mut acc = account_with_envelopes(&dir, &[("Groceries", 0)]);
    let ids = import_lines(&mut acc, &dir, "a.csv", &["01/15/2024,REJ,-5.00"]);
    let id = ids[0].clone();
    let pending_snap = snapshot(&acc);

    // Pending transaction: NotAssigned for both editors; nothing changes.
    let err = acc
        .reassign_transaction(
            &id,
            AssignSpec::Even(vec!["groceries".into()]),
            None,
            None,
            now_utc(),
        )
        .expect_err("reassign on pending must fail");
    assert_eq!(err, app::assign::AssignError::NotAssigned(id.clone()));
    let err = acc
        .unassign_transaction(&id, None, now_utc())
        .expect_err("unassign on pending must fail");
    assert_eq!(err, app::assign::AssignError::NotAssigned(id.clone()));
    // Unknown transaction.
    let err = acc
        .reassign_transaction(
            "bank:v1:unknown",
            AssignSpec::Even(vec!["groceries".into()]),
            None,
            None,
            now_utc(),
        )
        .expect_err("unknown tx must fail");
    assert_eq!(
        err,
        app::assign::AssignError::UnknownTransaction("bank:v1:unknown".to_string())
    );
    let err = acc
        .unassign_transaction("bank:v1:unknown", None, now_utc())
        .expect_err("unknown tx must fail");
    assert_eq!(
        err,
        app::assign::AssignError::UnknownTransaction("bank:v1:unknown".to_string())
    );
    assert_eq!(
        snapshot(&acc),
        pending_snap,
        "state rejections changed nothing"
    );

    // Unknown user on an assigned transaction; nothing changes.
    acc.assign_transaction_v2(
        &id,
        AssignSpec::Even(vec!["groceries".into()]),
        None,
        None,
        now_utc(),
    )
    .expect("assign");
    let assigned_snap = snapshot(&acc);
    let err = acc
        .reassign_transaction(
            &id,
            AssignSpec::Even(vec!["groceries".into()]),
            Some("ghost"),
            None,
            now_utc(),
        )
        .expect_err("unknown user must fail");
    assert_eq!(
        err,
        app::assign::AssignError::UnknownUser("ghost".to_string())
    );
    let err = acc
        .unassign_transaction(&id, Some("ghost"), now_utc())
        .expect_err("unknown user must fail");
    assert_eq!(
        err,
        app::assign::AssignError::UnknownUser("ghost".to_string())
    );
    assert_eq!(
        snapshot(&acc),
        assigned_snap,
        "user rejections changed nothing"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn reassign_reuses_share_validation_errors() {
    let dir = temp_dir("reassign_spec_errors");
    let mut acc = account_with_envelopes(&dir, &[("Groceries", 0), ("Fun", 0)]);
    let ids = import_lines(&mut acc, &dir, "a.csv", &["01/15/2024,SPEC,-5.00"]);
    let id = ids[0].clone();
    acc.assign_transaction_v2(
        &id,
        AssignSpec::Even(vec!["groceries".into()]),
        None,
        None,
        now_utc(),
    )
    .expect("assign");

    // Empty selection.
    let err = acc
        .reassign_transaction(&id, AssignSpec::Even(vec![]), None, None, now_utc())
        .expect_err("empty selection must fail");
    assert_eq!(err, app::assign::AssignError::EmptySelection);
    // Duplicate envelope.
    let err = acc
        .reassign_transaction(
            &id,
            AssignSpec::Even(vec!["groceries".into(), "groceries".into()]),
            None,
            None,
            now_utc(),
        )
        .expect_err("duplicate envelope must fail");
    assert_eq!(
        err,
        app::assign::AssignError::DuplicateEnvelopeInSelection("groceries".to_string())
    );
    // Explicit amounts that do not sum to the transaction amount.
    let err = acc
        .reassign_transaction(
            &id,
            AssignSpec::Amounts(vec![("fun".into(), Money::from_minor_units(-999))]),
            None,
            None,
            now_utc(),
        )
        .expect_err("bad amounts must fail");
    assert_eq!(
        err,
        app::assign::AssignError::AmountsDoNotSum {
            expected: Money::from_minor_units(-500),
            got: Money::from_minor_units(-999),
        }
    );
    // Unknown envelope.
    let err = acc
        .reassign_transaction(
            &id,
            AssignSpec::Even(vec!["missing".into()]),
            None,
            None,
            now_utc(),
        )
        .expect_err("unknown envelope must fail");
    assert_eq!(
        err,
        app::assign::AssignError::UnknownEnvelope("missing".to_string())
    );
    // Nothing changed: still assigned to groceries only.
    let allocs = bank_allocs(&acc, &id);
    assert_eq!(allocs.len(), 1);
    assert!(allocs.contains_key("groceries"));
    assert_clean(&acc);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn undo_stack_stays_capped_at_50_with_reassign() {
    let dir = temp_dir("reassign_cap");
    let mut acc = account_with_envelopes(&dir, &[("Groceries", 0), ("Fun", 0)]);
    let ids = import_lines(&mut acc, &dir, "a.csv", &["01/15/2024,CAP,-1.00"]);
    let id = ids[0].clone();
    acc.assign_transaction_v2(
        &id,
        AssignSpec::Even(vec!["groceries".into()]),
        None,
        None,
        now_utc(),
    )
    .expect("assign");
    for i in 0..55 {
        let env = if i % 2 == 0 { "fun" } else { "groceries" };
        acc.reassign_transaction(
            &id,
            AssignSpec::Even(vec![env.into()]),
            None,
            None,
            now_utc(),
        )
        .expect("reassign");
    }
    assert_eq!(acc.get_portfolio().view_undo_stack().len(), 50);
    // The oldest 6 entries were dropped; the account is still consistent.
    assert_clean(&acc);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn reassign_persists_and_round_trips_through_save_open() {
    let dir = temp_dir("reassign_persist");
    let mut acc = account_with_envelopes(&dir, &[("Groceries", 0), ("Fun", 0)]);
    let ids = import_lines(&mut acc, &dir, "a.csv", &["01/15/2024,PERSIST,-8.00"]);
    let id = ids[0].clone();
    acc.assign_transaction_v2(
        &id,
        AssignSpec::Even(vec!["groceries".into()]),
        None,
        Some("orig".to_string()),
        now_utc(),
    )
    .expect("assign");
    acc.reassign_transaction(
        &id,
        AssignSpec::Even(vec!["fun".into()]),
        None,
        Some("moved".to_string()),
        now_utc(),
    )
    .expect("reassign");
    acc.save().expect("save");
    let mut acc = Account::open(dir.join("acc.json")).expect("reopen");
    assert_eq!(acc.tx_state(&id), Some(TxState::Assigned));
    assert_eq!(bank_note(&acc, &id).as_deref(), Some("moved"));
    assert_eq!(
        acc.get_portfolio()
            .view_vopes()
            .get("fun")
            .expect("env")
            .actual_amount,
        Money::from_minor_units(-800)
    );
    assert_eq!(
        acc.get_portfolio()
            .view_vopes()
            .get("groceries")
            .expect("env")
            .actual_amount,
        Money::ZERO
    );
    // Undo after reopen restores groceries and the pre-reassign note.
    acc.undo_last().expect("undo after reopen");
    assert_eq!(
        acc.get_portfolio()
            .view_vopes()
            .get("groceries")
            .expect("env")
            .actual_amount,
        Money::from_minor_units(-800)
    );
    assert_eq!(bank_note(&acc, &id).as_deref(), Some("orig"));
    assert_clean(&acc);
    let _ = std::fs::remove_dir_all(&dir);
}

// ---- Step 3 tests: deterministic LCG stress ------------------------------

/// Deterministic 64-bit LCG (Knuth MMIX constants); fully reproducible.
struct Lcg(u64);

impl Lcg {
    fn next_u64(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        self.0 >> 33
    }
    /// Inclusive integer range [lo, hi].
    fn range(&mut self, lo: i64, hi: i64) -> i64 {
        if hi <= lo {
            return lo;
        }
        let span = (hi - lo + 1) as u64;
        lo + (self.next_u64() % span) as i64
    }
}

/// Splits `amount_minor` into exactly `k` parts that sum to it; the last
/// part absorbs the rounding remainder.
fn split_amount(amount_minor: i64, k: usize, lcg: &mut Lcg) -> Vec<i64> {
    let weights: Vec<i64> = (0..k).map(|_| 1 + lcg.range(0, 4)).collect();
    let total: i64 = weights.iter().sum();
    let mut parts = Vec::with_capacity(k);
    let mut assigned = 0i64;
    for (i, w) in weights.iter().enumerate() {
        if i + 1 == k {
            parts.push(amount_minor - assigned);
        } else {
            let p = (amount_minor as i128 * *w as i128 / total as i128) as i64;
            parts.push(p);
            assigned += p;
        }
    }
    parts
}

/// Picks `k` distinct envelopes from `pool` (partial Fisher-Yates).
fn pick_envelopes(lcg: &mut Lcg, pool: &[&str], k: usize) -> Vec<String> {
    let mut idx: Vec<usize> = (0..pool.len()).collect();
    for i in 0..k {
        let j = i + lcg.range(0, (pool.len() - i - 1) as i64) as usize;
        idx.swap(i, j);
    }
    idx[..k].iter().map(|&i| pool[i].to_string()).collect()
}

/// Envelope identity: for every envelope,
/// `actual_amount - initial_actual == sum of current bank allocations`.
fn check_envelope_identity(acc: &Account, initial: &std::collections::BTreeMap<String, Money>) {
    let port = acc.get_portfolio();
    for (env_id, env) in port.view_vopes() {
        let mut sum = Money::ZERO;
        for tx in port.view_transactions().values() {
            if let Transaction::Bank(b) = tx {
                if let Some(a) = b.allocations.get(env_id) {
                    sum = sum + a.amount;
                }
            }
        }
        let initial_amt = initial.get(env_id).copied().unwrap_or(Money::ZERO);
        assert_eq!(
            env.actual_amount - initial_amt,
            sum,
            "envelope identity broken for {env_id}"
        );
    }
}

/// Recursively removes every "note" key (the stress comparison ignores notes,
/// since set_note operations intentionally survive the full unwind).
fn strip_notes(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::Object(map) => {
            map.remove("note");
            for v in map.values_mut() {
                strip_notes(v);
            }
        }
        serde_json::Value::Array(items) => {
            for v in items.iter_mut() {
                strip_notes(v);
            }
        }
        _ => {}
    }
}

#[test]
fn deterministic_lcg_stress_import_assign_edit_undo() {
    const POOL: [&str; 4] = ["alpha", "beta", "gamma", "delta"];
    let dir = temp_dir("stress");
    let mut acc = account_with_envelopes(
        &dir,
        &[("alpha", 0), ("beta", 0), ("gamma", 0), ("delta", 0)],
    );

    // ---- generate a deterministic 60-row CSV ----
    let mut lcg = Lcg(0x5EED_2024_0000_0001);
    let mut csv = String::from("Date,Description,Amount\n");
    let mut amounts: std::collections::BTreeMap<String, i64> = std::collections::BTreeMap::new();
    for i in 0..60 {
        let month = 1 + lcg.range(0, 11);
        let day = 1 + lcg.range(0, 27);
        let minor = -(1 + lcg.range(0, 5000)); // -50.00 .. -0.01
        let desc = format!("GEN-{i:03}");
        let date =
            chrono::NaiveDate::from_ymd_opt(2024, month as u32, day as u32).expect("valid date");
        let amount = Money::from_minor_units(minor);
        let id = app::fingerprint::transaction_id(date, &desc, amount);
        amounts.insert(id, minor);
        let abs = minor.unsigned_abs();
        csv.push_str(&format!(
            "{:02}/{:02}/2024,{},-{}.{:02}\n",
            month,
            day,
            desc,
            abs / 100,
            abs % 100
        ));
    }
    let csv_path = dir.join("stress.csv");
    std::fs::write(&csv_path, csv).expect("write stress csv");
    acc.import_csv(&csv_path).expect("import stress csv");
    assert_eq!(acc.pending_ids().len(), 60);
    let post_import = snapshot(&acc);
    let initial: std::collections::BTreeMap<String, Money> = acc
        .get_portfolio()
        .view_vopes()
        .iter()
        .map(|(id, env)| (id.clone(), env.actual_amount))
        .collect();

    // ---- 300 deterministic operations ----
    let mut steps = 0;
    while steps < 300 {
        steps += 1;
        let pending: Vec<String> = acc.pending_ids().to_vec();
        let assigned_or_ignored: Vec<String> = acc
            .get_portfolio()
            .view_transactions()
            .keys()
            .filter(|id| {
                matches!(
                    acc.tx_state(id),
                    Some(TxState::Assigned) | Some(TxState::Ignored)
                )
            })
            .cloned()
            .collect();
        let all_ids: Vec<String> = acc
            .get_portfolio()
            .view_transactions()
            .keys()
            .cloned()
            .collect();
        let stack_empty = acc.get_portfolio().view_undo_stack().is_empty();
        // The undo stack is capped at 50 entries; once full, entry-producing
        // operations are skipped (redirected to undo/note) so no entry is ever
        // dropped and the final full unwind can restore the import state.
        let stack_full = acc.get_portfolio().view_undo_stack().len() >= 50;

        let mut op = (lcg.next_u64() % 8) as i64;
        let applicable = match op {
            0..=3 => !pending.is_empty() && !stack_full,
            4..=5 => !assigned_or_ignored.is_empty() && !stack_full,
            6 => !all_ids.is_empty(),
            _ => !stack_empty,
        };
        if !applicable {
            op = if !stack_empty {
                7
            } else if !all_ids.is_empty() {
                6
            } else {
                continue;
            };
        }

        match op {
            0 => {
                // Even assignment.
                let id = pending[lcg.range(0, (pending.len() - 1) as i64) as usize].clone();
                let k = 1 + lcg.range(0, 2) as usize;
                let envs = pick_envelopes(&mut lcg, &POOL, k);
                acc.assign_transaction_v2(&id, AssignSpec::Even(envs), None, None, now_utc())
                    .expect("even assign");
            }
            1 => {
                // Weighted assignment.
                let id = pending[lcg.range(0, (pending.len() - 1) as i64) as usize].clone();
                let k = 1 + lcg.range(0, 2) as usize;
                let envs = pick_envelopes(&mut lcg, &POOL, k);
                let pairs: Vec<(String, u64)> = envs
                    .iter()
                    .map(|e| (e.clone(), (1 + lcg.range(0, 4)) as u64))
                    .collect();
                acc.assign_transaction_v2(&id, AssignSpec::Weighted(pairs), None, None, now_utc())
                    .expect("weighted assign");
            }
            2 => {
                // Explicit-amount assignment summing to the amount.
                let id = pending[lcg.range(0, (pending.len() - 1) as i64) as usize].clone();
                let k = 1 + lcg.range(0, 2) as usize;
                let envs = pick_envelopes(&mut lcg, &POOL, k);
                let parts = split_amount(amounts[&id], k, &mut lcg);
                let pairs: Vec<(String, Money)> = envs
                    .into_iter()
                    .zip(parts.into_iter())
                    .map(|(e, p)| (e, Money::from_minor_units(p)))
                    .collect();
                acc.assign_transaction_v2(&id, AssignSpec::Amounts(pairs), None, None, now_utc())
                    .expect("amounts assign");
            }
            3 => {
                // Ignore.
                let id = pending[lcg.range(0, (pending.len() - 1) as i64) as usize].clone();
                acc.assign_transaction_v2(&id, AssignSpec::Ignore, None, None, now_utc())
                    .expect("ignore");
            }
            4 => {
                // Reassign (any of the four plan kinds).
                let id = assigned_or_ignored
                    [lcg.range(0, (assigned_or_ignored.len() - 1) as i64) as usize]
                    .clone();
                let sub = (lcg.next_u64() % 4) as i64;
                let k = 1 + lcg.range(0, 2) as usize;
                let envs = pick_envelopes(&mut lcg, &POOL, k);
                match sub {
                    0 => {
                        acc.reassign_transaction(
                            &id,
                            AssignSpec::Even(envs),
                            None,
                            None,
                            now_utc(),
                        )
                        .expect("reassign even");
                    }
                    1 => {
                        let pairs: Vec<(String, u64)> =
                            envs.iter().map(|e| (e.clone(), 2)).collect();
                        acc.reassign_transaction(
                            &id,
                            AssignSpec::Weighted(pairs),
                            None,
                            None,
                            now_utc(),
                        )
                        .expect("reassign weighted");
                    }
                    2 => {
                        let parts = split_amount(amounts[&id], k, &mut lcg);
                        let pairs: Vec<(String, Money)> = envs
                            .into_iter()
                            .zip(parts.into_iter())
                            .map(|(e, p)| (e, Money::from_minor_units(p)))
                            .collect();
                        acc.reassign_transaction(
                            &id,
                            AssignSpec::Amounts(pairs),
                            None,
                            None,
                            now_utc(),
                        )
                        .expect("reassign amounts");
                    }
                    _ => {
                        acc.reassign_transaction(&id, AssignSpec::Ignore, None, None, now_utc())
                            .expect("reassign ignore");
                    }
                }
            }
            5 => {
                // Unassign.
                let id = assigned_or_ignored
                    [lcg.range(0, (assigned_or_ignored.len() - 1) as i64) as usize]
                    .clone();
                acc.unassign_transaction(&id, None, now_utc())
                    .expect("unassign");
            }
            6 => {
                // Note change (some set, some cleared).
                let id = all_ids[lcg.range(0, (all_ids.len() - 1) as i64) as usize].clone();
                let note = if lcg.next_u64() % 2 == 0 {
                    Some(format!("note-{}", steps))
                } else {
                    None
                };
                acc.set_note(&id, note).expect("set note");
            }
            _ => {
                // Undo (top of stack is always fresh, so it must succeed).
                acc.undo_last().expect("undo must succeed");
            }
        }
        assert_clean(&acc);
        check_envelope_identity(&acc, &initial);
    }

    // ---- unwind everything back to the post-import state ----
    while acc.undo_last().is_ok() {}
    assert!(acc.get_portfolio().view_undo_stack().is_empty());
    assert_eq!(acc.pending_ids().len(), 60);
    for id in acc.pending_ids() {
        assert!(bank_allocs(&acc, id).is_empty(), "tx {id} still allocated");
    }
    // Structural equality with the post-import snapshot (notes may differ:
    // set_note operations intentionally survive the full unwind).
    let mut a: serde_json::Value = serde_json::from_str(&post_import).expect("parse post-import");
    let mut b: serde_json::Value = serde_json::from_str(&snapshot(&acc)).expect("parse final");
    strip_notes(&mut a);
    strip_notes(&mut b);
    assert_eq!(a, b, "fully unwound account differs from post-import state");
    assert_clean(&acc);
    let _ = std::fs::remove_dir_all(&dir);
}
