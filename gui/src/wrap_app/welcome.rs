use eframe::egui;
use std::path;

use app;

use super::{acc_mgmt, Content};

/// Resolve the account file the GUI should open by default: the design-
/// intended ProjectDirs location (`<data_dir>/acc.json`, e.g.
/// %APPDATA%\ButzIndustries\MoneyMan\data on Windows). Phase 4 replaces this
/// with a real "Open from..." file dialog and a remembered last-opened path.
fn default_account_path() -> Option<path::PathBuf> {
    app::Account::default_path()
}

/// Wraps many demo/test apps into one.
pub struct Welcome {}

impl Welcome {
    pub fn new() -> Welcome {
        Welcome {}
    }
}

impl Content for Welcome {
    fn update(
        &mut self,
        ctx: &egui::Context,
        _frame: &mut eframe::Frame,
    ) -> Option<Box<dyn Content>> {
        let mut res: Option<Box<dyn Content>> = None;

        egui::CentralPanel::default().show(ctx, |ui| {
            ui.vertical_centered(|ui| {
                ui.label("Hello");

                // Return this result
                let op_acc = if ui.button("Open").clicked() {
                    match default_account_path() {
                        Some(path) => match app::Account::open(path) {
                            Ok(acc) => Some(Box::new(acc)),
                            Err(e) => {
                                log::error!("Failed to open account: {}", e);
                                None
                            }
                        },
                        None => {
                            log::error!("Could not determine an account location to open");
                            None
                        }
                    }
                } else if ui.button("Open from...").clicked() {
                    // Do a browser..... (Phase 4: file dialog)
                    todo!()
                } else if ui.button("New").clicked() {
                    match app::Account::new() {
                        Ok(acc) => Some(Box::new(acc)),
                        Err(e) => {
                            log::error!("Failed to create new account: {}", e);
                            None
                        }
                    }
                } else {
                    None
                };

                // If an account was opened, open the
                if let Some(acc) = op_acc {
                    res = Some(Box::new(acc_mgmt::AccMgmt::new(acc)));
                };
            })
        });

        res
    }
}
