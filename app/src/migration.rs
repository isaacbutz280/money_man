//! Legacy (v1) → schema v2 migration (Phase 2).
//!
//! # Workflow (13 steps, in order)
//!
//! 1. Read the source file (never modified — no code path in this module ever
//!    writes to the source; identical source/destination paths are rejected).
//! 2. Deserialize the legacy representation ([`crate::legacy::LegacyAccount`]).
//! 3. Build the new v2 account in memory (envelopes with stable ids, the
//!    Ignore bucket, the canonical transaction collection).
//! 4. Convert money: legacy floats → exact minor units (documented rounding
//!    policy; un-representable values abort the migration).
//! 5. Generate canonical transactions: parse every legacy pipe string, group
//!    identical date+description+amount records (duplicates merged, keyed by
//!    their [`crate::fingerprint`] id; allocations preserved in every
//!    referencing bucket).
//! 6. Rebuild envelope references: transaction ids (sorted by `(date, id)`) +
//!    transaction-side allocations.
//! 7. Validate invariants ([`crate::validation::validate_account`]); structural
//!    errors abort before anything is written.
//! 8. Generate the migration report (structured, serializable, displayable).
//! 9. Serialize the v2 account (before touching the destination).
//! 10. Atomically write to a **separate** destination (temp file + rename;
//!     existing destinations require explicit `overwrite` authorization).
//! 11. Reopen the destination with the v2 reader ([`crate::Account::open`]).
//! 12. Validate the reopened account.
//! 13. Return the report.
//!
//! Failure guarantees: on any error the source file is byte-for-byte unchanged
//! and no misleading partial destination exists (serialization happens before
//! the write; the write itself is atomic; a failed reopen cannot happen after
//! a successful write unless the file was corrupted externally — which is
//! reported as `ReopenFailed`).
//!
//! # Duplicate merging
//!
//! Legacy records with identical date + description + amount are merged into
//! one canonical record keyed by its bank fingerprint id
//! (`bank:v1:<sha256>`, see [`crate::fingerprint`]). Every bucket that
//! referenced a copy keeps a reference + allocation. Within-bucket duplicate
//! copies are counted as merges; cross-bucket identical strings are treated as
//! splits (one record, one allocation per distinct bucket). The per-bucket
//! share is the amount divided evenly (truncated toward zero); any leftover
//! minor units are reported as an allocation discrepancy — never silently
//! absorbed, and never used to alter balances.
//!
//! Envelope ids are slugs of the legacy names (lowercase, non-alphanumerics →
//! `_`, runs collapsed, trimmed; collisions get `_2`, `_3`, ...). They are
//! stable across later renames.
//!
//! # What is NOT done
//!
//! * No auto-migration on startup (explicit call only).
//! * No new transfer records; transfers are not part of legacy files (the
//!   `envelope_transfer` variant stays empty).
//! * No pending-import queue (Phase 3); `pending_transaction_ids` and
//!   `undo_stack` are always empty after migration.
//! * Balances are copied verbatim; they are never recomputed or "forced" to
//!   match allocations.

use crate::{
    envelope::{self, Envelope},
    fingerprint, import,
    legacy::{parse_legacy_transaction, LegacyAccount},
    money::{Money, MoneyError},
    portfolio::{TxState, IGNORE_BUCKET_NAME},
    transaction::{BankTransaction, EnvelopeAllocation, Transaction},
    validation::{validate_account, validate_balances},
    vope::Vope,
    Account, SCHEMA_VERSION,
};
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    error, fmt, fs,
    path::{Path, PathBuf},
};

/// How a legacy migration treats the legacy transactions.
///
/// * [`HistoryMode::Preserve`] (the default) keeps each transaction's legacy
///   allocation shares and populates the reconciliation diagnostics.
/// * [`HistoryMode::Archive`] archives every canonical transaction into the
///   ignore bucket and preserves each envelope's stored balance/budget as its
///   opening balance, so re-importing the old bank CSVs classifies every row
///   as already known.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum HistoryMode {
    /// Preserve legacy allocation shares (default).
    #[default]
    Preserve,
    /// Archive all transactions into the ignore bucket; envelopes keep their
    /// stored balances as opening balances.
    Archive,
}

/// Options controlling a legacy migration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MigrationOptions {
    /// Replace the destination file if it already exists.
    pub overwrite: bool,
    /// How to treat the legacy transactions.
    pub history: HistoryMode,
}

impl Default for MigrationOptions {
    fn default() -> Self {
        MigrationOptions {
            overwrite: false,
            history: HistoryMode::Preserve,
        }
    }
}

/// One row of the archive report's per-envelope table.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ArchiveEnvelopeRow {
    /// Stable envelope id.
    pub vope_id: String,
    /// Envelope display name.
    pub vope_name: String,
    /// Stored budget (minor units), preserved verbatim.
    pub budget_minor: i64,
    /// Stored balance preserved as the opening balance (minor units).
    pub opening_balance_minor: i64,
}

/// Errors produced by [`migrate_legacy_file`].
#[derive(Debug)]
pub enum MigrationError {
    /// The source file does not exist.
    SourceMissing(PathBuf),
    /// The source file exists but could not be read.
    SourceUnreadable {
        path: PathBuf,
        source: std::io::Error,
    },
    /// Source and destination resolve to the same file (refused even with
    /// `overwrite`: migrating onto itself would destroy the only legacy copy).
    SameSourceAndDestination(PathBuf),
    /// The destination exists and `overwrite` was not authorized.
    DestinationExists(PathBuf),
    /// The source is not a valid legacy account file.
    LegacyFormat {
        path: PathBuf,
        source: serde_json::Error,
    },
    /// A legacy amount cannot be represented as minor units (NaN/inf/overflow).
    AmountConversion {
        vope: String,
        value: f64,
        error: MoneyError,
    },
    /// The built account failed structural validation (nothing was written).
    ValidationFailed { issues: Vec<String> },
    /// Serializing the v2 account failed (source untouched).
    SerializeFailed { source: serde_json::Error },
    /// The atomic write failed (source untouched; no partial destination).
    WriteFailed {
        path: PathBuf,
        source: std::io::Error,
    },
    /// The written destination could not be reopened/validated (the file
    /// exists but is not loadable — the caller should investigate before
    /// deleting anything).
    ReopenFailed { path: PathBuf, reason: String },
    /// Archive-mode verification failed: the migrated budget/balance totals do
    /// not equal the legacy totals (the migration must not silently drop or
    /// invent money).
    ArchiveTotalsMismatch {
        migrated_budget_minor: i64,
        migrated_balance_minor: i64,
        legacy_budget_minor: i64,
        legacy_balance_minor: i64,
    },
}

impl fmt::Display for MigrationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MigrationError::SourceMissing(p) => {
                write!(f, "migration source does not exist: {:?}", p)
            }
            MigrationError::SourceUnreadable { path, source } => {
                write!(f, "could not read migration source {:?}: {}", path, source)
            }
            MigrationError::SameSourceAndDestination(p) => {
                write!(
                    f,
                    "migration source and destination are the same file ({:?}); \
                     refusing to migrate an account onto itself",
                    p
                )
            }
            MigrationError::DestinationExists(p) => {
                write!(
                    f,
                    "migration destination already exists: {:?} (pass overwrite=true to replace it)",
                    p
                )
            }
            MigrationError::LegacyFormat { path, source } => {
                write!(
                    f,
                    "migration source {:?} is not a valid legacy account: {}",
                    path, source
                )
            }
            MigrationError::AmountConversion { vope, value, error } => {
                write!(
                    f,
                    "legacy amount {} in envelope {:?} cannot be converted to minor units: {}",
                    value, vope, error
                )
            }
            MigrationError::ValidationFailed { issues } => {
                write!(
                    f,
                    "migrated account failed structural validation (nothing was written):\n{}",
                    issues.join("\n")
                )
            }
            MigrationError::SerializeFailed { source } => {
                write!(f, "could not serialize migrated account: {}", source)
            }
            MigrationError::WriteFailed { path, source } => {
                write!(
                    f,
                    "could not write migrated account to {:?}: {}",
                    path, source
                )
            }
            MigrationError::ReopenFailed { path, reason } => {
                write!(
                    f,
                    "migrated file {:?} was written but could not be reopened: {} \
                     (the source file is unchanged; investigate before deleting the destination)",
                    path, reason
                )
            }
            MigrationError::ArchiveTotalsMismatch {
                migrated_budget_minor,
                migrated_balance_minor,
                legacy_budget_minor,
                legacy_balance_minor,
            } => {
                write!(
                    f,
                    "archive verification failed: migrated budget/balance totals {} / {} minor \
                     do not match legacy totals {} / {} minor (nothing was written)",
                    migrated_budget_minor,
                    migrated_balance_minor,
                    legacy_budget_minor,
                    legacy_balance_minor
                )
            }
        }
    }
}

impl error::Error for MigrationError {}

/// One structured warning for the report's diagnostics. Reports never print
/// `message` by default; it is only shown in verbose mode (and then with
/// transaction descriptions, which the default output never includes).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WarningRecord {
    /// Machine-readable code, e.g. `allocation_sum_mismatch`.
    pub code: String,
    /// Human-readable detail (may contain a description; verbose only).
    pub message: String,
    /// Legacy transaction date (`YYYY-MM-DD`), when the warning is about one.
    #[serde(default)]
    pub date: Option<String>,
    /// Transaction description (never printed unless verbose).
    #[serde(default)]
    pub description: Option<String>,
    /// Transaction amount in minor units, when known.
    #[serde(default)]
    pub amount_minor: Option<i64>,
    /// Number of buckets the transaction was split across (splits only).
    #[serde(default)]
    pub bucket_count: Option<usize>,
    /// Minor units left unallocated by the share rule (mismatch codes).
    #[serde(default)]
    pub leftover_minor: Option<i64>,
}

/// Warning codes whose records carry unallocated money; the report sums
/// their `leftover_minor` into a "total unallocated" figure.
const MISMATCH_CODES: &[&str] = &["allocation_sum_mismatch"];

/// Within-envelope duplicate diagnostics (Phase 3b). "Extra copies" are
/// occurrences of a canonical record inside a bucket that already carries it;
/// extra money uses the migration share rule (extra copies x per-bucket
/// share) and feeds the reconciliation table's `extra_dup` column.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct DuplicateDiagnostics {
    /// Canonical records with at least one within-envelope extra copy.
    pub duplicate_groups: usize,
    /// Total within-envelope extra copies merged.
    pub extra_copies_merged: usize,
    /// Total money in extra copies (minor units, signed).
    pub extra_money_minor: i64,
    /// Envelopes carrying extra money, sorted by absolute extra descending
    /// (ties by id), limited to the top 10.
    pub top_extra_envelopes: Vec<EnvelopeExtra>,
}

/// One envelope's share of within-envelope duplicate extra money.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EnvelopeExtra {
    /// Envelope id (stable slug).
    pub vope_id: String,
    /// Envelope display name.
    pub vope_name: String,
    /// Extra money attributable to this envelope (minor units, signed).
    pub extra_minor: i64,
}

/// Ignore-overlap diagnostics (Phase 3b): canonical records that live in the
/// Ignore bucket AND carry one or more envelope allocations. The ignore bucket
/// takes precedence in `Portfolio::state_of`, so overlaps resolve to Ignored.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct IgnoreOverlapDiagnostics {
    /// Canonical records in the Ignore bucket AND in >=1 envelope.
    pub overlap_count: usize,
    /// Of those, final state Ignored.
    pub state_ignored_count: usize,
    /// Of those, final state Assigned (always 0 for migrated files: the
    /// ignore bucket takes precedence).
    pub state_assigned_count: usize,
    /// Overlaps carrying unallocated money (amount minus all allocations).
    pub unallocated_count: usize,
    /// Total money left unallocated on overlap records (minor units, signed).
    pub unallocated_minor: i64,
}

/// Split-size histogram for multi-bucket canonical records (Phase 3b),
/// matching the report's `split_transaction_count` bucketing rule.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct SplitHistogram {
    /// Split across exactly 2 buckets.
    pub two_buckets: usize,
    /// Split across 3-5 buckets.
    pub three_to_five: usize,
    /// Split across 6-10 buckets.
    pub six_to_ten: usize,
    /// Split across 11 or more buckets.
    pub eleven_plus: usize,
    /// Total amount (minor units, signed) of the 11+ group.
    pub eleven_plus_amount_minor: i64,
}

/// One envelope's balance reconciliation row (Phase 3b diagnostics). The
/// stored-vs-allocation-implied convention matches
/// [`crate::validation::validate_balances`]: `delta = persisted - sum of the
/// envelope's allocations`. `extra_dup` attributes within-envelope duplicate
/// extra copies (migration share rule) to the envelope holding them, and
/// `residual = delta - extra_dup` is what remains unexplained.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReconciliationRow {
    /// Envelope id (stable slug).
    pub vope_id: String,
    /// Envelope display name.
    pub vope_name: String,
    /// Stored `actual_amount` (minor units).
    pub persisted_minor: i64,
    /// Sum of allocations to this envelope (minor units).
    pub allocation_sum_minor: i64,
    /// `persisted_minor - allocation_sum_minor`.
    pub delta_minor: i64,
    /// Money in within-envelope duplicate extra copies (share rule).
    pub extra_dup_minor: i64,
    /// `delta_minor - extra_dup_minor`.
    pub residual_minor: i64,
    /// Canonical transactions with an allocation to this envelope.
    pub transaction_count: usize,
}

/// Structured result of a successful migration. Serializable and displayable;
/// callers (GUI, CLI, tests) can inspect every count without re-parsing files.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MigrationReport {
    /// Source file that was migrated.
    pub source_path: String,
    /// Destination file that was written.
    pub destination_path: String,
    /// Format detected in the source (always the unversioned legacy format).
    pub source_format: String,
    /// Schema version of the written file.
    pub destination_schema_version: u32,
    /// Account name preserved from the legacy file.
    pub account_name: String,
    /// Account date string preserved from the legacy file.
    pub account_date: String,
    /// Envelope count in the legacy file (excluding the ignore bucket).
    pub legacy_envelope_count: usize,
    /// Envelope count in the migrated file (excluding the ignore bucket).
    pub migrated_envelope_count: usize,
    /// Name of the legacy ignore bucket (may be "Ignored", "ignore", ...).
    pub legacy_ignore_bucket_name: String,
    /// Name of the migrated ignore bucket (always "Ignore").
    pub migrated_ignore_bucket_name: String,
    /// Legacy transaction string occurrences processed (envelopes + ignore).
    pub legacy_transaction_occurrences: usize,
    /// Canonical transaction records created.
    pub canonical_transactions_created: usize,
    /// Duplicate copies merged (occurrences beyond the first per unique record).
    pub duplicate_copies_merged: usize,
    /// Merges that happened within a single bucket (re-import/double-record).
    pub within_bucket_duplicate_merges: usize,
    /// Canonical transactions referenced by two or more distinct buckets.
    pub split_transaction_count: usize,
    /// Canonical transactions referenced by the Ignore bucket.
    pub ignore_transaction_count: usize,
    /// Canonical transactions whose allocations do not sum to the amount.
    pub allocation_discrepancy_count: usize,
    /// Sum of canonical transaction amounts (minor units).
    pub total_original_amount_minor: i64,
    /// Sum of all allocations (minor units).
    pub total_allocated_amount_minor: i64,
    /// Legacy cached `budgeted` total (minor units).
    pub legacy_budgeted_minor: i64,
    /// Migrated derived budgeted total (minor units).
    pub migrated_budgeted_minor: i64,
    /// Legacy cached `holdings` total (minor units).
    pub legacy_holdings_minor: i64,
    /// Migrated derived holdings total (minor units).
    pub migrated_holdings_minor: i64,
    /// Envelopes (excluding ignore) whose actual balance is negative.
    pub overdrawn_envelope_count: usize,
    /// Legacy transaction strings that could not be parsed/migrated.
    pub unmigratable_record_count: usize,
    /// Human-readable warnings (normalizations, discrepancies, un-migratable
    /// records, validation warnings). Never empty unless truly clean.
    pub warnings: Vec<String>,
    /// Structured per-warning diagnostics backing the report's
    /// "warnings by code" section and verbose mode. `allocation_sum_mismatch`
    /// is emitted once per transaction by the migration's split bookkeeping;
    /// the validation pass skips that code to avoid double-reporting.
    #[serde(default)]
    pub warning_records: Vec<WarningRecord>,
    /// Per-envelope balance reconciliation rows, sorted by absolute delta
    /// descending (ties broken by envelope id). One row per envelope,
    /// ignore bucket excluded.
    #[serde(default)]
    pub reconciliation: Vec<ReconciliationRow>,
    /// Within-envelope duplicate diagnostics.
    #[serde(default)]
    pub duplicate_diagnostics: DuplicateDiagnostics,
    /// Ignore-overlap diagnostics.
    #[serde(default)]
    pub ignore_overlap_diagnostics: IgnoreOverlapDiagnostics,
    /// Split-size histogram for multi-bucket records.
    #[serde(default)]
    pub split_histogram: SplitHistogram,
    /// History mode used for this migration. Archive mode replaces the
    /// reconciliation diagnostics with the archive summary below.
    #[serde(default)]
    pub history_mode: HistoryMode,
    /// Earliest archived transaction date (ISO), archive mode only.
    #[serde(default)]
    pub archived_date_min: Option<String>,
    /// Latest archived transaction date (ISO), archive mode only.
    #[serde(default)]
    pub archived_date_max: Option<String>,
    /// Per-envelope archive table (id, name, budget, opening balance),
    /// sorted by envelope id. Archive mode only.
    #[serde(default)]
    pub archive_envelopes: Vec<ArchiveEnvelopeRow>,
    /// Sum of migrated envelope budgets (minor units), archive mode.
    #[serde(default)]
    pub archive_budget_total_minor: i64,
    /// Sum of migrated envelope opening balances (minor units), archive mode.
    #[serde(default)]
    pub archive_balance_total_minor: i64,
}

impl MigrationReport {
    /// Renders the full report as text.
    ///
    /// The default (non-verbose) output never contains transaction
    /// descriptions: summary counts, dollar amounts, envelope ids/names, and
    /// warning counts by code only. With `verbose`, one compact line per
    /// warning record is appended, which may include descriptions.
    pub fn render(&self, verbose: bool) -> String {
        if self.history_mode == HistoryMode::Archive {
            return self.render_archive(verbose);
        }
        let mut lines: Vec<String> = Vec::new();
        lines.push("Migration report".to_string());
        lines.push(format!(
            "  source:      {} ({})",
            self.source_path, self.source_format
        ));
        lines.push(format!(
            "  destination: {} (schema v{})",
            self.destination_path, self.destination_schema_version
        ));
        lines.push(format!(
            "  account:     {} ({})",
            self.account_name, self.account_date
        ));
        lines.push(format!(
            "  envelopes:   {} legacy -> {} migrated",
            self.legacy_envelope_count, self.migrated_envelope_count
        ));
        lines.push(format!(
            "  ignore:      {} -> {}",
            self.legacy_ignore_bucket_name, self.migrated_ignore_bucket_name
        ));
        lines.push(format!(
            "  transactions: {} legacy occurrences -> {} canonical records",
            self.legacy_transaction_occurrences, self.canonical_transactions_created
        ));
        lines.push(format!(
            "  duplicates:  {} copies merged ({} within a single bucket)",
            self.duplicate_copies_merged, self.within_bucket_duplicate_merges
        ));
        lines.push(format!(
            "  splits:      {} | ignore-routed: {} | allocation discrepancies: {}",
            self.split_transaction_count,
            self.ignore_transaction_count,
            self.allocation_discrepancy_count
        ));
        lines.push(format!(
            "  amounts:     original {} minor / allocated {} minor (diff {})",
            self.total_original_amount_minor,
            self.total_allocated_amount_minor,
            self.total_original_amount_minor - self.total_allocated_amount_minor
        ));
        lines.push(format!(
            "  budgeted:    {} -> {} minor | holdings: {} -> {} minor",
            self.legacy_budgeted_minor,
            self.migrated_budgeted_minor,
            self.legacy_holdings_minor,
            self.migrated_holdings_minor
        ));
        lines.push(format!(
            "  overdrawn envelopes: {}",
            self.overdrawn_envelope_count
        ));
        lines.push(format!(
            "  un-migratable records: {}",
            self.unmigratable_record_count
        ));

        // Balance reconciliation table (stored vs allocation-implied).
        if !self.reconciliation.is_empty() {
            lines.push(String::new());
            lines.push(
                "  balance reconciliation (stored actual vs allocation-implied):".to_string(),
            );
            let id_w = self
                .reconciliation
                .iter()
                .map(|r| r.vope_id.chars().count())
                .max()
                .unwrap_or(2)
                .max(2);
            let name_w = self
                .reconciliation
                .iter()
                .map(|r| r.vope_name.chars().count())
                .max()
                .unwrap_or(4)
                .max(4);
            lines.push(format!(
                "    {:<id_w$} | {:<name_w$} | {:>10} | {:>12} | {:>10} | {:>10} | {:>10} | {:>4}",
                "id",
                "name",
                "stored",
                "allocations",
                "delta",
                "extra_dup",
                "residual",
                "txs",
                id_w = id_w,
                name_w = name_w
            ));
            for r in &self.reconciliation {
                lines.push(format!(
                    "    {:<id_w$} | {:<name_w$} | {:>10} | {:>12} | {:>10} | {:>10} | {:>10} | {:>4}",
                    r.vope_id,
                    r.vope_name,
                    dollars(r.persisted_minor),
                    dollars(r.allocation_sum_minor),
                    dollars(r.delta_minor),
                    dollars(r.extra_dup_minor),
                    dollars(r.residual_minor),
                    r.transaction_count,
                    id_w = id_w,
                    name_w = name_w
                ));
            }
            let nonzero = self
                .reconciliation
                .iter()
                .filter(|r| r.delta_minor != 0)
                .count();
            let abs_sum: i64 = self
                .reconciliation
                .iter()
                .map(|r| r.delta_minor.abs())
                .sum();
            let delta_sum: i64 = self.reconciliation.iter().map(|r| r.delta_minor).sum();
            lines.push(format!(
                "    totals: {} envelope(s) with non-zero delta | sum|delta| {} | sum delta {}",
                nonzero,
                dollars(abs_sum),
                dollars(delta_sum)
            ));
        }

        // Duplicate / overlap / split-size diagnostics.
        let dd = &self.duplicate_diagnostics;
        lines.push(String::new());
        lines.push("  duplicates (within envelope):".to_string());
        lines.push(format!(
            "    groups: {} | extra copies merged: {} | extra money: {}",
            dd.duplicate_groups,
            dd.extra_copies_merged,
            dollars(dd.extra_money_minor)
        ));
        if dd.top_extra_envelopes.is_empty() {
            lines.push("    top envelopes by extra money: (none)".to_string());
        } else {
            lines.push("    top envelopes by extra money:".to_string());
            for e in &dd.top_extra_envelopes {
                lines.push(format!(
                    "      {} ({}) extra {}",
                    e.vope_id,
                    e.vope_name,
                    dollars(e.extra_minor)
                ));
            }
        }
        let io = &self.ignore_overlap_diagnostics;
        lines.push(String::new());
        lines.push("  ignore overlap:".to_string());
        lines.push(format!(
            "    transactions in ignore AND in >=1 envelope: {}",
            io.overlap_count
        ));
        lines.push(format!(
            "    final state: ignored {} | assigned {} (ignore takes precedence)",
            io.state_ignored_count, io.state_assigned_count
        ));
        lines.push(format!(
            "    unallocated money: {} transaction(s), {}",
            io.unallocated_count,
            dollars(io.unallocated_minor)
        ));
        let sh = &self.split_histogram;
        lines.push(String::new());
        lines.push("  split sizes (multi-bucket transactions):".to_string());
        lines.push(format!(
            "    2 buckets: {} | 3-5: {} | 6-10: {} | 11+: {} (total {})",
            sh.two_buckets,
            sh.three_to_five,
            sh.six_to_ten,
            sh.eleven_plus,
            dollars(sh.eleven_plus_amount_minor)
        ));

        // Warnings by code (counts only — never per-item lines by default).
        if !self.warning_records.is_empty() {
            let mut counts: Vec<(&str, usize)> = Vec::new();
            for rec in &self.warning_records {
                match counts.iter_mut().find(|(c, _)| *c == rec.code.as_str()) {
                    Some((_, n)) => *n += 1,
                    None => counts.push((rec.code.as_str(), 1)),
                }
            }
            counts.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
            lines.push(String::new());
            lines.push("  warnings by code:".to_string());
            for (code, n) in &counts {
                let mut line = format!("    {}: {}", code, n);
                if MISMATCH_CODES.contains(code) {
                    let leftover: i64 = self
                        .warning_records
                        .iter()
                        .filter(|r| r.code.as_str() == *code)
                        .filter_map(|r| r.leftover_minor)
                        .sum();
                    line.push_str(&format!(
                        " (unallocated {})",
                        Money::from_minor_units(leftover)
                    ));
                }
                lines.push(line);
            }
        } else if !self.warnings.is_empty() {
            lines.push(String::new());
            lines.push(format!(
                "  warnings: {} (no structured records available)",
                self.warnings.len()
            ));
        }

        // Verbose: one compact line per warning record.
        if verbose && !self.warning_records.is_empty() {
            lines.push(String::new());
            lines.push("  warnings (verbose):".to_string());
            for rec in &self.warning_records {
                lines.push(format!("    {}", verbose_warning_line(rec)));
            }
        }

        lines.join("\n")
    }

    /// Renders the archive-mode report. Archive mode archives every legacy
    /// transaction into the ignore bucket, so the reconciliation table (shares
    /// and discrepancies) is replaced by counts, the archived date range, and
    /// a per-envelope budget/balance table.
    fn render_archive(&self, _verbose: bool) -> String {
        let mut lines: Vec<String> = Vec::new();
        lines.push("Migration report (archive mode)".to_string());
        lines.push(format!(
            "  source:      {} ({})",
            self.source_path, self.source_format
        ));
        lines.push(format!(
            "  destination: {} (schema v{})",
            self.destination_path, self.destination_schema_version
        ));
        lines.push(format!(
            "  account:     {} ({})",
            self.account_name, self.account_date
        ));
        lines.push(format!(
            "  envelopes:   {} legacy -> {} migrated",
            self.legacy_envelope_count, self.migrated_envelope_count
        ));
        lines.push(format!(
            "  transactions: {} legacy occurrences -> {} canonical records archived ({} duplicate copies merged)",
            self.legacy_transaction_occurrences,
            self.canonical_transactions_created,
            self.duplicate_copies_merged
        ));
        match (&self.archived_date_min, &self.archived_date_max) {
            (Some(min), Some(max)) => {
                lines.push(format!("  archived date range: {} .. {}", min, max));
            }
            _ => {
                lines.push("  archived date range: (none)".to_string());
            }
        }
        lines.push(format!(
            "  budget total: {} | balance (opening) total: {} | overdrawn envelopes: {}",
            dollars(self.archive_budget_total_minor),
            dollars(self.archive_balance_total_minor),
            self.overdrawn_envelope_count
        ));

        // Per-envelope archive table.
        if !self.archive_envelopes.is_empty() {
            lines.push(String::new());
            lines.push("  archived envelopes:".to_string());
            let id_w = self
                .archive_envelopes
                .iter()
                .map(|r| r.vope_id.chars().count())
                .max()
                .unwrap_or(2)
                .max(2);
            let name_w = self
                .archive_envelopes
                .iter()
                .map(|r| r.vope_name.chars().count())
                .max()
                .unwrap_or(4)
                .max(4);
            lines.push(format!(
                "    {:<id_w$} | {:<name_w$} | {:>12} | {:>18}",
                "id", "name", "budget", "balance (opening)"
            ));
            for row in &self.archive_envelopes {
                lines.push(format!(
                    "    {:<id_w$} | {:<name_w$} | {:>12} | {:>18}",
                    row.vope_id,
                    row.vope_name,
                    dollars(row.budget_minor),
                    dollars(row.opening_balance_minor)
                ));
            }
        }

        lines.join("\n")
    }
}

impl fmt::Display for MigrationReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.render(false))
    }
}

/// One compact verbose line for a warning record: structured transaction
/// records render as `date | description | amount | buckets | leftover`;
/// anything else falls back to its message. Whole-struct Debug dumps (which
/// some validation messages embed) are never printed.
fn verbose_warning_line(rec: &WarningRecord) -> String {
    if let (Some(date), Some(desc), Some(amount), Some(buckets), Some(leftover)) = (
        rec.date.as_deref(),
        rec.description.as_deref(),
        rec.amount_minor,
        rec.bucket_count,
        rec.leftover_minor,
    ) {
        return format!(
            "{} | {} | {} | {} bucket(s) | leftover {} minor",
            date,
            truncate_description(desc, 40),
            Money::from_minor_units(amount),
            buckets,
            leftover
        );
    }
    let dump_markers = [
        "BankTransaction {",
        "BankTransaction{",
        "EnvelopeTransfer {",
        "EnvelopeTransfer{",
    ];
    if dump_markers.iter().any(|m| rec.message.contains(m)) {
        return format!("{}: (transaction details omitted)", rec.code);
    }
    rec.message.clone()
}

/// Renders minor units as a dollar amount (`$-42.10`), matching Money's
/// Display convention used throughout the report.
fn dollars(minor: i64) -> String {
    Money::from_minor_units(minor).to_string()
}

/// Truncates a description to at most `max` chars (UTF-8 safe), marking
/// truncation with `...`.
fn truncate_description(desc: &str, max: usize) -> String {
    if desc.chars().count() <= max {
        return desc.to_string();
    }
    let mut out: String = desc.chars().take(max.saturating_sub(3)).collect();
    out.push_str("...");
    out
}

/// One legacy transaction string occurrence, grouped by content identity.
struct TxGroup {
    date: chrono::NaiveDate,
    desc: String,
    amount: Money,
    /// Distinct buckets referencing this record, in first-occurrence order.
    buckets: Vec<BucketRef>,
    /// Total occurrences across all buckets (duplicates merged into one).
    occurrences: usize,
    /// Occurrences within a single bucket beyond the first (within-bucket merges).
    within_bucket_extra: usize,
    /// Per-bucket within-bucket extra counts (for per-envelope diagnostics).
    within_extra_by_bucket: Vec<(BucketRef, usize)>,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum BucketRef {
    Envelope(usize),
    Ignore,
}

/// Which legacy bucket a string came from (for diagnostics).
fn bucket_label(bucket: &BucketRef, envelopes: &IndexMap<String, Envelope>) -> String {
    match bucket {
        BucketRef::Envelope(i) => match envelopes.get_index(*i) {
            Some((_, v)) => format!("envelope {:?}", v.name),
            None => format!("envelope #{}", i),
        },
        BucketRef::Ignore => "ignore bucket".to_string(),
    }
}

/// Parses one legacy bucket's transaction strings into content-identity
/// groups, recording un-migratable records as warnings.
#[allow(clippy::too_many_arguments)]
fn collect_transactions(
    bucket: BucketRef,
    strings: &[String],
    envelopes: &IndexMap<String, Envelope>,
    groups: &mut Vec<TxGroup>,
    group_index: &mut HashMap<(chrono::NaiveDate, String, i64), usize>,
    unmigratable: &mut Vec<(String, String)>,
    occurrences: &mut usize,
    warnings: &mut Vec<String>,
    records: &mut Vec<WarningRecord>,
) {
    for s in strings {
        *occurrences += 1;
        match parse_legacy_transaction(s) {
            Ok(t) => {
                let key = (t.date, t.desc.clone(), t.amount.minor_units());
                match group_index.get(&key) {
                    Some(&gi) => {
                        let g = &mut groups[gi];
                        g.occurrences += 1;
                        if g.buckets.contains(&bucket) {
                            // Duplicate copy within the same bucket.
                            g.within_bucket_extra += 1;
                            match g
                                .within_extra_by_bucket
                                .iter_mut()
                                .find(|(b, _)| *b == bucket)
                            {
                                Some((_, n)) => *n += 1,
                                None => g.within_extra_by_bucket.push((bucket, 1)),
                            };
                        } else {
                            g.buckets.push(bucket);
                        }
                    }
                    None => {
                        group_index.insert(key, groups.len());
                        groups.push(TxGroup {
                            date: t.date,
                            desc: t.desc,
                            amount: t.amount,
                            buckets: vec![bucket],
                            occurrences: 1,
                            within_bucket_extra: 0,
                            within_extra_by_bucket: Vec::new(),
                        });
                    }
                }
            }
            Err(e) => {
                let label = bucket_label(&bucket, envelopes);
                unmigratable.push((label.clone(), s.clone()));
                warnings.push(format!(
                    "un-migratable transaction record in {}: {:?} ({})",
                    label, s, e
                ));
                records.push(WarningRecord {
                    code: "unmigratable_record".to_string(),
                    message: format!(
                        "un-migratable transaction record in {}: {} ({})",
                        label, s, e
                    ),
                    date: None,
                    description: None,
                    amount_minor: None,
                    bucket_count: None,
                    leftover_minor: None,
                });
            }
        }
    }
}

/// Converts a legacy float amount to minor units, mapping failures to a
/// migration error with context.
fn convert_legacy_amount(vope: &str, value: f64) -> Result<Money, MigrationError> {
    Money::from_f64_rounded(value).map_err(|e| MigrationError::AmountConversion {
        vope: vope.to_string(),
        value,
        error: e,
    })
}

/// Migrates a legacy account file to schema v2 in [`HistoryMode::Preserve`].
///
/// * The source is never written, renamed or deleted.
/// * The destination must not exist unless `overwrite` is `true`.
/// * Source and destination must not resolve to the same file.
/// * On success the destination is a valid v2 file that reopens cleanly, and
///   a structured [`MigrationReport`] is returned.
pub fn migrate_legacy_file(
    source: &Path,
    destination: &Path,
    overwrite: bool,
) -> Result<MigrationReport, MigrationError> {
    migrate_legacy_file_with_options(
        source,
        destination,
        MigrationOptions {
            overwrite,
            history: HistoryMode::Preserve,
        },
    )
}

/// Migrates a legacy account file to schema v2 with explicit options.
///
/// The same guarantees as [`migrate_legacy_file`] apply. `options.history`
/// selects [`HistoryMode::Preserve`] (default; keeps legacy allocation shares
/// and reconciliation diagnostics) or [`HistoryMode::Archive`] (archives every
/// legacy transaction into the ignore bucket and preserves each envelope's
/// stored balance/budget as its opening balance).
pub fn migrate_legacy_file_with_options(
    source: &Path,
    destination: &Path,
    options: MigrationOptions,
) -> Result<MigrationReport, MigrationError> {
    // -- Step 1: guard the source and destination -------------------------
    if !source.exists() {
        return Err(MigrationError::SourceMissing(source.to_path_buf()));
    }
    if same_file(source, destination) {
        return Err(MigrationError::SameSourceAndDestination(
            source.to_path_buf(),
        ));
    }
    if destination.exists() && !options.overwrite {
        return Err(MigrationError::DestinationExists(destination.to_path_buf()));
    }

    let history = options.history;

    // -- Step 2: read + deserialize the legacy representation --------------
    let raw = fs::read(source).map_err(|e| MigrationError::SourceUnreadable {
        path: source.to_path_buf(),
        source: e,
    })?;
    let legacy: LegacyAccount =
        serde_json::from_slice(&raw).map_err(|e| MigrationError::LegacyFormat {
            path: source.to_path_buf(),
            source: e,
        })?;

    let mut warnings: Vec<String> = Vec::new();
    let mut records: Vec<WarningRecord> = Vec::new();

    // -- Steps 3-6: build the v2 account in memory -------------------------
    let mut envelopes: IndexMap<String, Envelope> = IndexMap::new();
    let mut used_envelope_ids: HashSet<String> = HashSet::new();

    for legacy_vope in legacy.port.envelopes.iter() {
        let budget = convert_legacy_amount(&legacy_vope.name, legacy_vope.budget.amount)?;
        let actual = convert_legacy_amount(&legacy_vope.name, legacy_vope.actual_amount.amount)?;
        // Slug of the legacy name; collisions get `_2`, `_3`, ... in file
        // order. The id is stable across later renames.
        let id = envelope::unique_slug_id(&legacy_vope.name, &mut used_envelope_ids);
        let mut env = Envelope::new(legacy_vope.name.clone(), budget).with_actual(actual);
        if history == HistoryMode::Archive {
            // Archive mode preserves the stored balance as the envelope's
            // opening balance, so the envelope's identity is unchanged after
            // its transactions are archived away.
            env = env.with_opening_balance(actual);
        }
        envelopes.insert(id, env);
    }

    // Ignore bucket: recognized spellings normalize to the canonical name;
    // anything else is still treated as the ignore bucket (it is identified by
    // the dedicated `ignored` slot) but flagged.
    let legacy_ignore_name = legacy.port.ignored.name.clone();
    let recognized = legacy_ignore_name.eq_ignore_ascii_case("ignore")
        || legacy_ignore_name.eq_ignore_ascii_case("ignored");
    if !recognized {
        let msg = format!(
            "legacy ignore bucket named {} is not a recognized spelling; \
             normalized to {}",
            legacy_ignore_name, IGNORE_BUCKET_NAME
        );
        warnings.push(msg.clone());
        records.push(WarningRecord {
            code: "ignore_bucket_name".to_string(),
            message: msg,
            date: None,
            description: None,
            amount_minor: None,
            bucket_count: None,
            leftover_minor: None,
        });
    } else if legacy_ignore_name != IGNORE_BUCKET_NAME {
        let msg = format!(
            "legacy ignore bucket named {} normalized to {}",
            legacy_ignore_name, IGNORE_BUCKET_NAME
        );
        warnings.push(msg.clone());
        records.push(WarningRecord {
            code: "ignore_bucket_name".to_string(),
            message: msg,
            date: None,
            description: None,
            amount_minor: None,
            bucket_count: None,
            leftover_minor: None,
        });
    }
    let ignore_budget =
        convert_legacy_amount(&legacy_ignore_name, legacy.port.ignored.budget.amount)?;
    let ignore_actual = convert_legacy_amount(
        &legacy_ignore_name,
        legacy.port.ignored.actual_amount.amount,
    )?;
    let mut ignore = Vope::ignore_bucket();
    ignore.budget = ignore_budget;
    if history == HistoryMode::Preserve {
        ignore.actual_amount = ignore_actual;
    }
    // Archive mode: the ignore bucket is the archive. Its balance starts at
    // zero and accumulates the archived transactions below, following the
    // Phase 3 assign-to-ignore convention (allocation + balance increment).

    // Group transaction occurrences by content identity.
    let mut groups: Vec<TxGroup> = Vec::new();
    let mut group_index: HashMap<(chrono::NaiveDate, String, i64), usize> = HashMap::new();
    let mut unmigratable: Vec<(String, String)> = Vec::new(); // (bucket label, raw string)
    let mut legacy_occurrences = 0usize;

    for (i, legacy_vope) in legacy.port.envelopes.iter().enumerate() {
        collect_transactions(
            BucketRef::Envelope(i),
            &legacy_vope.transactions,
            &envelopes,
            &mut groups,
            &mut group_index,
            &mut unmigratable,
            &mut legacy_occurrences,
            &mut warnings,
            &mut records,
        );
    }
    collect_transactions(
        BucketRef::Ignore,
        &legacy.port.ignored.transactions,
        &envelopes,
        &mut groups,
        &mut group_index,
        &mut unmigratable,
        &mut legacy_occurrences,
        &mut warnings,
        &mut records,
    );

    // -- Step 5: canonical records + allocations ---------------------------
    let mut canonical: BTreeMap<String, Transaction> = BTreeMap::new();
    let mut duplicate_copies_merged = 0usize;
    let mut within_bucket_duplicate_merges = 0usize;
    let mut allocation_discrepancy_count = 0usize;
    let mut total_original = 0i64;
    let mut total_allocated = 0i64;

    for g in &groups {
        // Fingerprint id: derived from the record content, so identical
        // records can never collide (they are the same group) and distinct
        // records never share a key.
        let id = fingerprint::transaction_id(g.date, &g.desc, g.amount);

        duplicate_copies_merged += g.occurrences - 1;
        within_bucket_duplicate_merges += g.within_bucket_extra;
        total_original += g.amount.minor_units();

        // Per-bucket share: amount split evenly across distinct buckets,
        // truncated toward zero. Leftover minor units are a reported
        // discrepancy — never absorbed, never used to alter balances.
        // Preserve mode only; archive mode routes whole transactions.
        let k = g.buckets.len() as i64;
        let share = g.amount.minor_units() / k;
        let allocated = share * k;
        if history == HistoryMode::Preserve && allocated != g.amount.minor_units() {
            allocation_discrepancy_count += 1;
            let leftover = g.amount.minor_units() - allocated;
            warnings.push(format!(
                "allocation discrepancy: {} | {} | {} split across {} bucket(s) \
                 allocates {} (leftover {} minor units preserved unallocated)",
                g.date, g.desc, g.amount, k, allocated, leftover
            ));
            // Structured record backing the report's by-code section and
            // verbose mode. One record per mismatched transaction; the
            // validation pass skips `allocation_sum_mismatch` so the same
            // transaction is never reported twice.
            records.push(WarningRecord {
                code: "allocation_sum_mismatch".to_string(),
                message: format!(
                    "allocation discrepancy: {} | {} | {} split across {} bucket(s) \
                     allocates {} (leftover {} minor units preserved unallocated)",
                    g.date, g.desc, g.amount, k, allocated, leftover
                ),
                date: Some(g.date.format("%Y-%m-%d").to_string()),
                description: Some(g.desc.clone()),
                amount_minor: Some(g.amount.minor_units()),
                bucket_count: Some(g.buckets.len()),
                leftover_minor: Some(leftover),
            });
        }

        canonical.insert(
            id.clone(),
            Transaction::Bank(BankTransaction {
                date: g.date,
                description: g.desc.clone(),
                amount: g.amount,
                note: None,
                allocations: BTreeMap::new(),
            }),
        );

        if history == HistoryMode::Archive {
            // Archive mode: route the whole canonical transaction to the
            // ignore bucket, following the Phase 3 assign-to-ignore
            // convention (allocation reference + balance increment).
            ignore.push_allocation(id.clone(), g.amount);
            ignore.actual_amount += g.amount;
        } else {
            for bucket in &g.buckets {
                let alloc = Money::from_minor_units(share);
                total_allocated += share;
                match bucket {
                    BucketRef::Envelope(i) => {
                        let env_id = envelopes.get_index(*i).unwrap().0.clone();
                        envelopes
                            .get_mut(&env_id)
                            .unwrap()
                            .transaction_ids
                            .push(id.clone());
                        canonical
                            .get_mut(&id)
                            .unwrap()
                            .bank_allocations_mut()
                            .unwrap()
                            .insert(
                                env_id,
                                EnvelopeAllocation {
                                    amount: alloc,
                                    assigned_by: None,
                                    assigned_at: None,
                                },
                            );
                    }
                    BucketRef::Ignore => ignore.push_allocation(id.clone(), alloc),
                }
            }
        }
    }

    // Per-envelope transaction ids are sorted ascending by (date, id).
    for (_, env) in envelopes.iter_mut() {
        env.transaction_ids.sort_by(|a, b| {
            let da = canonical.get(a).map(|t| t.date());
            let db = canonical.get(b).map(|t| t.date());
            da.cmp(&db).then_with(|| a.cmp(b))
        });
    }

    // Archive mode: remember the canonical ids so the reopened file can be
    // verified to contain every archived transaction (this is what makes a
    // re-import classify the old rows as already known).
    let archived_ids: Vec<String> = canonical.keys().cloned().collect();

    // -- Step 3 (cont.): assemble the account ------------------------------
    let canonical_count = canonical.len();
    let port = crate::portfolio::Portfolio::assemble(envelopes, ignore, canonical);
    let account = Account::assemble(
        SCHEMA_VERSION,
        BTreeMap::new(), // no users in migrated files
        port,
        legacy.name.clone(),
        legacy.date.clone(),
        destination.to_path_buf(),
    );

    // -- Step 7: validate in memory (errors abort; warnings are reported) --
    let report_pre = validate_account(&account);
    let error_issues: Vec<String> = report_pre.errors().iter().map(|i| i.to_string()).collect();
    if !error_issues.is_empty() {
        return Err(MigrationError::ValidationFailed {
            issues: error_issues,
        });
    }
    for w in report_pre.warnings() {
        // `allocation_sum_mismatch` is already reported structurally by the
        // migration's split bookkeeping (one record per transaction, with
        // date/description/amount/leftover). Skipping the validation copy
        // avoids reporting the same transaction twice — and avoids printing
        // its whole struct via Debug.
        if w.code == "allocation_sum_mismatch" {
            continue;
        }
        // Avoid duplicating warnings we already surfaced explicitly.
        let s = w.to_string();
        if !warnings.contains(&s) {
            warnings.push(s);
        }
        records.push(WarningRecord {
            code: w.code.to_string(),
            message: w.message.clone(),
            date: None,
            description: None,
            amount_minor: None,
            bucket_count: None,
            leftover_minor: None,
        });
    }

    // -- Step 8: build the report ------------------------------------------
    let legacy_budgeted_minor =
        convert_legacy_amount("budgeted", legacy.port.budgeted.amount)?.minor_units();
    let legacy_holdings_minor =
        convert_legacy_amount("holdings", legacy.port.holdings.amount)?.minor_units();

    // Balance reconciliation: reuse validation's allocation-implied balances
    // (delta = persisted - allocation-implied) and attribute within-envelope
    // duplicate extra copies (migration share rule) to the envelope holding
    // them. Reporting only: never alters the migrated file.
    let mut extra_dup_by_env: HashMap<String, i64> = HashMap::new();
    for g in &groups {
        let k = g.buckets.len() as i64;
        let share = g.amount.minor_units() / k;
        for (bucket, extra) in &g.within_extra_by_bucket {
            if let BucketRef::Envelope(i) = bucket {
                if let Some((env_id, _)) = account.get_portfolio().view_vopes().get_index(*i) {
                    *extra_dup_by_env.entry(env_id.clone()).or_insert(0) += (*extra as i64) * share;
                }
            }
        }
    }
    let mut tx_count_by_env: HashMap<String, usize> = HashMap::new();
    for t in account.get_portfolio().view_transactions().values() {
        if let Transaction::Bank(b) = t {
            for env_id in b.allocations.keys() {
                *tx_count_by_env.entry(env_id.clone()).or_insert(0) += 1;
            }
        }
    }
    let mut reconciliation: Vec<ReconciliationRow> = validate_balances(&account)
        .into_iter()
        .map(|d| {
            let extra_dup = extra_dup_by_env.get(&d.vope_id).copied().unwrap_or(0);
            ReconciliationRow {
                vope_id: d.vope_id.clone(),
                vope_name: d.vope_name.clone(),
                persisted_minor: d.persisted.minor_units(),
                allocation_sum_minor: d.recomputed.minor_units(),
                delta_minor: d.difference.minor_units(),
                extra_dup_minor: extra_dup,
                residual_minor: d.difference.minor_units() - extra_dup,
                transaction_count: tx_count_by_env.get(&d.vope_id).copied().unwrap_or(0),
            }
        })
        .collect();
    reconciliation.sort_by(|a, b| {
        b.delta_minor
            .abs()
            .cmp(&a.delta_minor.abs())
            .then_with(|| a.vope_id.cmp(&b.vope_id))
    });

    // Duplicate / overlap / split-size diagnostics (reporting only).
    let port = account.get_portfolio();
    let mut duplicate_groups = 0usize;
    let mut extra_money_minor = 0i64;
    for g in &groups {
        if g.within_bucket_extra == 0 {
            continue;
        }
        duplicate_groups += 1;
        let k = g.buckets.len() as i64;
        let share = g.amount.minor_units() / k;
        extra_money_minor += (g.within_bucket_extra as i64) * share;
    }
    let mut top_extra_envelopes: Vec<EnvelopeExtra> = extra_dup_by_env
        .iter()
        .filter(|(_, extra)| **extra != 0)
        .map(|(id, extra)| EnvelopeExtra {
            vope_id: id.clone(),
            vope_name: port
                .view_vopes()
                .get(id)
                .map(|e| e.name.clone())
                .unwrap_or_else(|| id.clone()),
            extra_minor: *extra,
        })
        .collect();
    top_extra_envelopes.sort_by(|a, b| {
        b.extra_minor
            .abs()
            .cmp(&a.extra_minor.abs())
            .then_with(|| a.vope_id.cmp(&b.vope_id))
    });
    top_extra_envelopes.truncate(10);
    let duplicate_diagnostics = DuplicateDiagnostics {
        duplicate_groups,
        extra_copies_merged: within_bucket_duplicate_merges,
        extra_money_minor,
        top_extra_envelopes,
    };

    // Ignore overlap: canonical records in the ignore bucket AND carrying at
    // least one envelope allocation. The ignore bucket takes precedence in
    // state_of, so overlaps resolve to Ignored, not Assigned.
    let mut overlap_count = 0usize;
    let mut state_ignored_count = 0usize;
    let mut state_assigned_count = 0usize;
    let mut unallocated_count = 0usize;
    let mut unallocated_minor = 0i64;
    for g in &groups {
        let has_ignore = g.buckets.contains(&BucketRef::Ignore);
        let has_envelope = g
            .buckets
            .iter()
            .any(|b| matches!(b, BucketRef::Envelope(_)));
        if !(has_ignore && has_envelope) {
            continue;
        }
        overlap_count += 1;
        let id = fingerprint::transaction_id(g.date, &g.desc, g.amount);
        match port.state_of(&id) {
            Some(TxState::Ignored) => state_ignored_count += 1,
            Some(TxState::Assigned) => state_assigned_count += 1,
            _ => {}
        }
        let k = g.buckets.len() as i64;
        let share = g.amount.minor_units() / k;
        let leftover = g.amount.minor_units() - share * k;
        if leftover != 0 {
            unallocated_count += 1;
            unallocated_minor += leftover;
        }
    }
    let ignore_overlap_diagnostics = IgnoreOverlapDiagnostics {
        overlap_count,
        state_ignored_count,
        state_assigned_count,
        unallocated_count,
        unallocated_minor,
    };

    // Split-size histogram (same bucketing rule as split_transaction_count).
    let mut split_histogram = SplitHistogram::default();
    for g in &groups {
        let k = g.buckets.len();
        if k <= 1 {
            continue;
        }
        match k {
            2 => split_histogram.two_buckets += 1,
            3..=5 => split_histogram.three_to_five += 1,
            6..=10 => split_histogram.six_to_ten += 1,
            _ => {
                split_histogram.eleven_plus += 1;
                split_histogram.eleven_plus_amount_minor += g.amount.minor_units();
            }
        }
    }

    // Archive-mode summary: date range, per-envelope table, and totals. The
    // reconciliation diagnostics above are preserve-only and are not rendered
    // in archive mode.
    let mut archived_date_min: Option<String> = None;
    let mut archived_date_max: Option<String> = None;
    let mut archive_envelopes: Vec<ArchiveEnvelopeRow> = Vec::new();
    let mut archive_budget_total_minor = 0i64;
    let mut archive_balance_total_minor = 0i64;
    if history == HistoryMode::Archive {
        let dates: Vec<_> = account
            .get_portfolio()
            .view_transactions()
            .values()
            .map(|t| t.date())
            .collect();
        if let (Some(min), Some(max)) = (dates.iter().min().copied(), dates.iter().max().copied()) {
            archived_date_min = Some(min.format("%Y-%m-%d").to_string());
            archived_date_max = Some(max.format("%Y-%m-%d").to_string());
        }
        for (id, env) in account.get_portfolio().view_vopes() {
            archive_budget_total_minor += env.budget.minor_units();
            archive_balance_total_minor += env.opening_balance_minor.minor_units();
            archive_envelopes.push(ArchiveEnvelopeRow {
                vope_id: id.clone(),
                vope_name: env.name.clone(),
                budget_minor: env.budget.minor_units(),
                opening_balance_minor: env.opening_balance_minor.minor_units(),
            });
        }
        archive_envelopes.sort_by(|a, b| a.vope_id.cmp(&b.vope_id));

        // Verification: the migrated budget/balance totals must equal the
        // legacy totals (the migration must not drop or invent money).
        let mut legacy_budget_total = 0i64;
        let mut legacy_balance_total = 0i64;
        for v in &legacy.port.envelopes {
            legacy_budget_total += convert_legacy_amount(&v.name, v.budget.amount)?.minor_units();
            legacy_balance_total +=
                convert_legacy_amount(&v.name, v.actual_amount.amount)?.minor_units();
        }
        if archive_budget_total_minor != legacy_budget_total
            || archive_balance_total_minor != legacy_balance_total
        {
            return Err(MigrationError::ArchiveTotalsMismatch {
                migrated_budget_minor: archive_budget_total_minor,
                migrated_balance_minor: archive_balance_total_minor,
                legacy_budget_minor: legacy_budget_total,
                legacy_balance_minor: legacy_balance_total,
            });
        }
    }

    let report = MigrationReport {
        source_path: source.to_string_lossy().into_owned(),
        destination_path: destination.to_string_lossy().into_owned(),
        source_format: "legacy-v1 (unversioned)".to_string(),
        destination_schema_version: SCHEMA_VERSION,
        account_name: legacy.name.clone(),
        account_date: legacy.date.clone(),
        legacy_envelope_count: legacy.port.envelopes.len(),
        migrated_envelope_count: account.get_portfolio().view_vopes().len(),
        legacy_ignore_bucket_name: legacy.port.ignored.name.clone(),
        migrated_ignore_bucket_name: IGNORE_BUCKET_NAME.to_string(),
        legacy_transaction_occurrences: legacy_occurrences,
        canonical_transactions_created: canonical_count,
        duplicate_copies_merged,
        within_bucket_duplicate_merges,
        split_transaction_count: groups.iter().filter(|g| g.buckets.len() > 1).count(),
        ignore_transaction_count: groups
            .iter()
            .filter(|g| g.buckets.contains(&BucketRef::Ignore))
            .count(),
        allocation_discrepancy_count,
        total_original_amount_minor: total_original,
        total_allocated_amount_minor: total_allocated,
        legacy_budgeted_minor,
        migrated_budgeted_minor: account.get_portfolio().view_budgeted().minor_units(),
        legacy_holdings_minor,
        migrated_holdings_minor: account.get_portfolio().view_holdings().minor_units(),
        overdrawn_envelope_count: account
            .get_portfolio()
            .view_vopes()
            .values()
            .filter(|v| v.actual_amount.is_negative())
            .count(),
        unmigratable_record_count: unmigratable.len(),
        warnings,
        warning_records: records,
        reconciliation,
        duplicate_diagnostics,
        ignore_overlap_diagnostics,
        split_histogram,
        history_mode: history,
        archived_date_min,
        archived_date_max,
        archive_envelopes,
        archive_budget_total_minor,
        archive_balance_total_minor,
    };

    // -- Steps 9-10: serialize (pretty, 2-space indent — Phase 8b), then
    //    atomically write ----------------------------------------------------
    let bytes = serde_json::to_string_pretty(&account)
        .map_err(|e| MigrationError::SerializeFailed { source: e })?
        .into_bytes();
    crate::atomic_write_bytes(destination, &bytes).map_err(|e| MigrationError::WriteFailed {
        path: destination.to_path_buf(),
        source: e,
    })?;

    // -- Steps 11-12: reopen with the v2 reader and validate --------------
    let reopened =
        Account::open(destination.to_path_buf()).map_err(|e| MigrationError::ReopenFailed {
            path: destination.to_path_buf(),
            reason: e.to_string(),
        })?;
    let report_post = validate_account(&reopened);
    if !report_post.is_clean() {
        return Err(MigrationError::ReopenFailed {
            path: destination.to_path_buf(),
            reason: format!(
                "reopened account failed validation:\n{}",
                report_post
                    .errors()
                    .iter()
                    .map(|i| i.to_string())
                    .collect::<Vec<_>>()
                    .join("\n")
            ),
        });
    }

    // Archive mode: every archived canonical id must be known to the
    // reopened file (this is what makes a re-import classify rows as known).
    if history == HistoryMode::Archive {
        for id in &archived_ids {
            if !reopened.get_portfolio().contains_transaction(id) {
                return Err(MigrationError::ReopenFailed {
                    path: destination.to_path_buf(),
                    reason: format!("archived transaction {} is not present after reopen", id),
                });
            }
        }
    }

    // -- Step 13: return the report ----------------------------------------
    Ok(report)
}

/// True when two paths resolve to the same existing file (or are lexically
/// equal). Uses canonicalization when possible; falls back to lexical compare.
fn same_file(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => false,
    }
}

/// Dry-run classification of one bank CSV against an (already migrated)
/// account. Mirrors the Phase 3 import classification
/// ([`crate::Account::import_csv`]) **without mutating or saving anything**:
/// every usable row is fingerprinted and checked against the account's known
/// transactions (canonical collection, Ignore bucket, or pending queue).
/// In-file duplicates follow the same first-occurrence-wins rule as the real
/// import. Nothing here prints transaction descriptions.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CsvCheck {
    /// Detected CSV layout, if the file was recognized (Phase 6b).
    pub format: Option<import::CsvFormat>,
    /// Data rows seen (header excluded): `rows_read == parsed + row_errors`.
    pub rows_read: usize,
    /// Rejected rows (bad date/amount/column count/empty description).
    pub row_errors: usize,
    /// Rows whose fingerprint id the account already knows.
    pub already_known: usize,
    /// Rows that would be newly imported (catalogued as pending).
    pub new: usize,
    /// Earliest date among the new rows (ISO `YYYY-MM-DD`), if any.
    pub new_date_min: Option<String>,
    /// Latest date among the new rows (ISO `YYYY-MM-DD`), if any.
    pub new_date_max: Option<String>,
    /// New rows dated on or before the newest known transaction date. These
    /// are "possibly missed matches": they fall inside the period the
    /// archived data covers but were not matched to an existing record (e.g.
    /// a description the fingerprint treats as different).
    pub possibly_missed: usize,
    /// Data rows skipped by the Status filter (Phase 6b); not errors.
    pub skipped_by_status: usize,
}

/// Dry-run: classify every row of `csv_path` against `account` without
/// saving. Only a genuinely unreadable file is a top-level error; row-level
/// problems are counted in [`CsvCheck::row_errors`].
pub fn check_csv_dry_run(
    account: &Account,
    csv_path: &Path,
) -> Result<CsvCheck, import::ImportError> {
    let parsed = import::parse_bank_csv_path(csv_path)?;
    let port = account.get_portfolio();
    // Cutoff for "possibly missed matches": the newest known transaction date.
    let newest_known = port.view_transactions().values().map(|t| t.date()).max();

    let mut result = CsvCheck {
        format: parsed.format,
        rows_read: parsed.rows.len() + parsed.errors.len() + parsed.skipped_by_status,
        row_errors: parsed.errors.len(),
        skipped_by_status: parsed.skipped_by_status,
        ..Default::default()
    };
    let mut seen_in_file: HashSet<String> = HashSet::new();
    let mut new_min: Option<chrono::NaiveDate> = None;
    let mut new_max: Option<chrono::NaiveDate> = None;
    for row in &parsed.rows {
        let id = fingerprint::transaction_id(row.date, &row.description, row.amount);
        // In-file duplicates: the first occurrence wins (matches real import).
        if !seen_in_file.insert(id.clone()) {
            continue;
        }
        if port.contains_transaction(&id) {
            result.already_known += 1;
        } else {
            result.new += 1;
            new_min = Some(new_min.map_or(row.date, |m| m.min(row.date)));
            new_max = Some(new_max.map_or(row.date, |m| m.max(row.date)));
            if let Some(newest) = newest_known {
                if row.date <= newest {
                    result.possibly_missed += 1;
                }
            }
        }
    }
    result.new_date_min = new_min.map(|d| d.format("%Y-%m-%d").to_string());
    result.new_date_max = new_max.map(|d| d.format("%Y-%m-%d").to_string());
    Ok(result)
}
