//! Pure validation for the New envelope / Edit budget dialogs (Phase 6c
//! step 1). [`EnvelopeForm`] holds the raw fields; [`EnvelopeForm::validate`]
//! returns the `(name, budget)` pair the app layer needs. No egui state;
//! unit tested in this module.

use app::money::Money;

/// Raw fields of the New envelope… / Edit budget… dialogs.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct EnvelopeForm {
    pub name: String,
    pub budget_text: String,
}

impl EnvelopeForm {
    /// Validate the fields. The name is trimmed (an all-whitespace name is
    /// rejected); the budget must parse and must not be negative.
    pub fn validate(&self) -> Result<(String, Money), String> {
        let name = self.name.trim();
        if name.is_empty() {
            return Err("Enter a name for the envelope".to_string());
        }
        let budget = match Money::parse(self.budget_text.trim()) {
            Ok(budget) => budget,
            Err(_) => return Err("Enter a budget like 25.00".to_string()),
        };
        if budget.minor_units() < 0 {
            return Err("Budget must not be negative".to_string());
        }
        Ok((name.to_string(), budget))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn money(dollars: i64) -> Money {
        Money::from_minor_units(dollars * 100)
    }

    #[test]
    fn valid_form_trims_the_name() {
        let form = EnvelopeForm {
            name: "  Groceries  ".to_string(),
            budget_text: "400.00".to_string(),
        };
        let (name, budget) = form.validate().expect("valid");
        assert_eq!(name, "Groceries");
        assert_eq!(budget, money(400));
    }

    #[test]
    fn zero_budget_is_allowed() {
        let form = EnvelopeForm {
            name: "Gifts".to_string(),
            budget_text: "0".to_string(),
        };
        let (_, budget) = form.validate().expect("valid");
        assert_eq!(budget, Money::ZERO);
    }

    #[test]
    fn empty_name_is_rejected() {
        let form = EnvelopeForm {
            name: "   ".to_string(),
            budget_text: "10.00".to_string(),
        };
        let err = form.validate().expect_err("empty name rejected");
        assert_eq!(err, "Enter a name for the envelope");
    }

    #[test]
    fn bad_budget_is_rejected() {
        let form = EnvelopeForm {
            name: "Gifts".to_string(),
            budget_text: "abc".to_string(),
        };
        let err = form.validate().expect_err("bad budget rejected");
        assert_eq!(err, "Enter a budget like 25.00");
    }

    #[test]
    fn negative_budget_is_rejected() {
        let form = EnvelopeForm {
            name: "Gifts".to_string(),
            budget_text: "-10.00".to_string(),
        };
        let err = form.validate().expect_err("negative rejected");
        assert_eq!(err, "Budget must not be negative");
    }
}
