//! Phase 6a-fix: `Money::parse` accepts amounts under one dollar written
//! without a leading zero (".11", "-.50", "$.99"), so real bank exports
//! (interest payments, micro-deposits) import without row errors.
//!
//! Everything previously accepted still parses identically; everything
//! previously rejected (with its [`MoneyError`] variant) is still rejected.

use std::io::Cursor;
use std::path::PathBuf;

use app::fingerprint;
use app::money::{Money, MoneyError};
use app::Account;

/// Fresh empty v2 account in a private temp dir (never the real data dir).
fn open_empty_account(tag: &str) -> Account {
    let dir: PathBuf = std::env::temp_dir().join(format!(
        "money_man_phase6afix_{tag}_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let path = dir.join("acc.json");
    std::fs::write(
        &path,
        r#"{"schema_version":2,"name":"Test Account","date":"Today","users":{},"envelopes":{},"ignore":{"id":"system:ignore","name":"Ignore","budget_minor":0,"actual_amount_minor":0,"transaction_ids":[],"allocations":[]},"transactions":{},"pending_transaction_ids":[],"undo_stack":[]}"#,
    )
    .expect("write account");
    Account::open(path).expect("open empty account")
}

/// Six fabricated rows exercising the leading-zero-less forms plus the
/// thousands separator (quoted, as a real CSV export would write it).
const SUB_DOLLAR_CSV: &str = "\
Date,Description,Amount
01/15/2024,Interest payment,.11
01/16/2024,Micro deposit refund,-.50
01/17/2024,Sign-on bonus,$.99
01/18/2024,Fee reversal,-.01
01/19/2024,Tip jar payout,5.00
01/20/2024,Large statement refund,\"-1,234.56\"
";

#[test]
fn parse_accepts_sub_dollar_amounts() {
    assert_eq!(Money::parse(".5").unwrap(), Money::from_minor_units(50));
    assert_eq!(Money::parse(".50").unwrap(), Money::from_minor_units(50));
    assert_eq!(Money::parse("-.11").unwrap(), Money::from_minor_units(-11));
    assert_eq!(Money::parse("+.07").unwrap(), Money::from_minor_units(7));
    assert_eq!(Money::parse("$.99").unwrap(), Money::from_minor_units(99));
    // Mirrors the existing leniency for "$-5.00" / "-$1.99".
    assert_eq!(Money::parse("-$.99").unwrap(), Money::from_minor_units(-99));
    assert!(Money::parse("-$..99").is_err());
    // Identical to their zero-padded twins.
    assert_eq!(Money::parse(".11").unwrap(), Money::parse("0.11").unwrap());
    assert_eq!(
        Money::parse("-.50").unwrap(),
        Money::parse("-0.50").unwrap()
    );
    assert_eq!(Money::parse("$.99").unwrap(), Money::parse("0.99").unwrap());
}

#[test]
fn parse_still_rejects_invalid_input() {
    assert!(matches!(Money::parse(""), Err(MoneyError::Empty)));
    assert!(matches!(Money::parse("."), Err(MoneyError::Invalid(_))));
    assert!(matches!(Money::parse("-."), Err(MoneyError::Invalid(_))));
    assert!(matches!(Money::parse("$"), Err(MoneyError::Empty)));
    assert!(matches!(Money::parse("-"), Err(MoneyError::Empty)));
    assert!(matches!(Money::parse("1."), Err(MoneyError::Invalid(_))));
    assert!(matches!(
        Money::parse(".123"),
        Err(MoneyError::TooManyDecimals(_))
    ));
    assert!(matches!(Money::parse("1e3"), Err(MoneyError::Invalid(_))));
    assert!(matches!(
        Money::parse("--1.00"),
        Err(MoneyError::Invalid(_))
    ));
    assert!(matches!(Money::parse("1.2.3"), Err(MoneyError::Invalid(_))));
    assert!(matches!(Money::parse("abc"), Err(MoneyError::Invalid(_))));
}

#[test]
fn previously_accepted_inputs_parse_identically() {
    assert_eq!(
        Money::parse("12.34").unwrap(),
        Money::from_minor_units(1234)
    );
    assert_eq!(
        Money::parse("-12.34").unwrap(),
        Money::from_minor_units(-1234)
    );
    assert_eq!(Money::parse("0.01").unwrap(), Money::from_minor_units(1));
    assert_eq!(Money::parse("100").unwrap(), Money::from_minor_units(10000));
    assert_eq!(
        Money::parse("$-5.00").unwrap(),
        Money::from_minor_units(-500)
    );
    assert_eq!(
        Money::parse("- $1,234.56").unwrap(),
        Money::from_minor_units(-123456)
    );
    assert!(matches!(
        Money::parse("12.345"),
        Err(MoneyError::TooManyDecimals(_))
    ));
    assert!(matches!(
        Money::parse("99999999999999999999.00"),
        Err(MoneyError::Overflow(_))
    ));
}

#[test]
fn legacy_decimal_str_accepts_missing_leading_zero() {
    // Migration-only helper: same leading-zero leniency, rounding unchanged.
    assert_eq!(
        Money::from_legacy_decimal_str(".5").unwrap(),
        Money::from_minor_units(50)
    );
    assert_eq!(
        Money::from_legacy_decimal_str(".11").unwrap(),
        Money::from_minor_units(11)
    );
    assert_eq!(
        Money::from_legacy_decimal_str("-.50").unwrap(),
        Money::from_minor_units(-50)
    );
    assert_eq!(
        Money::from_legacy_decimal_str("2.675").unwrap(),
        Money::from_minor_units(268)
    );
}

#[test]
fn csv_import_accepts_sub_dollar_amounts() {
    let mut acc = open_empty_account("import");
    let report = acc
        .import_csv_reader(Cursor::new(SUB_DOLLAR_CSV))
        .expect("import");
    assert_eq!(
        report.row_errors,
        Vec::<app::import::RowError>::new(),
        "row errors: {:?}",
        report.row_errors
    );
    assert_eq!(report.rows_read, 6);
    assert_eq!(report.imported, 6);
    assert_eq!(report.already_known, 0);
    assert_eq!(report.duplicate_in_file, 0);
    // Exact minor units, oldest-first pending order (dates differ).
    let amounts: Vec<i64> = acc
        .pending_ids()
        .iter()
        .map(|id| {
            acc.get_transaction(id)
                .map(|t| t.amount().minor_units())
                .unwrap_or(0)
        })
        .collect();
    assert_eq!(amounts, vec![11, -50, 99, -1, 500, -123456]);
}

#[test]
fn sub_dollar_row_fingerprint_matches_padded_twin() {
    let date = chrono::NaiveDate::parse_from_str("2024-01-15", "%Y-%m-%d").unwrap();
    let id_sub =
        fingerprint::transaction_id(date, "Interest payment", Money::parse(".11").unwrap());
    let id_padded =
        fingerprint::transaction_id(date, "Interest payment", Money::parse("0.11").unwrap());
    assert_eq!(id_sub, id_padded);
    assert_eq!(Money::parse(".11").unwrap(), Money::parse("0.11").unwrap());

    // Import level: the padded twin of an imported row is already known.
    let mut acc = open_empty_account("twin");
    acc.import_csv_reader(Cursor::new(
        "Date,Description,Amount\n01/15/2024,Interest payment,.11\n",
    ))
    .expect("import");
    let report2 = acc
        .import_csv_reader(Cursor::new(
            "Date,Description,Amount\n01/15/2024,Interest payment,0.11\n",
        ))
        .expect("re-import");
    assert_eq!(report2.imported, 0);
    assert_eq!(report2.already_known, 1);
    assert_eq!(acc.pending_ids().len(), 1);
}
