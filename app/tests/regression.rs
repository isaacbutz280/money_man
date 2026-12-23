//! Regression test suite — schema v2 (Phase 2).
//!
//! These tests cover the behaviours pinned in Phases 0/1 and the new
//! Phase 2 architecture (integer `Money`, canonical transaction records,
//! envelope references/allocations, the special Ignore bucket, the legacy
//! migration path, and structural validation).
//!
//! Safety rules (enforced throughout):
//! * The sanitized fixture in `app/tests/fixtures/` and temp dirs only —
//!   never the live account file.
//! * Every test that copies the fixture does so under
//!   `/tmp/moneyman_regression_<pid>_<tag>.json` and cleans up.
//! * Migration tests always migrate a temp *copy* to a separate temp
//!   destination and assert the source is untouched.
//!
//! Intentional behaviour changes vs. the Phase 0/1 suite (documented inline
//! with rationale at each site):
//! * `Dollar` (f32) is replaced by `Money` (integer minor units); tests that
//!   pinned the silent-zero coercion of unparseable input (briefing B12) are
//!   replaced by tests pinning rejection.
//! * `Transaction` identity is content-based (date + desc + amount), so the
//!   duplicate-transaction behaviour of v1 (copies stored per envelope) is
//!   replaced by one canonical record referenced by every envelope.
//! * The old `Portfolio` cached `budgeted`/`holdings` were refreshed by
//!   `calc_holdings()`; v2 derives both on demand, so the "stale holdings"
//!   bug (B11) cannot occur and its test is replaced by a derivation test.
//! * `Transfer` history entries and undo stacks do not exist in v2 (Phase 3);
//!   transfer tests pin the preserved Phase 1 semantics instead.

use app::legacy::{self, LegacyAccount};
use app::migration::{migrate_legacy_file, MigrationError, MigrationReport};
use app::money::{Money, MoneyError};
use app::transaction::Transaction;
use app::validation;
use app::Account;
use app::AccountError;
use chrono::NaiveDate;
use std::collections::hash_map::DefaultHasher;
use std::fs;
use std::hash::{Hash, Hasher};
use std::path::PathBuf;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Path to the sanitized legacy fixture (never a real account).
fn fixture_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/legacy_acc.json")
}

fn csv_fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

/// Writes unique temp CSV content and returns its path.
fn temp_csv(tag: &str, contents: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!(
        "moneyman_regression_{}_{}.csv",
        std::process::id(),
        tag
    ));
    fs::write(&p, contents).expect("write temp csv");
    p
}

fn date(y: i32, m: u32, d: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(y, m, d).unwrap()
}

/// Shorthand: money from integer minor units.
fn m(minor: i64) -> Money {
    Money::from_minor_units(minor)
}

/// A canonical-shaped transaction with an empty id (as a freshly parsed one).
fn tx(y: i32, mo: u32, d: u32, desc: &str, amount_minor: i64) -> Transaction {
    Transaction::new(
        date(y, mo, d),
        desc.to_string(),
        Money::from_minor_units(amount_minor),
    )
}

fn hash_of<T: Hash>(v: &T) -> u64 {
    let mut h = DefaultHasher::new();
    v.hash(&mut h);
    h.finish()
}

/// Copies the sanitized fixture to a unique temp file (source for migration
/// tests). Never touches the live account.
fn temp_account_copy(tag: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!(
        "moneyman_regression_{}_{}.json",
        std::process::id(),
        tag
    ));
    let _ = fs::remove_file(&p);
    fs::copy(fixture_path(), &p).expect("copy fixture");
    p
}

/// A unique temp destination path (no file created).
fn temp_dest(tag: impl AsRef<str>) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!(
        "moneyman_regression_{}_{}.json",
        std::process::id(),
        tag.as_ref()
    ));
    let _ = fs::remove_file(&p);
    p
}

/// Writes custom legacy JSON to a unique temp file and returns its path.
fn write_legacy_json(tag: &str, contents: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!(
        "moneyman_regression_{}_{}.json",
        std::process::id(),
        tag
    ));
    fs::write(&p, contents).expect("write legacy json");
    p
}

/// Deserializes the sanitized fixture as the legacy (unversioned) shape.
fn load_legacy_fixture() -> LegacyAccount {
    serde_json::from_str(&fs::read_to_string(fixture_path()).expect("read fixture")).unwrap()
}

/// Copies the fixture to a temp source, migrates it to a fresh temp
/// destination, and returns (source, destination, report).
fn migrate_fixture(tag: &str) -> (PathBuf, PathBuf, MigrationReport) {
    let src = temp_account_copy(tag);
    let dst = temp_dest(format!("{}_out", tag));
    let report = migrate_legacy_file(&src, &dst, false)
        .unwrap_or_else(|e| panic!("migrate_fixture({}) failed: {}", tag, e));
    (src, dst, report)
}

/// Migrates the fixture and opens the migrated file with the v2 reader.
/// Returns (account, destination path); the temp source is removed.
fn migrated_account(tag: &str) -> (Account, PathBuf) {
    let (src, dst, _report) = migrate_fixture(tag);
    let acc = Account::open(dst.clone())
        .unwrap_or_else(|e| panic!("migrated_account({}) open failed: {}", tag, e));
    let _ = fs::remove_file(&src);
    (acc, dst)
}

fn vope<'a>(acc: &'a Account, name: &str) -> &'a app::envelope::Envelope {
    acc.get_portfolio()
        .view_vopes()
        .values()
        .find(|v| v.name == name)
        .unwrap_or_else(|| panic!("no vope named {}", name))
}

/// Stable envelope id for the envelope with display name `name`.
fn env_id(acc: &Account, name: &str) -> String {
    acc.get_portfolio()
        .view_vopes()
        .iter()
        .find(|(_, v)| v.name == name)
        .unwrap_or_else(|| panic!("no vope named {}", name))
        .0
        .clone()
}

/// The allocation amount envelope `env_name` holds on canonical record
/// `tx_id` (Phase 2b: allocations live on the transaction side).
fn allocation_of(acc: &Account, env_name: &str, tx_id: &str) -> Money {
    let id = env_id(acc, env_name);
    match acc
        .get_portfolio()
        .view_transactions()
        .get(tx_id)
        .unwrap_or_else(|| panic!("no canonical record {:?}", tx_id))
    {
        Transaction::Bank(b) => b.allocations[&id].amount,
        _ => panic!("record {:?} is not a bank transaction", tx_id),
    }
}

/// Migrates the fixture, mutates the resulting v2 JSON with `mutate`, and
/// writes the mutated copy to a new temp file (for validation tests).
fn mutated_migrated_json(tag: &str, mutate: impl FnOnce(&mut serde_json::Value)) -> PathBuf {
    let (_src, dst, _report) = migrate_fixture(tag);
    let mut v: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&dst).expect("read migrated")).unwrap();
    mutate(&mut v);
    let p = temp_dest(format!("{}_mut", tag));
    fs::write(&p, serde_json::to_string(&v).unwrap()).unwrap();
    p
}

// ---------------------------------------------------------------------------
// 1. The legacy representation (read path only — migration never rewrites it)
// ---------------------------------------------------------------------------

#[test]
fn legacy_fixture_deserializes_into_legacy_representation() {
    let legacy = load_legacy_fixture();
    assert_eq!(legacy.name, "Fixture Account");
    assert_eq!(legacy.date, "Today");
    assert_eq!(legacy.path, PathBuf::from("/tmp/moneyman-fixture/acc.json"));

    let env = &legacy.port.envelopes;
    assert_eq!(env.len(), 4);
    assert_eq!(env[0].name, "Groceries");
    assert_eq!(env[0].budget.amount, 400.0);
    assert_eq!(env[0].actual_amount.amount, -98.54);
    assert_eq!(env[1].name, "Gas + Tolls");
    assert_eq!(env[1].budget.amount, 150.0);
    assert_eq!(env[1].actual_amount.amount, -114.15);
    assert_eq!(env[2].name, "Zero Budget");
    assert_eq!(env[3].name, "Savings");
    assert_eq!(env[3].actual_amount.amount, 1250.01);

    // Transactions are still raw pipe-delimited display strings in legacy.
    assert_eq!(
        env[0].transactions[0],
        "2023-01-05 | Fixture Market | $-42.10"
    );
    assert_eq!(env[0].transactions.len(), 4);

    // The ignore bucket uses the canonical v1 spelling in the fixture.
    assert_eq!(legacy.port.ignored.name, "Ignore");
    assert_eq!(legacy.port.ignored.transactions.len(), 3);

    assert_eq!(legacy.port.budgeted.amount, 750.0);
    assert_eq!(legacy.port.holdings.amount, 1037.32);
}

#[test]
fn legacy_transaction_parsing_accepts_the_pipe_format() {
    let t = legacy::parse_legacy_transaction("2023-01-12 | Split Vendor Co | $-30.00").unwrap();
    assert_eq!(t.date, date(2023, 1, 12));
    assert_eq!(t.desc, "Split Vendor Co");
    assert_eq!(t.amount, m(-3000));

    let t = legacy::parse_legacy_transaction("2023-01-08 | Fixture Fuel | $-55.75").unwrap();
    assert_eq!(t.amount, m(-5575));

    let t = legacy::parse_legacy_transaction("2023-02-01 | Paycheck | $1250.00").unwrap();
    assert_eq!(t.amount, m(125000));

    // Rejections (each becomes an "un-migratable record" warning in migration,
    // never a silent zero).
    assert!(legacy::parse_legacy_transaction("garbage").is_err());
    assert!(legacy::parse_legacy_transaction("2023-01-12 | Split | $-30").is_err());
    assert!(legacy::parse_legacy_transaction("13/45/2023 | Split | $-30.00").is_err());
    assert!(legacy::parse_legacy_transaction("2023-01-12 | Split | abc").is_err());
    // The legacy amount grammar TOLERATES more than two decimal places:
    // extra digits round half away from zero (the same policy as
    // `Money::from_f64_rounded`), never a silent zero. Pinned intentionally.
    assert_eq!(
        legacy::parse_legacy_transaction("2023-01-12 | Split | $-30.005")
            .unwrap()
            .amount,
        m(-3001)
    );
}

#[test]
fn legacy_amounts_are_read_as_f64_and_migrate_exactly() {
    // Phase 2b step 4: the legacy float wrapper reads amounts as f64 (never
    // f32). `123456.78` must migrate to exactly 12345678 minor units.
    let json = r#"{
        "port": {
            "envelopes": [{
                "name": "Big",
                "budget": {"amount": 123456.78},
                "actual_amount": {"amount": 123456.78},
                "transactions": []
            }],
            "ignored": {
                "name": "Ignore",
                "budget": {"amount": 0.0},
                "actual_amount": {"amount": 0.0},
                "transactions": []
            },
            "budgeted": {"amount": 123456.78},
            "holdings": {"amount": 123456.78}
        },
        "name": "Float Precision",
        "date": "Today",
        "path": ""
    }"#;
    let legacy: app::legacy::LegacyAccount = serde_json::from_str(json).unwrap();
    // Compile-time + runtime proof the field is f64, not f32.
    let _: f64 = legacy.port.envelopes[0].budget.amount;
    assert_eq!(legacy.port.envelopes[0].budget.amount, 123456.78_f64);
    assert_eq!(legacy.port.envelopes[0].actual_amount.amount, 123456.78_f64);

    let src = write_legacy_json("float_precision", json);
    let dst = temp_dest("float_precision_out");
    let report = app::migration::migrate_legacy_file(&src, &dst, false).unwrap();
    assert_eq!(report.allocation_discrepancy_count, 0);
    assert!(report.warnings.is_empty(), "{:?}", report.warnings);

    let acc = Account::open(dst.clone()).unwrap();
    let big = vope(&acc, "Big");
    assert_eq!(big.budget, m(12345678), "123456.78 -> exactly 12345678");
    assert_eq!(big.actual_amount, m(12345678));
    assert_eq!(acc.get_portfolio().view_holdings(), m(12345678));
    let _ = fs::remove_file(&src);
    let _ = fs::remove_file(&dst);
}

// ---------------------------------------------------------------------------
// 2. Schema versioning & the account file contract
// ---------------------------------------------------------------------------

#[test]
fn open_accepts_schema_v2() {
    let (acc, dst) = migrated_account("open_v2");
    assert_eq!(acc.schema_version(), app::SCHEMA_VERSION);
    assert_eq!(acc.schema_version(), 2);
    assert_eq!(acc.get_path(), dst.as_path());
    assert_eq!(acc.get_name(), "Fixture Account");
    assert_eq!(acc.get_date(), "Today");
}

#[test]
fn open_rejects_legacy_file_and_never_touches_it() {
    let p = temp_account_copy("open_legacy");
    let before = fs::read(&p).unwrap();
    let err = Account::open(p.clone()).unwrap_err();
    match &err {
        AccountError::LegacyRequiresMigration { path } => assert_eq!(path, &p),
        other => panic!("expected LegacyRequiresMigration, got {:?}", other),
    }
    // The error must point the user at the migration entry point.
    assert!(err.to_string().contains("migrate_legacy_file"));
    // Opening must NEVER rewrite a legacy file (no auto-migration).
    assert_eq!(
        fs::read(&p).unwrap(),
        before,
        "open() must not modify a legacy file"
    );
}

#[test]
fn open_rejects_future_and_older_schema_versions() {
    // A v2 file claiming a future version must be refused with a clear error.
    let (_src, dst, _report) = migrate_fixture("ver_future");
    let mut v: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&dst).unwrap()).unwrap();
    v["schema_version"] = serde_json::json!(99);
    let p_future = write_legacy_json("ver_future_file", &serde_json::to_string(&v).unwrap());
    match Account::open(p_future.clone()).unwrap_err() {
        AccountError::UnsupportedSchemaVersion {
            found, supported, ..
        } => {
            assert_eq!(found, 99);
            assert_eq!(supported, app::SCHEMA_VERSION as u64);
        }
        other => panic!("expected UnsupportedSchemaVersion, got {:?}", other),
    }
    assert!(Account::open(p_future)
        .unwrap_err()
        .to_string()
        .contains("upgrade"));

    // An older declared version (1) is also unsupported — it must be migrated.
    let (_src2, dst2, _r2) = migrate_fixture("ver_old");
    let mut v2: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&dst2).unwrap()).unwrap();
    v2["schema_version"] = serde_json::json!(1);
    let p_old = write_legacy_json("ver_old_file", &serde_json::to_string(&v2).unwrap());
    match Account::open(p_old).unwrap_err() {
        AccountError::UnsupportedSchemaVersion { found, .. } => assert_eq!(found, 1),
        other => panic!("expected UnsupportedSchemaVersion, got {:?}", other),
    }

    // A JSON file that is not an object at all is an invalid account.
    let p_arr = write_legacy_json("ver_arr", "[1, 2, 3]");
    assert!(matches!(
        Account::open(p_arr).unwrap_err(),
        AccountError::InvalidAccount { .. }
    ));
}
// ---------------------------------------------------------------------------
// 3. Money: integer minor units, strict parsing, documented conversion policy
// ---------------------------------------------------------------------------

#[test]
fn money_parse_covers_the_documented_grammar() {
    assert_eq!(Money::parse("12.34").unwrap(), m(1234));
    assert_eq!(Money::parse("-12.34").unwrap(), m(-1234));
    assert_eq!(Money::parse("0.01").unwrap(), m(1));
    assert_eq!(Money::parse("100").unwrap(), m(10000));
    assert_eq!(Money::parse("$-5.00").unwrap(), m(-500));
    assert_eq!(Money::parse("-$5.00").unwrap(), m(-500));
    assert_eq!(Money::parse("- $1,234.56").unwrap(), m(-123456));
    assert_eq!(Money::parse("$1,250.00").unwrap(), m(125000));
    assert_eq!(Money::parse("+42.10").unwrap(), m(4210));
    assert_eq!(Money::parse(" $3.00 ").unwrap(), m(300));
    assert_eq!(
        Money::parse("7.5").unwrap(),
        m(750),
        "single fraction digit is tenths"
    );
    assert_eq!(Money::parse("-0.00").unwrap(), m(0));
    // Comma leniency (documented): `,` is stripped as a separator WITHOUT
    // grouping validation, mirroring the legacy `Dollar::from(&str)`. So
    // "12,34" means 1234.00, not 12.34. Pinned intentionally.
    assert_eq!(Money::parse("12,34").unwrap(), m(123400));
}

#[test]
fn money_parse_never_coerces_invalid_input() {
    // Intentional change from Phase 0/1 (briefing B12): v1's `Dollar::from(&str)`
    // silently returned 0.0 for junk input ("abc" -> $0.00, "$" -> $0.00), which
    // could destroy real money silently. v2 rejects instead — there is no silent
    // coercion anywhere in the Money API.
    for bad in [
        "", "   ", "$", "+", "-", "abc", "12.345", "12.", "--5", "++5", "$$", "1e3",
        "0x10",
        // NOTE: "12,34" and "1,23.4" are intentionally NOT rejected: commas
        // are stripped as separators without grouping validation (documented
        // legacy leniency, pinned in the grammar test). That is not coercion.
        // NOTE (Phase 6a-fix): ".5" moved OUT of this list — amounts under a
        // dollar without a leading zero are now accepted (see below); that is
        // a deliberate grammar change, not a weakening of rejection.
    ] {
        let res = Money::parse(bad);
        assert!(res.is_err(), "must reject {:?}", bad);
        match res.unwrap_err() {
            MoneyError::Empty
            | MoneyError::Invalid(_)
            | MoneyError::TooManyDecimals(_)
            | MoneyError::Overflow(_) => {}
        }
    }
    // Specific documented variants.
    assert!(matches!(Money::parse(""), Err(MoneyError::Empty)));
    assert!(matches!(Money::parse("   "), Err(MoneyError::Empty)));
    assert!(matches!(Money::parse("$"), Err(MoneyError::Empty)));
    match Money::parse("12.345") {
        Err(MoneyError::TooManyDecimals(s)) => assert_eq!(s, "12.345"),
        other => panic!("expected TooManyDecimals, got {:?}", other),
    }
    assert!(matches!(
        Money::parse("92233720368547758.08"),
        Err(MoneyError::Overflow(_))
    ));
    assert!(matches!(Money::parse("abc"), Err(MoneyError::Invalid(_))));
    // Phase 6a-fix: ".5" is now accepted (50 minor units), identical to "0.5".
    assert_eq!(Money::parse(".5").unwrap(), m(50));
    assert_eq!(Money::parse(".5").unwrap(), Money::parse("0.5").unwrap());
}

#[test]
fn money_from_f64_rounds_half_away_from_zero() {
    // Migration-only conversion (documented policy): legacy floats are
    // converted with half-away-from-zero rounding. The two boundary cases
    // document float reality (verified against IEEE-754): 1.005 is stored as
    // 1.00499999... so it rounds to 100 cents; 2.675 is exactly 267.5 so
    // half-away-from-zero gives 268. Real legacy amounts never exceed two
    // decimals, so every real value converts exactly.
    assert_eq!(Money::from_f64_rounded(12.34).unwrap(), m(1234));
    assert_eq!(Money::from_f64_rounded(-98.54).unwrap(), m(-9854));
    assert_eq!(Money::from_f64_rounded(0.0).unwrap(), m(0));
    assert_eq!(Money::from_f64_rounded(0.01).unwrap(), m(1));
    assert_eq!(Money::from_f64_rounded(1250.01).unwrap(), m(125001));
    assert_eq!(Money::from_f64_rounded(1.005).unwrap(), m(100));
    assert_eq!(Money::from_f64_rounded(2.675).unwrap(), m(268));
    assert!(matches!(
        Money::from_f64_rounded(f64::NAN),
        Err(MoneyError::Invalid(_))
    ));
    assert!(matches!(
        Money::from_f64_rounded(f64::INFINITY),
        Err(MoneyError::Invalid(_))
    ));
    assert!(matches!(
        Money::from_f64_rounded(1e18),
        Err(MoneyError::Overflow(_))
    ));
}

#[test]
fn money_from_legacy_decimal_str_pads_and_rounds() {
    // The legacy display grammar allowed 1-2 fraction digits; a single digit
    // is always tenths ("1.5" = 150 cents, NOT 105).
    assert_eq!(Money::from_legacy_decimal_str("-30.00").unwrap(), m(-3000));
    assert_eq!(
        Money::from_legacy_decimal_str("1250.00").unwrap(),
        m(125000)
    );
    assert_eq!(Money::from_legacy_decimal_str("0.01").unwrap(), m(1));
    assert_eq!(Money::from_legacy_decimal_str("1.5").unwrap(), m(150));
    assert_eq!(Money::from_legacy_decimal_str("-0.5").unwrap(), m(-50));
    assert_eq!(Money::from_legacy_decimal_str("100").unwrap(), m(10000));
    // Third-and-beyond digits round half-away-from-zero on the digit string.
    assert_eq!(Money::from_legacy_decimal_str("1.234").unwrap(), m(123));
    assert_eq!(Money::from_legacy_decimal_str("2.675").unwrap(), m(268));
    assert_eq!(Money::from_legacy_decimal_str("0.005").unwrap(), m(1));
    assert_eq!(Money::from_legacy_decimal_str("-0.005").unwrap(), m(-1));
    assert!(Money::from_legacy_decimal_str("").is_err());
    assert!(Money::from_legacy_decimal_str("abc").is_err());
}

#[test]
fn money_arithmetic_is_exact_and_checked() {
    let a = m(1234);
    let b = m(-567);
    assert_eq!(a + b, m(667));
    assert_eq!(a - b, m(1801));
    assert_eq!(-a, m(-1234));
    let mut c = a;
    c += b;
    assert_eq!(c, m(667));
    c -= b;
    assert_eq!(c, m(1234));

    // Checked arithmetic exists for code paths that must not panic.
    assert_eq!(a.checked_add(&b), Some(m(667)));
    assert_eq!(a.checked_sub(&b), Some(m(1801)));
    assert_eq!(m(i64::MAX).checked_add(&m(1)), None);
    assert_eq!(m(i64::MIN).checked_sub(&m(1)), None);
    assert_eq!(m(-5).checked_neg(), Some(m(5)));
    assert_eq!(m(-5).unsigned_abs(), 5);

    // Sign/zero helpers.
    assert!(m(0).is_zero() && !m(0).is_negative() && !m(0).is_positive());
    assert!(m(-1).is_negative() && !m(-1).is_positive());
    assert!(m(1).is_positive() && !m(1).is_negative());
    assert_eq!(Money::ZERO, m(0));
    assert_eq!(Money::default(), m(0));

    // 0.1 + 0.2 in float was 0.30000000000000004; integer cents are exact.
    assert_eq!(m(10) + m(20), m(30));
}

#[test]
fn money_display_ordering_and_float_accessors() {
    assert_eq!(m(40000).to_string(), "$400.00");
    assert_eq!(m(-9854).to_string(), "$-98.54");
    assert_eq!(m(0).to_string(), "$0.00");
    assert_eq!(m(125001).to_string(), "$1250.01");
    assert!(m(-1) < m(0) && m(0) < m(1));
    assert!(m(250) > m(249));
    assert_eq!(m(5), m(5));
    // Float accessors are display-only (GUI charts/weights), never authoritative.
    assert_eq!(m(1234).as_f64(), 12.34);
    assert_eq!(m(1234).as_f32(), 12.34);
}

#[test]
fn money_serde_is_bare_integer_minor_units() {
    // The v2 wire format stores money as bare integers, never floats.
    assert_eq!(serde_json::to_string(&m(-1234)).unwrap(), "-1234");
    let back: Money = serde_json::from_str("-1234").unwrap();
    assert_eq!(back, m(-1234));
    let s = serde_json::to_string(&m(40000)).unwrap();
    assert!(!s.contains('.'), "no float money on the wire: {}", s);
    // A float on the wire is rejected, not coerced.
    assert!(serde_json::from_str::<Money>("12.34").is_err());
}

// ---------------------------------------------------------------------------
// 4. Canonical transaction identity (v2: content-based)
// ---------------------------------------------------------------------------

#[test]
fn transaction_identity_is_content_not_id() {
    // Phase 2b: identity is the content itself; the map key is the record's
    // fingerprint (`bank:v1:<sha256>` of the content), so identical content
    // always yields the same id and distinct content never shares one.
    let a = tx(2023, 1, 5, "Store", -1000);
    let b = tx(2023, 1, 5, "Store", -1000);
    assert_eq!(a, b, "same content => same transaction");
    assert_eq!(
        a.fingerprint_id(),
        b.fingerprint_id(),
        "same content => same fingerprint id"
    );
    let c = tx(2023, 1, 5, "Store", -1001);
    assert_ne!(a, c, "different amount => different transaction");
    let d = tx(2023, 1, 6, "Store", -1000);
    assert_ne!(a, d, "different date => different transaction");
    let e = tx(2023, 1, 5, "Store!", -1000);
    assert_ne!(a, e, "different description => different transaction");
    assert_ne!(
        a.fingerprint_id(),
        c.fingerprint_id(),
        "different content => different fingerprint id"
    );
}

#[test]
fn transaction_hash_includes_amount_now() {
    // Intentional change from Phase 0/1 (briefing B10): the v1 Hash impl
    // hashed only (date, desc), so HashMap users could silently collide
    // records with different amounts. v2 hashes the full content identity.
    let a = tx(2023, 1, 5, "Store", -10);
    let b = tx(2023, 1, 5, "Store", -999);
    assert_ne!(hash_of(&a), hash_of(&b));
    assert_eq!(hash_of(&a), hash_of(&tx(2023, 1, 5, "Store", -10)));
}

#[test]
fn transaction_ordering_is_date_then_desc_then_amount() {
    let mut v = vec![
        tx(2023, 1, 5, "B", -10),
        tx(2023, 1, 5, "A", -10),
        tx(2023, 1, 4, "Z", -10),
    ];
    v.sort();
    assert_eq!(v[0].description(), "Z"); // earliest date first
    assert_eq!(v[1].description(), "A");
    assert_eq!(v[2].description(), "B");
    // Same date+desc: lower amount first.
    let mut v2 = vec![tx(2023, 1, 5, "A", -5), tx(2023, 1, 5, "A", -15)];
    v2.sort();
    assert_eq!(v2[0].amount(), m(-15));
    assert_eq!(v2[1].amount(), m(-5));
}

#[test]
fn sort_and_dedup_remove_only_exact_duplicates() {
    let mut v = vec![
        tx(2023, 1, 5, "Store", -10),
        tx(2023, 1, 5, "Store", -10), // exact duplicate
        tx(2023, 1, 5, "Store", -11), // same desc, different amount: KEPT
        tx(2023, 1, 6, "Other", -99),
    ];
    v.sort();
    v.dedup();
    assert_eq!(v.len(), 3);
    assert!(v.iter().any(|t| t.amount() == m(-11)));
}

#[test]
fn transaction_to_string_is_still_the_buggy_placeholder() {
    // KNOWN-BUG (briefing B10, deferred to Phase 3): the hand-written
    // ToString impl still returns "Test" instead of the transaction data.
    // Pinned intentionally so the fix is a deliberate, test-updating change.
    let t = tx(2023, 1, 5, "Store", -1000);
    assert_eq!(t.to_string(), "Test");
}

#[test]
fn transaction_v2_wire_format() {
    // Phase 2b wire shape: internally tagged by "type"; bank records carry
    // date/description/amount_minor/note/allocations at the same level.
    let t = tx(2023, 1, 5, "Store", -1000);
    let s = serde_json::to_string(&t).unwrap();
    assert_eq!(
        s,
        r#"{"type":"bank","date":"2023-01-05","description":"Store","amount_minor":-1000,"note":null,"allocations":{}}"#
    );
    let back: Transaction = serde_json::from_str(&s).unwrap();
    assert_eq!(back, t);
}

#[test]
fn transaction_deserialization_rejects_malformed_records() {
    // amount_minor must be a bare integer (no floats, no strings).
    assert!(serde_json::from_str::<Transaction>(
        r#"{"type":"bank","date":"2023-01-05","description":"S","amount_minor":-10.5,"note":null,"allocations":{}}"#
    )
    .is_err());
    assert!(serde_json::from_str::<Transaction>(
        r#"{"type":"bank","date":"2023-01-05","description":"S","amount_minor":"-1000","note":null,"allocations":{}}"#
    )
    .is_err());
    // Missing required fields.
    assert!(serde_json::from_str::<Transaction>(
        r#"{"type":"bank","date":"2023-01-05","description":"S"}"#
    )
    .is_err());
    // Bad date format.
    assert!(serde_json::from_str::<Transaction>(
        r#"{"type":"bank","date":"13/45/2023","description":"S","amount_minor":-1000,"note":null,"allocations":{}}"#
    )
    .is_err());
    // Unknown variant tag.
    assert!(serde_json::from_str::<Transaction>(
        r#"{"type":"mystery","date":"2023-01-05","description":"S","amount_minor":-1000}"#
    )
    .is_err());
}

// ---------------------------------------------------------------------------
// 5. clean_transaction_list (CSV import filtering)
// ---------------------------------------------------------------------------

#[test]
fn clean_transaction_list_removes_already_catalogued_transactions() {
    let (acc, dst) = migrated_account("clean_1");
    let known_groceries = tx(2023, 1, 5, "Fixture Market", -4210);
    let known_ignored = tx(2023, 1, 3, "Keep the Change Transfer", 35);
    let known_split = tx(2023, 1, 12, "Split Vendor Co", -3000);
    let brand_new = tx(2023, 3, 1, "Never Seen Before", -500);
    let mut list = vec![
        known_groceries,
        known_ignored,
        known_split,
        brand_new.clone(),
        brand_new.clone(), // input duplicate
    ];
    acc.get_portfolio().clean_transaction_list(&mut list);
    assert_eq!(list.len(), 1, "only the never-seen-before record survives");
    assert_eq!(list[0], brand_new);
    let _ = fs::remove_file(&dst);
}

#[test]
fn clean_transaction_list_keeps_same_desc_different_amount() {
    let (acc, dst) = migrated_account("clean_2");
    let similar = tx(2023, 1, 5, "Fixture Market", -4211);
    let mut list = vec![similar.clone()];
    acc.get_portfolio().clean_transaction_list(&mut list);
    assert_eq!(list, vec![similar], "content identity includes the amount");
    let _ = fs::remove_file(&dst);
}

// ---------------------------------------------------------------------------
// 6. Assignment (splitting, weights, Ignore routing, canonical reuse)
// ---------------------------------------------------------------------------

#[test]
fn assign_even_split_creates_one_canonical_record_with_shares() {
    // Intentional change from Phase 0/1: v1 stored a full copy of the
    // transaction in every vope it touched ("divides_charge_and_duplicates_
    // transaction"). v2 stores ONE canonical record; each target envelope
    // gets a reference + an allocation of its share.
    let (mut acc, dst) = migrated_account("assign_even");
    let t = tx(2023, 3, 1, "Even Split Test", 3000);
    let canonical_before = acc.get_portfolio().view_transactions().len();

    acc.get_portfolio_mut()
        .assign_transaction(&[("Groceries", 1.0), ("Gas + Tolls", 1.0)], &t, true)
        .unwrap();

    // Shares credited exactly (1500 each).
    assert_eq!(vope(&acc, "Groceries").actual_amount, m(-9854 + 1500));
    assert_eq!(vope(&acc, "Gas + Tolls").actual_amount, m(-11415 + 1500));

    // Exactly one new canonical record, referenced by both envelopes.
    assert_eq!(
        acc.get_portfolio().view_transactions().len(),
        canonical_before + 1
    );
    let g = vope(&acc, "Groceries");
    let gas = vope(&acc, "Gas + Tolls");
    assert_eq!(g.transaction_ids.len(), 5);
    assert_eq!(gas.transaction_ids.len(), 4);
    let new_id = g.transaction_ids.last().unwrap().clone();
    assert_eq!(
        gas.transaction_ids.last().unwrap(),
        &new_id,
        "both envelopes reference the same canonical record"
    );

    // Allocations live on the transaction side and are the shares, not the
    // full amount.
    let rec = acc
        .get_portfolio()
        .view_transactions()
        .get(&new_id)
        .unwrap();
    let allocs = match rec {
        Transaction::Bank(b) => &b.allocations,
        _ => panic!("expected a bank record"),
    };
    assert_eq!(allocs[&env_id(&acc, "Groceries")].amount, m(1500));
    assert_eq!(allocs[&env_id(&acc, "Gas + Tolls")].amount, m(1500));

    // Derived totals: holdings include the new shares; budgets untouched.
    assert_eq!(acc.get_portfolio().view_holdings(), m(103732 + 3000));
    assert_eq!(acc.get_portfolio().view_budgeted(), m(75000));

    // The canonical record itself carries the full amount and is keyed by
    // its fingerprint.
    assert_eq!(rec.amount(), m(3000));
    assert_eq!(new_id, rec.fingerprint_id());
    let _ = fs::remove_file(&dst);
}

#[test]
fn assign_weighted_split_uses_normalized_weights() {
    let (mut acc, dst) = migrated_account("assign_weighted");
    acc.get_portfolio_mut()
        .assign_transaction(
            &[("Savings", 2.0), ("Groceries", 1.0)],
            &tx(2023, 3, 2, "Weighted Split Test", 3000),
            false,
        )
        .unwrap();
    assert_eq!(vope(&acc, "Savings").actual_amount, m(125001 + 2000));
    assert_eq!(vope(&acc, "Groceries").actual_amount, m(-9854 + 1000));
    let _ = fs::remove_file(&dst);
}

#[test]
fn assign_even_split_of_indivisible_amount_sums_exactly() {
    // Intentional change from Phase 0/1 (briefing B12): v1 gave each vope
    // $3.33 of $10.00 and silently lost $0.01. v2 uses integer
    // largest-remainder splitting so shares always sum exactly to the amount.
    let (mut acc, dst) = migrated_account("assign_round");
    acc.get_portfolio_mut()
        .assign_transaction(
            &[("Groceries", 1.0), ("Gas + Tolls", 1.0), ("Savings", 1.0)],
            &tx(2023, 3, 3, "Rounding Test", 1000),
            true,
        )
        .unwrap();
    assert_eq!(vope(&acc, "Groceries").actual_amount, m(-9854 + 334));
    assert_eq!(vope(&acc, "Gas + Tolls").actual_amount, m(-11415 + 333));
    assert_eq!(vope(&acc, "Savings").actual_amount, m(125001 + 333));
    assert_eq!(
        acc.get_portfolio().view_holdings(),
        m(103732 + 1000),
        "nothing is lost"
    );
    let _ = fs::remove_file(&dst);
}

#[test]
fn assign_zero_weights_fall_back_to_even_split() {
    // Intentional change from Phase 0/1 (briefing B12): v1 divided by the
    // zero weight sum and produced NaN deposits. v2 falls back to even.
    let (mut acc, dst) = migrated_account("assign_zeroweight");
    acc.get_portfolio_mut()
        .assign_transaction(
            &[("Groceries", 0.0), ("Gas + Tolls", 0.0)],
            &tx(2023, 3, 6, "Zero Weights", 3000),
            false,
        )
        .unwrap();
    assert_eq!(vope(&acc, "Groceries").actual_amount, m(-9854 + 1500));
    assert_eq!(vope(&acc, "Gas + Tolls").actual_amount, m(-11415 + 1500));
    let _ = fs::remove_file(&dst);
}

#[test]
fn assign_routes_ignore_name_to_the_ignore_bucket() {
    let (mut acc, dst) = migrated_account("assign_ignore");
    let t = tx(2023, 3, 4, "Should Be Ignored", -750);
    acc.get_portfolio_mut()
        .assign_transaction(&[("ignore", 1.0)], &t, false)
        .unwrap();

    let ignore = acc.get_portfolio().view_ignore();
    assert_eq!(ignore.actual_amount, m(-750));
    assert_eq!(ignore.transaction_ids.len(), 4);
    assert_eq!(ignore.allocations.len(), 4);

    // Not one of the regular envelopes; derived totals unaffected.
    assert_eq!(acc.get_portfolio().view_holdings(), m(103732));
    assert_eq!(acc.get_portfolio().view_budgeted(), m(75000));
    assert_eq!(acc.get_portfolio().view_vopes().len(), 4);
    assert!(!acc
        .get_portfolio()
        .view_vopes()
        .contains_key(app::vope::IGNORE_BUCKET_ID));

    // Canonical record catalogued exactly once.
    assert_eq!(acc.get_portfolio().view_transactions().len(), 12);
    let _ = fs::remove_file(&dst);
}

#[test]
fn assign_rejects_unknown_vope_without_mutating_anything() {
    let (mut acc, dst) = migrated_account("assign_unknown");
    let before = serde_json::to_string(&acc).unwrap();
    let res = acc.get_portfolio_mut().assign_transaction(
        &[("Groceries", 1.0), ("No Such Vope", 1.0)],
        &tx(2023, 3, 5, "Unknown Target", -100),
        false,
    );
    assert!(res.is_err());
    assert_eq!(
        before,
        serde_json::to_string(&acc).unwrap(),
        "failed assignment must not mutate the portfolio"
    );
    let _ = fs::remove_file(&dst);
}

#[test]
fn assign_weighted_split_is_case_insensitive() {
    // Phase 1 fix (briefing I2) preserved in v2.
    let (mut acc, dst) = migrated_account("assign_case");
    acc.get_portfolio_mut()
        .assign_transaction(
            &[("GROCERIES", 1.0), ("sAvInGs", 1.0)],
            &tx(2023, 6, 1, "Case Mismatch Split", -2000),
            false,
        )
        .unwrap();
    assert_eq!(vope(&acc, "Groceries").actual_amount, m(-9854 - 1000));
    assert_eq!(vope(&acc, "Savings").actual_amount, m(125001 - 1000));
    let _ = fs::remove_file(&dst);
}

#[test]
fn assign_reuses_canonical_record_for_identical_content() {
    // v2: identity is content. Assigning the same (date, desc, amount) to a
    // different vope reuses the existing canonical record instead of creating
    // a second one.
    let (mut acc, dst) = migrated_account("assign_reuse");
    let before = acc.get_portfolio().view_transactions().len();
    let t = tx(2023, 3, 7, "Repeat Me", -1234);
    acc.get_portfolio_mut()
        .assign_transaction(&[("Groceries", 1.0)], &t, false)
        .unwrap();
    acc.get_portfolio_mut()
        .assign_transaction(&[("Savings", 1.0)], &t, false)
        .unwrap();
    assert_eq!(
        acc.get_portfolio().view_transactions().len(),
        before + 1,
        "one canonical record, two references"
    );
    let gid = vope(&acc, "Groceries")
        .transaction_ids
        .last()
        .unwrap()
        .clone();
    let sid = vope(&acc, "Savings")
        .transaction_ids
        .last()
        .unwrap()
        .clone();
    assert_eq!(gid, sid);
    let _ = fs::remove_file(&dst);
}

#[test]
fn ignore_bucket_identity_constants() {
    assert_eq!(app::portfolio::IGNORE_BUCKET_NAME, "Ignore");
    assert_eq!(app::vope::IGNORE_BUCKET_ID, "system:ignore");
    assert_eq!(app::vope::IGNORE_BUCKET_NAME, "Ignore");
}

// ---------------------------------------------------------------------------
// 7. Transfers (Phase 1 semantics preserved; no new transfer variant)
// ---------------------------------------------------------------------------

#[test]
fn transfer_moves_actuals_and_never_touches_budgets() {
    let (mut acc, dst) = migrated_account("transfer_1");
    acc.get_portfolio_mut()
        .transfer_holdings("Groceries", "Savings", m(5000))
        .unwrap();
    assert_eq!(vope(&acc, "Groceries").actual_amount, m(-9854 - 5000));
    assert_eq!(vope(&acc, "Savings").actual_amount, m(125001 + 5000));
    assert_eq!(vope(&acc, "Groceries").budget, m(40000));
    assert_eq!(vope(&acc, "Savings").budget, m(20000));
    assert_eq!(acc.get_portfolio().view_budgeted(), m(75000));
    // Phase 1 (B11): holdings are derived from actuals, so a transfer that
    // conserves the sum leaves holdings unchanged; there is no stale cache.
    assert_eq!(acc.get_portfolio().view_holdings(), m(103732));
    let _ = fs::remove_file(&dst);
}

#[test]
fn transfer_is_case_insensitive_on_names() {
    let (mut acc, dst) = migrated_account("transfer_2");
    acc.get_portfolio_mut()
        .transfer_holdings("GROCERIES", "sAvInGs", m(1000))
        .unwrap();
    assert_eq!(vope(&acc, "Groceries").actual_amount, m(-9854 - 1000));
    assert_eq!(vope(&acc, "Savings").actual_amount, m(125001 + 1000));
    let _ = fs::remove_file(&dst);
}

#[test]
fn transfer_to_missing_vope_changes_nothing() {
    // Phase 1 fix (briefing B11): both vope names are validated BEFORE any
    // money moves, so a failed transfer cannot destroy the source amount.
    // This replaces the Phase 0 pin of the old debit-first behaviour, which
    // the Phase 1 rewrite removed (documented rationale: the pin asserted a
    // bug that no longer exists in the implementation).
    let (mut acc, dst) = migrated_account("transfer_3");
    let before = vope(&acc, "Groceries").actual_amount;
    let res = acc
        .get_portfolio_mut()
        .transfer_holdings("Groceries", "Nonexistent", m(1000));
    assert!(res.is_err());
    assert_eq!(vope(&acc, "Groceries").actual_amount, before);
    let _ = fs::remove_file(&dst);
}

#[test]
fn transfer_from_missing_vope_changes_nothing() {
    let (mut acc, dst) = migrated_account("transfer_4");
    let before = serde_json::to_string(&acc).unwrap();
    let res = acc
        .get_portfolio_mut()
        .transfer_holdings("Nonexistent", "Savings", m(1000));
    assert!(res.is_err());
    assert_eq!(before, serde_json::to_string(&acc).unwrap());
    let _ = fs::remove_file(&dst);
}

#[test]
fn transfer_allows_negative_balances_and_overdraft() {
    // KNOWN-BUG (briefing B11, still open): no validation that the amount is
    // positive or that the source has funds. Negative balances are legitimate
    // business states (13 of 30 live envelopes are overdrawn) and must never
    // be rejected.
    let (mut acc, dst) = migrated_account("transfer_5");
    acc.get_portfolio_mut()
        .transfer_holdings("Zero Budget", "Groceries", m(1000))
        .unwrap();
    assert_eq!(vope(&acc, "Zero Budget").actual_amount, m(-1000));
    assert_eq!(vope(&acc, "Groceries").actual_amount, m(-9854 + 1000));
    // Even a huge overdraft is allowed.
    acc.get_portfolio_mut()
        .transfer_holdings("Zero Budget", "Savings", m(1_000_000_00))
        .unwrap();
    assert_eq!(
        vope(&acc, "Zero Budget").actual_amount,
        m(-1000 - 1_000_000_00)
    );
    let _ = fs::remove_file(&dst);
}

#[test]
fn transfer_creates_no_canonical_transaction_and_is_reported_as_a_difference() {
    // Phase 2 rule: transfers are NOT transaction records (no new transfer
    // variant is invented). They move persisted actuals directly, so the
    // allocation sums no longer match the persisted balances —
    // validate_balances surfaces this as a diagnostic and never repairs it.
    let (mut acc, dst) = migrated_account("transfer_diag");
    let tx_before = acc.get_portfolio().view_transactions().len();
    acc.get_portfolio_mut()
        .transfer_holdings("Zero Budget", "Groceries", m(1000))
        .unwrap();
    assert_eq!(
        acc.get_portfolio().view_transactions().len(),
        tx_before,
        "no transfer record is invented"
    );

    let diags = validation::validate_balances(&acc);
    let g = diags.iter().find(|d| d.vope_name == "Groceries").unwrap();
    // Groceries RECEIVES the transfer: persisted -9854 + 1000 = -8854;
    // allocations still sum to -8354 (transfers are not transactions).
    assert_eq!(g.persisted, m(-8854));
    assert_eq!(g.recomputed, m(-8354));
    assert_eq!(g.difference, m(-500));

    // Diagnostics never block: the account still serializes cleanly.
    let report = validation::validate_account(&acc);
    assert!(report.is_clean());
    let _ = fs::remove_file(&dst);
}

// ---------------------------------------------------------------------------
// 8. Envelope history (references resolved from canonical records)
// ---------------------------------------------------------------------------

#[test]
fn get_vope_history_resolves_references_from_canonical_records() {
    let (acc, dst) = migrated_account("hist_1");
    let hist = acc.get_portfolio().get_vope_history("Groceries").unwrap();
    assert_eq!(hist.len(), 4);
    // History records are the canonical records (including their
    // transaction-side allocations), so compare by content accessors.
    assert_eq!(hist[0].date(), date(2023, 1, 5));
    assert_eq!(hist[0].description(), "Fixture Market");
    assert_eq!(hist[0].amount(), m(-4210));

    // The split appears in both histories, referencing the same record.
    let in_history = |name: &str| -> bool {
        acc.get_portfolio()
            .get_vope_history(name)
            .unwrap()
            .iter()
            .any(|t| {
                t.date() == date(2023, 1, 12)
                    && t.description() == "Split Vendor Co"
                    && t.amount() == m(-3000)
            })
    };
    assert!(in_history("Groceries"));
    assert!(in_history("Gas + Tolls"));
    let _ = fs::remove_file(&dst);
}

#[test]
fn get_vope_history_is_case_sensitive_and_errors_on_unknown() {
    let (acc, dst) = migrated_account("hist_2");
    assert!(acc.get_portfolio().get_vope_history("groceries").is_err());
    assert!(acc.get_portfolio().get_vope_history("Nonexistent").is_err());
    let _ = fs::remove_file(&dst);
}

// ---------------------------------------------------------------------------
// 9. Envelope management
// ---------------------------------------------------------------------------

#[test]
fn add_vope_rejects_duplicates_case_insensitively() {
    let (mut acc, dst) = migrated_account("add_vope");
    let err = acc.get_portfolio_mut().add_vope("GROCERIES", m(10000));
    assert!(err.is_err());
    assert_eq!(acc.get_portfolio().view_budgeted(), m(75000));
    acc.get_portfolio_mut().add_vope("Rent", m(100000)).unwrap();
    assert_eq!(acc.get_portfolio().view_vopes().len(), 5);
    assert_eq!(acc.get_portfolio().view_budgeted(), m(175000));
    let _ = fs::remove_file(&dst);
}

#[test]
fn add_vope_rejects_ignore_spellings() {
    let (mut acc, dst) = migrated_account("add_ignore_vope");
    for name in ["Ignore", "ignore", "Ignored", "IGNORED"] {
        assert!(
            acc.get_portfolio_mut().add_vope(name, m(100)).is_err(),
            "must reject {:?}",
            name
        );
    }
    assert_eq!(acc.get_portfolio().view_vopes().len(), 4);
    let _ = fs::remove_file(&dst);
}

#[test]
#[should_panic]
fn remove_vope_currently_panics_todo() {
    // KNOWN-BUG (briefing B4): get_vope_pos is still todo!(). Pinned so the
    // fix is a deliberate change. Phase 4.
    let (mut acc, _dst) = migrated_account("remove_vope");
    acc.get_portfolio_mut().remove_vope("Zero Budget").unwrap();
}

// ---------------------------------------------------------------------------
// 10. Ignore bucket identity
// ---------------------------------------------------------------------------

#[test]
fn migrated_account_has_exactly_one_ignore_bucket() {
    let (acc, dst) = migrated_account("ignore_1");
    let ignore = acc.get_portfolio().view_ignore();
    assert_eq!(ignore.id, "system:ignore");
    assert_eq!(ignore.name, "Ignore");
    assert!(ignore.is_ignore_bucket());

    // Never among the ordinary envelopes.
    assert!(!acc
        .get_portfolio()
        .view_vopes()
        .contains_key("system:ignore"));

    // Its 3 fixture transactions survived, each referencing a canonical record.
    assert_eq!(ignore.transaction_ids.len(), 3);
    for id in &ignore.transaction_ids {
        assert!(
            acc.get_portfolio().view_transactions().contains_key(id),
            "dangling ignore reference {:?}",
            id
        );
    }
    let _ = fs::remove_file(&dst);
}

#[test]
fn migration_normalizes_legacy_ignore_spellings() {
    // The legacy default bucket name was "Ignored"; v2 normalizes to
    // "Ignore" and records a warning. Lowercase "ignore" is also recognized.
    for legacy_name in ["Ignored", "ignore"] {
        let legacy = format!(
            r#"{{
                "port": {{
                    "envelopes": [],
                    "ignored": {{ "name": "{}", "budget": {{ "amount": 0.0 }}, "actual_amount": {{ "amount": 0.0 }}, "transactions": ["2023-01-01 | Kept | $-1.00"] }},
                    "budgeted": {{ "amount": 0.0 }}, "holdings": {{ "amount": 0.0 }}
                }},
                "name": "IgnoreTest", "date": "Today", "path": "/tmp/ignore.json"
            }}"#,
            legacy_name
        );
        let src = write_legacy_json(&format!("ignore_spell_{}", legacy_name), &legacy);
        let dst = temp_dest(&format!("ignore_spell_{}_out", legacy_name));
        let report = migrate_legacy_file(&src, &dst, false).unwrap();
        assert_eq!(report.legacy_ignore_bucket_name, legacy_name);
        assert_eq!(report.migrated_ignore_bucket_name, "Ignore");
        assert!(
            report.warnings.iter().any(|w| w.contains(legacy_name)),
            "normalization must be disclosed: {:?}",
            report.warnings
        );

        let acc = Account::open(dst.clone()).unwrap();
        assert_eq!(acc.get_portfolio().view_ignore().name, "Ignore");
        assert_eq!(acc.get_portfolio().view_ignore().transaction_ids.len(), 1);
        assert!(acc.get_portfolio().view_vopes().is_empty());
    }
}

// ---------------------------------------------------------------------------
// 11. Legacy migration (the 13-step workflow)
// ---------------------------------------------------------------------------

#[test]
fn migration_preserves_the_fixture_completely() {
    let (_src, dst, report) = migrate_fixture("migrate_full");

    // --- Report ---
    assert_eq!(report.source_format, "legacy-v1 (unversioned)");
    assert_eq!(report.destination_schema_version, app::SCHEMA_VERSION);
    assert_eq!(report.account_name, "Fixture Account");
    assert_eq!(report.account_date, "Today");
    assert_eq!(report.legacy_envelope_count, 4);
    assert_eq!(report.migrated_envelope_count, 4);
    assert_eq!(report.legacy_ignore_bucket_name, "Ignore");
    assert_eq!(report.migrated_ignore_bucket_name, "Ignore");
    assert_eq!(report.legacy_transaction_occurrences, 12);
    assert_eq!(report.canonical_transactions_created, 11);
    assert_eq!(report.duplicate_copies_merged, 1);
    assert_eq!(report.within_bucket_duplicate_merges, 0);
    assert_eq!(report.split_transaction_count, 1);
    assert_eq!(report.ignore_transaction_count, 3);
    assert_eq!(report.allocation_discrepancy_count, 0);
    assert_eq!(report.total_original_amount_minor, 106017);
    assert_eq!(report.total_allocated_amount_minor, 106017);
    assert_eq!(report.legacy_budgeted_minor, 75000);
    assert_eq!(report.migrated_budgeted_minor, 75000);
    assert_eq!(report.legacy_holdings_minor, 103732);
    assert_eq!(report.migrated_holdings_minor, 103732);
    assert_eq!(report.overdrawn_envelope_count, 2);
    assert_eq!(report.unmigratable_record_count, 0);
    assert!(
        report.warnings.is_empty(),
        "fixture is clean: {:?}",
        report.warnings
    );

    // --- Account contents ---
    let acc = Account::open(dst.clone()).unwrap();
    assert_eq!(acc.get_name(), "Fixture Account");
    assert_eq!(acc.get_date(), "Today");

    // Names verbatim (typos preserved — see the dedicated typo test below).
    assert_eq!(vope(&acc, "Groceries").budget, m(40000));
    assert_eq!(vope(&acc, "Groceries").actual_amount, m(-9854));
    assert_eq!(vope(&acc, "Gas + Tolls").budget, m(15000));
    assert_eq!(vope(&acc, "Gas + Tolls").actual_amount, m(-11415));
    assert_eq!(vope(&acc, "Zero Budget").budget, m(0));
    assert_eq!(vope(&acc, "Zero Budget").actual_amount, m(0));
    assert_eq!(vope(&acc, "Savings").budget, m(20000));
    assert_eq!(vope(&acc, "Savings").actual_amount, m(125001));

    // Overdrawn envelopes are preserved, never rejected.
    assert!(vope(&acc, "Groceries").actual_amount.is_negative());
    assert!(vope(&acc, "Gas + Tolls").actual_amount.is_negative());

    // Phase 2b ids: envelope ids are slugs of the names; canonical records
    // are keyed by their bank fingerprint.
    let env_ids: Vec<&str> = acc
        .get_portfolio()
        .view_vopes()
        .keys()
        .map(|s| s.as_str())
        .collect();
    assert_eq!(
        env_ids,
        vec!["groceries", "gas_tolls", "zero_budget", "savings"]
    );
    for id in acc.get_portfolio().view_transactions().keys() {
        assert!(id.starts_with("bank:v1:"), "tx id {:?}", id);
        assert_eq!(id.len(), "bank:v1:".len() + 64);
    }
    let _ = fs::remove_file(&dst);
}

#[test]
fn migration_never_touches_the_source_file() {
    let src = temp_account_copy("migrate_src");
    let before = fs::read(&src).unwrap();
    let dst = temp_dest("migrate_src_out");
    migrate_legacy_file(&src, &dst, false).unwrap();
    assert_eq!(
        fs::read(&src).unwrap(),
        before,
        "source must be byte-for-byte unchanged"
    );
    assert_ne!(src, dst, "destination must be a separate file");
    let _ = fs::remove_file(&src);
    let _ = fs::remove_file(&dst);
}

#[test]
fn migration_refuses_existing_destination_without_overwrite() {
    let src = temp_account_copy("migrate_destexists");
    let dst = temp_dest("migrate_destexists_out");
    fs::write(&dst, "previous contents").unwrap();

    let err = migrate_legacy_file(&src, &dst, false).unwrap_err();
    assert!(matches!(err, MigrationError::DestinationExists(_)));
    assert_eq!(
        fs::read_to_string(&dst).unwrap(),
        "previous contents",
        "existing destination must not be touched"
    );

    // With explicit overwrite authorization it succeeds.
    let report = migrate_legacy_file(&src, &dst, true).unwrap();
    assert_eq!(report.destination_schema_version, app::SCHEMA_VERSION);
    Account::open(dst.clone()).unwrap();
    let _ = fs::remove_file(&src);
    let _ = fs::remove_file(&dst);
}

#[test]
fn migration_refuses_same_source_and_destination_even_with_overwrite() {
    let src = temp_account_copy("migrate_same");
    let before = fs::read(&src).unwrap();
    let err = migrate_legacy_file(&src, &src.clone(), true).unwrap_err();
    assert!(matches!(err, MigrationError::SameSourceAndDestination(_)));
    assert_eq!(fs::read(&src).unwrap(), before);
    let _ = fs::remove_file(&src);
}

#[test]
fn migration_missing_source_errors_without_creating_destination() {
    let mut p = std::env::temp_dir();
    p.push(format!(
        "moneyman_regression_{}_no_such_source.json",
        std::process::id()
    ));
    let _ = fs::remove_file(&p);
    let dst = temp_dest("migrate_missing_out");
    let err = migrate_legacy_file(&p, &dst, false).unwrap_err();
    assert!(matches!(err, MigrationError::SourceMissing(_)));
    assert!(!dst.exists(), "no destination may be created on failure");
}

#[test]
fn migration_corrupt_source_errors_without_creating_destination() {
    let src = write_legacy_json("migrate_corrupt", "{ not json at all");
    let dst = temp_dest("migrate_corrupt_out");
    let err = migrate_legacy_file(&src, &dst, false).unwrap_err();
    assert!(matches!(err, MigrationError::LegacyFormat { .. }));
    assert!(!dst.exists());
    let _ = fs::remove_file(&src);
}

#[test]
fn migration_merges_within_bucket_duplicates() {
    // Two identical strings inside one envelope: one canonical record, one
    // reference + one allocation, persisted balance verbatim.
    let legacy = r#"{
        "port": {
            "envelopes": [
                { "name": "A", "budget": { "amount": 0.0 }, "actual_amount": { "amount": -5.00 },
                  "transactions": [
                      "2023-01-01 | Twice | $-5.00",
                      "2023-01-01 | Twice | $-5.00"
                  ] }
            ],
            "ignored": { "name": "Ignore", "budget": { "amount": 0.0 }, "actual_amount": { "amount": 0.0 }, "transactions": [] },
            "budgeted": { "amount": 0.0 }, "holdings": { "amount": -5.00 }
        },
        "name": "DupTest", "date": "Today", "path": "/tmp/dup.json"
    }"#;
    let src = write_legacy_json("migrate_within", legacy);
    let dst = temp_dest("migrate_within_out");
    let report = migrate_legacy_file(&src, &dst, false).unwrap();
    assert_eq!(report.legacy_transaction_occurrences, 2);
    assert_eq!(report.canonical_transactions_created, 1);
    assert_eq!(report.duplicate_copies_merged, 1);
    assert_eq!(report.within_bucket_duplicate_merges, 1);
    assert_eq!(report.split_transaction_count, 0);

    let acc = Account::open(dst.clone()).unwrap();
    let a = vope(&acc, "A");
    assert_eq!(a.transaction_ids.len(), 1);
    assert_eq!(allocation_of(&acc, "A", &a.transaction_ids[0]), m(-500));
    assert_eq!(
        a.actual_amount,
        m(-500),
        "persisted balance preserved verbatim"
    );
    let _ = fs::remove_file(&src);
    let _ = fs::remove_file(&dst);
}

#[test]
fn migration_treats_cross_bucket_duplicates_as_splits() {
    // Same string in two envelopes: one canonical record, two allocations.
    // Migration policy: the original amount is divided into per-bucket
    // shares (largest-remainder), NOT duplicated in full. The v1 semantics
    // (each bucket historically displayed the FULL amount) live on in each
    // bucket's persisted actual_amount, which migration copies verbatim;
    // the resulting allocation-vs-balance difference is disclosed by
    // validate_balances.
    let legacy = r#"{
        "port": {
            "envelopes": [
                { "name": "A", "budget": { "amount": 0.0 }, "actual_amount": { "amount": -5.00 },
                  "transactions": ["2023-01-01 | Shared | $-5.00"] },
                { "name": "B", "budget": { "amount": 0.0 }, "actual_amount": { "amount": -5.00 },
                  "transactions": ["2023-01-01 | Shared | $-5.00"] }
            ],
            "ignored": { "name": "Ignore", "budget": { "amount": 0.0 }, "actual_amount": { "amount": 0.0 }, "transactions": [] },
            "budgeted": { "amount": 0.0 }, "holdings": { "amount": -10.00 }
        },
        "name": "SplitTest", "date": "Today", "path": "/tmp/split.json"
    }"#;
    let src = write_legacy_json("migrate_cross", legacy);
    let dst = temp_dest("migrate_cross_out");
    let report = migrate_legacy_file(&src, &dst, false).unwrap();
    assert_eq!(report.legacy_transaction_occurrences, 2);
    assert_eq!(report.canonical_transactions_created, 1);
    assert_eq!(report.split_transaction_count, 1);
    assert_eq!(report.duplicate_copies_merged, 1);
    assert_eq!(report.within_bucket_duplicate_merges, 0);
    assert_eq!(report.allocation_discrepancy_count, 0);

    let acc = Account::open(dst.clone()).unwrap();
    let a = vope(&acc, "A");
    let b = vope(&acc, "B");
    assert_eq!(a.transaction_ids.len(), 1);
    assert_eq!(b.transaction_ids.len(), 1);
    assert_eq!(
        a.transaction_ids[0], b.transaction_ids[0],
        "same canonical record"
    );
    assert_eq!(allocation_of(&acc, "A", &a.transaction_ids[0]), m(-250));
    assert_eq!(allocation_of(&acc, "B", &b.transaction_ids[0]), m(-250));
    let _ = fs::remove_file(&src);
    let _ = fs::remove_file(&dst);
}

#[test]
fn migration_routes_duplicate_between_envelope_and_ignore() {
    // A string appearing in both an envelope and the Ignore bucket keeps its
    // Ignore routing: one canonical record, one allocation in each bucket.
    let legacy = r#"{
        "port": {
            "envelopes": [
                { "name": "A", "budget": { "amount": 0.0 }, "actual_amount": { "amount": -0.05 },
                  "transactions": ["2023-01-01 | Verify | $-0.05"] }
            ],
            "ignored": { "name": "Ignore", "budget": { "amount": 0.0 }, "actual_amount": { "amount": -0.05 },
                  "transactions": ["2023-01-01 | Verify | $-0.05"] },
            "budgeted": { "amount": 0.0 }, "holdings": { "amount": -0.05 }
        },
        "name": "VerifyTest", "date": "Today", "path": "/tmp/verify.json"
    }"#;
    let src = write_legacy_json("migrate_verify", legacy);
    let dst = temp_dest("migrate_verify_out");
    let report = migrate_legacy_file(&src, &dst, false).unwrap();
    assert_eq!(report.canonical_transactions_created, 1);
    assert_eq!(report.split_transaction_count, 1);
    assert_eq!(report.ignore_transaction_count, 1);

    let acc = Account::open(dst.clone()).unwrap();
    let a = vope(&acc, "A");
    assert_eq!(a.transaction_ids.len(), 1);
    let ignore = acc.get_portfolio().view_ignore();
    assert_eq!(ignore.transaction_ids.len(), 1);
    assert_eq!(a.transaction_ids[0], ignore.transaction_ids[0]);
    let _ = fs::remove_file(&src);
    let _ = fs::remove_file(&dst);
}

#[test]
fn migration_reports_indivisible_split_discrepancy_without_altering_balances() {
    // $0.01 across 2 buckets: the truncated share is 0 cents each; the
    // leftover 1 minor unit is reported, never absorbed. Original amounts and
    // persisted balances stay verbatim.
    let legacy = r#"{
        "port": {
            "envelopes": [
                { "name": "A", "budget": { "amount": 0.0 }, "actual_amount": { "amount": 0.0 },
                  "transactions": ["2023-01-01 | Odd | $0.01"] },
                { "name": "B", "budget": { "amount": 0.0 }, "actual_amount": { "amount": 0.0 },
                  "transactions": ["2023-01-01 | Odd | $0.01"] }
            ],
            "ignored": { "name": "Ignore", "budget": { "amount": 0.0 }, "actual_amount": { "amount": 0.0 }, "transactions": [] },
            "budgeted": { "amount": 0.0 }, "holdings": { "amount": 0.0 }
        },
        "name": "OddTest", "date": "Today", "path": "/tmp/odd.json"
    }"#;
    let src = write_legacy_json("migrate_odd", legacy);
    let dst = temp_dest("migrate_odd_out");
    let report = migrate_legacy_file(&src, &dst, false).unwrap();
    assert_eq!(report.allocation_discrepancy_count, 1);
    assert_eq!(report.total_original_amount_minor, 1);
    assert_eq!(report.total_allocated_amount_minor, 0);
    assert!(
        report
            .warnings
            .iter()
            .any(|w| w.contains("leftover 1 minor units")),
        "disclosed: {:?}",
        report.warnings
    );

    let acc = Account::open(dst.clone()).unwrap();
    let a = vope(&acc, "A");
    let b = vope(&acc, "B");
    assert_eq!(
        allocation_of(&acc, "A", &a.transaction_ids[0]),
        m(0),
        "no invented amount"
    );
    assert_eq!(allocation_of(&acc, "B", &b.transaction_ids[0]), m(0));
    assert_eq!(a.actual_amount, m(0), "balance untouched");
    // The canonical record keeps the original amount.
    let rec = acc
        .get_portfolio()
        .view_transactions()
        .get(&a.transaction_ids[0])
        .unwrap();
    assert_eq!(rec.amount(), m(1));
    let _ = fs::remove_file(&src);
    let _ = fs::remove_file(&dst);
}

#[test]
fn migration_counts_unmigratable_records() {
    // One garbage string alongside good ones: it is counted and disclosed,
    // and the good data still migrates.
    let legacy = r#"{
        "port": {
            "envelopes": [
                { "name": "A", "budget": { "amount": 10.0 }, "actual_amount": { "amount": -5.00 },
                  "transactions": [
                      "2023-01-01 | Good | $-5.00",
                      "this is not a transaction"
                  ] }
            ],
            "ignored": { "name": "Ignore", "budget": { "amount": 0.0 }, "actual_amount": { "amount": 0.0 }, "transactions": [] },
            "budgeted": { "amount": 10.0 }, "holdings": { "amount": -5.00 }
        },
        "name": "BadRec", "date": "Today", "path": "/tmp/bad.json"
    }"#;
    let src = write_legacy_json("migrate_bad", legacy);
    let dst = temp_dest("migrate_bad_out");
    let report = migrate_legacy_file(&src, &dst, false).unwrap();
    assert_eq!(report.unmigratable_record_count, 1);
    assert_eq!(report.legacy_transaction_occurrences, 2);
    assert_eq!(report.canonical_transactions_created, 1);
    assert!(
        report.warnings.iter().any(|w| w.contains("un-migratable")),
        "disclosed: {:?}",
        report.warnings
    );
    let acc = Account::open(dst.clone()).unwrap();
    let a = vope(&acc, "A");
    assert_eq!(a.transaction_ids.len(), 1);
    assert_eq!(a.actual_amount, m(-500));
    let _ = fs::remove_file(&src);
    let _ = fs::remove_file(&dst);
}

#[test]
fn migration_preserves_envelope_names_verbatim_including_typos() {
    // The live account contains the typo "Mortgate"; migration must preserve
    // display names exactly (including typos) — only ids are namespaced.
    let legacy = r#"{
        "port": {
            "envelopes": [
                { "name": "Mortgate", "budget": { "amount": 1200.0 }, "actual_amount": { "amount": -340.25 }, "transactions": [] }
            ],
            "ignored": { "name": "Ignore", "budget": { "amount": 0.0 }, "actual_amount": { "amount": 0.0 }, "transactions": [] },
            "budgeted": { "amount": 1200.0 }, "holdings": { "amount": -340.25 }
        },
        "name": "TypoTest", "date": "Today", "path": "/tmp/typo.json"
    }"#;
    let src = write_legacy_json("migrate_typo", legacy);
    let dst = temp_dest("migrate_typo_out");
    migrate_legacy_file(&src, &dst, false).unwrap();
    let acc = Account::open(dst.clone()).unwrap();
    let names: Vec<String> = acc
        .get_portfolio()
        .view_vopes()
        .values()
        .map(|v| v.name.clone())
        .collect();
    assert!(names.contains(&"Mortgate".to_string()));
    // The id is the slug of the (typo'd) name — ids are namespaced, names
    // are verbatim.
    assert!(acc.get_portfolio().view_vopes().contains_key("mortgate"));
    assert_eq!(vope(&acc, "Mortgate").budget, m(120000));
    assert_eq!(vope(&acc, "Mortgate").actual_amount, m(-34025));
    let _ = fs::remove_file(&src);
    let _ = fs::remove_file(&dst);
}

#[test]
fn migration_ids_are_deterministic_across_runs() {
    // Stable ids must not depend on run, platform, or hash seed (transaction
    // ids are SHA-256 fingerprints of the content; envelope ids are slugs of
    // the names). Two migrations of identical content must produce identical
    // ids.
    let src1 = temp_account_copy("migrate_det1");
    let src2 = temp_account_copy("migrate_det2");
    let dst1 = temp_dest("migrate_det1_out");
    let dst2 = temp_dest("migrate_det2_out");
    migrate_legacy_file(&src1, &dst1, false).unwrap();
    migrate_legacy_file(&src2, &dst2, false).unwrap();

    let a1 = Account::open(dst1.clone()).unwrap();
    let a2 = Account::open(dst2.clone()).unwrap();

    let mut tx_ids1: Vec<&str> = a1
        .get_portfolio()
        .view_transactions()
        .keys()
        .map(|s| s.as_str())
        .collect();
    let mut tx_ids2: Vec<&str> = a2
        .get_portfolio()
        .view_transactions()
        .keys()
        .map(|s| s.as_str())
        .collect();
    tx_ids1.sort();
    tx_ids2.sort();
    assert_eq!(tx_ids1, tx_ids2);

    let mut env_ids1: Vec<&str> = a1
        .get_portfolio()
        .view_vopes()
        .keys()
        .map(|s| s.as_str())
        .collect();
    let mut env_ids2: Vec<&str> = a2
        .get_portfolio()
        .view_vopes()
        .keys()
        .map(|s| s.as_str())
        .collect();
    env_ids1.sort();
    env_ids2.sort();
    assert_eq!(env_ids1, env_ids2);
    let _ = fs::remove_file(&src1);
    let _ = fs::remove_file(&src2);
    let _ = fs::remove_file(&dst1);
    let _ = fs::remove_file(&dst2);
}

#[test]
fn migration_report_is_serializable_and_displayable() {
    let (_src, _dst, report) = migrate_fixture("migrate_report");
    let s = report.to_string();
    assert!(s.contains("Migration report"));
    assert!(s.contains("envelopes:   4 legacy -> 4 migrated"));
    let json = serde_json::to_string(&report).unwrap();
    let back: MigrationReport = serde_json::from_str(&json).unwrap();
    assert_eq!(back, report, "report must survive a serde round-trip");
    let _ = fs::remove_file(&report.source_path);
    let _ = fs::remove_file(&report.destination_path);
}

#[test]
fn migrated_file_uses_integer_money_and_v2_structure() {
    let (_src, dst, _report) = migrate_fixture("migrate_wire");
    let raw = fs::read_to_string(&dst).unwrap();
    let v: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(v["schema_version"], 2);
    assert_eq!(v["name"], "Fixture Account");
    assert_eq!(v["date"], "Today");
    assert!(v["users"].is_object());

    // Phase 2b wire shape: the portfolio is flattened at the top level.
    assert!(v["envelopes"].is_object());
    assert!(v["transactions"].is_object());
    assert_eq!(v["ignore"]["id"], "system:ignore");
    assert!(v["pending_transaction_ids"].is_array());
    assert!(v["undo_stack"].is_array());
    assert!(v["port"].is_null(), "no nested port object");

    // Integer money keys on envelopes; envelopes carry no allocations.
    let env = &v["envelopes"]["groceries"];
    assert!(env["budget_minor"].is_i64());
    assert!(env["actual_amount_minor"].is_i64());
    assert!(env["transaction_ids"].is_array());
    assert!(env["allocations"].is_null());

    // Canonical records are tagged bank transactions with transaction-side
    // allocations keyed by envelope id.
    let rec = v["transactions"]
        .as_object()
        .unwrap()
        .values()
        .next()
        .unwrap();
    assert_eq!(rec["type"], "bank");
    assert!(rec["amount_minor"].is_i64());
    assert!(rec["note"].is_null());
    assert!(rec["allocations"].is_object());
    for a in rec["allocations"].as_object().unwrap().values() {
        assert!(a["amount_minor"].is_i64());
        assert!(a["assigned_by"].is_null());
        assert!(a["assigned_at"].is_null());
    }

    // No legacy float money anywhere, and no pipe-delimited strings.
    assert!(
        !raw.contains("\"amount\":"),
        "no float money on the v2 wire"
    );
    assert!(!raw.contains(" | "), "no legacy pipe-delimited strings");
    let _ = fs::remove_file(&dst);
}

#[test]
fn migrated_account_reopens_clean_and_balance_diffs_are_diagnostic_only() {
    let (_src, dst, _report) = migrate_fixture("migrate_reopen");
    let acc = Account::open(dst.clone()).unwrap();
    let report = validation::validate_account(&acc);
    assert!(
        report.is_clean(),
        "migrated fixture must validate clean: {}",
        report
    );

    // Persisted balances intentionally differ from allocation sums (legacy
    // actuals were never allocation sums): diagnostics, not errors.
    let diags = validation::validate_balances(&acc);
    assert!(!diags.is_empty());
    let g = diags.iter().find(|d| d.vope_name == "Groceries").unwrap();
    assert_eq!(g.persisted, m(-9854));
    assert_eq!(g.recomputed, m(-8354));
    assert_eq!(g.difference, m(-1500));
    let _ = fs::remove_file(&dst);
}

// ---------------------------------------------------------------------------
// 12. Validation layer (errors block load; warnings never do; nothing repairs)
// ---------------------------------------------------------------------------

#[test]
fn validation_blocks_dangling_transaction_reference() {
    let p = mutated_migrated_json("val_dangling", |v| {
        v["transactions"] = serde_json::json!({});
    });
    match Account::open(p).unwrap_err() {
        AccountError::InvalidAccount { issues, .. } => {
            assert!(
                issues
                    .iter()
                    .any(|s| s.contains("dangling_transaction_reference")),
                "issues: {:?}",
                issues
            );
        }
        other => panic!("expected InvalidAccount, got {:?}", other),
    }
}

#[test]
fn validation_blocks_duplicate_canonical_transactions() {
    // The same bank record stored under a second (non-fingerprint) key.
    let p = mutated_migrated_json("val_dup", |v| {
        let txs = v["transactions"].as_object().unwrap().clone();
        let (k, rec) = txs.iter().next().unwrap();
        v["transactions"][format!("dup:{}", k)] = rec.clone();
    });
    match Account::open(p).unwrap_err() {
        AccountError::InvalidAccount { issues, .. } => {
            assert!(
                issues
                    .iter()
                    .any(|s| s.contains("duplicate_canonical_transaction")),
                "issues: {:?}",
                issues
            );
        }
        other => panic!("expected InvalidAccount, got {:?}", other),
    }
}

#[test]
fn validation_blocks_empty_transaction_id() {
    let p = mutated_migrated_json("val_emptyid", |v| {
        let rec = v["transactions"]
            .as_object()
            .unwrap()
            .values()
            .next()
            .unwrap()
            .clone();
        v["transactions"][""] = rec;
    });
    match Account::open(p).unwrap_err() {
        AccountError::InvalidAccount { issues, .. } => {
            assert!(
                issues.iter().any(|s| s.contains("empty_transaction_id")),
                "issues: {:?}",
                issues
            );
        }
        other => panic!("expected InvalidAccount, got {:?}", other),
    }
}

#[test]
fn validation_blocks_ignore_bucket_among_envelopes() {
    // The Ignore bucket must never appear inside the envelopes map.
    let p = mutated_migrated_json("val_ignore_env", |v| {
        v["envelopes"]["system:ignore"] = serde_json::json!({
            "name": "Evil", "budget_minor": 0,
            "actual_amount_minor": 0, "transaction_ids": []
        });
    });
    match Account::open(p).unwrap_err() {
        AccountError::InvalidAccount { issues, .. } => {
            assert!(
                issues
                    .iter()
                    .any(|s| s.contains("ignore_bucket_in_envelopes")),
                "issues: {:?}",
                issues
            );
        }
        other => panic!("expected InvalidAccount, got {:?}", other),
    }
}

#[test]
fn validation_allocation_mismatch_is_a_warning_not_an_error() {
    let p = mutated_migrated_json("val_mismatch", |v| {
        let txs = v["transactions"].as_object_mut().unwrap();
        let (_, rec) = txs
            .iter_mut()
            .find(|(_, r)| r["description"] == "Split Vendor Co")
            .unwrap();
        rec["allocations"]["groceries"]["amount_minor"] = serde_json::json!(999999);
    });
    // Loads fine: warnings never block. Note `is_clean()` only tracks
    // ERRORS — warnings do not make a report unclean.
    let acc = Account::open(p).unwrap();
    let report = validation::validate_account(&acc);
    assert!(!report.issues().is_empty());
    assert!(
        report
            .warnings()
            .iter()
            .any(|w| w.code == "allocation_sum_mismatch"),
        "warnings: {:?}",
        report.warnings()
    );
    assert!(report.errors().is_empty());
}

#[test]
fn validation_money_sanity_bound_is_a_warning() {
    // NOTE: mutating a transaction's amount would also break its fingerprint
    // key (a separate ERROR), so the sanity warning is exercised via an
    // envelope budget instead — same code, no fingerprint side effects.
    let p = mutated_migrated_json("val_sanity", |v| {
        v["envelopes"]["groceries"]["budget_minor"] = serde_json::json!(2_000_000_000_000i64);
    });
    let acc = Account::open(p).unwrap();
    let report = validation::validate_account(&acc);
    assert!(
        report
            .warnings()
            .iter()
            .any(|w| w.code == "money_out_of_sane_range"),
        "warnings: {:?}",
        report.warnings()
    );
    assert!(report.errors().is_empty());
}

#[test]
fn validation_never_flags_overdrawn_or_negative_values() {
    // The fixture has 2 overdrawn envelopes and negative amounts throughout;
    // a clean account must load with zero errors AND zero warnings.
    let (acc, dst) = migrated_account("val_negative");
    let report = validation::validate_account(&acc);
    assert!(report.is_clean());
    assert!(report.errors().is_empty());
    assert!(report.warnings().is_empty());
    let _ = fs::remove_file(&dst);
}

#[test]
fn validate_balances_never_repairs() {
    let (acc, dst) = migrated_account("val_norepair");
    let before = serde_json::to_string(&acc).unwrap();
    let diags = validation::validate_balances(&acc);
    assert!(
        !diags.is_empty(),
        "fixture balances differ from allocation sums"
    );
    // Diagnostics must not mutate anything — persisted balances stay
    // authoritative even when they disagree with allocations.
    assert_eq!(before, serde_json::to_string(&acc).unwrap());
    let _ = fs::remove_file(&dst);
}

// ---------------------------------------------------------------------------
// 13. CSV import
// ---------------------------------------------------------------------------

#[test]
fn csv_parse_reads_dates_descriptions_and_amounts() {
    let path = csv_fixture("sample_import.csv");
    let list = app::transaction::parse_transactions(&path).unwrap();
    assert_eq!(list.len(), 4);
    assert_eq!(list[0].date(), date(2023, 1, 5));
    assert_eq!(list[0].description(), "Fixture Market");
    assert_eq!(list[0].amount(), m(-4210));
    assert_eq!(list[1].description(), "Fixture Fuel, Premium");
    assert_eq!(list[1].amount(), m(-5575));
    assert_eq!(list[2].description(), "Paycheck Direct Deposit");
    assert_eq!(list[2].amount(), m(125000));
    // KNOWN-BUG (briefing B10): unparsable amounts silently become $0.00.
    // Pinned intentionally; the fix belongs to Phase 3 (import workflow).
    assert_eq!(list[3].description(), "Bad Amount Row");
    assert_eq!(list[3].amount(), m(0));
    // Parsed records are unallocated bank records; their map key (the
    // fingerprint) is attached when they are catalogued.
    assert!(list
        .iter()
        .all(|t| matches!(t, Transaction::Bank(b) if b.allocations.is_empty())));
}

#[test]
fn csv_parsed_transactions_survive_assignment_roundtrip() {
    let path = temp_csv(
        "assign_roundtrip",
        "Date,Description,Amount\n01/05/2023,Fixture Market,-42.10\n",
    );
    let mut list = app::transaction::parse_transactions(&path).unwrap();
    fs::remove_file(&path).unwrap();

    let (mut acc, dst) = migrated_account("csv_round");
    acc.get_portfolio().clean_transaction_list(&mut list);
    assert!(list.is_empty(), "existing transaction must be filtered out");

    let path = temp_csv(
        "assign_roundtrip2",
        "Date,Description,Amount\n03/10/2023,Brand New Store,-12.34\n",
    );
    let mut list = app::transaction::parse_transactions(&path).unwrap();
    fs::remove_file(&path).unwrap();
    acc.get_portfolio().clean_transaction_list(&mut list);
    assert_eq!(list.len(), 1);
    acc.get_portfolio_mut()
        .assign_transaction(&[("Groceries", 1.0)], &list[0], false)
        .unwrap();
    let hist = acc.get_portfolio().get_vope_history("Groceries").unwrap();
    assert_eq!(hist.len(), 5);
    assert!(hist.iter().any(|t| {
        t.date() == date(2023, 3, 10)
            && t.description() == "Brand New Store"
            && t.amount() == m(-1234)
    }));
    let _ = fs::remove_file(&dst);
}

#[test]
#[should_panic]
fn csv_malformed_date_panics() {
    // KNOWN-BUG (briefing B10): the CSV importer unwraps date parsing, so a
    // malformed date panics the whole import. Pinned intentionally.
    let path = temp_csv(
        "csv_bad_date",
        "Date,Description,Amount\nnot-a-date,Whatever,-1.00\n",
    );
    let _ = app::transaction::parse_transactions(&path).unwrap();
    let _ = fs::remove_file(&path);
}

// ---------------------------------------------------------------------------
// 14. Display
// ---------------------------------------------------------------------------

#[test]
fn portfolio_to_string_lists_totals_and_vopes() {
    let (acc, dst) = migrated_account("display");
    let s = acc.get_portfolio().to_string();
    assert!(s.contains("Budgeted: $750.00"));
    assert!(s.contains("Holdings: $1037.32"));
    assert!(s.contains("Groceries | $-98.54 | $400.00"));
    assert!(
        !s.contains("Ignore |"),
        "the ignore bucket is not an envelope"
    );
    let _ = fs::remove_file(&dst);
}

// ---------------------------------------------------------------------------
// 15. Persistence (Phase 1 contract, re-pinned on the v2 file format)
// ---------------------------------------------------------------------------

#[test]
fn open_reads_from_supplied_path_and_never_writes() {
    let (_acc0, dst) = migrated_account("persist_open");
    let before = fs::read(&dst).unwrap();
    let acc = Account::open(dst.clone()).unwrap();
    assert_eq!(fs::read(&dst).unwrap(), before, "open() must not write");
    assert_eq!(acc.get_path(), dst.as_path());
    assert_eq!(acc.get_name(), "Fixture Account");
}

#[test]
fn open_on_nonexistent_path_returns_err() {
    // open() must honor its path argument and fail cleanly (no writes, no
    // panic) when the file does not exist.
    let missing = temp_dest("persist_missing");
    match Account::open(missing.clone()) {
        Err(AccountError::Io { path, .. }) => assert_eq!(path, missing),
        other => panic!("expected Io error, got {:?}", other),
    }
    // Nothing was created at the missing path.
    assert!(!missing.exists());
}

#[test]
fn save_writes_to_current_path() {
    let (mut acc, dst) = migrated_account("persist_save");
    acc.get_portfolio_mut().add_vope("Rent", m(100000)).unwrap();
    acc.save().expect("save to the current path must succeed");

    // `path` is runtime-only (serde-skipped), so reopen through open().
    let on_disk = Account::open(dst.clone()).unwrap();
    assert_eq!(on_disk.get_portfolio().view_vopes().len(), 5);
    assert_eq!(on_disk.get_path(), dst.as_path());
    // v2 wire: integer money, no floats.
    let raw = fs::read_to_string(&dst).unwrap();
    assert!(raw.contains("\"budget_minor\": 100000"));
    assert!(!raw.contains("\"amount\":"));
    let _ = fs::remove_file(&dst);
}

#[test]
fn save_as_writes_destination_and_updates_current_path() {
    let (mut acc, _dst) = migrated_account("persist_saveas");
    let new_path = temp_dest("persist_saveas_new");
    acc.save_as(&new_path).expect("save_as must succeed");
    assert!(new_path.exists());
    assert_eq!(
        acc.get_path(),
        new_path.as_path(),
        "path updates on success"
    );

    let on_disk: Account = serde_json::from_str(&fs::read_to_string(&new_path).unwrap()).unwrap();
    assert_eq!(on_disk.get_name(), "Fixture Account");
    let _ = fs::remove_file(&new_path);
}

#[test]
fn save_as_propagates_write_errors() {
    let (mut acc, _dst) = migrated_account("persist_saveas_err");
    // A destination inside a non-existent directory must fail.
    let mut bad = std::env::temp_dir();
    bad.push(format!(
        "moneyman_regression_{}_no_such_dir",
        std::process::id()
    ));
    bad.push("subdir.json");
    let res = acc.save_as(&bad);
    assert!(res.is_err());
    // Current path must NOT change on failure.
    assert_eq!(acc.get_path(), _dst.as_path());
}

#[test]
fn atomic_save_leaves_no_temp_files_and_valid_content() {
    let (mut acc, dst) = migrated_account("persist_atomic");
    acc.get_portfolio_mut().add_vope("Rent", m(50000)).unwrap();
    acc.save().unwrap();

    // No stray temp files beside the account.
    let dir = dst.parent().unwrap();
    let file_name = dst.file_name().unwrap().to_str().unwrap();
    let stray: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| {
            e.file_name().to_str().unwrap().contains(file_name)
                && e.file_name().to_str().unwrap() != file_name
        })
        .collect();
    assert!(
        stray.is_empty(),
        "temp files must be cleaned up: {:?}",
        stray
    );

    // Content is valid v2.
    let raw = fs::read_to_string(&dst).unwrap();
    let v: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(v["schema_version"], 2);
    let _ = fs::remove_file(&dst);
}

#[test]
fn save_as_replaces_destination_atomically() {
    let (mut acc, _dst) = migrated_account("persist_replace");
    let dest = temp_dest("persist_replace_dest");
    fs::write(&dest, "OLD CONTENT").unwrap();
    acc.save_as(&dest).unwrap();
    let raw = fs::read_to_string(&dest).unwrap();
    assert!(raw.contains("\"schema_version\": 2"));
    assert!(!raw.contains("OLD CONTENT"));
    let _ = fs::remove_file(&dest);
}

#[test]
fn failed_save_preserves_original_and_cleans_temp() {
    // The post-write/pre-rename window: destination is an existing empty
    // directory, so rename(tmp, dest) cannot succeed. The original file must
    // survive and no temp file may be left behind.
    let (mut acc, dst) = migrated_account("persist_fail");
    acc.get_portfolio_mut().add_vope("Rent", m(1000)).unwrap();

    let mut dir_dest = std::env::temp_dir();
    dir_dest.push(format!(
        "moneyman_regression_{}_atomic_fail_dir",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir_dest);
    fs::create_dir(&dir_dest).unwrap();

    let res = acc.save_as(&dir_dest);
    assert!(res.is_err(), "renaming over a directory must fail");

    // Original (current) file untouched.
    let raw = fs::read_to_string(&dst).unwrap();
    assert!(raw.contains("\"schema_version\": 2"));
    // No partial destination inside the directory.
    assert!(fs::read_dir(&dir_dest).unwrap().next().is_none());
    // No temp file left behind for the (directory) destination name.
    let dir_name = dir_dest.file_name().unwrap().to_str().unwrap();
    let stray: Vec<_> = fs::read_dir(std::env::temp_dir())
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| {
            let n = e.file_name().to_str().unwrap().to_string();
            n.contains("atomic_fail_dir") && n != dir_name
        })
        .collect();
    assert!(stray.is_empty(), "no temp files may remain: {:?}", stray);

    fs::remove_dir(&dir_dest).unwrap();
    let _ = fs::remove_file(&dst);
}

#[test]
fn failed_migration_leaves_source_untouched_and_no_partial_destination() {
    // Destination is an existing empty directory (overwrite authorized so the
    // destination-existence check passes): the atomic write's rename cannot
    // replace a directory, so the migration fails after staging.
    let src = temp_account_copy("migrate_fail");
    let before = fs::read(&src).unwrap();
    let mut dir_dest = std::env::temp_dir();
    dir_dest.push(format!(
        "moneyman_regression_{}_migrate_fail_dir",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir_dest);
    fs::create_dir(&dir_dest).unwrap();

    let err = migrate_legacy_file(&src, &dir_dest, true).unwrap_err();
    assert!(matches!(err, MigrationError::WriteFailed { .. }));

    assert_eq!(fs::read(&src).unwrap(), before, "source must be untouched");
    assert!(
        fs::read_dir(&dir_dest).unwrap().next().is_none(),
        "no partial destination"
    );
    fs::remove_dir(&dir_dest).unwrap();
    let _ = fs::remove_file(&src);
}

// ---------------------------------------------------------------------------
// 16. Reopen round-trip (save -> open preserves everything)
// ---------------------------------------------------------------------------

#[test]
fn reopened_saved_account_preserves_all_data() {
    let (mut acc, dst) = migrated_account("persist_reopen");
    acc.get_portfolio_mut().add_vope("Rent", m(100000)).unwrap();
    acc.get_portfolio_mut()
        .assign_transaction(
            &[("Groceries", 1.0)],
            &tx(2023, 7, 1, "Reopen Check", -4250),
            false,
        )
        .unwrap();
    acc.save().expect("save before reopen");

    let reopened = Account::open(dst.clone()).expect("reopen must succeed");
    assert_eq!(reopened.get_name(), acc.get_name());
    assert_eq!(reopened.get_path(), dst.as_path());
    let rp = reopened.get_portfolio();
    assert_eq!(rp.view_vopes().len(), 5);
    assert_eq!(rp.view_budgeted(), m(175000));
    assert_eq!(rp.view_holdings(), acc.get_portfolio().view_holdings());
    let g = rp
        .view_vopes()
        .values()
        .find(|v| v.name == "Groceries")
        .unwrap();
    assert_eq!(g.actual_amount, m(-9854 - 4250));
    // The assignment survived as a canonical record + reference + allocation.
    assert_eq!(g.transaction_ids.len(), 5);
    let hist = reopened
        .get_portfolio()
        .get_vope_history("Groceries")
        .unwrap();
    assert!(hist.iter().any(|t| {
        t.date() == date(2023, 7, 1) && t.description() == "Reopen Check" && t.amount() == m(-4250)
    }));
    let _ = fs::remove_file(&dst);
}
