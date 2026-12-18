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
//! 2. [`validate_balances`] recomputes each envelope's actual balance from its
//!    allocations and compares it to the persisted value. This is a
//!    **diagnostic** function for migration verification and debugging — it is
//!    *not* an error source, because legitimate accounts routinely have
//!    persisted balances that differ from allocation sums (user adjustments,
//!    transfers, legacy v1 state). The persisted balance is authoritative;
//!    this function never changes anything.

use crate::{money::Money, portfolio::IGNORE_BUCKET_NAME, vope::IGNORE_BUCKET_ID, Account};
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
    for v in envelopes {
        if v.is_ignore_bucket() {
            report.push(
                Severity::Error,
                "ignore_bucket_in_envelopes",
                format!(
                    "envelope {:?} carries the reserved ignore id {:?}",
                    v.name, IGNORE_BUCKET_ID
                ),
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
    }

    // --- unique envelope ids / names ------------------------------------
    let mut seen_ids: Vec<&str> = Vec::new();
    let mut seen_names: Vec<&str> = Vec::new();
    for v in envelopes {
        if v.id.is_empty() {
            report.push(
                Severity::Error,
                "empty_envelope_id",
                format!("envelope {:?} has an empty id", v.name),
            );
        } else if seen_ids.contains(&v.id.as_str()) {
            report.push(
                Severity::Error,
                "duplicate_envelope_id",
                format!("envelope id {:?} is used by more than one envelope", v.id),
            );
        } else {
            seen_ids.push(&v.id);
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
    }

    // --- canonical transaction collection -------------------------------
    let mut seen_tx_ids: Vec<&str> = Vec::new();
    for t in canonical {
        if t.id.is_empty() {
            report.push(
                Severity::Error,
                "empty_transaction_id",
                format!("canonical transaction {:?} has an empty id", t),
            );
        } else if seen_tx_ids.contains(&t.id.as_str()) {
            report.push(
                Severity::Error,
                "duplicate_transaction_id",
                format!(
                    "transaction id {:?} is used by more than one canonical record",
                    t.id
                ),
            );
        } else {
            seen_tx_ids.push(&t.id);
        }
        if t.amount.unsigned_abs() > SANE_MINOR_UNIT_BOUND as u64 {
            report.push(
                Severity::Warning,
                "money_out_of_sane_range",
                format!(
                    "transaction {:?} amount {} exceeds the sanity bound",
                    t, t.amount
                ),
            );
        }
    }
    // Duplicate canonical content (same date+desc+amount stored twice).
    for (i, a) in canonical.iter().enumerate() {
        for b in &canonical[i + 1..] {
            if a == b {
                report.push(
                    Severity::Error,
                    "duplicate_canonical_transaction",
                    format!("canonical transaction {:?} is stored more than once", a),
                );
            }
        }
    }

    // --- envelope references & allocations -------------------------------
    for v in envelopes.iter().chain(std::iter::once(ignore)) {
        if v.transaction_ids.len() != v.allocations.len() {
            report.push(
                Severity::Error,
                "allocation_reference_mismatch",
                format!(
                    "vope {:?} has {} transaction references but {} allocations",
                    v.name,
                    v.transaction_ids.len(),
                    v.allocations.len()
                ),
            );
            continue;
        }
        for (id, alloc) in v.transaction_ids.iter().zip(v.allocations.iter()) {
            if !canonical.iter().any(|t| &t.id == id) {
                report.push(
                    Severity::Error,
                    "dangling_transaction_reference",
                    format!(
                        "vope {:?} references transaction id {:?}, which is not in the canonical collection",
                        v.name, id
                    ),
                );
            }
            if &alloc.transaction_id != id {
                report.push(
                    Severity::Error,
                    "allocation_reference_mismatch",
                    format!(
                        "vope {:?} allocation {} references {:?} but the parallel id is {:?}",
                        v.name, id, alloc.transaction_id, id
                    ),
                );
            }
            if alloc.amount.unsigned_abs() > SANE_MINOR_UNIT_BOUND as u64 {
                report.push(
                    Severity::Warning,
                    "money_out_of_sane_range",
                    format!(
                        "vope {:?} allocation {:?} amount {} exceeds the sanity bound",
                        v.name, alloc, alloc.amount
                    ),
                );
            }
        }
    }

    // --- financial consistency (warnings) --------------------------------
    // Allocations of each canonical transaction should sum to its amount.
    for t in canonical {
        let allocated: Money = canonical_allocation_sum(envelopes, ignore, &t.id);
        let mut count = 0usize;
        for v in envelopes.iter().chain(std::iter::once(ignore)) {
            count += v
                .allocations
                .iter()
                .filter(|a| a.transaction_id == t.id)
                .count();
        }
        if count == 0 {
            report.push(
                Severity::Warning,
                "transaction_unallocated",
                format!(
                    "canonical transaction {:?} is not referenced by any envelope",
                    t
                ),
            );
        } else if allocated != t.amount {
            report.push(
                Severity::Warning,
                "allocation_sum_mismatch",
                format!(
                    "canonical transaction {:?} amount {} but allocations sum to {} (diff {})",
                    t,
                    t.amount,
                    allocated,
                    t.amount - allocated
                ),
            );
        }
    }

    // Envelope budgets sanity (negative budgets are legal; just sanity-bound).
    for v in envelopes {
        if v.budget.unsigned_abs() > SANE_MINOR_UNIT_BOUND as u64
            || v.actual_amount.unsigned_abs() > SANE_MINOR_UNIT_BOUND as u64
        {
            report.push(
                Severity::Warning,
                "money_out_of_sane_range",
                format!("vope {:?} budget/actual exceeds the sanity bound", v.name),
            );
        }
    }

    report
}

fn canonical_allocation_sum<'a>(
    envelopes: &'a [crate::vope::Vope],
    ignore: &'a crate::vope::Vope,
    transaction_id: &str,
) -> Money {
    envelopes
        .iter()
        .chain(std::iter::once(ignore))
        .flat_map(|v| v.allocations.iter())
        .filter(|a| a.transaction_id == transaction_id)
        .fold(Money::ZERO, |acc, a| acc + a.amount)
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

/// Recomputes every envelope's actual balance from its allocations and
/// compares against the persisted value.
///
/// Diagnostic only (migration verification / debugging). Mismatches are
/// expected for accounts with transfers or user-adjusted balances and for
/// migrated v1 files (whose v1 actuals reflected full amounts, not split
/// shares). Never auto-repairs; the persisted balance stays authoritative.
pub fn validate_balances(account: &Account) -> Vec<BalanceDiagnostic> {
    let port = account.get_portfolio();
    port.view_vopes()
        .iter()
        .map(|v| {
            let recomputed: Money = v
                .allocations
                .iter()
                .fold(Money::ZERO, |acc, a| acc + a.amount);
            BalanceDiagnostic {
                vope_id: v.id.clone(),
                vope_name: v.name.clone(),
                persisted: v.actual_amount,
                recomputed,
                difference: v.actual_amount - recomputed,
            }
        })
        .collect()
}
