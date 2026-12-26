use eframe::egui;

/**
 * This module contains the menu bar layout and tooling
 */

#[derive(Default)]
#[cfg_attr(feature = "serde", derive(serde::Deserialize, serde::Serialize))]
pub struct Menu {
    night_mode: bool,
}

impl Menu {
    /// Draw the top bar. Called every frame by `WrapApp` (eframe 0.38 no
    /// longer has a standalone `App::update`, so `Menu` is a plain helper
    /// instead of an `eframe::App` implementation).
    pub fn ui(&mut self, ui: &mut egui::Ui) {
        egui::Panel::top("wrap_app_top_bar")
            .resizable(true)
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.visuals_mut().button_frame = false;
                    // egui 0.38 removed `widgets::global_dark_light_mode_switch`;
                    // toggle the theme explicitly instead (see below).
                    if ui
                        .button(if self.night_mode { "☀" } else { "☾" })
                        .on_hover_text("Toggle dark / light mode")
                        .clicked()
                    {
                        self.night_mode = !self.night_mode;
                    }
                    ui.separator();
                    // B15 fix: bind to the Menu field instead of a temporary
                    // `&mut true` (which made the checkbox state meaningless).
                    ui.add(egui::widgets::Checkbox::new(
                        &mut self.night_mode,
                        "A test box",
                    ));
                });
            });

        // Apply the theme chosen above. Setting the visuals every frame keeps
        // the two controls (button + checkbox) in sync no matter which one
        // changed the flag.
        ui.ctx().set_visuals(if self.night_mode {
            egui::Visuals::dark()
        } else {
            egui::Visuals::light()
        });
    }
}