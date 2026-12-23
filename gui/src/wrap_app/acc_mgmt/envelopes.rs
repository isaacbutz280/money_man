//! Envelopes screen (Phase 6c step 2): the envelope list, the selected
//! envelope's header and history. Rendering only — every decision comes
//! from the pure models in [`super::transfer_model`], [`super::adjust_model`],
//! [`super::envelope_form`], [`super::history_text`] and [`super::history_cache`].
//! The Transfer…/Adjust balance… dialogs arrive in step 3.

use crate::wrap_app::Session;
use app::money::Money;
use chrono::Utc;
use eframe::egui;

use super::adjust_model::{signed_text, AdjustMode, AdjustModel};
use super::envelope_form::EnvelopeForm;
use super::history_cache::HistoryCache;
use super::history_text::history_text;
use super::transfer_model::{validate_transfer, TransferModel};

/// Fixed history row height (points); `ScrollArea::show_rows` needs it.
const ROW_HEIGHT: f32 = 42.0;
/// Width of the date column in history rows.
const DATE_COL: f32 = 86.0;
/// Width of the amount / balance columns.
const MONEY_COL: f32 = 86.0;
/// Width of the actor column.
const ACTOR_COL: f32 = 90.0;

pub struct Envelopes {
    /// Selected envelope id. Persists across screen switches for the
    /// session's lifetime; falls back to the first envelope (or `None`)
    /// when the selection disappears.
    selected: Option<String>,
    /// Per-envelope history memoisation keyed by `(envelope, revision)`.
    cache: HistoryCache,

    // Dialog flags (egui::Window modal-style, one at a time in practice —
    // each open clears the others).
    show_add: bool,
    show_rename: bool,
    show_budget: bool,
    show_delete_confirm: bool,
    show_transfer: bool,
    show_adjust: bool,
    /// Raw fields of the New envelope / Rename / Edit budget windows.
    form: EnvelopeForm,
    /// Raw fields of the Transfer… window.
    transfer: TransferModel,
    /// User id attributed to the transfer, if any.
    transfer_user: Option<String>,
    /// Raw fields of the Adjust balance… window.
    adjust: AdjustModel,
    /// User id attributed to the adjustment, if any.
    adjust_user: Option<String>,
}

impl Default for Envelopes {
    fn default() -> Self {
        Self::new()
    }
}

impl Envelopes {
    fn new() -> Self {
        Self {
            selected: None,
            cache: HistoryCache::new(),
            show_add: false,
            show_rename: false,
            show_budget: false,
            show_delete_confirm: false,
            show_transfer: false,
            show_adjust: false,
            form: EnvelopeForm::default(),
            transfer: TransferModel::default(),
            transfer_user: None,
            adjust: AdjustModel::default(),
            adjust_user: None,
        }
    }

    /// Keep the selection if the envelope still exists; otherwise select
    /// the first envelope, or `None` when there are none.
    fn resolve_selection(&mut self, acc: &app::Account) {
        let envelopes = acc.get_portfolio().view_vopes();
        let still_there = self
            .selected
            .as_ref()
            .is_some_and(|id| envelopes.contains_key(id));
        if !still_there {
            self.selected = envelopes.keys().next().cloned();
            self.cache.invalidate();
        }
    }

    /// Close every dialog at once (only one window is open at a time).
    fn close_dialogs(&mut self) {
        self.show_add = false;
        self.show_rename = false;
        self.show_budget = false;
        self.show_delete_confirm = false;
        self.show_transfer = false;
        self.show_adjust = false;
    }

    /// `(id, name)` pairs of every envelope (the Ignore bucket is not part
    /// of `view_vopes`, so it is excluded automatically).
    fn envelope_pairs(acc: &app::Account) -> Vec<(String, String)> {
        acc.get_portfolio()
            .view_vopes()
            .iter()
            .map(|(id, env)| (id.clone(), env.name.clone()))
            .collect()
    }

    /// Remember the attributed user (by id) for the next launch.
    fn remember_user(&self, session: &mut Session, user: Option<&str>) {
        if let Some(id) = user {
            session.prefs.last_user = Some(id.to_string());
            session.remember_prefs();
        }
    }

    /// "(no user)" plus the account's users; writes the chosen id into
    /// `selected`. `id_source` keeps the two dialogs' combos distinct.
    fn user_combo(
        ui: &mut egui::Ui,
        acc: &app::Account,
        selected: &mut Option<String>,
        id_source: &str,
    ) {
        let selected_text = selected
            .as_ref()
            .and_then(|id| acc.get_users().get(id))
            .map(|user| {
                if user.display_name.is_empty() {
                    user.username.clone()
                } else {
                    user.display_name.clone()
                }
            })
            .unwrap_or_else(|| "(no user)".to_string());
        // `None` = no change, `Some(None)` = "(no user)", `Some(Some(id))` = user.
        let mut picked: Option<Option<String>> = None;
        let _ = egui::ComboBox::from_id_source(id_source)
            .selected_text(selected_text)
            .width(200.0)
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut picked, Some(None), "(no user)");
                for (id, user) in acc.get_users() {
                    let label = if user.display_name.is_empty() {
                        user.username.as_str()
                    } else {
                        user.display_name.as_str()
                    };
                    ui.selectable_value(&mut picked, Some(Some(id.clone())), label);
                }
            });
        if let Some(choice) = picked {
            *selected = choice;
        }
    }

    // ------------------------------------------------------------------
    // Left column: the envelope list
    // ------------------------------------------------------------------

    fn envelope_list(&mut self, ui: &mut egui::Ui, acc: &app::Account) {
        ui.heading("Envelopes");
        ui.separator();
        egui::ScrollArea::vertical()
            .id_source("envelope_list_scroll")
            .show(ui, |ui| {
                let envelopes = acc.get_portfolio().view_vopes();
                if envelopes.is_empty() {
                    ui.weak("No envelopes yet.");
                    return;
                }
                let mut click: Option<String> = None;
                for (id, env) in envelopes {
                    let is_selected = self.selected.as_deref() == Some(id.as_str());
                    if ui
                        .selectable_label(is_selected, &env.name)
                        .on_hover_text(format!("{} · budget {}", id, env.budget))
                        .clicked()
                    {
                        click = Some(id.clone());
                    }
                    // Budget + balance line; a negative balance is red.
                    ui.horizontal(|ui| {
                        ui.add_space(14.0);
                        ui.weak(format!("Budget {}", env.budget));
                        ui.colored_label(
                            if env.actual_amount.minor_units() < 0 {
                                egui::Color32::RED
                            } else {
                                ui.style().visuals.weak_text_color()
                            },
                            format!("Balance {}", signed_text(env.actual_amount)),
                        );
                    });
                }
                if let Some(id) = click {
                    self.selected = Some(id);
                    self.cache.invalidate();
                }
            });
    }

    // ------------------------------------------------------------------
    // Right column: header, actions, history
    // ------------------------------------------------------------------

    fn envelope_detail(
        &mut self,
        ui: &mut egui::Ui,
        acc: &mut Box<app::Account>,
        session: &mut Session,
    ) {
        let Some(selected_id) = self.selected.clone() else {
            ui.vertical_centered(|ui| {
                ui.add_space(40.0);
                ui.weak("No envelopes yet. Use “New envelope…” to add one.");
            });
            return;
        };
        // Snapshot what we need before calling mutating ops.
        let (env_name, budget, balance, can_delete) = {
            let envelopes = acc.get_portfolio().view_vopes();
            match envelopes.get(&selected_id) {
                Some(env) => (
                    env.name.clone(),
                    env.budget,
                    env.actual_amount,
                    env.transaction_ids.is_empty() && env.actual_amount.is_zero(),
                ),
                None => return, // resolve_selection runs every frame; unreachable
            }
        };

        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.heading(&env_name);
                ui.weak(format!(
                    "Budget {} | Balance {}",
                    budget,
                    signed_text(balance)
                ));
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("New envelope…").clicked() {
                    self.close_dialogs();
                    self.form = EnvelopeForm::default();
                    self.show_add = true;
                }
            });
        });
        ui.separator();

        // Action buttons.
        ui.horizontal(|ui| {
            if ui.button("Transfer…").clicked() {
                self.open_transfer(acc, session);
            }
            if ui.button("Adjust balance…").clicked() {
                self.open_adjust(acc, session);
            }
            if ui.button("Rename…").clicked() {
                self.close_dialogs();
                self.form = EnvelopeForm {
                    name: env_name.clone(),
                    budget_text: budget.to_string(),
                };
                self.show_rename = true;
            }
            if ui.button("Edit budget…").clicked() {
                self.close_dialogs();
                self.form = EnvelopeForm {
                    name: env_name.clone(),
                    budget_text: budget.to_string(),
                };
                self.show_budget = true;
            }
            let delete = ui.add_enabled(
                can_delete,
                egui::Button::new("Delete"),
            );
            if can_delete {
                if delete.clicked() {
                    self.show_delete_confirm = true;
                }
            } else {
                delete.on_hover_text("An envelope must have a zero balance and no transactions before it can be deleted");
            }
        });
        ui.separator();

        // History list (newest first).
        self.history_list(ui, acc, session);

        // Dialog windows (rendered last so they draw on top).
        self.add_window(ui, acc, session);
        self.rename_window(ui, acc, session);
        self.budget_window(ui, acc, session);
        self.delete_confirm_window(ui, acc, session);
        self.transfer_window(ui, acc, session);
        self.adjust_window(ui, acc, session);
    }

    /// Open the Transfer… dialog: `from` is pre-set to the selected
    /// envelope, the user defaults to the remembered one (if it still exists).
    fn open_transfer(&mut self, acc: &app::Account, session: &Session) {
        self.close_dialogs();
        self.transfer = TransferModel {
            from: self.selected.clone().unwrap_or_default(),
            to: String::new(),
            amount_text: String::new(),
            note: String::new(),
        };
        self.transfer_user = Self::remembered_user(acc, session);
        self.show_transfer = true;
    }

    /// Open the Adjust balance… dialog for the selected envelope.
    fn open_adjust(&mut self, acc: &app::Account, session: &Session) {
        self.close_dialogs();
        self.adjust = AdjustModel::default();
        self.adjust_user = Self::remembered_user(acc, session);
        self.show_adjust = true;
    }

    /// The remembered user id, but only if that user still exists.
    fn remembered_user(acc: &app::Account, session: &Session) -> Option<String> {
        session
            .prefs
            .last_user
            .clone()
            .filter(|id| acc.get_users().contains_key(id))
    }

    /// The virtualised history list for the selected envelope.
    fn history_list(
        &mut self,
        ui: &mut egui::Ui,
        acc: &mut Box<app::Account>,
        session: &mut Session,
    ) {
        let Some(selected_id) = self.selected.clone() else {
            return;
        };
        let revision = session.revision;
        let loaded = self
            .cache
            .get_or_refresh(&selected_id, revision, |envelope_id| {
                acc.envelope_history(envelope_id)
                    .map_err(|e| format!("History failed: {e}"))
            });
        let rows = match loaded {
            Ok(rows) => rows,
            Err(message) => {
                session.status.set_error(message);
                return;
            }
        };
        if rows.is_empty() {
            ui.weak("No transactions yet.");
            return;
        }

        // Column header row.
        ui.horizontal(|ui| {
            ui.add_sized(
                egui::vec2(DATE_COL, 0.0),
                egui::Label::new(egui::RichText::new("Date").strong()),
            );
            ui.label(egui::RichText::new("Description").strong());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.add_sized(
                    egui::vec2(ACTOR_COL, 0.0),
                    egui::Label::new(egui::RichText::new("Who").strong()),
                );
                ui.add_sized(
                    egui::vec2(MONEY_COL, 0.0),
                    egui::Label::new(egui::RichText::new("Balance after").strong()),
                );
                ui.add_sized(
                    egui::vec2(MONEY_COL, 0.0),
                    egui::Label::new(egui::RichText::new("Amount").strong()),
                );
            });
        });
        ui.separator();

        // Backend order is oldest-first; the list shows newest first, so
        // display index i maps to backend row `len - 1 - i`.
        let total = rows.len();
        egui::ScrollArea::vertical()
            .id_source("envelope_history_scroll")
            .show_rows(ui, ROW_HEIGHT, total, |ui, range| {
                for i in range {
                    let row = &rows[total - 1 - i];
                    let display = history_text(row);
                    ui.allocate_ui_with_layout(
                        egui::vec2(ui.available_width(), ROW_HEIGHT),
                        egui::Layout::left_to_right(egui::Align::Center),
                        |ui| {
                            ui.add_sized(
                                egui::vec2(DATE_COL, ROW_HEIGHT),
                                egui::Label::new(&display.date_text),
                            );
                            ui.vertical(|ui| {
                                ui.strong(&display.title);
                                if let Some(subtitle) = &display.subtitle {
                                    ui.weak(egui::RichText::new(subtitle).small());
                                }
                            });
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    ui.add_sized(
                                        egui::vec2(ACTOR_COL, ROW_HEIGHT),
                                        egui::Label::new(
                                            display.actor_text.as_deref().unwrap_or("—"),
                                        ),
                                    );
                                    ui.add_sized(
                                        egui::vec2(MONEY_COL, ROW_HEIGHT),
                                        egui::Label::new(&display.balance_text),
                                    );
                                    ui.add_sized(
                                        egui::vec2(MONEY_COL, ROW_HEIGHT),
                                        egui::Label::new(
                                            egui::RichText::new(&display.amount_text).color(
                                                if display.amount_negative {
                                                    egui::Color32::RED
                                                } else {
                                                    egui::Color32::from_rgb(46, 160, 67)
                                                },
                                            ),
                                        ),
                                    );
                                },
                            );
                        },
                    );
                }
            });
    }

    // ------------------------------------------------------------------
    // Dialog windows
    // ------------------------------------------------------------------

    fn add_window(
        &mut self,
        ui: &mut egui::Ui,
        acc: &mut Box<app::Account>,
        session: &mut Session,
    ) {
        if !self.show_add {
            return;
        }
        let mut open = true;
        let mut cancelled = false;
        let mut error: Option<String> = None;
        let mut created: Option<String> = None;
        egui::Window::new("New envelope")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .show(ui.ctx(), |ui| {
                ui.label("Name");
                ui.text_edit_singleline(&mut self.form.name);
                ui.label("Budget");
                ui.text_edit_singleline(&mut self.form.budget_text);
                if let Some(error) = &error {
                    ui.colored_label(egui::Color32::LIGHT_RED, error);
                }
                ui.horizontal(|ui| {
                    if ui.button("Create").clicked() {
                        match self.form.validate() {
                            Err(message) => error = Some(message),
                            Ok((name, budget)) => match acc.add_envelope(&name, budget) {
                                Err(e) => error = Some(e.to_string()),
                                Ok(id) => created = Some(id),
                            },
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
        if let Some(id) = created {
            self.selected = Some(id);
            self.cache.invalidate();
            session.bump_revision();
            session.save_account(acc);
            session
                .status
                .set_info(format!("Envelope “{}” added", self.form.name.trim()));
            self.show_add = false;
        } else if !open {
            self.show_add = false;
        }
    }

    fn rename_window(
        &mut self,
        ui: &mut egui::Ui,
        acc: &mut Box<app::Account>,
        session: &mut Session,
    ) {
        if !self.show_rename {
            return;
        }
        let mut open = true;
        let mut cancelled = false;
        let mut error: Option<String> = None;
        let mut renamed = false;
        egui::Window::new("Rename envelope")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .show(ui.ctx(), |ui| {
                ui.label("New name");
                ui.text_edit_singleline(&mut self.form.name);
                if let Some(error) = &error {
                    ui.colored_label(egui::Color32::LIGHT_RED, error);
                }
                ui.horizontal(|ui| {
                    if ui.button("Rename").clicked() {
                        let (name, _) = match self.form.validate() {
                            Ok(pair) => pair,
                            Err(message) => {
                                error = Some(message);
                                return;
                            }
                        };
                        if let Some(id) = &self.selected {
                            match acc.rename_envelope(id, &name) {
                                Ok(()) => renamed = true,
                                Err(e) => error = Some(e.to_string()),
                            }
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
                .set_info(format!("Envelope renamed to “{}”", self.form.name.trim()));
            self.show_rename = false;
        } else if !open {
            self.show_rename = false;
        }
    }

    fn budget_window(
        &mut self,
        ui: &mut egui::Ui,
        acc: &mut Box<app::Account>,
        session: &mut Session,
    ) {
        if !self.show_budget {
            return;
        }
        let mut open = true;
        let mut cancelled = false;
        let mut error: Option<String> = None;
        let mut updated = false;
        egui::Window::new("Edit budget")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .show(ui.ctx(), |ui| {
                ui.label("Budget");
                ui.text_edit_singleline(&mut self.form.budget_text);
                if let Some(error) = &error {
                    ui.colored_label(egui::Color32::LIGHT_RED, error);
                }
                ui.horizontal(|ui| {
                    if ui.button("Save budget").clicked() {
                        let (_, budget) = match self.form.validate() {
                            Ok(pair) => pair,
                            Err(message) => {
                                error = Some(message);
                                return;
                            }
                        };
                        if let Some(id) = &self.selected {
                            match acc.set_envelope_budget(id, budget) {
                                Ok(()) => updated = true,
                                Err(e) => error = Some(e.to_string()),
                            }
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
        if updated {
            session.bump_revision();
            session.save_account(acc);
            session.status.set_info("Budget updated");
            self.show_budget = false;
        } else if !open {
            self.show_budget = false;
        }
    }

    fn delete_confirm_window(
        &mut self,
        ui: &mut egui::Ui,
        acc: &mut Box<app::Account>,
        session: &mut Session,
    ) {
        if !self.show_delete_confirm {
            return;
        }
        let mut open = true;
        let mut cancelled = false;
        let mut deleted = false;
        let name = self
            .selected
            .as_ref()
            .and_then(|id| acc.get_portfolio().view_vopes().get(id))
            .map(|env| env.name.clone())
            .unwrap_or_default();
        egui::Window::new("Delete envelope")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .show(ui.ctx(), |ui| {
                ui.label(format!("Delete {name}? This also clears Undo history."));
                ui.horizontal(|ui| {
                    if ui.button("Delete").clicked() {
                        if let Some(id) = &self.selected {
                            match acc.remove_envelope(id) {
                                Ok(()) => deleted = true,
                                Err(e) => session.status.set_error(e.to_string()),
                            }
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
        if deleted {
            self.selected = None;
            self.cache.invalidate();
            session.bump_revision();
            session.save_account(acc);
            session
                .status
                .set_info(format!("Envelope “{name}” deleted"));
            self.show_delete_confirm = false;
        } else if !open {
            self.show_delete_confirm = false;
        }
    }

    fn transfer_window(
        &mut self,
        ui: &mut egui::Ui,
        acc: &mut Box<app::Account>,
        session: &mut Session,
    ) {
        if !self.show_transfer {
            return;
        }
        let mut open = true;
        let mut cancelled = false;
        let mut error: Option<String> = None;
        // (amount, from name, to name) once the transfer succeeded.
        let mut done: Option<(Money, String, String)> = None;
        let envelopes = Self::envelope_pairs(acc);
        let name_of = |id: &str| {
            envelopes
                .iter()
                .find(|(known, _)| known == id)
                .map(|(_, name)| name.clone())
                .unwrap_or_default()
        };

        egui::Window::new("Transfer")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .show(ui.ctx(), |ui| {
                ui.label("From");
                let mut picked_from: Option<String> = None;
                let _ = egui::ComboBox::from_id_source("transfer_from")
                    .selected_text(if self.transfer.from.is_empty() {
                        "(choose)".to_string()
                    } else {
                        name_of(&self.transfer.from)
                    })
                    .width(200.0)
                    .show_ui(ui, |ui| {
                        for (id, name) in &envelopes {
                            ui.selectable_value(&mut picked_from, Some(id.clone()), name);
                        }
                    });
                if let Some(id) = picked_from {
                    self.transfer.from = id;
                }

                ui.label("To");
                let mut picked_to: Option<String> = None;
                let _ = egui::ComboBox::from_id_source("transfer_to")
                    .selected_text(if self.transfer.to.is_empty() {
                        "(choose)".to_string()
                    } else {
                        name_of(&self.transfer.to)
                    })
                    .width(200.0)
                    .show_ui(ui, |ui| {
                        for (id, name) in &envelopes {
                            if id != &self.transfer.from {
                                ui.selectable_value(&mut picked_to, Some(id.clone()), name);
                            }
                        }
                    });
                if let Some(id) = picked_to {
                    self.transfer.to = id;
                }

                ui.label("Amount");
                ui.text_edit_singleline(&mut self.transfer.amount_text);
                ui.label("Note (optional)");
                ui.text_edit_singleline(&mut self.transfer.note);
                ui.label("Performed by");
                Self::user_combo(ui, acc, &mut self.transfer_user, "transfer_user");
                if let Some(error) = &error {
                    ui.colored_label(egui::Color32::LIGHT_RED, error);
                }
                ui.horizontal(|ui| {
                    if ui.button("Transfer").clicked() {
                        match validate_transfer(&self.transfer, &envelopes) {
                            Err(message) => error = Some(message),
                            Ok(request) => {
                                match acc.transfer_between_envelopes(
                                    &request.from,
                                    &request.to,
                                    request.amount,
                                    self.transfer_user.as_deref(),
                                    request.note,
                                    Utc::now(),
                                ) {
                                    Err(e) => error = Some(e.to_string()),
                                    Ok(_) => {
                                        done = Some((
                                            request.amount,
                                            name_of(&request.from),
                                            name_of(&request.to),
                                        ))
                                    }
                                }
                            }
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
        if let Some((amount, from_name, to_name)) = done {
            self.remember_user(session, self.transfer_user.as_deref());
            session.bump_revision();
            session.save_account(acc);
            session.status.set_info(format!(
                "Transferred {amount} from {from_name} to {to_name}"
            ));
            self.show_transfer = false;
        } else if !open {
            self.show_transfer = false;
        }
    }

    fn adjust_window(
        &mut self,
        ui: &mut egui::Ui,
        acc: &mut Box<app::Account>,
        session: &mut Session,
    ) {
        if !self.show_adjust {
            return;
        }
        let Some(selected_id) = self.selected.clone() else {
            return;
        };
        let mut open = true;
        let mut cancelled = false;
        let mut error: Option<String> = None;
        let mut done = false;
        let current_balance = acc
            .get_portfolio()
            .view_vopes()
            .get(&selected_id)
            .map(|env| env.actual_amount)
            .unwrap_or(Money::ZERO);

        egui::Window::new("Adjust balance")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .show(ui.ctx(), |ui| {
                ui.radio_value(&mut self.adjust.mode, AdjustMode::ByDelta, "Change by");
                ui.radio_value(
                    &mut self.adjust.mode,
                    AdjustMode::SetBalance,
                    "Set balance to",
                );
                ui.label("Amount");
                ui.text_edit_singleline(&mut self.adjust.amount_text);
                ui.label("Note (optional)");
                ui.text_edit_singleline(&mut self.adjust.note);
                ui.label("Performed by");
                Self::user_combo(ui, acc, &mut self.adjust_user, "adjust_user");
                // Live preview of what the correction will do.
                ui.add_space(6.0);
                ui.weak(self.adjust.describe(current_balance));
                ui.weak("Corrections appear in history and can be undone from the sidebar.");
                if let Some(error) = &error {
                    ui.colored_label(egui::Color32::LIGHT_RED, error);
                }
                ui.horizontal(|ui| {
                    if ui.button("Adjust").clicked() {
                        match self.adjust.build(current_balance) {
                            Err(message) => error = Some(message),
                            Ok(request) => {
                                match acc.adjust_envelope_balance(
                                    &selected_id,
                                    request.delta,
                                    self.adjust_user.as_deref(),
                                    request.note,
                                    Utc::now(),
                                ) {
                                    Err(e) => error = Some(e.to_string()),
                                    Ok(_) => done = true,
                                }
                            }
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
        if done {
            self.remember_user(session, self.adjust_user.as_deref());
            session.bump_revision();
            session.save_account(acc);
            session.status.set_info("Balance adjusted");
            self.show_adjust = false;
        } else if !open {
            self.show_adjust = false;
        }
    }
}

impl super::AccDisp for Envelopes {
    fn disp_name(&self) -> String {
        "Envelopes".to_string()
    }

    fn update(
        &mut self,
        ctx: &egui::Context,
        _frame: &mut eframe::Frame,
        acc: &mut Box<app::Account>,
        session: &mut Session,
    ) {
        self.resolve_selection(acc);
        egui::CentralPanel::default().show(ctx, |ui| {
            ui.horizontal_top(|ui| {
                // Left: the envelope list (fixed width, scrollable).
                egui::Frame::group(ui.style()).show(ui, |ui| {
                    ui.set_width(230.0);
                    self.envelope_list(ui, acc);
                });
                ui.separator();
                // Right: header, actions, history.
                ui.vertical(|ui| {
                    self.envelope_detail(ui, acc, session);
                });
            });
        });
    }
}
