// `getCashSummaryReport` and `listCashMovementReport` (`docs/contract/reports-owner-app.md`). A
// cash record counts on the business date and at the outlet of its shift, as in the day close, so
// the two reports agree. Both read the records themselves: a shop makes a few a day, so there is no
// rollup.

use axum::{Json, extract::State, response::Response};
use sea_orm::{
    DbBackend, FromQueryResult, Statement,
    prelude::{TimeDate, TimeDateTimeWithTimeZone, Uuid},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use utoipa::{
    IntoParams, ToSchema,
    openapi::{
        Ref,
        schema::{ObjectBuilder, OneOfBuilder, Schema, Type},
    },
};

use super::{
    OUTLET_EXAMPLE, ReportBadRange, ReportQuery, ReportRefused, outlets_of,
    query::{RANGE_FILTER, past_range, range_values},
    range::DateRange,
};
use crate::{
    api::{
        envelope::{Meta, array_result, object_result, success_body},
        error::{
            ApiError, DatabaseUnavailable, Internal, NotSignedIn, database_error, internal,
            invalid_query,
        },
        fields::uuid_param,
        paging::Paging,
        principal::Principal,
        query::ApiQuery,
        shifts::{CashMovement, CashMovementReason, movement_example, staff_names},
        subscription::utc_text,
        till_close::report_tx,
    },
    db::{Database, TenantTx, entity::cash_movement},
    permission::Permission,
};

// A cash refund is in the sales reports, so it is in neither read.
const RECORDS: &str = "from shift r
     join cash_movement m on m.tenant_id = r.tenant_id and m.shift_id = r.id
         and m.kind in ('pay_in', 'pay_out')";

/// The cash put in and taken out for one reason.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(in crate::api) struct CashSummaryRow {
    #[schema(required = true, schema_with = row_reason)]
    reason: Option<CashMovementReason>,
    /// Records of cash put in.
    #[schema(minimum = 0, examples(1))]
    pay_in_count: i32,
    /// Rupiah put in, as the tills sent the amounts.
    #[schema(format = Int64, examples(500_000))]
    pay_in_amount: i64,
    /// Records of cash taken out.
    #[schema(minimum = 0, examples(2))]
    pay_out_count: i32,
    /// Rupiah taken out, as the tills sent the amounts.
    #[schema(format = Int64, examples(550_000))]
    pay_out_amount: i64,
    /// `payInAmount` minus `payOutAmount`.
    #[schema(format = Int64, examples(-50_000))]
    net_amount: i64,
}

fn row_reason() -> Schema {
    OneOfBuilder::new()
        .item(ObjectBuilder::new().schema_type(Type::Null))
        .item(Ref::from_schema_name("CashMovementReason"))
        .description(Some(
            "The reason of the records. Null for the records without a reason.",
        ))
        .examples([json!("expense")])
        .into()
}

fn row_example() -> Value {
    json!({
        "reason": "expense",
        "payInCount": 1,
        "payInAmount": 500_000,
        "payOutCount": 2,
        "payOutAmount": 550_000,
        "netAmount": -50_000,
    })
}

/// The cash records of a range of business dates, added up by reason.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(in crate::api) struct CashSummaryReport {
    /// The first business date asked, included.
    #[schema(format = Date, examples("2026-12-01"))]
    business_date_from: String,
    /// The last business date asked, included.
    #[schema(format = Date, examples("2026-12-31"))]
    business_date_to: String,
    #[schema(schema_with = report_rows)]
    rows: Vec<CashSummaryRow>,
    /// When the figures were read. A record that is still on a till that has not synced is not in them.
    #[schema(format = DateTime, examples("2026-12-21T02:00:00.000Z"))]
    data_as_of: String,
}

fn report_rows() -> Schema {
    array_result(
        "CashSummaryRow",
        "One row for each reason that has a record, in the order of `CashMovementReason`, with the records without a reason last.",
        json!([row_example()]),
    )
}

/// A cash record of a till, with the business date and the outlet of its shift.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(in crate::api) struct CashMovementReportRow {
    /// The business date of the shift of the record.
    #[schema(format = Date, examples("2026-12-20"))]
    business_date: String,
    /// The outlet of the shift.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca0")
    )]
    outlet_id: String,
    #[schema(schema_with = row_movement)]
    movement: CashMovement,
}

fn row_movement() -> Schema {
    object_result("CashMovement", "The record.", movement_example())
}

fn movement_row_example() -> Value {
    json!({
        "businessDate": "2026-12-20",
        "outletId": OUTLET_EXAMPLE,
        "movement": movement_example(),
    })
}

success_body!(
    pub(in crate::api) CashSummaryReportBody,
    "Body of a successful response that returns the cash records of a range of business dates by reason.",
    CashSummaryReport,
    object_result(
        "CashSummaryReport",
        "The cash summary.",
        json!({
            "businessDateFrom": "2026-12-01",
            "businessDateTo": "2026-12-31",
            "rows": [row_example()],
            "dataAsOf": "2026-12-21T02:00:00.000Z",
        })
    )
);

success_body!(
    pub(in crate::api) CashMovementReportListBody,
    "Body of a successful response that returns a page of cash records.",
    Vec<CashMovementReportRow>,
    array_result(
        "CashMovementReportRow",
        "The records of the page.",
        json!([movement_row_example()])
    )
);

/// Query of `listCashMovementReport`.
#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(rename_all = "camelCase")]
pub(in crate::api) struct CashMovementReportQuery {
    /// The first business date of the range, included, written `YYYY-MM-DD`.
    #[param(format = Date, example = "2026-12-01")]
    business_date_from: String,
    /// The last business date of the range, included, written `YYYY-MM-DD`. At most 92 days after `businessDateFrom`, so a range covers at most 93 days.
    #[param(format = Date, example = "2026-12-31")]
    business_date_to: String,
    /// Only this outlet. Absent covers every outlet the user works in.
    #[param(format = "uuid", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca0")]
    outlet_id: Option<String>,
    /// Only the records with this reason.
    #[param(inline, example = "stock_purchase")]
    reason: Option<CashMovementReason>,
    /// `createdAt`, or `-createdAt` for the newest first. Default `-createdAt`.
    #[param(example = "-createdAt")]
    sort: Option<String>,
    /// The page, counted from 1. Default 1.
    #[param(minimum = 1, example = 1)]
    page: Option<u64>,
    /// How many records a page holds, 1 to 200. Default 50.
    #[param(minimum = 1, maximum = 200, example = 50)]
    page_size: Option<u64>,
}

/// The sums of one reason.
#[derive(FromQueryResult)]
struct ReasonLine {
    reason: Option<String>,
    pay_in_count: i64,
    pay_in_amount: i64,
    pay_out_count: i64,
    pay_out_amount: i64,
}

/// A record with what its shift says about it.
#[derive(FromQueryResult)]
struct RecordLine {
    business_date: TimeDate,
    outlet_id: Uuid,
    #[sea_orm(nested)]
    movement: cash_movement::Model,
}

fn summary_row(line: ReasonLine) -> Result<CashSummaryRow, ApiError> {
    let reason = line
        .reason
        .map(|name| {
            CashMovementReason::from_name(&name)
                .ok_or_else(|| internal("cash movement reason", &name))
        })
        .transpose()?;
    Ok(CashSummaryRow {
        reason,
        pay_in_count: i32::try_from(line.pay_in_count).map_err(|_| past_range())?,
        pay_in_amount: line.pay_in_amount,
        pay_out_count: i32::try_from(line.pay_out_count).map_err(|_| past_range())?,
        pay_out_amount: line.pay_out_amount,
        net_amount: line
            .pay_in_amount
            .checked_sub(line.pay_out_amount)
            .ok_or_else(past_range)?,
    })
}

async fn summary_rows(
    tx: &TenantTx,
    range: &DateRange,
    outlet_ids: &[Uuid],
) -> Result<Vec<CashSummaryRow>, ApiError> {
    let lines = ReasonLine::find_by_statement(Statement::from_sql_and_values(
        DbBackend::Postgres,
        format!(
            "select m.reason,
                    count(*) filter (where m.kind = 'pay_in') as pay_in_count,
                    coalesce(sum(m.amount) filter (where m.kind = 'pay_in'), 0)::bigint
                        as pay_in_amount,
                    count(*) filter (where m.kind = 'pay_out') as pay_out_count,
                    coalesce(sum(m.amount) filter (where m.kind = 'pay_out'), 0)::bigint
                        as pay_out_amount
             {RECORDS}
             where {RANGE_FILTER}
             group by m.reason"
        ),
        range_values(tx, range, outlet_ids),
    ))
    .all(tx)
    .await
    .map_err(database_error)?;
    let mut rows = lines
        .into_iter()
        .map(summary_row)
        .collect::<Result<Vec<_>, _>>()?;
    rows.sort_by_key(|row| row.reason.map_or(u8::MAX, |reason| reason as u8));
    Ok(rows)
}

fn record_order(sort: Option<&str>) -> Result<&'static str, Response> {
    match sort.unwrap_or("-createdAt") {
        "createdAt" => Ok("m.created_at, m.id"),
        "-createdAt" => Ok("m.created_at desc, m.id"),
        _ => Err(invalid_query(
            "sort",
            "`sort` is `createdAt`, with `-` in front for descending order.".to_owned(),
        )),
    }
}

#[utoipa::path(
    get,
    path = "/reports/cash-summary",
    operation_id = "getCashSummaryReport",
    tag = crate::api::REPORTS_TAG,
    summary = "Get the cash records of a range of business dates by reason",
    description = "Returns the cash that the tills recorded as put in and taken out of their drawers, added up by reason, from `businessDateFrom` to `businessDateTo`, both required and both included. It needs `reports.view` and the session cookie of the back office, and a bearer token answers 401. Without `outletId` it covers every outlet the user works in, an archived one included. An `outletId` that the user does not work in, an unknown one included, answers 403 `E-180002`. A missing parameter, a date that is not written `YYYY-MM-DD` or that no day has, and an `outletId` that is not a UUID answer 400 `E-100008`. `businessDateFrom` after `businessDateTo` answers 400 `E-600001`, and a range of more than 93 days answers 400 `E-600002`. A record counts on the business date and at the outlet of its shift, whatever its own time, as in `getDayCloseReport`, so the pay-ins and pay-outs of all reasons add up to `payIns` and `payOuts` of the same days. A wrong record is taken back by the opposite one, so `netAmount` is what the reason really moved. Cash refunds are not here, because the sales reports hold the refunds. A record of a shift the server does not hold is left out until the shift arrives, and a record on a till that has not synced is missing. It works when the tenant is `read_only`. A statement that takes longer than 10 seconds answers 503 `E-100004`.",
    params(ReportQuery),
    security(("session" = [])),
    responses(
        (status = OK, description = "The cash summary.", body = CashSummaryReportBody),
        (status = BAD_REQUEST, response = inline(ReportBadRange)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(ReportRefused)),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(in crate::api) async fn get_cash_summary_report(
    principal: Principal,
    State(database): State<Database>,
    query: Result<ApiQuery<ReportQuery>, Response>,
) -> Result<Json<CashSummaryReportBody>, Response> {
    principal.require(Permission::ReportsView)?;
    let ApiQuery(query) = query?;
    let outlet_id = uuid_param(query.outlet_id.as_deref(), "outletId")?;
    let range = DateRange::parse(query.business_date_from, query.business_date_to)?;
    let session = &principal.session;
    let outlet_ids = outlets_of(session, outlet_id)?;

    // Taken before the snapshot, so every figure is at least as new as the time it states.
    let data_as_of = TimeDateTimeWithTimeZone::now_utc();
    let tx = report_tx(&database, session.tenant_id).await?;
    let rows = summary_rows(&tx, &range, &outlet_ids).await?;
    tx.commit().await.map_err(database_error)?;
    let report = CashSummaryReport {
        business_date_from: range.from,
        business_date_to: range.to,
        rows,
        data_as_of: utc_text(data_as_of),
    };
    Ok(Json(CashSummaryReportBody::new(report, Meta::default())))
}

#[utoipa::path(
    get,
    path = "/reports/cash-movements",
    operation_id = "listCashMovementReport",
    tag = crate::api::REPORTS_TAG,
    summary = "List the cash records of a range of business dates",
    description = "Returns one page of the pay-ins and pay-outs of the tills, with their notes, from `businessDateFrom` to `businessDateTo`, both required and both included. It needs `reports.view` and the session cookie of the back office, and a bearer token answers 401. Without `outletId` it covers every outlet the user works in, an archived one included. An `outletId` that the user does not work in, an unknown one included, answers 403 `E-180002`. A missing parameter, a date that is not written `YYYY-MM-DD` or that no day has, an `outletId` that is not a UUID, a `reason` or a `sort` that is not listed, and a bad `page` or `pageSize` answer 400 `E-100008`. `businessDateFrom` after `businessDateTo` answers 400 `E-600001`, and a range of more than 93 days answers 400 `E-600002`. `reason` filters before the page is cut. The order is `sort`, then `id`. `meta.total` is the number of records that match, over all pages. The records are those that `getCashSummaryReport` adds up, on the same business dates, so cash refunds are not listed. It works when the tenant is `read_only`. A statement that takes longer than 10 seconds answers 503 `E-100004`.",
    params(CashMovementReportQuery),
    security(("session" = [])),
    responses(
        (status = OK, description = "A page of cash records.", body = CashMovementReportListBody),
        (status = BAD_REQUEST, response = inline(ReportBadRange)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(ReportRefused)),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(in crate::api) async fn list_cash_movement_report(
    principal: Principal,
    State(database): State<Database>,
    query: Result<ApiQuery<CashMovementReportQuery>, Response>,
) -> Result<Json<CashMovementReportListBody>, Response> {
    principal.require(Permission::ReportsView)?;
    let ApiQuery(query) = query?;
    let paging = Paging::new(query.page, query.page_size)?;
    let order_by = record_order(query.sort.as_deref())?;
    let outlet_id = uuid_param(query.outlet_id.as_deref(), "outletId")?;
    let range = DateRange::parse(query.business_date_from, query.business_date_to)?;
    let session = &principal.session;
    let outlet_ids = outlets_of(session, outlet_id)?;

    let tx = report_tx(&database, session.tenant_id).await?;
    let mut values = range_values(&tx, &range, &outlet_ids);
    let mut from_where =
        format!("select m.*, r.business_date, r.outlet_id {RECORDS} where {RANGE_FILTER}");
    if let Some(reason) = query.reason {
        values.push(reason.name().into());
        from_where.push_str(" and m.reason = $5");
    }
    let (lines, total) = paging
        .fetch_sql::<RecordLine>(&tx, &from_where, order_by, values)
        .await?;
    let names = staff_names(&tx, lines.iter().map(|line| line.movement.created_by)).await?;
    tx.commit().await.map_err(database_error)?;
    let rows = lines
        .into_iter()
        .map(|line| {
            Ok(CashMovementReportRow {
                business_date: line.business_date.to_string(),
                outlet_id: line.outlet_id.to_string(),
                movement: CashMovement::of(line.movement, &names)?,
            })
        })
        .collect::<Result<_, ApiError>>()?;
    Ok(Json(CashMovementReportListBody::new(
        rows,
        paging.meta(total),
    )))
}
