//! Pure rendering of [`app::history::HistoryRow`]s into display strings
//! (Phase 6c step 1). [`history_text`] is deterministic and unit tested;
//! the Envelopes screen only draws what it returns. No egui state, no money
//! arithmetic beyond [`Money`]'s own formatting.

use app::history::{HistoryKind, HistoryRow};
use app::money::Money;

use super::adjust_model::{abs_text, signed_text};

/// Everything the history list needs to draw one row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryDisplay {
    /// `"2024-02-01"` (the record date).
    pub date_text: String,
    /// Bank: the description. Transfer: `"Transfer to <counterparty>"` /
    /// `"Transfer from <counterparty>"` by amount sign. Adjustment:
    /// `"Balance adjustment"`.
    pub title: String,
    /// Note and/or split detail joined with `" | "`; `None` when neither.
    pub subtitle: Option<String>,
    /// Signed amount, sign before the dollar sign (`"-$42.10"` / `"$21.05"`).
    pub amount_text: String,
    /// True when the amount is negative (draw it red).
    pub amount_negative: bool,
    /// Running balance after this row, same formatting as `amount_text`.
    pub balance_text: String,
    /// Actor display name, or `None` when unattributed.
    pub actor_text: Option<String>,
}

/// Format one history row for display.
pub fn history_text(row: &HistoryRow) -> HistoryDisplay {
    let title = match row.kind {
        HistoryKind::Bank => row.description.clone(),
        HistoryKind::Transfer => match &row.counterparty {
            // Inflow (positive): money arrived FROM the counterparty.
            Some(name) if row.amount.minor_units() > 0 => format!("Transfer from {name}"),
            // Outflow (negative): money left TO the counterparty. When the
            // counterparty is gone (deleted envelope), fall back to the
            // stored description.
            Some(name) => format!("Transfer to {name}"),
            None => row.description.clone(),
        },
        HistoryKind::Adjustment => "Balance adjustment".to_string(),
    };

    let mut parts: Vec<String> = Vec::new();
    if let Some(note) = &row.note {
        let trimmed = note.trim();
        if !trimmed.is_empty() {
            parts.push(trimmed.to_string());
        }
    }
    if row.split_count > 1 {
        if let Some(total) = &row.total_amount {
            parts.push(format!(
                "{} of {}, split {} ways",
                abs_text(row.amount),
                abs_text(*total),
                row.split_count
            ));
        }
    }
    let subtitle = if parts.is_empty() {
        None
    } else {
        Some(parts.join(" | "))
    };

    HistoryDisplay {
        date_text: row.date.to_string(),
        title,
        subtitle,
        amount_text: signed_text(row.amount),
        amount_negative: row.amount.minor_units() < 0,
        balance_text: signed_text(row.balance_after),
        actor_text: row.actor.clone(),
    }
}

/// Convenience for tests and the Envelopes screen: the split subtitle text
/// on its own (`"$21.05 of $42.10, split 2 ways"`).
pub fn split_subtitle(amount: Money, total: Money, split_count: usize) -> String {
    format!(
        "{} of {}, split {} ways",
        abs_text(amount),
        abs_text(total),
        split_count
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use app::money::Money as M;

    fn money(cents: i64) -> Money {
        M::from_minor_units(cents)
    }

    fn row(kind: HistoryKind, amount: i64) -> HistoryRow {
        HistoryRow {
            transaction_id: "tx".to_string(),
            kind,
            date: chrono::NaiveDate::from_ymd_opt(2024, 2, 1).expect("valid date"),
            description: "Store run".to_string(),
            amount: money(amount),
            balance_after: money(amount),
            note: None,
            actor: None,
            at: None,
            split_count: 1,
            total_amount: None,
            counterparty: None,
        }
    }

    #[test]
    fn bank_row_uses_description_and_signed_amounts() {
        let d = history_text(&row(HistoryKind::Bank, -4210));
        assert_eq!(d.date_text, "2024-02-01");
        assert_eq!(d.title, "Store run");
        assert_eq!(d.amount_text, "-$42.10");
        assert!(d.amount_negative);
        assert_eq!(d.balance_text, "-$42.10");
        assert_eq!(d.subtitle, None);
        assert_eq!(d.actor_text, None);
    }

    #[test]
    fn positive_bank_row_is_green_and_unsigned() {
        let d = history_text(&row(HistoryKind::Bank, 2105));
        assert_eq!(d.amount_text, "$21.05");
        assert!(!d.amount_negative);
    }

    #[test]
    fn transfer_titles_follow_the_amount_sign() {
        let mut r = row(HistoryKind::Transfer, -500);
        r.counterparty = Some("Gas".to_string());
        let d = history_text(&r);
        assert_eq!(d.title, "Transfer to Gas");
        assert!(d.amount_negative);

        r.amount = money(500);
        let d = history_text(&r);
        assert_eq!(d.title, "Transfer from Gas");
        assert!(!d.amount_negative);
    }

    #[test]
    fn transfer_without_counterparty_falls_back_to_description() {
        let r = row(HistoryKind::Transfer, -500);
        assert_eq!(history_text(&r).title, "Store run");
    }

    #[test]
    fn adjustment_row_is_labelled() {
        let d = history_text(&row(HistoryKind::Adjustment, 2500));
        assert_eq!(d.title, "Balance adjustment");
        assert_eq!(d.amount_text, "$25.00");
    }

    #[test]
    fn split_subtitle_uses_magnitude_only() {
        let mut r = row(HistoryKind::Bank, -2105);
        r.split_count = 2;
        r.total_amount = Some(money(4210));
        let d = history_text(&r);
        assert_eq!(d.subtitle.as_deref(), Some("$21.05 of $42.10, split 2 ways"));
    }

    #[test]
    fn note_and_split_join_with_pipe() {
        let mut r = row(HistoryKind::Bank, -2105);
        r.note = Some("  team lunch  ".to_string());
        r.split_count = 3;
        r.total_amount = Some(money(6315));
        let d = history_text(&r);
        assert_eq!(
            d.subtitle.as_deref(),
            Some("team lunch | $21.05 of $63.15, split 3 ways")
        );
    }

    #[test]
    fn blank_note_is_ignored() {
        let mut r = row(HistoryKind::Bank, -100);
        r.note = Some("   ".to_string());
        assert_eq!(history_text(&r).subtitle, None);
    }

    #[test]
    fn split_info_needs_both_count_and_total() {
        // count > 1 but no total (defensive): no subtitle
        let mut r = row(HistoryKind::Bank, -100);
        r.split_count = 2;
        assert_eq!(history_text(&r).subtitle, None);
        // total but count 1 (defensive): no subtitle
        let mut r = row(HistoryKind::Bank, -100);
        r.total_amount = Some(money(200));
        assert_eq!(history_text(&r).subtitle, None);
    }

    #[test]
    fn actor_text_is_passed_through() {
        let mut r = row(HistoryKind::Bank, -100);
        r.actor = Some("Alice A".to_string());
        assert_eq!(history_text(&r).actor_text.as_deref(), Some("Alice A"));
    }

    #[test]
    fn split_helper_formats_the_example_from_the_spec() {
        assert_eq!(
            split_subtitle(money(-2105), money(4210), 2),
            "$21.05 of $42.10, split 2 ways"
        );
    }
}