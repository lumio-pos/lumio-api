// `getSalesSummaryReport`, `listItemSalesReport`, `listItemSalesTotals` and `exportReport`
// (`docs/contract/reports-owner-app.md`). The figures are the rollups that ingest and refunds keep
// (`rollup`), so a report reads a few rows whatever the number of sales. The export writes the
// same rows as a CSV file, in chunks (`export`).

use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderValue, header},
    response::{IntoResponse, Response},
};
use sea_orm::prelude::{TimeDateTimeWithTimeZone, Uuid};
use serde::{Deserialize, Serialize, de::value::StrDeserializer};
use serde_json::{Value, json};
use utoipa::{IntoParams, ToSchema};

use self::{
    query::{CostSum, ItemLine, ItemTotalLine, SummaryLine, gross_profit_e4, past_range},
    range::DateRange,
};
use super::{
    envelope::{Meta, array_result, object_result, success_body},
    error::{
        ApiError, DatabaseUnavailable, ExportUnavailable, Internal, NotSignedIn, database_error,
        invalid_query, response_examples,
    },
    fields::uuid_param,
    outlets::StaffOutletReadRefused,
    paging::Paging,
    principal::{Principal, StaffPrincipal},
    query::ApiQuery,
    stock::Costs,
    subscription::utc_text,
    till_close::report_tx,
};
use crate::{db::Database, identity::Person, permission::Permission};

pub(in crate::api) mod cash;
mod csv;
mod export;
mod lines;
pub(in crate::api) mod profit;
mod query;
mod range;
pub(in crate::api) mod rollup;

pub(in crate::api) use self::{
    export::ExportBudget,
    query::{Totals, sum_totals},
};

const OUTLET_EXAMPLE: &str = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca0";
const ITEM_EXAMPLE: &str = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b3001";

/// The amounts of a group of sales, with the refunds of the same group of business dates.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(in crate::api) struct SalesTotals {
    /// How many sales are counted. A sale that carries a flag and a sale of 0 rupiah count too.
    #[schema(minimum = 0, examples(120))]
    sales_count: i32,
    /// Rupiah before discounts, at the item prices as the tills sent them. For a taxed line it holds PBJT in a sale whose prices included PBJT and leaves it out in a sale whose prices did not, so a range that spans a change of that setting mixes the two. For sales without PBJT use `salesExcludingTaxAmount`. Without the money of `passThroughAmount`. A flagged sale can make it negative.
    #[schema(format = Int64, examples(5_280_000))]
    items_amount: i64,
    /// Rupiah of all the discounts on these sales, on the same price basis as `itemsAmount`. A flagged sale can make it negative.
    #[schema(format = Int64, examples(480_000))]
    discount_amount: i64,
    /// Rupiah of PBJT charged, on taxed lines only, with the same meaning in both price settings. A flagged sale can make it negative.
    #[schema(format = Int64, examples(480_000))]
    tax_amount: i64,
    /// Rupiah the customers owed for these sales, with PBJT in both price settings. Without the money of `passThroughAmount`. Refunds are not taken off. A flagged sale can make it negative.
    #[schema(format = Int64, examples(5_280_000))]
    total_amount: i64,
    /// `totalAmount` minus `taxAmount`: the sales without PBJT, with the same meaning in both price settings.
    #[schema(format = Int64, examples(4_800_000))]
    sales_excluding_tax_amount: i64,
    /// Rupiah paid back in the refunds made on the business dates of the group, whatever the business date of the sale they refund. Without the money of `passThroughAmount`.
    #[schema(format = Int64, minimum = 0, examples(44_000))]
    refund_amount: i64,
    /// Rupiah of PBJT inside `refundAmount`.
    #[schema(format = Int64, minimum = 0, examples(4_000))]
    refund_tax_amount: i64,
    /// Rupiah of these sales that the shop only hands on, such as the amount of a top-up, less what came back in the refunds of the group. It is in none of the other amounts. Negative when more came back than was handed on. It adds up every service in both directions: a cash withdrawal counts with the same sign as a top-up, although its money comes in. So it matches no balance. To compare with one, read the rows per service of `listItemSalesReport`.
    #[schema(format = Int64, examples(300_000))]
    pass_through_amount: i64,
    /// Rupiah, up to 4 decimals: the cost of the goods sold, as it was at the time of each sale, less the cost of the goods that went back to stock in the refunds of the group. Goods that a refund wrote off as waste keep their cost. A sale line whose cost is unknown adds nothing. Negative when more cost came back than was sold. Null without `costs.view`.
    #[schema(
        required = true,
        pattern = "^-?[0-9]+(\\.[0-9]{1,4})?$",
        examples("1904000")
    )]
    cost_amount: Option<String>,
    /// Rupiah, up to 4 decimals: `salesExcludingTaxAmount` less the refunds without PBJT (`refundAmount` minus `refundTaxAmount`), less `uncostedAmount` and less `costAmount`. Negative when the group made a loss. Null without `costs.view`.
    #[schema(
        required = true,
        pattern = "^-?[0-9]+(\\.[0-9]{1,4})?$",
        examples("2856000")
    )]
    gross_profit_amount: Option<String>,
    /// Rupiah of the sales less the refunds, without PBJT, whose cost is unknown. It is not in `grossProfitAmount`, so above 0 the profit is not known in full. Negative when more of it was refunded than sold. Null without `costs.view`.
    #[schema(required = true, format = Int64, examples(0))]
    uncosted_amount: Option<i64>,
}

pub(in crate::api) fn totals_example() -> Value {
    json!({
        "salesCount": 120,
        "itemsAmount": 5_280_000,
        "discountAmount": 480_000,
        "taxAmount": 480_000,
        "totalAmount": 5_280_000,
        "salesExcludingTaxAmount": 4_800_000,
        "refundAmount": 44_000,
        "refundTaxAmount": 4_000,
        "passThroughAmount": 300_000,
        "costAmount": "1904000",
        "grossProfitAmount": "2856000",
        "uncostedAmount": 0,
    })
}

/// The sales of one outlet on one business date.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(in crate::api) struct SalesSummaryRow {
    /// The business date, by the cut-off and the time zone the outlet had when the sales were made.
    #[schema(format = Date, examples("2026-12-20"))]
    business_date: String,
    /// The outlet.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca0")
    )]
    outlet_id: String,
    #[schema(schema_with = row_totals)]
    totals: SalesTotals,
}

fn row_totals() -> utoipa::openapi::Schema {
    object_result(
        "SalesTotals",
        "The totals of the outlet on the date.",
        totals_example(),
    )
}

fn row_example() -> Value {
    json!({
        "businessDate": "2026-12-20",
        "outletId": OUTLET_EXAMPLE,
        "totals": totals_example(),
    })
}

/// The sales summary of a range of business dates.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(in crate::api) struct SalesSummaryReport {
    /// The first business date asked, included.
    #[schema(format = Date, examples("2026-12-01"))]
    business_date_from: String,
    /// The last business date asked, included.
    #[schema(format = Date, examples("2026-12-31"))]
    business_date_to: String,
    #[schema(schema_with = report_rows)]
    rows: Vec<SalesSummaryRow>,
    #[schema(schema_with = grand_totals)]
    grand_totals: SalesTotals,
    /// When the figures were read. A sale that is still on a till that has not synced is not in them.
    #[schema(format = DateTime, examples("2026-12-21T02:00:00.000Z"))]
    data_as_of: String,
}

fn report_rows() -> utoipa::openapi::Schema {
    array_result(
        "SalesSummaryRow",
        "One row for each outlet and business date that has a sale or a refund, by business date and then outlet. A refund counts on the date it was made, so a date with a refund and no sale has a row with a `salesCount` of 0. A date with neither has no row.",
        json!([row_example()]),
    )
}

fn grand_totals() -> utoipa::openapi::Schema {
    object_result("SalesTotals", "The sum of all the rows.", totals_example())
}

fn report_example() -> Value {
    json!({
        "businessDateFrom": "2026-12-01",
        "businessDateTo": "2026-12-31",
        "rows": [row_example()],
        "grandTotals": totals_example(),
        "dataAsOf": "2026-12-21T02:00:00.000Z",
    })
}

/// What one item sold on one business date at one outlet.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(in crate::api) struct ItemSalesRow {
    /// The business date, by the cut-off and the time zone the outlet had when the sales were made.
    #[schema(format = Date, examples("2026-12-20"))]
    business_date: String,
    /// The outlet.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca0")
    )]
    outlet_id: String,
    /// The item. A sale line that names an item the catalogue does not know is counted under its id.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b3001")
    )]
    item_id: String,
    /// The name as the till sent it on the latest sale of the item stored that day, so a renamed item keeps its old name on old days. On a date with no sale of the item it is the name on the sale line that was refunded. It may be empty, because a till's text is kept as sent.
    #[schema(max_length = 1000, examples("Es kopi susu"))]
    item_name: String,
    /// Units sold, a whole number. A flagged sale can make it 0 or negative.
    #[schema(format = Int64, examples(96))]
    quantity: i64,
    /// Rupiah before discounts, at the item prices as the tills sent them, on the same price basis as `SalesTotals.itemsAmount`. Refunds are not taken off. A flagged sale can make it negative.
    #[schema(format = Int64, examples(1_920_000))]
    items_amount: i64,
    /// Rupiah of the discounts on the lines of the item, order discounts included, on the same price basis. A flagged sale can make it negative.
    #[schema(format = Int64, examples(96_000))]
    discount_amount: i64,
    /// Rupiah of the item that the shop only hands on, less what came back in the refunds made on the date. It is not in `itemsAmount`. A date on which only such money came back has a row with a `quantity` of 0.
    #[schema(format = Int64, examples(0))]
    pass_through_amount: i64,
    /// Rupiah, up to 4 decimals: the cost of the units sold, less the cost of the units that went back to stock in the refunds made on the date, as `SalesTotals.costAmount`. Null without `costs.view`.
    #[schema(
        required = true,
        pattern = "^-?[0-9]+(\\.[0-9]{1,4})?$",
        examples("729600")
    )]
    cost_amount: Option<String>,
    /// Rupiah, up to 4 decimals: the sales of the item less its refunds made on the date, without PBJT, less `uncostedAmount` and less `costAmount`. Negative when the item made a loss. Null without `costs.view`.
    #[schema(
        required = true,
        pattern = "^-?[0-9]+(\\.[0-9]{1,4})?$",
        examples("1094400")
    )]
    gross_profit_amount: Option<String>,
    /// Rupiah of the sales of the item less its refunds made on the date, without PBJT, whose cost is unknown. It is not in `grossProfitAmount`. Negative when more of it was refunded than sold. Null without `costs.view`.
    #[schema(required = true, format = Int64, examples(0))]
    uncosted_amount: Option<i64>,
}

fn item_example() -> Value {
    json!({
        "businessDate": "2026-12-20",
        "outletId": OUTLET_EXAMPLE,
        "itemId": ITEM_EXAMPLE,
        "itemName": "Es kopi susu",
        "quantity": 96,
        "itemsAmount": 1_920_000,
        "discountAmount": 96_000,
        "passThroughAmount": 0,
        "costAmount": "729600",
        "grossProfitAmount": "1094400",
        "uncostedAmount": 0,
    })
}

/// What one item sold in a range of business dates, at all the outlets asked for.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(in crate::api) struct ItemSalesTotal {
    /// The item. A sale line that names an item the catalogue does not know is counted under its id.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b3001")
    )]
    item_id: String,
    /// `itemName` of the `ItemSalesRow` of the latest business date of the range, and of the greatest outlet id when several outlets have that date.
    #[schema(max_length = 1000, examples("Es kopi susu"))]
    item_name: String,
    /// Units sold, as `ItemSalesRow.quantity`.
    #[schema(format = Int64, examples(2_880))]
    quantity: i64,
    /// Rupiah before discounts, as `ItemSalesRow.itemsAmount`.
    #[schema(format = Int64, examples(57_600_000))]
    items_amount: i64,
    /// Rupiah of the discounts, as `ItemSalesRow.discountAmount`.
    #[schema(format = Int64, examples(2_880_000))]
    discount_amount: i64,
    /// Rupiah that the shop only hands on, as `ItemSalesRow.passThroughAmount`.
    #[schema(format = Int64, examples(0))]
    pass_through_amount: i64,
    /// Rupiah, up to 4 decimals: the cost of the goods, as `ItemSalesRow.costAmount`. Null without `costs.view`.
    #[schema(
        required = true,
        pattern = "^-?[0-9]+(\\.[0-9]{1,4})?$",
        examples("21888000")
    )]
    cost_amount: Option<String>,
    /// Rupiah, up to 4 decimals: the gross profit, as `ItemSalesRow.grossProfitAmount`. Null without `costs.view`.
    #[schema(
        required = true,
        pattern = "^-?[0-9]+(\\.[0-9]{1,4})?$",
        examples("32832000")
    )]
    gross_profit_amount: Option<String>,
    /// Rupiah whose cost is unknown, as `ItemSalesRow.uncostedAmount`. Null without `costs.view`.
    #[schema(required = true, format = Int64, examples(0))]
    uncosted_amount: Option<i64>,
}

fn item_total_example() -> Value {
    json!({
        "itemId": ITEM_EXAMPLE,
        "itemName": "Es kopi susu",
        "quantity": 2_880,
        "itemsAmount": 57_600_000,
        "discountAmount": 2_880_000,
        "passThroughAmount": 0,
        "costAmount": "21888000",
        "grossProfitAmount": "32832000",
        "uncostedAmount": 0,
    })
}

/// The reports that can be exported.
///
/// - `sales_summary`: the sales summary, as `getSalesSummaryReport` returns it.
/// - `item_sales`: the item sales, as `listItemSalesReport` returns them, all of them.
/// - `sales_refunds`: every line of every sale and every refund of the range, one row each. It has no JSON report.
#[derive(Clone, Copy, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[schema(examples("sales_summary"))]
pub(in crate::api) enum ReportKind {
    SalesSummary,
    ItemSales,
    SalesRefunds,
}

impl ReportKind {
    fn parse(text: &str) -> Result<Self, Response> {
        Self::deserialize(StrDeserializer::<serde::de::value::Error>::new(text)).map_err(|_| {
            invalid_query(
                "report",
                "`report` is `sales_summary`, `item_sales` or `sales_refunds`.".to_owned(),
            )
        })
    }

    fn name(self) -> &'static str {
        match self {
            Self::SalesSummary => "sales_summary",
            Self::ItemSales => "item_sales",
            Self::SalesRefunds => "sales_refunds",
        }
    }
}

success_body!(
    pub(in crate::api) SalesSummaryReportBody,
    "Body of a successful response that returns the sales summary of a range of business dates.",
    SalesSummaryReport,
    object_result(
        "SalesSummaryReport",
        "The sales summary.",
        report_example()
    )
);

success_body!(
    pub(in crate::api) ItemSalesListBody,
    "Body of a successful response that returns a page of item sales.",
    Vec<ItemSalesRow>,
    array_result(
        "ItemSalesRow",
        "The lines of the page.",
        json!([item_example()])
    )
);

success_body!(
    pub(in crate::api) ItemSalesTotalListBody,
    "Body of a successful response that returns a page of item sales totals.",
    Vec<ItemSalesTotal>,
    array_result(
        "ItemSalesTotal",
        "The lines of the page.",
        json!([item_total_example()])
    )
);

/// Query of `getSalesSummaryReport` and `exportReport`.
#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(rename_all = "camelCase")]
pub(in crate::api) struct ReportQuery {
    /// The first business date of the range, included, written `YYYY-MM-DD`.
    #[param(format = Date, example = "2026-12-01")]
    business_date_from: String,
    /// The last business date of the range, included, written `YYYY-MM-DD`. At most 92 days after `businessDateFrom`, so a range covers at most 93 days.
    #[param(format = Date, example = "2026-12-31")]
    business_date_to: String,
    /// Only this outlet. Absent covers every outlet the user works in.
    #[param(format = "uuid", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca0")]
    outlet_id: Option<String>,
}

/// Query of `listItemSalesReport`.
#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(rename_all = "camelCase")]
pub(in crate::api) struct ItemSalesQuery {
    /// The first business date of the range, included, written `YYYY-MM-DD`.
    #[param(format = Date, example = "2026-12-01")]
    business_date_from: String,
    /// The last business date of the range, included, written `YYYY-MM-DD`. At most 92 days after `businessDateFrom`, so a range covers at most 93 days.
    #[param(format = Date, example = "2026-12-31")]
    business_date_to: String,
    /// Only this outlet. Absent covers every outlet the user works in.
    #[param(format = "uuid", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca0")]
    outlet_id: Option<String>,
    /// `businessDate`, `quantity`, `itemsAmount` or `passThroughAmount`, with `-` in front for descending order. Default `-itemsAmount`.
    #[param(example = "-itemsAmount")]
    sort: Option<String>,
    /// The page, counted from 1. Default 1.
    #[param(minimum = 1, example = 1)]
    page: Option<u64>,
    /// How many lines a page holds, 1 to 200. Default 50.
    #[param(minimum = 1, maximum = 200, example = 50)]
    page_size: Option<u64>,
}

/// Query of `listItemSalesTotals`.
#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(rename_all = "camelCase")]
pub(in crate::api) struct ItemSalesTotalQuery {
    /// The first business date of the range, included, written `YYYY-MM-DD`.
    #[param(format = Date, example = "2026-12-01")]
    business_date_from: String,
    /// The last business date of the range, included, written `YYYY-MM-DD`. At most 92 days after `businessDateFrom`, so a range covers at most 93 days.
    #[param(format = Date, example = "2026-12-31")]
    business_date_to: String,
    /// Only this outlet. Absent covers every outlet the user works in.
    #[param(format = "uuid", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca0")]
    outlet_id: Option<String>,
    /// `quantity`, `itemsAmount` or `passThroughAmount`, with `-` in front for descending order. Default `-itemsAmount`.
    #[param(example = "-itemsAmount")]
    sort: Option<String>,
    /// The page, counted from 1. Default 1.
    #[param(minimum = 1, example = 1)]
    page: Option<u64>,
    /// How many items a page holds, 1 to 200. Default 50.
    #[param(minimum = 1, maximum = 200, example = 50)]
    page_size: Option<u64>,
}

response_examples!(
    ReportBadRange,
    "A query parameter is missing, malformed or out of range (`E-100008`), the first date is after the last (`E-600001`), or the range is longer than 93 days (`E-600002`).",
    [
        (
            "invalidQuery",
            "A query parameter is refused.",
            ApiError::InvalidQuery
        ),
        (
            "reversed",
            "The first date is after the last.",
            ApiError::ReportRangeReversed
        ),
        (
            "tooLong",
            "The range is longer than 93 days.",
            ApiError::ReportRangeTooLong
        ),
    ]
);

response_examples!(
    ReportRefused,
    "The user lacks the permission of the operation (`E-110011`), or `outletId` is not an outlet the user works in, an unknown one included (`E-180002`).",
    [
        (
            "permission",
            "The user lacks the permission.",
            ApiError::PermissionDenied
        ),
        (
            "outOfScope",
            "The outlet is outside the user's outlets.",
            ApiError::OutletOutOfScope
        ),
    ]
);

// Every outlet of the caller, or the one asked for, which the caller must work in. An unknown or
// foreign outlet is the same refusal, so the answer never says whether an outlet exists.
fn outlets_of(person: &Person, outlet_id: Option<Uuid>) -> Result<Vec<Uuid>, ApiError> {
    match outlet_id {
        Some(id) if person.outlet_ids.contains(&id) => Ok(vec![id]),
        Some(_) => Err(ApiError::OutletOutOfScope),
        None => Ok(person.outlet_ids.clone()),
    }
}

fn cost_and_profit(costs: Costs, costed_amount: i64, cost_e4: CostSum) -> [Option<String>; 2] {
    [cost_e4.0, gross_profit_e4(costed_amount, cost_e4)].map(|e4| costs.show(e4))
}

impl SalesTotals {
    pub(in crate::api) fn of(totals: &Totals, costs: Costs) -> Result<Self, ApiError> {
        let [cost_amount, gross_profit_amount] =
            cost_and_profit(costs, totals.costed_amount, totals.cost_e4);
        Ok(Self {
            sales_count: i32::try_from(totals.sales_count).map_err(|_| past_range())?,
            items_amount: totals.items_amount,
            discount_amount: totals.discount_amount,
            tax_amount: totals.tax_amount,
            total_amount: totals.total_amount,
            sales_excluding_tax_amount: totals.sales_excluding_tax()?,
            refund_amount: totals.refund_amount,
            refund_tax_amount: totals.refund_tax_amount,
            pass_through_amount: totals.pass_through_amount,
            cost_amount,
            gross_profit_amount,
            uncosted_amount: costs.show_amount(totals.uncosted()?),
        })
    }
}

fn summary_report(
    range: DateRange,
    lines: &[SummaryLine],
    costs: Costs,
    data_as_of: TimeDateTimeWithTimeZone,
) -> Result<SalesSummaryReport, ApiError> {
    let rows = lines
        .iter()
        .map(|line| {
            Ok(SalesSummaryRow {
                business_date: line.business_date.to_string(),
                outlet_id: line.outlet_id.to_string(),
                totals: SalesTotals::of(&line.totals, costs)?,
            })
        })
        .collect::<Result<_, ApiError>>()?;
    Ok(SalesSummaryReport {
        business_date_from: range.from,
        business_date_to: range.to,
        rows,
        grand_totals: SalesTotals::of(&sum_totals(lines.iter().map(|line| &line.totals))?, costs)?,
        data_as_of: utc_text(data_as_of),
    })
}

fn item_row(line: ItemLine, costs: Costs) -> ItemSalesRow {
    let [cost_amount, gross_profit_amount] =
        cost_and_profit(costs, line.costed_amount, line.cost_e4);
    ItemSalesRow {
        business_date: line.business_date.to_string(),
        outlet_id: line.outlet_id.to_string(),
        item_id: line.item_id.to_string(),
        item_name: line.item_name,
        quantity: line.quantity,
        items_amount: line.items_amount,
        discount_amount: line.discount_amount,
        pass_through_amount: line.pass_through_amount,
        cost_amount,
        gross_profit_amount,
        uncosted_amount: costs.show_amount(line.uncosted_amount),
    }
}

fn item_total(line: ItemTotalLine, costs: Costs) -> ItemSalesTotal {
    let [cost_amount, gross_profit_amount] =
        cost_and_profit(costs, line.costed_amount, line.cost_e4);
    ItemSalesTotal {
        item_id: line.item_id.to_string(),
        item_name: line.item_name,
        quantity: line.quantity,
        items_amount: line.items_amount,
        discount_amount: line.discount_amount,
        pass_through_amount: line.pass_through_amount,
        cost_amount,
        gross_profit_amount,
        uncosted_amount: costs.show_amount(line.uncosted_amount),
    }
}

#[utoipa::path(
    get,
    path = "/reports/sales-summary",
    operation_id = "getSalesSummaryReport",
    tag = crate::api::REPORTS_TAG,
    summary = "Get the sales summary of a range of business dates",
    description = "Returns the sales of the outlets the user works in as one row for each outlet and business date from `businessDateFrom` to `businessDateTo`, both required and both included, and the sum of all the rows. It needs `reports.view`, and a bearer token answers 401. Without `outletId` it covers every outlet the user works in, an archived one included. An `outletId` that the user does not work in, an unknown one included, answers 403 `E-180002`. A cashier device calls it for its staff member, in its own outlet only. A missing parameter, a date that is not written `YYYY-MM-DD` or that no day has, and an `outletId` that is not a UUID answer 400 `E-100008`. `businessDateFrom` after `businessDateTo` answers 400 `E-600001`, and a range of more than 93 days answers 400 `E-600002`. A sale counts on its own business date, the one `listSales` filters by, and a refund counts on the business date on which it was made, which can be later than the date of its sale, so a date with only a refund has a row with a `salesCount` of 0. Net sales are `totalAmount` minus `refundAmount`. `grossProfitAmount` is the sales without PBJT and after refunds, less the cost of the goods as it was at the time of the sale, so a later cost changes no past figure. A sale line whose cost is unknown is in `uncostedAmount` and never in the profit. `costAmount`, `grossProfitAmount` and `uncostedAmount` are null without `costs.view`. The current business date is included. A sale is in the report once its push is acknowledged, so a sale on a till that has not synced is missing, and `dataAsOf` says when the figures were read. The report and `getDayCloseReport` count a sale and a refund by different dates, so their figures differ in six cases: a sale made on a shift that opened on another business date, a refund that names a shift that opened on an earlier business date than the refund, a sale or a refund of a shift the server does not hold, which the day close leaves out, a sale flagged `totals_mismatch`, because the day close adds the payments and this report adds the amount of the sale, the money that only passes through, which the tender totals hold, and a refund that the server could not store, whose cash is only in the cash refunds of its shift. It works when the tenant is `read_only`. A statement that takes longer than 10 seconds answers 503 `E-100004`.",
    params(ReportQuery, StaffPrincipal),
    security(("session" = []), ("device" = [])),
    responses(
        (status = OK, description = "The sales summary.", body = SalesSummaryReportBody),
        (status = BAD_REQUEST, response = inline(ReportBadRange)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(StaffOutletReadRefused)),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(in crate::api) async fn get_sales_summary_report(
    principal: StaffPrincipal,
    State(database): State<Database>,
    query: Result<ApiQuery<ReportQuery>, Response>,
) -> Result<Json<SalesSummaryReportBody>, Response> {
    principal.require(Permission::ReportsView)?;
    let ApiQuery(query) = query?;
    let outlet_id = uuid_param(query.outlet_id.as_deref(), "outletId")?;
    let range = DateRange::parse(query.business_date_from, query.business_date_to)?;
    let person = principal.person_for_read();
    let outlet_ids = outlets_of(person, outlet_id)?;

    // Taken before the snapshot, so every figure is at least as new as the time it states.
    let data_as_of = TimeDateTimeWithTimeZone::now_utc();
    let tx = report_tx(&database, person.tenant_id).await?;
    let lines = query::summary_lines(&tx, &range, &outlet_ids).await?;
    tx.commit().await.map_err(database_error)?;
    let report = summary_report(range, &lines, Costs::of(person), data_as_of)?;
    Ok(Json(SalesSummaryReportBody::new(report, Meta::default())))
}

#[utoipa::path(
    get,
    path = "/reports/item-sales",
    operation_id = "listItemSalesReport",
    tag = crate::api::REPORTS_TAG,
    summary = "List what each item sold in a range of business dates",
    description = "Returns one page of lines, each the sales of one item at one outlet on one business date, from `businessDateFrom` to `businessDateTo`, both required and both included. It needs `reports.view`, and a bearer token answers 401. Without `outletId` it covers every outlet the user works in, an archived one included. An `outletId` that the user does not work in, an unknown one included, answers 403 `E-180002`. A cashier device calls it for its staff member, in its own outlet only. A missing parameter, a date that is not written `YYYY-MM-DD` or that no day has, an `outletId` that is not a UUID, a `sort` that is not listed, and a bad `page` or `pageSize` answer 400 `E-100008`. `businessDateFrom` after `businessDateTo` answers 400 `E-600001`, and a range of more than 93 days answers 400 `E-600002`. The order is `sort`, then the business date, the outlet and the item, so lines that tie never skip or repeat across pages. `meta.total` is the number of lines in the range. The lines come from the same sales and the same dates as `getSalesSummaryReport`. Refunds are not taken off `quantity`, `itemsAmount` and `discountAmount`. `passThroughAmount`, `costAmount`, `grossProfitAmount` and `uncostedAmount` are after the refunds made on the date, so the lines add up to the summary, and a date on which an item was only refunded has a line with a `quantity` of 0. The last three are null without `costs.view`. A line of a recipe or an option is counted under the item sold, and its ingredients are not listed. A sale on a till that has not synced is missing, as in the summary. It works when the tenant is `read_only`. A statement that takes longer than 10 seconds answers 503 `E-100004`.",
    params(ItemSalesQuery, StaffPrincipal),
    security(("session" = []), ("device" = [])),
    responses(
        (status = OK, description = "A page of item sales.", body = ItemSalesListBody),
        (status = BAD_REQUEST, response = inline(ReportBadRange)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(StaffOutletReadRefused)),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(in crate::api) async fn list_item_sales_report(
    principal: StaffPrincipal,
    State(database): State<Database>,
    query: Result<ApiQuery<ItemSalesQuery>, Response>,
) -> Result<Json<ItemSalesListBody>, Response> {
    principal.require(Permission::ReportsView)?;
    let ApiQuery(query) = query?;
    let paging = Paging::new(query.page, query.page_size)?;
    let order_by = query::item_order(query.sort.as_deref())?;
    let outlet_id = uuid_param(query.outlet_id.as_deref(), "outletId")?;
    let range = DateRange::parse(query.business_date_from, query.business_date_to)?;
    let person = principal.person_for_read();
    let outlet_ids = outlets_of(person, outlet_id)?;

    let tx = report_tx(&database, person.tenant_id).await?;
    let (lines, total) = query::item_lines(&tx, paging, &order_by, &range, &outlet_ids).await?;
    tx.commit().await.map_err(database_error)?;
    let costs = Costs::of(person);
    let rows = lines
        .into_iter()
        .map(|line| item_row(line, costs))
        .collect();
    Ok(Json(ItemSalesListBody::new(rows, paging.meta(total))))
}

#[utoipa::path(
    get,
    path = "/reports/item-sales/totals",
    operation_id = "listItemSalesTotals",
    tag = crate::api::REPORTS_TAG,
    summary = "List what each item sold in total in a range of business dates",
    description = "Returns one page of lines, one for each item, with the sales of the item added up over the business dates from `businessDateFrom` to `businessDateTo`, both required and both included, and over the outlets. It needs `reports.view`, and a bearer token answers 401. Without `outletId` it covers every outlet the user works in, an archived one included. An `outletId` that the user does not work in, an unknown one included, answers 403 `E-180002`. A cashier device calls it for its staff member, in its own outlet only. A missing parameter, a date that is not written `YYYY-MM-DD` or that no day has, an `outletId` that is not a UUID, a `sort` that is not listed, and a bad `page` or `pageSize` answer 400 `E-100008`. `businessDateFrom` after `businessDateTo` answers 400 `E-600001`, and a range of more than 93 days answers 400 `E-600002`. The order is `sort`, then the item, so items that tie never skip or repeat across pages. `meta.total` is the number of items in the range. The figures of an item are the sums of its lines of `listItemSalesReport` for the same dates and outlets, and are before or after refunds as there. `costAmount`, `grossProfitAmount` and `uncostedAmount` are null without `costs.view`. It is not in `exportReport`. It works when the tenant is `read_only`. A statement that takes longer than 10 seconds answers 503 `E-100004`.",
    params(ItemSalesTotalQuery, StaffPrincipal),
    security(("session" = []), ("device" = [])),
    responses(
        (status = OK, description = "A page of item sales totals.", body = ItemSalesTotalListBody),
        (status = BAD_REQUEST, response = inline(ReportBadRange)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(StaffOutletReadRefused)),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(in crate::api) async fn list_item_sales_totals(
    principal: StaffPrincipal,
    State(database): State<Database>,
    query: Result<ApiQuery<ItemSalesTotalQuery>, Response>,
) -> Result<Json<ItemSalesTotalListBody>, Response> {
    principal.require(Permission::ReportsView)?;
    let ApiQuery(query) = query?;
    let paging = Paging::new(query.page, query.page_size)?;
    let order_by = query::item_total_order(query.sort.as_deref())?;
    let outlet_id = uuid_param(query.outlet_id.as_deref(), "outletId")?;
    let range = DateRange::parse(query.business_date_from, query.business_date_to)?;
    let person = principal.person_for_read();
    let outlet_ids = outlets_of(person, outlet_id)?;

    let tx = report_tx(&database, person.tenant_id).await?;
    let (lines, total) =
        query::item_total_lines(&tx, paging, &order_by, &range, &outlet_ids).await?;
    tx.commit().await.map_err(database_error)?;
    let costs = Costs::of(person);
    let rows = lines
        .into_iter()
        .map(|line| item_total(line, costs))
        .collect();
    Ok(Json(ItemSalesTotalListBody::new(rows, paging.meta(total))))
}

#[utoipa::path(
    get,
    path = "/reports/{report}/export",
    operation_id = "exportReport",
    tag = crate::api::REPORTS_TAG,
    summary = "Export a report of a range of business dates as a CSV file",
    description = "Downloads the report named by `report` for the same query as `getSalesSummaryReport`, for `item_sales` every line of `listItemSalesReport` with no paging, and for `sales_refunds` a list of every line of every sale and every refund in the range, one row each. It needs `reports.export` and the session cookie of the back office, and a bearer token answers 401. The file is UTF-8 with a byte order mark, so Excel reads the letters right, with commas between cells and a CRLF after every record, the last one included. On a PC whose list separator is a semicolon, as with the Indonesian region, a double-click puts each row in one cell, so the client tells the user to open the file with Data, From Text/CSV. The first record names the columns, and the others are the rows of the report in the order `businessDate`, `outletId` and, for the item sales, `itemId`. For the sales summary and the item sales each row has the fields of the JSON row and one more, `outletName`, the name the outlet has now, after `outletId`. For the sales summary a row also has `salesExcludingTaxAmount`, and there is no row for the sum. In both the cells of `costAmount`, `grossProfitAmount` and `uncostedAmount` are empty without `costs.view`. The `sales_refunds` list has no JSON report, and its rows are in the order `businessDate`, `outletId`, `occurredAt`, then the sale rows before the refund rows of the same instant, then the id of the sale or the refund and `saleLineId`, so every row has one place. Its `rowType` is `sale_line` or `refund_line`. A sale row has the line as stored: `itemsAmount`, `discountAmount` (order discounts included) and `amount`, the total of the line with PBJT. A flagged sale is written as the till sent it, so its figures can be 0 or negative. A refund row has the `amount` paid back, which is never negative, with `reason` and `stockAction`, and no `itemsAmount` or `discountAmount`. A refund is on the business date on which it was made, whatever the date of its sale, and `occurredAt` is the clock of the till for a sale and for a refund that a till pushed, and the clock of the server for a refund of `createRefund`, in UTC with milliseconds. A cell with no value is empty. `isPassThrough` is `true` for a line of money that the shop only hands on. For the same query, the `quantity`, `itemsAmount` and `discountAmount` of the sale rows with `isPassThrough` `false` add up to the lines of `listItemSalesReport`. `refundAmount` of `getSalesSummaryReport` is the `amount` of the refund rows without those with `isPassThrough` `true` and `return_to_stock`. `passThroughAmount` is the `amount` of the sale rows with `isPassThrough` `true`, less those refund rows. A pushed refund that paid back more than `createRefund` gives for the units that were left counts there only up to that amount, and the rest is in `refundAmount`. Money is whole rupiah, except `costAmount` and `grossProfitAmount`, which have up to 4 decimals. A cell that holds a comma, a quote or a line break is quoted and its quotes doubled, and a text cell that starts with `=`, `+`, `-`, `@`, a tab or a carriage return gets a `'` in front and is quoted, so a spreadsheet never runs it as a formula. A `'` is added in the same way after every `;`, tab and line break inside the text that such a character follows, past any quotes and spaces, because a PC whose list separator is a semicolon starts a new cell there. A number cell is never changed. `Content-Disposition` names the file with the report, the dates and the `outletId` when there is one. The response is not an envelope. A `report` that is not listed, a missing parameter, a bad date and an `outletId` that is not a UUID answer 400 `E-100008`, `businessDateFrom` after `businessDateTo` answers 400 `E-600001`, a range of more than 93 days answers 400 `E-600002`, and an `outletId` the user does not work in, an unknown one included, answers 403 `E-180002`. Those and the failures before the file begins are an `ErrorBody`. The file is sent as it is read, in chunks, while sales keep arriving, so the rows can come from slightly different moments. A sale on a till that has not synced is missing, and it joins its own business date when it arrives. The server makes one export at a time, so a second waits up to 30 seconds for the first to end and then answers 503 `E-600003` with `Retry-After`. A client that stops reading for 60 seconds ends its own download and frees the slot. A failure after the file has begun, and that stop, end the connection before the body is complete, and the client must treat a download that ends that way as broken. It works when the tenant is `read_only`.",
    params(
        ("report" = ReportKind, Path, description = "Which report to export.", example = "sales_summary"),
        ReportQuery,
    ),
    security(("session" = [])),
    responses(
        (
            status = OK,
            description = "The report as a CSV file.",
            content_type = "text/csv",
            body = String,
            headers(
                ("content-disposition" = String, description = "`attachment` and the name of the file, which holds the report, the two dates and the `outletId` when there is one. Example: `attachment; filename=\"sales_summary_2026-12-01_2026-12-31.csv\"`.")
            )
        ),
        (status = BAD_REQUEST, response = inline(ReportBadRange)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(ReportRefused)),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = inline(ExportUnavailable)),
    ),
)]
pub(in crate::api) async fn export_report(
    principal: Principal,
    State(database): State<Database>,
    State(budget): State<ExportBudget>,
    Path(report): Path<String>,
    query: Result<ApiQuery<ReportQuery>, Response>,
) -> Result<Response, Response> {
    principal.require(Permission::ReportsExport)?;
    let kind = ReportKind::parse(&report)?;
    let ApiQuery(query) = query?;
    let outlet_id = uuid_param(query.outlet_id.as_deref(), "outletId")?;
    let range = DateRange::parse(query.business_date_from, query.business_date_to)?;
    let session = &principal.session;
    let outlet_ids = outlets_of(session, outlet_id)?;

    // The text is ASCII: a name, two dates that passed the check and a UUID.
    let disposition = HeaderValue::try_from(format!(
        "attachment; filename=\"{}_{}_{}{}.csv\"",
        kind.name(),
        range.from,
        range.to,
        outlet_id.map_or_else(String::new, |id| format!("_{id}")),
    ))
    .map_err(|_| ApiError::Internal)?;
    let body = export::Export {
        kind,
        range,
        outlet_ids,
        database,
        tenant_id: session.tenant_id,
        costs: Costs::of(session),
    }
    .start(&budget)
    .await?;
    Ok((
        [
            (
                header::CONTENT_TYPE,
                HeaderValue::from_static("text/csv; charset=utf-8"),
            ),
            (header::CONTENT_DISPOSITION, disposition),
        ],
        body,
    )
        .into_response())
}
