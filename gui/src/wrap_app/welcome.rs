use eframe::egui;
use native_dialog::FileDialogBuilder;
use std::path::{Path, PathBuf};

use app;

use super::{acc_mgmt, Content, Session};

/// Open `path` as an account, remembering it in the preferences and routing
/// failures to the status bar. A legacy (pre-v2) file gets a dedicated
/// message pointing at the migration flow; nothing here panics.
fn open_account(path: &Path, session: &mut Session) -> Option<Box<dyn Content>> {
    match app::Account::open(path.to_path_buf()) {
        Ok(acc) => {
            session.prefs.last_path = Some(path.to_path_buf());
            session.remember_prefs();
            Some(Box::new(acc_mgmt::AccMgmt::new(Box::new(acc))))
        }
        Err(app::AccountError::LegacyRequiresMigration { path: legacy }) => {
            session.status.set_error(format!(
                "{} is a legacy account file and must be migrated first — use \"Migrate legacy file…\".",
                legacy.display()
            ));
            None
        }
        Err(e) => {
            session
                .status
                .set_error(format!("Could not open account: {e}"));
            None
        }
    }
}

/// Run the legacy-file migration flow: pick a source file, migrate it to
/// `<source stem>_v2.json` with all legacy transactions archived, and return
/// the rendered report plus the destination. `Ok(None)` means the user
/// cancelled the file picker; `Err` carries a readable message for the status
/// bar.
fn run_migration(session: &mut Session) -> Result<Option<(String, PathBuf)>, String> {
    let source = match FileDialogBuilder::default()
        .add_filter("Legacy account file", &["json"])
        .add_filter("All files", &["*"])
        .open_single_file()
        .show()
    {
        Ok(Some(path)) => path,
        Ok(None) => return Ok(None), // user cancelled
        Err(e) => return Err(format!("Could not open the file picker: {e}")),
    };

    // Destination default: same directory, `<source stem>_v2.json`.
    let stem = source
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "account".to_string());
    let dest = source.with_file_name(format!("{stem}_v2.json"));

    match app::migration::migrate_legacy_file_with_options(
        &source,
        &dest,
        app::migration::MigrationOptions {
            overwrite: false,
            history: app::migration::HistoryMode::Archive,
        },
    ) {
        Ok(report) => {
            session.status.set_info(format!(
                "Migrated {} -> {}",
                source.display(),
                dest.display()
            ));
            Ok(Some((report.render(false), dest)))
        }
        Err(e) => Err(format!("Migration failed: {e}")),
    }
}

/// The welcome screen: entry point for opening, creating, or migrating an
/// account file.
pub struct Welcome {
    /// Rendered report of the last migration, shown in a window.
    migrate_report: Option<String>,
    /// The migrated file the report window offers to open.
    migrate_dest: Option<PathBuf>,
    /// Whether the report window is open.
    show_report: bool,
}

impl Welcome {
    pub fn new() -> Welcome {
        Welcome {
            migrate_report: None,
            migrate_dest: None,
            show_report: false,
        }
    }
}

impl Content for Welcome {
    fn update(
        &mut self,
        ui: &mut egui::Ui,
        session: &mut Session,
    ) -> Option<Box<dyn Content>> {
        let mut res: Option<Box<dyn Content>> = None;

        // Bottom status bar.
        session.status.draw(ui);

        egui::CentralPanel::default().show(ui, |ui| {
            ui.vertical_centered(|ui| {
                ui.label("Hello");

                // 0) Hint when the default account file does not exist yet
                //    (Phase 8): point at the two ways to get one.
                let default_missing = match app::Account::default_path() {
                    Some(p) => !p.is_file(),
                    None => false,
                };
                if default_missing {
                    ui.label("No file yet. Use Open from… or Migrate legacy file…");
                }

                // 1) Open the last account, when one is remembered and still
                //    present on disk.
                if let Some(path) = session.prefs.last_path.clone() {
                    if path.is_file() && ui.button(format!("Open {}", path.display())).clicked() {
                        res = open_account(&path, session);
                    }
                }

                // 2) Open an arbitrary account file.
                if ui.button("Open from…").clicked() {
                    match FileDialogBuilder::default()
                        .add_filter("Account file", &["json"])
                        .add_filter("All files", &["*"])
                        .open_single_file()
                        .show()
                    {
                        Ok(Some(path)) => res = open_account(&path, session),
                        Ok(None) => {} // cancelled
                        Err(e) => {
                            session
                                .status
                                .set_error(format!("Could not open the file picker: {e}"));
                        }
                    }
                }

                // 3) Create a new account at the default project location.
                if ui.button("New").clicked() {
                    match app::Account::new() {
                        Ok(acc) => res = Some(Box::new(acc_mgmt::AccMgmt::new(Box::new(acc)))),
                        Err(e) => {
                            session
                                .status
                                .set_error(format!("Could not create a new account: {e}"));
                        }
                    }
                }

                // 4) Migrate a legacy (pre-v2) account file.
                if ui.button("Migrate legacy file…").clicked() {
                    match run_migration(session) {
                        Ok(Some((report, dest))) => {
                            self.migrate_report = Some(report);
                            self.migrate_dest = Some(dest);
                            self.show_report = true;
                        }
                        Ok(None) => {} // cancelled
                        Err(msg) => session.status.set_error(msg),
                    }
                }
            });
        });

        // Migration report window (monospace, scrollable) with actions.
        if self.show_report {
            let mut open = self.show_report;
            let mut close_clicked = false;
            let mut open_file_clicked = false;
            egui::Window::new("Migration report")
                .open(&mut open)
                .resizable(true)
                .default_size([620.0, 440.0])
                .show(ui.ctx(), |ui| {
                    egui::ScrollArea::vertical()
                        .max_height(360.0)
                        .show(ui, |ui| {
                            ui.monospace(self.migrate_report.as_deref().unwrap_or(""));
                        });
                    ui.separator();
                    ui.horizontal(|ui| {
                        if ui.button("Open migrated file").clicked() {
                            open_file_clicked = true;
                        }
                        if ui.button("Close").clicked() {
                            close_clicked = true;
                        }
                    });
                });
            self.show_report = open; // also false when the window X is used
            if close_clicked {
                self.show_report = false;
            }
            if open_file_clicked {
                if let Some(dest) = self.migrate_dest.clone() {
                    if let Some(content) = open_account(&dest, session) {
                        self.show_report = false;
                        res = Some(content);
                    }
                }
            }
        }

        res
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::prefs::Prefs;
    use crate::status::{StatusBar, StatusKind};

    /// A session that never touches the real config directory.
    fn test_session() -> Session {
        Session {
            status: StatusBar::new(),
            backed_up: false,
            needs_retry: false,
            revision: 0,
            prefs: Prefs::default(),
            prefs_path: None,
        }
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "money_man_welcome_{}_{}_{}",
            tag,
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    const V2_ACCOUNT: &str = r#"{"schema_version":2,"name":"Test","date":"Today","users":{},"envelopes":{},"ignore":{"id":"system:ignore","name":"Ignore","budget_minor":0,"actual_amount_minor":0,"transaction_ids":[],"allocations":[]},"transactions":{},"pending_transaction_ids":[],"undo_stack":[]}"#;

    #[test]
    fn opening_missing_file_reports_readable_error() {
        let mut session = test_session();
        let res = open_account(Path::new("/nonexistent/acc.json"), &mut session);
        assert!(res.is_none(), "no screen switch on failure");
        let msg = session.status.message().expect("error message");
        assert_eq!(msg.kind, StatusKind::Error);
        assert!(msg.text.contains("Could not open account"), "{}", msg.text);
    }

    #[test]
    fn opening_legacy_file_suggests_migration() {
        let dir = temp_dir("legacy");
        // A valid JSON object without `schema_version` is a legacy file.
        let path = dir.join("legacy.json");
        std::fs::write(&path, r#"{"name":"Old","date":"Today"}"#).expect("write legacy");
        let mut session = test_session();
        let res = open_account(&path, &mut session);
        assert!(res.is_none());
        let msg = session.status.message().expect("error message");
        assert_eq!(msg.kind, StatusKind::Error);
        assert!(
            msg.text.contains("Migrate legacy file"),
            "special legacy message expected, got: {}",
            msg.text
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn opening_valid_account_remembers_path_without_error() {
        let dir = temp_dir("valid");
        let path = dir.join("acc.json");
        std::fs::write(&path, V2_ACCOUNT).expect("write account");
        let mut session = test_session();
        let res = open_account(&path, &mut session);
        assert!(res.is_some(), "valid account opens");
        assert_eq!(
            session.prefs.last_path.as_deref(),
            Some(path.as_path()),
            "path is remembered for next launch"
        );
        // prefs_path is None here, so remember_prefs is a silent no-op.
        assert!(session.status.message().is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
