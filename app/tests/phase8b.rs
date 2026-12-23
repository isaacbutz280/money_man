//! Phase 8b tests: saved account files are pretty-printed (2-space indent)
//! again, while keeping the Phase 8 wire behaviour — `transactions` stay
//! sorted by date (ties by id), the JSON schema is unchanged, and minified
//! or pretty files on disk both open. Helpers are adapted from phase8.rs.

use app::assign::AssignSpec;
use app::money::Money;
use app::{Account, AccountError};
use chrono::{DateTime, NaiveDate, TimeZone, Utc};
use std::path::{Path, PathBuf};

// ---- helpers (adapted from app/tests/phase8.rs) ----------------------------

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "money_man_phase8b_{}_{}_{}",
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

/// v2 account JSON with caller-supplied `envelopes`, `transactions`,
/// `pending_transaction_ids` and `undo_stack`.
fn v2_account_json(envelopes: &str, transactions: &str, pending: &str, undo_stack: &str) -> String {
    format!(
        r#"{{"schema_version":2,"name":"Test Account","date":"Today","users":{{}},"envelopes":{envelopes},"ignore":{{"id":"system:ignore","name":"Ignore","budget_minor":0,"actual_amount_minor":0,"transaction_ids":[],"allocations":[]}},"transactions":{transactions},"pending_transaction_ids":{pending},"undo_stack":{undo_stack}}}"#
    )
}

fn write_and_open(dir: &Path, json: &str) -> Result<Account, AccountError> {
    let path = dir.join("acc.json");
    std::fs::write(&path, json).expect("write account");
    Account::open(path)
}

fn open_empty_account(dir: &Path) -> Account {
    write_and_open(dir, &v2_account_json("{}", "{}", "[]", "[]")).expect("open empty account")
}

fn import_lines(acc: &mut Account, dir: &Path, name: &str, lines: &[&str]) -> Vec<String> {
    let mut csv = String::from("Date,Description,Amount\n");
    for line in lines {
        csv.push_str(line);
        csv.push('\n');
    }
    let path = dir.join(name);
    std::fs::write(&path, csv).expect("write csv");
    acc.import_csv(&path).expect("import");
    acc.pending_ids().to_vec()
}

fn fixed_now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2024, 3, 1, 12, 0, 0).unwrap()
}

/// Formats minor units as a CSV amount string (e.g. `-4210` -> `-42.10`).
fn csv_amount(minor: i64) -> String {
    let sign = if minor < 0 { "-" } else { "" };
    let abs = minor.unsigned_abs();
    format!("{}{}.{:02}", sign, abs / 100, abs % 100)
}

fn assert_clean(acc: &Account) {
    let report = app::validation::validate_account(acc);
    assert!(
        report.is_clean(),
        "account must be validation-clean: {report}"
    );
}

/// Test-only ordered visitor: deserializes a JSON object's keys in wire
/// order (adapted from phase8.rs; works on pretty or minified input).
struct KeyOrder(Vec<String>);

impl<'de> serde::Deserialize<'de> for KeyOrder {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct Visitor;

        impl<'de> serde::de::Visitor<'de> for Visitor {
            type Value = KeyOrder;

            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("a JSON object")
            }

            fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
            where
                A: serde::de::MapAccess<'de>,
            {
                let mut keys = Vec::new();
                while let Some(key) = map.next_key::<String>()? {
                    keys.push(key);
                    let _ = map.next_value::<serde::de::IgnoredAny>()?;
                }
                Ok(KeyOrder(keys))
            }
        }

        deserializer.deserialize_map(Visitor)
    }
}

/// Probe struct: only `transactions` matters; serde ignores the rest.
#[derive(serde::Deserialize)]
struct TxOrderProbe {
    transactions: KeyOrder,
}

/// Reads the `transactions` object's keys from an account JSON in wire order.
fn wire_tx_order(json: &str) -> Vec<String> {
    let probe: TxOrderProbe = serde_json::from_str(json).expect("probe transaction order");
    probe.transactions.0
}

/// Expected wire order for a set of ids: ascending by date, ties by id.
fn expected_wire_order(acc: &Account, ids: &[String]) -> Vec<String> {
    let mut pairs: Vec<(NaiveDate, String)> = ids
        .iter()
        .map(|id| (acc.get_transaction(id).expect("tx").date(), id.clone()))
        .collect();
    pairs.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    pairs.into_iter().map(|(_, id)| id).collect()
}

/// Account with one envelope and 50 bank transactions on mixed dates
/// (some sharing a date), each assigned evenly to the envelope.
fn fifty_mixed_date_account(dir: &Path) -> (Account, Vec<String>) {
    let mut acc = open_empty_account(dir);
    acc.get_portfolio_mut()
        .add_vope("groceries", Money::from_minor_units(1_000_000))
        .expect("add envelope");
    let envelope_id = acc
        .get_portfolio()
        .view_vopes()
        .keys()
        .next()
        .cloned()
        .expect("envelope id");
    let mut lines = Vec::new();
    for i in 0..50 {
        let month = (i % 12) + 1;
        let day = (i % 28) + 1;
        let amount = -((i as i64) + 1) * 100;
        lines.push(format!(
            "{month:02}/{day:02}/2024,Mixed buy {i:02},{}",
            csv_amount(amount)
        ));
    }
    let refs: Vec<&str> = lines.iter().map(|s| s.as_str()).collect();
    let ids = import_lines(&mut acc, dir, "mixed50.csv", &refs);
    assert_eq!(ids.len(), 50, "import must yield one id per row");
    for id in &ids {
        acc.assign_transaction_v2(
            id,
            AssignSpec::Even(vec![envelope_id.clone()]),
            None,
            None,
            fixed_now(),
        )
        .expect("assign");
    }
    (acc, ids)
}

// ---- tests -----------------------------------------------------------------

#[test]
fn saved_file_is_pretty_printed() {
    let dir = temp_dir("pretty_50");
    let (mut acc, _ids) = fifty_mixed_date_account(&dir);
    assert_clean(&acc);
    let path = dir.join("acc_v2.json");
    acc.save_as(&path).expect("save");
    let text = std::fs::read_to_string(&path).expect("read saved file");
    // One minified line would give 1; a 2-space pretty file with 50
    // transactions is far past 100 lines.
    assert!(
        text.lines().count() > 100,
        "saved file must be pretty-printed, got {} lines",
        text.lines().count()
    );
    assert!(
        text.contains("\n  \"schema_version\""),
        "2-space indent expected"
    );
    assert!(text.contains("\"transactions\""), "schema unchanged");
}

#[test]
fn pretty_file_round_trips_equal() {
    let dir = temp_dir("round_trip");
    let (mut acc, _ids) = fifty_mixed_date_account(&dir);
    let path = dir.join("acc_v2.json");
    acc.save_as(&path).expect("save");
    let reopened = Account::open(path).expect("open pretty file");
    // Account has no PartialEq; every field except the runtime-only `path`
    // is serialized, so equal canonical JSON means equal accounts.
    let before = serde_json::to_string(&acc).expect("serialize original");
    let after = serde_json::to_string(&reopened).expect("serialize reopened");
    assert_eq!(before, after, "round-tripped account must be equal");
}

#[test]
fn save_open_save_is_byte_identical_and_pretty() {
    let dir = temp_dir("byte_identical_pretty");
    let (mut acc, _ids) = fifty_mixed_date_account(&dir);
    let path = dir.join("acc_v2.json");
    acc.save_as(&path).expect("save");
    let bytes1 = std::fs::read(&path).expect("read");
    let mut reopened = Account::open(path.clone()).expect("open");
    reopened.save().expect("save again");
    let bytes2 = std::fs::read(&path).expect("read again");
    assert_eq!(
        bytes1, bytes2,
        "save -> open -> save must be byte-identical"
    );
    assert!(
        String::from_utf8_lossy(&bytes1).lines().count() > 100,
        "re-saved file must stay pretty-printed"
    );
}

#[test]
fn pretty_file_keeps_sorted_transaction_order() {
    let dir = temp_dir("pretty_sorted");
    let (mut acc, ids) = fifty_mixed_date_account(&dir);
    let path = dir.join("acc_v2.json");
    acc.save_as(&path).expect("save");
    let text = std::fs::read_to_string(&path).expect("read saved file");
    let wire = wire_tx_order(&text);
    assert_eq!(
        wire,
        expected_wire_order(&acc, &ids),
        "transactions must stay sorted by date, ties by id"
    );
    // Sanity: mixed dates really are present (not all one date).
    let dates: Vec<NaiveDate> = wire
        .iter()
        .map(|id| acc.get_transaction(id).expect("tx").date())
        .collect();
    let mut sorted = dates.clone();
    sorted.sort();
    assert_eq!(dates, sorted, "wire dates must be non-decreasing");
    assert!(dates.len() > 12, "mixed-date fixture must span many dates");
}

#[test]
fn minified_file_opens_and_rewrites_pretty() {
    let dir = temp_dir("minified_rewrite");
    // Hand-written minified v2 file (the pre-8b save format) with one
    // assigned transaction.
    let id = app::fingerprint::transaction_id(
        NaiveDate::parse_from_str("2024-01-15", "%Y-%m-%d").expect("date"),
        "Hand written",
        Money::from_minor_units(-1000),
    );
    let envelope = format!(
        r#"{{"groceries":{{"name":"Groceries","budget_minor":50000,"actual_amount_minor":-1000,"transaction_ids":["{id}"],"allocations":{{}}}}}}"#
    );
    let transactions = format!(
        r#"{{"{id}":{{"type":"bank","date":"2024-01-15","description":"Hand written","amount_minor":-1000,"note":null,"allocations":{{"groceries":{{"amount_minor":-1000,"assigned_by":null,"assigned_at":null}}}}}}}}"#
    );
    // The transaction is already allocated, so it must NOT be pending.
    let mut acc = write_and_open(&dir, &v2_account_json(&envelope, &transactions, "[]", "[]"))
        .expect("open minified file");
    let path = dir.join("acc.json");
    // The file on disk is still the single minified line before saving.
    let on_disk = std::fs::read_to_string(&path).expect("read");
    assert_eq!(on_disk.lines().count(), 1, "input must be minified");
    acc.save().expect("save over the minified file");
    let text = std::fs::read_to_string(&path).expect("read rewritten file");
    assert!(
        text.lines().count() > 10,
        "next save must rewrite the file pretty-printed"
    );
    // The rewritten file must reopen to an equal account.
    let reopened = Account::open(path).expect("reopen rewritten file");
    let before = serde_json::to_string(&acc).expect("serialize");
    let after = serde_json::to_string(&reopened).expect("serialize reopened");
    assert_eq!(before, after, "rewrite must preserve the account");
    assert_eq!(
        wire_tx_order(&text),
        vec![id],
        "sorted wire order must survive the rewrite"
    );
}
