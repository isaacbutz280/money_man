//! Phase 3 tests: CSV import, pending queue, assignment.
//! All fixtures are sanitized; no test touches live account paths.

use std::path::{Path, PathBuf};

use app::import::{self, ImportError, ParsedCsv};
use app::money::Money;

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join(name)
}

// ---------------------------------------------------------------------------
// STEP 2: CSV parsing
// ---------------------------------------------------------------------------

#[test]
fn parse_bank_sample_fixture_rows_and_errors() {
    let parsed = import::parse_bank_csv_path(&fixture("bank_sample.csv"))
        .expect("fixture must be readable");

    // 8 data rows: 4 usable, 4 rejected.
    assert_eq!(parsed.rows.len(), 4, "rows: {:?}", parsed.rows);
    assert_eq!(parsed.errors.len(), 4, "errors: {:?}", parsed.errors);

    // Line numbers are 1-based with the header on line 1.
    let lines: Vec<u64> = parsed.rows.iter().map(|r| r.line).collect();
    assert_eq!(lines, vec![2, 3, 7, 8]);
    let err_lines: Vec<u64> = parsed.errors.iter().map(|e| e.line).collect();
    assert_eq!(err_lines, vec![4, 5, 6, 9]);

    // Row contents.
    assert_eq!(parsed.rows[0].description, "Local Market");
    assert_eq!(parsed.rows[0].amount.minor_units(), -2890);
    // `$1,422.51` style amount parses via strict Money::parse.
    assert_eq!(parsed.rows[1].description, "Paycheck Direct Deposit");
    assert_eq!(parsed.rows[1].amount.minor_units(), 142251);
    // Internal spaces preserved verbatim.
    assert_eq!(parsed.rows[2].description, "Extra    internal    spaces");
    assert_eq!(parsed.rows[2].amount.minor_units(), -150);
    assert_eq!(parsed.rows[3].description, "Coffee");
    assert_eq!(parsed.rows[3].amount.minor_units(), -475);

    // Error messages mention the problem kind.
    assert!(parsed.errors[0].message.contains("date"), "{:?}", parsed.errors[0]);
    assert!(parsed.errors[1].message.contains("amount"), "{:?}", parsed.errors[1]);
    assert!(parsed.errors[2].message.contains("3 columns"), "{:?}", parsed.errors[2]);
    assert!(parsed.errors[3].message.contains("description"), "{:?}", parsed.errors[3]);

    // A bad amount is NEVER coerced to zero: no row has a zero amount from
    // the bad rows (all zero-free usable rows keep their real amounts).
    assert!(parsed.rows.iter().all(|r| r.amount.minor_units() != 0));
}

#[test]
fn parse_bank_csv_empty_input_is_clean() {
    let parsed = import::parse_bank_csv(std::io::Cursor::new(b""));
    assert_eq!(parsed, ParsedCsv::default());
}

#[test]
fn parse_bank_csv_header_only_is_clean() {
    let parsed = import::parse_bank_csv(std::io::Cursor::new(b"Date,Description,Amount\n"));
    assert_eq!(parsed, ParsedCsv::default());
}

#[test]
fn parse_bank_csv_never_panics_on_junk() {
    let junk = b"not,a,csv\nat,all\n,,, \n\xff\xfe\n";
    let parsed = import::parse_bank_csv(std::io::Cursor::new(junk));
    // Every non-header line produced either a row or an error; nothing panicked.
    assert!(!parsed.rows.is_empty() || !parsed.errors.is_empty());
}

#[test]
fn parse_bank_csv_path_missing_file_is_top_level_err() {
    let missing = std::env::temp_dir().join("money_man_phase3_no_such_file.csv");
    let _ = std::fs::remove_file(&missing);
    let err = import::parse_bank_csv_path(&missing).expect_err("must fail");
    assert!(matches!(err, ImportError::UnreadableFile { .. }));
    // Display is implemented and mentions the path.
    assert!(err.to_string().contains("money_man_phase3_no_such_file.csv"));
}

#[test]
fn parse_bank_csv_path_directory_is_top_level_err() {
    let err = import::parse_bank_csv_path(&std::env::temp_dir()).expect_err("dir must fail");
    assert!(matches!(err, ImportError::UnreadableFile { .. }));
}

#[test]
fn parse_bank_csv_amount_variants_match_money_parse() {
    // Same grammar as Money::parse: $ before/after sign, commas, leading -.
    let csv_text = "Date,Description,Amount\n\
        01/01/2024,A,$-5.00\n\
        01/02/2024,B,\"- $1,234.56\"\n\
        01/03/2024,C,100\n\
        01/04/2024,D,0.01\n";
    let parsed = import::parse_bank_csv(std::io::Cursor::new(csv_text));
    assert_eq!(parsed.errors.len(), 0, "{:?}", parsed.errors);
    let units: Vec<i64> = parsed.rows.iter().map(|r| r.amount.minor_units()).collect();
    assert_eq!(units, vec![-500, -123456, 10000, 1]);
}

// ---------------------------------------------------------------------------
// STEP 3: import into the pending queue
// ---------------------------------------------------------------------------

use app::Account;

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "money_man_phase3_{}_{}_{}",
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

fn v2_account_json(envelopes: &str, transactions: &str, pending: &str) -> String {
    format!(
        r#"{{"schema_version":2,"name":"Test Account","date":"Today","users":{{}},"envelopes":{envelopes},"ignore":{{"id":"system:ignore","name":"Ignore","budget_minor":0,"actual_amount_minor":0,"transaction_ids":[],"allocations":[]}},"transactions":{transactions},"pending_transaction_ids":{pending},"undo_stack":[]}}"#
    )
}

/// Writes an empty v2 account into `dir` and opens it.
fn open_empty_account(dir: &Path) -> Account {
    let path = dir.join("acc.json");
    std::fs::write(&path, v2_account_json("{}", "{}", "[]")).expect("write account");
    Account::open(path).expect("open empty account")
}

fn assert_clean(acc: &Account) {
    let report = app::validation::validate_account(acc);
    assert!(
        report.is_clean(),
        "account must be validation-clean: {report}"
    );
}

#[test]
fn import_fixture_populates_pending_queue_and_is_clean() {
    let dir = temp_dir("import_basic");
    let mut acc = open_empty_account(&dir);
    let report = acc
        .import_csv(&fixture("bank_sample.csv"))
        .expect("import must succeed");

    assert_eq!(report.rows_read, 8);
    assert_eq!(report.imported, 4);
    assert_eq!(report.already_known, 0);
    assert_eq!(report.duplicate_in_file, 0);
    assert_eq!(report.row_errors.len(), 4);

    // Pending queue holds exactly the 4 imported ids.
    assert_eq!(acc.pending_ids().len(), 4);
    for id in acc.pending_ids() {
        assert!(acc.get_transaction(id).is_some(), "pending id {id} must exist");
    }
    assert_clean(&acc);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn import_same_csv_twice_second_import_is_all_already_known() {
    let dir = temp_dir("import_twice");
    let mut acc = open_empty_account(&dir);
    let first = acc
        .import_csv(&fixture("bank_sample.csv"))
        .expect("first import");
    assert_eq!(first.imported, 4);

    let second = acc
        .import_csv(&fixture("bank_sample.csv"))
        .expect("second import");
    assert_eq!(second.imported, 0);
    assert_eq!(second.already_known, 4);
    assert_eq!(second.duplicate_in_file, 0);
    assert_eq!(second.row_errors.len(), 4);
    assert_eq!(acc.pending_ids().len(), 4);
    assert_clean(&acc);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn import_counts_duplicates_within_the_file() {
    let dir = temp_dir("import_dupes");
    let mut acc = open_empty_account(&dir);
    let csv_text = "Date,Description,Amount\n\
        02/01/2024,Unique A,-1.00\n\
        02/02/2024,Unique B,-2.00\n\
        02/01/2024,Unique A,-1.00\n";
    let path = dir.join("dupes.csv");
    std::fs::write(&path, csv_text).expect("write csv");

    let report = acc.import_csv(&path).expect("import");
    assert_eq!(report.rows_read, 3);
    assert_eq!(report.imported, 2);
    assert_eq!(report.duplicate_in_file, 1);
    assert_eq!(report.already_known, 0);
    assert_eq!(acc.pending_ids().len(), 2);
    assert_clean(&acc);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn pending_queue_is_oldest_first_by_date_then_id() {
    let dir = temp_dir("import_order");
    let mut acc = open_empty_account(&dir);
    // Rows deliberately out of chronological order; two share a date.
    let csv_text = "Date,Description,Amount\n\
        03/01/2024,Newest,-9.00\n\
        01/01/2024,Oldest,-1.00\n\
        02/01/2024,Middle B,-5.00\n\
        02/01/2024,Middle A,-5.00\n";
    let path = dir.join("order.csv");
    std::fs::write(&path, csv_text).expect("write csv");
    acc.import_csv(&path).expect("import");

    let ids = acc.pending_ids();
    assert_eq!(ids.len(), 4);
    let dates: Vec<String> = ids
        .iter()
        .map(|id| acc.get_transaction(id).expect("exists").date().to_string())
        .collect();
    assert_eq!(dates, vec!["2024-01-01", "2024-02-01", "2024-02-01", "2024-03-01"]);
    // Same-date tie broken by id ascending.
    let middle: Vec<&String> = ids[1..3]
        .iter()
        .filter(|id| acc.get_transaction(id).unwrap().date().to_string() == "2024-02-01")
        .collect();
    assert!(middle[0] <= middle[1], "same-date ids must be id-ascending");
    assert_clean(&acc);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn pending_survives_save_and_open() {
    let dir = temp_dir("import_persist");
    let path = dir.join("acc.json");
    let mut acc = open_empty_account(&dir);
    acc.import_csv(&fixture("bank_sample.csv")).expect("import");
    let before: Vec<String> = acc.pending_ids().to_vec();
    acc.save().expect("save");

    let reopened = Account::open(path).expect("reopen");
    assert_eq!(reopened.pending_ids(), before.as_slice());
    for id in &before {
        assert!(reopened.get_transaction(id).is_some());
    }
    assert_clean(&reopened);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn import_csv_and_save_persists_pending_queue() {
    let dir = temp_dir("import_and_save");
    let path = dir.join("acc.json");
    let mut acc = open_empty_account(&dir);
    let csv_path = dir.join("rows.csv");
    std::fs::write(
        &csv_path,
        "Date,Description,Amount\n04/01/2024,Saved Row,-7.00\n",
    )
    .expect("write csv");

    let report = acc.import_csv_and_save(&csv_path).expect("import+save");
    assert_eq!(report.imported, 1);

    let reopened = Account::open(path).expect("reopen");
    assert_eq!(reopened.pending_ids().len(), 1);
    assert_clean(&reopened);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn previously_ignored_row_is_already_known_on_reimport() {
    let dir = temp_dir("import_ignored");
    // Account that already holds one transaction in the Ignore bucket.
    let date = chrono::NaiveDate::from_ymd_opt(2024, 6, 1).expect("date");
    let amount = Money::from_minor_units(-300);
    let id = app::fingerprint::transaction_id(date, "Already Ignored", amount);
    let tx = format!(
        "\"{id}\":{}",
        bank_tx_json("2024-06-01", "Already Ignored", -300, "{}")
    );
    let ignore = format!(
        r#"{{"id":"system:ignore","name":"Ignore","budget_minor":0,"actual_amount_minor":-300,"transaction_ids":[{id:?}],"allocations":[{{"transaction_id":{id:?},"amount_minor":-300}}]}}"#
    );
    let path = dir.join("acc.json");
    std::fs::write(
        &path,
        format!(
            r#"{{"schema_version":2,"name":"Test Account","date":"Today","users":{{}},"envelopes":{{}},"ignore":{ignore},"transactions":{{{tx}}},"pending_transaction_ids":[],"undo_stack":[]}}"#
        ),
    )
    .expect("write account");
    let mut acc = Account::open(path).expect("open");
    assert_clean(&acc);

    // A CSV row with identical content must be recognized as already known.
    let csv_text = "Date,Description,Amount\n06/01/2024,Already Ignored,-3.00\n";
    let csv_path = dir.join("ignore_me.csv");
    std::fs::write(&csv_path, csv_text).expect("write csv");
    let report = acc.import_csv(&csv_path).expect("import");
    assert_eq!(report.imported, 0);
    assert_eq!(report.already_known, 1);
    assert_eq!(acc.pending_ids().len(), 0);
    assert_clean(&acc);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn row_errors_do_not_block_valid_rows() {
    let dir = temp_dir("import_errors");
    let mut acc = open_empty_account(&dir);
    let report = acc
        .import_csv(&fixture("bank_sample.csv"))
        .expect("import");
    // 4 bad rows did not prevent the 4 good rows from importing.
    assert_eq!(report.row_errors.len(), 4);
    assert_eq!(report.imported, 4);
    assert_eq!(acc.pending_ids().len(), 4);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn import_missing_file_is_top_level_err() {
    let dir = temp_dir("import_missing");
    let mut acc = open_empty_account(&dir);
    let missing = dir.join("no_such_file.csv");
    let err = acc.import_csv(&missing).expect_err("must fail");
    assert!(matches!(err, app::import::ImportError::UnreadableFile { .. }));
    assert_eq!(acc.pending_ids().len(), 0);
    let _ = std::fs::remove_dir_all(&dir);
}

fn bank_tx_json(date: &str, desc: &str, amount_minor: i64, allocations: &str) -> String {
    format!(
        r#"{{"type":"bank","date":"{date}","description":"{desc}","amount_minor":{amount},"note":null,"allocations":{allocations}}}"#,
        date = date,
        desc = desc,
        amount = amount_minor,
        allocations = allocations
    )
}

#[test]
fn validation_errors_on_unallocated_non_pending_transaction() {
    let dir = temp_dir("val_unallocated");
    let date = chrono::NaiveDate::from_ymd_opt(2024, 1, 15).expect("date");
    let amount = Money::from_minor_units(-100);
    let id = app::fingerprint::transaction_id(date, "Orphan Record", amount);
    let tx = format!(
        "\"{id}\":{}",
        bank_tx_json("2024-01-15", "Orphan Record", -100, "{}")
    );
    let path = dir.join("acc.json");
    std::fs::write(&path, v2_account_json("{}", &format!("{{{tx}}}"), "[]"))
        .expect("write account");
    let err = Account::open(path).expect_err("unallocated tx must be refused");
    assert!(
        err.to_string().contains("transaction_unallocated"),
        "unexpected error: {err}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn validation_errors_on_pending_transaction_with_allocations() {
    let dir = temp_dir("val_pending_allocated");
    let date = chrono::NaiveDate::from_ymd_opt(2024, 1, 15).expect("date");
    let id = app::fingerprint::transaction_id(date, "Half Assigned", Money::from_minor_units(-200));
    let tx = format!(
        "\"{id}\":{}",
        bank_tx_json(
            "2024-01-15",
            "Half Assigned",
            -200,
            r#"{"groceries":{"amount_minor":-200,"assigned_by":null,"assigned_at":null}}"#
        )
    );
    let envelopes = r#"{"groceries":{"name":"Groceries","budget_minor":0,"actual_amount_minor":-200,"transaction_ids":["ID"]}}"#;
    let path = dir.join("acc.json");
    // Envelope references "ID" placeholder swapped below; build consistently.
    let tx_full = tx.replace("ID", &id);
    let envelopes = envelopes.replace("ID", &id);
    let pending = format!(r#"[{id:?}]"#);
    std::fs::write(
        &path,
        v2_account_json(&envelopes, &format!("{{{tx_full}}}"), &pending),
    )
    .expect("write account");
    let err = Account::open(path).expect_err("pending+allocated must be refused");
    assert!(
        err.to_string().contains("pending_transaction_allocated"),
        "unexpected error: {err}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn large_csv_import_and_save_completes() {
    let dir = temp_dir("import_large");
    let mut acc = open_empty_account(&dir);
    let mut csv_text = String::from("Date,Description,Amount\n");
    for i in 0..6000 {
        csv_text.push_str(&format!(
            "{:02}/{:02}/2024,Row {:05},-{}\n",
            (i % 12) + 1, // month 1..=12
            (i % 28) + 1, // day 1..=28 (valid for every month)
            i,
            (i % 500) + 1
        ));
    }
    let path = dir.join("big.csv");
    std::fs::write(&path, csv_text).expect("write csv");

    let report = acc.import_csv_and_save(&path).expect("import+save");
    assert_eq!(report.imported, 6000);
    assert_eq!(report.row_errors.len(), 0);
    assert_eq!(acc.pending_ids().len(), 6000);

    // Reopened file carries the whole queue.
    let reopened = Account::open(dir.join("acc.json")).expect("reopen");
    assert_eq!(reopened.pending_ids().len(), 6000);
    assert_clean(&reopened);
    let _ = std::fs::remove_dir_all(&dir);
}
