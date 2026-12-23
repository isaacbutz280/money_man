//! Phase 8 tests. Step 1: the budget-share assignment (`AssignSpec::ByBudget`),
//! the pure `preview_budget_shares` / `budget_percent_tenths` helpers, and
//! the all-or-nothing guarantees around the new errors (byte-identical JSON
//! on every refused operation), and step 3: the wire-format transaction order
//! (sorted ascending by date, ties by id) with unchanged in-memory behaviour.

use app::assign::{self, AssignError, AssignSpec};
use app::money::Money;
use app::transaction::Transaction;
use app::{Account, AccountError};
use chrono::{DateTime, NaiveDate, TimeZone, Utc};
use std::path::{Path, PathBuf};

// ---- helpers (adapted from app/tests/phase6a.rs / phase6c.rs) ------------

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "money_man_phase8_{}_{}_{}",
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

/// Account with envelopes `(name, budget_minor)` plus one pending imported
/// transaction of `amount` minor units. Returns the account and the
/// transaction id.
fn setup(dir: &Path, envelopes: &[(&str, i64)], amount: i64) -> (Account, String) {
    let mut acc = open_empty_account(dir);
    for (name, budget) in envelopes {
        acc.get_portfolio_mut()
            .add_vope(name, Money::from_minor_units(*budget))
            .expect("add envelope");
    }
    let line = format!("01/15/2024,STORE,{}", csv_amount(amount));
    let ids = import_lines(&mut acc, dir, "tx.csv", &[&line]);
    assert_eq!(ids.len(), 1, "import must yield exactly one transaction");
    (acc, ids[0].clone())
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

fn by_budget(ids: &[&str]) -> AssignSpec {
    AssignSpec::ByBudget(ids.iter().map(|id| id.to_string()).collect())
}

fn shares_minor(shares: &[(String, Money)]) -> Vec<i64> {
    shares.iter().map(|(_, m)| m.minor_units()).collect()
}

// ---- the worked examples ---------------------------------------------------

#[test]
fn budget_share_500_300_200_on_100() {
    let dir = temp_dir("ex_500_300_200");
    let (mut acc, tx) = setup(
        &dir,
        &[("mortgate", 50000), ("gas", 30000), ("ring", 20000)],
        10000,
    );
    let outcome = acc
        .assign_transaction_v2(
            &tx,
            by_budget(&["mortgate", "gas", "ring"]),
            None,
            None,
            fixed_now(),
        )
        .expect("budget-share assign must succeed");
    // Id order: gas (30%), mortgate (50%), ring (20%).
    assert_eq!(
        shares_minor(&outcome.allocations),
        vec![3000, 5000, 2000],
        "50/30/20 budgets on $100.00 must yield $30/$50/$20"
    );
    assert_clean(&acc);
}

#[test]
fn budget_share_300_200_on_100() {
    let dir = temp_dir("ex_300_200");
    let (mut acc, tx) = setup(&dir, &[("mortgate", 30000), ("gas", 20000)], 10000);
    let outcome = acc
        .assign_transaction_v2(
            &tx,
            by_budget(&["mortgate", "gas"]),
            None,
            None,
            fixed_now(),
        )
        .expect("budget-share assign must succeed");
    // Id order: gas (40%), mortgate (60%).
    assert_eq!(shares_minor(&outcome.allocations), vec![4000, 6000]);
    assert_clean(&acc);
}

#[test]
fn budget_share_500_0_on_100() {
    let dir = temp_dir("ex_500_0");
    let (mut acc, tx) = setup(&dir, &[("mortgate", 50000), ("gas", 0)], 10000);
    let outcome = acc
        .assign_transaction_v2(
            &tx,
            by_budget(&["mortgate", "gas"]),
            None,
            None,
            fixed_now(),
        )
        .expect("budget-share assign must succeed");
    // gas has no budget, so it must receive nothing. Id order: gas, mortgate.
    assert_eq!(shares_minor(&outcome.allocations), vec![0, 10000]);
    assert_clean(&acc);
}

#[test]
fn budget_share_negative_amount() {
    let dir = temp_dir("neg_amount");
    let (mut acc, tx) = setup(
        &dir,
        &[("mortgate", 50000), ("gas", 30000), ("ring", 20000)],
        -10000,
    );
    let outcome = acc
        .assign_transaction_v2(
            &tx,
            by_budget(&["mortgate", "gas", "ring"]),
            None,
            None,
            fixed_now(),
        )
        .expect("negative budget-share assign must succeed");
    assert_eq!(
        shares_minor(&outcome.allocations),
        vec![-3000, -5000, -2000]
    );
    assert_clean(&acc);
}

#[test]
fn budget_share_cent_over_500_0() {
    let dir = temp_dir("cent_500_0");
    let (mut acc, tx) = setup(&dir, &[("rich", 50000), ("broke", 0)], 1);
    let outcome = acc
        .assign_transaction_v2(&tx, by_budget(&["rich", "broke"]), None, None, fixed_now())
        .expect("cent split must succeed");
    // The single cent must go to the budgeted envelope, never the zero one.
    // Id order: broke (zero budget), rich.
    assert_eq!(shares_minor(&outcome.allocations), vec![0, 1]);
    assert_clean(&acc);
}

#[test]
fn budget_share_three_equal_on_10_id_order() {
    let dir = temp_dir("three_equal");
    let (mut acc, tx) = setup(
        &dir,
        &[("alpha", 10000), ("beta", 10000), ("gamma", 10000)],
        1000,
    );
    let outcome = acc
        .assign_transaction_v2(
            &tx,
            by_budget(&["gamma", "alpha", "beta"]),
            None,
            None,
            fixed_now(),
        )
        .expect("equal-budget split must succeed");
    // $10.00 over three equal budgets: 334/333/333, tie broken by id order.
    assert_eq!(
        shares_minor(&outcome.allocations),
        vec![334, 333, 333],
        "alpha (earliest id) must receive the leftover cent"
    );
    assert_clean(&acc);
}

// ---- refused operations: byte-identical JSON -------------------------------

#[test]
fn budget_share_all_zero_refused_json_identical() {
    let dir = temp_dir("all_zero");
    let (mut acc, tx) = setup(&dir, &[("a", 0), ("b", 0)], 10000);
    let before = serialize(&acc);
    let err = acc
        .assign_transaction_v2(&tx, by_budget(&["a", "b"]), None, None, fixed_now())
        .expect_err("all-zero budgets must be refused");
    assert_eq!(err, AssignError::NoBudget);
    assert_eq!(
        serialize(&acc),
        before,
        "refused op must not mutate the account"
    );
    // The transaction is still pending.
    assert_eq!(acc.pending_ids(), &[tx.as_str()]);
}

#[test]
fn budget_share_negative_budget_refused_json_identical() {
    let dir = temp_dir("neg_budget");
    let (mut acc, tx) = setup(&dir, &[("ok", 50000), ("neg", -10000)], 10000);
    let before = serialize(&acc);
    let err = acc
        .assign_transaction_v2(&tx, by_budget(&["ok", "neg"]), None, None, fixed_now())
        .expect_err("negative budget must be refused");
    assert_eq!(err, AssignError::InvalidBudget("neg".to_string()));
    assert_eq!(
        serialize(&acc),
        before,
        "refused op must not mutate the account"
    );
}

#[test]
fn budget_share_unknown_envelope_refused_json_identical() {
    let dir = temp_dir("unknown_env");
    let (mut acc, tx) = setup(&dir, &[("a", 50000)], 10000);
    let before = serialize(&acc);
    let err = acc
        .assign_transaction_v2(&tx, by_budget(&["a", "nope"]), None, None, fixed_now())
        .expect_err("unknown envelope must be refused");
    assert_eq!(err, AssignError::UnknownEnvelope("nope".to_string()));
    assert_eq!(
        serialize(&acc),
        before,
        "refused op must not mutate the account"
    );
}

#[test]
fn budget_share_duplicate_selection_refused_json_identical() {
    let dir = temp_dir("duplicate_sel");
    let (mut acc, tx) = setup(&dir, &[("a", 50000), ("b", 30000)], 10000);
    let before = serialize(&acc);
    let err = acc
        .assign_transaction_v2(&tx, by_budget(&["a", "a"]), None, None, fixed_now())
        .expect_err("duplicate selection must be refused");
    assert_eq!(
        err,
        AssignError::DuplicateEnvelopeInSelection("a".to_string())
    );
    assert_eq!(
        serialize(&acc),
        before,
        "refused op must not mutate the account"
    );
}

#[test]
fn budget_share_empty_selection_refused() {
    let dir = temp_dir("empty_sel");
    let (mut acc, tx) = setup(&dir, &[("a", 50000)], 10000);
    let err = acc
        .assign_transaction_v2(&tx, by_budget(&[]), None, None, fixed_now())
        .expect_err("empty selection must be refused");
    assert_eq!(err, AssignError::EmptySelection);
}

// ---- reassign, undo, durability --------------------------------------------

#[test]
fn budget_share_via_reassign_transaction() {
    let dir = temp_dir("reassign");
    let (mut acc, tx) = setup(
        &dir,
        &[("mortgate", 50000), ("gas", 30000), ("ring", 20000)],
        10000,
    );
    acc.assign_transaction_v2(
        &tx,
        by_budget(&["mortgate", "gas", "ring"]),
        None,
        None,
        fixed_now(),
    )
    .expect("first assign");
    // Reassign onto a different selection: only mortgate and ring, and the
    // budgets have changed, so the recorded allocations must reflect the
    // NEW budgets (allocations store amounts, computed at assignment time).
    acc.set_envelope_budget("gas", Money::from_minor_units(0))
        .expect("budget change");
    let outcome = acc
        .reassign_transaction(
            &tx,
            by_budget(&["mortgate", "ring"]),
            None,
            None,
            fixed_now(),
        )
        .expect("reassign must succeed");
    // mortgate 50000 / (50000 + 20000) = 5/7 -> 7143; ring 2/7 -> 2857.
    assert_eq!(shares_minor(&outcome.allocations), vec![7143, 2857]);
    assert_clean(&acc);
}

#[test]
fn budget_share_undo_restores_everything() {
    let dir = temp_dir("undo");
    let (mut acc, tx) = setup(&dir, &[("mortgate", 50000), ("gas", 30000)], 10000);
    let balances_before: Vec<i64> = acc
        .get_portfolio()
        .view_vopes()
        .iter()
        .map(|(_, e)| e.actual_amount.minor_units())
        .collect();
    acc.assign_transaction_v2(
        &tx,
        by_budget(&["mortgate", "gas"]),
        None,
        None,
        fixed_now(),
    )
    .expect("assign");
    acc.undo_last().expect("undo");
    let balances_after: Vec<i64> = acc
        .get_portfolio()
        .view_vopes()
        .iter()
        .map(|(_, e)| e.actual_amount.minor_units())
        .collect();
    assert_eq!(
        balances_before, balances_after,
        "undo must restore balances"
    );
    assert_eq!(
        acc.pending_ids(),
        &[tx.as_str()],
        "undo must re-pend the transaction"
    );
    // The transaction record is back to unallocated.
    match acc.get_transaction(&tx) {
        Some(Transaction::Bank(b)) => assert!(b.allocations.is_empty()),
        other => panic!("expected a bank transaction, got {other:?}"),
    }
    assert_clean(&acc);
}

#[test]
fn budget_share_is_clean_after_every_op() {
    let dir = temp_dir("clean");
    let (mut acc, tx) = setup(&dir, &[("a", 50000), ("b", 30000)], 10000);
    assert_clean(&acc);
    acc.assign_transaction_v2(&tx, by_budget(&["a", "b"]), None, None, fixed_now())
        .expect("assign");
    assert_clean(&acc);
    acc.undo_last().expect("undo");
    assert_clean(&acc);
    // A refused op must also leave the account clean (it must not mutate).
    let err = acc
        .assign_transaction_v2(&tx, by_budget(&["ghost"]), None, None, fixed_now())
        .expect_err("unknown envelope must be refused");
    assert_eq!(err, AssignError::UnknownEnvelope("ghost".to_string()));
    assert_clean(&acc);
}

#[test]
fn budget_change_after_assignment_keeps_allocations() {
    let dir = temp_dir("budget_change");
    let (mut acc, tx) = setup(
        &dir,
        &[("mortgate", 50000), ("gas", 30000), ("ring", 20000)],
        10000,
    );
    let outcome = acc
        .assign_transaction_v2(
            &tx,
            by_budget(&["mortgate", "gas", "ring"]),
            None,
            None,
            fixed_now(),
        )
        .expect("assign");
    let recorded: Vec<i64> = outcome
        .allocations
        .iter()
        .map(|(_, m)| m.minor_units())
        .collect();
    assert_eq!(recorded, vec![3000, 5000, 2000]);
    // Changing budgets afterwards must never alter the recorded allocations.
    acc.set_envelope_budget("mortgate", Money::from_minor_units(99999))
        .expect("budget change");
    acc.set_envelope_budget("gas", Money::from_minor_units(1))
        .expect("budget change");
    match acc.get_transaction(&tx) {
        Some(Transaction::Bank(b)) => {
            let amounts: Vec<i64> = ["gas", "mortgate", "ring"]
                .iter()
                .map(|id| {
                    b.allocations
                        .get(*id)
                        .expect("allocation")
                        .amount
                        .minor_units()
                })
                .collect();
            assert_eq!(
                amounts,
                vec![3000, 5000, 2000],
                "past allocations must not change"
            );
        }
        other => panic!("expected a bank transaction, got {other:?}"),
    }
    assert_clean(&acc);
}

// ---- pure helpers -----------------------------------------------------------

#[test]
fn preview_budget_shares_matches_account_path() {
    let envelopes = vec![
        ("mortgate".to_string(), Money::from_minor_units(50000)),
        ("gas".to_string(), Money::from_minor_units(30000)),
        ("ring".to_string(), Money::from_minor_units(20000)),
    ];
    let shares = assign::preview_budget_shares(&envelopes, Money::from_minor_units(10000))
        .expect("preview must succeed");
    assert_eq!(shares_minor(&shares), vec![3000, 5000, 2000]);
    // Selection validation mirrors the account path.
    let err = assign::preview_budget_shares(&[], Money::from_minor_units(100))
        .expect_err("empty must fail");
    assert_eq!(err, AssignError::EmptySelection);
    // A single envelope is fine; duplicated ids are not.
    let single = assign::preview_budget_shares(
        &[("a".to_string(), Money::from_minor_units(100))],
        Money::from_minor_units(100),
    )
    .expect("single-envelope preview must succeed");
    assert_eq!(shares_minor(&single), vec![100]);
    let err = assign::preview_budget_shares(
        &[
            ("a".to_string(), Money::ZERO),
            ("a".to_string(), Money::ZERO),
        ],
        Money::from_minor_units(100),
    )
    .expect_err("duplicate ids must fail");
    assert_eq!(
        err,
        AssignError::DuplicateEnvelopeInSelection("a".to_string())
    );
    // Zero total budget.
    let err = assign::preview_budget_shares(
        &[
            ("a".to_string(), Money::ZERO),
            ("b".to_string(), Money::ZERO),
        ],
        Money::from_minor_units(100),
    )
    .expect_err("all-zero budgets must fail");
    assert_eq!(err, AssignError::NoBudget);
    // Negative budget.
    let err = assign::preview_budget_shares(
        &[
            ("a".to_string(), Money::from_minor_units(-1)),
            ("b".to_string(), Money::from_minor_units(5)),
        ],
        Money::from_minor_units(100),
    )
    .expect_err("negative budget must fail");
    assert_eq!(err, AssignError::InvalidBudget("a".to_string()));
}

#[test]
fn budget_percent_tenths_rounding() {
    let m = Money::from_minor_units;
    // Zero total -> None.
    assert_eq!(assign::budget_percent_tenths(m(500), m(0)), None);
    // Exact tenths.
    assert_eq!(assign::budget_percent_tenths(m(0), m(100)), Some(0));
    assert_eq!(assign::budget_percent_tenths(m(1), m(200)), Some(5));
    assert_eq!(assign::budget_percent_tenths(m(1), m(2)), Some(500));
    assert_eq!(assign::budget_percent_tenths(m(5), m(5)), Some(1000));
    assert_eq!(assign::budget_percent_tenths(m(1), m(3)), Some(333));
    // Half-up rounding: 0.5 tenths rounds up to 1.
    assert_eq!(assign::budget_percent_tenths(m(1), m(2000)), Some(1));
    // A negative budget clamps to zero.
    assert_eq!(assign::budget_percent_tenths(m(-5), m(100)), Some(0));
}

#[test]
fn budget_share_error_display_strings() {
    assert_eq!(
        AssignError::NoBudget.to_string(),
        "None of the selected envelopes has a budget, so a budget-share split is not possible"
    );
    assert_eq!(
        AssignError::InvalidBudget("gas".to_string()).to_string(),
        "envelope \"gas\" has a negative budget"
    );
}

// ---- phase 8 step 3: sorted transaction serialization ----------------------

/// Test-only ordered visitor: deserializes a JSON object's keys in wire
/// order. (serde_json's default `Map` is a `BTreeMap`, which would hide the
/// entry order this step needs to verify; the visitor records keys while
/// skipping values.)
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

/// Fingerprint id for a hand-written transaction (same rule as import).
fn tx_key(date: &str, desc: &str, amount_minor: i64) -> String {
    let d = NaiveDate::parse_from_str(date, "%Y-%m-%d").expect("valid date");
    app::fingerprint::transaction_id(d, desc, Money::from_minor_units(amount_minor))
}

/// Builds a clean account with one envelope and bank transactions imported
/// in the given (MM/DD/YYYY date, description, amount) order, each assigned
/// evenly to the envelope. Returns the account and the ids in import order.
fn mixed_date_account(dir: &Path, entries: &[(&str, &str, i64)]) -> (Account, Vec<String>) {
    let mut acc = open_empty_account(dir);
    acc.get_portfolio_mut()
        .add_vope("groceries", Money::from_minor_units(100000))
        .expect("add envelope");
    let envelope_id = acc
        .get_portfolio()
        .view_vopes()
        .keys()
        .next()
        .cloned()
        .expect("envelope id");
    let lines: Vec<String> = entries
        .iter()
        .map(|(d, desc, amt)| format!("{d},{desc},{}", csv_amount(*amt)))
        .collect();
    let refs: Vec<&str> = lines.iter().map(|s| s.as_str()).collect();
    let ids = import_lines(&mut acc, dir, "mixed.csv", &refs);
    assert_eq!(ids.len(), entries.len(), "import must yield one id per row");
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

/// Expected wire order for a set of ids: ascending by date, ties by id.
fn expected_wire_order(acc: &Account, ids: &[String]) -> Vec<String> {
    let mut pairs: Vec<(NaiveDate, String)> = ids
        .iter()
        .map(|id| (acc.get_transaction(id).expect("tx").date(), id.clone()))
        .collect();
    pairs.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    pairs.into_iter().map(|(_, id)| id).collect()
}

#[test]
fn transactions_serialize_sorted_by_date_then_id() {
    let dir = temp_dir("sorted_wire");
    // Mixed dates, imported out of date order; two share 02/01 (id tiebreak).
    let (acc, ids) = mixed_date_account(
        &dir,
        &[
            ("03/01/2024", "March buy", -3000),
            ("01/15/2024", "January buy", -1000),
            ("02/01/2024", "February buy", -2000),
            ("02/01/2024", "Another Feb", -2000),
        ],
    );
    assert_clean(&acc);
    let wire = wire_tx_order(&serialize(&acc));
    assert_eq!(wire, expected_wire_order(&acc, &ids));
    // Non-decreasing dates, and the same-date pair ordered by id.
    let dates: Vec<NaiveDate> = wire
        .iter()
        .map(|id| acc.get_transaction(id).expect("tx").date())
        .collect();
    let mut sorted_dates = dates.clone();
    sorted_dates.sort();
    assert_eq!(dates, sorted_dates, "wire dates must be non-decreasing");
    let feb: Vec<&String> = wire
        .iter()
        .filter(|id| {
            acc.get_transaction(id).expect("tx").date()
                == NaiveDate::parse_from_str("2024-02-01", "%Y-%m-%d").expect("date")
        })
        .collect();
    let mut feb_sorted = feb.clone();
    feb_sorted.sort();
    assert_eq!(feb, feb_sorted, "same-date entries ordered by id");
}

#[test]
fn save_open_save_is_byte_identical() {
    let dir = temp_dir("byte_identical");
    let (mut acc, _ids) = mixed_date_account(
        &dir,
        &[
            ("03/01/2024", "March buy", -3000),
            ("01/15/2024", "January buy", -1000),
            ("02/01/2024", "February buy", -2000),
        ],
    );
    let path = dir.join("acc_v2.json");
    acc.save_as(&path).expect("save");
    let bytes1 = std::fs::read(&path).expect("read");
    let mut reopened = Account::open(path.clone()).expect("open");
    reopened.save_as(&path).expect("re-save");
    let bytes2 = std::fs::read(&path).expect("read again");
    assert_eq!(bytes1, bytes2, "save->open->save must be byte-identical");
}

#[test]
fn old_order_file_opens_and_rewrites_sorted() {
    let dir = temp_dir("old_order");
    // Hand-written file with the transactions object in a non-date order
    // (the pre-Phase-8 layout), plus everything validation requires.
    let entries: [(&str, &str, i64); 4] = [
        ("2024-03-01", "March buy", -3000),
        ("2024-01-15", "January buy", -1000),
        ("2024-02-01", "February buy", -2000),
        ("2024-02-01", "Another Feb", -2000),
    ];
    let ids: Vec<String> = entries
        .iter()
        .map(|(d, desc, a)| tx_key(d, desc, *a))
        .collect();
    let expected = expected_wire_order_from_pairs(&entries, &ids);
    // Source order: March, January, February, Another Feb (deliberately not
    // date order).
    let source_order = [0usize, 1, 2, 3];
    let tx_json: Vec<String> = source_order
        .iter()
        .map(|&i| {
            let (d, desc, a) = entries[i];
            format!(
                "\"{}\": {{\"type\": \"bank\", \"date\": \"{}\", \"description\": \"{}\", \"amount_minor\": {}, \"note\": null, \"allocations\": {{\"groceries\": {{\"amount_minor\": {}, \"assigned_by\": null, \"assigned_at\": null}}}}}}",
                ids[i], d, desc, a, a
            )
        })
        .collect();
    let id_list: Vec<String> = expected.iter().map(|i| format!("\"{i}\"")).collect();
    let env_json = format!(
        "\"groceries\": {{\"name\": \"Groceries\", \"budget_minor\": 100000, \"actual_amount_minor\": -8000, \"transaction_ids\": [{}]}}",
        id_list.join(", ")
    );
    let path = dir.join("old_order.json");
    std::fs::write(
        &path,
        v2_account_json(
            &format!("{{{}}}", env_json),
            &format!("{{{}}}", tx_json.join(", ")),
            "[]",
            "[]",
        ),
    )
    .expect("write old-order file");

    // The old-order file still opens (deserialization unchanged) ...
    let mut reopened = Account::open(path.clone()).expect("open old-order file");
    // ... and saving rewrites it in sorted order.
    reopened.save().expect("save");
    let new_json = String::from_utf8(std::fs::read(&path).expect("read")).expect("utf8");
    let wire = wire_tx_order(&new_json);
    assert_eq!(wire, expected, "rewritten file must be date-sorted");
    // Same entry set, layout identical apart from order.
    let mut wire_sorted = wire.clone();
    wire_sorted.sort();
    let mut expected_sorted = expected.clone();
    expected_sorted.sort();
    assert_eq!(wire_sorted, expected_sorted, "entry sets must match");
    assert_clean(&reopened);
}

/// Expected wire order computed from the raw entries (for hand-written files
/// that are not loaded into an [`Account`] first).
fn expected_wire_order_from_pairs(entries: &[(&str, &str, i64)], ids: &[String]) -> Vec<String> {
    let mut pairs: Vec<(NaiveDate, String)> = entries
        .iter()
        .zip(ids)
        .map(|((d, _, _), id)| {
            (
                NaiveDate::parse_from_str(d, "%Y-%m-%d").expect("date"),
                id.clone(),
            )
        })
        .collect();
    pairs.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    pairs.into_iter().map(|(_, id)| id).collect()
}

#[test]
fn serialization_layout_identical_apart_from_entry_order() {
    // Same data, different import (insertion) order -> identical bytes: the
    // in-memory BTreeMap canonicalizes and the wire order is date-sorted, so
    // insertion order never leaks into the layout.
    let dir_a = temp_dir("layout_a");
    let (acc_a, _) = mixed_date_account(
        &dir_a,
        &[
            ("03/01/2024", "March buy", -3000),
            ("01/15/2024", "January buy", -1000),
            ("02/01/2024", "February buy", -2000),
        ],
    );
    let dir_b = temp_dir("layout_b");
    let (acc_b, _) = mixed_date_account(
        &dir_b,
        &[
            ("02/01/2024", "February buy", -2000),
            ("03/01/2024", "March buy", -3000),
            ("01/15/2024", "January buy", -1000),
        ],
    );
    assert_eq!(
        serialize(&acc_a),
        serialize(&acc_b),
        "insertion order must not affect the serialized layout"
    );
    // And both files are date-sorted on the wire.
    let wire = wire_tx_order(&serialize(&acc_a));
    assert_eq!(
        wire,
        expected_wire_order(
            &acc_a,
            &acc_a
                .get_portfolio()
                .view_transactions()
                .keys()
                .cloned()
                .collect::<Vec<String>>()
        )
    );
}
