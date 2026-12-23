//! Phase 3c tests — archive migration (opening balance + archive mode).
//!
//! Safety rules (enforced throughout):
//! * Sanitized fixtures and temp dirs only — never the live account file or
//!   any `*.bak`.
//! * Temp files live under `/tmp/moneyman_phase3c_*` and are removed.

use std::path::PathBuf;

use app::assign::AssignSpec;
use app::legacy::LegacyAccount;
use app::migration::{
    migrate_legacy_file_with_options, HistoryMode, MigrationOptions, MigrationReport,
};
use app::money::Money;
use app::transaction::Transaction;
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
    let envelopes = format!(
        "{{{},{}}}",
        envelope_json("groceries", "Groceries", 40000, 5000),
        envelope_json("zero", "Zero", 1000, 0)
    );
    let mut acc = open_account(&dir, &envelopes);
    acc.save().expect("save");
    let reopened = Account::open(dir.join("acc.json")).expect("reopen");
    let vopes = reopened.get_portfolio().view_vopes();
    assert_eq!(
        vopes
            .get("groceries")
            .expect("groceries")
            .opening_balance_minor,
        Money::from_minor_units(5000)
    );
    assert_eq!(
        vopes.get("zero").expect("zero").opening_balance_minor,
        Money::ZERO
    );
    let _ = std::fs::remove_dir_all(&dir);
}

// ---- Step 2: archive migration ------------------------------------------

/// The sanitized legacy fixture used by the migration tests.
fn fixture_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/legacy_acc.json")
}

/// The committed expected output of a preserve-mode migration of the fixture.
fn expected_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/migrated_fixture_expected.json")
}

/// Copies the sanitized fixture into a fresh temp directory, migrates it with
/// the given history mode, and returns (dir, source, destination, report).
fn migrate_fixture_with(
    tag: &str,
    history: HistoryMode,
) -> (PathBuf, PathBuf, PathBuf, MigrationReport) {
    let dir = temp_dir(tag);
    let src = dir.join("legacy_acc.json");
    std::fs::copy(fixture_path(), &src).expect("copy fixture");
    let dst = dir.join("migrated_acc.json");
    let report = migrate_legacy_file_with_options(
        &src,
        &dst,
        MigrationOptions {
            overwrite: false,
            history,
        },
    )
    .unwrap_or_else(|e| panic!("migrate_fixture_with({tag}, {history:?}) failed: {e}"));
    (dir, src, dst, report)
}

/// Archive mode: every canonical transaction is archived to the ignore bucket
/// with zero allocations, every envelope ends up with zero transaction ids,
/// and every archived id is known to the reopened portfolio.
#[test]
fn archive_mode_archives_every_transaction_with_zero_allocations() {
    let (dir, _src, dst, report) = migrate_fixture_with("archive_zeros", HistoryMode::Archive);
    assert_eq!(report.history_mode, HistoryMode::Archive);

    let acc = Account::open(dst).expect("open migrated");
    let port = acc.get_portfolio();

    let mut tx_count = 0;
    for (id, t) in port.view_transactions() {
        tx_count += 1;
        match t {
            Transaction::Bank(b) => assert!(
                b.allocations.is_empty(),
                "transaction {id} has allocations: {:?}",
                b.allocations
            ),
            Transaction::EnvelopeTransfer(_) => {
                panic!("unexpected envelope transfer in archive migration")
            }
            Transaction::BalanceAdjustment(_) => {
                panic!("unexpected balance adjustment in archive migration")
            }
        }
        assert!(
            port.contains_transaction(id),
            "transaction {id} is not known"
        );
    }
    assert_eq!(tx_count, report.canonical_transactions_created);

    for (id, env) in port.view_vopes() {
        assert!(
            env.transaction_ids.is_empty(),
            "envelope {id} has transaction ids: {:?}",
            env.transaction_ids
        );
    }

    let ignore = port.view_ignore();
    for id in port.view_transactions().keys() {
        assert!(
            ignore.transaction_ids.iter().any(|t| t == id),
            "ignore bucket is missing archived transaction {id}"
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// Archive mode: budgets and balances are carried over verbatim, and each
/// envelope's opening balance equals its stored actual amount (the balance
/// identity `actual == opening + allocations` holds with zero allocations).
#[test]
fn archive_mode_preserves_balances_and_budgets_verbatim() {
    let (dir, src, dst, _report) = migrate_fixture_with("archive_verbatim", HistoryMode::Archive);

    let legacy_raw = std::fs::read(&src).expect("read legacy fixture");
    let legacy: LegacyAccount = serde_json::from_slice(&legacy_raw).expect("parse legacy");

    let acc = Account::open(dst).expect("open migrated");
    let port = acc.get_portfolio();

    for legacy_vope in &legacy.port.envelopes {
        let expected_budget =
            Money::from_f64_rounded(legacy_vope.budget.amount).expect("convert budget");
        let expected_actual =
            Money::from_f64_rounded(legacy_vope.actual_amount.amount).expect("convert actual");
        let env = port
            .view_vopes()
            .values()
            .find(|e| e.name == legacy_vope.name)
            .unwrap_or_else(|| panic!("missing migrated envelope {}", legacy_vope.name));
        assert_eq!(
            env.budget, expected_budget,
            "budget mismatch for {}",
            legacy_vope.name
        );
        assert_eq!(
            env.actual_amount, expected_actual,
            "actual mismatch for {}",
            legacy_vope.name
        );
        assert_eq!(
            env.opening_balance_minor, expected_actual,
            "opening balance != stored actual for {}",
            legacy_vope.name
        );
    }

    assert_balance_identity(&acc, "archive migrated");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Archive mode: the migrated file reopens cleanly, survives a save/open round
/// trip, and stays clean.
#[test]
fn archive_mode_reopens_clean_and_round_trips_through_save() {
    let (dir, _src, dst, _report) = migrate_fixture_with("archive_roundtrip", HistoryMode::Archive);

    let mut acc = Account::open(dst.clone()).expect("open migrated");
    let vreport = app::validation::validate_account(&acc);
    assert!(
        vreport.is_clean(),
        "archive migrated file is not clean: {vreport}"
    );

    let resaved = dir.join("resaved_acc.json");
    acc.save_as(&resaved).expect("save_as");
    let reopened = Account::open(resaved).expect("reopen resaved");
    let vreport2 = app::validation::validate_account(&reopened);
    assert!(
        vreport2.is_clean(),
        "resaved archive file is not clean: {vreport2}"
    );

    assert_eq!(
        acc.get_portfolio().view_vopes().len(),
        reopened.get_portfolio().view_vopes().len()
    );
    assert_eq!(
        acc.get_portfolio().view_transactions().len(),
        reopened.get_portfolio().view_transactions().len()
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// The options struct defaults to preserve mode, and an explicit preserve-mode
/// migration reproduces the committed expected fixture byte for byte.
#[test]
fn default_options_use_preserve_mode_and_match_expected_fixture() {
    assert_eq!(HistoryMode::default(), HistoryMode::Preserve);
    assert_eq!(MigrationOptions::default().history, HistoryMode::Preserve);

    let (dir, _src, dst, report) = migrate_fixture_with("archive_preserve", HistoryMode::Preserve);
    assert_eq!(report.history_mode, HistoryMode::Preserve);
    let expected = std::fs::read(expected_path()).expect("read expected fixture");
    assert_eq!(std::fs::read(&dst).expect("read migrated"), expected);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The archive report carries the headline counts, a date range, a per-envelope
/// table sorted by id, and totals that equal the sum over that table. Its
/// default render never leaks transaction descriptions.
#[test]
fn archive_report_has_counts_date_range_and_totals() {
    let (dir, _src, _dst, report) = migrate_fixture_with("archive_report", HistoryMode::Archive);

    assert_eq!(report.legacy_transaction_occurrences, 12);
    assert_eq!(report.canonical_transactions_created, 11);
    assert_eq!(report.duplicate_copies_merged, 1);
    assert!(report.archived_date_min.is_some());
    assert!(report.archived_date_max.is_some());

    let ids: Vec<&str> = report
        .archive_envelopes
        .iter()
        .map(|r| r.vope_id.as_str())
        .collect();
    let mut sorted = ids.clone();
    sorted.sort_unstable();
    assert_eq!(ids, sorted, "archive envelope table is not sorted by id");

    let budget_sum: i64 = report
        .archive_envelopes
        .iter()
        .map(|r| r.budget_minor)
        .sum();
    let balance_sum: i64 = report
        .archive_envelopes
        .iter()
        .map(|r| r.opening_balance_minor)
        .sum();
    assert_eq!(report.archive_budget_total_minor, budget_sum);
    assert_eq!(report.archive_balance_total_minor, balance_sum);

    let out = report.render(false);
    assert!(out.contains("archive mode"), "got:\n{out}");
    assert!(out.contains("archived date range"), "got:\n{out}");
    for desc in ["Fixture Market", "Fixture Fuel", "Split Vendor Co"] {
        assert!(
            !out.contains(desc),
            "archive render leaked {desc:?}:\n{out}"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

// ---- Step 3: CSV dry-run check ------------------------------------------

/// Writes a small sanitized legacy fixture (single envelope, one description
/// containing a literal `&amp;`) into `dir` and returns its path.
fn write_check_fixture(dir: &std::path::Path) -> PathBuf {
    let json = r#"{
  "port": {
    "envelopes": [
      {
        "name": "Alpha",
        "budget": { "amount": 100.0 },
        "actual_amount": { "amount": -35.0 },
        "transactions": [
          "2023-01-05 | Alpha Market | $-10.00",
          "2023-01-06 | Tom's Hardware &amp; Co | $-20.00",
          "2023-01-07 | Beta Fuel | $-5.00"
        ]
      }
    ],
    "ignored": { "name": "Ignore", "budget": { "amount": 0.0 }, "actual_amount": { "amount": 0.0 }, "transactions": [] },
    "budgeted": { "amount": 100.0 },
    "holdings": { "amount": -35.0 }
  },
  "name": "CheckCsvTest",
  "date": "Today",
  "path": "/tmp/moneyman-fixture/acc.json"
}"#;
    let path = dir.join("legacy_check.json");
    std::fs::write(&path, json).expect("write legacy fixture");
    path
}

/// Dry-run CSV classification: copied fixture rows (one with extra internal
/// spaces, one with a literal `&amp;`) are already known; two genuinely new
/// rows are new; none are possibly-missed (they post-date the newest archived
/// transaction). A real import then leaves exactly the 2 new rows pending
/// oldest-first, validation stays clean, and a second import adds nothing.
#[test]
fn check_csv_classifies_copied_rows_known_and_new_rows_new() {
    let dir = temp_dir("check_csv");
    let src = write_check_fixture(&dir);
    let dst = dir.join("migrated_acc.json");
    migrate_legacy_file_with_options(
        &src,
        &dst,
        MigrationOptions {
            overwrite: false,
            history: HistoryMode::Archive,
        },
    )
    .expect("migrate archive fixture");

    // 3 copied fixture rows (extra spaces on one, literal `&amp;` on another)
    // plus 2 genuinely new rows dated after the newest archived date.
    let csv_path = dir.join("check.csv");
    std::fs::write(
        &csv_path,
        "Date,Description,Amount\n\
         01/05/2023,Alpha Market,-10.00\n\
         01/06/2023,Tom's Hardware &amp; Co,-20.00\n\
         01/07/2023,Beta   Fuel,-5.00\n\
         01/08/2023,Gamma Store,-7.00\n\
         01/09/2023,Delta Cafe,-3.00\n",
    )
    .expect("write csv");

    let mut acc = Account::open(dst.clone()).expect("open migrated");

    // Dry-run classification (does not mutate or save).
    let check = app::migration::check_csv_dry_run(&acc, &csv_path).expect("dry run");
    assert_eq!(check.rows_read, 5);
    assert_eq!(check.row_errors, 0);
    assert_eq!(check.already_known, 3, "copied rows should be known");
    assert_eq!(check.new, 2, "only the two new rows are new");
    assert_eq!(check.new_date_min.as_deref(), Some("2023-01-08"));
    assert_eq!(check.new_date_max.as_deref(), Some("2023-01-09"));
    assert_eq!(check.possibly_missed, 0, "new rows post-date the archive");
    assert_eq!(acc.pending_ids().len(), 0, "dry run must not mutate");

    // Real import: exactly the 2 new rows land in the pending queue,
    // oldest-first.
    let report = acc.import_csv(&csv_path).expect("import");
    assert_eq!(report.imported, 2);
    assert_eq!(report.already_known, 3);
    let pending = acc.pending_ids();
    assert_eq!(pending.len(), 2);
    let first = acc
        .get_transaction(pending[0].as_str())
        .expect("pending tx")
        .description();
    let second = acc
        .get_transaction(pending[1].as_str())
        .expect("pending tx")
        .description();
    assert_eq!(first, "Gamma Store", "oldest pending first");
    assert_eq!(second, "Delta Cafe");

    let vreport = app::validation::validate_account(&acc);
    assert!(vreport.is_clean(), "after import: {vreport}");

    // A second import of the same file adds nothing (everything is known).
    let report2 = acc.import_csv(&csv_path).expect("re-import");
    assert_eq!(report2.imported, 0);
    assert_eq!(acc.pending_ids().len(), 2);

    let _ = std::fs::remove_dir_all(&dir);
}
