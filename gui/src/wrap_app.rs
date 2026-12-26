// 3PP import
use chrono::Utc;
use eframe::egui;
use std::path::PathBuf;

// Local library import
// module imports
use crate::features;
use crate::prefs::Prefs;
use crate::save;
use crate::status::StatusBar;

// Module definitions
mod acc_mgmt;
mod welcome;

/// State shared by every content screen for the lifetime of the app: the
/// status bar, the save guard, and the remembered preferences.
pub struct Session {
    /// Bottom status bar every screen writes to.
    pub status: StatusBar,
    /// Save-guard flag: has this session already backed the account up?
    pub backed_up: bool,
    /// Set when the last save failed; drives the "Retry save" button.
    pub needs_retry: bool,
    /// Bumped by every successful account mutation (Phase 6c). The history
    /// cache uses it to decide when to reload rows for the selected envelope.
    pub revision: u64,
    /// Remembered user preferences (last path, last user).
    pub prefs: Prefs,
    /// Where preferences are stored; `None` when the platform config
    /// directory cannot be resolved (prefs then stay in memory only).
    pub prefs_path: Option<PathBuf>,
}

impl Default for Session {
    fn default() -> Self {
        Self::new()
    }
}

impl Session {
    pub fn new() -> Session {
        let prefs_path = Prefs::default_path();
        let prefs = match &prefs_path {
            Some(path) => Prefs::load(path),
            None => Prefs::default(),
        };
        Session {
            status: StatusBar::new(),
            backed_up: false,
            needs_retry: false,
            revision: 0,
            prefs,
            prefs_path,
        }
    }

    /// Record that the account changed; call after every successful mutation
    /// so cached views (envelope history) refresh on the next frame.
    pub fn bump_revision(&mut self) {
        self.revision = self.revision.wrapping_add(1);
    }

    /// Back up (once per session) and save the account, reporting the
    /// outcome through the status bar and setting `needs_retry` on failure.
    pub fn save_account(&mut self, acc: &mut Box<app::Account>) {
        match save::save_account(acc, &mut self.backed_up, Utc::now()) {
            Ok(()) => {
                self.needs_retry = false;
                self.status.set_info("Account saved");
            }
            Err(msg) => {
                self.needs_retry = true;
                self.status.set_error(msg);
            }
        }
    }

    /// Persist the preferences, reporting failures through the status bar.
    pub fn remember_prefs(&mut self) {
        if let Some(path) = self.prefs_path.clone() {
            if let Err(msg) = self.prefs.save(&path) {
                self.status
                    .set_error(format!("Could not remember preferences: {msg}"));
            }
        }
    }
}

// Any screen to be shown must be shown in the Content menu. Basically
// just a custom version of eframe::App. pass a reference to WrapApp
// so I can dynamically add content screens
trait Content {
    fn update(
        &mut self,
        ui: &mut egui::Ui,
        session: &mut Session,
    ) -> Option<Box<dyn Content>>;
}

// The main content screens will be a welcome and account management
/// A wrap app is the entire GUI. It holds

/// The state that we persist (serialize).
#[cfg_attr(feature = "serde", derive(serde::Deserialize, serde::Serialize))]
pub struct WrapApp {
    menu: Box<features::Menu>, // The top bar
    disp: Box<dyn Content>,    // The content to display
    session: Session,          // Shared screen state (status bar, save, prefs)
}

// The behavior to run every update cycle
impl eframe::App for WrapApp {
    // eframe 0.38 replaced `update(&mut self, ctx, frame)` with a `ui` entry
    // point that receives the root `Ui` every panel is shown inside.
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        // Show the top menu bar
        self.menu.ui(ui);

        // Show content screen
        if let Some(c) = self.disp.update(ui, &mut self.session) {
            self.disp = c;
        }
    }
}

impl WrapApp {
    pub fn new(_cc: &eframe::CreationContext<'_>) -> Self {
        // NOTE: the old `#[cfg(feature = "persistence")]` block here referenced
        // an undefined `slf` and could never compile (briefing B9). WrapApp has
        // no serializable state worth persisting yet; the dead feature was
        // removed from gui/Cargo.toml in Phase 1.

        // Note, we start with just the welcome screen. Once we resolve the
        // account and open, we can add that to the list
        WrapApp {
            menu: Box::new(features::Menu::default()),
            disp: Box::new(welcome::Welcome::new()),
            session: Session::new(),
        }
    }
}
