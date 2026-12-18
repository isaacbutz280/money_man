//! CSV bank-transaction import (Phase 3).
//!
//! Parses the bank export format documented in the README:
//!
//! ```text
//! Date,Description,Amount
//! MM/DD/YYYY,free text,amount
//! ```
//!
//! The first row is a header. Rows are parsed strictly: an unusable date,
//! amount, column count, or an empty description is recorded as a
//! [`RowError`] (with its 1-based file line number) and parsing CONTINUES
//! with the next row — a single bad row never aborts the file and never
//! panics. Amounts go through [`Money::parse`], so `$1,422.51`, `-28.90`
//! and `1422.51` are accepted while junk such as `abc` is rejected rather
//! than coerced to zero.
//!
//! A completely unreadable *file* (missing, a directory, permission denied)
//! is a top-level [`ImportError`] from [`parse_bank_csv_path`]; the
//! reader-based [`parse_bank_csv`] itself is infallible.

use std::fmt;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use chrono::NaiveDate;

use crate::money::Money;

/// One successfully parsed CSV row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedRow {
    /// 1-based line number in the source file (header is line 1).
    pub line: u64,
    pub date: NaiveDate,
    /// Description with leading/trailing whitespace trimmed; internal runs
    /// of whitespace are preserved verbatim (fingerprinting normalizes them
    /// later, import keeps the raw text).
    pub description: String,
    pub amount: Money,
}

/// One rejected CSV row, with its 1-based file line number.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RowError {
    pub line: u64,
    pub message: String,
}

impl fmt::Display for RowError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "line {}: {}", self.line, self.message)
    }
}

/// Result of a full CSV parse: the usable rows plus every rejected row.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParsedCsv {
    pub rows: Vec<ParsedRow>,
    pub errors: Vec<RowError>,
}

/// Top-level import failure (only for genuinely unreadable files; row-level
/// problems live in [`ParsedCsv::errors`]).
#[derive(Debug)]
pub enum ImportError {
    /// The file could not be read at all (missing, directory, permissions).
    UnreadableFile { path: PathBuf, source: std::io::Error },
}

impl fmt::Display for ImportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ImportError::UnreadableFile { path, source } => {
                write!(f, "cannot read {}: {}", path.display(), source)
            }
        }
    }
}

impl std::error::Error for ImportError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            ImportError::UnreadableFile { source, .. } => Some(source),
        }
    }
}

/// Parses a bank CSV from any [`Read`] source. Infallible: every problem is
/// a [`RowError`]. The first row is treated as a header and skipped.
pub fn parse_bank_csv<R: Read>(reader: R) -> ParsedCsv {
    let mut out = ParsedCsv::default();
    // `has_headers(false)`: we skip the header ourselves so we can report
    // header decode errors and keep 1-based line numbers exact. The crate's
    // default (true) would silently eat the first data row.
    let mut rdr = csv::ReaderBuilder::new()
        .has_headers(false)
        // Uniform field counts are NOT enforced: a short/long row must
        // surface as a row-level column-count error, not a fatal CSV error.
        .flexible(true)
        .from_reader(reader);
    // 1-based file line numbers; the header occupies line 1.
    let mut line_no: u64 = 1;

    // One shared iterator: `records()` called twice would create independent
    // iterators and lose the reader's position.
    let mut records = rdr.records();

    // Header: skipped, but its own decode errors are still reported.
    match records.next() {
        None => return out, // empty file: no rows, no errors
        Some(Err(e)) => {
            line_no += 1;
            out.errors.push(RowError {
                line: line_no,
                message: format!("unreadable header row: {e}"),
            });
        }
        Some(Ok(_)) => {}
    }

    for result in records {
        line_no += 1;
        let record = match result {
            Ok(r) => r,
            Err(e) => {
                out.errors.push(RowError {
                    line: line_no,
                    message: format!("unreadable row: {e}"),
                });
                continue;
            }
        };

        if record.len() != 3 {
            out.errors.push(RowError {
                line: line_no,
                message: format!(
                    "expected 3 columns (date, description, amount), found {}",
                    record.len()
                ),
            });
            continue;
        }

        let date_raw = record[0].trim();
        let date = match NaiveDate::parse_from_str(date_raw, "%m/%d/%Y") {
            Ok(d) => d,
            Err(_) => {
                out.errors.push(RowError {
                    line: line_no,
                    message: format!("invalid date {:?} (expected MM/DD/YYYY)", date_raw),
                });
                continue;
            }
        };

        let description = record[1].trim();
        if description.is_empty() {
            out.errors.push(RowError {
                line: line_no,
                message: "empty description".to_string(),
            });
            continue;
        }

        let amount_raw = record[2].trim();
        let amount = match Money::parse(amount_raw) {
            Ok(m) => m,
            Err(e) => {
                out.errors.push(RowError {
                    line: line_no,
                    message: format!("invalid amount {:?}: {e}", amount_raw),
                });
                continue;
            }
        };

        out.rows.push(ParsedRow {
            line: line_no,
            date,
            description: description.to_string(),
            amount,
        });
    }

    out
}

/// Outcome of importing a bank CSV into an account's pending queue.
///
/// Semantics:
/// * `rows_read` — data rows seen (header excluded). Every data row ends up
///   either usable or rejected exactly once, so
///   `rows_read == parsed.rows.len() + parsed.errors.len()`.
/// * `imported` — rows newly catalogued into `transactions` and appended to
///   `pending_transaction_ids`.
/// * `already_known` — rows whose fingerprint id was already known to the
///   account (canonical collection, Ignore bucket, or pending queue).
/// * `duplicate_in_file` — rows whose id first appeared earlier in THIS
///   file (the first occurrence wins; later ones are skipped).
/// * `row_errors` — every rejected row (bad date/amount/column count/empty
///   description), in file order.
#[derive(Debug, Clone, Default)]
pub struct ImportReport {
    pub rows_read: usize,
    pub imported: usize,
    pub already_known: usize,
    pub duplicate_in_file: usize,
    pub row_errors: Vec<RowError>,
}

/// Path-based wrapper: opens `path` and parses it. Only a genuinely
/// unreadable file produces [`ImportError`]; row problems are returned in
/// [`ParsedCsv::errors`].
pub fn parse_bank_csv_path(path: &Path) -> Result<ParsedCsv, ImportError> {
    // A directory opens successfully on Unix but can never be read; treat
    // it (and any other open failure) as a top-level error.
    let meta = fs::metadata(path).map_err(|source| ImportError::UnreadableFile {
        path: path.to_path_buf(),
        source,
    })?;
    if meta.is_dir() {
        return Err(ImportError::UnreadableFile {
            path: path.to_path_buf(),
            source: std::io::Error::new(
                std::io::ErrorKind::IsADirectory,
                "path is a directory, not a CSV file",
            ),
        });
    }
    let file = fs::File::open(path).map_err(|source| ImportError::UnreadableFile {
        path: path.to_path_buf(),
        source,
    })?;
    Ok(parse_bank_csv(std::io::BufReader::new(file)))
}
