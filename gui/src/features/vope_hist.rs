use app::transaction;
use eframe::egui;

/// A VopeHist is a table that shows all previous transactions in the Vope
///
/// DORMANT (briefing B5): only referenced from the commented-out Vope Mgr UI.
/// Kept for the Phase 4 GUI rework; `allow(dead_code)` keeps release builds
/// (`deny(warnings)`) clean.
#[allow(dead_code)]
pub struct VopeHist {
    account: Vec<transaction::Transaction>,
}

#[allow(dead_code)]
impl VopeHist {
    pub fn new(data: Vec<transaction::Transaction>) -> Self {
        Self { account: data }
    }
}

impl egui::Widget for VopeHist {
    fn ui(self, ui: &mut eframe::egui::Ui) -> eframe::egui::Response {
        egui::Grid::new("vope_view")
            .num_columns(3)
            .min_col_width(ui.available_width() / 4.0 - 10.0)
            .min_row_height(40.0)
            .striped(true)
            .show(ui, |ui| {
                // Header row
                ui.label("Date");
                ui.label("Description");
                ui.label("Transaction");
                ui.end_row();

                for v in self.account.iter() {
                    ui.label(v.date().to_string());
                    ui.label(v.description());
                    ui.label(v.amount().to_string());

                    ui.end_row();
                }
            })
            .response
    }
}
