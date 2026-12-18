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
    fingerprint,
    legacy::{parse_legacy_transaction, LegacyAccount},
    money::{Money, MoneyError},
    portfolio::IGNORE_BUCKET_NAME,
    transaction::{BankTransaction, EnvelopeAllocation, Transaction},
    validation::validate_account,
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
        value: f32,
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
        }
    }
}

impl error::Error for MigrationError {}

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
}

impl fmt::Display for MigrationReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "Migration report")?;
        writeln!(
            f,
            "  source:      {} ({})",
            self.source_path, self.source_format
        )?;
        writeln!(
            f,
            "  destination: {} (schema v{})",
            self.destination_path, self.destination_schema_version
        )?;
        writeln!(
            f,
            "  account:     {:?} ({})",
            self.account_name, self.account_date
        )?;
        writeln!(
            f,
            "  envelopes:   {} legacy -> {} migrated",
            self.legacy_envelope_count, self.migrated_envelope_count
        )?;
        writeln!(
            f,
            "  ignore:      {:?} -> {:?}",
            self.legacy_ignore_bucket_name, self.migrated_ignore_bucket_name
        )?;
        writeln!(
            f,
            "  transactions: {} legacy occurrences -> {} canonical records",
            self.legacy_transaction_occurrences, self.canonical_transactions_created
        )?;
        writeln!(
            f,
            "  duplicates:  {} copies merged ({} within a single bucket)",
            self.duplicate_copies_merged, self.within_bucket_duplicate_merges
        )?;
        writeln!(
            f,
            "  splits:      {} | ignore-routed: {} | allocation discrepancies: {}",
            self.split_transaction_count,
            self.ignore_transaction_count,
            self.allocation_discrepancy_count
        )?;
        writeln!(
            f,
            "  amounts:     original {} minor / allocated {} minor (diff {})",
            self.total_original_amount_minor,
            self.total_allocated_amount_minor,
            self.total_original_amount_minor - self.total_allocated_amount_minor
        )?;
        writeln!(
            f,
            "  budgeted:    {} -> {} minor | holdings: {} -> {} minor",
            self.legacy_budgeted_minor,
            self.migrated_budgeted_minor,
            self.legacy_holdings_minor,
            self.migrated_holdings_minor
        )?;
        writeln!(
            f,
            "  overdrawn envelopes: {}",
            self.overdrawn_envelope_count
        )?;
        writeln!(
            f,
            "  un-migratable records: {}",
            self.unmigratable_record_count
        )?;
        if !self.warnings.is_empty() {
            writeln!(f, "  warnings:")?;
            for w in &self.warnings {
                writeln!(f, "    - {}", w)?;
            }
        }
        Ok(())
    }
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
            }
        }
    }
}

/// Converts a legacy float amount to minor units, mapping failures to a
/// migration error with context.
fn convert_legacy_amount(vope: &str, value: f32) -> Result<Money, MigrationError> {
    Money::from_f64_rounded(value as f64).map_err(|e| MigrationError::AmountConversion {
        vope: vope.to_string(),
        value,
        error: e,
    })
}

/// Migrates a legacy account file to schema v2.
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
    // -- Step 1: guard the source and destination -------------------------
    if !source.exists() {
        return Err(MigrationError::SourceMissing(source.to_path_buf()));
    }
    if same_file(source, destination) {
        return Err(MigrationError::SameSourceAndDestination(
            source.to_path_buf(),
        ));
    }
    if destination.exists() && !overwrite {
        return Err(MigrationError::DestinationExists(destination.to_path_buf()));
    }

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

    // -- Steps 3-6: build the v2 account in memory -------------------------
    let mut envelopes: IndexMap<String, Envelope> = IndexMap::new();
    let mut used_envelope_ids: HashSet<String> = HashSet::new();

    for legacy_vope in legacy.port.envelopes.iter() {
        let budget = convert_legacy_amount(&legacy_vope.name, legacy_vope.budget.amount)?;
        let actual = convert_legacy_amount(&legacy_vope.name, legacy_vope.actual_amount.amount)?;
        // Slug of the legacy name; collisions get `_2`, `_3`, ... in file
        // order. The id is stable across later renames.
        let id = envelope::unique_slug_id(&legacy_vope.name, &mut used_envelope_ids);
        envelopes.insert(
            id,
            Envelope::new(legacy_vope.name.clone(), budget).with_actual(actual),
        );
    }

    // Ignore bucket: recognized spellings normalize to the canonical name;
    // anything else is still treated as the ignore bucket (it is identified by
    // the dedicated `ignored` slot) but flagged.
    let legacy_ignore_name = legacy.port.ignored.name.clone();
    let recognized = legacy_ignore_name.eq_ignore_ascii_case("ignore")
        || legacy_ignore_name.eq_ignore_ascii_case("ignored");
    if !recognized {
        warnings.push(format!(
            "legacy ignore bucket named {:?} is not a recognized spelling; \
             normalized to {:?}",
            legacy_ignore_name, IGNORE_BUCKET_NAME
        ));
    } else if legacy_ignore_name != IGNORE_BUCKET_NAME {
        warnings.push(format!(
            "legacy ignore bucket named {:?} normalized to {:?}",
            legacy_ignore_name, IGNORE_BUCKET_NAME
        ));
    }
    let ignore_budget =
        convert_legacy_amount(&legacy_ignore_name, legacy.port.ignored.budget.amount)?;
    let ignore_actual = convert_legacy_amount(
        &legacy_ignore_name,
        legacy.port.ignored.actual_amount.amount,
    )?;
    let mut ignore = Vope::ignore_bucket();
    ignore.budget = ignore_budget;
    ignore.actual_amount = ignore_actual;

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
        let k = g.buckets.len() as i64;
        let share = g.amount.minor_units() / k;
        let allocated = share * k;
        if allocated != g.amount.minor_units() {
            allocation_discrepancy_count += 1;
            warnings.push(format!(
                "allocation discrepancy: {} | {} | {} split across {} bucket(s) \
                 allocates {} (leftover {} minor units preserved unallocated)",
                g.date,
                g.desc,
                g.amount,
                k,
                allocated,
                g.amount.minor_units() - allocated
            ));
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

    // Per-envelope transaction ids are sorted ascending by (date, id).
    for (_, env) in envelopes.iter_mut() {
        env.transaction_ids.sort_by(|a, b| {
            let da = canonical.get(a).map(|t| t.date());
            let db = canonical.get(b).map(|t| t.date());
            da.cmp(&db).then_with(|| a.cmp(b))
        });
    }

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
        // Avoid duplicating warnings we already surfaced explicitly.
        let s = w.to_string();
        if !warnings.contains(&s) {
            warnings.push(s);
        }
    }

    // -- Step 8: build the report ------------------------------------------
    let legacy_budgeted_minor =
        convert_legacy_amount("budgeted", legacy.port.budgeted.amount)?.minor_units();
    let legacy_holdings_minor =
        convert_legacy_amount("holdings", legacy.port.holdings.amount)?.minor_units();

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
    };

    // -- Steps 9-10: serialize, then atomically write ----------------------
    let bytes =
        serde_json::to_vec(&account).map_err(|e| MigrationError::SerializeFailed { source: e })?;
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
