use super::Content;
use crate::features::acc_table;
use eframe::egui;

// submod definitions
mod assign;
// Pure assign model (Phase 6a step 3), used by the Assign screen (step 4).
mod assign_model;
// Pure import-report text formatting (Phase 6b), unit tested.
mod import_report;
// Pure dialog models and history rendering (Phase 6c step 1), unit tested.
// The `allow(dead_code)` sits until the Envelopes screen (step 2) and the
// dialogs (step 3) start using each module; it is removed as they are wired.
#[allow(dead_code)]
mod adjust_model;
#[allow(dead_code)]
mod envelope_form;
#[allow(dead_code)]
mod history_cache;
#[allow(dead_code)]
mod history_text;
#[allow(dead_code)]
mod transfer_model;
mod home;
mod vope_mgr;

// Another similar override to the egui::App
trait AccDisp {
    fn update(
        &mut self,
        ctx: &egui::Context,
        frame: &mut eframe::Frame,
        acc: &mut Box<app::Account>,
        session: &mut super::Session,
    );

    fn disp_name(&self) -> String;
}

pub struct AccMgmt {
    indx: usize,
    disp: Vec<Box<dyn AccDisp>>,
    acc: Box<app::Account>,
}

impl Content for AccMgmt {
    fn update(
        &mut self,
        ctx: &eframe::egui::Context,
        frame: &mut eframe::Frame,
        session: &mut super::Session,
    ) -> Option<Box<dyn Content>> {
        // Bottom status bar (Phase 6a): save/import outcomes land here.
        session.status.draw(ctx);

        // Left side AccDisp menu + undo section
        self.sidepanel_left(ctx, frame, session);

        // Right Side Portfolio display
        self.sidepanel_right(ctx, frame);

        // Main AccDisp to show
        self.disp[self.indx].update(ctx, frame, &mut self.acc, session);

        // For now, we will never leave this screen
        None
    }
}

impl AccMgmt {
    pub fn new(acc: Box<app::Account>) -> AccMgmt {
        Self {
            indx: 0,
            disp: vec![
                Box::<home::Home>::default(),
                Box::<assign::Assign>::default(),
                Box::<vope_mgr::VopeMgr>::default(),
            ],
            acc,
        }
    }

    fn sidepanel_left(
        &mut self,
        ctx: &egui::Context,
        _frame: &mut eframe::Frame,
        session: &mut super::Session,
    ) {
        egui::SidePanel::left("sidepanel_left")
            .resizable(false)
            .show(ctx, |ui| {
                ui.vertical_centered(|ui| {
                    ui.heading("💻 Sidebar");
                });

                ui.separator();

                let mut new_ind = self.indx;

                for (i, d) in self.disp.iter().enumerate() {
                    if ui.selectable_label(self.indx == i, d.disp_name()).clicked() {
                        new_ind = i;
                    }
                }

                self.indx = new_ind;

                ui.separator();

                // Retry-save button (Phase 6a step 1): shown while the last
                // save attempt failed; hidden again once a save succeeds.
                if session.needs_retry {
                    if ui
                        .button("Retry save")
                        .on_hover_text("Try saving the account again")
                        .clicked()
                    {
                        session.save_account(&mut self.acc);
                    }
                    ui.separator();
                }

                // Undo section (Phase 6a step 5), visible on every screen.
                self.undo_section(ui, session);
            });
    }

    /// Shows a summary of the last operation and undoes it. Every screen
    /// re-reads from the account on each frame, so after an undo the pending
    /// queue, the assign grid and the portfolio display all resync
    /// automatically (the assign model re-syncs its envelope grid every frame
    /// via `AssignModel::sync_envelopes`).
    fn undo_section(&mut self, ui: &mut egui::Ui, session: &mut super::Session) {
        ui.heading("Undo");

        let Some(summary) = self.acc.peek_undo() else {
            ui.label("Nothing to undo.");
            return;
        };

        // Truncate the description to 40 chars; the full text is the tooltip.
        const MAX_DESC_CHARS: usize = 40;
        let char_count = summary.description.chars().count();
        let short: String = summary.description.chars().take(MAX_DESC_CHARS).collect();
        let label = if char_count > MAX_DESC_CHARS {
            format!("{short}…")
        } else {
            short
        };
        ui.label(&label).on_hover_text(&summary.description);

        let kind_label = match summary.kind {
            app::undo::UndoKind::Assignment => "assignment",
            app::undo::UndoKind::Transfer => "transfer",
            app::undo::UndoKind::Adjustment => "balance adjustment",
        };
        ui.small(format!("{kind_label} · {}", summary.date));
        if let Some(by) = &summary.performed_by {
            ui.small(format!("by {by}"));
        }

        if ui.button("Undo last").clicked() {
            match self.acc.undo_last() {
                Ok(_) => {
                    session.bump_revision();
                    session
                        .status
                        .set_info(format!("Undone: {}", summary.description));
                }
                Err(e) => session.status.set_error(format!("Undo failed: {e}")),
            }
        }
    }

    fn sidepanel_right(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        egui::SidePanel::right("sidepanel_right")
            .resizable(false)
            .show(ctx, |ui| {
                ui.vertical_centered(|head_ui| {
                    head_ui.heading("Account Information");
                });

                ui.separator();

                let p = self.acc.get_portfolio();

                egui::ScrollArea::new([false, true]).show(ui, |scroll_ui| {
                    scroll_ui.vertical_centered(|ui| {
                        ui.label(format!("Net Worth: {}", p.view_holdings()));
                        ui.separator();
                        ui.label(format!("Total Budget: {}", p.view_budgeted()))
                    });
                    scroll_ui.separator();

                    scroll_ui.add(acc_table::VertAccDisp::new(
                        p.view_vopes().values().cloned().collect(),
                    ));
                });

                ui.separator();
            });
    }
}
