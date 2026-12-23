use crate::features::{piechart, welcome_msg};
use crate::wrap_app::Session;
use eframe::egui;

/// Home screen: welcome banner + budget pie chart, plus the account-level
/// "Rename account…" action (Phase 6c step 3).
#[derive(Default)]
pub struct Home {
    /// Is the rename window open?
    show_rename: bool,
    /// Raw text buffer of the rename window (prefilled on open).
    rename_text: String,
}

impl super::AccDisp for Home {
    fn disp_name(&self) -> String {
        "Home".to_string()
    }

    fn update(
        &mut self,
        ctx: &egui::Context,
        _frame: &mut eframe::Frame,
        acc: &mut Box<app::Account>,
        session: &mut Session,
    ) {
        egui::CentralPanel::default().show(ctx, |ui| {
            // Header row: the account rename action lives up here.
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.small_button("Rename account…").clicked() {
                        self.rename_text = acc.get_name().to_string();
                        self.show_rename = true;
                    }
                });
            });

            ui.columns(2, |columns| {
                columns[0].with_layout(egui::Layout::top_down(egui::Align::Center), |ui| {
                    ui.add_space(ui.available_height() / 3.0);
                    ui.add(welcome_msg::WelcomeMsg::new(
                        acc.get_name().to_string(),
                        acc.get_date().to_string(),
                    ));
                });

                let t = acc
                    .get_portfolio()
                    .view_vopes()
                    .values()
                    .map(|d| (d.name.as_str(), d.budget.as_f64()))
                    .collect::<Vec<(&str, f64)>>();

                // No budgets (or no envelopes) means the pie chart would be
                // meaningless; say so instead of dividing by zero.
                if piechart::wedge_angles(&t).is_some() {
                    columns[1].add(piechart::PieChart::new(&t));
                } else {
                    columns[1].label("No budget set");
                }
            });

            // Rename account window (kept open on error, closed on success).
            if self.show_rename {
                let mut open = true;
                let mut cancelled = false;
                let mut error: Option<String> = None;
                let mut renamed = false;
                egui::Window::new("Rename account")
                    .open(&mut open)
                    .collapsible(false)
                    .resizable(false)
                    .show(ui.ctx(), |ui| {
                        ui.text_edit_singleline(&mut self.rename_text);
                        if let Some(error) = &error {
                            ui.colored_label(egui::Color32::LIGHT_RED, error);
                        }
                        ui.horizontal(|ui| {
                            if ui.button("Rename").clicked() {
                                match acc.set_account_name(&self.rename_text) {
                                    Ok(()) => renamed = true,
                                    Err(e) => error = Some(e.to_string()),
                                }
                            }
                            if ui.button("Cancel").clicked() {
                                cancelled = true;
                            }
                        });
                    });
                if cancelled {
                    open = false;
                }
                if renamed {
                    session.bump_revision();
                    session.save_account(acc);
                    session
                        .status
                        .set_info(format!("Account renamed to “{}”", self.rename_text.trim()));
                    self.show_rename = false;
                } else if !open {
                    self.show_rename = false;
                }
            }
        });
    }
}
