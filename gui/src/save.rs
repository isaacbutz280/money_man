//! Save guard (Phase 6a step 1).
//!
//! Backs the account file up once per session (before the first save of that
//! session) and then saves. Every failure becomes a readable `String` the GUI
//! surfaces in the status bar; a failed backup aborts the save so the account
//! file is never replaced without a same-session backup attempt first.

use app::Account;
use chrono::{DateTime, Utc};

/// Back up `acc` (once per session, guarded by `backed_up`) and then save it.
///
/// On success returns `Ok(())`. On any failure returns a readable error
/// message: a backup failure aborts the save (the account file stays exactly
/// as it was), and a save failure is reported so the GUI can offer a retry.
pub fn save_account(
    acc: &mut Account,
    backed_up: &mut bool,
    now: DateTime<Utc>,
) -> Result<(), String> {
    if !*backed_up {
        match acc.backup_before_save(now) {
            Ok(_) => *backed_up = true,
            Err(e) => {
                return Err(format!(
                    "could not back up the account file before saving: {e}"
                ));
            }
        }
    }
    acc.save()
        .map_err(|e| format!("could not save the account: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use app::AccountError;
    use chrono::TimeZone;
    use std::path::{Path, PathBuf};

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "money_man_save_{}_{}_{}",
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

    fn fixed_now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2024, 3, 1, 12, 0, 0).unwrap()
    }

    fn open_empty(dir: &Path) -> Account {
        let json = r#"{"schema_version":2,"name":"Test","date":"Today","users":{},"envelopes":{},"ignore":{"id":"system:ignore","name":"Ignore","budget_minor":0,"actual_amount_minor":0,"transaction_ids":[],"allocations":[]},"transactions":{},"pending_transaction_ids":[],"undo_stack":[]}"#;
        let path = dir.join("acc.json");
        std::fs::write(&path, json).expect("write account");
        Account::open(path).expect("open account")
    }

    #[test]
    fn save_backs_up_once_then_saves() {
        let dir = temp_dir("once");
        let mut acc = open_empty(&dir);
        let mut backed_up = false;

        // First save: creates the dated backup, then saves.
        save_account(&mut acc, &mut backed_up, fixed_now()).expect("first save");
        assert!(backed_up, "backed_up flag must be set");
        assert!(dir.join("2024-03-01_acc.json.bak").exists());

        // Second save (same day): no new backup, but the save still happens.
        let before = std::fs::read(dir.join("2024-03-01_acc.json.bak")).expect("read backup");
        acc.get_portfolio_mut()
            .add_vope("Groceries", app::money::Money::from_minor_units(1000))
            .expect("add envelope");
        save_account(&mut acc, &mut backed_up, fixed_now()).expect("second save");
        let after = std::fs::read(dir.join("2024-03-01_acc.json.bak")).expect("read backup");
        assert_eq!(before, after, "same-day backup must not be overwritten");
        // The saved file now contains the new envelope.
        let saved = std::fs::read_to_string(dir.join("acc.json")).expect("read saved file");
        assert!(saved.contains("Groceries"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_reports_missing_account_file() {
        // An account whose file was deleted on disk: the backup step is a
        // no-op (Ok(None)), then the save recreates the file.
        let dir = temp_dir("recreate");
        let mut acc = open_empty(&dir);
        std::fs::remove_file(dir.join("acc.json")).expect("remove file");
        let mut backed_up = false;
        save_account(&mut acc, &mut backed_up, fixed_now()).expect("save recreates file");
        assert!(dir.join("acc.json").exists());
        assert!(backed_up);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_failure_is_reported_as_a_readable_string() {
        // Remove the account's directory from under it: the backup step finds
        // no file (a no-op), then the save fails; the error must be readable
        // (never a Debug dump) and must not panic.
        let dir = temp_dir("removed");
        let mut acc = open_empty(&dir);
        let mut backed_up = false;
        std::fs::remove_dir_all(&dir).expect("remove dir");
        let result = save_account(&mut acc, &mut backed_up, fixed_now());
        let msg = result.expect_err("save into a removed directory must fail");
        assert!(
            msg.contains("could not save the account"),
            "readable message: {msg}"
        );
    }

    #[test]
    fn account_error_converts_to_readable_string() {
        // AccountError implements Display + std::error::Error, so the helper's
        // messages never need Debug formatting.
        let err = AccountError::LegacyRequiresMigration {
            path: PathBuf::from("/tmp/legacy.json"),
        };
        let s = err.to_string();
        assert!(s.contains("legacy.json"), "message mentions the path: {s}");
        let _: &dyn std::error::Error = &err;
    }
}
