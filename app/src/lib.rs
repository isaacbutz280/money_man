// Library Imports
use assign::{AssignError, AssignOutcome, AssignPlan, AssignSpec};
use chrono::{DateTime, Utc};
use import::ImportReport;
use log;
use money::Money;
use serde;
use serde_json;
use std::{
    collections::BTreeMap,
    error, fmt, fs,
    io::Write,
    path::{self},
    time::{SystemTime, UNIX_EPOCH},
};

// Define and re-export crate modules
pub mod assign;
pub mod envelope;
pub mod fingerprint;
pub mod history;
pub mod import;
pub mod legacy;
pub mod migration;
pub mod money;
pub mod operation;
pub mod portfolio;
pub mod transaction;
pub mod undo;
pub mod validation;
pub mod vope;

/// Current on-disk schema version.
///
/// Legacy (v1) files carry **no** `schema_version` key at all; their absence
/// is what identifies them as legacy. [`Account::open`] refuses to load them
/// and points the caller at [`migration::migrate_legacy_file`]; it never
/// rewrites the file. Future versions (> [`SCHEMA_VERSION`]) are rejected
/// with a clear "unsupported future version" error.
pub const SCHEMA_VERSION: u32 = 2;

/// Errors returned by [`Account::open`].
#[derive(Debug)]
pub enum AccountError {
    /// The file could not be read.
    Io {
        path: path::PathBuf,
        source: std::io::Error,
    },
    /// The file is not valid JSON (or not a JSON object).
    Json {
        path: path::PathBuf,
        source: serde_json::Error,
    },
    /// The file uses the legacy (unversioned, v1) format. Migration is a
    /// separate, explicit operation; opening never rewrites the file.
    LegacyRequiresMigration { path: path::PathBuf },
    /// The file declares a schema version this build does not support.
    UnsupportedSchemaVersion {
        path: path::PathBuf,
        found: u64,
        supported: u64,
    },
    /// The file deserialized but failed structural validation
    /// ([`validation::validate_account`]); errors are listed, never repaired.
    InvalidAccount {
        path: path::PathBuf,
        issues: Vec<String>,
    },
}

impl fmt::Display for AccountError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AccountError::Io { path, source } => {
                write!(f, "could not read account file {:?}: {}", path, source)
            }
            AccountError::Json { path, source } => {
                write!(f, "account file {:?} is not valid JSON: {}", path, source)
            }
            AccountError::LegacyRequiresMigration { path } => {
                write!(
                    f,
                    "account file {:?} uses the legacy (unversioned) format; \
                     run migration first (app::migration::migrate_legacy_file) \
                     — the file has not been modified",
                    path
                )
            }
            AccountError::UnsupportedSchemaVersion {
                path,
                found,
                supported,
            } => {
                if *found > *supported {
                    write!(
                        f,
                        "account file {:?} has schema_version {}, which is newer than \
                         this build supports ({}) — upgrade Money Man before opening it",
                        path, found, supported
                    )
                } else {
                    write!(
                        f,
                        "account file {:?} has schema_version {}, which is older than \
                         this build supports ({}); run migration first \
                         (app::migration::migrate_legacy_file)",
                        path, found, supported
                    )
                }
            }
            AccountError::InvalidAccount { path, issues } => {
                write!(
                    f,
                    "account file {:?} failed structural validation (nothing was modified):\n{}",
                    path,
                    issues.join("\n")
                )
            }
        }
    }
}

impl error::Error for AccountError {}

/// Errors from [`Account::backup_before_save`] (Phase 6a step 0).
#[derive(Debug)]
pub enum BackupError {
    /// The account path could not be inspected, or has no file name.
    Io {
        path: path::PathBuf,
        source: std::io::Error,
    },
    /// Copying the account file to its `.bak` failed.
    Copy {
        from: path::PathBuf,
        to: path::PathBuf,
        source: std::io::Error,
    },
}

impl fmt::Display for BackupError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BackupError::Io { path, source } => {
                write!(f, "could not inspect account file {:?}: {}", path, source)
            }
            BackupError::Copy { from, to, source } => write!(
                f,
                "could not copy account file {:?} to backup {:?}: {}",
                from, to, source
            ),
        }
    }
}

impl error::Error for BackupError {}

/**
 * A user known to the account. `assigned_by` / `performed_by` references on
 * transactions point at these ids; structural validation rejects unknown
 * user ids.
 */
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct User {
    /// Login name (stable key in the account's `users` map).
    pub username: String,
    /// Friendly display name.
    pub display_name: String,
}

/**
 * An account contains all information about the user.
 *
 * The highest level of what the end user can see. It carries an explicit
 * `schema_version` so the file format can evolve without ambiguity.
 *
 * Wire shape (schema v2, flat): `schema_version`, `name`, `date`, `users`,
 * then the portfolio's fields (`envelopes`, `ignore`, `transactions`,
 * `pending_transaction_ids`, `undo_stack`) flattened at the top level.
 */
#[derive(serde::Serialize, serde::Deserialize, Clone, Debug)]
pub struct Account {
    /// On-disk schema version (always [`SCHEMA_VERSION`] for files written
    /// by this build; legacy files have no such field and must be migrated).
    schema_version: u32,
    /// Account display name.
    name: String,
    /// Account date string (v1 carried it verbatim; migration preserves it).
    date: String,
    /// Known users, keyed by user id. Empty in migrated files.
    #[serde(default)]
    users: BTreeMap<String, User>,
    /// The portfolio (envelopes, Ignore bucket, canonical transactions, pending
    /// queue, undo stack), flattened into the top-level JSON object.
    #[serde(flatten)]
    port: portfolio::Portfolio,
    /// Current file path. Never serialized (`#[serde(skip)]`): the path an
    /// account is opened/saved from is set by the caller, not by the file.
    #[serde(skip)]
    path: path::PathBuf,
}

impl Account {
    /**
     * The new function is the "constructor" for an Account.
     */
    /// The design-intended default account location (Phase 8):
    /// `<home>/OneDrive/Documents/Finances/acc_v2.json`, so the account
    /// lives in the user's synced OneDrive folder. The home directory comes
    /// from `$HOME` (or `%USERPROFILE%` on Windows); returns `None` when
    /// neither is set.
    pub fn default_path() -> Option<path::PathBuf> {
        let home = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(path::PathBuf::from)?;
        Some(
            home.join("OneDrive")
                .join("Documents")
                .join("Finances")
                .join("acc_v2.json"),
        )
    }

    pub fn new() -> Result<Account, Box<dyn error::Error>> {
        // Default account location is <home>/OneDrive/Documents/Finances/
        // acc_v2.json (Phase 8).
        let path = Self::default_path().ok_or("could not determine the home directory")?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }

        log::info!("Creating new account at {:?}", path);

        let mut acc = Account {
            schema_version: SCHEMA_VERSION,
            name: "Unknown".to_string(),
            date: "Today".to_string(),
            users: BTreeMap::new(),
            path: path.to_path_buf(),
            port: portfolio::Portfolio::new(),
        };

        // Write to the computed path; errors propagate (no silent failure).
        acc.save()?;

        Ok(acc)
    }

    /// Opens a schema-v2 account file.
    ///
    /// * Reads only `acc_path` (never writes anything back).
    /// * Files without `schema_version` are legacy: returns
    ///   [`AccountError::LegacyRequiresMigration`] without touching the file.
    /// * Files with an unsupported (newer or older) version return
    ///   [`AccountError::UnsupportedSchemaVersion`].
    /// * Deserialized accounts are structurally validated
    ///   ([`validation::validate_account`]); structural errors refuse the
    ///   load, warnings are logged only. Nothing is ever auto-repaired.
    pub fn open(acc_path: path::PathBuf) -> Result<Account, AccountError> {
        let raw = fs::read(&acc_path).map_err(|e| AccountError::Io {
            path: acc_path.clone(),
            source: e,
        })?;

        // Version probe: distinguish legacy (no key), current, and unknown.
        let probe: serde_json::Value =
            serde_json::from_slice(&raw).map_err(|e| AccountError::Json {
                path: acc_path.clone(),
                source: e,
            })?;
        if !probe.is_object() {
            return Err(AccountError::InvalidAccount {
                path: acc_path,
                issues: vec!["account file is not a JSON object".to_string()],
            });
        }
        let version = match probe.get("schema_version") {
            None => return Err(AccountError::LegacyRequiresMigration { path: acc_path }),
            Some(v) => match v.as_u64() {
                Some(v) => v,
                None => {
                    return Err(AccountError::InvalidAccount {
                        path: acc_path,
                        issues: vec!["schema_version is not an unsigned integer".to_string()],
                    })
                }
            },
        };
        if version != SCHEMA_VERSION as u64 {
            return Err(AccountError::UnsupportedSchemaVersion {
                path: acc_path,
                found: version,
                supported: SCHEMA_VERSION as u64,
            });
        }

        let mut acc: Account = serde_json::from_slice(&raw).map_err(|e| AccountError::Json {
            path: acc_path.clone(),
            source: e,
        })?;

        // The account's current path becomes the path it was opened from. The
        // `path` field stored in the file may be stale (e.g. written on
        // another machine) and is never used for I/O until updated here.
        acc.path = acc_path.clone();

        // Structural validation: errors block the load; warnings are logged.
        let report = validation::validate_account(&acc);
        for w in report.warnings() {
            log::warn!("account validation warning: {}", w);
        }
        if !report.is_clean() {
            return Err(AccountError::InvalidAccount {
                path: acc_path,
                issues: report.errors().iter().map(|i| i.to_string()).collect(),
            });
        }

        log::info!("Opened account from {:?}", acc_path);
        // CRITICAL: do NOT save here - loading must not write
        Ok(acc)
    }

    pub fn save(&mut self) -> Result<(), Box<dyn error::Error>> {
        self.save_as(&self.path.clone())
    }

    /// Save the account to `acc_path` atomically.
    ///
    /// Strategy (Phase 1 review): serialize first, write a temporary file in
    /// the destination's directory, flush + synchronize it, then replace the
    /// destination with a same-directory rename. The previous valid account
    /// file survives any failure before the rename, temporary files are
    /// removed after failures, and the in-memory current path changes only
    /// after a fully successful save.
    pub fn save_as(&mut self, acc_path: &path::Path) -> Result<(), Box<dyn error::Error>> {
        // 1) Serialize BEFORE touching the destination or any in-memory state.
        //    (`path` is runtime-only and never serialized.) Pretty-printed with
        //    2-space indent (Phase 8b) so saved files stay human-readable; the
        //    sorted `transactions` wire order is unaffected.
        let bytes = serde_json::to_string_pretty(self)?.into_bytes();

        // 2-5) Atomic write (see atomic_write_bytes for platform semantics).
        atomic_write_bytes(acc_path, &bytes)?;

        // 6) Success: the destination now holds the full account. Only now does
        //    the in-memory current path change (save-as semantics).
        self.path = acc_path.to_path_buf();
        log::info!("Saved account to {:?}", acc_path);
        Ok(())
    }

    /// Copies the on-disk account file to `<dir>/<YYYY-MM-DD>_<file>.bak`
    /// (Phase 6a step 0), dated with `now` (UTC), as a safety net before a
    /// save. Never overwrites an existing same-day backup — returns
    /// `Ok(None)` in that case. Returns `Ok(None)` when there is no account
    /// file on disk yet (e.g. a brand-new account that was never saved).
    pub fn backup_before_save(
        &self,
        now: DateTime<Utc>,
    ) -> Result<Option<path::PathBuf>, BackupError> {
        let src = &self.path;
        let meta = match std::fs::metadata(src) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => {
                return Err(BackupError::Io {
                    path: src.clone(),
                    source: e,
                })
            }
        };
        if !meta.is_file() {
            return Ok(None);
        }
        let file_name = match src.file_name() {
            Some(name) => name,
            None => {
                return Err(BackupError::Io {
                    path: src.clone(),
                    source: std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        "account path has no file name",
                    ),
                })
            }
        };
        let date = now.format("%Y-%m-%d").to_string();
        let dest = src.with_file_name(format!("{}_{}.bak", date, file_name.to_string_lossy()));
        if dest.exists() {
            // Same-day backup already exists: never overwrite it.
            return Ok(None);
        }
        std::fs::copy(src, &dest).map_err(|source| BackupError::Copy {
            from: src.clone(),
            to: dest.clone(),
            source,
        })?;
        log::info!("Backed up account file to {:?}", dest);
        Ok(Some(dest))
    }

    /// Assembles an account from parts (crate-internal; used by migration and
    /// tests). `schema_version` is stored as given.
    pub(crate) fn assemble(
        schema_version: u32,
        users: BTreeMap<String, User>,
        port: portfolio::Portfolio,
        name: String,
        date: String,
        path: path::PathBuf,
    ) -> Account {
        Account {
            schema_version,
            users,
            port,
            name,
            date,
            path,
        }
    }

    // Getters
    pub fn get_path(&self) -> &path::Path {
        &self.path
    }

    pub fn get_name(&self) -> &str {
        &self.name
    }

    pub fn get_date(&self) -> &str {
        &self.date
    }

    /// The on-disk schema version this account was loaded/written with.
    pub fn schema_version(&self) -> u32 {
        self.schema_version
    }

    pub fn get_portfolio(&self) -> &portfolio::Portfolio {
        &self.port
    }

    pub fn get_portfolio_mut(&mut self) -> &mut portfolio::Portfolio {
        &mut self.port
    }

    /// Known users, keyed by user id.
    pub fn get_users(&self) -> &BTreeMap<String, User> {
        &self.users
    }

    /// Imports a bank CSV file into the pending queue (Phase 3).
    ///
    /// Rows are classified by fingerprint id: `already_known` (canonical
    /// collection, Ignore bucket, or pending queue), `duplicate_in_file`
    /// (first occurrence in this file wins), or new (catalogued as a bank
    /// transaction with empty allocations and queued as pending). The
    /// pending queue is re-sorted oldest-first by `(date, id)` afterwards.
    ///
    /// Does NOT save: the caller persists when ready (or uses
    /// [`Self::import_csv_and_save`]). Row-level parse problems never abort
    /// the import; they are reported in [`ImportReport::row_errors`].
    pub fn import_csv(&mut self, path: &path::Path) -> Result<ImportReport, import::ImportError> {
        let parsed = import::parse_bank_csv_path(path)?;
        Ok(self.import_parsed_csv(&parsed))
    }

    /// Reader-based variant of [`Self::import_csv`] (tests and callers that
    /// already hold the bytes). Top-level failures (unreadable/empty input,
    /// unrecognized header) are [`import::ImportError`]; row problems are
    /// reported in [`ImportReport::row_errors`].
    pub fn import_csv_reader<R: std::io::Read>(
        &mut self,
        reader: R,
    ) -> Result<ImportReport, import::ImportError> {
        let parsed = import::parse_csv_auto(reader, &import::ImportOptions::default())?;
        Ok(self.import_parsed_csv(&parsed))
    }

    /// Imports a CSV and saves once. If the save fails the error is returned
    /// (the in-memory import has already been applied; the caller may retry
    /// the save). The atomic write guarantees the previous file is left
    /// untouched on failure.
    pub fn import_csv_and_save(
        &mut self,
        path: &path::Path,
    ) -> Result<ImportReport, Box<dyn error::Error>> {
        let report = self.import_csv(path)?;
        self.save()?;
        Ok(report)
    }

    /// Imports every file in `paths` (Phase 6b), processing them in file-name
    /// order. Each file is independent and atomic: a file that cannot be
    /// opened or recognized changes nothing and is recorded as failed while
    /// the remaining files proceed. Overlapping exports are idempotent —
    /// fingerprint ids make re-imports "already known" — so any processing
    /// order converges to the same final state. Does NOT save; see
    /// [`Self::import_csv_files_and_save`].
    pub fn import_csv_files(
        &mut self,
        paths: &[path::PathBuf],
        options: &import::ImportOptions,
    ) -> import::MultiImportReport {
        // Deterministic processing order: by file name (stable for ties).
        let mut ordered: Vec<(String, &path::PathBuf)> = paths
            .iter()
            .map(|p| {
                let name = p
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| p.display().to_string());
                (name, p)
            })
            .collect();
        ordered.sort_by(|a, b| a.0.cmp(&b.0));

        let mut files = Vec::with_capacity(ordered.len());
        for (file_name, path) in ordered {
            let parsed = match import::parse_bank_csv_path_with_options(path, options) {
                Ok(parsed) => parsed,
                // Open/recognize failure: nothing changes for this file.
                Err(e) => {
                    files.push(import::FileImportResult {
                        file_name,
                        format: None,
                        result: Err(e),
                    });
                    continue;
                }
            };
            let format = parsed.format;
            let report = self.import_parsed_csv(&parsed);
            files.push(import::FileImportResult {
                file_name,
                format,
                result: Ok(report),
            });
        }

        let mut totals = import::ImportTotals::default();
        for file in &files {
            match &file.result {
                Ok(report) => {
                    totals.files_ok += 1;
                    totals.rows_read += report.rows_read;
                    totals.imported += report.imported;
                    totals.already_known += report.already_known;
                    totals.skipped_by_status += report.skipped_by_status;
                    totals.row_errors += report.row_errors.len();
                }
                Err(_) => totals.files_failed += 1,
            }
        }

        import::MultiImportReport { files, totals }
    }

    /// [`Self::import_csv_files`] followed by a single save at the end — but
    /// only if at least one transaction was imported. If the save fails the
    /// error is returned (the in-memory import has already been applied; the
    /// caller may retry the save). The atomic write guarantees the previous
    /// file is left untouched on failure.
    pub fn import_csv_files_and_save(
        &mut self,
        paths: &[path::PathBuf],
        options: &import::ImportOptions,
    ) -> Result<import::MultiImportReport, Box<dyn error::Error>> {
        let report = self.import_csv_files(paths, options);
        if report.totals.imported > 0 {
            self.save()?;
        }
        Ok(report)
    }

    /// Shared classify-and-insert logic for the two import entry points.
    fn import_parsed_csv(&mut self, parsed: &import::ParsedCsv) -> ImportReport {
        let mut report = ImportReport {
            rows_read: parsed.rows.len() + parsed.errors.len() + parsed.skipped_by_status,
            skipped_by_status: parsed.skipped_by_status,
            row_errors: parsed.errors.clone(),
            ..Default::default()
        };
        let mut seen_in_file: std::collections::HashSet<String> = Default::default();
        for row in &parsed.rows {
            let id = fingerprint::transaction_id(row.date, &row.description, row.amount);
            // In-file duplicates are checked FIRST: the first occurrence of
            // an id is kept even when it is brand new (so the second copy is
            // a duplicate, not "already known").
            if !seen_in_file.insert(id.clone()) {
                report.duplicate_in_file += 1;
                continue;
            }
            if self.port.contains_transaction(&id) {
                report.already_known += 1;
                continue;
            }
            let tx = transaction::Transaction::new(row.date, row.description.clone(), row.amount);
            self.port.catalog_pending_transaction(id, tx);
            report.imported += 1;
        }
        // Pending queue is oldest-first by (date, id).
        self.port.sort_pending_transaction_ids();
        report
    }

    /// Ids of transactions awaiting assignment, oldest-first by `(date, id)`.
    pub fn pending_ids(&self) -> &[String] {
        self.port.view_pending_transaction_ids()
    }

    /// Canonical transaction record by fingerprint id, if present.
    /// The lifecycle state of a canonical transaction (Phase 4), derived
    /// from the pending queue, the ignore bucket and its allocations.
    /// `None` if the id is unknown or the transaction is in no state
    /// (malformed; validation flags it).
    pub fn tx_state(&self, id: &str) -> Option<portfolio::TxState> {
        self.port.state_of(id)
    }

    /// Summary of the topmost undo entry, if there is one that can be
    /// undone (Phase 4; Phase 6a step 0 extends it to transfers and
    /// adjustments). Returns `None` for an empty stack, or for a top entry
    /// that cannot be undone or summarized (placeholder transfer entries,
    /// entries whose canonical record is missing or of the wrong kind).
    pub fn peek_undo(&self) -> Option<undo::UndoSummary> {
        let entry = self.port.view_undo_stack().last()?;
        match entry {
            portfolio::UndoEntry::Assignment {
                transaction_id,
                before_state: Some(bs),
                after_state: Some(as_),
                after_allocations,
                performed_by,
                performed_at,
                ..
            } => {
                let tx = self.port.view_transactions().get(transaction_id.as_str())?;
                let transaction::Transaction::Bank(bank) = tx else {
                    return None;
                };
                let envelopes_after: Vec<(String, Money)> = after_allocations
                    .iter()
                    .map(|(env_id, amt)| (self.envelope_name(env_id), *amt))
                    .collect();
                let description = if envelopes_after.is_empty() {
                    format!("Ignored {} {}", bank.description, bank.amount)
                } else {
                    let names: Vec<&str> =
                        envelopes_after.iter().map(|(n, _)| n.as_str()).collect();
                    format!(
                        "Assigned {} {} to {}",
                        bank.description,
                        bank.amount,
                        names.join(", ")
                    )
                };
                Some(undo::UndoSummary {
                    kind: undo::UndoKind::Assignment,
                    transaction_id: transaction_id.clone(),
                    description,
                    date: bank.date.to_string(),
                    amount: bank.amount,
                    state_before: Some(*bs),
                    state_after: Some(*as_),
                    envelopes_after,
                    performed_by: performed_by.clone(),
                    performed_at: performed_at.clone(),
                })
            }
            portfolio::UndoEntry::Transfer {
                transaction_id: Some(tx_id),
                from_envelope_id,
                to_envelope_id,
                amount,
                performed_by,
                performed_at,
                ..
            } => {
                let tx = self.port.view_transactions().get(tx_id.as_str())?;
                if !matches!(tx, transaction::Transaction::EnvelopeTransfer { .. }) {
                    return None;
                }
                let from_name = self.envelope_name(from_envelope_id);
                let to_name = self.envelope_name(to_envelope_id);
                let description = format!("Transfer {} {} -> {}", amount, from_name, to_name);
                let from_delta = amount.checked_neg().unwrap_or(Money::ZERO);
                Some(undo::UndoSummary {
                    kind: undo::UndoKind::Transfer,
                    transaction_id: tx_id.clone(),
                    description,
                    date: tx.date().to_string(),
                    amount: *amount,
                    state_before: None,
                    state_after: None,
                    envelopes_after: vec![(from_name, from_delta), (to_name, *amount)],
                    performed_by: performed_by.clone(),
                    performed_at: performed_at.clone().unwrap_or_default(),
                })
            }
            portfolio::UndoEntry::Adjustment {
                transaction_id,
                envelope_id,
                amount,
                performed_by,
                performed_at,
                ..
            } => {
                let tx = self.port.view_transactions().get(transaction_id.as_str())?;
                if !matches!(tx, transaction::Transaction::BalanceAdjustment { .. }) {
                    return None;
                }
                let env_name = self.envelope_name(envelope_id);
                let description = format!("Balance adjustment {} {}", env_name, amount);
                Some(undo::UndoSummary {
                    kind: undo::UndoKind::Adjustment,
                    transaction_id: transaction_id.clone(),
                    description,
                    date: tx.date().to_string(),
                    amount: *amount,
                    state_before: None,
                    state_after: None,
                    envelopes_after: vec![(env_name, *amount)],
                    performed_by: performed_by.clone(),
                    performed_at: performed_at.clone().unwrap_or_default(),
                })
            }
            // Placeholder transfer entries (no transaction_id) are refused by
            // undo as unsupported; nothing to summarize.
            _ => None,
        }
    }

    /// Envelope display name by id, falling back to the id itself when the
    /// envelope is unknown (defensive; validated files always resolve).
    fn envelope_name(&self, env_id: &str) -> String {
        self.port
            .view_vopes()
            .get(env_id)
            .map(|e| e.name.clone())
            .unwrap_or_else(|| env_id.to_string())
    }

    /// Undoes the topmost entry (Phase 4 assignments; Phase 5 envelope
    /// transfers and balance adjustments): all-or-nothing, the entry is
    /// popped only on success, there is no redo. See `undo` for the
    /// error variants and the staleness rule.
    pub fn undo_last(&mut self) -> Result<undo::UndoOutcome, undo::UndoError> {
        self.port.undo_last_entry()
    }

    pub fn get_transaction(&self, id: &str) -> Option<&transaction::Transaction> {
        self.port.view_transactions().get(id)
    }

    /// Resolves the budgets of a [`AssignSpec::ByBudget`] selection (Phase
    /// 8). Reports [`AssignError::UnknownEnvelope`] for ids that do not
    /// exist; nothing mutates.
    fn resolve_budget_selection(
        &self,
        ids: &[String],
    ) -> Result<Vec<(String, Money)>, AssignError> {
        let mut budgets = Vec::with_capacity(ids.len());
        for id in ids {
            let env = self
                .port
                .view_vopes()
                .get(id)
                .ok_or_else(|| AssignError::UnknownEnvelope(id.clone()))?;
            budgets.push((id.clone(), env.budget));
        }
        Ok(budgets)
    }

    /// Assigns a pending transaction (Phase 3).
    ///
    /// Validate-then-mutate, all-or-nothing: every precondition (transaction
    /// exists and is pending, user exists, selection is valid, shares sum
    /// exactly, no balance overflow) is checked BEFORE any state changes, so
    /// a refused assignment leaves the account exactly as it was.
    ///
    /// On success: allocations with attribution (`assigned_by`/`assigned_at`)
    /// are written, the id leaves the pending queue, envelope balances and
    /// transaction indexes update (Ignore routing goes to the Ignore bucket),
    /// an optional note is stored, and one `Assignment` undo entry is pushed
    /// (stack capped at 50, oldest dropped).
    pub fn assign_transaction_v2(
        &mut self,
        tx_id: &str,
        spec: AssignSpec,
        user: Option<&str>,
        note: Option<String>,
        now: DateTime<Utc>,
    ) -> Result<AssignOutcome, AssignError> {
        // ---- validation (no mutation yet) ----
        let amount = match self.port.view_transactions().get(tx_id) {
            None => return Err(AssignError::UnknownTransaction(tx_id.to_string())),
            Some(tx) => tx.amount(),
        };
        if !self
            .port
            .view_pending_transaction_ids()
            .iter()
            .any(|id| id == tx_id)
        {
            return Err(AssignError::NotPending(tx_id.to_string()));
        }
        if let Some(u) = user {
            if !self.users.contains_key(u) {
                return Err(AssignError::UnknownUser(u.to_string()));
            }
        }

        let plan = match &spec {
            AssignSpec::Ignore => AssignPlan {
                shares: Vec::new(),
                ignore: true,
            },
            AssignSpec::ByBudget(ids) => {
                // Budgets are resolved at assignment time (Phase 8).
                let budgets = self.resolve_budget_selection(ids)?;
                AssignPlan {
                    shares: assign::compute_shares_for_account(amount, &spec, &budgets)?,
                    ignore: false,
                }
            }
            AssignSpec::Even(_) | AssignSpec::Weighted(_) | AssignSpec::Amounts(_) => AssignPlan {
                shares: assign::compute_shares_for_account(amount, &spec, &[])?,
                ignore: false,
            },
        };

        // Envelope existence and overflow are checked before anything moves.
        for (env_id, share) in &plan.shares {
            let env = self
                .port
                .view_vopes()
                .get(env_id)
                .ok_or_else(|| AssignError::UnknownEnvelope(env_id.clone()))?;
            env.actual_amount.checked_add(share).ok_or_else(|| {
                AssignError::OverflowOrInvalid(format!(
                    "envelope {:?} balance would overflow",
                    env_id
                ))
            })?;
        }
        if plan.ignore {
            self.port
                .view_ignore()
                .actual_amount
                .checked_add(&amount)
                .ok_or_else(|| {
                    AssignError::OverflowOrInvalid(
                        "ignore bucket balance would overflow".to_string(),
                    )
                })?;
        }

        // ---- mutate ----
        let note = normalize_note(note);
        let allocations = plan.shares.clone();
        let ignored = plan.ignore;
        self.port.apply_assignment(
            tx_id,
            &plan,
            user,
            &now.to_rfc3339(),
            note,
            portfolio::TxState::Pending,
        );
        Ok(AssignOutcome {
            transaction_id: tx_id.to_string(),
            allocations,
            ignored,
        })
    }

    /// Replaces the allocation plan of an already-assigned or ignored
    /// transaction (Phase 4 editing). Reuses the share math and the same
    /// validation errors as [`Self::assign_transaction_v2`]; a pending
    /// transaction is refused with [`AssignError::NotAssigned`]. `note`
    /// follows the Phase 4 convention: `None` leaves the note unchanged,
    /// `Some("")` clears it to `None`. All-or-nothing: an `Assignment` undo
    /// entry is pushed only on success (stack capped at 50).
    pub fn reassign_transaction(
        &mut self,
        tx_id: &str,
        spec: AssignSpec,
        user: Option<&str>,
        note: Option<String>,
        now: DateTime<Utc>,
    ) -> Result<AssignOutcome, AssignError> {
        // ---- validation (no mutation yet) ----
        let amount = match self.port.view_transactions().get(tx_id) {
            None => return Err(AssignError::UnknownTransaction(tx_id.to_string())),
            Some(tx) => tx.amount(),
        };
        match self.port.state_of(tx_id) {
            Some(portfolio::TxState::Pending) => {
                return Err(AssignError::NotAssigned(tx_id.to_string()))
            }
            Some(portfolio::TxState::Assigned) | Some(portfolio::TxState::Ignored) => {}
            None => return Err(AssignError::NotPending(tx_id.to_string())),
        }
        if let Some(u) = user {
            if !self.users.contains_key(u) {
                return Err(AssignError::UnknownUser(u.to_string()));
            }
        }
        let plan = match &spec {
            AssignSpec::Ignore => AssignPlan {
                shares: Vec::new(),
                ignore: true,
            },
            AssignSpec::ByBudget(ids) => {
                // Budgets are resolved at assignment time (Phase 8).
                let budgets = self.resolve_budget_selection(ids)?;
                AssignPlan {
                    shares: assign::compute_shares_for_account(amount, &spec, &budgets)?,
                    ignore: false,
                }
            }
            AssignSpec::Even(_) | AssignSpec::Weighted(_) | AssignSpec::Amounts(_) => AssignPlan {
                shares: assign::compute_shares_for_account(amount, &spec, &[])?,
                ignore: false,
            },
        };
        let note_change = match note {
            None => portfolio::NoteChange::Leave,
            Some(s) => portfolio::NoteChange::Set(normalize_note(Some(s))),
        };
        // ---- mutate (portfolio re-validates envelopes/overflow) ----
        let allocations = plan.shares.clone();
        let ignored = plan.ignore;
        self.port
            .replace_assignment(tx_id, Some(&plan), user, &now.to_rfc3339(), note_change)?;
        Ok(AssignOutcome {
            transaction_id: tx_id.to_string(),
            allocations,
            ignored,
        })
    }

    /// Returns an assigned or ignored transaction to the pending queue
    /// (Phase 4 editing), clearing its allocations. Reuses the same
    /// validation errors as [`Self::assign_transaction_v2`]; a pending
    /// transaction is refused with [`AssignError::NotAssigned`]. The note is
    /// left unchanged. All-or-nothing: an `Assignment` undo entry is pushed
    /// only on success (stack capped at 50).
    pub fn unassign_transaction(
        &mut self,
        tx_id: &str,
        user: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<AssignOutcome, AssignError> {
        // ---- validation (no mutation yet) ----
        match self.port.view_transactions().get(tx_id) {
            None => return Err(AssignError::UnknownTransaction(tx_id.to_string())),
            Some(_) => {}
        }
        match self.port.state_of(tx_id) {
            Some(portfolio::TxState::Pending) => {
                return Err(AssignError::NotAssigned(tx_id.to_string()))
            }
            Some(portfolio::TxState::Assigned) | Some(portfolio::TxState::Ignored) => {}
            None => return Err(AssignError::NotPending(tx_id.to_string())),
        }
        if let Some(u) = user {
            if !self.users.contains_key(u) {
                return Err(AssignError::UnknownUser(u.to_string()));
            }
        }
        // ---- mutate: plan == None means "return to pending" ----
        self.port.replace_assignment(
            tx_id,
            None,
            user,
            &now.to_rfc3339(),
            portfolio::NoteChange::Leave,
        )?;
        Ok(AssignOutcome {
            transaction_id: tx_id.to_string(),
            allocations: Vec::new(),
            ignored: false,
        })
    }

    /// Sets or clears the note on a canonical transaction (pending or
    /// assigned). Empty or whitespace-only notes are stored as `None`.
    pub fn set_note(&mut self, tx_id: &str, note: Option<String>) -> Result<(), AssignError> {
        self.port.set_transaction_note(tx_id, normalize_note(note))
    }

    /// Moves `amount` from one envelope to another (Phase 5).
    ///
    /// Validate-then-mutate, all-or-nothing: endpoint distinctness, strict
    /// positivity, envelope existence, attribution, and balance overflow are
    /// all checked before any state changes, so a refused transfer leaves the
    /// account exactly as it was. On success a canonical `EnvelopeTransfer`
    /// record keyed by the generated id (`transfer:<unix>-<n>`) is inserted,
    /// both balances move with checked arithmetic (they may go negative — the
    /// schema allows it and no sufficiency rule is enforced), and both
    /// transaction indexes gain the id, re-sorted by `(date, id)`.
    /// `performed_by` is `None` for anonymous transfers; the account does not
    /// save — the caller decides when to persist.
    pub fn transfer_between_envelopes(
        &mut self,
        from_envelope_id: &str,
        to_envelope_id: &str,
        amount: Money,
        performed_by: Option<&str>,
        note: Option<String>,
        now: DateTime<Utc>,
    ) -> Result<String, operation::OperationError> {
        // ---- validation (no mutation yet) ----
        if from_envelope_id == to_envelope_id {
            return Err(operation::OperationError::SameEnvelope);
        }
        if amount.minor_units() <= 0 {
            return Err(operation::OperationError::NonPositiveAmount);
        }
        let vopes = self.port.view_vopes();
        let from_name = vopes
            .get(from_envelope_id)
            .ok_or_else(|| {
                operation::OperationError::UnknownEnvelope(from_envelope_id.to_string())
            })?
            .name
            .clone();
        let to_name = vopes
            .get(to_envelope_id)
            .ok_or_else(|| operation::OperationError::UnknownEnvelope(to_envelope_id.to_string()))?
            .name
            .clone();
        if let Some(user) = performed_by {
            if !self.users.contains_key(user) {
                return Err(operation::OperationError::UnknownUser(user.to_string()));
            }
        }

        // ---- mutate ----
        let tx_id = self.next_generated_id("transfer", now);
        let transfer = transaction::EnvelopeTransfer {
            date: now.date_naive(),
            description: format!("Transfer: {} -> {}", from_name, to_name),
            amount,
            from_envelope_id: from_envelope_id.to_string(),
            to_envelope_id: to_envelope_id.to_string(),
            performed_by: performed_by.map(str::to_string),
            performed_at: now.to_rfc3339(),
            note: normalize_note(note),
        };
        self.port.apply_envelope_transfer(tx_id.clone(), transfer)?;
        Ok(tx_id)
    }

    /// Applies a signed balance correction to one envelope (Phase 5).
    ///
    /// Same validate-then-mutate discipline as
    /// [`Self::transfer_between_envelopes`]: the delta must be non-zero (it
    /// is signed — negative values reduce the balance), the envelope must
    /// exist, and attribution must be a known user when given. On success a
    /// canonical `BalanceAdjustment` record keyed by the generated id
    /// (`adjust:<unix>-<n>`) is inserted, the delta is applied to the
    /// persisted balance with checked arithmetic, and the envelope's
    /// transaction index gains the id. The account does not save.
    pub fn adjust_envelope_balance(
        &mut self,
        envelope_id: &str,
        delta: Money,
        performed_by: Option<&str>,
        note: Option<String>,
        now: DateTime<Utc>,
    ) -> Result<String, operation::OperationError> {
        // ---- validation (no mutation yet) ----
        if delta.minor_units() == 0 {
            return Err(operation::OperationError::ZeroDelta);
        }
        let name = self
            .port
            .view_vopes()
            .get(envelope_id)
            .ok_or_else(|| operation::OperationError::UnknownEnvelope(envelope_id.to_string()))?
            .name
            .clone();
        if let Some(user) = performed_by {
            if !self.users.contains_key(user) {
                return Err(operation::OperationError::UnknownUser(user.to_string()));
            }
        }

        // ---- mutate ----
        let tx_id = self.next_generated_id("adjust", now);
        let adjustment = transaction::BalanceAdjustment {
            date: now.date_naive(),
            description: format!("Balance adjustment: {}", name),
            amount: delta,
            envelope_id: envelope_id.to_string(),
            performed_by: performed_by.map(str::to_string),
            performed_at: now.to_rfc3339(),
            note: normalize_note(note),
        };
        self.port
            .apply_balance_adjustment(tx_id.clone(), adjustment)?;
        Ok(tx_id)
    }

    /// Phase 5: allocates the next free generated id `<prefix>:<unix>-<n>`
    /// for a record created at `now`. `n` starts at 1 and increments until
    /// the key is unused anywhere in the account (canonical map, Ignore
    /// bucket, or pending queue), so two operations in the same second never
    /// collide. Terminates because every existing key is finite.
    fn next_generated_id(&self, prefix: &str, now: DateTime<Utc>) -> String {
        let unix = now.timestamp();
        let mut n: i64 = 1;
        loop {
            let candidate = format!("{}:{}-{}", prefix, unix, n);
            if !self.port.contains_transaction(&candidate) {
                return candidate;
            }
            n += 1;
        }
    }

    // ------------------------------------------------------------------
    // Phase 6c: envelope management and account rename
    // ------------------------------------------------------------------
    //
    // None of these operations writes an undo entry (they are structural
    // edits, not balance moves); [`Self::remove_envelope`] clears the whole
    // undo stack instead so no undo entry can reference a missing envelope.
    // Every operation validates before mutating: on error the account is
    // byte-identical.

    /// Appends a new envelope (trimmed name, non-negative budget, zero
    /// balance) at the end of the display order and returns its new stable
    /// slug id. Errors: [`envelope::EnvelopeError::EmptyName`],
    /// `NegativeBudget`, `DuplicateName` (case-insensitive against all
    /// envelopes and the Ignore bucket's name).
    pub fn add_envelope(
        &mut self,
        name: &str,
        budget: Money,
    ) -> Result<String, envelope::EnvelopeError> {
        self.port.add_envelope(name, budget)
    }

    /// Sets an envelope's display name (trimmed); its id never changes.
    /// Renaming to its own current name in a different case is allowed.
    /// The Ignore bucket cannot be renamed.
    pub fn rename_envelope(
        &mut self,
        envelope_id: &str,
        new_name: &str,
    ) -> Result<(), envelope::EnvelopeError> {
        self.port.rename_envelope(envelope_id, new_name)
    }

    /// Sets an envelope's persisted monthly budget (non-negative).
    pub fn set_envelope_budget(
        &mut self,
        envelope_id: &str,
        budget: Money,
    ) -> Result<(), envelope::EnvelopeError> {
        self.port.set_envelope_budget(envelope_id, budget)
    }

    /// Deletes an envelope, but only when its balance is zero and it has
    /// no transactions (otherwise
    /// [`envelope::EnvelopeError::NotEmpty`]). The rest keeps its order.
    /// The entire undo stack is cleared as part of the deletion, so no undo
    /// entry can reference the removed envelope.
    pub fn remove_envelope(&mut self, envelope_id: &str) -> Result<(), envelope::EnvelopeError> {
        self.port.remove_envelope(envelope_id)
    }

    /// Sets the account display name (trimmed; non-empty, at most 80
    /// characters).
    pub fn set_account_name(&mut self, name: &str) -> Result<(), envelope::EnvelopeError> {
        const MAX_NAME_CHARS: usize = 80;
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err(envelope::EnvelopeError::EmptyName);
        }
        let len = trimmed.chars().count();
        if len > MAX_NAME_CHARS {
            return Err(envelope::EnvelopeError::NameTooLong {
                len,
                max: MAX_NAME_CHARS,
            });
        }
        self.name = trimmed.to_string();
        Ok(())
    }

    /// Phase 6c: the envelope's history with the `actor` column resolved
    /// from the account's user table (see
    /// [`portfolio::Portfolio::envelope_history`] for the row semantics).
    pub fn envelope_history(
        &self,
        envelope_id: &str,
    ) -> Result<Vec<history::HistoryRow>, history::HistoryError> {
        self.port
            .envelope_history_with_users(envelope_id, Some(&self.users))
    }

    /// Registers a user. The id must be non-empty and unique; `username` and
    /// `display_name` are stored as given.
    pub fn add_user(
        &mut self,
        id: &str,
        username: &str,
        display_name: &str,
    ) -> Result<(), Box<dyn error::Error>> {
        if id.trim().is_empty() {
            return Err(Box::new(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "user id must not be empty",
            )));
        }
        if self.users.contains_key(id) {
            return Err(Box::new(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("user {:?} already exists", id),
            )));
        }
        self.users.insert(
            id.to_string(),
            User {
                username: username.to_string(),
                display_name: display_name.to_string(),
            },
        );
        Ok(())
    }

    /// All registered users, keyed by id.
    pub fn users(&self) -> &BTreeMap<String, User> {
        &self.users
    }
}

/// Notes normalize to `None` when empty or whitespace-only.
fn normalize_note(note: Option<String>) -> Option<String> {
    note.map(|n| n.trim().to_string()).filter(|n| !n.is_empty())
}

/// Atomically writes `bytes` to `acc_path`.
///
/// Strategy (Phase 1 review, shared with [`Account::save_as`] and
/// [`migration::migrate_legacy_file`]):
///
/// 1. Create a temporary file in the DESTINATION's directory with
///    `create_new` (never clobbers an unrelated existing file). Keeping the
///    temp file on the same filesystem makes the replacement rename atomic.
/// 2. Write the complete contents, then flush + synchronize so the data is on
///    stable storage BEFORE the destination is replaced. Any failure leaves
///    the previous valid file intact; the temp file is removed.
/// 3. Close explicitly (matters on Windows), then replace the destination
///    with a same-directory rename:
///      - Unix: rename(2) atomically replaces the destination.
///      - Windows: std::fs::rename uses MoveFileEx with
///        MOVEFILE_REPLACE_EXISTING — an atomic same-volume replace. It fails
///        with a sharing violation if the destination is locked by another
///        process (e.g. cloud sync); that error is returned and the original
///        file is preserved.
///
/// Durability note: the directory entry after the rename is best-effort (no
/// directory fsync), which matches what cloud-synced folders already tolerate.
pub(crate) fn atomic_write_bytes(
    acc_path: &path::Path,
    bytes: &[u8],
) -> Result<(), std::io::Error> {
    let dir = match acc_path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
        _ => path::PathBuf::from("."),
    };

    let file_name = acc_path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "account".to_string());
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp_path = dir.join(format!(
        ".{}-{}-{}.tmp",
        file_name,
        std::process::id(),
        nanos
    ));

    let mut tmp_file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp_path)?;

    let write_result = tmp_file
        .write_all(bytes)
        .and_then(|()| tmp_file.flush())
        .and_then(|()| tmp_file.sync_all());
    if let Err(e) = write_result {
        let _ = fs::remove_file(&tmp_path);
        return Err(e);
    }
    // Close explicitly before the rename (matters on Windows).
    drop(tmp_file);

    if let Err(e) = fs::rename(&tmp_path, acc_path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(e);
    }

    Ok(())
}
