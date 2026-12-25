// `getProfitReport` (`docs/contract/reports-owner-app.md`, "Net profit"). The gross profit comes
// from the rollups of the sales summary, so the two reports agree. The costs are read as they are:
// there are a few a day, and one can be entered or deleted for a past date, so there is no rollup.

use std::collections::BTreeMap;

use axum::{Json, extract::State, response::Response};
use sea_orm::{
    DbBackend, FromQueryResult, Statement, Value as SqlValue,
    prelude::{TimeDate, TimeDateTimeWithTimeZone},
};
use serde::Serialize;
use serde_json::{Value, json};
use utoipa::{ToSchema, openapi::Schema};

use super::{
    ReportBadRange, ReportQuery, ReportRefused,
    cash::RECORDS,
    outlets_of,
    query::{
        RANGE_FILTER, SummaryLine, Totals, gross_profit_e4, past_range, range_values, sum_totals,
        summary_lines,
    },
    range::DateRange,
};
use crate::{
    api::{
        envelope::{Meta, array_result, object_result, success_body},
        error::{ApiError, DatabaseUnavailable, Internal, NotSignedIn, database_error},
        fields::uuid_param,
        principal::Principal,
        query::ApiQuery,
        stock::cost_text,
        subscription::utc_text,
        till_close::report_tx,
    },
    db::{Database, TenantTx},
    permission::Permission,
};

/// What the shop earned on a group of business dates, less what it cost to run.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(in crate::api) struct ProfitTotals {
    /// Rupiah of the sales less the refunds, without PBJT and without the money that the shop only hands on.
    #[schema(format = Int64, examples(4_760_000))]
    net_sales_excluding_tax_amount: i64,
    /// Rupiah, up to 4 decimals: the cost of the goods sold, as `SalesTotals.costAmount`.
    #[schema(pattern = "^-?[0-9]+(\\.[0-9]{1,4})?$", examples("1904000"))]
    cost_amount: String,
    /// Rupiah of `netSalesExcludingTaxAmount` whose cost is unknown. It is in no profit figure, so above 0 the profit is not known in full.
    #[schema(format = Int64, examples(0))]
    uncosted_amount: i64,
    /// Rupiah, up to 4 decimals: `netSalesExcludingTaxAmount` minus `uncostedAmount` minus `costAmount`. Negative is a loss.
    #[schema(pattern = "^-?[0-9]+(\\.[0-9]{1,4})?$", examples("2856000"))]
    gross_profit_amount: String,
    /// Rupiah of the costs paid from the drawers: the pay-outs less the pay-ins with the reason `expense`. Negative when more was put back than taken out.
    #[schema(format = Int64, examples(50_000))]
    drawer_expense_amount: i64,
    /// Rupiah of the costs entered with `createExpense`.
    #[schema(format = Int64, minimum = 0, examples(2_000_000))]
    entered_expense_amount: i64,
    /// Rupiah, up to 4 decimals: `grossProfitAmount` minus `drawerExpenseAmount` minus `enteredExpenseAmount`. Negative is a loss.
    #[schema(pattern = "^-?[0-9]+(\\.[0-9]{1,4})?$", examples("806000"))]
    net_profit_amount: String,
}

fn totals_example() -> Value {
    json!({
        "netSalesExcludingTaxAmount": 4_760_000,
        "costAmount": "1904000",
        "uncostedAmount": 0,
        "grossProfitAmount": "2856000",
        "drawerExpenseAmount": 50_000,
        "enteredExpenseAmount": 2_000_000,
        "netProfitAmount": "806000",
    })
}

/// The profit of one business date, all the outlets of the report added up.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(in crate::api) struct ProfitRow {
    /// The business date.
    #[schema(format = Date, examples("2026-12-20"))]
    business_date: String,
    #[schema(schema_with = row_totals)]
    totals: ProfitTotals,
}

fn row_totals() -> Schema {
    object_result("ProfitTotals", "The totals of the date.", totals_example())
}

fn row_example() -> Value {
    json!({ "businessDate": "2026-12-20", "totals": totals_example() })
}

/// The net profit of a range of business dates.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(in crate::api) struct ProfitReport {
    /// The first business date asked, included.
    #[schema(format = Date, examples("2026-12-01"))]
    business_date_from: String,
    /// The last business date asked, included.
    #[schema(format = Date, examples("2026-12-31"))]
    business_date_to: String,
    #[schema(schema_with = report_rows)]
    rows: Vec<ProfitRow>,
    #[schema(schema_with = grand_totals)]
    grand_totals: ProfitTotals,
    /// When the figures were read. A sale or a cash record that is still on a till that has not synced is not in them.
    #[schema(format = DateTime, examples("2026-12-21T02:00:00.000Z"))]
    data_as_of: String,
}

fn report_rows() -> Schema {
    array_result(
        "ProfitRow",
        "One row for each business date that has a sale, a refund or a cost, from the oldest. A date with none has no row.",
        json!([row_example()]),
    )
}

fn grand_totals() -> Schema {
    object_result("ProfitTotals", "The sum of all the rows.", totals_example())
}

success_body!(
    pub(in crate::api) ProfitReportBody,
    "Body of a successful response that returns the net profit of a range of business dates.",
    ProfitReport,
    object_result(
        "ProfitReport",
        "The profit report.",
        json!({
            "businessDateFrom": "2026-12-01",
            "businessDateTo": "2026-12-31",
            "rows": [row_example()],
            "grandTotals": totals_example(),
            "dataAsOf": "2026-12-21T02:00:00.000Z",
        })
    )
);

/// The costs of one business date.
#[derive(FromQueryResult)]
struct CostLine {
    business_date: TimeDate,
    drawer_expense_amount: i64,
    entered_expense_amount: i64,
}

// `$5` is whether the costs of the whole business count.
async fn cost_lines(tx: &TenantTx, values: Vec<SqlValue>) -> Result<Vec<CostLine>, ApiError> {
    CostLine::find_by_statement(Statement::from_sql_and_values(
        DbBackend::Postgres,
        format!(
            "select c.business_date, sum(c.drawer)::bigint as drawer_expense_amount,
                    sum(c.entered)::bigint as entered_expense_amount
             from (select r.business_date,
                          case m.kind when 'pay_out' then m.amount else -m.amount end as drawer,
                          0 as entered
                   {RECORDS}
                   where {RANGE_FILTER} and m.reason = 'expense'
                   union all
                   select r.business_date, 0, r.amount
                   from expense r
                   where r.tenant_id = $1 and r.business_date between $2::date and $3::date
                     and (r.outlet_id = any($4) or ($5 and r.outlet_id is null))) c
             group by c.business_date"
        ),
        values,
    ))
    .all(tx)
    .await
    .map_err(database_error)
}

/// The figures of a group of business dates that the profit is worked out from.
#[derive(Default)]
struct Figures {
    sales: Totals,
    drawer_expense_amount: i64,
    entered_expense_amount: i64,
}

impl Figures {
    fn totals(&self) -> Result<ProfitTotals, ApiError> {
        let gross_e4 = gross_profit_e4(self.sales.costed_amount, self.sales.cost_e4);
        let expenses =
            i128::from(self.drawer_expense_amount) + i128::from(self.entered_expense_amount);
        Ok(ProfitTotals {
            net_sales_excluding_tax_amount: self.sales.income()?,
            cost_amount: cost_text(self.sales.cost_e4.0),
            uncosted_amount: self.sales.uncosted()?,
            gross_profit_amount: cost_text(gross_e4),
            drawer_expense_amount: self.drawer_expense_amount,
            entered_expense_amount: self.entered_expense_amount,
            net_profit_amount: cost_text(gross_e4 - expenses * 10_000),
        })
    }
}

fn sum(mut amounts: impl Iterator<Item = i64>) -> Result<i64, ApiError> {
    amounts.try_fold(0, i64::checked_add).ok_or_else(past_range)
}

fn profit_report(
    range: DateRange,
    sales: &[SummaryLine],
    costs: Vec<CostLine>,
    data_as_of: TimeDateTimeWithTimeZone,
) -> Result<ProfitReport, ApiError> {
    let mut days = BTreeMap::<TimeDate, Figures>::new();
    for lines in sales.chunk_by(|a, b| a.business_date == b.business_date) {
        days.entry(lines[0].business_date).or_default().sales =
            sum_totals(lines.iter().map(|line| &line.totals))?;
    }
    for line in costs {
        let day = days.entry(line.business_date).or_default();
        day.drawer_expense_amount = line.drawer_expense_amount;
        day.entered_expense_amount = line.entered_expense_amount;
    }
    let all = Figures {
        sales: sum_totals(days.values().map(|day| &day.sales))?,
        drawer_expense_amount: sum(days.values().map(|day| day.drawer_expense_amount))?,
        entered_expense_amount: sum(days.values().map(|day| day.entered_expense_amount))?,
    };
    let rows = days
        .iter()
        .map(|(business_date, day)| {
            Ok(ProfitRow {
                business_date: business_date.to_string(),
                totals: day.totals()?,
            })
        })
        .collect::<Result<_, ApiError>>()?;
    Ok(ProfitReport {
        business_date_from: range.from,
        business_date_to: range.to,
        rows,
        grand_totals: all.totals()?,
        data_as_of: utc_text(data_as_of),
    })
}

#[utoipa::path(
    get,
    path = "/reports/profit",
    operation_id = "getProfitReport",
    tag = crate::api::REPORTS_TAG,
    summary = "Get the net profit of a range of business dates",
    description = "Returns the gross profit, the costs of the shop and the net profit as one row for each business date from `businessDateFrom` to `businessDateTo`, both required and both included, with the outlets added up, and the sum of all the rows. It needs `reports.view`, `costs.view` and `expenses.manage`, and a user who lacks one of them gets 403 `E-110011`. It takes the session cookie of the back office, and a bearer token answers 401. Without `outletId` it covers every outlet the user works in, an archived one included. An `outletId` that the user does not work in, an unknown one included, answers 403 `E-180002`. A missing parameter, a date that is not written `YYYY-MM-DD` or that no day has, and an `outletId` that is not a UUID answer 400 `E-100008`. `businessDateFrom` after `businessDateTo` answers 400 `E-600001`, and a range of more than 93 days answers 400 `E-600002`. The net profit is the gross profit less the cash records with the reason `expense` and the costs entered with `createExpense`. No other cash record lowers it: goods bought for the shop count through the cost of the goods sold, and a bank deposit, the money of the owner, change money and a cash withdrawal are not costs. Sales, refunds and `grossProfitAmount` are those of `getSalesSummaryReport` for the same query. A sale whose cost is unknown is in `uncostedAmount` and in no profit, so above 0 the real profit is not known in full. A cost paid from the drawer counts on the business date and at the outlet of its shift, as in `getCashSummaryReport`, and one of a shift the server does not hold is left out until the shift arrives. An entered cost counts in full on its `businessDate`, so a date with the rent shows a loss: read a month and not a day. A cost of the whole business counts only without `outletId` and for a user who works in all outlets. It is never divided, so the net profits of the outlets add up to more than that of the business by these costs. A cost that is entered or deleted later changes the report of its date. A sale or a cash record on a till that has not synced is missing. It works when the tenant is `read_only`. A statement that takes longer than 10 seconds answers 503 `E-100004`.",
    params(ReportQuery),
    security(("session" = [])),
    responses(
        (status = OK, description = "The profit report.", body = ProfitReportBody),
        (status = BAD_REQUEST, response = inline(ReportBadRange)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(ReportRefused)),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(in crate::api) async fn get_profit_report(
    principal: Principal,
    State(database): State<Database>,
    query: Result<ApiQuery<ReportQuery>, Response>,
) -> Result<Json<ProfitReportBody>, Response> {
    principal.require(Permission::ReportsView)?;
    principal.require(Permission::CostsView)?;
    // The report shows the entered costs, wages included.
    principal.require(Permission::ExpensesManage)?;
    let ApiQuery(query) = query?;
    let outlet_id = uuid_param(query.outlet_id.as_deref(), "outletId")?;
    let range = DateRange::parse(query.business_date_from, query.business_date_to)?;
    let session = &principal.session;
    let outlet_ids = outlets_of(session, outlet_id)?;

    // Taken before the snapshot, so every figure is at least as new as the time it states.
    let data_as_of = TimeDateTimeWithTimeZone::now_utc();
    let tx = report_tx(&database, session.tenant_id).await?;
    let sales = summary_lines(&tx, &range, &outlet_ids).await?;
    let mut values = range_values(&tx, &range, &outlet_ids);
    values.push((session.has_all_outlets() && outlet_id.is_none()).into());
    let costs = cost_lines(&tx, values).await?;
    tx.commit().await.map_err(database_error)?;
    let report = profit_report(range, &sales, costs, data_as_of)?;
    Ok(Json(ProfitReportBody::new(report, Meta::default())))
}
