//! Phase 6a step 0 tests: `UndoSummary` covering all undo kinds
//! (assignment / transfer / adjustment), `Account::backup_before_save`, and
//! the pure `assign::preview_shares` share preview.

use app::assign::{self, AssignError, AssignSpec};
use app::money::Money;
use app::undo::UndoKind;
use app::{Account, AccountError, BackupError};
use chrono::{DateTime, TimeZone, Utc};
use std::path::{Path, PathBuf};

// ---- helpers ---------------------------------------------------------------

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "money_man_phase6a_{}_{}_{}",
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

/// v2 account JSON with caller-supplied `envelopes`, `transactions`,
/// `pending_transaction_ids` and `undo_stack`.
fn v2_account_json(envelopes: &str, transactions: &str, pending: &str, undo_stack: &str) -> String {
    format!(
        r#"{{"schema_version":2,"name":"Test Account","date":"Today","users":{{}},"envelopes":{envelopes},"ignore":{{"id":"system:ignore","name":"Ignore","budget_minor":0,"actual_amount_minor":0,"transaction_ids":[],"allocations":[]}},"transactions":{transactions},"pending_transaction_ids":{pending},"undo_stack":{undo_stack}}}"#
    )
}

fn write_and_open(dir: &Path, json: &str) -> Result<Account, AccountError> {
    let path = dir.join("acc.json");
    std::fs::write(&path, json).expect("write account");
    Account::open(path)
}

fn open_empty_account(dir: &Path) -> Account {
    write_and_open(dir, &v2_account_json("{}", "{}", "[]", "[]")).expect("open empty account")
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

fn fixed_now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2024, 3, 1, 12, 0, 0).unwrap()
}

const TWO_ENVELOPES: &str = r#"{"groceries":{"name":"Groceries","budget_minor":40000,"actual_amount_minor":40000,"transaction_ids":[]},"gas":{"name":"Gas","budget_minor":15000,"actual_amount_minor":15000,"transaction_ids":[]}}"#;

// ---- preview_shares ---------------------------------------------------------

#[test]
fn preview_shares_even_split() {
    let spec = AssignSpec::Even(vec!["a".into(), "b".into()]);
    let shares = assign::preview_shares(&spec, Money::from_minor_units(-4200))
        .expect("even split must preview");
    assert_eq!(
        shares,
        vec![
            ("a".to_string(), Money::from_minor_units(-2100)),
            ("b".to_string(), Money::from_minor_units(-2100)),
        ]
    );
}

#[test]
fn preview_shares_weighted_split() {
    let spec = AssignSpec::Weighted(vec![("food".into(), 2), ("fun".into(), 1)]);
    let shares = assign::preview_shares(&spec, Money::from_minor_units(-900))
        .expect("weighted split must preview");
    assert_eq!(
        shares[0],
        ("food".to_string(), Money::from_minor_units(-600))
    );
    assert_eq!(
        shares[1],
        ("fun".to_string(), Money::from_minor_units(-300))
    );
}

#[test]
fn preview_shares_amounts_exact_and_mismatch() {
    let spec = AssignSpec::Amounts(vec![
        ("a".into(), Money::from_minor_units(-3000)),
        ("b".into(), Money::from_minor_units(-1200)),
    ]);
    let shares = assign::preview_shares(&spec, Money::from_minor_units(-4200))
        .expect("amounts summing exactly must preview");
    assert_eq!(shares.len(), 2);
    assert_eq!(shares[0].1, Money::from_minor_units(-3000));
    assert_eq!(shares[1].1, Money::from_minor_units(-1200));

    // A mismatching spec surfaces AmountsDoNotSum (no mutation involved).
    let bad = AssignSpec::Amounts(vec![("a".into(), Money::from_minor_units(-1))]);
    let err = assign::preview_shares(&bad, Money::from_minor_units(-4200))
        .expect_err("mismatched amounts must fail");
    assert!(matches!(err, AssignError::AmountsDoNotSum { .. }));
}

#[test]
fn preview_shares_ignore_is_empty() {
    let shares = assign::preview_shares(&AssignSpec::Ignore, Money::from_minor_units(-500))
        .expect("ignore must preview");
    assert!(shares.is_empty());
}

#[test]
fn preview_shares_errors_and_signs() {
    // Empty selection is refused.
    let err = assign::preview_shares(&AssignSpec::Even(vec![]), Money::from_minor_units(-100))
        .expect_err("empty selection must fail");
    assert_eq!(err, AssignError::EmptySelection);
    // All-zero weights are refused.
    let err = assign::preview_shares(
        &AssignSpec::Weighted(vec![("a".into(), 0)]),
        Money::from_minor_units(-100),
    )
    .expect_err("zero total weight must fail");
    assert_eq!(err, AssignError::ZeroTotalWeight);
    // Positive amounts preview fine too (signs are not restricted here).
    let shares = assign::preview_shares(
        &AssignSpec::Even(vec!["a".into(), "b".into()]),
        Money::from_minor_units(100),
    )
    .expect("positive even split must preview");
    assert_eq!(shares[0].1, Money::from_minor_units(50));
}

// ---- peek_undo: assignment summaries ---------------------------------------

#[test]
fn peek_undo_summarizes_assignment_and_ignore() {
    let dir = temp_dir("peek_assign");
    let mut acc = open_empty_account(&dir);
    acc.get_portfolio_mut()
        .add_vope("Groceries", Money::ZERO)
        .expect("add envelope");
    acc.add_user("alice", "alice", "Alice").expect("add user");
    let ids = import_lines(
        &mut acc,
        &dir,
        "a.csv",
        &["01/15/2024,MARKET,-42.10", "01/16/2024,SHOP,-5.00"],
    );
    let (id1, id2) = (ids[0].clone(), ids[1].clone());

    acc.assign_transaction_v2(
        &id1,
        AssignSpec::Even(vec!["groceries".into()]),
        Some("alice"),
        None,
        fixed_now(),
    )
    .expect("assign");
    let peek = acc.peek_undo().expect("peek after assign");
    assert_eq!(peek.kind, UndoKind::Assignment);
    assert_eq!(peek.transaction_id, id1);
    assert_eq!(peek.description, "Assigned MARKET $-42.10 to Groceries");
    assert_eq!(peek.date, "2024-01-15");
    assert_eq!(peek.amount, Money::from_minor_units(-4210));
    assert_eq!(peek.state_before, Some(app::portfolio::TxState::Pending));
    assert_eq!(peek.state_after, Some(app::portfolio::TxState::Assigned));
    assert_eq!(
        peek.envelopes_after,
        vec![("Groceries".to_string(), Money::from_minor_units(-4210))]
    );
    assert_eq!(peek.performed_by.as_deref(), Some("alice"));
    assert!(!peek.performed_at.is_empty());

    // Ignoring produces the "Ignored ..." wording and empty allocations.
    acc.assign_transaction_v2(&id2, AssignSpec::Ignore, None, None, fixed_now())
        .expect("ignore");
    let peek = acc.peek_undo().expect("peek after ignore");
    assert_eq!(peek.kind, UndoKind::Assignment);
    assert_eq!(peek.transaction_id, id2);
    assert_eq!(peek.description, "Ignored SHOP $-5.00");
    assert!(peek.envelopes_after.is_empty());
    assert_eq!(peek.performed_by, None);
    let _ = std::fs::remove_dir_all(&dir);
}

// ---- peek_undo: transfer and adjustment summaries --------------------------

#[test]
fn peek_undo_summarizes_transfer() {
    let dir = temp_dir("peek_transfer");
    let mut acc = write_and_open(&dir, &v2_account_json(TWO_ENVELOPES, "{}", "[]", "[]"))
        .expect("open two-envelope account");
    acc.add_user("alice", "alice", "Alice").expect("add user");
    let tx_id = acc
        .transfer_between_envelopes(
            "groceries",
            "gas",
            Money::from_minor_units(2000),
            Some("alice"),
            None,
            fixed_now(),
        )
        .expect("transfer");
    let peek = acc.peek_undo().expect("peek after transfer");
    assert_eq!(peek.kind, UndoKind::Transfer);
    assert_eq!(peek.transaction_id, tx_id);
    assert_eq!(peek.description, "Transfer $20.00 Groceries -> Gas");
    assert_eq!(peek.date, "2024-03-01");
    assert_eq!(peek.amount, Money::from_minor_units(2000));
    // Transfers have no lifecycle state to restore.
    assert_eq!(peek.state_before, None);
    assert_eq!(peek.state_after, None);
    assert_eq!(
        peek.envelopes_after,
        vec![
            ("Groceries".to_string(), Money::from_minor_units(-2000)),
            ("Gas".to_string(), Money::from_minor_units(2000)),
        ]
    );
    assert_eq!(peek.performed_by.as_deref(), Some("alice"));
    assert_eq!(peek.performed_at, "2024-03-01T12:00:00+00:00");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn peek_undo_summarizes_adjustment() {
    let dir = temp_dir("peek_adjust");
    let mut acc = write_and_open(&dir, &v2_account_json(TWO_ENVELOPES, "{}", "[]", "[]"))
        .expect("open two-envelope account");
    let tx_id = acc
        .adjust_envelope_balance(
            "gas",
            Money::from_minor_units(-1000),
            None,
            None,
            fixed_now(),
        )
        .expect("adjustment");
    let peek = acc.peek_undo().expect("peek after adjustment");
    assert_eq!(peek.kind, UndoKind::Adjustment);
    assert_eq!(peek.transaction_id, tx_id);
    assert_eq!(peek.description, "Balance adjustment Gas $-10.00");
    assert_eq!(peek.date, "2024-03-01");
    assert_eq!(peek.amount, Money::from_minor_units(-1000));
    assert_eq!(peek.state_before, None);
    assert_eq!(peek.state_after, None);
    assert_eq!(
        peek.envelopes_after,
        vec![("Gas".to_string(), Money::from_minor_units(-1000))]
    );
    assert_eq!(peek.performed_by, None);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn peek_undo_none_for_placeholder_transfer_entry() {
    let dir = temp_dir("peek_placeholder");
    // A placeholder transfer entry (no transaction_id) cannot be undone, so
    // peek_undo reports nothing rather than a summary.
    let acc = write_and_open(
        &dir,
        &v2_account_json(
            TWO_ENVELOPES,
            "{}",
            "[]",
            r#"[{"kind":"transfer","from_envelope_id":"groceries","to_envelope_id":"gas","amount_minor":1000}]"#,
        ),
    )
    .expect("open account with placeholder entry");
    assert!(acc.peek_undo().is_none());
    let _ = std::fs::remove_dir_all(&dir);
}

// ---- backup_before_save ------------------------------------------------------

#[test]
fn backup_before_save_creates_dated_copy() {
    let dir = temp_dir("backup_create");
    let acc = open_empty_account(&dir); // writes dir/acc.json
    let backup = acc
        .backup_before_save(fixed_now())
        .expect("backup must not error")
        .expect("existing account file must produce a backup");
    assert_eq!(
        backup.file_name().expect("file name"),
        "2024-03-01_acc.json.bak"
    );
    assert_eq!(backup.parent().expect("parent dir"), dir);
    let orig = std::fs::read(dir.join("acc.json")).expect("read original");
    let copy = std::fs::read(&backup).expect("read backup");
    assert_eq!(orig, copy, "backup must be a byte-identical copy");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn backup_before_save_same_day_is_noop_then_next_day_copies() {
    let dir = temp_dir("backup_sameday");
    let acc = open_empty_account(&dir);
    assert!(acc
        .backup_before_save(fixed_now())
        .expect("backup 1")
        .is_some());
    // Same day again: never overwritten, no second file.
    assert!(acc
        .backup_before_save(fixed_now())
        .expect("backup 2")
        .is_none());
    let mut names: Vec<String> = std::fs::read_dir(&dir)
        .expect("read dir")
        .filter_map(|e| e.ok())
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| n.ends_with(".bak"))
        .collect();
    names.sort();
    assert_eq!(names, vec!["2024-03-01_acc.json.bak".to_string()]);
    // Next day: a fresh backup appears alongside the old one.
    let next_day = fixed_now() + chrono::TimeDelta::days(1);
    let third = acc.backup_before_save(next_day).expect("backup 3");
    assert_eq!(
        third.expect("path").file_name().expect("name"),
        "2024-03-02_acc.json.bak"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn backup_before_save_missing_file_is_none() {
    let dir = temp_dir("backup_missing");
    let acc = open_empty_account(&dir);
    std::fs::remove_file(dir.join("acc.json")).expect("remove account file");
    // No account file on disk yet (or ever): nothing to back up, no error.
    assert!(acc
        .backup_before_save(fixed_now())
        .expect("backup must not error")
        .is_none());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn backup_before_save_unwritable_dir_errors() {
    let dir = temp_dir("backup_ro");
    let acc = open_empty_account(&dir);

    #[cfg(unix)]
    fn set_mode(dir: &Path, mode: u32) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(mode))
            .expect("set permissions");
    }

    #[cfg(unix)]
    set_mode(&dir, 0o555);
    // Probe: root ignores permission bits, so verify the directory is truly
    // unwritable before asserting on the failure.
    let probe = dir.join("probe_tmp");
    let writable = std::fs::write(&probe, b"x").is_ok();
    let _ = std::fs::remove_file(&probe);
    #[cfg(unix)]
    set_mode(&dir, 0o755);

    if writable {
        // Elevated privileges: permission-based failure is not testable here.
        let _ = std::fs::remove_dir_all(&dir);
        return;
    }

    #[cfg(unix)]
    set_mode(&dir, 0o555);
    let result = acc.backup_before_save(fixed_now());
    #[cfg(unix)]
    set_mode(&dir, 0o755);

    match result {
        Err(BackupError::Copy { .. }) => {}
        Ok(path) => panic!("expected a Copy error, got Ok({:?})", path),
        Err(other) => panic!("expected a Copy error, got {:?}", other),
    }
    let _ = std::fs::remove_dir_all(&dir);
}
