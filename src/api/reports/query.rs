// The reads of the sales reports. Each runs in one `report_tx` of the caller, so the rows of a
// response come from one snapshot, and reads the rollups only, never the sales.

use axum::response::Response;
use sea_orm::{
    ColIdx, DbBackend, DbErr, FromQueryResult, QueryResult, Statement, TryGetError, TryGetable,
    Value,
    prelude::{TimeDate, Uuid},
};

use super::range::DateRange;
use crate::{
    api::{
        error::{ApiError, database_error, invalid_query},
        paging::Paging,
    },
    db::TenantTx,
};

/// A sum of costs in ten-thousandths of a rupiah. The column is `numeric`, and a statement selects it
/// as text, because the driver reads no `numeric` without a decimal crate.
#[derive(Clone, Copy, Default)]
pub(super) struct CostSum(pub(super) i128);

impl TryGetable for CostSum {
    fn try_get_by<I: ColIdx>(row: &QueryResult, index: I) -> Result<Self, TryGetError> {
        let text = String::try_get_by(row, index)?;
        text.parse()
            .map(Self)
            .map_err(|error| DbErr::Type(format!("a sum of costs, {text}: {error}")).into())
    }
}

/// The amounts of a group of sales, as the rollup holds them.
#[derive(Default, FromQueryResult)]
pub(in crate::api) struct Totals {
    pub(super) sales_count: i64,
    pub(super) items_amount: i64,
    pub(super) discount_amount: i64,
    pub(super) tax_amount: i64,
    pub(super) total_amount: i64,
    pub(super) refund_amount: i64,
    pub(super) refund_tax_amount: i64,
    pub(super) pass_through_amount: i64,
    pub(super) costed_amount: i64,
    pub(super) cost_e4: CostSum,
}

// A sum that no real range reaches, which is a fault of the data and not of the request.
pub(super) fn past_range() -> ApiError {
    tracing::error!("a figure of a report does not fit its type");
    ApiError::Internal
}

impl Totals {
    /// `total_amount` minus `tax_amount`: the sales without PBJT, in both price settings.
    pub(super) fn sales_excluding_tax(&self) -> Result<i64, ApiError> {
        self.total_amount
            .checked_sub(self.tax_amount)
            .ok_or_else(past_range)
    }

    /// The sales less the refunds, both without PBJT.
    pub(super) fn income(&self) -> Result<i64, ApiError> {
        let refunds = self
            .refund_amount
            .checked_sub(self.refund_tax_amount)
            .ok_or_else(past_range)?;
        self.sales_excluding_tax()?
            .checked_sub(refunds)
            .ok_or_else(past_range)
    }

    /// The part of the income whose cost is unknown.
    pub(super) fn uncosted(&self) -> Result<i64, ApiError> {
        self.income()?
            .checked_sub(self.costed_amount)
            .ok_or_else(past_range)
    }

    /// The sum of two groups, or none when a figure passes 64 bits.
    fn checked_add(&self, other: &Totals) -> Option<Totals> {
        Some(Totals {
            sales_count: self.sales_count.checked_add(other.sales_count)?,
            items_amount: self.items_amount.checked_add(other.items_amount)?,
            discount_amount: self.discount_amount.checked_add(other.discount_amount)?,
            tax_amount: self.tax_amount.checked_add(other.tax_amount)?,
            total_amount: self.total_amount.checked_add(other.total_amount)?,
            refund_amount: self.refund_amount.checked_add(other.refund_amount)?,
            refund_tax_amount: self
                .refund_tax_amount
                .checked_add(other.refund_tax_amount)?,
            pass_through_amount: self
                .pass_through_amount
                .checked_add(other.pass_through_amount)?,
            costed_amount: self.costed_amount.checked_add(other.costed_amount)?,
            cost_e4: CostSum(self.cost_e4.0.checked_add(other.cost_e4.0)?),
        })
    }
}

/// The gross profit in ten-thousandths of a rupiah: the income whose cost is known less that cost.
/// The one place of the formula.
pub(super) fn gross_profit_e4(costed_amount: i64, cost_e4: CostSum) -> i128 {
    i128::from(costed_amount) * 10_000 - cost_e4.0
}

/// The rollup of one outlet and one business date.
#[derive(FromQueryResult)]
pub(super) struct SummaryLine {
    pub(super) business_date: TimeDate,
    pub(super) outlet_id: Uuid,
    #[sea_orm(nested)]
    pub(super) totals: Totals,
}

/// The sum of the groups, or `Internal` when a figure passes 64 bits.
pub(in crate::api) fn sum_totals<'a>(
    totals: impl IntoIterator<Item = &'a Totals>,
) -> Result<Totals, ApiError> {
    totals
        .into_iter()
        .try_fold(Totals::default(), |sum, group| sum.checked_add(group))
        .ok_or_else(past_range)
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
    pub(super) pass_through_amount: i64,
    pub(super) costed_amount: i64,
    pub(super) uncosted_amount: i64,
    pub(super) cost_e4: CostSum,
}

/// The columns of a summary line, which the report and the export read the same way.
pub(super) const SUMMARY_COLUMNS: &str = "r.business_date, r.outlet_id, r.sales_count, \
     r.items_amount, r.discount_amount, r.tax_amount, r.total_amount, r.refund_amount, \
     r.refund_tax_amount, r.pass_through_amount, r.costed_amount, r.cost_e4::text as cost_e4";

/// The columns of an item line.
pub(super) const ITEM_COLUMNS: &str = "r.business_date, r.outlet_id, r.item_id, r.item_name, \
     r.quantity, r.items_amount, r.discount_amount, r.pass_through_amount, r.costed_amount, \
     r.uncosted_amount, r.cost_e4::text as cost_e4";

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

/// Every summary line of the range for the outlets, by business date and then outlet.
pub(super) async fn summary_lines(
    tx: &TenantTx,
    range: &DateRange,
    outlet_ids: &[Uuid],
) -> Result<Vec<SummaryLine>, ApiError> {
    SummaryLine::find_by_statement(Statement::from_sql_and_values(
        DbBackend::Postgres,
        format!(
            "select {SUMMARY_COLUMNS} from daily_sales_rollup r
             where {RANGE_FILTER}
             order by r.business_date, r.outlet_id"
        ),
        range_values(tx, range, outlet_ids),
    ))
    .all(tx)
    .await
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

/// The sum of the rollup rows of one item over the dates and the outlets of a range.
#[derive(FromQueryResult)]
pub(super) struct ItemTotalLine {
    pub(super) item_id: Uuid,
    pub(super) item_name: String,
    pub(super) quantity: i64,
    pub(super) items_amount: i64,
    pub(super) discount_amount: i64,
    pub(super) pass_through_amount: i64,
    pub(super) costed_amount: i64,
    pub(super) uncosted_amount: i64,
    pub(super) cost_e4: CostSum,
}

/// The page of items that the filter of the range holds, with the number of items in all pages. An
/// item has the name of its latest business date, and of the greatest outlet id on that date.
pub(super) async fn item_total_lines(
    tx: &TenantTx,
    paging: Paging,
    order_by: &str,
    range: &DateRange,
    outlet_ids: &[Uuid],
) -> Result<(Vec<ItemTotalLine>, u64), ApiError> {
    paging
        .fetch_sql::<ItemTotalLine>(
            tx,
            &format!(
                "select r.item_id,
                     (array_agg(r.item_name order by r.business_date desc, r.outlet_id desc))[1]
                         as item_name,
                     sum(r.quantity)::bigint as quantity,
                     sum(r.items_amount)::bigint as items_amount,
                     sum(r.discount_amount)::bigint as discount_amount,
                     sum(r.pass_through_amount)::bigint as pass_through_amount,
                     sum(r.costed_amount)::bigint as costed_amount,
                     sum(r.uncosted_amount)::bigint as uncosted_amount,
                     sum(r.cost_e4)::text as cost_e4
                 from daily_item_sales_rollup r
                 where {RANGE_FILTER}
                 group by r.item_id"
            ),
            order_by,
            range_values(tx, range, outlet_ids),
        )
        .await
}

/// The `order by` of the item totals: the sort field, then the item.
pub(super) fn item_total_order(sort: Option<&str>) -> Result<String, Response> {
    let sort = sort.unwrap_or("-itemsAmount");
    let (direction, name) = sort
        .strip_prefix('-')
        .map_or(("asc", sort), |name| ("desc", name));
    let column = match name {
        "quantity" => "quantity",
        "itemsAmount" => "items_amount",
        "passThroughAmount" => "pass_through_amount",
        _ => {
            return Err(invalid_query(
                "sort",
                "`sort` is `quantity`, `itemsAmount` or `passThroughAmount`, with `-` in front for descending order."
                    .to_owned(),
            ));
        }
    };
    Ok(format!("{column} {direction}, item_id"))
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
        "passThroughAmount" => ("r.pass_through_amount", TIES),
        _ => {
            return Err(invalid_query(
                "sort",
                "`sort` is `businessDate`, `quantity`, `itemsAmount` or `passThroughAmount`, with `-` in front for descending order."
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
        assert_eq!(
            order(Some("-passThroughAmount")).as_deref(),
            Some("r.pass_through_amount desc, r.business_date, r.outlet_id, r.item_id")
        );
    }

    #[test]
    fn a_sort_that_is_not_listed_is_refused() {
        for sort in ["itemName", "-", "", "itemsamount", "--quantity"] {
            assert!(order(Some(sort)).is_none(), "{sort}");
        }
    }
}
