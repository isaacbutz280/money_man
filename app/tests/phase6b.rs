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
    let parsed = app::import::parse_bank_csv_path(&fixture("bank_layout_a.csv"))
        .expect("layout A parses");
    assert_eq!(parsed.format, Some(CsvFormat::Bank));
    // 10 data rows: 6 usable, 3 row errors, 1 skipped by status.
    assert_eq!(parsed.rows.len(), 6);
    assert_eq!(parsed.errors.len(), 3);
    assert_eq!(parsed.skipped_by_status, 1);
}

#[test]
fn layout_a_amounts_follow_the_debit_credit_rule() {
    let parsed = app::import::parse_bank_csv_path(&fixture("bank_layout_a.csv"))
        .expect("layout A parses");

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
    let parsed = app::import::parse_bank_csv_path(&fixture("bank_layout_a.csv"))
        .expect("layout A parses");

    // Empty Debit AND Credit -> "no amount" (line 8), never coerced to zero.
    // Both filled -> "both debit and credit set" (line 9).
    // Debit "-" -> rejected by Money::parse, not treated as empty (line 11).
    let messages: Vec<&str> = parsed.errors.iter().map(|e| e.message.as_str()).collect();
    let lines: Vec<u64> = parsed.errors.iter().map(|e| e.line).collect();
    assert_eq!(lines, vec![8, 9, 11]);
    assert!(messages.iter().any(|m| m.contains("no amount")), "{messages:?}");
    assert!(
        messages.iter().any(|m| m.contains("both debit and credit set")),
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
    let parsed = app::import::parse_bank_csv_path(&fixture("bank_layout_b.csv"))
        .expect("layout B parses");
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
            assert_eq!(found, &vec!["foo".to_string(), "bar".to_string(), "baz".to_string()]);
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
    let baseline = app::import::parse_csv_auto(std::io::Cursor::new(plain.clone()), &ImportOptions::default())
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
    assert!(parsed.errors[0].message.contains("too short"), "{}", parsed.errors[0]);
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
