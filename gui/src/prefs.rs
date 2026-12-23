//! User preferences (Phase 6a step 1).
//!
//! Remembers the last opened/migrated account path and the last selected
//! user, stored as JSON in the ProjectDirs config directory
//! (`<config_dir>/prefs.json`). [`Prefs::load`] never fails: a missing or
//! corrupt file yields defaults. [`Prefs::save`] returns a `Result` the GUI
//! surfaces in the status bar. The storage path is injectable so tests can
//! use a temporary directory.

use std::path::{Path, PathBuf};

/// The remembered preferences.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Prefs {
    /// Last account file the user opened (or migrated to).
    pub last_path: Option<PathBuf>,
    /// Last user selected in the assign screen's user picker.
    pub last_user: Option<String>,
}

impl Prefs {
    /// The default config file location (`<config_dir>/prefs.json` for
    /// "ButzIndustries/MoneyMan"), or `None` when the platform config
    /// directory cannot be resolved.
    pub fn default_path() -> Option<PathBuf> {
        directories::ProjectDirs::from("io", "ButzIndustries", "MoneyMan")
            .map(|dirs| dirs.config_dir().join("prefs.json"))
    }

    /// Load prefs from `path`. Never fails: a missing, unreadable, or corrupt
    /// file yields defaults (the file itself is left untouched).
    pub fn load(path: &Path) -> Self {
        let mut prefs = Prefs::default();
        if let Ok(text) = std::fs::read_to_string(path) {
            if let Ok(serde_json::Value::Object(map)) =
                serde_json::from_str::<serde_json::Value>(&text)
            {
                if let Some(serde_json::Value::String(s)) = map.get("last_path") {
                    if !s.is_empty() {
                        prefs.last_path = Some(PathBuf::from(s));
                    }
                }
                if let Some(serde_json::Value::String(s)) = map.get("last_user") {
                    if !s.is_empty() {
                        prefs.last_user = Some(s.clone());
                    }
                }
            }
        }
        prefs
    }

    /// Save prefs to `path` as pretty-printed JSON, creating parent
    /// directories as needed. Returns a readable error message on failure.
    pub fn save(&self, path: &Path) -> Result<(), String> {
        let mut map = serde_json::Map::new();
        if let Some(p) = &self.last_path {
            let s = p.to_string_lossy();
            if !s.is_empty() {
                map.insert(
                    "last_path".to_string(),
                    serde_json::Value::String(s.into_owned()),
                );
            }
        }
        if let Some(u) = &self.last_user {
            if !u.is_empty() {
                map.insert(
                    "last_user".to_string(),
                    serde_json::Value::String(u.clone()),
                );
            }
        }
        let text = serde_json::to_string_pretty(&serde_json::Value::Object(map))
            .map_err(|e| format!("could not serialize preferences: {e}"))?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("could not create config directory {:?}: {e}", parent))?;
        }
        std::fs::write(path, text)
            .map_err(|e| format!("could not write preferences to {:?}: {e}", path))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_prefs_path(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "money_man_prefs_{}_{}_{}",
            tag,
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        dir.join("prefs.json")
    }

    #[test]
    fn load_missing_file_yields_defaults() {
        let path = temp_prefs_path("missing");
        let prefs = Prefs::load(&path);
        assert_eq!(prefs, Prefs::default());
        assert!(prefs.last_path.is_none());
        assert!(prefs.last_user.is_none());
        let _ = std::fs::remove_dir_all(path.parent().expect("parent"));
    }

    #[test]
    fn load_corrupt_file_yields_defaults() {
        let path = temp_prefs_path("corrupt");
        std::fs::write(&path, "this is not json {").expect("write corrupt file");
        let prefs = Prefs::load(&path);
        assert_eq!(prefs, Prefs::default());
        // The corrupt file is left untouched.
        let text = std::fs::read_to_string(&path).expect("read corrupt file");
        assert_eq!(text, "this is not json {");
        let _ = std::fs::remove_dir_all(path.parent().expect("parent"));
    }

    #[test]
    fn load_non_object_json_yields_defaults() {
        let path = temp_prefs_path("array");
        std::fs::write(&path, "[1, 2, 3]").expect("write array json");
        assert_eq!(Prefs::load(&path), Prefs::default());
        let _ = std::fs::remove_dir_all(path.parent().expect("parent"));
    }

    #[test]
    fn save_then_load_roundtrip() {
        let path = temp_prefs_path("roundtrip");
        let prefs = Prefs {
            last_path: Some(PathBuf::from("/tmp/some/acc.json")),
            last_user: Some("alice".to_string()),
        };
        prefs.save(&path).expect("save prefs");
        assert_eq!(Prefs::load(&path), prefs);
        let _ = std::fs::remove_dir_all(path.parent().expect("parent"));
    }

    #[test]
    fn save_creates_missing_parent_directories() {
        let path = temp_prefs_path("nested")
            .parent()
            .expect("temp dir")
            .join("deep")
            .join("nested")
            .join("prefs.json");
        let prefs = Prefs {
            last_user: Some("bob".to_string()),
            ..Default::default()
        };
        prefs.save(&path).expect("save into nested dir");
        assert_eq!(Prefs::load(&path), prefs);
        let _ = std::fs::remove_dir_all(
            path.parent()
                .expect("parent")
                .parent()
                .expect("grandparent"),
        );
    }

    #[test]
    fn empty_fields_are_not_written() {
        let path = temp_prefs_path("empty");
        let prefs = Prefs {
            last_path: Some(PathBuf::from("")),
            last_user: Some(String::new()),
        };
        prefs.save(&path).expect("save empty prefs");
        let text = std::fs::read_to_string(&path).expect("read prefs");
        assert!(!text.contains("last_path"));
        assert!(!text.contains("last_user"));
        let _ = std::fs::remove_dir_all(path.parent().expect("parent"));
    }
}
