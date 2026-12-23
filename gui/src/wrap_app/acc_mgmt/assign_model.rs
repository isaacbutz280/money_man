//! Pure assignment model for the Assign screen (Phase 6a step 3, budget
//! share rework in Phase 8).
//!
//! This module holds the UI state of the assign grid — which envelopes are
//! selected, the current split mode, the entered exact amounts, the note and
//! the attributed user — and delegates every piece of money math to
//! [`app::assign::preview_shares`] / [`app::assign::preview_budget_shares`].
//! Nothing here touches account state or egui, so the whole model is
//! unit-testable in isolation.

use app::assign::{budget_percent_tenths, preview_budget_shares, preview_shares, AssignSpec};
use app::money::Money;

/// How the amount of the pending transaction is split.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AssignMode {
    /// Split evenly among the selected envelopes.
    #[default]
    Even,
    /// Split by each envelope's budget share (Phase 8; label "Split by
    /// budget share").
    BudgetShare,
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
    /// Monthly budget (minor units), kept in sync from the account; drives
    /// [`AssignMode::BudgetShare`].
    pub budget: Money,
    /// Exact amount used in [`AssignMode::Amounts`] (signed, minor units).
    pub amount: Money,
}

impl EnvelopeInput {
    fn new(id: String, name: String, budget: Money) -> Self {
        EnvelopeInput {
            id,
            name,
            selected: false,
            budget,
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
    /// Rebuild the grid from the account's envelope list (`(id, name,
    /// budget)` triples in account order). Rows whose envelope still exists
    /// keep their selection/amount (with the fresh display name and budget);
    /// rows whose envelope disappeared are dropped.
    pub fn sync_envelopes(&mut self, current: &[(String, String, Money)]) {
        let mut next = Vec::with_capacity(current.len());
        for (id, name, budget) in current {
            let row = match self.envelopes.iter().find(|e| &e.id == id) {
                Some(old) => EnvelopeInput {
                    id: id.clone(),
                    name: name.clone(),
                    selected: old.selected,
                    budget: *budget,
                    amount: old.amount,
                },
                None => EnvelopeInput::new(id.clone(), name.clone(), *budget),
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
            AssignMode::BudgetShare => {
                let mut ids: Vec<String> = selected.iter().map(|e| e.id.clone()).collect();
                ids.sort();
                AssignSpec::ByBudget(ids)
            }
            AssignMode::Amounts => AssignSpec::Amounts(
                selected
                    .iter()
                    .map(|e| (e.id.clone(), e.amount))
                    .collect::<Vec<_>>(),
            ),
        }
    }

    /// Preview the shares the current state would produce for `amount`.
    /// BudgetShare mode uses [`preview_budget_shares`] with the budgets
    /// [`Self::sync_envelopes`] collected; errors become readable messages
    /// for the status bar / preview area.
    pub fn preview(&self, amount: Money) -> Result<Vec<(String, Money)>, String> {
        match self.mode {
            AssignMode::BudgetShare => {
                let selected: Vec<(String, Money)> = self
                    .envelopes
                    .iter()
                    .filter(|e| e.selected)
                    .map(|e| (e.id.clone(), e.budget))
                    .collect();
                preview_budget_shares(&selected, amount).map_err(|e| e.to_string())
            }
            AssignMode::Even | AssignMode::Amounts => {
                preview_shares(&self.build_spec(), amount).map_err(|e| e.to_string())
            }
        }
    }

    /// Selected envelope `(id, name, budget)` triples, in grid order.
    pub fn selected_rows(&self) -> Vec<(String, String, Money)> {
        self.envelopes
            .iter()
            .filter(|e| e.selected)
            .map(|e| (e.id.clone(), e.name.clone(), e.budget))
            .collect()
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

/// Pure percent text for a budget-share preview (Phase 8): tenths of a
/// percent rendered with one decimal (500 -> "50.0%").
pub fn percent_text(tenths: u32) -> String {
    format!("{}.{}%", tenths / 10, tenths % 10)
}

/// Pure budget-share preview line (Phase 8): one segment per envelope —
/// `"Name 50.0% $50.00"`, with `" (no budget)"` appended for a zero budget —
/// joined by `" | "`. `shares` are the `(id, amount)` pairs from
/// [`preview_budget_shares`] (id order); `rows` are the selected envelope
/// `(id, name, budget)` triples.
pub fn budget_share_preview_line(
    shares: &[(String, Money)],
    rows: &[(String, String, Money)],
) -> String {
    let mut total = Money::ZERO;
    for (_, _, budget) in rows {
        if let Some(sum) = total.checked_add(budget) {
            total = sum;
        }
    }
    let segments: Vec<String> = shares
        .iter()
        .map(|(id, share)| {
            let (_, name, budget) = rows
                .iter()
                .find(|(rid, _, _)| rid == id)
                .map_or((id.as_str(), id.as_str(), &Money::ZERO), |(_, n, b)| {
                    (id.as_str(), n.as_str(), b)
                });
            let tenths = budget_percent_tenths(*budget, total).unwrap_or(0);
            if budget.is_zero() {
                format!("{name} {} {share} (no budget)", percent_text(tenths))
            } else {
                format!("{name} {} {share}", percent_text(tenths))
            }
        })
        .collect();
    segments.join(" | ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn two_envelopes() -> AssignModel {
        let mut model = AssignModel::default();
        model.sync_envelopes(&[
            (
                "groceries".to_string(),
                "Groceries".to_string(),
                Money::ZERO,
            ),
            ("gas".to_string(), "Gas".to_string(), Money::ZERO),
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
        assert_eq!(model.envelopes[0].budget, Money::ZERO);
        assert_eq!(model.envelopes[0].amount, Money::ZERO);
        assert!(!model.envelopes[0].selected);
    }

    #[test]
    fn sync_keeps_state_of_surviving_envelopes_and_refreshes_names() {
        let mut model = two_envelopes();
        model.toggle("gas");
        model.envelopes[1].amount = Money::from_minor_units(-250);
        // Rename "Gas", change its budget, and add a third envelope.
        model.sync_envelopes(&[
            (
                "groceries".to_string(),
                "Groceries".to_string(),
                Money::ZERO,
            ),
            (
                "gas".to_string(),
                "Fuel".to_string(),
                Money::from_minor_units(30000),
            ),
            (
                "fun".to_string(),
                "Fun".to_string(),
                Money::from_minor_units(5000),
            ),
        ]);
        assert_eq!(model.envelopes.len(), 3);
        assert!(!model.envelopes[0].selected);
        assert!(model.envelopes[1].selected, "selection survives sync");
        assert_eq!(
            model.envelopes[1].budget,
            Money::from_minor_units(30000),
            "budget is refreshed from the account"
        );
        assert_eq!(model.envelopes[1].amount, Money::from_minor_units(-250));
        assert_eq!(model.envelopes[1].name, "Fuel", "name is refreshed");
        assert!(!model.envelopes[2].selected, "new row starts unselected");
    }

    #[test]
    fn sync_drops_removed_envelopes() {
        let mut model = two_envelopes();
        model.toggle("groceries"); // survives the sync
        model.toggle("gas"); // disappears with its envelope
        model.sync_envelopes(&[(
            "groceries".to_string(),
            "Groceries".to_string(),
            Money::ZERO,
        )]);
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
    fn clear_selection_keeps_budgets_and_amounts() {
        let mut model = two_envelopes();
        model.mode = AssignMode::BudgetShare;
        model.toggle("groceries");
        model.envelopes[0].budget = Money::from_minor_units(50000);
        model.toggle("gas");
        model.envelopes[1].amount = Money::from_minor_units(-100);
        model.clear_selection();
        assert!(model.selected_ids().is_empty());
        assert_eq!(model.envelopes[0].budget, Money::from_minor_units(50000));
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
    fn build_spec_budget_share_uses_selected_ids_in_id_order() {
        let mut model = two_envelopes();
        model.mode = AssignMode::BudgetShare;
        model.toggle("gas");
        model.toggle("groceries");
        // Id order wins over grid/toggle order.
        assert_eq!(
            model.build_spec(),
            AssignSpec::ByBudget(vec!["gas".to_string(), "groceries".to_string()])
        );
    }

    #[test]
    fn preview_budget_share_matches_account_math() {
        let mut model = AssignModel::default();
        model.sync_envelopes(&[
            (
                "mortgate".to_string(),
                "Mortgate".to_string(),
                Money::from_minor_units(50000),
            ),
            (
                "gas".to_string(),
                "Gas".to_string(),
                Money::from_minor_units(30000),
            ),
            (
                "ring".to_string(),
                "Ring".to_string(),
                Money::from_minor_units(20000),
            ),
        ]);
        model.mode = AssignMode::BudgetShare;
        model.toggle("mortgate");
        model.toggle("gas");
        model.toggle("ring");
        let shares = model
            .preview(Money::from_minor_units(10000))
            .expect("valid");
        // Id order: gas 30%, mortgate 50%, ring 20%.
        assert_eq!(
            shares,
            vec![
                ("gas".to_string(), Money::from_minor_units(3000)),
                ("mortgate".to_string(), Money::from_minor_units(5000)),
                ("ring".to_string(), Money::from_minor_units(2000)),
            ]
        );
    }

    #[test]
    fn budget_share_preview_line_format() {
        let shares = vec![
            ("gas".to_string(), Money::from_minor_units(3000)),
            ("mortgate".to_string(), Money::from_minor_units(5000)),
            ("ring".to_string(), Money::from_minor_units(2000)),
        ];
        let rows = vec![
            (
                "gas".to_string(),
                "Gas".to_string(),
                Money::from_minor_units(30000),
            ),
            (
                "mortgate".to_string(),
                "Mortgate".to_string(),
                Money::from_minor_units(50000),
            ),
            (
                "ring".to_string(),
                "Ring".to_string(),
                Money::from_minor_units(20000),
            ),
        ];
        assert_eq!(
            budget_share_preview_line(&shares, &rows),
            "Gas 30.0% $30.00 | Mortgate 50.0% $50.00 | Ring 20.0% $20.00"
        );
        // A zero-budget envelope shows "0.0% $0.00 (no budget)".
        let shares2 = vec![
            ("broke".to_string(), Money::ZERO),
            ("rich".to_string(), Money::from_minor_units(1)),
        ];
        let rows2 = vec![
            ("broke".to_string(), "Broke".to_string(), Money::ZERO),
            (
                "rich".to_string(),
                "Rich".to_string(),
                Money::from_minor_units(50000),
            ),
        ];
        assert_eq!(
            budget_share_preview_line(&shares2, &rows2),
            "Broke 0.0% $0.00 (no budget) | Rich 100.0% $0.01"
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
    fn preview_budget_share_zero_budgets_is_a_readable_error() {
        let mut model = two_envelopes();
        model.mode = AssignMode::BudgetShare;
        model.toggle("groceries");
        let err = model
            .preview(Money::from_minor_units(1000))
            .expect_err("no budgets");
        assert!(
            err.contains("None of the selected envelopes has a budget"),
            "{err}"
        );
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
    fn percent_text_formats_tenths() {
        assert_eq!(percent_text(0), "0.0%");
        assert_eq!(percent_text(5), "0.5%");
        assert_eq!(percent_text(500), "50.0%");
        assert_eq!(percent_text(1000), "100.0%");
        assert_eq!(percent_text(333), "33.3%");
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
