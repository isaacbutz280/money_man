//! Pure validation for the "Adjust balance…" dialog (Phase 6c step 1).
//!
//! [`AdjustModel`] holds the raw dialog fields; [`AdjustModel::build`]
//! converts them into an [`AdjustRequest`] (a delta the app layer applies
//! with [`app::Account::adjust_envelope_balance`]). All money math happens
//! here through checked [`Money`] arithmetic — no egui state. Unit tested.

use app::money::Money;

/// Which flavour of correction the user picked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AdjustMode {
    /// Move the balance by the entered amount (can be negative).
    #[default]
    ByDelta,
    /// Set the balance to the entered amount.
    SetBalance,
}

/// Raw fields of the Adjust balance… dialog.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AdjustModel {
    pub mode: AdjustMode,
    pub amount_text: String,
    pub note: String,
}

/// A validated correction ready for [`app::Account::adjust_envelope_balance`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdjustRequest {
    pub delta: Money,
    pub note: Option<String>,
}

impl AdjustModel {
    /// Build the request from the current envelope balance.
    ///
    /// - `ByDelta`: the entered amount IS the delta; zero is rejected.
    /// - `SetBalance`: delta = new − current via checked arithmetic; a zero
    ///   delta is rejected with "No change".
    pub fn build(&self, current_balance: Money) -> Result<AdjustRequest, String> {
        let raw = match Money::parse(self.amount_text.trim()) {
            Ok(value) => value,
            Err(_) => return Err("Enter an amount like 25.00".to_string()),
        };
        let delta = match self.mode {
            AdjustMode::ByDelta => raw,
            AdjustMode::SetBalance => match raw.checked_sub(&current_balance) {
                Some(delta) => delta,
                None => return Err("That adjustment is out of range".to_string()),
            },
        };
        if delta.is_zero() {
            return Err("No change".to_string());
        }
        let note = self.note.trim();
        Ok(AdjustRequest {
            delta,
            note: if note.is_empty() {
                None
            } else {
                Some(note.to_string())
            },
        })
    }

    /// Live preview line for the dialog: `"Balance: $10.00 -> $35.00"`.
    /// Shows `?` on the right-hand side while the amount cannot be parsed.
    pub fn describe(&self, current_balance: Money) -> String {
        let parsed = Money::parse(self.amount_text.trim()).ok();
        let target = match (self.mode, parsed) {
            (_, None) => None,
            (AdjustMode::ByDelta, Some(delta)) => current_balance.checked_add(&delta),
            (AdjustMode::SetBalance, Some(new_balance)) => Some(new_balance),
        };
        match target {
            Some(target) => format!(
                "Balance: {} -> {}",
                signed_text(current_balance),
                signed_text(target)
            ),
            None => format!("Balance: {} -> ?", signed_text(current_balance)),
        }
    }
}

/// `-$42.10` / `$21.05` / `$0.00` — sign before the dollar sign.
pub fn signed_text(value: Money) -> String {
    if value.minor_units() < 0 {
        format!("-{}", abs_text(value))
    } else {
        value.to_string()
    }
}

/// Magnitude as `$42.10` (never negative). Uses checked negation so the
/// `i64::MIN` edge case degrades to the signed display instead of panicking.
pub fn abs_text(value: Money) -> String {
    if value.minor_units() < 0 {
        match value.checked_neg() {
            Some(positive) => positive.to_string(),
            None => value.to_string(),
        }
    } else {
        value.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn money(dollars: i64) -> Money {
        Money::from_minor_units(dollars * 100)
    }

    fn model(mode: AdjustMode, amount: &str, note: &str) -> AdjustModel {
        AdjustModel {
            mode,
            amount_text: amount.to_string(),
            note: note.to_string(),
        }
    }

    #[test]
    fn by_delta_uses_the_entered_amount_as_delta() {
        let req = model(AdjustMode::ByDelta, "25.00", "")
            .build(money(10))
            .expect("valid");
        assert_eq!(req.delta, money(25));
        assert_eq!(req.note, None);

        let req = model(AdjustMode::ByDelta, "-5.00", "")
            .build(money(10))
            .expect("valid");
        assert_eq!(req.delta, money(-5));
    }

    #[test]
    fn by_delta_rejects_zero() {
        let err = model(AdjustMode::ByDelta, "0.00", "")
            .build(money(10))
            .expect_err("zero rejected");
        assert_eq!(err, "No change");
    }

    #[test]
    fn set_balance_computes_the_delta() {
        let req = model(AdjustMode::SetBalance, "35.00", "  counted cash  ")
            .build(money(10))
            .expect("valid");
        assert_eq!(req.delta, money(25));
        assert_eq!(req.note.as_deref(), Some("counted cash"));

        // Setting below the current balance yields a negative delta.
        let req = model(AdjustMode::SetBalance, "4.00", "")
            .build(money(10))
            .expect("valid");
        assert_eq!(req.delta, money(-6));
    }

    #[test]
    fn set_balance_rejects_no_change() {
        let err = model(AdjustMode::SetBalance, "10.00", "")
            .build(money(10))
            .expect_err("zero delta rejected");
        assert_eq!(err, "No change");
    }

    #[test]
    fn garbage_amount_gets_the_parse_hint() {
        let err = model(AdjustMode::SetBalance, "abc", "")
            .build(money(10))
            .expect_err("garbage");
        assert_eq!(err, "Enter an amount like 25.00");
    }

    #[test]
    fn set_balance_overflow_is_reported_not_panicking() {
        // current − (−100.00) overflows i64 minor units; the checked
        // arithmetic must surface an error, never a panic.
        let m = model(AdjustMode::SetBalance, "-100.00", "");
        let err = m
            .build(Money::from_minor_units(i64::MAX))
            .expect_err("overflow");
        assert_eq!(err, "That adjustment is out of range");
    }

    #[test]
    fn describe_shows_current_and_target() {
        let m = model(AdjustMode::SetBalance, "35.00", "");
        assert_eq!(m.describe(money(10)), "Balance: $10.00 -> $35.00");

        let m = model(AdjustMode::ByDelta, "25.00", "");
        assert_eq!(m.describe(money(10)), "Balance: $10.00 -> $35.00");

        let m = model(AdjustMode::ByDelta, "-15.00", "");
        assert_eq!(m.describe(money(10)), "Balance: $10.00 -> -$5.00");

        let m = model(AdjustMode::SetBalance, "oops", "");
        assert_eq!(m.describe(money(10)), "Balance: $10.00 -> ?");
    }

    #[test]
    fn signed_text_formats_negatives_with_leading_sign() {
        assert_eq!(signed_text(money(21)), "$21.00");
        assert_eq!(signed_text(money(-42)), "-$42.00");
        assert_eq!(signed_text(Money::ZERO), "$0.00");
    }
}
