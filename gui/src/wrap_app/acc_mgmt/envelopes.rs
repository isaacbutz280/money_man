//! Envelopes screen (Phase 6c step 2): the envelope list, the selected
//! envelope's header and history. Rendering only — every decision comes
//! from the pure models in [`super::transfer_model`], [`super::adjust_model`],
//! [`super::envelope_form`], [`super::history_text`] and [`super::history_cache`].
//! The Transfer…/Adjust balance… dialogs arrive in step 3.

use crate::wrap_app::Session;
use eframe::egui;

use super::adjust_model::{signed_text, AdjustModel};
use super::envelope_form::EnvelopeForm;
use super::history_cache::HistoryCache;
use super::history_text::history_text;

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
    /// Raw fields of the New envelope / Rename / Edit budget windows.
    form: EnvelopeForm,
    /// Raw fields of the Adjust balance window (wired up in step 3).
    #[allow(dead_code)]
    adjust: AdjustModel,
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
            form: EnvelopeForm::default(),
            adjust: AdjustModel::default(),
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

    fn envelope_detail(&mut self, ui: &mut egui::Ui, acc: &mut Box<app::Account>, session: &mut Session) {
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

        // Action buttons (Transfer…/Adjust balance… are wired in step 3).
        ui.horizontal(|ui| {
            ui.add_enabled(false, egui::Button::new("Transfer…"))
                .on_hover_text("Dialog arrives in Phase 6c step 3");
            ui.add_enabled(false, egui::Button::new("Adjust balance…"))
                .on_hover_text("Dialog arrives in Phase 6c step 3");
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
    }

    /// The virtualised history list for the selected envelope.
    fn history_list(&mut self, ui: &mut egui::Ui, acc: &mut Box<app::Account>, session: &mut Session) {
        let Some(selected_id) = self.selected.clone() else {
            return;
        };
        let revision = session.revision;
        let loaded = self.cache.get_or_refresh(&selected_id, revision, |envelope_id| {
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
            ui.add_sized(egui::vec2(DATE_COL, 0.0), egui::Label::new(egui::RichText::new("Date").strong()));
            ui.label(egui::RichText::new("Description").strong());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.add_sized(egui::vec2(ACTOR_COL, 0.0), egui::Label::new(egui::RichText::new("Who").strong()));
                ui.add_sized(egui::vec2(MONEY_COL, 0.0), egui::Label::new(egui::RichText::new("Balance after").strong()));
                ui.add_sized(egui::vec2(MONEY_COL, 0.0), egui::Label::new(egui::RichText::new("Amount").strong()));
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
                            ui.add_sized(egui::vec2(DATE_COL, ROW_HEIGHT), egui::Label::new(&display.date_text));
                            ui.vertical(|ui| {
                                ui.strong(&display.title);
                                if let Some(subtitle) = &display.subtitle {
                                    ui.weak(egui::RichText::new(subtitle).small());
                                }
                            });
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                ui.add_sized(egui::vec2(ACTOR_COL, ROW_HEIGHT), egui::Label::new(
                                    display.actor_text.as_deref().unwrap_or("—"),
                                ));
                                ui.add_sized(egui::vec2(MONEY_COL, ROW_HEIGHT), egui::Label::new(&display.balance_text));
                                ui.add_sized(egui::vec2(MONEY_COL, ROW_HEIGHT), egui::Label::new(
                                    egui::RichText::new(&display.amount_text).color(if display.amount_negative {
                                        egui::Color32::RED
                                    } else {
                                        egui::Color32::from_rgb(46, 160, 67)
                                    }),
                                ));
                            });
                        },
                    );
                }
            });
    }

    // ------------------------------------------------------------------
    // Dialog windows
    // ------------------------------------------------------------------

    fn add_window(&mut self, ui: &mut egui::Ui, acc: &mut Box<app::Account>, session: &mut Session) {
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
            session.status.set_info(format!("Envelope “{}” added", self.form.name.trim()));
            self.show_add = false;
        } else if !open {
            self.show_add = false;
        }
    }

    fn rename_window(&mut self, ui: &mut egui::Ui, acc: &mut Box<app::Account>, session: &mut Session) {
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
            session.status.set_info(format!("Envelope renamed to “{}”", self.form.name.trim()));
            self.show_rename = false;
        } else if !open {
            self.show_rename = false;
        }
    }

    fn budget_window(&mut self, ui: &mut egui::Ui, acc: &mut Box<app::Account>, session: &mut Session) {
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

    fn delete_confirm_window(&mut self, ui: &mut egui::Ui, acc: &mut Box<app::Account>, session: &mut Session) {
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
            session.status.set_info(format!("Envelope “{name}” deleted"));
            self.show_delete_confirm = false;
        } else if !open {
            self.show_delete_confirm = false;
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