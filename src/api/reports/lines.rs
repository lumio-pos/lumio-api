// The list of `sales_refunds` in `exportReport`: one row for each line of a sale and each line of a
// refund. Unlike the other two reports it reads the lines and not a rollup, so it is the one read
// that grows with the number of sales. It is read in chunks by a key that is unique, so a chunk
// that ends inside rows with the same time never skips or repeats a row.

use sea_orm::{
    FromQueryResult, QueryResult,
    prelude::{TimeDate, TimeDateTimeWithTimeZone, Uuid},
};

use super::{
    csv::{self, Cell},
    export::{After, CHUNK_ROWS, after_clause},
};
use crate::api::{
    bill_settings::rate_text,
    error::{ApiError, database_error},
    subscription::utc_text,
};

pub(super) const HEADER: [&str; 20] = [
    "businessDate",
    "outletId",
    "outletName",
    "occurredAt",
    "rowType",
    "saleId",
    "refundId",
    "receiptNumber",
    "orderNumber",
    "saleLineId",
    "itemId",
    "itemName",
    "quantity",
    "itemsAmount",
    "discountAmount",
    "amount",
    "isTaxInclusive",
    "taxRatePercent",
    "reason",
    "stockAction",
];

// A sale row comes before a refund row of the same instant, so the kind is part of the key.
const SALE: i32 = 0;
const REFUND: i32 = 1;

// The key of both branches, in the order of the file. The business date, the outlet and the time
// are the order of the indexes of `sale` and `refund` that end in the id, so each branch reads its
// rows in order and stops at its limit. The id of the sale or the refund and the id of the line
// make the key unique: a refund of two lines or two refunds at one instant still differ.
const KEY_TYPES: &str = "$5::date, $6::uuid, $7::timestamptz, $8::int, $9::uuid, $10::uuid";
const INDEX_KEY_TYPES: &str = "$5::date, $6::uuid, $7::timestamptz";

// What one branch adds to its filter to start after the key `$5` to `$10`. The comparison of the
// whole key holds `line`, a column of the sale line, which no index of the sale or the refund has,
// so alone it is only a filter and every chunk would read the rows of the range before the key
// again. The first three values are columns of the table of the branch, in its index, so they
// are asked for first, with a comparison that every row after the key passes and a few before it
// pass too. The whole key then cuts those few.
fn after_rows(table: &str, time: &str, kind: i32, line: &str, after_key: bool) -> String {
    if !after_key {
        return String::new();
    }
    let index_key = format!("{table}.business_date, {table}.outlet_id, {table}.{time}");
    let whole_key = format!("{index_key}, {kind}, {table}.id, {line}");
    let whole = after_clause(&whole_key, KEY_TYPES, after_key);
    format!(" and ({index_key}) >= ({INDEX_KEY_TYPES}){whole}")
}

// The rows after the key `$5` to `$10` and on. Each branch has its own order and limit, so it
// reads no more than a chunk, and the outer query merges them. The refund branch filters the
// date of the refund and never the date of its sale, which can be outside the range.
pub(super) fn sql(after_key: bool) -> String {
    let sale_after = after_rows("s", "sold_at", SALE, "l.id", after_key);
    let refund_after = after_rows("r", "created_at", REFUND, "rl.sale_line_id", after_key);
    format!(
        "select x.*, o.name::text as outlet_name
         from (
             (select {SALE} as kind, s.business_date, s.outlet_id, s.sold_at as occurred_at,
                     s.id as entry_id, l.id as sale_line_id, s.id as sale_id,
                     s.receipt_number, s.order_number, l.item_id, l.item_name, l.quantity,
                     l.line_amount as items_amount,
                     l.line_amount - l.net_amount as discount_amount,
                     l.total_amount as amount, s.is_tax_inclusive, l.tax_rate_bp,
                     null::text as reason, null::text as stock_action
              from sale s
              join sale_line l on l.tenant_id = s.tenant_id and l.sale_id = s.id
              where s.tenant_id = $1 and s.business_date between $2::date and $3::date
                  and s.outlet_id = any($4){sale_after}
              order by s.business_date, s.outlet_id, s.sold_at, s.id, l.id
              limit {CHUNK_ROWS})
             union all
             (select {REFUND}, r.business_date, r.outlet_id, r.created_at, r.id,
                     rl.sale_line_id, r.sale_id, s.receipt_number, s.order_number, l.item_id,
                     l.item_name, rl.quantity, null::bigint, null::bigint, rl.amount,
                     s.is_tax_inclusive, l.tax_rate_bp, r.reason, rl.stock_action
              from refund r
              join refund_line rl on rl.tenant_id = r.tenant_id and rl.refund_id = r.id
              join sale_line l on l.tenant_id = rl.tenant_id and l.sale_id = rl.sale_id
                  and l.id = rl.sale_line_id
              join sale s on s.tenant_id = r.tenant_id and s.id = r.sale_id
              where r.tenant_id = $1 and r.business_date between $2::date and $3::date
                  and r.outlet_id = any($4){refund_after}
              order by r.business_date, r.outlet_id, r.created_at, r.id, rl.sale_line_id
              limit {CHUNK_ROWS})
         ) x
         join outlet o on o.tenant_id = $1 and o.id = x.outlet_id
         order by x.business_date, x.outlet_id, x.occurred_at, x.kind, x.entry_id, x.sale_line_id
         limit {CHUNK_ROWS}"
    )
}

#[derive(FromQueryResult)]
struct Line {
    kind: i32,
    business_date: TimeDate,
    outlet_id: Uuid,
    // Kept as the database holds it, with its microseconds: the key of the next chunk is built
    // from it, and the text of the file has only milliseconds.
    occurred_at: TimeDateTimeWithTimeZone,
    entry_id: Uuid,
    sale_line_id: Uuid,
    sale_id: Uuid,
    receipt_number: String,
    order_number: String,
    item_id: Uuid,
    item_name: String,
    quantity: i32,
    items_amount: Option<i64>,
    discount_amount: Option<i64>,
    amount: i64,
    is_tax_inclusive: bool,
    tax_rate_bp: Option<i16>,
    reason: Option<String>,
    stock_action: Option<String>,
    outlet_name: String,
}

// A cell that is empty where the row has no such figure.
fn number(value: Option<i64>) -> Cell<'static> {
    value.map_or(Cell::Text(""), Cell::Number)
}

// Writes the row as a record and returns its key. Every figure is written as stored.
pub(super) fn write_row(row: &QueryResult, out: &mut String) -> Result<After, ApiError> {
    let line = Line::from_query_result(row, "").map_err(database_error)?;
    let is_refund = line.kind == REFUND;
    let date = line.business_date.to_string();
    let outlet_id = line.outlet_id.to_string();
    let occurred_at = utc_text(line.occurred_at);
    let sale_id = line.sale_id.to_string();
    let refund_id = if is_refund {
        line.entry_id.to_string()
    } else {
        String::new()
    };
    let sale_line_id = line.sale_line_id.to_string();
    let item_id = line.item_id.to_string();
    let rate = line.tax_rate_bp.map(rate_text).unwrap_or_default();
    csv::record(
        out,
        &[
            Cell::Text(&date),
            Cell::Text(&outlet_id),
            Cell::Text(&line.outlet_name),
            Cell::Text(&occurred_at),
            Cell::Text(if is_refund {
                "refund_line"
            } else {
                "sale_line"
            }),
            Cell::Text(&sale_id),
            Cell::Text(&refund_id),
            Cell::Text(&line.receipt_number),
            Cell::Text(&line.order_number),
            Cell::Text(&sale_line_id),
            Cell::Text(&item_id),
            Cell::Text(&line.item_name),
            Cell::Number(line.quantity.into()),
            number(line.items_amount),
            number(line.discount_amount),
            Cell::Number(line.amount),
            Cell::Text(if line.is_tax_inclusive {
                "true"
            } else {
                "false"
            }),
            Cell::Text(&rate),
            Cell::Text(line.reason.as_deref().unwrap_or_default()),
            Cell::Text(line.stock_action.as_deref().unwrap_or_default()),
        ],
    );
    Ok(vec![
        line.business_date.into(),
        line.outlet_id.into(),
        line.occurred_at.into(),
        line.kind.into(),
        line.entry_id.into(),
        line.sale_line_id.into(),
    ])
}
