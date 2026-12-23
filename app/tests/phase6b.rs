//! Phase 6b: the importer reads the bank's raw exports directly — format
//! detection by header name (Simple vs Bank), the Debit/Credit amount rule,
//! the Status skip filter, BOM/CRLF tolerance, and multi-file imports whose
//! overlapping exports converge to the same final state in any order.
//!
//! All fixtures are fabricated under `app/tests/fixtures/` and temp dirs;
//! no real bank file or account is ever touched.

use std::path::{Path, PathBuf};

use app::import::{CsvFormat, ImportError, ImportOptions};
use app::money::Money;
use app::Account;

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join(name)
}

/// Fresh empty v2 account in a private temp dir (never the real data dir).
fn open_empty_account(tag: &str) -> Account {
    let dir: PathBuf = std::env::temp_dir().join(format!(
        "money_man_phase6b_{tag}_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let path = dir.join("acc.json");
    std::fs::write(
        &path,
        r#"{"schema_version":2,"name":"Test Account","date":"Today","users":{},"envelopes":{},"ignore":{"id":"system:ignore","name":"Ignore","budget_minor":0,"actual_amount_minor":0,"transaction_ids":[],"allocations":[]},"transactions":{},"pending_transaction_ids":[],"undo_stack":[]}"#,
    )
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

// ---------------------------------------------------------------------------
// Layout A (9 columns, with Balance)
// ---------------------------------------------------------------------------

#[test]
fn layout_a_is_recognized_as_bank_format() {
    let parsed =
        app::import::parse_bank_csv_path(&fixture("bank_layout_a.csv")).expect("layout A parses");
    assert_eq!(parsed.format, Some(CsvFormat::Bank));
    // 10 data rows: 6 usable, 3 row errors, 1 skipped by status.
    assert_eq!(parsed.rows.len(), 6);
    assert_eq!(parsed.errors.len(), 3);
    assert_eq!(parsed.skipped_by_status, 1);
}

#[test]
fn layout_a_amounts_follow_the_debit_credit_rule() {
    let parsed =
        app::import::parse_bank_csv_path(&fixture("bank_layout_a.csv")).expect("layout A parses");

    // Debit (money out, written positive) becomes the negative absolute value.
    let groceries = &parsed.rows[0];
    assert_eq!(groceries.line, 2);
    assert_eq!(groceries.date.to_string(), "2024-01-15");
    assert_eq!(groceries.description, "Groceries Store Purchase");
    assert_eq!(groceries.amount, Money::from_minor_units(-8525));

    // Credit (money in) is the positive absolute value.
    let payroll = &parsed.rows[1];
    assert_eq!(payroll.amount, Money::from_minor_units(142251));
    assert_eq!(payroll.date.to_string(), "2024-01-16");

    // Sub-dollar credit without a leading zero (Phase 6a-fix).
    let interest = &parsed.rows[2];
    assert_eq!(interest.amount, Money::from_minor_units(11));
    assert_eq!(interest.date.to_string(), "2024-01-17");

    // Quoted thousands separator.
    let home = &parsed.rows[3];
    assert_eq!(home.amount, Money::from_minor_units(-123456));
    assert_eq!(home.date.to_string(), "2024-01-18");

    // Non-zero-padded post date.
    let online = &parsed.rows[4];
    assert_eq!(online.date.to_string(), "2024-09-02");
    assert_eq!(online.amount, Money::from_minor_units(-1999));

    // A stray negative value in Debit still means money going out.
    let coffee = &parsed.rows[5];
    assert_eq!(coffee.amount, Money::from_minor_units(-50));
    assert_eq!(coffee.date.to_string(), "2024-09-06");
}

#[test]
fn layout_a_bad_rows_are_row_errors_and_never_abort_the_file() {
    let parsed =
        app::import::parse_bank_csv_path(&fixture("bank_layout_a.csv")).expect("layout A parses");

    // Empty Debit AND Credit -> "no amount" (line 8), never coerced to zero.
    // Both filled -> "both debit and credit set" (line 9).
    // Debit "-" -> rejected by Money::parse, not treated as empty (line 11).
    let messages: Vec<&str> = parsed.errors.iter().map(|e| e.message.as_str()).collect();
    let lines: Vec<u64> = parsed.errors.iter().map(|e| e.line).collect();
    assert_eq!(lines, vec![8, 9, 11]);
    assert!(
        messages.iter().any(|m| m.contains("no amount")),
        "{messages:?}"
    );
    assert!(
        messages
            .iter()
            .any(|m| m.contains("both debit and credit set")),
        "{messages:?}"
    );
    assert!(
        messages
            .iter()
            .any(|m| m.contains("invalid amount") && m.contains('-')),
        "{messages:?}"
    );
    // The Pending row (line 7) is skipped, NOT an error.
    assert_eq!(parsed.skipped_by_status, 1);
}

// ---------------------------------------------------------------------------
// Layout B (8 columns, no Balance)
// ---------------------------------------------------------------------------

#[test]
fn layout_b_is_recognized_without_a_balance_column() {
    let parsed =
        app::import::parse_bank_csv_path(&fixture("bank_layout_b.csv")).expect("layout B parses");
    assert_eq!(parsed.format, Some(CsvFormat::Bank));
    assert_eq!(parsed.rows.len(), 4);
    assert!(parsed.errors.is_empty());
    assert_eq!(parsed.skipped_by_status, 0);
    let amounts: Vec<i64> = parsed.rows.iter().map(|r| r.amount.minor_units()).collect();
    assert_eq!(amounts, vec![-8525, 142251, 11, -1999]);
}

// ---------------------------------------------------------------------------
// Format detection
// ---------------------------------------------------------------------------

#[test]
fn unrecognized_header_reports_found_names_and_supported_layouts() {
    let csv = "Foo,Bar,Baz\n1,2,3\n";
    let err = app::import::parse_csv_auto(std::io::Cursor::new(csv), &ImportOptions::default())
        .expect_err("junk header must be rejected");
    match &err {
        ImportError::UnrecognizedFormat { found } => {
            assert_eq!(
                found,
                &vec!["foo".to_string(), "bar".to_string(), "baz".to_string()]
            );
        }
        other => panic!("expected UnrecognizedFormat, got {other:?}"),
    }
    // Display lists the found names AND both supported layouts.
    let msg = err.to_string();
    assert!(msg.contains("\"foo\""), "{msg}");
    assert!(msg.contains("Date,Description,Amount"), "{msg}");
    assert!(msg.contains("Post Date,Description,Debit,Credit"), "{msg}");
}

#[test]
fn empty_file_is_unrecognized_format_with_no_names() {
    let err = app::import::parse_csv_auto(std::io::Cursor::new(""), &ImportOptions::default())
        .expect_err("empty file has no header");
    match &err {
        ImportError::UnrecognizedFormat { found } => assert!(found.is_empty()),
        other => panic!("expected UnrecognizedFormat, got {other:?}"),
    }
    assert!(err.to_string().contains("empty"), "{err}");
}

#[test]
fn columns_are_found_by_name_not_position() {
    // Same bank columns, shuffled order + extra unknown column.
    let csv = "\
Balance,Debit,Extra Unknown,Classification,Credit,Post Date,Status,Description,Account Number
500.00,85.25,junk,GROCERY,,01/15/2024,Posted,Groceries Store Purchase,1234567890
";
    let parsed = app::import::parse_csv_auto(std::io::Cursor::new(csv), &ImportOptions::default())
        .expect("shuffled bank header recognized");
    assert_eq!(parsed.format, Some(CsvFormat::Bank));
    assert_eq!(parsed.rows.len(), 1);
    let row = &parsed.rows[0];
    assert_eq!(row.description, "Groceries Store Purchase");
    assert_eq!(row.date.to_string(), "2024-01-15");
    assert_eq!(row.amount, Money::from_minor_units(-8525));
}

#[test]
fn bom_and_crlf_variants_parse_identically() {
    let plain = std::fs::read_to_string(fixture("bank_layout_a.csv")).expect("read fixture");
    let baseline = app::import::parse_csv_auto(
        std::io::Cursor::new(plain.clone()),
        &ImportOptions::default(),
    )
    .expect("plain parses");

    // CRLF line endings.
    let crlf = plain.replace('\n', "\r\n");
    let parsed_crlf =
        app::import::parse_csv_auto(std::io::Cursor::new(crlf), &ImportOptions::default())
            .expect("CRLF parses");
    assert_eq!(parsed_crlf, baseline);

    // UTF-8 BOM before the header.
    let bom = format!("\u{FEFF}{plain}");
    let parsed_bom =
        app::import::parse_csv_auto(std::io::Cursor::new(bom), &ImportOptions::default())
            .expect("BOM parses");
    assert_eq!(parsed_bom, baseline);

    // Both at once.
    let both = format!("\u{FEFF}{}", plain.replace('\n', "\r\n"));
    let parsed_both =
        app::import::parse_csv_auto(std::io::Cursor::new(both), &ImportOptions::default())
            .expect("BOM+CRLF parses");
    assert_eq!(parsed_both, baseline);
}

// ---------------------------------------------------------------------------
// Status filter
// ---------------------------------------------------------------------------

#[test]
fn status_skip_is_case_insensitive_and_never_imported() {
    let csv = "\
Account Number,Post Date,Description,Debit,Credit,Status
1,01/15/2024,Pending Charge,5.00,,pending
1,01/16/2024,Upper Case Pending,6.00,,PENDING
1,01/17/2024,Posted Charge,7.00,,Posted
";
    let parsed = app::import::parse_csv_auto(std::io::Cursor::new(csv), &ImportOptions::default())
        .expect("parses");
    assert_eq!(parsed.skipped_by_status, 2);
    assert_eq!(parsed.rows.len(), 1);
    assert_eq!(parsed.rows[0].description, "Posted Charge");

    // A custom skip list replaces the default.
    let parsed2 = app::import::parse_csv_auto(
        std::io::Cursor::new(csv),
        &ImportOptions {
            skip_status: vec!["posted".to_string()],
        },
    )
    .expect("parses");
    assert_eq!(parsed2.skipped_by_status, 1);
    assert_eq!(parsed2.rows.len(), 2);
}

#[test]
fn rows_may_have_extra_or_missing_trailing_fields() {
    let csv = "\
Account Number,Post Date,Description,Debit,Credit,Status
1,01/15/2024,Short Row,5.00,,
1,01/16/2024,Extra Fields,6.00,,Posted,junk,more
";
    let parsed = app::import::parse_csv_auto(std::io::Cursor::new(csv), &ImportOptions::default())
        .expect("parses");
    // Row 1 lacks the Status cell entirely: not skipped, still imported.
    // Row 2 has extra trailing fields: ignored.
    assert_eq!(parsed.rows.len(), 2);
    assert_eq!(parsed.skipped_by_status, 0);
    assert!(parsed.errors.is_empty());
}

#[test]
fn row_too_short_for_bank_columns_is_a_row_error() {
    let csv = "\
Account Number,Post Date,Description,Debit,Credit,Status
1,01/15/2024
1,01/16/2024,Good Row,5.00,,Posted
";
    let parsed = app::import::parse_csv_auto(std::io::Cursor::new(csv), &ImportOptions::default())
        .expect("parses");
    assert_eq!(parsed.rows.len(), 1);
    assert_eq!(parsed.errors.len(), 1);
    assert_eq!(parsed.errors[0].line, 2);
    assert!(
        parsed.errors[0].message.contains("too short"),
        "{}",
        parsed.errors[0]
    );
}

// ---------------------------------------------------------------------------
// Simple format behavior is unchanged
// ---------------------------------------------------------------------------

#[test]
fn simple_format_via_auto_matches_the_legacy_parser() {
    let csv = std::fs::read_to_string(fixture("bank_sample.csv")).expect("read fixture");
    let legacy = app::import::parse_bank_csv(std::io::Cursor::new(csv.clone()));
    let auto = app::import::parse_csv_auto(std::io::Cursor::new(csv), &ImportOptions::default())
        .expect("simple header recognized");
    assert_eq!(auto.format, Some(CsvFormat::Simple));
    assert_eq!(auto.rows, legacy.rows);
    assert_eq!(auto.errors, legacy.errors);
    assert_eq!(auto.skipped_by_status, 0);
}

// ---------------------------------------------------------------------------
// End-to-end import of a bank file
// ---------------------------------------------------------------------------

#[test]
fn importing_layout_a_populates_pending_queue_and_is_clean() {
    let mut acc = open_empty_account("import_a");

    let report = acc
        .import_csv(&fixture("bank_layout_a.csv"))
        .expect("bank import");
    assert_eq!(report.rows_read, 10);
    assert_eq!(report.imported, 6);
    assert_eq!(report.already_known, 0);
    assert_eq!(report.duplicate_in_file, 0);
    assert_eq!(report.skipped_by_status, 1);
    assert_eq!(report.row_errors.len(), 3);
    assert_eq!(acc.pending_ids().len(), 6);
    assert_clean(&acc);
}

// ---------------------------------------------------------------------------
// Multi-file import (Phase 6b step 2)
// ---------------------------------------------------------------------------

/// Writes `text` to `<temp>/<name>` and returns the path.
fn write_csv_in(dir: &Path, name: &str, text: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, text).expect("write csv");
    path
}

/// One bank-format data row: `Post Date,Description,Debit,Credit,Status`.
fn bank_row(date: &str, desc: &str, debit: &str, credit: &str) -> String {
    format!("{date},{desc},{debit},{credit},Posted\n")
}

const BANK_HEADER: &str = "Post Date,Description,Debit,Credit,Status\n";

/// Six rows shared by both exports (fingerprint-identical in either file),
/// including a sub-dollar credit, a quoted thousands separator and a
/// non-padded date.
fn shared_rows() -> Vec<String> {
    vec![
        bank_row("01/10/2024", "Shared One", "10.10", ""),
        bank_row("01/11/2024", "Shared Two", "", "20.20"),
        bank_row("01/12/2024", "Shared Three", "", ".11"),
        bank_row("01/13/2024", "Shared Four", "\"1,234.56\"", ""),
        bank_row("01/14/2024", "Shared Five", "", "5.00"),
        bank_row("9/2/2024", "Shared Six", ".50", ""),
    ]
}

#[test]
fn import_csv_files_processes_files_in_name_order() {
    let dir = std::env::temp_dir().join(format!(
        "money_man_phase6b_order_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let mut acc = open_empty_account("order");

    let z = write_csv_in(
        &dir,
        "z_last.csv",
        &format!(
            "{BANK_HEADER}{}",
            bank_row("01/10/2024", "Z Row", "1.00", "")
        ),
    );
    let a = write_csv_in(
        &dir,
        "a_first.csv",
        &format!(
            "{BANK_HEADER}{}",
            bank_row("01/11/2024", "A Row", "2.00", "")
        ),
    );
    // Passed in reverse-name order on purpose.
    let report = acc.import_csv_files(&[z, a], &ImportOptions::default());

    let names: Vec<&str> = report.files.iter().map(|f| f.file_name.as_str()).collect();
    assert_eq!(names, vec!["a_first.csv", "z_last.csv"]);
    assert_eq!(report.totals.files_ok, 2);
    assert_eq!(report.totals.imported, 2);
    assert_eq!(acc.pending_ids().len(), 2);
    assert_clean(&acc);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn overlapping_exports_converge_in_either_order() {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir_a = std::env::temp_dir().join(format!("money_man_phase6b_overlap_a_{stamp}"));
    let dir_b = std::env::temp_dir().join(format!("money_man_phase6b_overlap_b_{stamp}"));
    for dir in [&dir_a, &dir_b] {
        let _ = std::fs::remove_dir_all(dir);
        std::fs::create_dir_all(dir).expect("create temp dir");
    }

    // Export A: 6 shared rows + 2 unique; export B: the same 6 + 2 others.
    let mut text_a = String::from(BANK_HEADER);
    text_a.push_str(&shared_rows().join(""));
    text_a.push_str(&bank_row("01/15/2024", "A Only One", "7.00", ""));
    text_a.push_str(&bank_row("01/16/2024", "A Only Two", "", "8.00"));
    let path_a = write_csv_in(&dir_a, "export_a.csv", &text_a);

    let mut text_b = String::from(BANK_HEADER);
    text_b.push_str(&shared_rows().join(""));
    text_b.push_str(&bank_row("01/17/2024", "B Only One", "9.00", ""));
    text_b.push_str("9/3/2024,B Only Two,,.07,Posted\n");
    let path_b = write_csv_in(&dir_b, "export_b.csv", &text_b);

    // Order 1: A then B.
    let mut acc1 = open_empty_account("overlap1");
    let report1 =
        acc1.import_csv_files(&[path_a.clone(), path_b.clone()], &ImportOptions::default());
    assert_eq!(report1.totals.files_ok, 2);
    assert_eq!(report1.totals.imported, 10); // all unique rows
    assert_eq!(report1.totals.already_known, 6); // the shared rows, once
    assert_eq!(report1.totals.row_errors, 0);
    assert_eq!(report1.totals.skipped_by_status, 0);
    // Re-importing export B: everything in it is now already known.
    let report1b = acc1.import_csv_files(std::slice::from_ref(&path_b), &ImportOptions::default());
    assert_eq!(report1b.totals.already_known, 8); // 6 shared + 2 B-unique now known
    assert_eq!(report1b.totals.imported, 0);
    acc1.save().expect("save");
    let json1 = std::fs::read(acc1.get_path()).expect("read account json");

    // Order 2: B then A, into a fresh account.
    let mut acc2 = open_empty_account("overlap2");
    let report2 =
        acc2.import_csv_files(&[path_b.clone(), path_a.clone()], &ImportOptions::default());
    assert_eq!(report2.totals.imported, 10);
    assert_eq!(report2.totals.already_known, 6);
    acc2.save().expect("save");
    let json2 = std::fs::read(acc2.get_path()).expect("read account json");

    // Same final state regardless of order.
    assert_eq!(json1, json2);
    assert_eq!(acc1.pending_ids(), acc2.pending_ids());
    // Pending queue oldest-first by (date, id) and validation-clean.
    assert_clean(&acc1);
    // Pending queue oldest-first by (date, id): dates never decrease.
    let ids = acc1.pending_ids().to_vec();
    assert_eq!(ids.len(), 10);
    let dates: Vec<String> = ids
        .iter()
        .map(|id| acc1.get_transaction(id).expect("exists").date().to_string())
        .collect();
    let mut sorted_dates = dates.clone();
    sorted_dates.sort();
    assert_eq!(dates, sorted_dates);

    let _ = std::fs::remove_dir_all(&dir_a);
    let _ = std::fs::remove_dir_all(&dir_b);
}

#[test]
fn failed_file_changes_nothing_and_others_continue() {
    let dir = std::env::temp_dir().join(format!(
        "money_man_phase6b_failed_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let mut acc = open_empty_account("failed");

    let missing = dir.join("does_not_exist.csv");
    let junk = write_csv_in(&dir, "junk.csv", "Foo,Bar\n1,2\n");
    let good = fixture("bank_layout_b.csv");

    let report = acc.import_csv_files(&[missing, junk, good], &ImportOptions::default());
    assert_eq!(report.totals.files_failed, 2);
    assert_eq!(report.totals.files_ok, 1);
    // The good file still imported fully.
    assert_eq!(report.totals.imported, 4);
    assert_eq!(acc.pending_ids().len(), 4);
    assert_clean(&acc);
    // Failure records carry the file names and readable errors.
    let failed: Vec<&str> = report
        .files
        .iter()
        .filter(|f| f.result.is_err())
        .map(|f| f.file_name.as_str())
        .collect();
    assert_eq!(failed, vec!["does_not_exist.csv", "junk.csv"]);
    for f in &report.files {
        if let Err(e) = &f.result {
            assert!(!e.to_string().is_empty());
        }
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn import_csv_files_and_save_saves_only_when_something_was_imported() {
    let dir = std::env::temp_dir().join(format!(
        "money_man_phase6b_save_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let mut acc = open_empty_account("save");

    let good = fixture("bank_layout_b.csv");
    acc.import_csv(&good).expect("first import");
    let bytes_before = std::fs::read(acc.get_path()).expect("read account");

    // Re-importing everything: 0 new rows -> no save, file untouched.
    let report = acc
        .import_csv_files_and_save(std::slice::from_ref(&good), &ImportOptions::default())
        .expect("re-import");
    assert_eq!(report.totals.imported, 0);
    assert_eq!(report.totals.already_known, 4);
    let bytes_after = std::fs::read(acc.get_path()).expect("read account");
    assert_eq!(bytes_before, bytes_after);

    // One new row -> exactly one save, file updated.
    let fresh = write_csv_in(
        &dir,
        "fresh.csv",
        &format!(
            "{BANK_HEADER}{}",
            bank_row("02/01/2024", "Brand New", "3.00", "")
        ),
    );
    let report2 = acc
        .import_csv_files_and_save(&[fresh], &ImportOptions::default())
        .expect("fresh import");
    assert_eq!(report2.totals.imported, 1);
    let bytes_final = std::fs::read(acc.get_path()).expect("read account");
    assert_ne!(bytes_before, bytes_final);
    assert_eq!(acc.pending_ids().len(), 5);
    assert_clean(&acc);

    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// Equivalence with the old Python-script output (Phase 6b step 3)
// ---------------------------------------------------------------------------

/// The same four transactions as `bank_layout_a.csv`, written the way the
/// old Python script did: Debit negated ("-value"), Credit verbatim.
const SIMPLE_EQUIVALENT_CSV: &str = "\
Date,Description,Amount
01/15/2024,Groceries Store Purchase,-85.25
01/16/2024,Employer Payroll Deposit,1422.51
01/17/2024,Interest Payment,.11
9/2/2024,Online Store Purchase,-19.99
";

#[test]
fn bank_export_matches_simple_file_from_the_old_script() {
    let mut acc_bank = open_empty_account("equiv_bank");
    let mut acc_simple = open_empty_account("equiv_simple");
    acc_bank
        .import_csv(&fixture("bank_layout_a.csv"))
        .expect("bank import");
    acc_simple
        .import_csv_reader(std::io::Cursor::new(SIMPLE_EQUIVALENT_CSV))
        .expect("simple import");

    // The simple file's 4 transactions all exist in the bank import with
    // identical fingerprint ids, amounts and dates.
    let bank_ids = acc_bank.pending_ids().to_vec();
    let simple_ids = acc_simple.pending_ids().to_vec();
    assert_eq!(simple_ids.len(), 4);
    assert_eq!(bank_ids.len(), 6); // 4 + the two extra clean layout-A rows

    let expected: &[(&str, i64)] = &[
        ("Groceries Store Purchase", -8525),
        ("Employer Payroll Deposit", 142251),
        ("Interest Payment", 11),
        ("Online Store Purchase", -1999),
    ];
    for (desc, minor) in expected {
        let date = match *desc {
            "Groceries Store Purchase" => "2024-01-15",
            "Employer Payroll Deposit" => "2024-01-16",
            "Interest Payment" => "2024-01-17",
            _ => "2024-09-02",
        };
        let id = app::fingerprint::transaction_id(
            chrono::NaiveDate::parse_from_str(date, "%Y-%m-%d").expect("valid date"),
            desc,
            app::money::Money::from_minor_units(*minor),
        );
        // Identical fingerprint ids in both accounts.
        assert!(bank_ids.contains(&id), "bank import missing {id}");
        assert!(simple_ids.contains(&id), "simple import missing {id}");
        let t_bank = acc_bank.get_transaction(&id).expect("bank tx");
        let t_simple = acc_simple.get_transaction(&id).expect("simple tx");
        assert_eq!(t_bank.amount(), t_simple.amount());
        assert_eq!(t_bank.amount().minor_units(), *minor);
        assert_eq!(t_bank.date(), t_simple.date());
    }
    assert_clean(&acc_bank);
    assert_clean(&acc_simple);
}

#[test]
fn layout_a_and_layout_b_with_same_transactions_give_same_ids() {
    let mut acc_a = open_empty_account("ids_a");
    let mut acc_b = open_empty_account("ids_b");
    acc_a
        .import_csv(&fixture("bank_layout_a.csv"))
        .expect("layout A import");
    acc_b
        .import_csv(&fixture("bank_layout_b.csv"))
        .expect("layout B import");

    // Layout B holds four of layout A's transactions: same ids, amounts, dates.
    let a_ids = acc_a.pending_ids().to_vec();
    let b_ids = acc_b.pending_ids().to_vec();
    assert_eq!(b_ids.len(), 4);
    for id in &b_ids {
        assert!(a_ids.contains(id), "layout A missing {id}");
        let ta = acc_a.get_transaction(id).expect("tx in A");
        let tb = acc_b.get_transaction(id).expect("tx in B");
        assert_eq!(ta.amount(), tb.amount());
        assert_eq!(ta.date(), tb.date());
        assert_eq!(ta.description(), tb.description());
    }
    assert_clean(&acc_a);
    assert_clean(&acc_b);
}

#[test]
fn simple_format_import_report_is_unchanged() {
    // bank_sample.csv: 8 data rows, 4 usable, 4 row errors (pinned by phase3).
    let mut acc = open_empty_account("simple_report");
    let report = acc.import_csv(&fixture("bank_sample.csv")).expect("import");
    assert_eq!(report.rows_read, 8);
    assert_eq!(report.imported, 4);
    assert_eq!(report.already_known, 0);
    assert_eq!(report.duplicate_in_file, 0);
    assert_eq!(report.skipped_by_status, 0);
    assert_eq!(report.row_errors.len(), 4);
    // Every data row lands in exactly one bucket.
    assert_eq!(
        report.rows_read,
        report.imported
            + report.already_known
            + report.duplicate_in_file
            + report.skipped_by_status
            + report.row_errors.len()
    );
    assert_clean(&acc);
}
