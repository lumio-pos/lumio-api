// The decimal texts of the API, read and written as whole units of the last place: a rate in
// hundredths, a quantity in thousandths and a cost in ten-thousandths. The API compares, hashes
// and echoes these numbers and does the little arithmetic it needs on integers, so no decimal
// crate is needed and no float ever touches an amount.

/// The shape of one decimal text: how many whole digits and decimals it may have, and whether a
/// minus sign is allowed. It is the pattern of the schema, so a text is read when the pattern
/// matches it and not otherwise.
#[derive(Clone, Copy)]
pub(super) struct Format {
    whole_digits: usize,
    places: u32,
    signed: bool,
}

/// A quantity: `^-?[0-9]{1,9}(\.[0-9]{1,3})?$`, read as thousandths.
pub(super) const QUANTITY: Format = Format {
    whole_digits: 9,
    places: 3,
    signed: true,
};

/// A cost per unit: `^-?[0-9]{1,9}(\.[0-9]{1,4})?$`, read as ten-thousandths. The sign is in the
/// pattern so a minus reaches the rule of the value, which has its own error code.
pub(super) const COST: Format = Format {
    whole_digits: 9,
    places: 4,
    signed: true,
};

/// A percent rate: `^[0-9]{1,2}(\.[0-9]{1,2})?$`, read as hundredths. A caller that refuses a
/// leading zero checks that itself.
pub(super) const RATE: Format = Format {
    whole_digits: 2,
    places: 2,
    signed: false,
};

/// A percent that a discount of a sale holds: `^[0-9]{1,3}(\.[0-9]{1,2})?$`, read as hundredths. A
/// discount has no ceiling, so a till can send more than 100.
pub(super) const PERCENT: Format = Format {
    whole_digits: 3,
    places: 2,
    signed: false,
};

/// The units of the last place of a text, or none when the text does not match the format. It
/// takes exactly what the pattern matches, which a float parser would not: `1e1` and `.5` are
/// refused, and so is a digit that is not ASCII.
pub(super) fn parse(raw: &str, format: Format) -> Option<i64> {
    let unsigned = if format.signed {
        raw.strip_prefix('-')
    } else {
        None
    };
    let digits = unsigned.unwrap_or(raw);
    let (whole, fraction) = digits.split_once('.').unwrap_or((digits, ""));
    let places = format.places as usize;
    let only_digits = |text: &str| text.bytes().all(|byte| byte.is_ascii_digit());
    let fraction_ok = digits.contains('.') == !fraction.is_empty()
        && fraction.len() <= places
        && only_digits(fraction);
    if !(1..=format.whole_digits).contains(&whole.len()) || !only_digits(whole) || !fraction_ok {
        return None;
    }
    // "5" after the point is five tenths, which is 500 thousandths.
    let units = format!("{whole}{fraction:0<places$}").parse::<i64>().ok()?;
    Some(if unsigned.is_some() { -units } else { units })
}

/// A number as the API writes it: no trailing zero, so 1500 thousandths is `1.5`, -250 is `-0.25`
/// and 0 is `0`. It takes an `i128` so that a total, which can pass an `i64`, is written too.
pub(super) fn text(units: i128, places: u32) -> String {
    let sign = if units < 0 { "-" } else { "" };
    let magnitude = units.unsigned_abs();
    let scale = 10_u128.pow(places);
    let (whole, fraction) = (magnitude / scale, magnitude % scale);
    if fraction == 0 {
        return format!("{sign}{whole}");
    }
    let width = places as usize;
    let fraction = format!("{fraction:0width$}");
    format!("{sign}{whole}.{}", fraction.trim_end_matches('0'))
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    #[test]
    fn a_text_that_matches_the_pattern_is_read_exactly() {
        for (raw, format, units) in [
            ("0", QUANTITY, 0),
            ("-0", QUANTITY, 0),
            ("1.5", QUANTITY, 1500),
            ("007", QUANTITY, 7000),
            ("-999999999.999", QUANTITY, -999_999_999_999),
            ("0", COST, 0),
            ("0.0001", COST, 1),
            ("1100", COST, 11_000_000),
            ("12.5", COST, 125_000),
            ("-0.5", COST, -5000),
            ("999999999.9999", COST, 9_999_999_999_999),
            ("0", RATE, 0),
            ("8.5", RATE, 850),
            ("99.99", RATE, 9999),
            ("100", PERCENT, 10_000),
            ("999.99", PERCENT, 99_999),
            ("12.5", PERCENT, 1250),
        ] {
            assert_eq!(parse(raw, format), Some(units), "{raw}");
        }
    }

    #[test]
    fn a_text_that_the_pattern_refuses_is_refused() {
        for raw in [
            "",
            "-",
            ".",
            ".5",
            "5.",
            "-.5",
            "1e1",
            "+1",
            "1,5",
            " 1",
            "1 ",
            "1..5",
            "--1",
            "1.-5",
            "0x10",
            "\u{661}",
            "1.\u{661}",
            "NaN",
            "inf",
        ] {
            for format in [QUANTITY, COST, RATE, PERCENT] {
                assert_eq!(parse(raw, format), None, "{raw:?}");
            }
        }
        for (raw, format) in [
            ("1.2345", QUANTITY),
            ("1000000000", QUANTITY),
            ("1.00005", COST),
            ("1000000000", COST),
            ("-1000000000", COST),
            ("-1", RATE),
            ("100", RATE),
            ("1.234", RATE),
            ("1000", PERCENT),
            ("-1", PERCENT),
            ("1.234", PERCENT),
        ] {
            assert_eq!(parse(raw, format), None, "{raw:?}");
        }
    }

    #[test]
    fn a_number_is_written_without_a_trailing_zero() {
        for (units, places, expected) in [
            (0, 3, "0"),
            (1, 3, "0.001"),
            (100, 3, "0.1"),
            (1500, 3, "1.5"),
            (-250, 3, "-0.25"),
            (1, 4, "0.0001"),
            (11_000_000, 4, "1100"),
            (-125_000, 4, "-12.5"),
            (805, 2, "8.05"),
            (1000, 2, "10"),
        ] {
            assert_eq!(text(units, places), expected);
        }
    }

    #[test]
    fn a_total_past_an_i64_is_written_too() {
        let whole = format!("1{}", "0".repeat(21));
        assert_eq!(text(10_i128.pow(25), 4), whole);
        assert_eq!(text(-(10_i128.pow(25)) - 1, 4), format!("-{whole}.0001"));
    }

    proptest! {
        #[test]
        fn a_quantity_is_read_back_as_written(units in -999_999_999_999_i64..=999_999_999_999) {
            prop_assert_eq!(parse(&text(units.into(), 3), QUANTITY), Some(units));
        }

        #[test]
        fn a_cost_is_read_back_as_written(units in -9_999_999_999_999_i64..=9_999_999_999_999) {
            prop_assert_eq!(parse(&text(units.into(), 4), COST), Some(units));
        }

        #[test]
        fn a_rate_is_read_back_as_written(units in 0_i64..=9999) {
            prop_assert_eq!(parse(&text(units.into(), 2), RATE), Some(units));
        }

        #[test]
        fn a_text_is_the_same_number_as_its_units(
            negative in any::<bool>(),
            whole in 0_u32..1_000_000_000,
            fraction in "[0-9]{0,4}",
        ) {
            let sign = if negative { "-" } else { "" };
            let dot = if fraction.is_empty() { "" } else { "." };
            let raw = format!("{sign}{whole}{dot}{fraction}");
            let units = parse(&raw, COST).unwrap();
            let expected = i64::from(whole) * 10_000
                + format!("{fraction:0<4}").parse::<i64>().unwrap();
            prop_assert_eq!(units, if negative { -expected } else { expected });
        }
    }
}
