//! Assignment (Phase 3): spec types, error variants, and the pure
//! allocation arithmetic behind [`crate::Account::assign_transaction_v2`].
//!
//! The mutation itself lives on `Account`/`Portfolio` (this module never
//! touches account state); everything here is validation + math that can be
//! reasoned about in isolation.

use std::fmt;

use crate::money::Money;

/// Envelope ids are stable slug strings (see [`crate::envelope::slugify_name`]).
pub type EnvelopeId = String;

/// What to do with one transaction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AssignSpec {
    /// Route the whole transaction to the Ignore bucket.
    Ignore,
    /// Equal weights: every envelope gets an even share.
    Even(Vec<EnvelopeId>),
    /// Non-negative integer weights (relative shares).
    Weighted(Vec<(EnvelopeId, u64)>),
    /// Explicit amounts; must sum EXACTLY to the transaction amount.
    Amounts(Vec<(EnvelopeId, Money)>),
    /// Budget-share split (Phase 8): the selected envelope ids (no
    /// duplicates); each envelope's share is its budget divided by the
    /// total budget of the selection, computed with the same
    /// largest-remainder code as [`AssignSpec::Weighted`].
    ByBudget(Vec<EnvelopeId>),
}

/// The validated plan handed to the portfolio mutator.
#[derive(Debug, Clone)]
pub(crate) struct AssignPlan {
    /// `(envelope_id, amount)` in selection order. Empty for [`AssignSpec::Ignore`].
    pub shares: Vec<(EnvelopeId, Money)>,
    /// `true` routes the whole amount to the Ignore bucket instead.
    pub ignore: bool,
}

/// What a successful assignment did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssignOutcome {
    pub transaction_id: String,
    /// `(envelope_id, amount)` applied, in selection order (empty when
    /// ignored; [`AssignSpec::ByBudget`] yields id order).
    pub allocations: Vec<(EnvelopeId, Money)>,
    /// `true` when the transaction was routed to the Ignore bucket.
    pub ignored: bool,
}

/// Every way an assignment can be refused. Nothing mutates when any of these
/// is returned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AssignError {
    /// No canonical transaction carries this id.
    UnknownTransaction(String),
    /// The transaction is not in the pending queue (already assigned, or
    /// already ignored).
    NotPending(String),
    /// The transaction is pending; reassign/unassign require an assigned or
    /// ignored transaction (Phase 4 editing).
    NotAssigned(String),
    /// A selected envelope does not exist.
    UnknownEnvelope(EnvelopeId),
    /// `assigned_by` references an unknown user id.
    UnknownUser(String),
    /// The selection is empty.
    EmptySelection,
    /// The same envelope appears twice in the selection.
    DuplicateEnvelopeInSelection(EnvelopeId),
    /// All weights are zero (Weighted).
    ZeroTotalWeight,
    /// None of the selected envelopes has a budget (ByBudget, Phase 8).
    NoBudget,
    /// A selected envelope's budget is negative (ByBudget, Phase 8).
    InvalidBudget(EnvelopeId),
    /// Explicit amounts do not sum exactly to the transaction amount.
    AmountsDoNotSum { expected: Money, got: Money },
    /// Arithmetic overflow or another invalid numeric input.
    OverflowOrInvalid(String),
}

impl fmt::Display for AssignError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AssignError::UnknownTransaction(id) => {
                write!(f, "unknown transaction {:?}", id)
            }
            AssignError::NotPending(id) => write!(
                f,
                "transaction {:?} is not pending (already assigned or ignored)",
                id
            ),
            AssignError::NotAssigned(id) => write!(
                f,
                "transaction {:?} is pending; only assigned or ignored transactions can be reassigned or unassigned",
                id
            ),
            AssignError::UnknownEnvelope(id) => write!(f, "unknown envelope {:?}", id),
            AssignError::UnknownUser(id) => write!(f, "unknown user {:?}", id),
            AssignError::EmptySelection => write!(f, "empty assignment selection"),
            AssignError::DuplicateEnvelopeInSelection(id) => {
                write!(f, "envelope {:?} appears more than once in the selection", id)
            }
            AssignError::ZeroTotalWeight => write!(f, "total weight is zero"),
            AssignError::NoBudget => write!(
                f,
                "None of the selected envelopes has a budget, so a budget-share split is not possible"
            ),
            AssignError::InvalidBudget(id) => {
                write!(f, "envelope {:?} has a negative budget", id)
            }
            AssignError::AmountsDoNotSum { expected, got } => write!(
                f,
                "explicit amounts sum to {} but the transaction amount is {} (diff {})",
                got,
                expected,
                *expected - *got
            ),
            AssignError::OverflowOrInvalid(detail) => {
                write!(f, "assignment overflow/invalid input: {}", detail)
            }
        }
    }
}

impl std::error::Error for AssignError {}

/// Splits `amount` across `weights` (sum > 0) using exact largest-remainder
/// arithmetic on the ABSOLUTE amount, then re-applies the sign, so ties
/// break toward the earlier input entry for both signs (e.g. -1000 over
/// `[1, 1, 1]` -> `[-334, -333, -333]`). The shares always sum exactly to
/// `amount`.
fn allocate_signed(amount: Money, weights: &[i128]) -> Result<Vec<i64>, AssignError> {
    let minor = amount.minor_units();
    // i64::MIN has no positive i64 mirror; refuse rather than wrap.
    if minor == i64::MIN {
        return Err(AssignError::OverflowOrInvalid(
            "amount is i64::MIN minor units".to_string(),
        ));
    }
    let abs = minor.unsigned_abs() as i64;
    // Guard the i128 product inside the splitter (amount * weight).
    let amount_i128 = minor.unsigned_abs() as i128;
    for w in weights {
        if amount_i128.checked_mul(*w).is_none() {
            return Err(AssignError::OverflowOrInvalid(
                "amount * weight overflows i128".to_string(),
            ));
        }
    }
    let shares = crate::portfolio::split_amount_minor(abs, weights);
    if minor < 0 {
        Ok(shares.into_iter().map(|s| -s).collect())
    } else {
        Ok(shares)
    }
}

/// Validates the selection and computes `(envelope_id, amount)` shares.
/// Pure: no account state is touched, so callers can validate-then-mutate
/// with all-or-nothing semantics.
pub(crate) fn compute_shares(
    amount: Money,
    spec: &AssignSpec,
) -> Result<Vec<(EnvelopeId, Money)>, AssignError> {
    let (ids, weights): (Vec<EnvelopeId>, Vec<i128>) = match spec {
        AssignSpec::Ignore => return Ok(Vec::new()),
        AssignSpec::Even(ids) => {
            check_selection(ids)?;
            (ids.clone(), vec![1i128; ids.len()])
        }
        AssignSpec::Weighted(pairs) => {
            let ids: Vec<EnvelopeId> = pairs.iter().map(|(id, _)| id.clone()).collect();
            check_selection(&ids)?;
            let weights: Vec<i128> = pairs.iter().map(|(_, w)| *w as i128).collect();
            if weights.iter().sum::<i128>() == 0 {
                return Err(AssignError::ZeroTotalWeight);
            }
            (ids, weights)
        }
        AssignSpec::Amounts(pairs) => {
            let ids: Vec<EnvelopeId> = pairs.iter().map(|(id, _)| id.clone()).collect();
            check_selection(&ids)?;
            // Explicit amounts: sum must match exactly (checked addition).
            let mut sum = Money::ZERO;
            for (_, amt) in pairs {
                sum = sum.checked_add(amt).ok_or_else(|| {
                    AssignError::OverflowOrInvalid("explicit amounts overflow".to_string())
                })?;
            }
            if sum != amount {
                return Err(AssignError::AmountsDoNotSum {
                    expected: amount,
                    got: sum,
                });
            }
            return Ok(pairs.clone());
        }
        AssignSpec::ByBudget(_) => {
            // Budget-share splits need the envelopes' budgets, which this
            // pure function does not have; the account operations resolve
            // them and go through [`compute_shares_for_account`], and the
            // GUI previews via [`preview_budget_shares`].
            return Err(AssignError::OverflowOrInvalid(
                "budget-share split requires envelope budgets; use preview_budget_shares"
                    .to_string(),
            ));
        }
    };

    let shares = allocate_signed(amount, &weights)?;
    Ok(ids
        .into_iter()
        .zip(shares)
        .map(|(id, s)| (id, Money::from_minor_units(s)))
        .collect())
}

/// Pure preview of how `amount` splits under `spec`, without touching any
/// account (Phase 6a step 0). Reuses the exact share math the assign
/// operation uses, so the GUI can show a live breakdown. Envelope existence
/// is NOT checked here — callers validate ids against the account (see
/// [`assign_transaction_v2`]); [`AssignSpec::Ignore`] previews as empty.
/// [`AssignSpec::ByBudget`] previews as an error here (no budgets); use
/// [`preview_budget_shares`] for that mode.
pub fn preview_shares(
    spec: &AssignSpec,
    amount: Money,
) -> Result<Vec<(EnvelopeId, Money)>, AssignError> {
    compute_shares(amount, spec)
}

/// The single place an [`AssignSpec`] becomes allocations for the account
/// operations ([`crate::Account::assign_transaction_v2`] and
/// [`crate::Account::reassign_transaction`]). `budgets` must hold one
/// `(id, budget)` pair per selected envelope for [`AssignSpec::ByBudget`]
/// (the caller resolves them from the account and reports
/// [`AssignError::UnknownEnvelope`]); it is ignored for the other specs.
pub(crate) fn compute_shares_for_account(
    amount: Money,
    spec: &AssignSpec,
    budgets: &[(EnvelopeId, Money)],
) -> Result<Vec<(EnvelopeId, Money)>, AssignError> {
    match spec {
        AssignSpec::Ignore => Ok(Vec::new()),
        AssignSpec::ByBudget(_) => preview_budget_shares(budgets, amount),
        AssignSpec::Even(_) | AssignSpec::Weighted(_) | AssignSpec::Amounts(_) => {
            compute_shares(amount, spec)
        }
    }
}

/// Pure budget-share split (Phase 8): each selected envelope receives
/// `amount * budget / total_budget`, using the same largest-remainder code
/// as [`AssignSpec::Weighted`] with `weight = budget_minor`. `envelopes`
/// are the selected `(id, budget)` pairs; validation mirrors the account
/// path: empty selection → [`AssignError::EmptySelection`], duplicate ids →
/// [`AssignError::DuplicateEnvelopeInSelection`], a negative budget →
/// [`AssignError::InvalidBudget`], a zero total budget →
/// [`AssignError::NoBudget`]. Entries are sorted by envelope id so
/// largest-remainder ties go to the earlier id in id order; a zero-budget
/// envelope never receives a leftover cent (its exact share is 0 with
/// remainder 0, so it can never win the remainder distribution). The sign
/// of `amount` is applied after splitting the absolute value.
pub fn preview_budget_shares(
    envelopes: &[(EnvelopeId, Money)],
    amount: Money,
) -> Result<Vec<(EnvelopeId, Money)>, AssignError> {
    let ids: Vec<EnvelopeId> = envelopes.iter().map(|(id, _)| id.clone()).collect();
    check_selection(&ids)?;
    for (id, budget) in envelopes {
        if budget.is_negative() {
            return Err(AssignError::InvalidBudget(id.clone()));
        }
    }
    let mut total = Money::ZERO;
    for (_, budget) in envelopes {
        total = total
            .checked_add(budget)
            .ok_or_else(|| AssignError::OverflowOrInvalid("total budget overflows".to_string()))?;
    }
    if total.is_zero() {
        return Err(AssignError::NoBudget);
    }
    // Deterministic tie-break: largest-remainder ties go to the earlier id.
    let mut sorted: Vec<&(EnvelopeId, Money)> = envelopes.iter().collect();
    sorted.sort_by(|a, b| a.0.cmp(&b.0));
    let weights: Vec<i128> = sorted
        .iter()
        .map(|(_, budget)| budget.minor_units() as i128)
        .collect();
    let shares = allocate_signed(amount, &weights)?;
    Ok(sorted
        .into_iter()
        .zip(shares)
        .map(|((id, _), share)| (id.clone(), Money::from_minor_units(share)))
        .collect())
}

/// Share of `total` in tenths of a percent (500 means 50.0%), rounded half
/// up, using i128 integer math. `None` when `total` is zero; a negative
/// `budget` clamps to 0 tenths.
pub fn budget_percent_tenths(budget: Money, total: Money) -> Option<u32> {
    let total_minor = total.minor_units();
    if total_minor == 0 {
        return None;
    }
    // floor(budget * 1000 / total + 1/2) == (2000 * budget + total) / (2 * total)
    let numerator = i128::from(budget.minor_units()) * 2000 + i128::from(total_minor);
    let denominator = i128::from(total_minor) * 2;
    // Truncating division; for non-negative inputs this is the floor, and
    // the +total term provides the half-up rounding.
    let tenths = numerator / denominator;
    Some(tenths.clamp(0, u32::MAX as i128) as u32)
}

/// Selection invariants: non-empty, no duplicate envelope ids.
fn check_selection(ids: &[EnvelopeId]) -> Result<(), AssignError> {
    if ids.is_empty() {
        return Err(AssignError::EmptySelection);
    }
    let mut seen: Vec<&str> = Vec::with_capacity(ids.len());
    for id in ids {
        if seen.contains(&id.as_str()) {
            return Err(AssignError::DuplicateEnvelopeInSelection(id.clone()));
        }
        seen.push(id.as_str());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::money::Money;

    fn m(minor: i64) -> Money {
        Money::from_minor_units(minor)
    }

    #[test]
    fn even_split_positive_and_negative_sum_exactly() {
        let shares = compute_shares(
            m(1000),
            &AssignSpec::Even(vec!["a".into(), "b".into(), "c".into()]),
        )
        .expect("ok");
        let units: Vec<i64> = shares.iter().map(|(_, x)| x.minor_units()).collect();
        assert_eq!(units, vec![334, 333, 333]); // ties -> earliest entry
        assert_eq!(units.iter().sum::<i64>(), 1000);

        let shares = compute_shares(
            m(-1000),
            &AssignSpec::Even(vec!["a".into(), "b".into(), "c".into()]),
        )
        .expect("ok");
        let units: Vec<i64> = shares.iter().map(|(_, x)| x.minor_units()).collect();
        assert_eq!(units, vec![-334, -333, -333]);
        assert_eq!(units.iter().sum::<i64>(), -1000);
    }

    #[test]
    fn weighted_split_with_remainders() {
        // weights 3,1 over 100 -> 75, 25
        let shares = compute_shares(
            m(100),
            &AssignSpec::Weighted(vec![("a".into(), 3), ("b".into(), 1)]),
        )
        .expect("ok");
        let units: Vec<i64> = shares.iter().map(|(_, x)| x.minor_units()).collect();
        assert_eq!(units, vec![75, 25]);

        // weights 1,1,1 over 10 -> 4,3,3 (ties -> earliest entry)
        let shares = compute_shares(
            m(10),
            &AssignSpec::Weighted(vec![("a".into(), 1), ("b".into(), 1), ("c".into(), 1)]),
        )
        .expect("ok");
        let units: Vec<i64> = shares.iter().map(|(_, x)| x.minor_units()).collect();
        assert_eq!(units, vec![4, 3, 3]);
        assert_eq!(units.iter().sum::<i64>(), 10);
    }

    #[test]
    fn amounts_must_sum_exactly() {
        let ok = compute_shares(
            m(-500),
            &AssignSpec::Amounts(vec![("a".into(), m(-300)), ("b".into(), m(-200))]),
        );
        assert!(ok.is_ok());

        let err = compute_shares(
            m(-500),
            &AssignSpec::Amounts(vec![("a".into(), m(-300)), ("b".into(), m(-199))]),
        )
        .expect_err("off by one cent");
        assert!(matches!(err, AssignError::AmountsDoNotSum { .. }));
    }

    #[test]
    fn selection_invariants() {
        assert!(matches!(
            compute_shares(m(100), &AssignSpec::Even(vec![])),
            Err(AssignError::EmptySelection)
        ));
        assert!(matches!(
            compute_shares(m(100), &AssignSpec::Even(vec!["a".into(), "a".into()])),
            Err(AssignError::DuplicateEnvelopeInSelection(_))
        ));
        assert!(matches!(
            compute_shares(
                m(100),
                &AssignSpec::Weighted(vec![("a".into(), 0), ("b".into(), 0)])
            ),
            Err(AssignError::ZeroTotalWeight)
        ));
    }
}
