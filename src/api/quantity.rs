// The quantity of an ingredient: a decimal string on the wire (`^-?\d{1,9}(\.\d{1,3})?$`) and whole
// thousandths of the unit in the database, so 1.5 is 1500. `decimal.rs` reads and writes the text,
// so an integer is exact and no decimal crate is needed.

use std::borrow::Cow;

use axum::response::Response;
use sea_orm::prelude::Uuid;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use utoipa::{ToSchema, openapi::Schema};

use super::{
    decimal,
    envelope::{array_result, capped_array_result},
    error::invalid_field,
};

const PLACES: u32 = 3;

/// An ingredient and an amount of it, in the unit of the ingredient.
#[derive(Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct IngredientQuantity {
    /// Id of the ingredient. A recipe or a modifier option names an item of the tenant whose `isIngredient` is true. A sale keeps the id its till sent, without a check.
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

/// A quantity as the API writes it: no trailing zero, so 1500 is `1.5`, -250 is `-0.25` and 0 is `0`.
pub(super) fn text(milli: i64) -> String {
    decimal::text(milli.into(), PLACES)
}

/// The thousandths of the quantity at `path` in a body, or `E-100005` on that path. It takes exactly
/// what the pattern of the schema matches, which a float parser would not: `1e1` and `.5` are
/// refused. The message names the last part of the path, such as `quantity` or `quantityDelta`.
pub(super) fn field(raw: &str, path: impl Into<Cow<'static, str>>) -> Result<i64, Response> {
    let path = path.into();
    decimal::parse(raw, decimal::QUANTITY).ok_or_else(|| {
        let name = path.rsplit('.').next().unwrap_or(&path);
        let message = format!(
            "`{name}` is a decimal number with up to 9 whole digits and up to 3 decimals, such as `1.5`."
        );
        invalid_field(path, message)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // The parser and the writer are tested in `decimal.rs`. This is the quantity wrapper.
    #[test]
    fn a_quantity_reads_and_writes_in_thousandths() {
        assert_eq!(field("1.5", "quantity").ok(), Some(1500));
        assert_eq!(text(-250), "-0.25");
    }
}
