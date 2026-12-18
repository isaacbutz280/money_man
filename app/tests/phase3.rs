//! Phase 3 tests: CSV import, pending queue, assignment.
//! All fixtures are sanitized; no test touches live account paths.

use std::path::{Path, PathBuf};

use app::import::{self, ImportError, ParsedCsv};

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join(name)
}

// ---------------------------------------------------------------------------
// STEP 2: CSV parsing
// ---------------------------------------------------------------------------

#[test]
fn parse_bank_sample_fixture_rows_and_errors() {
    let parsed = import::parse_bank_csv_path(&fixture("bank_sample.csv"))
        .expect("fixture must be readable");

    // 8 data rows: 4 usable, 4 rejected.
    assert_eq!(parsed.rows.len(), 4, "rows: {:?}", parsed.rows);
    assert_eq!(parsed.errors.len(), 4, "errors: {:?}", parsed.errors);

    // Line numbers are 1-based with the header on line 1.
    let lines: Vec<u64> = parsed.rows.iter().map(|r| r.line).collect();
    assert_eq!(lines, vec![2, 3, 7, 8]);
    let err_lines: Vec<u64> = parsed.errors.iter().map(|e| e.line).collect();
    assert_eq!(err_lines, vec![4, 5, 6, 9]);

    // Row contents.
    assert_eq!(parsed.rows[0].description, "Local Market");
    assert_eq!(parsed.rows[0].amount.minor_units(), -2890);
    // `$1,422.51` style amount parses via strict Money::parse.
    assert_eq!(parsed.rows[1].description, "Paycheck Direct Deposit");
    assert_eq!(parsed.rows[1].amount.minor_units(), 142251);
    // Internal spaces preserved verbatim.
    assert_eq!(parsed.rows[2].description, "Extra    internal    spaces");
    assert_eq!(parsed.rows[2].amount.minor_units(), -150);
    assert_eq!(parsed.rows[3].description, "Coffee");
    assert_eq!(parsed.rows[3].amount.minor_units(), -475);

    // Error messages mention the problem kind.
    assert!(parsed.errors[0].message.contains("date"), "{:?}", parsed.errors[0]);
    assert!(parsed.errors[1].message.contains("amount"), "{:?}", parsed.errors[1]);
    assert!(parsed.errors[2].message.contains("3 columns"), "{:?}", parsed.errors[2]);
    assert!(parsed.errors[3].message.contains("description"), "{:?}", parsed.errors[3]);

    // A bad amount is NEVER coerced to zero: no row has a zero amount from
    // the bad rows (all zero-free usable rows keep their real amounts).
    assert!(parsed.rows.iter().all(|r| r.amount.minor_units() != 0));
}

#[test]
fn parse_bank_csv_empty_input_is_clean() {
    let parsed = import::parse_bank_csv(std::io::Cursor::new(b""));
    assert_eq!(parsed, ParsedCsv::default());
}

#[test]
fn parse_bank_csv_header_only_is_clean() {
    let parsed = import::parse_bank_csv(std::io::Cursor::new(b"Date,Description,Amount\n"));
    assert_eq!(parsed, ParsedCsv::default());
}

#[test]
fn parse_bank_csv_never_panics_on_junk() {
    let junk = b"not,a,csv\nat,all\n,,, \n\xff\xfe\n";
    let parsed = import::parse_bank_csv(std::io::Cursor::new(junk));
    // Every non-header line produced either a row or an error; nothing panicked.
    assert!(!parsed.rows.is_empty() || !parsed.errors.is_empty());
}

#[test]
fn parse_bank_csv_path_missing_file_is_top_level_err() {
    let missing = std::env::temp_dir().join("money_man_phase3_no_such_file.csv");
    let _ = std::fs::remove_file(&missing);
    let err = import::parse_bank_csv_path(&missing).expect_err("must fail");
    assert!(matches!(err, ImportError::UnreadableFile { .. }));
    // Display is implemented and mentions the path.
    assert!(err.to_string().contains("money_man_phase3_no_such_file.csv"));
}

#[test]
fn parse_bank_csv_path_directory_is_top_level_err() {
    let err = import::parse_bank_csv_path(&std::env::temp_dir()).expect_err("dir must fail");
    assert!(matches!(err, ImportError::UnreadableFile { .. }));
}

#[test]
fn parse_bank_csv_amount_variants_match_money_parse() {
    // Same grammar as Money::parse: $ before/after sign, commas, leading -.
    let csv_text = "Date,Description,Amount\n\
        01/01/2024,A,$-5.00\n\
        01/02/2024,B,\"- $1,234.56\"\n\
        01/03/2024,C,100\n\
        01/04/2024,D,0.01\n";
    let parsed = import::parse_bank_csv(std::io::Cursor::new(csv_text));
    assert_eq!(parsed.errors.len(), 0, "{:?}", parsed.errors);
    let units: Vec<i64> = parsed.rows.iter().map(|r| r.amount.minor_units()).collect();
    assert_eq!(units, vec![-500, -123456, 10000, 1]);
}
