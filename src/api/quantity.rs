// The quantity of an ingredient: a decimal string on the wire (`^-?\d{1,9}(\.\d{1,3})?$`) and whole
// thousandths of the unit in the database, so 1.5 is 1500. The API compares, hashes and echoes a
// quantity and never computes with one, so an integer is exact and no decimal crate is needed.

use std::borrow::Cow;

use axum::response::Response;
use sea_orm::prelude::Uuid;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use utoipa::{ToSchema, openapi::Schema};

use super::{
    envelope::{array_result, capped_array_result},
    error::invalid_field,
};

const WHOLE_DIGITS_MAX: usize = 9;
const FRACTION_DIGITS_MAX: usize = 3;

/// An ingredient and an amount of it, in the unit of the ingredient.
#[derive(Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct IngredientQuantity {
    /// Id of the ingredient: an item of the tenant whose `isIngredient` is true.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8f11")
    )]
    pub(super) ingredient_id: String,
    /// Amount in the unit of the ingredient, as a decimal text with up to 9 whole digits and up to 3 decimals. Never a number, so no rounding happens on the way. A recipe needs an amount above 0, and an option may also take an amount away with a minus sign.
    #[schema(pattern = "^-?[0-9]{1,9}(\\.[0-9]{1,3})?$", examples("1.5"))]
    pub(super) quantity: String,
}

/// The quantities as the API returns them.
pub(super) fn lines(lines: &[(Uuid, i64)]) -> Vec<IngredientQuantity> {
    lines
        .iter()
        .map(|&(ingredient_id, milli)| IngredientQuantity {
            ingredient_id: ingredient_id.to_string(),
            quantity: text(milli),
        })
        .collect()
}

/// The quantities as the hash and the audit entry of a write keep them, which is the form of the
/// response, so a repeat and a read back agree.
pub(super) fn lines_json(lines: &[(Uuid, i64)]) -> Vec<Value> {
    lines
        .iter()
        .map(|&(ingredient_id, milli)| {
            json!({"ingredientId": ingredient_id.to_string(), "quantity": text(milli)})
        })
        .collect()
}

pub(super) fn example() -> Value {
    json!({"ingredientId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8f11", "quantity": "1.5"})
}

/// The schema of a list of ingredient quantities, which says what the list is in its description.
pub(super) fn quantities_schema(description: &str) -> Schema {
    array_result(IngredientQuantity::name(), description, json!([example()]))
}

/// As `quantities_schema`, for a list of a request that holds at most `max_items`.
pub(super) fn capped_quantities_schema(description: &str, max_items: usize) -> Schema {
    capped_array_result(
        IngredientQuantity::name(),
        description,
        json!([example()]),
        max_items,
    )
}

/// The thousandths of a quantity text, or none when the text is not one. It takes exactly what the
/// pattern of the schema matches, which a float parser would not: `1e1` and `.5` are refused.
pub(super) fn thousandths(raw: &str) -> Option<i64> {
    let unsigned = raw.strip_prefix('-');
    let digits = unsigned.unwrap_or(raw);
    let (whole, fraction) = match digits.split_once('.') {
        Some((whole, fraction)) => (whole, fraction),
        None => (digits, ""),
    };
    let only_digits = |text: &str| text.bytes().all(|byte| byte.is_ascii_digit());
    let fraction_ok = digits.contains('.') == !fraction.is_empty()
        && fraction.len() <= FRACTION_DIGITS_MAX
        && only_digits(fraction);
    if !(1..=WHOLE_DIGITS_MAX).contains(&whole.len()) || !only_digits(whole) || !fraction_ok {
        return None;
    }
    // "5" after the point is five tenths, which is 500 thousandths.
    let scaled = format!("{whole}{fraction:0<FRACTION_DIGITS_MAX$}");
    let milli = scaled.parse::<i64>().ok()?;
    Some(if unsigned.is_some() { -milli } else { milli })
}

/// A quantity as the API writes it: no trailing zero, so 1500 is `1.5`, -250 is `-0.25` and 0 is `0`.
fn text(milli: i64) -> String {
    let sign = if milli < 0 { "-" } else { "" };
    let magnitude = milli.unsigned_abs();
    let (whole, fraction) = (magnitude / 1000, magnitude % 1000);
    if fraction == 0 {
        return format!("{sign}{whole}");
    }
    let fraction = format!("{fraction:03}");
    format!("{sign}{whole}.{}", fraction.trim_end_matches('0'))
}

/// The thousandths of the `quantity` at `path` in a body, or `E-100005` on that path.
pub(super) fn field(raw: &str, path: impl Into<Cow<'static, str>>) -> Result<i64, Response> {
    thousandths(raw).ok_or_else(|| {
        invalid_field(
            path,
            "`quantity` is a decimal number with up to 9 whole digits and up to 3 decimals, such as `1.5`."
                .to_owned(),
        )
    })
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    #[test]
    fn a_text_that_matches_the_pattern_is_read_exactly() {
        for (raw, milli) in [
            ("0", 0),
            ("-0", 0),
            ("1", 1000),
            ("1.5", 1500),
            ("1.50", 1500),
            ("0.001", 1),
            ("-0.25", -250),
            ("007", 7000),
            ("999999999", 999_999_999_000),
            ("999999999.999", 999_999_999_999),
            ("-999999999.999", -999_999_999_999),
        ] {
            assert_eq!(thousandths(raw), Some(milli), "{raw}");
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
            "1.5e0",
            "+1",
            "1,5",
            " 1",
            "1 ",
            "1.2345",
            "1..5",
            "--1",
            "1.-5",
            "0x10",
            "\u{661}",
            "1.\u{661}",
            "1000000000",
            "-1000000000",
            "NaN",
            "inf",
        ] {
            assert_eq!(thousandths(raw), None, "{raw:?}");
        }
    }

    #[test]
    fn a_quantity_is_written_without_a_trailing_zero() {
        for (milli, expected) in [
            (0, "0"),
            (1, "0.001"),
            (10, "0.01"),
            (100, "0.1"),
            (1000, "1"),
            (1500, "1.5"),
            (-250, "-0.25"),
            (-1000, "-1"),
            (999_999_999_999, "999999999.999"),
            (-999_999_999_999, "-999999999.999"),
        ] {
            assert_eq!(text(milli), expected);
        }
    }

    proptest! {
        #[test]
        fn what_is_written_is_read_back(milli in -999_999_999_999_i64..=999_999_999_999) {
            prop_assert_eq!(thousandths(&text(milli)), Some(milli));
        }

        #[test]
        fn a_text_is_the_same_number_as_its_thousandths(
            negative in any::<bool>(),
            whole in 0_u32..1_000_000_000,
            fraction in "[0-9]{0,3}",
        ) {
            let sign = if negative { "-" } else { "" };
            let dot = if fraction.is_empty() { "" } else { "." };
            let raw = format!("{sign}{whole}{dot}{fraction}");
            let milli = thousandths(&raw).unwrap();
            let expected = i64::from(whole) * 1000
                + format!("{fraction:0<3}").parse::<i64>().unwrap();
            prop_assert_eq!(milli, if negative { -expected } else { expected });
        }
    }
}
