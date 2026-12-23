//! Pure validation for the transfer dialog (Phase 6c step 1).
//!
//! No egui state: [`TransferModel`] holds the raw dialog fields,
//! [`TransferModel::validate`] turns them into a [`TransferRequest`] the
//! app layer can apply. Unit tested in this module.

use app::money::Money;

/// Raw fields of the Transfer… dialog. `from`/`to` are envelope ids.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TransferModel {
    pub from: String,
    pub to: String,
    pub amount_text: String,
    pub note: String,
}

/// A validated transfer ready for [`app::Account::transfer_between_envelopes`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferRequest {
    pub from: String,
    pub to: String,
    pub amount: Money,
    pub note: Option<String>,
}

/// Validate the dialog fields. `envelopes` is the `(id, name)` list of every
/// envelope except the Ignore bucket; a `from`/`to` that is empty, unknown
/// or equal to the other one is rejected.
pub fn validate_transfer(
    model: &TransferModel,
    envelopes: &[(String, String)],
) -> Result<TransferRequest, String> {
    let known = |id: &str| envelopes.iter().any(|(known_id, _)| known_id == id);
    if model.from.is_empty() || model.to.is_empty() || model.from == model.to {
        return Err("Choose two different envelopes".to_string());
    }
    if !known(&model.from) || !known(&model.to) {
        return Err("Choose two different envelopes".to_string());
    }
    let amount = match Money::parse(model.amount_text.trim()) {
        Ok(amount) => amount,
        Err(_) => return Err("Enter an amount like 25.00".to_string()),
    };
    if amount.is_zero() || amount.minor_units() < 0 {
        return Err("Amount must be greater than 0".to_string());
    }
    let note = model.note.trim();
    Ok(TransferRequest {
        from: model.from.clone(),
        to: model.to.clone(),
        amount,
        note: if note.is_empty() {
            None
        } else {
            Some(note.to_string())
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn envelopes() -> Vec<(String, String)> {
        vec![
            ("groceries".to_string(), "Groceries".to_string()),
            ("gas".to_string(), "Gas".to_string()),
        ]
    }

    fn model(from: &str, to: &str, amount: &str, note: &str) -> TransferModel {
        TransferModel {
            from: from.to_string(),
            to: to.to_string(),
            amount_text: amount.to_string(),
            note: note.to_string(),
        }
    }

    #[test]
    fn valid_transfer_carries_amount_and_trimmed_note() {
        let req = validate_transfer(
            &model("groceries", "gas", "25.00", "  lunch  "),
            &envelopes(),
        )
        .expect("valid");
        assert_eq!(req.from, "groceries");
        assert_eq!(req.to, "gas");
        assert_eq!(req.amount, Money::parse("25.00").expect("money"));
        assert_eq!(req.note.as_deref(), Some("lunch"));
    }

    #[test]
    fn empty_note_becomes_none() {
        let req = validate_transfer(&model("groceries", "gas", "1.00", "   "), &envelopes())
            .expect("valid");
        assert_eq!(req.note, None);
    }

    #[test]
    fn negative_amount_is_accepted_by_parse_but_rejected_by_rule() {
        // The dialog only moves money from -> to, so negative amounts are a
        // user error, not a transfer.
        let err = validate_transfer(&model("groceries", "gas", "-5.00", ""), &envelopes())
            .expect_err("negative rejected");
        assert_eq!(err, "Amount must be greater than 0");
    }

    #[test]
    fn zero_amount_is_rejected() {
        let err = validate_transfer(&model("groceries", "gas", "0.00", ""), &envelopes())
            .expect_err("zero rejected");
        assert_eq!(err, "Amount must be greater than 0");
    }

    #[test]
    fn garbage_amount_gets_the_parse_hint() {
        let err = validate_transfer(&model("groceries", "gas", "abc", ""), &envelopes())
            .expect_err("garbage rejected");
        assert_eq!(err, "Enter an amount like 25.00");
        let err = validate_transfer(&model("groceries", "gas", "", ""), &envelopes())
            .expect_err("empty rejected");
        assert_eq!(err, "Enter an amount like 25.00");
    }

    #[test]
    fn same_envelope_and_unknown_ids_are_rejected() {
        let err = validate_transfer(&model("groceries", "groceries", "1.00", ""), &envelopes())
            .expect_err("same rejected");
        assert_eq!(err, "Choose two different envelopes");
        let err = validate_transfer(&model("groceries", "", "1.00", ""), &envelopes())
            .expect_err("empty to rejected");
        assert_eq!(err, "Choose two different envelopes");
        let err = validate_transfer(&model("groceries", "crypto", "1.00", ""), &envelopes())
            .expect_err("unknown to rejected");
        assert_eq!(err, "Choose two different envelopes");
    }

    #[test]
    fn amount_with_symbols_and_whitespace_parses() {
        let req = validate_transfer(&model("groceries", "gas", " $25.00 ", ""), &envelopes())
            .expect("ok");
        assert_eq!(req.amount, Money::parse("25.00").expect("money"));
    }
}
