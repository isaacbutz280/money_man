//! Pure assignment model for the Assign screen (Phase 6a step 3).
//!
//! This module holds the UI state of the assign grid — which envelopes are
//! selected, the current split mode, per-envelope weights and exact amounts,
//! the note and the attributed user — and delegates every piece of money math
//! to [`app::assign::preview_shares`]. Nothing here touches account state or
//! egui, so the whole model is unit-testable in isolation.

use app::assign::{preview_shares, AssignSpec};
use app::money::Money;

/// How the amount of the pending transaction is split.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AssignMode {
    /// Split evenly among the selected envelopes.
    #[default]
    Even,
    /// Split by per-envelope integer weights (relative shares).
    Weighted,
    /// Enter exact amounts that must sum exactly to the transaction amount.
    Amounts,
}

/// One envelope row of the assignment grid.
#[derive(Debug, Clone)]
pub struct EnvelopeInput {
    /// Stable slug id (never shown to the user).
    pub id: String,
    /// Display name (may change after a rename).
    pub name: String,
    /// Selected for assignment (rendered dark green).
    pub selected: bool,
    /// Weight used in [`AssignMode::Weighted`]; defaults to 1.
    pub weight: u64,
    /// Exact amount used in [`AssignMode::Amounts`] (signed, minor units).
    pub amount: Money,
}

impl EnvelopeInput {
    fn new(id: String, name: String) -> Self {
        EnvelopeInput {
            id,
            name,
            selected: false,
            weight: 1,
            amount: Money::ZERO,
        }
    }
}

/// UI state of the assign screen for the transaction currently on deck.
#[derive(Debug, Default)]
pub struct AssignModel {
    /// Grid rows in account envelope order (the Ignore bucket is never here).
    pub envelopes: Vec<EnvelopeInput>,
    /// Current split mode.
    pub mode: AssignMode,
    /// Free-text note attached to the assignment.
    pub note: String,
    /// User who performed the assignment (`None` = unattributed).
    pub user: Option<String>,
}

impl AssignModel {
    /// Rebuild the grid from the account's envelope list (`(id, name)` pairs
    /// in account order). Rows whose envelope still exists keep their
    /// selection/weight/amount (with the fresh display name); rows whose
    /// envelope disappeared are dropped.
    pub fn sync_envelopes(&mut self, current: &[(String, String)]) {
        let mut next = Vec::with_capacity(current.len());
        for (id, name) in current {
            let row = match self.envelopes.iter().find(|e| &e.id == id) {
                Some(old) => EnvelopeInput {
                    id: id.clone(),
                    name: name.clone(),
                    selected: old.selected,
                    weight: old.weight,
                    amount: old.amount,
                },
                None => EnvelopeInput::new(id.clone(), name.clone()),
            };
            next.push(row);
        }
        self.envelopes = next;
    }

    /// Toggle the selection of the envelope with the given id.
    pub fn toggle(&mut self, id: &str) {
        if let Some(row) = self.envelopes.iter_mut().find(|e| e.id == id) {
            row.selected = !row.selected;
        }
    }

    /// Deselect every envelope (weights and amounts are kept).
    pub fn clear_selection(&mut self) {
        for row in &mut self.envelopes {
            row.selected = false;
        }
    }

    /// Called after a successful assign or ignore: clears the per-transaction
    /// inputs (selection and note) so the next pending transaction starts
    /// fresh. The mode and the attributed user intentionally persist.
    pub fn reset_for_next_transaction(&mut self) {
        self.clear_selection();
        self.note.clear();
    }

    /// Selected envelope ids, in grid order.
    pub fn selected_ids(&self) -> Vec<String> {
        self.envelopes
            .iter()
            .filter(|e| e.selected)
            .map(|e| e.id.clone())
            .collect()
    }

    /// Build the app-level spec for the current mode. Always returns a spec
    /// (even an empty one); validation happens in [`Self::preview`] and in
    /// the actual assignment, so the UI can show live error messages.
    pub fn build_spec(&self) -> AssignSpec {
        let selected: Vec<&EnvelopeInput> = self.envelopes.iter().filter(|e| e.selected).collect();
        match self.mode {
            AssignMode::Even => AssignSpec::Even(selected.iter().map(|e| e.id.clone()).collect()),
            AssignMode::Weighted => AssignSpec::Weighted(
                selected
                    .iter()
                    .map(|e| (e.id.clone(), e.weight))
                    .collect::<Vec<_>>(),
            ),
            AssignMode::Amounts => AssignSpec::Amounts(
                selected
                    .iter()
                    .map(|e| (e.id.clone(), e.amount))
                    .collect::<Vec<_>>(),
            ),
        }
    }

    /// Preview the shares the current state would produce for `amount`.
    /// Errors become readable messages for the status bar / preview area.
    pub fn preview(&self, amount: Money) -> Result<Vec<(String, Money)>, String> {
        preview_shares(&self.build_spec(), amount).map_err(|e| e.to_string())
    }

    /// Sum of the exact amounts entered for the selected envelopes (Amounts
    /// mode). `None` on arithmetic overflow.
    pub fn entered_total(&self) -> Option<Money> {
        let mut total = Money::ZERO;
        for row in self.envelopes.iter().filter(|e| e.selected) {
            total = total.checked_add(&row.amount)?;
        }
        Some(total)
    }

    /// How much of `amount` is still undistributed (negative when the entered
    /// amounts overshoot). `None` on arithmetic overflow.
    pub fn remaining(&self, amount: Money) -> Option<Money> {
        amount.checked_sub(&self.entered_total()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn two_envelopes() -> AssignModel {
        let mut model = AssignModel::default();
        model.sync_envelopes(&[
            ("groceries".to_string(), "Groceries".to_string()),
            ("gas".to_string(), "Gas".to_string()),
        ]);
        model
    }

    #[test]
    fn default_mode_is_even() {
        assert_eq!(AssignModel::default().mode, AssignMode::Even);
    }

    #[test]
    fn sync_adds_rows_and_keeps_order() {
        let model = two_envelopes();
        let ids: Vec<&str> = model.envelopes.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(ids, vec!["groceries", "gas"]);
        assert_eq!(model.envelopes[0].weight, 1, "weight defaults to 1");
        assert_eq!(model.envelopes[0].amount, Money::ZERO);
        assert!(!model.envelopes[0].selected);
    }

    #[test]
    fn sync_keeps_state_of_surviving_envelopes_and_refreshes_names() {
        let mut model = two_envelopes();
        model.toggle("gas");
        model.envelopes[1].weight = 3;
        model.envelopes[1].amount = Money::from_minor_units(-250);
        // Rename "Gas" and add a third envelope.
        model.sync_envelopes(&[
            ("groceries".to_string(), "Groceries".to_string()),
            ("gas".to_string(), "Fuel".to_string()),
            ("fun".to_string(), "Fun".to_string()),
        ]);
        assert_eq!(model.envelopes.len(), 3);
        assert!(!model.envelopes[0].selected);
        assert!(model.envelopes[1].selected, "selection survives sync");
        assert_eq!(model.envelopes[1].weight, 3, "weight survives sync");
        assert_eq!(model.envelopes[1].amount, Money::from_minor_units(-250));
        assert_eq!(model.envelopes[1].name, "Fuel", "name is refreshed");
        assert!(!model.envelopes[2].selected, "new row starts unselected");
    }

    #[test]
    fn sync_drops_removed_envelopes() {
        let mut model = two_envelopes();
        model.toggle("groceries"); // survives the sync
        model.toggle("gas"); // disappears with its envelope
        model.sync_envelopes(&[("groceries".to_string(), "Groceries".to_string())]);
        assert_eq!(model.selected_ids(), vec!["groceries".to_string()]);
        assert_eq!(model.envelopes.len(), 1);
    }

    #[test]
    fn toggle_flips_selection() {
        let mut model = two_envelopes();
        model.toggle("groceries");
        assert!(model.envelopes[0].selected);
        model.toggle("groceries");
        assert!(!model.envelopes[0].selected);
        model.toggle("does-not-exist"); // no panic, no effect
        assert!(model.selected_ids().is_empty());
    }

    #[test]
    fn clear_selection_keeps_weights_and_amounts() {
        let mut model = two_envelopes();
        model.mode = AssignMode::Weighted;
        model.toggle("groceries");
        model.envelopes[0].weight = 5;
        model.toggle("gas");
        model.envelopes[1].amount = Money::from_minor_units(-100);
        model.clear_selection();
        assert!(model.selected_ids().is_empty());
        assert_eq!(model.envelopes[0].weight, 5);
        assert_eq!(model.envelopes[1].amount, Money::from_minor_units(-100));
    }

    #[test]
    fn reset_clears_selection_and_note_but_keeps_mode_and_user() {
        let mut model = two_envelopes();
        model.mode = AssignMode::Amounts;
        model.user = Some("alice".to_string());
        model.note = "weekly shop".to_string();
        model.toggle("groceries");
        model.reset_for_next_transaction();
        assert!(model.selected_ids().is_empty());
        assert!(model.note.is_empty());
        assert_eq!(model.mode, AssignMode::Amounts);
        assert_eq!(model.user.as_deref(), Some("alice"));
    }

    #[test]
    fn build_spec_even_uses_selected_ids() {
        let mut model = two_envelopes();
        model.toggle("gas");
        model.toggle("groceries");
        // Grid order wins over toggle order.
        assert_eq!(
            model.build_spec(),
            AssignSpec::Even(vec!["groceries".to_string(), "gas".to_string()])
        );
    }

    #[test]
    fn build_spec_weighted_uses_selected_weights() {
        let mut model = two_envelopes();
        model.mode = AssignMode::Weighted;
        model.toggle("groceries");
        model.envelopes[0].weight = 3;
        model.toggle("gas");
        model.envelopes[1].weight = 1;
        assert_eq!(
            model.build_spec(),
            AssignSpec::Weighted(vec![("groceries".to_string(), 3), ("gas".to_string(), 1)])
        );
    }

    #[test]
    fn build_spec_amounts_uses_selected_amounts() {
        let mut model = two_envelopes();
        model.mode = AssignMode::Amounts;
        model.toggle("groceries");
        model.envelopes[0].amount = Money::from_minor_units(-3000);
        assert_eq!(
            model.build_spec(),
            AssignSpec::Amounts(vec![(
                "groceries".to_string(),
                Money::from_minor_units(-3000)
            )])
        );
    }

    #[test]
    fn preview_even_splits_with_largest_remainder() {
        let mut model = two_envelopes();
        model.toggle("groceries");
        model.toggle("gas");
        let shares = model.preview(Money::from_minor_units(1000)).expect("valid");
        assert_eq!(
            shares,
            vec![
                ("groceries".to_string(), Money::from_minor_units(500)),
                ("gas".to_string(), Money::from_minor_units(500)),
            ]
        );
        // Uneven split: the larger share goes first.
        let shares = model.preview(Money::from_minor_units(1001)).expect("valid");
        assert_eq!(shares[0].1, Money::from_minor_units(501));
        assert_eq!(shares[1].1, Money::from_minor_units(500));
    }

    #[test]
    fn preview_amounts_mismatch_is_a_readable_error() {
        let mut model = two_envelopes();
        model.mode = AssignMode::Amounts;
        model.toggle("groceries");
        model.envelopes[0].amount = Money::from_minor_units(-100);
        let err = model
            .preview(Money::from_minor_units(-4210))
            .expect_err("mismatch");
        assert!(
            err.to_lowercase().contains("sum") || err.contains("amount"),
            "{err}"
        );
    }

    #[test]
    fn preview_weighted_zero_weights_is_a_readable_error() {
        let mut model = two_envelopes();
        model.mode = AssignMode::Weighted;
        model.toggle("groceries");
        model.envelopes[0].weight = 0;
        let err = model
            .preview(Money::from_minor_units(1000))
            .expect_err("zero weight");
        assert!(!err.is_empty());
    }

    #[test]
    fn preview_empty_selection_is_a_readable_error() {
        let model = two_envelopes();
        let err = model
            .preview(Money::from_minor_units(1000))
            .expect_err("empty");
        assert!(!err.is_empty());
    }

    #[test]
    fn entered_total_and_remaining_track_amounts_mode() {
        let mut model = two_envelopes();
        model.mode = AssignMode::Amounts;
        let amount = Money::from_minor_units(-4210);
        model.toggle("groceries");
        model.envelopes[0].amount = Money::from_minor_units(-3000);
        model.toggle("gas");
        model.envelopes[1].amount = Money::from_minor_units(-1210);
        assert_eq!(model.entered_total(), Some(Money::from_minor_units(-4210)));
        assert_eq!(model.remaining(amount), Some(Money::ZERO));
        // Over-assignment shows a negative remainder.
        model.envelopes[1].amount = Money::from_minor_units(-2000);
        assert_eq!(model.remaining(amount), Some(Money::from_minor_units(790)));
    }

    #[test]
    fn amounts_mode_handles_sub_dollar_without_leading_zero() {
        // Phase 6a-fix: a typed ".50" (Money::parse) reaches the model and
        // participates in totals/remainder/spec building like "0.50".
        let mut model = two_envelopes();
        model.mode = AssignMode::Amounts;
        model.toggle("groceries");
        model.envelopes[0].amount = Money::parse(".50").unwrap_or(Money::ZERO);
        model.toggle("gas");
        model.envelopes[1].amount = Money::parse("-0.50").unwrap_or(Money::ZERO);
        assert_eq!(
            model.envelopes[0].amount,
            Money::from_minor_units(50),
            "Money::parse('.50') must yield 50 minor units"
        );
        assert_eq!(model.entered_total(), Some(Money::ZERO));
        assert_eq!(model.remaining(Money::ZERO), Some(Money::ZERO));
        match model.build_spec() {
            AssignSpec::Amounts(entries) => {
                assert_eq!(entries.len(), 2);
                assert_eq!(entries[0].1, Money::from_minor_units(50));
            }
            other => panic!("expected Amounts spec, got {other:?}"),
        }
    }

    #[test]
    fn entered_total_overflow_returns_none() {
        let mut model = two_envelopes();
        model.mode = AssignMode::Amounts;
        model.toggle("groceries");
        model.envelopes[0].amount = Money::from_minor_units(i64::MAX);
        model.toggle("gas");
        model.envelopes[1].amount = Money::from_minor_units(1);
        assert_eq!(model.entered_total(), None);
        assert_eq!(model.remaining(Money::ZERO), None);
    }
}
