//! Assignment screen (Phase 6a step 4, extended in Phase 6b, budget-share
//! rework in Phase 8).
//!
//! Imports one or more raw bank CSV exports into the account's pending queue,
//! then walks the queue one transaction at a time: select envelopes (even /
//! budget share / exact amounts), optionally attach a note and a user, and
//! commit through [`app::Account::assign_transaction_v2`]. All business logic
//! and money math live in `app`; this file is rendering and input handling
//! around the pure [`AssignModel`] and [`import_report`].

use std::collections::HashMap;

use chrono::Utc;
use eframe::egui;
use native_dialog::FileDialogBuilder;

use app::assign::AssignSpec;
use app::envelope::slugify_name;
use app::money::Money;

use super::assign_model::{budget_share_preview_line, AssignMode, AssignModel};
use super::import_report;
use crate::wrap_app::Session;

/// ComboBox sentinel for the "Add user…" entry (never a valid user index).
const ADD_USER: usize = usize::MAX;

pub struct Assign {
    /// Pure UI state: selection, mode, budgets, amounts, note, user.
    model: AssignModel,
    /// Index into the account's user list (sorted by id); `ADD_USER` when the
    /// "Add user…" entry is chosen.
    user_idx: usize,
    /// Whether `prefs.last_user` has already been applied to `user_idx`.
    user_initialized: bool,
    /// Whether the add-user form is open.
    show_add_user: bool,
    /// Add-user form buffers.
    new_username: String,
    new_display_name: String,
    /// Per-envelope text buffers for Amounts mode (kept outside the pure
    /// model so the model only ever stores parsed `Money`).
    amount_texts: HashMap<String, String>,
    /// Result of the last multi-file import (Phase 6b), rendered in the
    /// collapsible "Details" / "Rows skipped" sections.
    last_import: Option<app::import::MultiImportReport>,
}

impl Default for Assign {
    fn default() -> Self {
        Self::new()
    }
}

impl Assign {
    fn new() -> Self {
        Self {
            model: AssignModel::default(),
            user_idx: ADD_USER,
            user_initialized: false,
            show_add_user: false,
            new_username: String::new(),
            new_display_name: String::new(),
            amount_texts: HashMap::new(),
            last_import: None,
        }
    }

    /// Parse every selected Amounts-mode text buffer into the model.
    /// Returns readable errors (empty means the amounts are safe to assign).
    fn sync_amount_inputs(&mut self) -> Vec<String> {
        let mut errors = Vec::new();
        if self.model.mode != AssignMode::Amounts {
            return errors;
        }
        for row in self.model.envelopes.iter_mut() {
            if !row.selected {
                continue;
            }
            let text = self.amount_texts.get(&row.id).cloned().unwrap_or_default();
            match Money::parse(&text) {
                Ok(amount) => row.amount = amount,
                Err(e) => errors.push(format!("{}: {e}", row.name)),
            }
        }
        errors
    }

    /// Multi-select CSV import (Phase 6b, save-guard fix in Phase 6c):
    /// opens a multi-file picker and imports every selected file through
    /// [`app::Account::import_csv_files`] with default options (rows whose
    /// Status is "pending" are skipped). The account is saved through
    /// [`Session::save_account`] — which owns the dated-backup guard — and
    /// only when something was actually imported. If the save fails, the
    /// in-memory import is kept and the sidepanel shows "Retry save".
    fn import_csv(&mut self, acc: &mut Box<app::Account>, session: &mut Session) {
        let paths = match FileDialogBuilder::default()
            .add_filter("CSV file", &["csv"])
            .add_filter("All files", &["*"])
            .open_multiple_file()
            .show()
        {
            Ok(paths) if !paths.is_empty() => paths,
            Ok(_) => return, // user cancelled (empty selection)
            Err(e) => {
                session
                    .status
                    .set_error(format!("Could not open the file picker: {e}"));
                return;
            }
        };

        let report = acc.import_csv_files(&paths, &app::import::ImportOptions::default());
        for line in import_report::row_error_lines(&report.files) {
            log::warn!("CSV row skipped: {line}");
        }
        session
            .status
            .set_info(import_report::status_line(&report.totals));
        // Save only when something was imported; a failed save keeps the
        // in-memory import and arms the sidepanel's "Retry save" button.
        let should_save = import_report::needs_save(&report);
        self.last_import = Some(report);
        if should_save {
            session.bump_revision();
            session.save_account(acc);
        }
    }

    /// Collapsible "Details" table and "Rows skipped" list for the last
    /// import. Pure rendering of [`import_report`] output; failed files are
    /// drawn in red.
    fn import_details(ui: &mut egui::Ui, report: &app::import::MultiImportReport) {
        egui::CollapsingHeader::new("Details")
            .default_open(false)
            .show(ui, |ui| {
                egui::Grid::new("import_details_grid")
                    .striped(true)
                    .show(ui, |ui| {
                        ui.strong("File");
                        ui.strong("Format");
                        ui.strong("Result");
                        ui.end_row();
                        for row in import_report::detail_rows(&report.files) {
                            if row.failed {
                                ui.colored_label(egui::Color32::RED, &row.name);
                            } else {
                                ui.label(&row.name);
                            }
                            ui.label(&row.format);
                            if row.failed {
                                ui.colored_label(egui::Color32::RED, &row.message);
                            } else {
                                ui.label(&row.counts);
                            }
                            ui.end_row();
                        }
                    });
            });

        let skipped = import_report::row_error_lines(&report.files);
        if !skipped.is_empty() {
            egui::CollapsingHeader::new(format!("Rows skipped ({})", skipped.len()))
                .default_open(false)
                .show(ui, |ui| {
                    for line in &skipped {
                        ui.monospace(line);
                    }
                });
        }
    }

    fn update_top_panel(
        &mut self,
        ui: &mut egui::Ui,
        acc: &mut Box<app::Account>,
        session: &mut Session,
        pending_count: usize,
    ) {
        egui::Panel::top("assign")
            .resizable(true)
            .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.heading("Assign");
                ui.separator();
                if ui.button("Import CSV…").clicked() {
                    self.import_csv(acc, session);
                }
                ui.separator();
                ui.label(format!("{pending_count} pending"));
            });
            if let Some(report) = &self.last_import {
                Self::import_details(ui, report);
            }
        });
    }

    fn update_center_panel(
        &mut self,
        ui: &mut egui::Ui,
        acc: &mut Box<app::Account>,
        session: &mut Session,
        tx_on_deck: Option<&(String, String, Money)>,
        parse_errors: &[String],
    ) {
        egui::CentralPanel::default().show(ui, |ui| {
            let Some((date, desc, amount)) = tx_on_deck else {
                ui.vertical_centered(|ui| {
                    ui.add_space(40.0);
                    ui.label("No pending transactions.");
                    ui.label("Use “Import CSV…” to add transactions to the queue.");
                });
                return;
            };

            // ---- transaction card ----
            egui::Frame::group(ui.style()).show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.strong(date);
                    ui.separator();
                    ui.strong(desc);
                    ui.separator();
                    ui.strong(amount.to_string());
                });
            });

            // ---- note + user ----
            ui.horizontal(|ui| {
                ui.label("Note:");
                ui.text_edit_singleline(&mut self.model.note)
                    .on_hover_text("Optional note stored with the assignment");
            });
            ui.horizontal(|ui| {
                ui.label("User:");
                self.user_combo(ui, acc);
            });
            if self.show_add_user {
                self.add_user_form(ui, acc, session);
            }

            ui.separator();

            // ---- mode radios ----
            ui.horizontal(|ui| {
                ui.radio_value(&mut self.model.mode, AssignMode::Even, "Even");
                ui.radio_value(
                    &mut self.model.mode,
                    AssignMode::BudgetShare,
                    "Split by budget share",
                );
                ui.radio_value(&mut self.model.mode, AssignMode::Amounts, "Amounts");
            });

            // ---- envelope grid ----
            // The clicked id is collected and toggled after the loop so the
            // grid borrow and `AssignModel::toggle` never overlap.
            let mut toggled: Option<String> = None;
            ui.horizontal_wrapped(|ui| {
                for row in self.model.envelopes.iter_mut() {
                    let fill = if row.selected {
                        egui::Color32::DARK_GREEN
                    } else {
                        egui::Color32::LIGHT_GRAY
                    };
                    if ui
                        .add(
                            egui::Button::new(row.name.clone())
                                .fill(fill)
                                .min_size(egui::Vec2::new(130.0, 28.0)),
                        )
                        .clicked()
                    {
                        toggled = Some(row.id.clone());
                    }
                    // Per-row inputs for the selected row.
                    if row.selected {
                        match self.model.mode {
                            AssignMode::Amounts => {
                                let text = self.amount_texts.entry(row.id.clone()).or_default();
                                ui.text_edit_singleline(text);
                            }
                            AssignMode::Even | AssignMode::BudgetShare => {}
                        }
                    }
                }
            });
            if let Some(id) = toggled {
                self.model.toggle(&id);
            }

            ui.separator();

            // ---- live preview / remaining ----
            for error in parse_errors {
                ui.colored_label(egui::Color32::LIGHT_RED, error);
            }
            match self.model.preview(*amount) {
                Ok(shares) => {
                    let line = if self.model.mode == AssignMode::BudgetShare {
                        // Pure formatting: "Name 50.0% $50.00 | …" with
                        // "(no budget)" markers for zero-budget envelopes.
                        budget_share_preview_line(&shares, &self.model.selected_rows())
                    } else {
                        let parts: Vec<String> = shares
                            .iter()
                            .map(|(id, share)| {
                                let name = self
                                    .model
                                    .envelopes
                                    .iter()
                                    .find(|e| &e.id == id)
                                    .map_or(id.as_str(), |e| e.name.as_str());
                                format!("{name} {share}")
                            })
                            .collect();
                        parts.join("   +   ")
                    };
                    ui.label(format!("Preview: {line}"));
                }
                Err(e) => {
                    // NoBudget and friends stay red; **Assign** is disabled
                    // because `assign_enabled` re-runs the same preview.
                    ui.colored_label(egui::Color32::LIGHT_RED, &e);
                }
            }
            if self.model.mode == AssignMode::Amounts {
                if let Some(remaining) = self.model.remaining(*amount) {
                    ui.label(format!("Remaining: {remaining}"));
                }
            }
        });
    }

    fn update_bottom_panel(
        &mut self,
        ui: &mut egui::Ui,
        acc: &mut Box<app::Account>,
        session: &mut Session,
        tx_on_deck: Option<&(String, String, Money)>,
        parse_errors: &[String],
    ) {
        egui::Panel::bottom("disp")
            .resizable(true)
            .show(ui, |ui| {
            let Some((_, _, amount)) = tx_on_deck else {
                ui.label("Nothing to assign.");
                return;
            };
            let Some(tx_id) = acc.pending_ids().first().cloned() else {
                ui.label("Nothing to assign.");
                return;
            };

            ui.horizontal(|ui| {
                // (user id, username) of the selected user, if any.
                let user_attr: Option<(String, String)> = if self.user_idx == ADD_USER {
                    None
                } else {
                    acc.get_users()
                        .iter()
                        .nth(self.user_idx)
                        .map(|(id, u)| (id.clone(), u.username.clone()))
                };
                self.model.user = user_attr.as_ref().map(|(_, username)| username.clone());
                let note = {
                    let trimmed = self.model.note.trim();
                    if trimmed.is_empty() {
                        None
                    } else {
                        Some(self.model.note.clone())
                    }
                };
                let user_param = || user_attr.as_ref().map(|(_, username)| username.as_str());

                let assign_enabled = parse_errors.is_empty() && self.model.preview(*amount).is_ok();
                if ui
                    .add_enabled(assign_enabled, egui::Button::new("Assign"))
                    .on_hover_text(if assign_enabled {
                        "Assign the transaction to the selected envelopes"
                    } else {
                        "Select at least one envelope and fix invalid amounts"
                    })
                    .clicked()
                {
                    let spec = self.model.build_spec();
                    match acc.assign_transaction_v2(
                        &tx_id,
                        spec,
                        user_param(),
                        note.clone(),
                        Utc::now(),
                    ) {
                        Ok(_) => {
                            session.status.set_info(format!(
                                "Assigned {amount}; {} pending left",
                                acc.pending_ids().len()
                            ));
                            session.bump_revision();
                            self.remember_user(
                                session,
                                user_attr.as_ref().map(|(id, _)| id.as_str()),
                            );
                            self.model.reset_for_next_transaction();
                            session.save_account(acc);
                        }
                        Err(e) => session.status.set_error(format!("Assign failed: {e}")),
                    }
                }

                ui.separator();

                if ui.button("Ignore").clicked() {
                    match acc.assign_transaction_v2(
                        &tx_id,
                        AssignSpec::Ignore,
                        user_param(),
                        note.clone(),
                        Utc::now(),
                    ) {
                        Ok(_) => {
                            session.status.set_info(format!(
                                "Ignored {amount}; {} pending left",
                                acc.pending_ids().len()
                            ));
                            session.bump_revision();
                            self.remember_user(
                                session,
                                user_attr.as_ref().map(|(id, _)| id.as_str()),
                            );
                            self.model.reset_for_next_transaction();
                            session.save_account(acc);
                        }
                        Err(e) => session.status.set_error(format!("Ignore failed: {e}")),
                    }
                }

                ui.separator();

                let has_selection = !self.model.selected_ids().is_empty();
                if ui
                    .add_enabled(has_selection, egui::Button::new("Clear selection"))
                    .on_hover_text(if has_selection {
                        "Deselect all envelopes (amounts are kept)"
                    } else {
                        "Nothing is selected"
                    })
                    .clicked()
                {
                    self.model.clear_selection();
                }
            });
        });
    }

    /// Remember the attributed user (by id) for the next launch.
    fn remember_user(&mut self, session: &mut Session, user_id: Option<&str>) {
        if let Some(id) = user_id {
            session.prefs.last_user = Some(id.to_string());
            session.remember_prefs();
        }
    }

    fn user_combo(&mut self, ui: &mut egui::Ui, acc: &app::Account) {
        let users = acc.get_users();
        let selected_text = if self.user_idx == ADD_USER {
            if self.show_add_user {
                "Add user…".to_string()
            } else {
                "(no user)".to_string()
            }
        } else {
            users
                .values()
                .nth(self.user_idx)
                .map(|u| {
                    if u.display_name.is_empty() {
                        u.username.clone()
                    } else {
                        u.display_name.clone()
                    }
                })
                .unwrap_or_else(|| "Add user…".to_string())
        };

        let mut new_idx: Option<usize> = None;
        let _ = egui::ComboBox::from_id_salt("assign_user")
            .selected_text(selected_text)
            .width(180.0)
            .show_ui(ui, |ui| {
                for (i, user) in users.values().enumerate() {
                    let label = if user.display_name.is_empty() {
                        user.username.as_str()
                    } else {
                        user.display_name.as_str()
                    };
                    ui.selectable_value(&mut new_idx, Some(i), label);
                }
                if !users.is_empty() {
                    ui.separator();
                }
                ui.selectable_value(&mut new_idx, Some(ADD_USER), "Add user…");
            });
        if let Some(idx) = new_idx {
            self.user_idx = idx;
            self.show_add_user = idx == ADD_USER;
        }
    }

    fn add_user_form(
        &mut self,
        ui: &mut egui::Ui,
        acc: &mut Box<app::Account>,
        session: &mut Session,
    ) {
        ui.group(|ui| {
            ui.horizontal(|ui| {
                ui.label("Username:");
                ui.text_edit_singleline(&mut self.new_username);
            });
            ui.horizontal(|ui| {
                ui.label("Display name:");
                ui.text_edit_singleline(&mut self.new_display_name);
            });
            ui.horizontal(|ui| {
                let can_add = !self.new_username.trim().is_empty();
                if ui
                    .add_enabled(can_add, egui::Button::new("Add user"))
                    .on_hover_text(if can_add {
                        "Add this user to the account"
                    } else {
                        "Enter a username first"
                    })
                    .clicked()
                {
                    let username = self.new_username.trim().to_string();
                    let id = slugify_name(&username);
                    let display = self.new_display_name.trim();
                    let display_name = if display.is_empty() {
                        username.clone()
                    } else {
                        display.to_string()
                    };
                    match acc.add_user(&id, &username, &display_name) {
                        Ok(()) => {
                            // Select the freshly added user (ids are sorted).
                            if let Some(pos) = acc.get_users().keys().position(|k| *k == id) {
                                self.user_idx = pos;
                            }
                            self.show_add_user = false;
                            self.new_username.clear();
                            self.new_display_name.clear();
                            session.status.set_info(format!("Added user {username}"));
                            session.bump_revision();
                        }
                        Err(e) => {
                            session.status.set_error(format!("Could not add user: {e}"));
                        }
                    }
                }
            });
        });
    }
}

impl super::AccDisp for Assign {
    fn disp_name(&self) -> String {
        "Assign".to_string()
    }

    fn update(
        &mut self,
        ui: &mut egui::Ui,
        acc: &mut Box<app::Account>,
        session: &mut Session,
    ) {
        // ---- one-time: apply the remembered user, if it still exists ----
        if !self.user_initialized {
            self.user_initialized = true;
            if let Some(last) = session.prefs.last_user.clone() {
                if let Some(pos) = acc.get_users().keys().position(|k| *k == last) {
                    self.user_idx = pos;
                }
            }
        }

        // ---- sync the envelope grid with the account ----
        // Budgets come along so BudgetShare mode can preview live.
        let current: Vec<(String, String, Money)> = acc
            .get_portfolio()
            .view_vopes()
            .iter()
            .map(|(id, env)| (id.clone(), env.name.clone(), env.budget))
            .collect();
        self.model.sync_envelopes(&current);
        for row in &self.model.envelopes {
            self.amount_texts.entry(row.id.clone()).or_default();
        }

        // ---- Amounts-mode text buffers -> model (once per frame) ----
        let parse_errors = self.sync_amount_inputs();

        // ---- resolve the transaction on deck (cloned to end the borrow) ----
        let pending_count = acc.pending_ids().len();
        let tx_on_deck = acc
            .pending_ids()
            .first()
            .and_then(|id| acc.get_transaction(id))
            .map(|tx| {
                (
                    tx.date().to_string(),
                    tx.description().to_string(),
                    tx.amount(),
                )
            });

        // egui 0.38: the CentralPanel consumes whatever space is left,
        // so any panel added after it gets none. Bottom panel first,
        // central panel last (see the `egui::Panel` module docs).
        self.update_top_panel(ui, acc, session, pending_count);
        self.update_bottom_panel(ui, acc, session, tx_on_deck.as_ref(), &parse_errors);
        self.update_center_panel(ui, acc, session, tx_on_deck.as_ref(), &parse_errors);
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    fn assign_with_two_envelopes() -> Assign {
        let mut assign = Assign::new();
        assign.model.sync_envelopes(&[
            ("e1".to_string(), "Food".to_string(), Money::ZERO),
            ("e2".to_string(), "Fun".to_string(), Money::ZERO),
        ]);
        assign
    }

    #[test]
    fn sync_amount_inputs_ignores_non_amounts_modes() {
        let mut assign = assign_with_two_envelopes();
        assign.model.envelopes[0].selected = true;
        assign
            .amount_texts
            .insert("e1".to_string(), "5.00".to_string());
        assert!(assign.sync_amount_inputs().is_empty());
        assert_eq!(assign.model.envelopes[0].amount, Money::ZERO);
    }

    #[test]
    fn sync_amount_inputs_parses_selected_rows() {
        let mut assign = assign_with_two_envelopes();
        assign.model.mode = AssignMode::Amounts;
        assign.model.envelopes[0].selected = true;
        assign.model.envelopes[1].selected = true;
        assign
            .amount_texts
            .insert("e1".to_string(), "10.50".to_string());
        assign
            .amount_texts
            .insert("e2".to_string(), "-2.25".to_string());
        assert!(assign.sync_amount_inputs().is_empty());
        assert_eq!(
            assign.model.envelopes[0].amount,
            Money::parse("10.50").unwrap()
        );
        assert_eq!(
            assign.model.envelopes[1].amount,
            Money::parse("-2.25").unwrap()
        );
    }

    #[test]
    fn sync_amount_inputs_reports_bad_and_skips_unselected() {
        let mut assign = assign_with_two_envelopes();
        assign.model.mode = AssignMode::Amounts;
        assign.model.envelopes[0].selected = true;
        // e2 stays unselected: its (invalid) buffer must not be parsed.
        assign
            .amount_texts
            .insert("e1".to_string(), "10.00".to_string());
        assign
            .amount_texts
            .insert("e2".to_string(), "abc".to_string());
        assert!(assign.sync_amount_inputs().is_empty());

        assign.model.envelopes[1].selected = true;
        let errors = assign.sync_amount_inputs();
        assert_eq!(errors.len(), 1);
        assert!(errors[0].starts_with("Fun:"));
        // The invalid row keeps its previous (zero) amount.
        assert_eq!(assign.model.envelopes[1].amount, Money::ZERO);
    }

    #[test]
    fn remember_user_stores_id_in_prefs() {
        let mut assign = Assign::new();
        let mut session = crate::wrap_app::Session::new();
        // Phase 8 step 4b: redirect the prefs write into a temp dir so the
        // test never touches the real home/config directory, even when run
        // without XDG overrides.
        let dir = std::env::temp_dir().join(format!(
            "money_man_assign_prefs_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        session.prefs_path = Some(dir.join("prefs.json"));

        assign.remember_user(&mut session, Some("alice"));
        assert_eq!(session.prefs.last_user.as_deref(), Some("alice"));
        // The prefs file really landed in the temp dir.
        let prefs_file = session.prefs_path.clone().expect("prefs path");
        assert!(prefs_file.is_file(), "prefs written to temp dir");
        let _ = std::fs::remove_dir_all(&dir);

        // A None (no user selected) leaves the remembered user untouched.
        assign.remember_user(&mut session, None);
        assert_eq!(session.prefs.last_user.as_deref(), Some("alice"));
    }

    #[test]
    fn default_assign_starts_without_user_or_selection() {
        let assign = Assign::default();
        assert_eq!(assign.user_idx, ADD_USER);
        assert!(!assign.show_add_user);
        assert!(assign.model.envelopes.is_empty());
        assert!(assign.model.selected_ids().is_empty());
    }
}
