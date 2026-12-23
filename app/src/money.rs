//! Integer minor-unit money (Phase 2).
//!
//! `Money` replaces the legacy float-backed `Dollar` type. All monetary values
//! stored in an account are integer counts of USD minor units (cents); there is
//! no authoritative floating-point money anywhere in the persistence layer.
//!
//! # Conversion policy
//!
//! * [`Money::parse`] accepts the legacy display syntax (`$`, `-`, `+`, `,`
//!   separators, surrounding whitespace) but requires at most two decimal
//!   places. Anything that cannot be represented exactly as cents is rejected
//!   with a [`MoneyError`]; **invalid input is never silently coerced to zero**.
//! * [`Money::from_f64_rounded`] is the *only* sanctioned float entry point.
//!   It is used exclusively by the legacy migration path, where envelope
//!   amounts arrive as floats (`f64`) and must be converted to cents
//!   (round-half-away-from-zero). It is documented as lossy and must never be
//!   used for new data.
//! * [`Money::from_legacy_decimal_str`] converts legacy transaction amount
//!   strings (`-?\d+\.\d+`, any number of decimals) to cents by rounding
//!   half-away-from-zero at the second decimal. Live legacy data never has
//!   more than two decimals; this exists so the migration can represent the
//!   most accurate recoverable value without panicking.
//! * Overflow: any conversion or arithmetic that would leave the `i64`
//!   minor-unit range is an error (or a `checked_*` method returning
//!   `None`). Operators (`+`, `-`, unary `-`, `+=`, `-=`) panic on overflow
//!   in ALL build modes (checked arithmetic + explicit panic; the release
//!   profile additionally enables `overflow-checks`); callers that must not
//!   panic use the checked variants.
//! * Negatives are valid throughout (overdrawn envelopes, refunds, negative
//!   budgets are all representable and are not rejected by any business rule).
//!
//! # Serialization
//!
//! `Money` serializes as a bare integer (minor units). Struct fields that hold
//! money use `_minor`-suffixed JSON keys (e.g. `budget_minor`,
//! `actual_amount_minor`, `amount_minor`) so the wire format is unambiguous.

use serde::{de, ser::Serializer, Deserialize, Serialize};
use std::{error, fmt, ops};

/// The result type for fallible money conversions.
pub type MoneyResult<T> = Result<T, MoneyError>;

/// Errors produced when converting external representations into [`Money`].
///
/// Every variant is a hard error: the caller decides how to handle it (the
/// migration path records it and refuses to invent a value). Nothing here ever
/// defaults to zero.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MoneyError {
    /// The input contained no amount at all (empty/whitespace-only, or only
    /// separators/symbols).
    Empty,
    /// The input is not a valid amount (bad syntax, second sign, embedded
    /// symbol, etc.). Carries the original input for diagnostics.
    Invalid(String),
    /// The input had more than two decimal places and cannot be represented
    /// exactly as cents. Carries the original input.
    TooManyDecimals(String),
    /// The value is outside the representable `i64` minor-unit range.
    /// Carries the original input.
    Overflow(String),
}

impl fmt::Display for MoneyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MoneyError::Empty => write!(f, "money input is empty"),
            MoneyError::Invalid(s) => write!(f, "invalid money amount: {:?}", s),
            MoneyError::TooManyDecimals(s) => {
                write!(f, "money amount {:?} has more than two decimal places", s)
            }
            MoneyError::Overflow(s) => {
                write!(f, "money amount {:?} overflows the i64 minor-unit range", s)
            }
        }
    }
}

impl error::Error for MoneyError {}

/// An exact amount of money in integer USD minor units (cents).
///
/// The field is private on purpose: all construction goes through methods that
/// enforce the conversion policy documented at the top of this module.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct Money {
    minor_units: i64,
}

impl Money {
    /// Zero dollars.
    pub const ZERO: Money = Money { minor_units: 0 };

    /// Wraps a raw minor-unit count. Use only when the value is already
    /// trusted (e.g. deserialization of a v2 file or internal arithmetic).
    pub const fn from_minor_units(minor_units: i64) -> Money {
        Money { minor_units }
    }

    /// The raw minor-unit (cents) count.
    pub const fn minor_units(&self) -> i64 {
        self.minor_units
    }

    /// Builds a `Money` from a strict decimal string.
    ///
    /// Accepted grammar (after trimming, and after removing `,` and spaces):
    /// optional sign, optional single `$` (before or after the sign), then
    /// either digits or NOTHING before the decimal point — provided the
    /// decimal point is followed by one or two digits. Examples:
    /// `"12.34"` -> 1234, `"-12.34"` -> -1234, `"0.01"` -> 1, `"100"` ->
    /// 10000, `"$-5.00"` -> -500, `"- $1,234.56"` -> -123456, `".5"` -> 50,
    /// `"-.11"` -> -11, `"+.07"` -> 7, `"$.99"` -> 99, `"-$.99"` -> -99.
    ///
    /// Rejected (never coerced): empty input, more than two decimals, a
    /// decimal point with no digits after it (`"."`, `"1."`), exponents,
    /// multiple signs, other symbols.
    pub fn parse(input: &str) -> MoneyResult<Money> {
        let cleaned = clean_amount(input);
        if cleaned.is_empty() {
            return Err(MoneyError::Empty);
        }

        // Strip at most one sign and one `$`, in either order (mirroring the
        // legacy `Dollar::from(&str)` leniency for `$-5.00` and `-$5.00`).
        // Repeated symbols/signs are rejected rather than silently absorbed.
        let mut negative = false;
        let mut seen_sign = false;
        let mut seen_dollar = false;
        let mut rest = cleaned.as_str();
        loop {
            let mut progressed = false;
            if let Some(stripped) = rest.strip_prefix('-') {
                if seen_sign {
                    return Err(MoneyError::Invalid(cleaned));
                }
                seen_sign = true;
                negative = true;
                rest = stripped;
                progressed = true;
            } else if let Some(stripped) = rest.strip_prefix('+') {
                if seen_sign {
                    return Err(MoneyError::Invalid(cleaned));
                }
                seen_sign = true;
                rest = stripped;
                progressed = true;
            }
            if let Some(stripped) = rest.strip_prefix('$') {
                if seen_dollar {
                    return Err(MoneyError::Invalid(cleaned));
                }
                seen_dollar = true;
                rest = stripped;
                progressed = true;
            }
            if !progressed {
                break;
            }
        }

        // Symbol/whitespace-only input carries no amount at all.
        if rest.is_empty() {
            return Err(MoneyError::Empty);
        }

        // Digits with an optional one-or-two-digit fraction.
        let (whole, frac) = match rest.split_once('.') {
            Some((w, fr)) => {
                let frac_ok =
                    !fr.is_empty() && fr.len() <= 2 && fr.bytes().all(|b| b.is_ascii_digit());
                if !frac_ok {
                    let too_many = fr.len() > 2 && fr.bytes().all(|b| b.is_ascii_digit());
                    return Err(if too_many {
                        MoneyError::TooManyDecimals(cleaned)
                    } else {
                        MoneyError::Invalid(cleaned)
                    });
                }
                (w, Some(fr))
            }
            None => (rest, None),
        };
        // An empty whole part is allowed ONLY when a valid fraction follows
        // (".5", "-.11", "$.99"): "." with no digits was already rejected by
        // the fraction check above, and a bare sign/symbol never reaches here.
        if !whole.bytes().all(|b| b.is_ascii_digit()) {
            return Err(MoneyError::Invalid(cleaned));
        }

        let whole_i: i64 = if whole.is_empty() {
            // ".5"-style input carries no integer digits.
            0
        } else {
            whole
                .parse()
                .map_err(|_| MoneyError::Overflow(cleaned.clone()))?
        };
        let frac_cents: i64 = match frac {
            Some(fr) => {
                // Pad to two digits so "7.5" means 750 cents, not 75.
                let padded = format!("{:0<2}", fr);
                padded
                    .parse()
                    .map_err(|_| MoneyError::Overflow(cleaned.clone()))?
            }
            None => 0,
        };
        let minor = whole_i
            .checked_mul(100)
            .and_then(|v| v.checked_add(frac_cents))
            .ok_or_else(|| MoneyError::Overflow(cleaned.clone()))?;
        let minor = if negative { -minor } else { minor };
        Ok(Money { minor_units: minor })
    }

    /// Converts a legacy `f32`/`f64` amount to exact cents by rounding
    /// half-away-from-zero at the second decimal.
    ///
    /// **Migration-only.** Floats cannot represent cents exactly, so this is
    /// lossy by construction; it exists because the legacy file format stores
    /// amounts as floats and the migration must preserve the most accurate
    /// recoverable representation. NaN/inf are rejected.
    pub fn from_f64_rounded(value: f64) -> MoneyResult<Money> {
        if !value.is_finite() {
            return Err(MoneyError::Invalid(value.to_string()));
        }
        // Round half away from zero on the *magnitude* so -1.005 and 1.005
        // convert symmetrically.
        let scaled = value * 100.0;
        let magnitude = scaled.abs();
        let rounded = (magnitude + 0.5).floor();
        let sign = if scaled < 0.0 { -1.0 } else { 1.0 };
        let minor = sign * rounded;
        if minor > i64::MAX as f64 || minor < i64::MIN as f64 {
            return Err(MoneyError::Overflow(value.to_string()));
        }
        Ok(Money {
            minor_units: minor as i64,
        })
    }

    /// Converts a legacy transaction amount string (e.g. `"-30.00"`, `"1.235"`)
    /// to cents, rounding half-away-from-zero beyond two decimals.
    ///
    /// Migration-only; see [`Money::from_f64_rounded`] for the policy. The
    /// legacy pipe format guarantees at least one decimal digit and a decimal
    /// point, so no currency symbols or separators are expected here.
    pub fn from_legacy_decimal_str(input: &str) -> MoneyResult<Money> {
        let s = input.trim();
        let mut negative = false;
        let mut rest = s;
        if let Some(stripped) = rest.strip_prefix('-') {
            negative = true;
            rest = stripped;
        } else if let Some(stripped) = rest.strip_prefix('+') {
            rest = stripped;
        }
        let (whole, frac) = match rest.split_once('.') {
            Some((w, f)) => (w, f),
            None => (rest, ""),
        };
        // Phase 6a-fix: an empty whole part is accepted when a fraction
        // follows (".5" -> 50), mirroring [`Money::parse`].
        if (!whole.is_empty() && !whole.bytes().all(|b| b.is_ascii_digit()))
            || !frac.bytes().all(|b| b.is_ascii_digit())
            || (whole.is_empty() && frac.is_empty())
        {
            return Err(MoneyError::Invalid(input.to_string()));
        }
        let whole_i: i128 = if whole.is_empty() {
            0
        } else {
            whole
                .parse()
                .map_err(|_| MoneyError::Overflow(input.to_string()))?
        };
        // Two decimal digits (padded, so "1.5" means 150 cents), then round
        // on the remainder (first extra digit >= 5 rounds the magnitude up).
        let frac2 = if frac.len() >= 2 { &frac[..2] } else { frac };
        let frac2_padded = format!("{:0<2}", frac2);
        let frac_cents: i128 = if frac2.is_empty() {
            0
        } else {
            frac2_padded
                .parse()
                .map_err(|_| MoneyError::Overflow(input.to_string()))?
        };
        let round_up = frac.len() > 2 && frac.as_bytes()[2] >= b'5';
        let mut minor = whole_i * 100 + frac_cents + i128::from(round_up);
        if negative {
            minor = -minor;
        }
        if minor > i64::MAX as i128 || minor < i64::MIN as i128 {
            return Err(MoneyError::Overflow(input.to_string()));
        }
        Ok(Money {
            minor_units: minor as i64,
        })
    }

    /// Lossy view as `f64` **for display/UI only** (pie charts, weights).
    /// Never use for persistence or arithmetic that must be exact.
    pub fn as_f64(&self) -> f64 {
        self.minor_units as f64 / 100.0
    }

    /// Lossy view as `f32` **for display/UI only** (legacy GUI widgets).
    /// Never use for persistence or arithmetic that must be exact.
    pub fn as_f32(&self) -> f32 {
        self.minor_units as f32 / 100.0
    }

    /// `true` when the amount is exactly zero.
    pub fn is_zero(&self) -> bool {
        self.minor_units == 0
    }

    /// `true` when the amount is negative (overdrawn, refund, etc.).
    pub fn is_negative(&self) -> bool {
        self.minor_units < 0
    }

    /// `true` when the amount is positive.
    pub fn is_positive(&self) -> bool {
        self.minor_units > 0
    }

    /// Checked addition; `None` on `i64` overflow.
    pub fn checked_add(&self, other: &Money) -> Option<Money> {
        self.minor_units
            .checked_add(other.minor_units)
            .map(Money::from_minor_units)
    }

    /// Checked subtraction; `None` on `i64` overflow.
    pub fn checked_sub(&self, other: &Money) -> Option<Money> {
        self.minor_units
            .checked_sub(other.minor_units)
            .map(Money::from_minor_units)
    }

    /// Checked negation; `None` only for `i64::MIN`.
    pub fn checked_neg(&self) -> Option<Money> {
        self.minor_units.checked_neg().map(Money::from_minor_units)
    }

    /// Absolute value as minor units (safe for `i64::MIN`).
    pub fn unsigned_abs(&self) -> u64 {
        self.minor_units.unsigned_abs()
    }
}

/// Removes `,` separators and all whitespace (legacy leniency), then trims.
fn clean_amount(input: &str) -> String {
    input
        .chars()
        .filter(|c| *c != ',' && !c.is_whitespace())
        .collect::<String>()
        .trim()
        .to_string()
}

impl fmt::Display for Money {
    /// Renders as `$<dollars>.<cents>` with the sign after the `$` for
    /// negatives (matching the legacy `Dollar` display, e.g. `$-42.10`).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let minor = self.minor_units;
        let sign = if minor < 0 { "-" } else { "" };
        let abs = minor.unsigned_abs() as i128;
        let dollars = abs / 100;
        let cents = abs % 100;
        write!(f, "${}{}.{:02}", sign, dollars, cents)
    }
}

impl Serialize for Money {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_i64(self.minor_units)
    }
}

impl<'de> Deserialize<'de> for Money {
    fn deserialize<D: de::Deserializer<'de>>(deserializer: D) -> Result<Money, D::Error> {
        let minor = i64::deserialize(deserializer)?;
        Ok(Money { minor_units: minor })
    }
}

// The arithmetic operators below panic on `i64` overflow in ALL build modes
// (checked ops + explicit panic), so a release build can never silently wrap
// a monetary amount. Use `checked_add`/`checked_sub`/`checked_neg` when the
// overflow is a handled case.
impl ops::Add for Money {
    type Output = Money;
    fn add(self, rhs: Money) -> Money {
        Money::from_minor_units(
            self.minor_units
                .checked_add(rhs.minor_units)
                .expect("Money addition overflowed i64 minor units"),
        )
    }
}

impl ops::Sub for Money {
    type Output = Money;
    fn sub(self, rhs: Money) -> Money {
        Money::from_minor_units(
            self.minor_units
                .checked_sub(rhs.minor_units)
                .expect("Money subtraction overflowed i64 minor units"),
        )
    }
}

impl ops::Neg for Money {
    type Output = Money;
    fn neg(self) -> Money {
        Money::from_minor_units(
            self.minor_units
                .checked_neg()
                .expect("Money negation overflowed i64 minor units"),
        )
    }
}

impl ops::AddAssign for Money {
    fn add_assign(&mut self, rhs: Money) {
        self.minor_units = self
            .minor_units
            .checked_add(rhs.minor_units)
            .expect("Money += overflowed i64 minor units");
    }
}

impl ops::SubAssign for Money {
    fn sub_assign(&mut self, rhs: Money) {
        self.minor_units = self
            .minor_units
            .checked_sub(rhs.minor_units)
            .expect("Money -= overflowed i64 minor units");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_strict_policy() {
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
        assert_eq!(Money::parse("-0.05").unwrap(), Money::from_minor_units(-5));
        assert_eq!(Money::parse("$5.00").unwrap(), Money::from_minor_units(500));
        assert_eq!(
            Money::parse("$-5.00").unwrap(),
            Money::from_minor_units(-500)
        );
        assert_eq!(
            Money::parse("-$5.00").unwrap(),
            Money::from_minor_units(-500)
        );
        assert_eq!(
            Money::parse("- $1,234.56").unwrap(),
            Money::from_minor_units(-123456)
        );
        assert_eq!(Money::parse(" 7.5 ").unwrap(), Money::from_minor_units(750));
        assert_eq!(Money::parse("+3.00").unwrap(), Money::from_minor_units(300));
        assert_eq!(Money::parse("-0.00").unwrap(), Money::ZERO);
    }

    #[test]
    fn parse_rejects_instead_of_coercing() {
        assert_eq!(Money::parse(""), Err(MoneyError::Empty));
        assert_eq!(Money::parse("   "), Err(MoneyError::Empty));
        assert_eq!(Money::parse("$"), Err(MoneyError::Empty));
        assert!(matches!(Money::parse("abc"), Err(MoneyError::Invalid(_))));
        assert!(matches!(
            Money::parse("12.345"),
            Err(MoneyError::TooManyDecimals(_))
        ));
        // Phase 6a-fix: ".5" moved out of the rejection list into the
        // acceptance list (50 minor units); see
        // parse_accepts_missing_leading_zero below.
        assert!(matches!(Money::parse("--5"), Err(MoneyError::Invalid(_))));
        assert!(matches!(Money::parse("1e3"), Err(MoneyError::Invalid(_))));
        assert!(matches!(Money::parse("12."), Err(MoneyError::Invalid(_))));
        assert!(matches!(
            Money::parse("99999999999999999999.00"),
            Err(MoneyError::Overflow(_))
        ));
    }

    #[test]
    fn parse_accepts_missing_leading_zero() {
        // Phase 6a-fix: bank amounts under one dollar written without a
        // leading zero (interest, micro-deposits) must parse.
        assert_eq!(Money::parse(".5").unwrap(), Money::from_minor_units(50));
        assert_eq!(Money::parse(".50").unwrap(), Money::from_minor_units(50));
        assert_eq!(Money::parse("-.11").unwrap(), Money::from_minor_units(-11));
        assert_eq!(Money::parse("+.07").unwrap(), Money::from_minor_units(7));
        assert_eq!(Money::parse("$.99").unwrap(), Money::from_minor_units(99));
        assert_eq!(Money::parse("-$.99").unwrap(), Money::from_minor_units(-99));
        // Identical to their zero-padded twins.
        assert_eq!(Money::parse(".11").unwrap(), Money::parse("0.11").unwrap());
        assert_eq!(
            Money::parse("-.50").unwrap(),
            Money::parse("-0.50").unwrap()
        );
    }

    #[test]
    fn float_rounding_half_away_from_zero() {
        assert_eq!(
            Money::from_f64_rounded(12.34).unwrap(),
            Money::from_minor_units(1234)
        );
        assert_eq!(
            Money::from_f64_rounded(-12.34).unwrap(),
            Money::from_minor_units(-1234)
        );
        assert_eq!(Money::from_f64_rounded(0.0).unwrap(), Money::ZERO);
        assert_eq!(
            Money::from_f64_rounded(0.01).unwrap(),
            Money::from_minor_units(1)
        );
        // Binary-float boundary note: decimal-boundary literals are
        // inherently ambiguous in binary floats. `1.005 * 100.0` lands at
        // 100.49999999999998578... (converts to 100 cents), while
        // `2.675 * 100.0` rounds to exactly 267.5 (converts to 268).
        // Real legacy amounts never exceed two decimals, so every real value
        // converts exactly (see migration tests).
        assert_eq!(
            Money::from_f64_rounded(1.005).unwrap(),
            Money::from_minor_units(100)
        );
        assert_eq!(
            Money::from_f64_rounded(-1.005).unwrap(),
            Money::from_minor_units(-100)
        );
        assert_eq!(
            Money::from_f64_rounded(2.675).unwrap(),
            Money::from_minor_units(268)
        );
        // Values with at most two decimals always convert exactly.
        assert_eq!(
            Money::from_f64_rounded(433.56).unwrap(),
            Money::from_minor_units(43356)
        );
        assert_eq!(
            Money::from_f64_rounded(-98.54).unwrap(),
            Money::from_minor_units(-9854)
        );
        assert_eq!(
            Money::from_f64_rounded(1250.01).unwrap(),
            Money::from_minor_units(125001)
        );
        assert!(Money::from_f64_rounded(f64::NAN).is_err());
        assert!(Money::from_f64_rounded(f64::INFINITY).is_err());
        assert!(Money::from_f64_rounded(1e18).is_err());
    }

    #[test]
    fn legacy_float_precision_123456_78_is_exact() {
        // Phase 2b step 4: legacy amounts are read as f64 (never f32), so a
        // value that is representable to the cent converts exactly.
        assert_eq!(
            Money::from_f64_rounded(123456.78).unwrap().minor_units(),
            12345678
        );
    }

    #[test]
    #[should_panic(expected = "Money addition overflowed")]
    fn add_panics_on_overflow() {
        let _ = Money::from_minor_units(i64::MAX) + Money::from_minor_units(1);
    }

    #[test]
    #[should_panic(expected = "Money subtraction overflowed")]
    fn sub_panics_on_overflow() {
        let _ = Money::from_minor_units(i64::MIN) - Money::from_minor_units(1);
    }

    #[test]
    #[should_panic(expected = "Money negation overflowed")]
    fn neg_panics_on_overflow() {
        let _ = -Money::from_minor_units(i64::MIN);
    }

    #[test]
    #[should_panic(expected = "Money += overflowed")]
    fn add_assign_panics_on_overflow() {
        let mut m = Money::from_minor_units(i64::MAX);
        m += Money::from_minor_units(1);
    }

    #[test]
    #[should_panic(expected = "Money -= overflowed")]
    fn sub_assign_panics_on_overflow() {
        let mut m = Money::from_minor_units(i64::MIN);
        m -= Money::from_minor_units(1);
    }

    #[test]
    fn legacy_decimal_strings() {
        assert_eq!(
            Money::from_legacy_decimal_str("-30.00").unwrap(),
            Money::from_minor_units(-3000)
        );
        assert_eq!(
            Money::from_legacy_decimal_str("1.235").unwrap(),
            Money::from_minor_units(124)
        );
        assert_eq!(
            Money::from_legacy_decimal_str("-1.235").unwrap(),
            Money::from_minor_units(-124)
        );
        assert_eq!(Money::from_legacy_decimal_str("0.00").unwrap(), Money::ZERO);
        assert_eq!(
            Money::from_legacy_decimal_str("0.005").unwrap(),
            Money::from_minor_units(1)
        );
        assert_eq!(
            Money::from_legacy_decimal_str("1.2").unwrap(),
            Money::from_minor_units(120)
        );
        // Single decimal digit pads to cents ("1.5" = 150 cents, not 105).
        assert_eq!(
            Money::from_legacy_decimal_str("1.5").unwrap(),
            Money::from_minor_units(150)
        );
        assert_eq!(
            Money::from_legacy_decimal_str("-0.5").unwrap(),
            Money::from_minor_units(-50)
        );
        assert!(Money::from_legacy_decimal_str("").is_err());
        assert!(Money::from_legacy_decimal_str("x.y").is_err());
    }

    #[test]
    fn arithmetic_and_comparisons() {
        let a = Money::from_minor_units(1000);
        let b = Money::from_minor_units(-250);
        assert_eq!(a + b, Money::from_minor_units(750));
        assert_eq!(a - b, Money::from_minor_units(1250));
        assert_eq!(-a, Money::from_minor_units(-1000));
        let mut c = a;
        c += b;
        assert_eq!(c, Money::from_minor_units(750));
        c -= b;
        assert_eq!(c, a);
        assert!(a > b && b < a && a != b);
        assert!(Money::ZERO.is_zero() && b.is_negative() && a.is_positive());
        assert_eq!(b.checked_add(&a), Some(Money::from_minor_units(750)));
        assert_eq!(i64::MAX.checked_add(1), None);
        assert_eq!(
            Money::from_minor_units(i64::MAX).checked_add(&Money::from_minor_units(1)),
            None
        );
        assert_eq!(Money::from_minor_units(i64::MIN).checked_neg(), None);
    }

    #[test]
    fn display_format_matches_legacy() {
        assert_eq!(Money::from_minor_units(40000).to_string(), "$400.00");
        assert_eq!(Money::from_minor_units(-9854).to_string(), "$-98.54");
        assert_eq!(Money::ZERO.to_string(), "$0.00");
        assert_eq!(Money::from_minor_units(125001).to_string(), "$1250.01");
        assert_eq!(Money::from_minor_units(1).to_string(), "$0.01");
    }

    #[test]
    fn serde_integer_minor_units() {
        #[derive(Serialize, Deserialize, PartialEq, Debug)]
        struct Holder {
            #[serde(rename = "budget_minor")]
            budget: Money,
        }
        let h = Holder {
            budget: Money::from_minor_units(-12345),
        };
        let json = serde_json::to_string(&h).unwrap();
        assert_eq!(json, r#"{"budget_minor":-12345}"#);
        let back: Holder = serde_json::from_str(&json).unwrap();
        assert_eq!(back, h);
        assert!(serde_json::from_str::<Holder>(r#"{"budget_minor":12.34}"#).is_err());
    }
}
