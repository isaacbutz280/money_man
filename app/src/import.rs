//! CSV bank-transaction import (Phase 3, extended in Phase 6b).
//!
//! Two export layouts are recognized, BY HEADER NAME (never by position):
//!
//! **Simple** — the pre-processed 3-column file documented in the README:
//!
//! ```text
//! Date,Description,Amount
//! MM/DD/YYYY,free text,amount
//! ```
//!
//! **Bank** — the raw bank export (columns may appear in any order; the
//! Account Number, Check, Balance and Classification columns are ignored):
//!
//! ```text
//! Account Number,Post Date,Check,Description,Debit,Credit,Status,Balance,Classification
//! ```
//!
//! A row carries money in `Debit` (going out, written positive) OR in
//! `Credit` (coming in); Debit becomes the negative of the absolute value
//! and Credit the positive absolute value. Amounts go through
//! [`Money::parse`], so `$1,422.51`, `-28.90`, `1422.51`, `.11` and `-.50`
//! are accepted while junk such as `abc` is rejected rather than coerced to
//! zero.
//!
//! The first row is a header. Rows are parsed strictly: an unusable date,
//! amount, column count, or an empty description is recorded as a
//! [`RowError`] (with its 1-based file line number) and parsing CONTINUES
//! with the next row — a single bad row never aborts the file and never
//! panics. Rows whose `Status` matches [`ImportOptions::skip_status`]
//! (case-insensitive, `"pending"` by default) are counted as
//! `skipped_by_status` and never imported.
//!
//! A completely unreadable *file* (missing, a directory, permission denied)
//! or an unrecognized header is a top-level [`ImportError`]; the reader-based
//! legacy [`parse_bank_csv`] itself is infallible.

use std::fmt;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use chrono::NaiveDate;

use crate::money::Money;

/// The export layout a CSV file was recognized as (Phase 6b).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CsvFormat {
    /// `Date,Description,Amount` — the pre-processed 3-column layout.
    Simple,
    /// Raw bank export: `Post Date,Description,Debit,Credit` (plus optional
    /// `Status`; `Account Number`, `Check`, `Balance`, `Classification`
    /// ignored).
    Bank,
}

impl fmt::Display for CsvFormat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CsvFormat::Simple => write!(f, "Simple (Date,Description,Amount)"),
            CsvFormat::Bank => write!(f, "Bank export (Post Date,Debit,Credit)"),
        }
    }
}

/// Options controlling which rows the importer accepts (Phase 6b).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportOptions {
    /// Status values compared case-insensitively against the `Status` column
    /// (when the file has one); matching rows are skipped, counted as
    /// `skipped_by_status`, and never imported. Defaults to `["pending"]`.
    pub skip_status: Vec<String>,
}

impl Default for ImportOptions {
    fn default() -> Self {
        Self {
            skip_status: vec!["pending".to_string()],
        }
    }
}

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
    /// Layout the file was recognized as (Phase 6b). The legacy infallible
    /// [`parse_bank_csv`] does not detect formats and leaves this `None`.
    pub format: Option<CsvFormat>,
    /// Data rows skipped by the [`ImportOptions::skip_status`] filter
    /// (Phase 6b). Skipped rows are neither [`ParsedCsv::rows`] nor
    /// [`ParsedCsv::errors`].
    pub skipped_by_status: usize,
}

/// Top-level import failure (only for genuinely unreadable files or an
/// unrecognized header; row-level problems live in [`ParsedCsv::errors`]).
#[derive(Debug)]
pub enum ImportError {
    /// The file could not be read at all (missing, directory, permissions).
    UnreadableFile { path: PathBuf, source: std::io::Error },
    /// The header record does not match either supported layout. `found`
    /// holds the normalized header names (BOM stripped, trimmed, lowercased)
    /// in file order; empty when the file is empty or its header could not be
    /// decoded.
    UnrecognizedFormat { found: Vec<String> },
}

impl fmt::Display for ImportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ImportError::UnreadableFile { path, source } => {
                write!(f, "cannot read {}: {}", path.display(), source)
            }
            ImportError::UnrecognizedFormat { found } => {
                write!(f, "unrecognized CSV header")?;
                if found.is_empty() {
                    write!(f, " (file is empty or its header could not be decoded)")?;
                } else {
                    write!(f, ": found {:?}", found)?;
                }
                write!(
                    f,
                    "; supported layouts: \"Date,Description,Amount\" (simple) \
                     or a bank export containing \"Post Date,Description,Debit,Credit\" \
                     (Status optional)"
                )
            }
        }
    }
}

impl std::error::Error for ImportError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            ImportError::UnreadableFile { source, .. } => Some(source),
            ImportError::UnrecognizedFormat { .. } => None,
        }
    }
}

/// Normalizes one header name: strips a UTF-8 BOM, trims surrounding
/// whitespace, lowercases. (The `csv` crate does not strip a BOM itself.)
fn normalize_header_name(name: &str) -> String {
    name.replace('\u{FEFF}', "").trim().to_lowercase()
}

/// Column indices of the recognized bank layout (Phase 6b), found by header
/// name. `status` is optional; everything else is required.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct BankColumns {
    post_date: usize,
    description: usize,
    debit: usize,
    credit: usize,
    status: Option<usize>,
}

/// Recognizes the bank layout from normalized header names. First occurrence
/// of each name wins; missing required columns mean "not a bank file".
fn bank_columns(names: &[String]) -> Option<BankColumns> {
    let mut post_date = None;
    let mut description = None;
    let mut debit = None;
    let mut credit = None;
    let mut status = None;
    for (i, name) in names.iter().enumerate() {
        match name.as_str() {
            "post date" if post_date.is_none() => post_date = Some(i),
            "description" if description.is_none() => description = Some(i),
            "debit" if debit.is_none() => debit = Some(i),
            "credit" if credit.is_none() => credit = Some(i),
            "status" if status.is_none() => status = Some(i),
            _ => {}
        }
    }
    Some(BankColumns {
        post_date: post_date?,
        description: description?,
        debit: debit?,
        credit: credit?,
        status,
    })
}

/// True when the normalized header names contain the three Simple columns
/// (extra columns are allowed; detection is by name, the legacy strict
/// 3-column row rule is applied by [`parse_simple_rows`]).
fn has_simple_columns(names: &[String]) -> bool {
    let has = |wanted: &str| names.iter().any(|n| n == wanted);
    has("date") && has("description") && has("amount")
}

/// Negative of the absolute value (the Debit column is written positive; a
/// stray negative value still means money going out). `None` only for
/// `i64::MIN`, which [`Money::parse`] can never produce.
fn neg_abs(m: Money) -> Option<Money> {
    let abs = if m.is_negative() {
        m.checked_neg()?
    } else {
        m
    };
    abs.checked_neg()
}

/// Positive absolute value (the Credit column). `None` only for `i64::MIN`,
/// which [`Money::parse`] can never produce.
fn pos_abs(m: Money) -> Option<Money> {
    if m.is_negative() {
        m.checked_neg()
    } else {
        Some(m)
    }
}

/// The strict legacy Simple-format row loop (Phase 3 behavior, pinned by
/// `app/tests/phase3.rs`): exactly three columns, date then description then
/// amount, every problem a [`RowError`]. Shared verbatim by [`parse_bank_csv`]
/// and the Simple branch of [`parse_csv_auto`] so both behave identically.
fn parse_simple_rows(
    records: &mut impl Iterator<Item = csv::Result<csv::StringRecord>>,
    out: &mut ParsedCsv,
    line_no: &mut u64,
) {
    for result in records {
        *line_no += 1;
        let record = match result {
            Ok(r) => r,
            Err(e) => {
                out.errors.push(RowError {
                    line: *line_no,
                    message: format!("unreadable row: {e}"),
                });
                continue;
            }
        };

        if record.len() != 3 {
            out.errors.push(RowError {
                line: *line_no,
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
                    line: *line_no,
                    message: format!("invalid date {:?} (expected MM/DD/YYYY)", date_raw),
                });
                continue;
            }
        };

        let description = record[1].trim();
        if description.is_empty() {
            out.errors.push(RowError {
                line: *line_no,
                message: "empty description".to_string(),
            });
            continue;
        }

        let amount_raw = record[2].trim();
        let amount = match Money::parse(amount_raw) {
            Ok(m) => m,
            Err(e) => {
                out.errors.push(RowError {
                    line: *line_no,
                    message: format!("invalid amount {:?}: {e}", amount_raw),
                });
                continue;
            }
        };

        out.rows.push(ParsedRow {
            line: *line_no,
            date,
            description: description.to_string(),
            amount,
        });
    }
}

/// The bank-format row loop (Phase 6b): columns are found by header name,
/// rows may have extra or missing trailing fields (a row too short for the
/// needed columns is a row error), and the Debit/Credit rule plus the status
/// filter apply.
fn parse_bank_rows(
    records: &mut impl Iterator<Item = csv::Result<csv::StringRecord>>,
    out: &mut ParsedCsv,
    line_no: &mut u64,
    cols: &BankColumns,
    skip_status: &[String], // already lowercased
) {
    // Highest index among the REQUIRED columns; a row must be longer than
    // this to be parseable at all (Status may legitimately be absent).
    let required = cols
        .post_date
        .max(cols.description)
        .max(cols.debit)
        .max(cols.credit);

    for result in records {
        *line_no += 1;
        let record = match result {
            Ok(r) => r,
            Err(e) => {
                out.errors.push(RowError {
                    line: *line_no,
                    message: format!("unreadable row: {e}"),
                });
                continue;
            }
        };

        if record.len() <= required {
            out.errors.push(RowError {
                line: *line_no,
                message: format!(
                    "row too short for bank columns: expected more than {} columns, found {}",
                    required + 1,
                    record.len()
                ),
            });
            continue;
        }

        // Status filter (case-insensitive) when the file has a Status column
        // and this row has a cell for it.
        if let Some(si) = cols.status {
            if record.len() > si {
                let status = record[si].trim().to_lowercase();
                if skip_status.contains(&status) {
                    out.skipped_by_status += 1;
                    continue;
                }
            }
        }

        let date_raw = record[cols.post_date].trim();
        let date = match NaiveDate::parse_from_str(date_raw, "%m/%d/%Y") {
            Ok(d) => d,
            Err(_) => {
                out.errors.push(RowError {
                    line: *line_no,
                    message: format!("invalid date {:?} (expected MM/DD/YYYY)", date_raw),
                });
                continue;
            }
        };

        let description = record[cols.description].trim();
        if description.is_empty() {
            out.errors.push(RowError {
                line: *line_no,
                message: "empty description".to_string(),
            });
            continue;
        }

        // Debit (money out) OR Credit (money in), never both, never neither.
        let debit_raw = record[cols.debit].trim();
        let credit_raw = record[cols.credit].trim();
        let amount_result: Result<Money, String> =
            if debit_raw.is_empty() && credit_raw.is_empty() {
                Err("no amount".to_string())
            } else if !debit_raw.is_empty() && !credit_raw.is_empty() {
                Err("both debit and credit set".to_string())
            } else if !debit_raw.is_empty() {
                match Money::parse(debit_raw) {
                    Ok(m) => neg_abs(m)
                        .ok_or_else(|| format!("invalid amount {:?}: out of range", debit_raw)),
                    Err(e) => Err(format!("invalid amount {:?}: {e}", debit_raw)),
                }
            } else {
                match Money::parse(credit_raw) {
                    Ok(m) => pos_abs(m)
                        .ok_or_else(|| format!("invalid amount {:?}: out of range", credit_raw)),
                    Err(e) => Err(format!("invalid amount {:?}: {e}", credit_raw)),
                }
            };
        let amount = match amount_result {
            Ok(m) => m,
            Err(message) => {
                out.errors.push(RowError {
                    line: *line_no,
                    message,
                });
                continue;
            }
        };

        out.rows.push(ParsedRow {
            line: *line_no,
            date,
            description: description.to_string(),
            amount,
        });
    }
}

/// Parses a bank CSV from any [`Read`] source using the LEGACY Simple-format
/// rules only (no format detection): the first row is treated as a header and
/// every data row must have exactly three columns. Infallible: every problem
/// is a [`RowError`]. Kept for backwards compatibility; new code should use
/// [`parse_csv_auto`], which detects both layouts.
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

    parse_simple_rows(&mut records, &mut out, &mut line_no);
    out
}

/// Detects the format from the (normalized) header record and parses
/// accordingly (Phase 6b). Returns
/// [`ImportError::UnrecognizedFormat`] when the header matches neither layout
/// (or the file is empty / its header cannot be decoded). Rows follow the
/// strict legacy rules for Simple files and the Debit/Credit rule plus the
/// [`ImportOptions::skip_status`] filter for bank files.
pub fn parse_csv_auto<R: Read>(
    reader: R,
    options: &ImportOptions,
) -> Result<ParsedCsv, ImportError> {
    let mut rdr = csv::ReaderBuilder::new()
        .has_headers(false)
        .flexible(true)
        .from_reader(reader);
    let mut records = rdr.records();
    let mut out = ParsedCsv::default();
    let mut line_no: u64 = 1;

    // Header record (line 1): the format is decided here, by name.
    let header = match records.next() {
        None => return Err(ImportError::UnrecognizedFormat { found: Vec::new() }),
        Some(Err(_)) => return Err(ImportError::UnrecognizedFormat { found: Vec::new() }),
        Some(Ok(h)) => h,
    };
    let names: Vec<String> = header.iter().map(normalize_header_name).collect();

    // Bank first (more specific: it requires Post Date + Debit + Credit).
    if let Some(cols) = bank_columns(&names) {
        out.format = Some(CsvFormat::Bank);
        let skip: Vec<String> = options.skip_status.iter().map(|s| s.to_lowercase()).collect();
        parse_bank_rows(&mut records, &mut out, &mut line_no, &cols, &skip);
        return Ok(out);
    }
    if has_simple_columns(&names) {
        out.format = Some(CsvFormat::Simple);
        parse_simple_rows(&mut records, &mut out, &mut line_no);
        return Ok(out);
    }
    Err(ImportError::UnrecognizedFormat { found: names })
}

/// Outcome of importing a bank CSV into an account's pending queue.
///
/// Semantics:
/// * `rows_read` — data rows seen (header excluded). Every data row ends up
///   either usable, rejected, or skipped-by-status exactly once, so
///   `rows_read == parsed.rows.len() + parsed.errors.len() +
///   parsed.skipped_by_status`.
/// * `imported` — rows newly catalogued into `transactions` and appended to
///   `pending_transaction_ids`.
/// * `already_known` — rows whose fingerprint id was already known to the
///   account (canonical collection, Ignore bucket, or pending queue).
/// * `duplicate_in_file` — rows whose id first appeared earlier in THIS
///   file (the first occurrence wins; later ones are skipped).
/// * `skipped_by_status` — rows whose Status matched
///   [`ImportOptions::skip_status`] (Phase 6b); not errors, never imported.
/// * `row_errors` — every rejected row (bad date/amount/column count/empty
///   description), in file order.
#[derive(Debug, Clone, Default)]
pub struct ImportReport {
    pub rows_read: usize,
    pub imported: usize,
    pub already_known: usize,
    pub duplicate_in_file: usize,
    pub skipped_by_status: usize,
    pub row_errors: Vec<RowError>,
}

/// Outcome of importing one file within a multi-file import (Phase 6b).
/// `format` is the detected layout (`None` when the file could not be
/// recognized or opened); `result` carries either the per-file
/// [`ImportReport`] or the top-level [`ImportError`].
#[derive(Debug)]
pub struct FileImportResult {
    /// The file name (last path component, or the full path when there is
    /// none) as used for ordering and reporting.
    pub file_name: String,
    pub format: Option<CsvFormat>,
    pub result: Result<ImportReport, ImportError>,
}

/// Totals across all files of a multi-file import (Phase 6b). `row_errors`
/// is the sum of the per-file [`ImportReport::row_errors`] counts.
#[derive(Debug, Clone, Default)]
pub struct ImportTotals {
    pub files_ok: usize,
    pub files_failed: usize,
    pub rows_read: usize,
    pub imported: usize,
    pub already_known: usize,
    pub skipped_by_status: usize,
    pub row_errors: usize,
}

/// Outcome of importing several export files (Phase 6b). Files are processed
/// in file-name order; each file is independent — a file that cannot be
/// opened or recognized changes nothing and does not stop the others.
#[derive(Debug, Default)]
pub struct MultiImportReport {
    /// One entry per input file, in processing order.
    pub files: Vec<FileImportResult>,
    pub totals: ImportTotals,
}

/// Path-based wrapper: opens `path` and parses it with default
/// [`ImportOptions`]. Only a genuinely unreadable file or an unrecognized
/// header produces [`ImportError`]; row problems are returned in
/// [`ParsedCsv::errors`].
pub fn parse_bank_csv_path(path: &Path) -> Result<ParsedCsv, ImportError> {
    parse_bank_csv_path_with_options(path, &ImportOptions::default())
}

/// [`parse_bank_csv_path`] with explicit [`ImportOptions`].
pub fn parse_bank_csv_path_with_options(
    path: &Path,
    options: &ImportOptions,
) -> Result<ParsedCsv, ImportError> {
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
    parse_csv_auto(std::io::BufReader::new(file), options)
}
