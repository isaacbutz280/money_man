//! Pure text formatting for multi-file CSV import reports (Phase 6b).
//!
//! Every function here is deterministic, has no egui state and is unit
//! tested; [`super::assign::Assign`] only renders what these return. No
//! function prints transaction descriptions — file names, formats and counts
//! only.

use app::import::{CsvFormat, FileImportResult, ImportTotals};

/// One row of the collapsible "Details" table: file name, detected format
/// (short name), counts line — or the failure message for failed files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetailRow {
    pub name: String,
    /// `"Simple"`, `"Bank"` or `"—"` (unknown / failed).
    pub format: String,
    /// `"N rows | N new | N known | N skipped | N errors"` (empty when failed).
    pub counts: String,
    /// True when the file could not be opened or recognized.
    pub failed: bool,
    /// Failure message (empty for successful files).
    pub message: String,
}

/// Short format name for table rendering.
pub fn format_option(fmt: Option<CsvFormat>) -> String {
    match fmt {
        Some(CsvFormat::Simple) => "Simple".to_string(),
        Some(CsvFormat::Bank) => "Bank".to_string(),
        None => "—".to_string(),
    }
}

/// One [`DetailRow`] per file, in report order.
pub fn detail_rows(files: &[FileImportResult]) -> Vec<DetailRow> {
    files
        .iter()
        .map(|file| match &file.result {
            Ok(report) => DetailRow {
                name: file.file_name.clone(),
                format: format_option(file.format),
                counts: format!(
                    "{} rows | {} new | {} known | {} skipped | {} errors",
                    report.rows_read,
                    report.imported,
                    report.already_known,
                    report.skipped_by_status,
                    report.row_errors.len()
                ),
                failed: false,
                message: String::new(),
            },
            Err(err) => DetailRow {
                name: file.file_name.clone(),
                format: format_option(file.format),
                counts: String::new(),
                failed: true,
                message: err.to_string(),
            },
        })
        .collect()
}

/// The status-bar line:
/// `"Imported X new, Y already known, Z skipped, E row errors (N files)"`.
pub fn status_line(totals: &ImportTotals) -> String {
    format!(
        "Imported {} new, {} already known, {} skipped, {} row errors ({} files)",
        totals.imported,
        totals.already_known,
        totals.skipped_by_status,
        totals.row_errors,
        totals.files_ok + totals.files_failed
    )
}

/// Every row error across all files as `"file: line N: message"` (the
/// "Rows skipped" list). Descriptions are never included.
pub fn row_error_lines(files: &[FileImportResult]) -> Vec<String> {
    let mut lines = Vec::new();
    for file in files {
        if let Ok(report) = &file.result {
            for err in &report.row_errors {
                lines.push(format!("{}: {err}", file.file_name));
            }
        }
    }
    lines
}

/// Phase 6c: true when a multi-file import brought in at least one new
/// transaction and the account therefore needs saving. Pure so the GUI's
/// import path and this rule are unit-testable; `import_csv_files` itself
/// never saves.
pub fn needs_save(report: &app::import::MultiImportReport) -> bool {
    report.totals.imported > 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use app::import::{ImportError, ImportReport, RowError};

    fn ok_file(name: &str, format: Option<CsvFormat>, report: ImportReport) -> FileImportResult {
        FileImportResult {
            file_name: name.to_string(),
            format,
            result: Ok(report),
        }
    }

    fn failed_file(name: &str) -> FileImportResult {
        FileImportResult {
            file_name: name.to_string(),
            format: None,
            result: Err(ImportError::UnrecognizedFormat {
                found: vec!["foo".to_string(), "bar".to_string()],
            }),
        }
    }

    #[test]
    fn format_option_maps_every_case() {
        assert_eq!(format_option(Some(CsvFormat::Simple)), "Simple");
        assert_eq!(format_option(Some(CsvFormat::Bank)), "Bank");
        assert_eq!(format_option(None), "—");
    }

    #[test]
    fn status_line_matches_the_specified_format() {
        let totals = ImportTotals {
            files_ok: 2,
            files_failed: 1,
            rows_read: 30,
            imported: 10,
            already_known: 6,
            skipped_by_status: 2,
            row_errors: 3,
        };
        assert_eq!(
            status_line(&totals),
            "Imported 10 new, 6 already known, 2 skipped, 3 row errors (3 files)"
        );
    }

    #[test]
    fn detail_rows_separate_successes_from_failures() {
        let files = vec![
            ok_file(
                "a.csv",
                Some(CsvFormat::Bank),
                ImportReport {
                    rows_read: 8,
                    imported: 4,
                    already_known: 2,
                    duplicate_in_file: 0,
                    skipped_by_status: 1,
                    row_errors: vec![RowError {
                        line: 7,
                        message: "invalid amount x: bad".to_string(),
                    }],
                },
            ),
            failed_file("junk.csv"),
        ];
        let rows = detail_rows(&files);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].name, "a.csv");
        assert_eq!(rows[0].format, "Bank");
        assert_eq!(
            rows[0].counts,
            "8 rows | 4 new | 2 known | 1 skipped | 1 errors"
        );
        assert!(!rows[0].failed);
        assert_eq!(rows[0].message, "");
        assert_eq!(rows[1].name, "junk.csv");
        assert_eq!(rows[1].format, "—");
        assert!(rows[1].failed);
        assert!(rows[1].counts.is_empty());
        assert!(rows[1].message.contains("foo"));
        assert!(rows[1].message.contains("bar"));
    }

    #[test]
    fn row_error_lines_are_file_prefixed_and_description_free() {
        let files = vec![
            ok_file(
                "a.csv",
                Some(CsvFormat::Simple),
                ImportReport {
                    rows_read: 3,
                    imported: 1,
                    already_known: 0,
                    duplicate_in_file: 0,
                    skipped_by_status: 0,
                    row_errors: vec![
                        RowError {
                            line: 2,
                            message: "invalid date zz (expected MM/DD/YYYY)".to_string(),
                        },
                        RowError {
                            line: 4,
                            message: "empty description".to_string(),
                        },
                    ],
                },
            ),
            failed_file("junk.csv"),
        ];
        let lines = row_error_lines(&files);
        assert_eq!(
            lines,
            vec![
                "a.csv: line 2: invalid date zz (expected MM/DD/YYYY)".to_string(),
                "a.csv: line 4: empty description".to_string(),
            ]
        );
    }

    #[test]
    fn needs_save_only_when_something_was_imported() {
        let mut report = app::import::MultiImportReport::default();
        assert!(!needs_save(&report), "nothing imported -> no save");

        // All-known re-import: rows read but nothing new -> no save.
        report.totals.rows_read = 5;
        report.totals.already_known = 5;
        assert!(!needs_save(&report));

        // One new row -> save.
        report.totals.imported = 1;
        assert!(needs_save(&report));

        // Failed files alone never trigger a save.
        let mut failed = app::import::MultiImportReport::default();
        failed.files.push(failed_file("junk.csv"));
        failed.totals.files_failed = 1;
        assert!(!needs_save(&failed));
    }
}
