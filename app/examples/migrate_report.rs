//! CLI wrapper around [`app::migration::migrate_legacy_file_with_options`] and
//! [`app::migration::check_csv_dry_run`].
//!
//! Usage:
//!   cargo run -p app --example migrate_report -- \
//!     [--verbose] [--history archive|preserve] [--check-csv <file>]... \
//!     <source> <destination>
//!
//! Migrates an unversioned legacy account file to schema v2 and prints a
//! human-readable migration report. `--history` chooses how legacy
//! transactions are handled: `archive` (the CLI default) preserves every
//! envelope's stored balance/budget verbatim and archives all legacy
//! transactions into the Ignore bucket, so re-importing the old bank CSVs
//! shows nothing as new; `preserve` keeps the Phase 3 allocation-preserving
//! behavior. `--check-csv <file>` (repeatable) loads the migrated account in
//! memory and dry-run classifies each CSV row (no saving), printing per-file
//! counts. The default output never prints transaction descriptions;
//! `--verbose` appends one compact line per warning, which may include
//! descriptions. Exits non-zero only on migration errors; the `--check-csv`
//! dry-run is informational and leaves the exit code at 0. Refuses to run when
//! source and destination are the same file. Never touches the live account
//! file: point it at a sanitized copy.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut verbose = false;
    let mut history = app::migration::HistoryMode::Archive; // CLI default
    let mut check_csv: Vec<PathBuf> = Vec::new();
    let mut positional: Vec<String> = Vec::new();

    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        match arg {
            "--verbose" => {
                verbose = true;
                i += 1;
            }
            "--history" => {
                if i + 1 >= args.len() {
                    eprintln!("error: --history requires a value (archive|preserve)");
                    return ExitCode::from(2);
                }
                match args[i + 1].as_str() {
                    "archive" => history = app::migration::HistoryMode::Archive,
                    "preserve" => history = app::migration::HistoryMode::Preserve,
                    other => {
                        eprintln!(
                            "error: --history must be 'archive' or 'preserve', got '{other}'"
                        );
                        return ExitCode::from(2);
                    }
                }
                i += 2;
            }
            "--check-csv" => {
                if i + 1 >= args.len() {
                    eprintln!("error: --check-csv requires a file path");
                    return ExitCode::from(2);
                }
                check_csv.push(PathBuf::from(&args[i + 1]));
                i += 2;
            }
            other if other.starts_with("--") => {
                eprintln!("error: unknown option '{other}'");
                return ExitCode::from(2);
            }
            _ => {
                positional.push(arg.to_string());
                i += 1;
            }
        }
    }

    if positional.len() != 2 {
        eprintln!(
            "usage: migrate_report [--verbose] [--history archive|preserve] [--check-csv <file>]... <source> <destination>"
        );
        return ExitCode::from(2);
    }
    let source = PathBuf::from(&positional[0]);
    let destination = PathBuf::from(&positional[1]);

    // Refuse source == destination up front (canonicalize best-effort: if
    // canonicalization fails we still compare the raw paths).
    let canon = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    if canon(&source) == canon(&destination) {
        eprintln!("error: source and destination are the same file");
        return ExitCode::FAILURE;
    }

    let options = app::migration::MigrationOptions {
        overwrite: false,
        history,
    };
    let report =
        match app::migration::migrate_legacy_file_with_options(&source, &destination, options) {
            Ok(report) => report,
            Err(err) => {
                eprintln!("error: {err}");
                return ExitCode::FAILURE;
            }
        };
    println!("{}", report.render(verbose));

    // Optional CSV dry-run checks against the freshly migrated account. These
    // are informational only: problems are reported to stderr and the exit
    // code stays 0.
    if !check_csv.is_empty() {
        match app::Account::open(destination.clone()) {
            Ok(account) => {
                for csv in &check_csv {
                    match app::migration::check_csv_dry_run(&account, csv) {
                        Ok(check) => print_check(csv, &check),
                        Err(err) => {
                            eprintln!("check-csv: cannot read {}: {err}", csv.display())
                        }
                    }
                }
            }
            Err(err) => eprintln!("check-csv: cannot open migrated account: {err}"),
        }
    }

    ExitCode::SUCCESS
}

/// Prints the per-file dry-run classification. Never prints transaction
/// descriptions (counts, date ranges and the file path only).
fn print_check(csv: &Path, check: &app::migration::CsvCheck) {
    println!("check-csv: {}", csv.display());
    println!(
        "  rows read: {} | row errors: {} | already known: {} | new: {}",
        check.rows_read, check.row_errors, check.already_known, check.new
    );
    match (&check.new_date_min, &check.new_date_max) {
        (Some(min), Some(max)) => println!("  new rows date range: {min} .. {max}"),
        _ => println!("  new rows date range: (none)"),
    }
    println!("  possibly missed matches: {}", check.possibly_missed);
}