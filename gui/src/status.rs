//! Status bar infrastructure (Phase 6a step 1).
//!
//! A single bottom-panel status bar every screen can write to: screens report
//! success with [`StatusBar::set_info`] and failures with
//! [`StatusBar::set_error`]; [`StatusBar::clear`] wipes it. All failures in
//! the GUI funnel through here instead of `println!`/`log` alone.

use eframe::egui;

/// Whether a status message is informational or an error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusKind {
    Info,
    Error,
}

/// A single status message: its kind and text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusMessage {
    pub kind: StatusKind,
    pub text: String,
}

/// The bottom status bar. Holds at most one message; the most recent write
/// wins. Pure state plus drawing — the state is unit-testable without a
/// rendering context.
#[derive(Debug, Default)]
pub struct StatusBar {
    message: Option<StatusMessage>,
}

impl StatusBar {
    pub fn new() -> Self {
        Self::default()
    }

    /// Record an informational message.
    pub fn set_info(&mut self, text: impl Into<String>) {
        self.message = Some(StatusMessage {
            kind: StatusKind::Info,
            text: text.into(),
        });
    }

    /// Record an error message.
    pub fn set_error(&mut self, text: impl Into<String>) {
        self.message = Some(StatusMessage {
            kind: StatusKind::Error,
            text: text.into(),
        });
    }

    /// Forget the current message.
    pub fn clear(&mut self) {
        self.message = None;
    }

    /// The current message, if any.
    pub fn message(&self) -> Option<&StatusMessage> {
        self.message.as_ref()
    }

    /// Draw the bar as its own bottom panel (used by the Welcome screen).
    pub fn draw(&self, ui: &mut egui::Ui) {
        egui::Panel::bottom("status_bar")
            .resizable(true)
            .show(ui, |ui| {
                self.draw_inline(ui);
            });
    }

    /// Draw just the message text (for screens that embed the bar inside a
    /// larger bottom panel, e.g. AccMgmt's save-retry row).
    pub fn draw_inline(&self, ui: &mut egui::Ui) {
        if let Some(m) = &self.message {
            let color = match m.kind {
                StatusKind::Info => egui::Color32::DARK_GREEN,
                StatusKind::Error => egui::Color32::RED,
            };
            ui.label(egui::RichText::new(&m.text).color(color));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn starts_empty() {
        let bar = StatusBar::new();
        assert!(bar.message().is_none());
    }

    #[test]
    fn set_info_and_set_error_record_messages() {
        let mut bar = StatusBar::new();
        bar.set_info("Imported 3 transactions");
        let m = bar.message().expect("info message");
        assert_eq!(m.kind, StatusKind::Info);
        assert_eq!(m.text, "Imported 3 transactions");

        bar.set_error("Could not save the account");
        let m = bar.message().expect("error message");
        assert_eq!(m.kind, StatusKind::Error);
        assert_eq!(m.text, "Could not save the account");
    }

    #[test]
    fn most_recent_write_wins() {
        let mut bar = StatusBar::new();
        bar.set_info("first");
        bar.set_info("second");
        assert_eq!(bar.message().expect("message").text, "second");
    }

    #[test]
    fn clear_wipes_message() {
        let mut bar = StatusBar::new();
        bar.set_error("boom");
        bar.clear();
        assert!(bar.message().is_none());
    }
}
