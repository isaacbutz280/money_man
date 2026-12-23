//! Phase 3b tests — migration report readability and reconciliation diagnostics.
//!
//! Reporting only: these tests assert on `MigrationReport` fields and the
//! rendered output; the migrated file itself must stay byte-identical to the
//! committed expected fixture. The CLI example is a thin wrapper around
//! `migrate_legacy_file` + `MigrationReport::render`, so `render(false)` /
//! `render(true)` here exercise exactly the CLI's default / `--verbose` paths.
//!
//! Safety rules (enforced throughout):
//! * Sanitized fixtures and temp dirs only — never the live account file.
//! * Temp files are copied/created under `/tmp/moneyman_phase3b_*` and removed.

use std::fs;
use std::path::PathBuf;

use app::migration::{migrate_legacy_file, MigrationReport};

fn fixture_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/legacy_acc.json")
}

fn expected_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/migrated_fixture_expected.json")
}

/// Copies the sanitized fixture to a unique temp source.
fn temp_src(tag: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!("moneyman_phase3b_{}_src.json", tag));
    let _ = fs::remove_file(&p);
    fs::copy(fixture_path(), &p).expect("copy fixture");
    p
}

/// A unique temp destination path (no file created).
fn temp_dst(tag: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!("moneyman_phase3b_{}_dst.json", tag));
    let _ = fs::remove_file(&p);
    p
}

/// Writes custom legacy JSON to a unique temp file and returns its path.
fn write_legacy_json(tag: &str, contents: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!("moneyman_phase3b_{}_src.json", tag));
    let _ = fs::remove_file(&p);
    fs::write(&p, contents).expect("write legacy json");
    p
}

/// Copies the fixture to a temp source, migrates it to a fresh temp
/// destination, and returns (source, destination, report).
fn migrate_fixture(tag: &str) -> (PathBuf, PathBuf, MigrationReport) {
    let src = temp_src(tag);
    let dst = temp_dst(tag);
    let report = migrate_legacy_file(&src, &dst, false)
        .unwrap_or_else(|e| panic!("migrate_fixture({}) failed: {}", tag, e));
    (src, dst, report)
}

/// The default (non-verbose) render never prints transaction descriptions or
/// whole-struct Debug dumps — only counts, dollar amounts, and ids/names.
#[test]
fn default_output_contains_no_transaction_descriptions() {
    let (src, dst, report) = migrate_fixture("privacy");
    let out = report.render(false);
    for desc in [
        "Fixture Market",
        "Fixture Fuel",
        "Fixture Store",
        "Paycheck Direct Deposit",
        "Interest Accrual",
        "Keep the Change",
        "Transfer to Account",
        "Monthly Service Fee",
        "Split Vendor Co",
    ] {
        assert!(
            !out.contains(desc),
            "default output leaked description {:?}:\\n{}",
            desc,
            out
        );
    }
    assert!(
        !out.contains("BankTransaction {"),
        "default output contains a Debug dump:\\n{}",
        out
    );
    assert!(out.contains("Migration report"));
    let _ = fs::remove_file(&src);
    let _ = fs::remove_file(&dst);
}

/// Verbose mode appends one compact line per warning record (descriptions
/// included); default mode shows counts by code only. A split that does not
/// divide evenly produces exactly one `allocation_sum_mismatch` record (the
/// validation pass skips that code to avoid double-reporting).
#[test]
fn verbose_output_shows_warning_details() {
    let legacy = r#"{
 "port": {
  "envelopes": [
   { "name": "Alpha", "budget": { "amount": 0.0 }, "actual_amount": { "amount": 0.0 },
     "transactions": ["2023-01-12 | Split Vendor Co | $-10.00"] },
   { "name": "Beta", "budget": { "amount": 0.0 }, "actual_amount": { "amount": 0.0 },
     "transactions": ["2023-01-12 | Split Vendor Co | $-10.00"] },
   { "name": "Gamma", "budget": { "amount": 0.0 }, "actual_amount": { "amount": 0.0 },
     "transactions": ["2023-01-12 | Split Vendor Co | $-10.00", "garbage line without pipes"] }
  ],
  "ignored": { "name": "Ignore", "budget": { "amount": 0.0 }, "actual_amount": { "amount": 0.0 }, "transactions": [] },
  "budgeted": { "amount": 0.0 }, "holdings": { "amount": 0.0 }
 },
 "name": "VerboseTest", "date": "Today", "path": "/tmp/v.json"
}"#;
    let src = write_legacy_json("verbose", legacy);
    let dst = temp_dst("verbose");
    let report = migrate_legacy_file(&src, &dst, false).expect("migrate verbose fixture");

    // -1000 minor over 3 buckets: share -333, allocated -999, leftover -1.
    let quiet = report.render(false);
    assert!(
        quiet.contains("allocation_sum_mismatch: 1"),
        "got:\\n{}",
        quiet
    );
    assert!(quiet.contains("(unallocated $-0.01)"), "got:\\n{}", quiet);
    assert!(
        !quiet.contains("Split Vendor Co"),
        "quiet leaked a description:\\n{}",
        quiet
    );
    assert!(
        !quiet.contains("garbage line without pipes"),
        "quiet leaked an un-migratable description:\\n{}",
        quiet
    );
    assert!(
        !quiet.contains("BankTransaction {"),
        "quiet contains a Debug dump:\\n{}",
        quiet
    );

    let verbose = report.render(true);
    assert!(
        verbose
            .contains("2023-01-12 | Split Vendor Co | $-10.00 | 3 bucket(s) | leftover -1 minor"),
        "missing compact mismatch line:\\n{}",
        verbose
    );
    assert!(
        verbose.contains("garbage line without pipes"),
        "missing un-migratable line:\\n{}",
        verbose
    );

    // The mismatch is reported exactly once (no validation double-report).
    assert_eq!(
        report
            .warning_records
            .iter()
            .filter(|r| r.code == "allocation_sum_mismatch")
            .count(),
        1
    );
    let _ = fs::remove_file(&src);
    let _ = fs::remove_file(&dst);
}

/// The sanitized fixture's Groceries envelope shows a -15.00 delta (stored
/// actual minus allocation-implied), the reconciliation table is sorted by
/// absolute delta descending, and the totals line is present.
#[test]
fn groceries_reconciliation_row_shows_minus_15_delta() {
    let (src, dst, report) = migrate_fixture("recon");
    let row = report
        .reconciliation
        .iter()
        .find(|r| r.vope_id == "groceries")
        .expect("groceries reconciliation row");
    assert_eq!(row.persisted_minor, -9854);
    assert_eq!(row.allocation_sum_minor, -8354);
    assert_eq!(row.delta_minor, -1500);
    assert_eq!(row.extra_dup_minor, 0);
    assert_eq!(row.residual_minor, -1500);
    assert_eq!(row.transaction_count, 4);

    // Sorted by |delta| descending (ties by id): gas_tolls and groceries
    // (-15.00 each) come first, then the zero-delta envelopes.
    assert_eq!(report.reconciliation[0].vope_id, "gas_tolls");
    assert_eq!(report.reconciliation[1].vope_id, "groceries");
    assert_eq!(report.reconciliation[2].delta_minor, 0);

    let out = report.render(false);
    assert!(out.contains("balance reconciliation"), "got:\\n{}", out);
    assert!(out.contains("groceries"), "got:\\n{}", out);
    assert!(out.contains("$-15.00"), "got:\\n{}", out);
    assert!(
        out.contains("2 envelope(s) with non-zero delta"),
        "got:\\n{}",
        out
    );
    assert!(out.contains("sum|delta| $30.00"), "got:\\n{}", out);
    let _ = fs::remove_file(&src);
    let _ = fs::remove_file(&dst);
}

/// The fixture's headline counts: 12 occurrences -> 11 canonical records,
/// 1 duplicate copy merged, 1 split, 3 ignore-routed transactions.
#[test]
fn fixture_counts_one_duplicate_one_split_three_ignore() {
    let (src, dst, report) = migrate_fixture("counts");
    assert_eq!(report.legacy_transaction_occurrences, 12);
    assert_eq!(report.canonical_transactions_created, 11);
    assert_eq!(report.duplicate_copies_merged, 1);
    assert_eq!(report.within_bucket_duplicate_merges, 0);
    assert_eq!(report.split_transaction_count, 1);
    assert_eq!(report.ignore_transaction_count, 3);
    // Diagnostics agree with the summary counts.
    assert_eq!(report.duplicate_diagnostics.extra_copies_merged, 0);
    assert_eq!(report.split_histogram.two_buckets, 1);
    assert_eq!(report.ignore_overlap_diagnostics.overlap_count, 0);
    let _ = fs::remove_file(&src);
    let _ = fs::remove_file(&dst);
}

/// Two independent runs produce byte-identical migrated files and identical
/// reports (modulo the source/destination paths themselves).
#[test]
fn deterministic_across_runs() {
    let (src1, dst1, r1) = migrate_fixture("det_a");
    let (src2, dst2, r2) = migrate_fixture("det_b");
    assert_eq!(
        fs::read(&dst1).expect("read dst1"),
        fs::read(&dst2).expect("read dst2")
    );
    let mut r1n = r1.clone();
    r1n.source_path = r2.source_path.clone();
    r1n.destination_path = r2.destination_path.clone();
    assert_eq!(r1n.render(false), r2.render(false));
    let _ = fs::remove_file(&src1);
    let _ = fs::remove_file(&dst1);
    let _ = fs::remove_file(&src2);
    let _ = fs::remove_file(&dst2);
}

/// The migrated file stays byte-identical to the committed expected fixture:
/// Phase 3b is reporting only and must not change migration output.
#[test]
fn migrated_file_matches_committed_expected_fixture() {
    let (src, dst, _report) = migrate_fixture("expected");
    let expected = fs::read(expected_path()).expect("read expected fixture");
    assert_eq!(fs::read(&dst).expect("read migrated file"), expected);
    let _ = fs::remove_file(&src);
    let _ = fs::remove_file(&dst);
}
