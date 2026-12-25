// The bodies of the stock records that a person makes in the back office and on a till.

use serde_json::{Value, json};

use super::fixture::id;

// The last part of the path of each record.
pub const RECEIPTS: &str = "stock-receipts";
pub const ADJUSTMENTS: &str = "stock-adjustments";
pub const WASTE: &str = "waste-entries";
pub const COUNTS: &str = "stock-counts";

// The lock that every writer of the stock of the first outlet takes.
pub fn outlet_lock() -> String {
    format!(
        "select pg_advisory_xact_lock(hashtextextended('stock:' || '{}', 0))",
        id(1)
    )
}

// A receipt body. A line is the item number, the quantity and the unit cost.
pub fn receipt(number: u32, lines: &[(u32, &str, &str)]) -> Value {
    json!({
        "id": id(number),
        "reference": null,
        "note": null,
        "lines": lines
            .iter()
            .map(|(item, quantity, cost)| json!({
                "itemId": id(*item),
                "quantity": quantity,
                "unitCostAmount": cost,
            }))
            .collect::<Vec<_>>(),
    })
}

pub fn adjustment(number: u32, item: u32, delta: &str, reason: &str) -> Value {
    json!({
        "id": id(number),
        "itemId": id(item),
        "quantityDelta": delta,
        "reason": reason,
        "note": null,
    })
}

pub fn wasted(number: u32, item: u32, quantity: &str, reason: &str) -> Value {
    json!({
        "id": id(number),
        "itemId": id(item),
        "quantity": quantity,
        "reason": reason,
        "note": null,
    })
}

// A count body. A line is the item number and the counted quantity.
pub fn count(number: u32, lines: &[(u32, &str)]) -> Value {
    json!({
        "id": id(number),
        "name": null,
        "lines": lines
            .iter()
            .map(|(item, quantity)| json!({
                "itemId": id(*item),
                "countedQuantity": quantity,
            }))
            .collect::<Vec<_>>(),
    })
}

// One record of each kind for the item. Their ids start at `first`.
pub fn records(first: u32, item: u32) -> [(&'static str, Value); 4] {
    [
        (RECEIPTS, receipt(first, &[(item, "10", "1000")])),
        (ADJUSTMENTS, adjustment(first + 1, item, "2", "correction")),
        (WASTE, wasted(first + 2, item, "1", "expired")),
        (COUNTS, count(first + 3, &[(item, "8")])),
    ]
}
