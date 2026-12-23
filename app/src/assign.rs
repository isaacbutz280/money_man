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
    /// `(envelope_id, amount)` applied, in selection order (empty when ignored).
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
    };

    let shares = allocate_signed(amount, &weights)?;
    Ok(ids
        .into_iter()
        .zip(shares.into_iter())
        .map(|(id, s)| (id, Money::from_minor_units(s)))
        .collect())
}

/// Pure preview of how `amount` splits under `spec`, without touching any
/// account (Phase 6a step 0). Reuses the exact share math the assign
/// operation uses, so the GUI can show a live breakdown. Envelope existence
/// is NOT checked here — callers validate ids against the account (see
/// [`assign_transaction_v2`]); [`AssignSpec::Ignore`] previews as empty.
pub fn preview_shares(
    spec: &AssignSpec,
    amount: Money,
) -> Result<Vec<(EnvelopeId, Money)>, AssignError> {
    compute_shares(amount, spec)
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
