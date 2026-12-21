// The reads of the sales reports. Each runs in one `report_tx` of the caller, so the rows of a
// response come from one snapshot, and reads the rollups only, never the sales.

use axum::response::Response;
use sea_orm::{
    ConnectionTrait, DbBackend, FromQueryResult, QueryResult, Statement, Value,
    prelude::{TimeDate, TimeDateTimeWithTimeZone, Uuid},
};

use super::range::DateRange;
use crate::{
    api::{
        error::{ApiError, database_error, invalid_query},
        paging::Paging,
    },
    db::TenantTx,
};

/// The amounts of a group of sales, as the rollup holds them.
pub(super) struct Totals {
    pub(super) sales_count: i64,
    pub(super) items_amount: i64,
    pub(super) discount_amount: i64,
    pub(super) tax_amount: i64,
    pub(super) total_amount: i64,
    pub(super) refund_amount: i64,
    pub(super) refund_tax_amount: i64,
}

/// The rollup of one outlet and one business date.
pub(super) struct SummaryLine {
    pub(super) business_date: TimeDate,
    pub(super) outlet_id: Uuid,
    pub(super) totals: Totals,
}

/// The rollup of one item, outlet and business date.
#[derive(FromQueryResult)]
pub(super) struct ItemLine {
    pub(super) business_date: TimeDate,
    pub(super) outlet_id: Uuid,
    pub(super) item_id: Uuid,
    pub(super) item_name: String,
    pub(super) quantity: i64,
    pub(super) items_amount: i64,
    pub(super) discount_amount: i64,
}

/// The columns of a summary line, which the report and the export read the same way.
pub(super) const SUMMARY_COLUMNS: &str = "r.business_date, r.outlet_id, r.sales_count, \
     r.items_amount, r.discount_amount, r.tax_amount, r.total_amount, r.refund_amount, \
     r.refund_tax_amount";

/// The columns of an item line.
pub(super) const ITEM_COLUMNS: &str = "r.business_date, r.outlet_id, r.item_id, r.item_name, \
     r.quantity, r.items_amount, r.discount_amount";

/// The filter of every report read: the tenant, the dates, and the outlets of the caller, which
/// are the outlet asked for or all those the caller works in. Takes `$1` to `$4`.
pub(super) const RANGE_FILTER: &str = "r.tenant_id = $1 and r.business_date between $2::date \
     and $3::date and r.outlet_id = any($4)";

/// The values of `RANGE_FILTER`.
pub(super) fn range_values(tx: &TenantTx, range: &DateRange, outlet_ids: &[Uuid]) -> Vec<Value> {
    vec![
        tx.tenant_id().into(),
        range.from.as_str().into(),
        range.to.as_str().into(),
        outlet_ids.to_vec().into(),
    ]
}

pub(super) fn totals_of(row: &QueryResult) -> Result<Totals, ApiError> {
    let read = |column: &str| row.try_get::<i64>("", column).map_err(database_error);
    Ok(Totals {
        sales_count: read("sales_count")?,
        items_amount: read("items_amount")?,
        discount_amount: read("discount_amount")?,
        tax_amount: read("tax_amount")?,
        total_amount: read("total_amount")?,
        refund_amount: read("refund_amount")?,
        refund_tax_amount: read("refund_tax_amount")?,
    })
}

/// Every summary line of the range for the outlets, by business date and then outlet.
pub(super) async fn summary_lines(
    tx: &TenantTx,
    range: &DateRange,
    outlet_ids: &[Uuid],
) -> Result<Vec<SummaryLine>, ApiError> {
    let rows = tx
        .query_all_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            format!(
                "select {SUMMARY_COLUMNS} from daily_sales_rollup r
                 where {RANGE_FILTER}
                 order by r.business_date, r.outlet_id"
            ),
            range_values(tx, range, outlet_ids),
        ))
        .await
        .map_err(database_error)?;
    rows.iter()
        .map(|row| {
            Ok(SummaryLine {
                business_date: row.try_get("", "business_date").map_err(database_error)?,
                outlet_id: row.try_get("", "outlet_id").map_err(database_error)?,
                totals: totals_of(row)?,
            })
        })
        .collect()
}

/// The time of the read, which is when the snapshot of the transaction began. Every rollup
/// row is written in the transaction that stores its sale, so the rows are current at that time.
pub(super) async fn read_time(tx: &TenantTx) -> Result<TimeDateTimeWithTimeZone, ApiError> {
    tx.query_one_raw(Statement::from_string(
        DbBackend::Postgres,
        "select now() as at",
    ))
    .await
    .map_err(database_error)?
    .ok_or(ApiError::Internal)?
    .try_get("", "at")
    .map_err(database_error)
}

/// The page of item lines that the filter of the range holds, with the number of lines in all pages.
pub(super) async fn item_lines(
    tx: &TenantTx,
    paging: Paging,
    order_by: &str,
    range: &DateRange,
    outlet_ids: &[Uuid],
) -> Result<(Vec<ItemLine>, u64), ApiError> {
    paging
        .fetch_sql::<ItemLine>(
            tx,
            &format!("select {ITEM_COLUMNS} from daily_item_sales_rollup r where {RANGE_FILTER}"),
            order_by,
            range_values(tx, range, outlet_ids),
        )
        .await
}

const TIES: &str = "r.business_date, r.outlet_id, r.item_id";

/// The `order by` of the item list: the sort field, then the date, the outlet and the item from
/// the oldest, so lines that tie never skip or repeat across pages.
pub(super) fn item_order(sort: Option<&str>) -> Result<String, Response> {
    let sort = sort.unwrap_or("-itemsAmount");
    let (direction, name) = sort
        .strip_prefix('-')
        .map_or(("asc", sort), |name| ("desc", name));
    let (column, ties) = match name {
        "businessDate" => ("r.business_date", "r.outlet_id, r.item_id"),
        "quantity" => ("r.quantity", TIES),
        "itemsAmount" => ("r.items_amount", TIES),
        _ => {
            return Err(invalid_query(
                "`sort` is `businessDate`, `quantity` or `itemsAmount`, with `-` in front for descending order."
                    .to_owned(),
            ));
        }
    };
    Ok(format!("{column} {direction}, {ties}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn order(sort: Option<&str>) -> Option<String> {
        item_order(sort).ok()
    }

    #[test]
    fn the_item_list_is_by_items_amount_with_the_largest_first_and_ties_by_key() {
        assert_eq!(
            order(None).as_deref(),
            Some("r.items_amount desc, r.business_date, r.outlet_id, r.item_id")
        );
        assert_eq!(
            order(Some("quantity")).as_deref(),
            Some("r.quantity asc, r.business_date, r.outlet_id, r.item_id")
        );
        assert_eq!(
            order(Some("-businessDate")).as_deref(),
            Some("r.business_date desc, r.outlet_id, r.item_id")
        );
    }

    #[test]
    fn a_sort_that_is_not_listed_is_refused() {
        for sort in ["itemName", "-", "", "itemsamount", "--quantity"] {
            assert!(order(Some(sort)).is_none(), "{sort}");
        }
    }
}
