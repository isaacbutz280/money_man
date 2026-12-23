//! Phase 6c tests. Step 0: the extended `HistoryRow` fields (note, actor,
//! at, split_count, total_amount, counterparty) and the envelope-management
//! operations (add / rename / budget / remove / account rename), including
//! all-or-nothing behaviour (byte-identical JSON on every refused
//! operation).

use app::history::{HistoryError, HistoryKind};
use app::money::Money;
use app::{Account, AccountError};
use std::path::{Path, PathBuf};

// ---- helpers (adapted from app/tests/phase5.rs) -------------------------

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "money_man_phase6c_{}_{}_{}",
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

fn account_json(users: &str, envelopes: &str, transactions: &str, undo_stack: &str) -> String {
    format!(
        r#"{{"schema_version":2,"name":"Test Account","date":"Today","users":{users},"envelopes":{envelopes},"ignore":{{"id":"system:ignore","name":"Ignore","budget_minor":0,"actual_amount_minor":0,"transaction_ids":[],"allocations":[]}},"transactions":{transactions},"pending_transaction_ids":[],"undo_stack":{undo_stack}}}"#
    )
}

fn write_and_open(dir: &Path, json: &str) -> Result<Account, AccountError> {
    let path = dir.join("acc.json");
    std::fs::write(&path, json).expect("write account");
    Account::open(path)
}

fn open_ok(dir: &Path, json: &str) -> Account {
    write_and_open(dir, json).expect("account must open")
}

fn envelope_json_open(
    name: &str,
    budget: i64,
    actual: i64,
    opening: i64,
    tx_ids: &[&str],
) -> String {
    let ids: Vec<String> = tx_ids.iter().map(|id| format!("\"{id}\"")).collect();
    format!(
        r#"{{"name":"{name}","budget_minor":{budget},"actual_amount_minor":{actual},"opening_balance_minor":{opening},"transaction_ids":[{ids}]}}"#,
        name = name,
        budget = budget,
        actual = actual,
        opening = opening,
        ids = ids.join(",")
    )
}

fn bank_json(
    date: &str,
    desc: &str,
    amount_minor: i64,
    note: Option<&str>,
    allocations: &str,
) -> String {
    let note = match note {
        None => "null".to_string(),
        Some(n) => format!("\"{n}\""),
    };
    format!(
        r#"{{"type":"bank","date":"{date}","description":"{desc}","amount_minor":{amount},"note":{note},"allocations":{allocations}}}"#,
        date = date,
        desc = desc,
        amount = amount_minor,
        note = note,
        allocations = allocations
    )
}

fn transfer_json(
    date: &str,
    desc: &str,
    amount_minor: i64,
    from: &str,
    to: &str,
    performed_by: Option<&str>,
    note: Option<&str>,
) -> String {
    let by = match performed_by {
        None => "null".to_string(),
        Some(u) => format!("\"{u}\""),
    };
    let note = match note {
        None => "null".to_string(),
        Some(n) => format!("\"{n}\""),
    };
    format!(
        r#"{{"type":"envelope_transfer","date":"{date}","description":"{desc}","amount_minor":{amount},"from_envelope_id":"{from}","to_envelope_id":"{to}","performed_by":{by},"performed_at":"2024-03-01T12:00:00+00:00","note":{note}}}"#,
        date = date,
        desc = desc,
        amount = amount_minor,
        from = from,
        to = to,
        by = by,
        note = note
    )
}

fn adjustment_json(
    date: &str,
    desc: &str,
    amount_minor: i64,
    envelope: &str,
    performed_by: Option<&str>,
    note: Option<&str>,
) -> String {
    let by = match performed_by {
        None => "null".to_string(),
        Some(u) => format!("\"{u}\""),
    };
    let note = match note {
        None => "null".to_string(),
        Some(n) => format!("\"{n}\""),
    };
    format!(
        r#"{{"type":"balance_adjustment","date":"{date}","description":"{desc}","amount_minor":{amount},"envelope_id":"{envelope}","performed_by":{by},"performed_at":"2024-03-01T12:00:00+00:00","note":{note}}}"#,
        date = date,
        desc = desc,
        amount = amount_minor,
        envelope = envelope,
        by = by,
        note = note
    )
}

fn assert_clean(acc: &Account) {
    let report = app::validation::validate_account(acc);
    assert!(
        report.is_clean(),
        "account must be validation-clean: {report}"
    );
}

/// Serialized form used for byte-identical comparisons on refused ops.
fn serialize(acc: &Account) -> String {
    serde_json::to_string(acc).expect("serialize")
}

fn empty_account(dir: &Path) -> Account {
    open_ok(dir, &account_json("{}", "{}", "{}", "[]"))
}

const THREE_USERS: &str = r#"{"alice":{"username":"alice","display_name":"Alice A"},"bob":{"username":"bob","display_name":""},"carol":{"username":"","display_name":""}}"#;

// ---- (a) HistoryRow extensions -------------------------------------------

#[test]
fn split_row_shows_per_envelope_amount_total_and_count() {
    let dir = temp_dir("split");
    // Store run -42.10 split 50/50 between Groceries and Gas.
    let amount = Money::from_minor_units(-4210);
    let tx_id = app::fingerprint::transaction_id(
        chrono::NaiveDate::from_ymd_opt(2024, 2, 1).expect("date"),
        "Store run",
        amount,
    );
    let bank = bank_json(
        "2024-02-01",
        "Store run",
        -4210,
        None,
        r#"{"groceries":{"amount_minor":-2105,"assigned_by":null,"assigned_at":null},"gas":{"amount_minor":-2105,"assigned_by":null,"assigned_at":null}}"#,
    );
    let json = account_json(
        "{}",
        &format!(
            r#"{{"groceries":{},"gas":{}}}"#,
            envelope_json_open("Groceries", 0, -2105, 0, &[tx_id.as_str()]),
            envelope_json_open("Gas", 0, -2105, 0, &[tx_id.as_str()])
        ),
        &format!(r#"{{"{tx_id}":{bank}}}"#, tx_id = tx_id, bank = bank),
        "[]",
    );
    let acc = open_ok(&dir, &json);
    assert_clean(&acc);

    let rows = acc
        .get_portfolio()
        .envelope_history("groceries")
        .expect("history");
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!(row.amount, Money::from_minor_units(-2105));
    assert_eq!(row.split_count, 2);
    assert_eq!(row.total_amount, Some(Money::from_minor_units(-4210)));

    // An unsplit bank row: split_count 1, no total.
    let dir2 = temp_dir("unsplit");
    let single = bank_json(
        "2024-02-01",
        "Solo",
        -1000,
        None,
        r#"{"groceries":{"amount_minor":-1000,"assigned_by":null,"assigned_at":null}}"#,
    );
    let id2 = app::fingerprint::transaction_id(
        chrono::NaiveDate::from_ymd_opt(2024, 2, 1).expect("date"),
        "Solo",
        Money::from_minor_units(-1000),
    );
    let json2 = account_json(
        "{}",
        &format!(
            r#"{{"groceries":{}}}"#,
            envelope_json_open("Groceries", 0, -1000, 0, &[id2.as_str()])
        ),
        &format!(r#"{{"{id2}":{single}}}"#, id2 = id2, single = single),
        "[]",
    );
    let acc2 = open_ok(&dir2, &json2);
    assert_clean(&acc2);
    let rows2 = acc2
        .get_portfolio()
        .envelope_history("groceries")
        .expect("history");
    assert_eq!(rows2[0].split_count, 1);
    assert_eq!(rows2[0].total_amount, None);
}

#[test]
fn transfer_rows_show_counterparty_on_both_sides() {
    let dir = temp_dir("counterparty");
    let tx_id = "transfer:1700000000-1";
    let json = account_json(
        "{}",
        &format!(
            r#"{{"groceries":{},"gas":{}}}"#,
            envelope_json_open("Groceries", 0, -2000, 0, &[tx_id]),
            envelope_json_open("Gas", 0, 2000, 0, &[tx_id])
        ),
        &format!(
            r#"{{"{tx_id}":{tx}}}"#,
            tx_id = tx_id,
            tx = transfer_json("2024-03-01", "Shift", 2000, "groceries", "gas", None, None)
        ),
        "[]",
    );
    let acc = open_ok(&dir, &json);
    assert_clean(&acc);

    let from_rows = acc
        .get_portfolio()
        .envelope_history("groceries")
        .expect("history");
    assert_eq!(from_rows[0].counterparty.as_deref(), Some("Gas"));
    assert_eq!(from_rows[0].amount, Money::from_minor_units(-2000));
    let to_rows = acc
        .get_portfolio()
        .envelope_history("gas")
        .expect("history");
    assert_eq!(to_rows[0].counterparty.as_deref(), Some("Groceries"));
    assert_eq!(to_rows[0].amount, Money::from_minor_units(2000));
}

#[test]
fn actor_resolution_order_display_then_username_then_id() {
    let dir = temp_dir("actor");
    // One bank row per user; carol has empty display name AND username, so
    // the raw id is the fallback. The transfer is unattributed. Each row
    // gets its own envelope so validation stays clean.
    let mut bank_ids = Vec::new();
    let mut transactions = String::new();
    for (i, who) in ["alice", "bob", "carol"].iter().enumerate() {
        let desc = format!("Store run {i}");
        let id = app::fingerprint::transaction_id(
            chrono::NaiveDate::from_ymd_opt(2024, 2, 1 + i as u32).expect("date"),
            &desc,
            Money::from_minor_units(-3000),
        );
        let bank = format!(
            r#"{{"type":"bank","date":"2024-02-0{d}","description":"{desc}","amount_minor":-3000,"note":null,"allocations":{{"groceries{idx}":{{"amount_minor":-3000,"assigned_by":"{who}","assigned_at":"2024-02-0{d}T10:00:00+00:00"}}}}}}"#,
            d = 1 + i,
            desc = desc,
            who = who,
            idx = if i == 0 {
                String::new()
            } else {
                format!("{i}")
            }
        );
        transactions.push_str(&format!(r#""{id}":{bank},"#));
        bank_ids.push(id);
    }
    let tx_id = "transfer:1700000000-1";
    transactions.push_str(&format!(
        r#""{tx_id}":{}"#,
        transfer_json("2024-03-01", "Shift", 500, "groceries", "gas", None, None)
    ));
    let json = account_json(
        THREE_USERS,
        &format!(
            r#"{{"groceries":{},"groceries1":{},"groceries2":{},"gas":{}}}"#,
            envelope_json_open("Groceries", 0, -3500, 0, &[bank_ids[0].as_str(), tx_id]),
            envelope_json_open("Groceries 1", 0, -3000, 0, &[bank_ids[1].as_str()]),
            envelope_json_open("Groceries 2", 0, -3000, 0, &[bank_ids[2].as_str()]),
            envelope_json_open("Gas", 0, 500, 0, &[tx_id])
        ),
        &format!("{{{transactions}}}"),
        "[]",
    );
    let acc = open_ok(&dir, &json);
    assert_clean(&acc);

    let rows = acc.envelope_history("groceries").expect("history");
    assert_eq!(rows[0].actor.as_deref(), Some("Alice A"));
    let rows2 = acc.envelope_history("groceries1").expect("history");
    assert_eq!(rows2[0].actor.as_deref(), Some("bob"));
    let rows3 = acc.envelope_history("groceries2").expect("history");
    assert_eq!(rows3[0].actor.as_deref(), Some("carol"));
    // Unattributed transfer: actor None.
    let gas_rows = acc.envelope_history("gas").expect("history");
    assert_eq!(gas_rows[0].actor, None);
    // The plain portfolio view (no user table) falls back to the raw id.
    let plain = acc
        .get_portfolio()
        .envelope_history("groceries")
        .expect("history");
    assert_eq!(plain[0].actor.as_deref(), Some("alice"));
}

#[test]
fn at_field_parses_rfc3339_and_tolerates_junk() {
    let dir = temp_dir("at");
    let bank_id = app::fingerprint::transaction_id(
        chrono::NaiveDate::from_ymd_opt(2024, 2, 1).expect("date"),
        "Store run",
        Money::from_minor_units(-1000),
    );
    let ok_at = chrono::DateTime::parse_from_rfc3339("2024-02-01T10:00:00+00:00")
        .expect("parse")
        .with_timezone(&chrono::Utc);
    let json = account_json(
        "{}",
        &format!(
            r#"{{"groceries":{},"gas":{}}}"#,
            envelope_json_open("Groceries", 0, -1000, 0, &[bank_id.as_str()]),
            envelope_json_open("Gas", 0, 0, 0, &[])
        ),
        &format!(
            r#"{{"{bank_id}":{bank}}}"#,
            bank_id = bank_id,
            bank = r#"{"type":"bank","date":"2024-02-01","description":"Store run","amount_minor":-1000,"note":null,"allocations":{"groceries":{"amount_minor":-1000,"assigned_by":null,"assigned_at":"2024-02-01T10:00:00+00:00"}}}"#
        ),
        "[]",
    );
    let acc = open_ok(&dir, &json);
    assert_clean(&acc);
    let rows = acc.envelope_history("groceries").expect("history");
    assert_eq!(rows[0].at, Some(ok_at));

    // Junk assigned_at parses to None (not an error).
    let dir2 = temp_dir("at_junk");
    let json2 = account_json(
        "{}",
        &format!(
            r#"{{"groceries":{}}}"#,
            envelope_json_open("Groceries", 0, -1000, 0, &[bank_id.as_str()])
        ),
        &format!(
            r#"{{"{bank_id}":{bank}}}"#,
            bank_id = bank_id,
            bank = r#"{"type":"bank","date":"2024-02-01","description":"Store run","amount_minor":-1000,"note":null,"allocations":{"groceries":{"amount_minor":-1000,"assigned_by":null,"assigned_at":"not-a-timestamp"}}}"#
        ),
        "[]",
    );
    let acc2 = open_ok(&dir2, &json2);
    assert_clean(&acc2);
    let rows2 = acc2.envelope_history("groceries").expect("history");
    assert_eq!(rows2[0].at, None);
}

#[test]
fn note_field_is_carried_on_every_kind() {
    let dir = temp_dir("note");
    let bank_id = app::fingerprint::transaction_id(
        chrono::NaiveDate::from_ymd_opt(2024, 2, 1).expect("date"),
        "Store run",
        Money::from_minor_units(-1000),
    );
    let tx_id = "transfer:1700000000-1";
    let adj_id = "adjust:1700000001-1";
    let json = account_json(
        "{}",
        &format!(
            r#"{{"groceries":{},"gas":{}}}"#,
            envelope_json_open("Groceries", 0, -3500, 0, &[bank_id.as_str(), tx_id, adj_id]),
            envelope_json_open("Gas", 0, 2000, 0, &[tx_id])
        ),
        &format!(
            r#"{{"{bank_id}":{bank},"{tx_id}":{tx},"{adj_id}":{adj}}}"#,
            bank_id = bank_id,
            bank = bank_json(
                "2024-02-01",
                "Store run",
                -1000,
                Some("bank note"),
                r#"{"groceries":{"amount_minor":-1000,"assigned_by":null,"assigned_at":null}}"#
            ),
            tx_id = tx_id,
            tx = transfer_json(
                "2024-03-01",
                "Shift",
                2000,
                "groceries",
                "gas",
                None,
                Some("transfer note")
            ),
            adj_id = adj_id,
            adj = adjustment_json(
                "2024-03-02",
                "Correction",
                -500,
                "groceries",
                None,
                Some("adjust note")
            )
        ),
        "[]",
    );
    let acc = open_ok(&dir, &json);
    assert_clean(&acc);
    let rows = acc.envelope_history("groceries").expect("history");
    assert_eq!(rows[0].note.as_deref(), Some("bank note"));
    assert_eq!(rows[1].note.as_deref(), Some("transfer note"));
    assert_eq!(rows[2].note.as_deref(), Some("adjust note"));
}

#[test]
fn last_row_balance_after_equals_envelope_balance_after_runtime_ops() {
    let dir = temp_dir("runtime_balance");
    let mut acc = empty_account(&dir);
    acc.add_envelope("Groceries", Money::from_minor_units(40000))
        .expect("add");
    acc.add_envelope("Gas", Money::ZERO).expect("add");
    let now = chrono::Utc::now();
    acc.transfer_between_envelopes(
        "groceries",
        "gas",
        Money::from_minor_units(2000),
        None,
        None,
        now,
    )
    .expect("transfer");
    acc.adjust_envelope_balance("groceries", Money::from_minor_units(-500), None, None, now)
        .expect("adjust");
    assert_clean(&acc);
    let rows = acc.envelope_history("groceries").expect("history");
    assert_eq!(rows.len(), 2);
    assert_eq!(
        rows.last().expect("rows").balance_after,
        acc.get_portfolio().view_vopes()["groceries"].actual_amount
    );
}

// ---- (b) envelope management ---------------------------------------------

#[test]
fn add_envelope_appends_at_end_with_slug_id_and_zero_balance() {
    let dir = temp_dir("add");
    let mut acc = empty_account(&dir);
    let id1 = acc
        .add_envelope("Groceries", Money::from_minor_units(40000))
        .expect("add");
    let id2 = acc.add_envelope("  Gas & Co  ", Money::ZERO).expect("add");
    assert_eq!(id1, "groceries");
    assert_eq!(id2, "gas_co");
    let vopes = acc.get_portfolio().view_vopes();
    let keys: Vec<&String> = vopes.keys().collect();
    assert_eq!(keys, vec![&"groceries".to_string(), &"gas_co".to_string()]);
    assert_eq!(vopes["gas_co"].name, "Gas & Co");
    assert_eq!(vopes["groceries"].budget, Money::from_minor_units(40000));
    assert_eq!(vopes["gas_co"].actual_amount, Money::ZERO);
    assert!(vopes["groceries"].transaction_ids.is_empty());
    assert_clean(&acc);
}

#[test]
fn add_envelope_errors_leave_json_byte_identical() {
    let dir = temp_dir("add_errors");
    let mut acc = empty_account(&dir);
    acc.add_envelope("Groceries", Money::ZERO).expect("add");
    let before = serialize(&acc);

    let err = acc.add_envelope("   ", Money::ZERO).expect_err("empty");
    assert_eq!(err, app::envelope::EnvelopeError::EmptyName);
    assert_eq!(serialize(&acc), before);

    let err = acc.add_envelope("GROCERIES", Money::ZERO).expect_err("dup");
    assert_eq!(
        err,
        app::envelope::EnvelopeError::DuplicateName("GROCERIES".to_string())
    );
    assert_eq!(serialize(&acc), before);

    // Case-insensitive against the Ignore bucket's name.
    let err = acc
        .add_envelope("ignore", Money::ZERO)
        .expect_err("ignore dup");
    assert_eq!(
        err,
        app::envelope::EnvelopeError::DuplicateName("ignore".to_string())
    );
    assert_eq!(serialize(&acc), before);

    let err = acc
        .add_envelope("New", Money::from_minor_units(-1))
        .expect_err("negative");
    assert_eq!(err, app::envelope::EnvelopeError::NegativeBudget);
    assert_eq!(serialize(&acc), before);

    // Display strings are status-bar ready.
    assert!(err.to_string().contains("negative"));
}

#[test]
fn add_envelope_collision_ids_get_suffixes() {
    let dir = temp_dir("collide");
    let mut acc = empty_account(&dir);
    // Slug collision with an existing id but a different name.
    acc.add_envelope("Gas + Tolls", Money::ZERO).expect("add");
    let id = acc.add_envelope("Gas_Tolls", Money::ZERO).expect("add");
    assert_eq!(id, "gas_tolls_2");
    // A name with no alphanumerics falls back to "envelope".
    let id2 = acc.add_envelope("+++", Money::ZERO).expect("add");
    assert_eq!(id2, "envelope");
    assert_clean(&acc);
}

#[test]
fn rename_keeps_ids_and_indexes_working() {
    let dir = temp_dir("rename");
    let bank_id = app::fingerprint::transaction_id(
        chrono::NaiveDate::from_ymd_opt(2024, 2, 1).expect("date"),
        "Store run",
        Money::from_minor_units(-1000),
    );
    let json = account_json(
        "{}",
        &format!(
            r#"{{"groceries":{},"gas":{}}}"#,
            envelope_json_open("Groceries", 0, -1000, 0, &[bank_id.as_str()]),
            envelope_json_open("Gas", 0, 0, 0, &[])
        ),
        &format!(
            r#"{{"{bank_id}":{bank}}}"#,
            bank_id = bank_id,
            bank = r#"{"type":"bank","date":"2024-02-01","description":"Store run","amount_minor":-1000,"note":null,"allocations":{"groceries":{"amount_minor":-1000,"assigned_by":null,"assigned_at":null}}}"#
        ),
        "[]",
    );
    let mut acc = open_ok(&dir, &json);
    assert_clean(&acc);

    acc.rename_envelope("groceries", "Food").expect("rename");
    assert_clean(&acc);
    // Id unchanged; name updated; allocation still resolves.
    let vopes = acc.get_portfolio().view_vopes();
    assert!(vopes.contains_key("groceries"));
    assert_eq!(vopes["groceries"].name, "Food");
    let rows = acc.envelope_history("groceries").expect("history");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].balance_after, Money::from_minor_units(-1000));

    // Runtime transfer INTO the renamed envelope: the receiving side's
    // counterparty shows the NEW name.
    let now = chrono::Utc::now();
    acc.transfer_between_envelopes(
        "gas",
        "groceries",
        Money::from_minor_units(700),
        None,
        None,
        now,
    )
    .expect("transfer");
    let food_rows = acc.envelope_history("groceries").expect("history");
    let last = food_rows.last().expect("rows");
    assert_eq!(last.counterparty.as_deref(), Some("Gas"));
    let gas_rows = acc.envelope_history("gas").expect("history");
    assert_eq!(
        gas_rows.last().expect("rows").counterparty.as_deref(),
        Some("Food")
    );
    assert_clean(&acc);
}

#[test]
fn rename_errors_leave_json_byte_identical() {
    let dir = temp_dir("rename_errors");
    let mut acc = empty_account(&dir);
    acc.add_envelope("Groceries", Money::ZERO).expect("add");
    acc.add_envelope("Gas", Money::ZERO).expect("add");
    let before = serialize(&acc);

    let err = acc
        .rename_envelope("nope", "Whatever")
        .expect_err("unknown");
    assert_eq!(
        err,
        app::envelope::EnvelopeError::UnknownEnvelope("nope".to_string())
    );
    assert_eq!(serialize(&acc), before);

    let err = acc.rename_envelope("groceries", "  ").expect_err("empty");
    assert_eq!(err, app::envelope::EnvelopeError::EmptyName);
    assert_eq!(serialize(&acc), before);

    let err = acc.rename_envelope("groceries", "gas").expect_err("dup");
    assert_eq!(
        err,
        app::envelope::EnvelopeError::DuplicateName("gas".to_string())
    );
    assert_eq!(serialize(&acc), before);

    let err = acc
        .rename_envelope(app::vope::IGNORE_BUCKET_ID, "X")
        .expect_err("ignore");
    assert_eq!(
        err,
        app::envelope::EnvelopeError::CannotModifyIgnore { action: "rename" }
    );
    assert_eq!(serialize(&acc), before);

    // Renaming to one's own name in a different case is allowed.
    acc.rename_envelope("groceries", "GROCERIES")
        .expect("own-name case change");
    assert_eq!(
        acc.get_portfolio().view_vopes()["groceries"].name,
        "GROCERIES"
    );
    assert_clean(&acc);
}

#[test]
fn set_envelope_budget_success_and_errors() {
    let dir = temp_dir("budget");
    let mut acc = empty_account(&dir);
    acc.add_envelope("Groceries", Money::from_minor_units(40000))
        .expect("add");
    acc.set_envelope_budget("groceries", Money::from_minor_units(45000))
        .expect("set");
    assert_eq!(
        acc.get_portfolio().view_vopes()["groceries"].budget,
        Money::from_minor_units(45000)
    );

    let before = serialize(&acc);
    let err = acc
        .set_envelope_budget("groceries", Money::from_minor_units(-1))
        .expect_err("negative");
    assert_eq!(err, app::envelope::EnvelopeError::NegativeBudget);
    assert_eq!(serialize(&acc), before);

    let err = acc
        .set_envelope_budget("nope", Money::ZERO)
        .expect_err("unknown");
    assert_eq!(
        err,
        app::envelope::EnvelopeError::UnknownEnvelope("nope".to_string())
    );
    assert_eq!(serialize(&acc), before);

    let err = acc
        .set_envelope_budget(app::vope::IGNORE_BUCKET_ID, Money::ZERO)
        .expect_err("ignore");
    assert_eq!(
        err,
        app::envelope::EnvelopeError::CannotModifyIgnore {
            action: "set the budget of"
        }
    );
    assert_eq!(serialize(&acc), before);
    assert_clean(&acc);
}

#[test]
fn remove_requires_empty_and_clears_undo_stack() {
    let dir = temp_dir("remove");
    let mut acc = empty_account(&dir);
    acc.add_envelope("Groceries", Money::ZERO).expect("add");
    acc.add_envelope("Gas", Money::ZERO).expect("add");
    acc.add_envelope("Misc", Money::ZERO).expect("add");
    let now = chrono::Utc::now();
    // A transfer creates an undo entry and non-zero balances/indexes.
    acc.transfer_between_envelopes(
        "groceries",
        "gas",
        Money::from_minor_units(1000),
        None,
        None,
        now,
    )
    .expect("transfer");
    assert!(!acc.get_portfolio().view_undo_stack().is_empty());

    let before = serialize(&acc);
    let err = acc.remove_envelope("groceries").expect_err("not empty");
    assert_eq!(err, app::envelope::EnvelopeError::NotEmpty);
    assert_eq!(serialize(&acc), before);

    // Move the money back; Groceries is empty again but still has history
    // rows -> still NotEmpty.
    acc.transfer_between_envelopes(
        "gas",
        "groceries",
        Money::from_minor_units(1000),
        None,
        None,
        now,
    )
    .expect("transfer back");
    let err = acc
        .remove_envelope("groceries")
        .expect_err("has transactions");
    assert_eq!(err, app::envelope::EnvelopeError::NotEmpty);

    // Misc has no transactions and zero balance: removable, and the whole
    // undo stack is cleared. The remaining envelopes keep their order.
    acc.remove_envelope("misc").expect("remove Misc");
    assert!(acc.get_portfolio().view_undo_stack().is_empty());
    let keys: Vec<&String> = acc.get_portfolio().view_vopes().keys().collect();
    assert_eq!(keys, vec![&"groceries".to_string(), &"gas".to_string()]);
    assert_clean(&acc);

    // Unknown id and Ignore bucket refusals.
    let before = serialize(&acc);
    let err = acc.remove_envelope("nope").expect_err("unknown");
    assert_eq!(
        err,
        app::envelope::EnvelopeError::UnknownEnvelope("nope".to_string())
    );
    assert_eq!(serialize(&acc), before);
    let err = acc
        .remove_envelope(app::vope::IGNORE_BUCKET_ID)
        .expect_err("ignore");
    assert_eq!(
        err,
        app::envelope::EnvelopeError::CannotModifyIgnore { action: "delete" }
    );
    assert_eq!(serialize(&acc), before);
}

#[test]
fn remove_after_assign_unassign_leaves_clean_account() {
    let dir = temp_dir("remove_runtime");
    let mut acc = empty_account(&dir);
    acc.add_envelope("Groceries", Money::ZERO).expect("add");
    acc.add_envelope("Gas", Money::ZERO).expect("add");
    // Import a real fixture CSV so there is a pending transaction.
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/bank_sample.csv");
    let report = acc.import_csv_files(&[fixture], &app::import::ImportOptions::default());
    assert_eq!(report.totals.imported, 4);
    let tx_id = acc.pending_ids().first().cloned().expect("pending tx");
    let now = chrono::Utc::now();
    acc.assign_transaction_v2(
        &tx_id,
        app::assign::AssignSpec::Even(vec!["groceries".to_string()]),
        None,
        None,
        now,
    )
    .expect("assign");
    assert!(!acc.get_portfolio().view_undo_stack().is_empty());
    acc.unassign_transaction(&tx_id, None, now)
        .expect("unassign");
    // Groceries is empty again: removable; the undo stack is cleared.
    acc.remove_envelope("groceries").expect("remove");
    assert!(acc.get_portfolio().view_undo_stack().is_empty());
    assert_clean(&acc);
}

#[test]
fn set_account_name_rules() {
    let dir = temp_dir("acc_name");
    let mut acc = empty_account(&dir);
    let before = serialize(&acc);

    let err = acc.set_account_name("   ").expect_err("empty");
    assert_eq!(err, app::envelope::EnvelopeError::EmptyName);
    assert_eq!(serialize(&acc), before);
    assert_eq!(acc.get_name(), "Test Account");

    let err = acc.set_account_name(&"x".repeat(81)).expect_err("too long");
    assert_eq!(
        err,
        app::envelope::EnvelopeError::NameTooLong { len: 81, max: 80 }
    );
    assert_eq!(serialize(&acc), before);

    acc.set_account_name("  My  Account  ").expect("set");
    assert_eq!(acc.get_name(), "My  Account");
    acc.set_account_name(&"y".repeat(80))
        .expect("exactly 80 ok");
    assert_clean(&acc);
}

#[test]
fn envelope_ops_round_trip_through_save_and_open() {
    let dir = temp_dir("round_trip");
    let path = dir.join("acc.json");
    let mut acc = empty_account(&dir);
    let id = acc
        .add_envelope("Savings", Money::from_minor_units(10000))
        .expect("add");
    acc.rename_envelope(&id, "Emergency Fund").expect("rename");
    acc.set_envelope_budget(&id, Money::from_minor_units(12000))
        .expect("budget");
    acc.set_account_name("Shared").expect("account name");
    acc.save().expect("save");

    let reopened = Account::open(path).expect("reopen");
    assert_eq!(reopened.get_name(), "Shared");
    let vopes = reopened.get_portfolio().view_vopes();
    assert_eq!(vopes[&id].name, "Emergency Fund");
    assert_eq!(vopes[&id].budget, Money::from_minor_units(12000));
    assert_eq!(vopes[&id].actual_amount, Money::ZERO);
    assert_clean(&reopened);
}

#[test]
fn history_errors_unchanged() {
    let dir = temp_dir("history_errors");
    let acc = empty_account(&dir);
    match acc.get_portfolio().envelope_history("nope") {
        Err(HistoryError::UnknownEnvelope(id)) => assert_eq!(id, "nope"),
        other => panic!("expected UnknownEnvelope, got {other:?}"),
    }
    match acc.envelope_history(app::vope::IGNORE_BUCKET_ID) {
        Err(HistoryError::UnknownEnvelope(_)) => {}
        other => panic!("expected UnknownEnvelope for ignore bucket, got {other:?}"),
    }
    assert_eq!(HistoryKind::Bank.to_string(), "bank");
}
