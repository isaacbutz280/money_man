//! Validation layer (Phase 2): structural invariants + financial diagnostics.
//!
//! Two distinct layers, deliberately separated:
//!
//! 1. [`validate_account`] checks **structural invariants** of a v2 account.
//!    Issues come in two severities: `Error` (the account is malformed —
//!    `Account::open` refuses to load it) and `Warning` (suspicious but
//!    loadable — surfaced in diagnostics/migration reports). Nothing is ever
//!    auto-repaired; validation only reports.
//!
//! 2. [`validate_balances`] recomputes each envelope's actual balance from
//!    the allocations stored on the canonical transactions and compares it to
//!    the persisted value. This is a **diagnostic** function for migration
//!    verification and debugging — it is *not* an error source, because
//!    legitimate accounts routinely have persisted balances that differ from
//!    allocation sums (user adjustments, transfers, legacy v1 state). The
//!    persisted balance is authoritative; this function never changes
//!    anything.

use crate::{
    money::Money,
    portfolio::{TxState, UndoEntry, IGNORE_BUCKET_NAME},
    transaction,
    vope::IGNORE_BUCKET_ID,
    Account,
};
use std::fmt;

/// Severity of a [`ValidationIssue`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    /// Malformed account; `Account::open` refuses to load it.
    Error,
    /// Suspicious but loadable; reported, never auto-repaired.
    Warning,
}

impl Severity {
    pub fn as_str(&self) -> &'static str {
        match self {
            Severity::Error => "error",
            Severity::Warning => "warning",
        }
    }
}

/// One validation finding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidationIssue {
    /// Error vs warning.
    pub severity: Severity,
    /// Stable machine-readable code (e.g. `dangling_transaction_reference`).
    pub code: &'static str,
    /// Human-readable detail.
    pub message: String,
}

impl fmt::Display for ValidationIssue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "[{}] {}: {}",
            self.severity.as_str(),
            self.code,
            self.message
        )
    }
}

/// All findings from [`validate_account`], in check order.
#[derive(Debug, Clone, Default)]
pub struct ValidationReport {
    issues: Vec<ValidationIssue>,
}

impl ValidationReport {
    fn new() -> Self {
        Self { issues: Vec::new() }
    }

    fn push(&mut self, severity: Severity, code: &'static str, message: impl Into<String>) {
        self.issues.push(ValidationIssue {
            severity,
            code,
            message: message.into(),
        });
    }

    /// Structural errors only.
    pub fn errors(&self) -> Vec<&ValidationIssue> {
        self.issues
            .iter()
            .filter(|i| i.severity == Severity::Error)
            .collect()
    }

    /// Structural warnings only.
    pub fn warnings(&self) -> Vec<&ValidationIssue> {
        self.issues
            .iter()
            .filter(|i| i.severity == Severity::Warning)
            .collect()
    }

    pub fn is_clean(&self) -> bool {
        self.errors().is_empty()
    }

    pub fn issues(&self) -> &[ValidationIssue] {
        &self.issues
    }
}

impl fmt::Display for ValidationReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.issues.is_empty() {
            writeln!(f, "validation: no issues")?;
        }
        for issue in &self.issues {
            writeln!(f, "{}", issue)?;
        }
        Ok(())
    }
}

/// Sanity bound for money values: |minor units| above this is flagged as a
/// warning (a sanity check, not a hard limit — negative/overdrawn values are
/// valid and never flagged merely for being negative).
const SANE_MINOR_UNIT_BOUND: i64 = 1_000_000_000_000; // $10 billion in cents

/// Runs all structural invariant checks against an account.
pub fn validate_account(account: &Account) -> ValidationReport {
    let mut report = ValidationReport::new();
    let port = account.get_portfolio();
    let envelopes = port.view_vopes();
    let ignore = port.view_ignore();
    let canonical = port.view_transactions();
    let users = account.get_users();
    // Pending ids as a lookup set (freshly imported transactions are
    // legitimately unallocated while they wait for assignment).
    let pending_set: std::collections::HashSet<&str> = port
        .view_pending_transaction_ids()
        .iter()
        .map(|s| s.as_str())
        .collect();

    // --- schema version -------------------------------------------------
    if account.schema_version() != crate::SCHEMA_VERSION {
        report.push(
            Severity::Error,
            "unsupported_schema_version",
            format!(
                "account schema_version {} is not supported (expected {})",
                account.schema_version(),
                crate::SCHEMA_VERSION
            ),
        );
    }

    // --- ignore bucket identity -----------------------------------------
    if ignore.id != IGNORE_BUCKET_ID {
        report.push(
            Severity::Error,
            "ignore_bucket_wrong_id",
            format!(
                "ignore bucket id {:?} is not the reserved id {:?}",
                ignore.id, IGNORE_BUCKET_ID
            ),
        );
    }
    if ignore.name != IGNORE_BUCKET_NAME {
        report.push(
            Severity::Warning,
            "ignore_bucket_nonstandard_name",
            format!(
                "ignore bucket name {:?} differs from the canonical {:?}",
                ignore.name, IGNORE_BUCKET_NAME
            ),
        );
    }
    if envelopes.contains_key(IGNORE_BUCKET_ID) {
        report.push(
            Severity::Error,
            "ignore_bucket_in_envelopes",
            format!(
                "the envelopes map carries the reserved ignore id {:?}",
                IGNORE_BUCKET_ID
            ),
        );
    }

    // --- envelope keys & names ------------------------------------------
    let mut seen_names: Vec<&str> = Vec::new();
    for (id, v) in envelopes.iter() {
        if id.is_empty() {
            report.push(
                Severity::Error,
                "empty_envelope_id",
                format!("envelope {:?} has an empty id", v.name),
            );
        }
        if v.name.eq_ignore_ascii_case(IGNORE_BUCKET_NAME) || v.name.eq_ignore_ascii_case("ignored")
        {
            report.push(
                Severity::Warning,
                "envelope_name_reserved_ignore",
                format!(
                    "envelope {:?} uses a name reserved for the ignore bucket",
                    v.name
                ),
            );
        }
        if let Some(prev) = seen_names
            .iter()
            .find(|n| n.eq_ignore_ascii_case(&v.name))
            .copied()
        {
            report.push(
                Severity::Warning,
                "duplicate_envelope_name",
                format!(
                    "envelope {:?} duplicates the name {:?} (case-insensitive)",
                    v.name, prev
                ),
            );
        } else {
            seen_names.push(&v.name);
        }
        if v.budget.unsigned_abs() > SANE_MINOR_UNIT_BOUND as u64
            || v.actual_amount.unsigned_abs() > SANE_MINOR_UNIT_BOUND as u64
        {
            report.push(
                Severity::Warning,
                "money_out_of_sane_range",
                format!(
                    "envelope {:?} budget/actual exceeds the sanity bound",
                    v.name
                ),
            );
        }
    }

    // --- canonical transaction keys -------------------------------------
    for (id, t) in canonical.iter() {
        if id.is_empty() {
            report.push(
                Severity::Error,
                "empty_transaction_id",
                format!("canonical transaction {:?} has an empty id", t),
            );
        }
        // Map keys: bank records are keyed by their content fingerprint;
        // runtime-generated transfers/adjustments are keyed by generated
        // ids (`transfer:<unix>-<n>` / `adjust:<unix>-<n>`, see
        // `transaction::parse_generated_id`).
        match t {
            transaction::Transaction::Bank(_) => {
                let expected = t.fingerprint_id();
                if *id != expected {
                    report.push(
                        Severity::Error,
                        "fingerprint_mismatch",
                        format!(
                            "transaction {:?} is stored under key {:?} but its fingerprint is {:?}",
                            t, id, expected
                        ),
                    );
                }
            }
            transaction::Transaction::EnvelopeTransfer(_) => {
                if transaction::parse_generated_id("transfer", id).is_none() {
                    report.push(
                        Severity::Error,
                        "transaction_id_malformed",
                        format!(
                            "transfer {:?} is stored under key {:?}, which is not a well-formed transfer id (expected transfer:<unix>-<n>)",
                            t, id
                        ),
                    );
                }
            }
            transaction::Transaction::BalanceAdjustment(_) => {
                if transaction::parse_generated_id("adjust", id).is_none() {
                    report.push(
                        Severity::Error,
                        "transaction_id_malformed",
                        format!(
                            "adjustment {:?} is stored under key {:?}, which is not a well-formed adjustment id (expected adjust:<unix>-<n>)",
                            t, id
                        ),
                    );
                }
            }
        }
        if t.amount().unsigned_abs() > SANE_MINOR_UNIT_BOUND as u64 {
            report.push(
                Severity::Warning,
                "money_out_of_sane_range",
                format!(
                    "transaction {:?} amount {} exceeds the sanity bound",
                    t,
                    t.amount()
                ),
            );
        }
        // Unknown user references (bank allocations + transfers).
        match t {
            transaction::Transaction::Bank(b) => {
                for (env_id, alloc) in &b.allocations {
                    if let Some(by) = &alloc.assigned_by {
                        if !users.contains_key(by) {
                            report.push(
                                Severity::Error,
                                "unknown_user",
                                format!(
                                    "transaction {:?} allocation for envelope {:?} was assigned by unknown user {:?}",
                                    t, env_id, by
                                ),
                            );
                        }
                    }
                    if alloc.amount.unsigned_abs() > SANE_MINOR_UNIT_BOUND as u64 {
                        report.push(
                            Severity::Warning,
                            "money_out_of_sane_range",
                            format!(
                                "allocation of {:?} for envelope {:?} amount {} exceeds the sanity bound",
                                t, env_id, alloc.amount
                            ),
                        );
                    }
                }
            }
            transaction::Transaction::EnvelopeTransfer(x) => {
                if let Some(by) = &x.performed_by {
                    if !users.contains_key(by) {
                        report.push(
                            Severity::Error,
                            "unknown_user",
                            format!(
                                "transfer {:?} was performed by unknown user {:?}",
                                t, x.performed_by
                            ),
                        );
                    }
                }
                if x.amount.is_negative() || x.amount.is_zero() {
                    report.push(
                        Severity::Error,
                        "nonpositive_transfer_amount",
                        format!(
                            "transfer {:?} has amount {} (must be positive)",
                            t, x.amount
                        ),
                    );
                }
                if x.from_envelope_id == x.to_envelope_id {
                    report.push(
                        Severity::Error,
                        "same_envelope",
                        format!(
                            "transfer {:?} moves money from envelope {:?} to itself",
                            t, x.from_envelope_id
                        ),
                    );
                }
                for env_id in [&x.from_envelope_id, &x.to_envelope_id] {
                    if !envelopes.contains_key(env_id) {
                        report.push(
                            Severity::Error,
                            "unknown_envelope",
                            format!(
                                "transfer {:?} references envelope id {:?}, which does not exist",
                                t, env_id
                            ),
                        );
                    } else if !envelopes[env_id]
                        .transaction_ids
                        .iter()
                        .any(|tid| tid == id)
                    {
                        report.push(
                            Severity::Error,
                            "missing_index_reference",
                            format!(
                                "transfer {:?} is not referenced by envelope {:?}'s transaction index",
                                t, env_id
                            ),
                        );
                    }
                }
            }
            transaction::Transaction::BalanceAdjustment(x) => {
                if let Some(by) = &x.performed_by {
                    if !users.contains_key(by) {
                        report.push(
                            Severity::Error,
                            "unknown_user",
                            format!(
                                "adjustment {:?} was performed by unknown user {:?}",
                                t, x.performed_by
                            ),
                        );
                    }
                }
                if x.amount.is_zero() {
                    report.push(
                        Severity::Error,
                        "zero_delta",
                        format!(
                            "adjustment {:?} has delta {} (must be non-zero)",
                            t, x.amount
                        ),
                    );
                }
                if !envelopes.contains_key(&x.envelope_id) {
                    report.push(
                        Severity::Error,
                        "unknown_envelope",
                        format!(
                            "adjustment {:?} references envelope id {:?}, which does not exist",
                            t, x.envelope_id
                        ),
                    );
                } else if !envelopes[&x.envelope_id]
                    .transaction_ids
                    .iter()
                    .any(|tid| tid == id)
                {
                    report.push(
                        Severity::Error,
                        "missing_index_reference",
                        format!(
                            "adjustment {:?} is not referenced by envelope {:?}'s transaction index",
                            t, x.envelope_id
                        ),
                    );
                }
            }
        }
    }

    // Duplicate canonical content (same bank record stored under two keys).
    let bank_records: Vec<&transaction::Transaction> = canonical
        .values()
        .filter(|t| matches!(t, transaction::Transaction::Bank(_)))
        .collect();
    for (i, a) in bank_records.iter().enumerate() {
        for b in &bank_records[i + 1..] {
            if a == b {
                report.push(
                    Severity::Error,
                    "duplicate_canonical_transaction",
                    format!("canonical transaction {:?} is stored more than once", a),
                );
            }
        }
    }

    // --- pending queue ---------------------------------------------------
    for id in port.view_pending_transaction_ids() {
        match canonical.get(id) {
            None => {
                report.push(
                    Severity::Error,
                    "missing_pending_transaction",
                    format!(
                        "pending transaction id {:?} is not in the canonical collection",
                        id
                    ),
                );
            }
            Some(transaction::Transaction::Bank(b)) => {
                // A pending transaction must not carry allocations yet:
                // assignment moves it out of the queue in the same step.
                if !b.allocations.is_empty() {
                    report.push(
                        Severity::Error,
                        "pending_transaction_allocated",
                        format!(
                            "pending transaction {:?} has {} allocation(s); pending transactions must be unallocated",
                            id,
                            b.allocations.len()
                        ),
                    );
                }
            }
            Some(_) => {}
        }
    }

    // --- envelope indexes & transaction-side allocations -----------------
    for (env_id, v) in envelopes.iter() {
        for id in &v.transaction_ids {
            match canonical.get(id) {
                None => {
                    report.push(
                        Severity::Error,
                        "dangling_transaction_reference",
                        format!(
                            "envelope {:?} references transaction id {:?}, which is not in the canonical collection",
                            v.name, id
                        ),
                    );
                }
                Some(transaction::Transaction::Bank(b)) => {
                    // Vice versa: the transaction must record this envelope.
                    if !b.allocations.contains_key(env_id) {
                        report.push(
                            Severity::Error,
                            "allocation_reference_mismatch",
                            format!(
                                "envelope {:?} references transaction {:?} but that transaction has no allocation for this envelope",
                                v.name, id
                            ),
                        );
                    }
                }
                Some(transaction::Transaction::EnvelopeTransfer(x)) => {
                    // A transfer indexed here must involve this envelope
                    // (as sender or receiver); the endpoints' own indexes
                    // are cross-checked in the transaction-side loop.
                    if x.from_envelope_id != *env_id && x.to_envelope_id != *env_id {
                        report.push(
                            Severity::Error,
                            "index_reference_mismatch",
                            format!(
                                "envelope {:?} references transfer {:?}, which does not involve this envelope",
                                v.name, id
                            ),
                        );
                    }
                }
                Some(transaction::Transaction::BalanceAdjustment(x)) => {
                    if x.envelope_id != *env_id {
                        report.push(
                            Severity::Error,
                            "index_reference_mismatch",
                            format!(
                                "envelope {:?} references adjustment {:?}, which does not target this envelope",
                                v.name, id
                            ),
                        );
                    }
                }
            }
        }
    }
    for (id, t) in canonical.iter() {
        if let transaction::Transaction::Bank(b) = t {
            for (env_id, alloc) in &b.allocations {
                match envelopes.get(env_id) {
                    None => {
                        report.push(
                            Severity::Error,
                            "allocation_reference_mismatch",
                            format!(
                                "transaction {:?} has an allocation for unknown envelope {:?} (amount {})",
                                t, env_id, alloc.amount
                            ),
                        );
                    }
                    Some(env) => {
                        if !env.transaction_ids.contains(id) {
                            report.push(
                                Severity::Error,
                                "allocation_reference_mismatch",
                                format!(
                                    "transaction {:?} allocates to envelope {:?} but that envelope does not reference this transaction",
                                    t, env_id
                                ),
                            );
                        }
                    }
                }
            }
            // Allocations of each bank transaction should sum to its amount.
            let allocated: Money = b
                .allocations
                .values()
                .fold(Money::ZERO, |acc, a| acc + a.amount);
            if b.allocations.is_empty()
                && !ignore.transaction_ids.contains(id)
                && !pending_set.contains(id.as_str())
            {
                // Unallocated and neither pending nor ignored: the account
                // would never know where this money went.
                report.push(
                    Severity::Error,
                    "transaction_unallocated",
                    format!(
                        "canonical transaction {:?} is not referenced by any envelope, is not pending, and is not in the ignore bucket",
                        t
                    ),
                );
            } else if !b.allocations.is_empty() && allocated != b.amount {
                report.push(
                    Severity::Warning,
                    "allocation_sum_mismatch",
                    format!(
                        "canonical transaction {:?} amount {} but allocations sum to {} (diff {})",
                        t,
                        b.amount,
                        allocated,
                        b.amount - allocated
                    ),
                );
            }
        }
    }

    // --- ignore bucket index (Phase 2 shape: parallel arrays) -----------
    for (i, id) in ignore.transaction_ids.iter().enumerate() {
        if !canonical.contains_key(id) {
            report.push(
                Severity::Error,
                "dangling_transaction_reference",
                format!(
                    "ignore bucket references transaction id {:?}, which is not in the canonical collection",
                    id
                ),
            );
        }
        match ignore.allocations.get(i) {
            None => {
                report.push(
                    Severity::Error,
                    "allocation_reference_mismatch",
                    format!(
                        "ignore bucket has {} transaction references but {} allocations",
                        ignore.transaction_ids.len(),
                        ignore.allocations.len()
                    ),
                );
            }
            Some(alloc) => {
                if &alloc.transaction_id != id {
                    report.push(
                        Severity::Error,
                        "allocation_reference_mismatch",
                        format!(
                            "ignore bucket allocation {} references {:?} but the parallel id is {:?}",
                            id, alloc.transaction_id, id
                        ),
                    );
                }
                if alloc.amount.unsigned_abs() > SANE_MINOR_UNIT_BOUND as u64 {
                    report.push(
                        Severity::Warning,
                        "money_out_of_sane_range",
                        format!(
                            "ignore bucket allocation {:?} amount {} exceeds the sanity bound",
                            alloc, alloc.amount
                        ),
                    );
                }
            }
        }
    }

    // --- undo stack references & state consistency (Phase 4) ------------
    // Entries that reference a transaction or envelope which no longer
    // exists could never be undone; entries whose recorded state
    // contradicts their allocations were written by a bug or by hand and
    // must not be trusted either.
    for entry in port.view_undo_stack() {
        match entry {
            UndoEntry::Assign {
                transaction_id,
                envelope_id,
            } => {
                if !canonical.contains_key(transaction_id) {
                    report.push(
                        Severity::Error,
                        "undo_unknown_transaction",
                        format!(
                            "undo entry references transaction id {:?}, which is not in the canonical collection",
                            transaction_id
                        ),
                    );
                }
                if !envelopes.contains_key(envelope_id) {
                    report.push(
                        Severity::Error,
                        "undo_unknown_envelope",
                        format!(
                            "undo entry references envelope id {:?}, which does not exist",
                            envelope_id
                        ),
                    );
                }
            }
            UndoEntry::Assignment {
                transaction_id,
                before_state,
                after_state,
                before_allocations,
                after_allocations,
                ..
            } => {
                if !canonical.contains_key(transaction_id) {
                    report.push(
                        Severity::Error,
                        "undo_unknown_transaction",
                        format!(
                            "undo entry references transaction id {:?}, which is not in the canonical collection",
                            transaction_id
                        ),
                    );
                }
                for env_id in before_allocations.keys().chain(after_allocations.keys()) {
                    if !envelopes.contains_key(env_id) {
                        report.push(
                            Severity::Error,
                            "undo_unknown_envelope",
                            format!(
                                "undo entry for transaction {:?} has an allocation for envelope id {:?}, which does not exist",
                                transaction_id, env_id
                            ),
                        );
                    }
                }
                // State/allocations consistency, only for entries that
                // record states (Phase 3 entries predate them and carry
                // `None`).
                for (side, state, allocs) in [
                    ("before", before_state, before_allocations),
                    ("after", after_state, after_allocations),
                ] {
                    if matches!(state, Some(TxState::Assigned)) && allocs.is_empty() {
                        report.push(
                            Severity::Error,
                            "undo_assigned_without_allocations",
                            format!(
                                "undo entry for transaction {:?} is marked {}-state assigned but carries no allocations",
                                transaction_id, side
                            ),
                        );
                    }
                    if matches!(state, Some(TxState::Pending) | Some(TxState::Ignored))
                        && !allocs.is_empty()
                    {
                        report.push(
                            Severity::Error,
                            "undo_state_with_allocations",
                            format!(
                                "undo entry for transaction {:?} is marked {}-state pending/ignored but carries {} allocation(s)",
                                transaction_id, side, allocs.len()
                            ),
                        );
                    }
                }
            }
            // Transfer entries: Phase 5 entries reference the canonical
            // record they revert (checked below); pre-Phase-5 placeholder
            // entries carry no reference and only their envelope references
            // are checked.
            UndoEntry::Transfer {
                from_envelope_id,
                to_envelope_id,
                amount,
                transaction_id,
                ..
            } => {
                if let Some(tx_id) = transaction_id {
                    if !canonical.contains_key(tx_id) {
                        report.push(
                            Severity::Error,
                            "undo_unknown_transaction",
                            format!(
                                "undo entry references transaction id {:?}, which is not in the canonical collection",
                                tx_id
                            ),
                        );
                    }
                }
                if amount.is_negative() || amount.is_zero() {
                    report.push(
                        Severity::Error,
                        "nonpositive_transfer_amount",
                        format!(
                            "undo transfer entry has amount {} (must be positive)",
                            amount
                        ),
                    );
                }
                if from_envelope_id == to_envelope_id {
                    report.push(
                        Severity::Error,
                        "same_envelope",
                        format!(
                            "undo transfer entry moves money from envelope {:?} to itself",
                            from_envelope_id
                        ),
                    );
                }
                for env_id in [from_envelope_id, to_envelope_id] {
                    if !envelopes.contains_key(env_id) {
                        report.push(
                            Severity::Error,
                            "undo_unknown_envelope",
                            format!(
                                "undo entry references envelope id {:?}, which does not exist",
                                env_id
                            ),
                        );
                    }
                }
            }
            UndoEntry::Adjustment {
                transaction_id,
                envelope_id,
                amount,
                ..
            } => {
                if !canonical.contains_key(transaction_id) {
                    report.push(
                        Severity::Error,
                        "undo_unknown_transaction",
                        format!(
                            "undo entry references transaction id {:?}, which is not in the canonical collection",
                            transaction_id
                        ),
                    );
                }
                if amount.is_zero() {
                    report.push(
                        Severity::Error,
                        "zero_delta",
                        format!(
                            "undo adjustment entry has amount {} (must be non-zero)",
                            amount
                        ),
                    );
                }
                if !envelopes.contains_key(envelope_id) {
                    report.push(
                        Severity::Error,
                        "undo_unknown_envelope",
                        format!(
                            "undo entry references envelope id {:?}, which does not exist",
                            envelope_id
                        ),
                    );
                }
            }
        }
    }

    report
}

/// One envelope's balance recomputation diagnostic.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BalanceDiagnostic {
    /// Envelope id.
    pub vope_id: String,
    /// Envelope name.
    pub vope_name: String,
    /// Persisted `actual_amount_minor` (authoritative).
    pub persisted: Money,
    /// Sum of the envelope's allocations (recomputed).
    pub recomputed: Money,
    /// `persisted - recomputed`.
    pub difference: Money,
}

impl fmt::Display for BalanceDiagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} ({}): persisted {} vs allocations {} (diff {})",
            self.vope_name, self.vope_id, self.persisted, self.recomputed, self.difference
        )
    }
}

/// Recomputes every envelope's actual balance from the allocations stored on
/// the canonical transactions and compares against the persisted value.
///
/// The expected balance is `opening_balance_minor + sum of allocations +
/// transfer terms + adjustment deltas`: a transfer adds its amount to the
/// receiving envelope and subtracts it from the sending one; an adjustment
/// adds its signed delta. The opening balance is the legacy carry-over; zero
/// for runtime envelopes and the "preserve" migration, so their behaviour is
/// unchanged.
///
/// Diagnostic only (migration verification / debugging). Mismatches are
/// expected for accounts with transfers or user-adjusted balances and for
/// migrated v1 files (whose v1 actuals reflected full amounts, not split
/// shares). Never auto-repairs; the persisted balance stays authoritative.
pub fn validate_balances(account: &Account) -> Vec<BalanceDiagnostic> {
    let port = account.get_portfolio();
    port.view_vopes()
        .iter()
        .map(|(id, v)| {
            let allocated: Money = port
                .view_transactions()
                .values()
                .filter_map(|t| match t {
                    transaction::Transaction::Bank(b) => b.allocations.get(id).map(|a| a.amount),
                    transaction::Transaction::EnvelopeTransfer(x) => {
                        if x.to_envelope_id == *id {
                            Some(x.amount)
                        } else if x.from_envelope_id == *id {
                            x.amount.checked_neg()
                        } else {
                            None
                        }
                    }
                    transaction::Transaction::BalanceAdjustment(x) => {
                        if x.envelope_id == *id {
                            Some(x.amount)
                        } else {
                            None
                        }
                    }
                })
                .fold(Money::ZERO, |acc, a| acc + a);
            let recomputed = v.opening_balance_minor + allocated;
            BalanceDiagnostic {
                vope_id: id.clone(),
                vope_name: v.name.clone(),
                persisted: v.actual_amount,
                recomputed,
                difference: v.actual_amount - recomputed,
            }
        })
        .collect()
}
