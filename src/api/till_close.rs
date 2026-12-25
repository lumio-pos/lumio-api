// `getDayCloseReport` and `listDayCloseReports` (`docs/contract/shifts-till-close.md`, "Operations"),
// and in `payments` the list of non-cash payments of a day. Nothing is stored for a day: every read
// computes it, so a late sync or a refund shows at once.

use axum::{
    Json,
    extract::{Path, State},
    response::Response,
};
use sea_orm::{
    ConnectionTrait, DbBackend, Statement,
    prelude::{TimeDate, Uuid},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use utoipa::{
    IntoParams, ToSchema,
    openapi::{
        ObjectBuilder, Schema, Type,
        schema::{ArrayBuilder, SchemaType},
    },
};

use super::{
    business_dates::{MAX_RANGE_DAYS, check_date, check_order},
    business_day::{self, OutletTimeZone},
    envelope::{Meta, array_result, object_result, success_body},
    error::{
        ApiError, DatabaseUnavailable, Internal, InvalidQueryRequest, NotSignedIn, database_error,
        invalid_query, response_examples,
    },
    fields::path_uuid,
    paging::Paging,
    principal::{AnyPrincipal, StaffPrincipal},
    query::ApiQuery,
    shifts::{
        Shift, ShiftCashBreakdown, TenderTotal, breakdown_example, shift_example,
        tender_total_example,
    },
};
use crate::{
    db::{Database, TenantTx},
    identity::Person,
    permission::Permission,
};

mod day;
pub(super) mod payments;

/// How many days a page of `listDayCloseReports` holds when `pageSize` is absent.
const DEFAULT_DAY_PAGE_SIZE: u64 = 31;
const OUTLET_EXAMPLE: &str = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca0";

/// A cashier device of the outlet and what the server knows of its last sync.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct DayCloseDevice {
    /// The device. It is listed when it was enrolled to the outlet before the business day ended and did not leave the outlet before the day started. A revoked device stays listed until it confirms an empty outbox after its revocation (`pushOperations`), or 7 days pass since it was revoked.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d10")
    )]
    device_id: String,
    /// The name of the device now.
    #[schema(min_length = 1, max_length = 100, examples("Till A"))]
    device_name: String,
    /// When the device last pushed with nothing left in its outbox. A pull, or a push that left operations in the outbox, does not move it. Null when it never did.
    #[schema(required = true, format = DateTime, examples("2026-12-20T17:30:00.000Z"))]
    last_sync_at: Option<String>,
    /// True when the device has an open shift at this outlet of this business date or an earlier one.
    #[schema(examples(false))]
    has_open_shift: bool,
    /// True when `lastSyncAt` is null or before `businessDayEndsAt`: sales of the day may still be on the device. A backlog that is still uploading keeps it true.
    #[schema(examples(true))]
    may_have_pending_sales: bool,
}

fn device_example() -> Value {
    json!({
        "deviceId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d10",
        "deviceName": "Till A",
        "lastSyncAt": "2026-12-20T17:30:00.000Z",
        "hasOpenShift": false,
        "mayHavePendingSales": false,
    })
}

/// The cash of all the shifts of a business day added up.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct DayCloseCashSummary {
    /// The sum of the opening floats, in rupiah.
    #[schema(format = Int64, examples(500_000))]
    opening_float: i64,
    #[schema(schema_with = cash_breakdown)]
    breakdown: ShiftCashBreakdown,
    /// The sum of the expected cash of the shifts, in rupiah.
    #[schema(format = Int64, examples(750_000))]
    expected_cash: i64,
    /// The sum of the cash counted at the close of the shifts, in rupiah. Null while a shift of the day is open, and when one was closed without a count.
    #[schema(required = true, format = Int64, examples(745_000))]
    counted_cash: Option<i64>,
    /// `countedCash` minus `expectedCash`, in rupiah. Negative is a shortage. Null while `countedCash` is null.
    #[schema(required = true, format = Int64, examples(-5000))]
    cash_difference: Option<i64>,
}

fn cash_breakdown() -> Schema {
    object_result(
        "ShiftCashBreakdown",
        "The sum of the parts of the expected cash.",
        breakdown_example(),
    )
}

fn cash_example() -> Value {
    json!({
        "openingFloat": 500_000,
        "breakdown": breakdown_example(),
        "expectedCash": 750_000,
        "countedCash": 745_000,
        "cashDifference": -5000,
    })
}

/// The day close of one outlet and one business date.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct DayCloseReport {
    /// The outlet.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca0")
    )]
    outlet_id: String,
    /// The business date.
    #[schema(format = Date, examples("2026-12-20"))]
    business_date: String,
    #[schema(inline)]
    time_zone: OutletTimeZone,
    /// When the business date starts, by the cut-off and the time zone the outlet had then.
    #[schema(format = DateTime, examples("2026-12-19T21:00:00.000Z"))]
    business_day_starts_at: String,
    /// When the business date ends, which is when the next one starts.
    #[schema(format = DateTime, examples("2026-12-20T21:00:00.000Z"))]
    business_day_ends_at: String,
    /// When the server computed the report.
    #[schema(format = DateTime, examples("2026-12-21T02:00:00.000Z"))]
    generated_at: String,
    /// True when no shift of the business date is open and no device has `mayHavePendingSales`. When it is false the totals are not final. `quarantinedOperationCount` and `unknownShiftOperationCount` do not change it.
    #[schema(examples(true))]
    is_complete: bool,
    #[schema(schema_with = day_tenders)]
    tender_totals: Vec<TenderTotal>,
    #[schema(schema_with = day_cash)]
    cash: DayCloseCashSummary,
    #[schema(schema_with = day_shifts)]
    shifts: Vec<Shift>,
    #[schema(schema_with = day_devices)]
    devices: Vec<DayCloseDevice>,
    /// How many rows `listDayCloseTenderPayments` returns for the day.
    #[schema(minimum = 0, examples(18))]
    non_cash_payment_count: i64,
    /// How many operations of the outlet's devices the server could not read and set aside, whose time on the device falls in the business day, or, when that time cannot be read, that arrived in it. A sale in one of them is not in the totals. A warning only: it never changes `isComplete`. Lumio staff review them.
    #[schema(minimum = 0, examples(0))]
    quarantined_operation_count: i64,
    /// How many sales of the outlet made on this business date name a shift the server does not hold, plus the closes, cash movements and refunds received on this business date that it set aside for such a shift. Their cash and payments are in no total. The count falls to 0 when the shift arrives. A warning only: it never changes `isComplete`.
    #[schema(minimum = 0, examples(0))]
    unknown_shift_operation_count: i64,
}

fn day_tenders() -> Schema {
    array_result(
        "TenderTotal",
        "The totals per tender for the business date, by tender name: the payments of the sales of its shifts, the refunds that name one of those shifts, and the refunds made in the business day that name no shift.",
        json!([tender_total_example()]),
    )
}

fn day_cash() -> Schema {
    object_result(
        "DayCloseCashSummary",
        "The cash of the shifts of the business date, added up. With no shift every figure is 0.",
        cash_example(),
    )
}

fn day_shifts() -> Schema {
    array_result(
        "Shift",
        "The shifts opened on the business date, oldest first.",
        json!([shift_example()]),
    )
}

fn day_devices() -> Schema {
    array_result(
        "DayCloseDevice",
        "The devices of the outlet that may hold sales of the day, by name.",
        json!([device_example()]),
    )
}

fn report_example() -> Value {
    json!({
        "outletId": OUTLET_EXAMPLE,
        "businessDate": "2026-12-20",
        "timeZone": "Asia/Makassar",
        "businessDayStartsAt": "2026-12-19T21:00:00.000Z",
        "businessDayEndsAt": "2026-12-20T21:00:00.000Z",
        "generatedAt": "2026-12-21T02:00:00.000Z",
        "isComplete": true,
        "tenderTotals": [tender_total_example()],
        "cash": cash_example(),
        "shifts": [shift_example()],
        "devices": [device_example()],
        "nonCashPaymentCount": 18,
        "quarantinedOperationCount": 0,
        "unknownShiftOperationCount": 0,
    })
}

/// One business date in the list of day closes.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct DayCloseSummary {
    /// The business date.
    #[schema(format = Date, examples("2026-12-20"))]
    business_date: String,
    /// As in `DayCloseReport`: true when no shift of the date is open and no device has `mayHavePendingSales`.
    #[schema(examples(true))]
    is_complete: bool,
    /// How many shifts opened on the date are still open.
    #[schema(minimum = 0, examples(0))]
    open_shift_count: i64,
    /// How many listed devices have `mayHavePendingSales`.
    #[schema(minimum = 0, examples(0))]
    pending_device_count: i64,
    #[schema(schema_with = pending_names)]
    pending_device_names: Vec<String>,
    /// The cash difference of the day, `countedCash` minus `expectedCash`, in rupiah, as in `DayCloseCashSummary`. Null while a shift of the day is open, and when one was closed without a count.
    #[schema(required = true, format = Int64, examples(-5000))]
    cash_difference: Option<i64>,
    #[schema(schema_with = summary_tenders)]
    tender_totals: Vec<TenderTotal>,
}

fn pending_names() -> Schema {
    ArrayBuilder::new()
        .items(
            ObjectBuilder::new()
                .schema_type(SchemaType::new(Type::String))
                .min_length(Some(1))
                .description(Some("The name of one device."))
                .examples([json!("Till B")]),
        )
        .description(Some(
            "The names now of the devices that `pendingDeviceCount` counts, in the order of `DayCloseReport.devices`.",
        ))
        .examples([json!(["Till B"])])
        .into()
}

fn summary_tenders() -> Schema {
    array_result(
        "TenderTotal",
        "The totals per tender, on the same basis as `DayCloseReport.tenderTotals`.",
        json!([tender_total_example()]),
    )
}

fn summary_example() -> Value {
    json!({
        "businessDate": "2026-12-20",
        "isComplete": true,
        "openShiftCount": 0,
        "pendingDeviceCount": 0,
        "pendingDeviceNames": [],
        "cashDifference": -5000,
        "tenderTotals": [tender_total_example()],
    })
}

success_body!(
    pub(in crate::api) DayCloseReportBody,
    "Body of a successful response that returns the day close of one outlet and one business date.",
    DayCloseReport,
    object_result(DayCloseReport::name(), "The day close.", report_example())
);

success_body!(
    pub(in crate::api) DayCloseSummaryListBody,
    "Body of a successful response that returns a page of day close summaries.",
    Vec<DayCloseSummary>,
    array_result(
        DayCloseSummary::name(),
        "The business dates of the page.",
        json!([summary_example()])
    )
);

/// Query of `listDayCloseReports`.
#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(rename_all = "camelCase")]
pub(super) struct DayCloseListQuery {
    /// The first business date of the range, included, written `YYYY-MM-DD`.
    #[param(format = Date, example = "2026-12-01")]
    business_date_from: String,
    /// The last business date of the range, included, written `YYYY-MM-DD`. Not after the current business date of the outlet, and at most 92 days after `businessDateFrom`.
    #[param(format = Date, example = "2026-12-31")]
    business_date_to: String,
    /// The page, counted from 1. Default 1.
    #[param(minimum = 1, example = 1)]
    page: Option<u64>,
    /// How many business dates a page holds, 1 to 200. Default 31.
    #[param(minimum = 1, maximum = 200, example = 31)]
    page_size: Option<u64>,
    /// `businessDate`, or `-businessDate` for the newest first. Default `-businessDate`.
    #[param(example = "-businessDate")]
    sort: Option<String>,
}

response_examples!(
    DayCloseRefused,
    "The signed-in user or the staff member of a cashier device lacks `day-close-reports.view` (`E-110011`), or `outletId` is not an outlet the user works in, an unknown one included, or not the one of the device (`E-180002`).",
    [
        (
            "permission",
            "The user or the staff member lacks the permission.",
            ApiError::PermissionDenied
        ),
        (
            "outOfScope",
            "The outlet is outside the caller's outlets.",
            ApiError::OutletOutOfScope
        ),
    ],
    staff_on_till
);

/// A transaction of a report. It reads one snapshot, so the totals, the shifts and the counts of a
/// response add up whatever a till pushes meanwhile. The statement limit is 10 seconds, where the
/// pool's 5 seconds serve the other routes, and it ends with the transaction.
pub(in crate::api) async fn report_tx(
    database: &Database,
    tenant_id: Uuid,
) -> Result<TenantTx, ApiError> {
    let tx = TenantTx::begin_snapshot(database, tenant_id)
        .await
        .map_err(database_error)?;
    tx.execute_unprepared("set local statement_timeout = '10s'")
        .await
        .map_err(database_error)?;
    Ok(tx)
}

/// Refuses an outlet the user does not work in, an unknown or foreign one included, as `listShifts`
/// does, so the answer never says whether an outlet exists.
pub(super) fn in_scope(person: &Person, outlet_id: Uuid) -> Result<(), ApiError> {
    if person.outlet_ids.contains(&outlet_id) {
        Ok(())
    } else {
        Err(ApiError::OutletOutOfScope)
    }
}

/// A date that `check_date` found to exist, and that may not be after the current business date of
/// the outlet.
async fn read_day(tx: &TenantTx, outlet_id: Uuid, text: &str) -> Result<TimeDate, Response> {
    let row = tx
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "select $1::date as day",
            [text.into()],
        ))
        .await
        .map_err(database_error)?
        .ok_or(ApiError::Internal)?;
    let day: TimeDate = row.try_get("", "day").map_err(database_error)?;
    not_after_today(tx, outlet_id, day, "businessDate").await?;
    Ok(day)
}

/// The two dates of a range, which `check_date` found to exist, and the second of which may not be
/// after the current business date of the outlet.
async fn read_days(
    tx: &TenantTx,
    outlet_id: Uuid,
    first: &str,
    last: &str,
) -> Result<(TimeDate, TimeDate), Response> {
    let row = tx
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "select $1::date as first, $2::date as last",
            [first.into(), last.into()],
        ))
        .await
        .map_err(database_error)?
        .ok_or(ApiError::Internal)?;
    let first: TimeDate = row.try_get("", "first").map_err(database_error)?;
    let last: TimeDate = row.try_get("", "last").map_err(database_error)?;
    not_after_today(tx, outlet_id, last, "businessDateTo").await?;
    Ok((first, last))
}

async fn not_after_today(
    tx: &TenantTx,
    outlet_id: Uuid,
    day: TimeDate,
    field: &'static str,
) -> Result<(), Response> {
    if day > business_day::today(tx, outlet_id).await? {
        return Err(invalid_query(
            field,
            format!("`{field}` is after the current business date of the outlet."),
        ));
    }
    Ok(())
}

/// `-businessDate` is the default, and `businessDate` puts the oldest first.
fn newest_first(sort: Option<&str>) -> Result<bool, Response> {
    match sort {
        None | Some("-businessDate") => Ok(true),
        Some("businessDate") => Ok(false),
        Some(_) => Err(invalid_query(
            "sort",
            "`sort` is `businessDate`, with `-` in front for the newest first.".to_owned(),
        )),
    }
}

/// Every day from `first` to `last`, at most `MAX_RANGE_DAYS`. `check_order` has refused a `first`
/// after the `last` before this runs.
fn days_of(first: TimeDate, last: TimeDate, newest_first: bool) -> Result<Vec<TimeDate>, Response> {
    if (last - first).whole_days() + 1 > MAX_RANGE_DAYS {
        return Err(invalid_query(
            "businessDateTo",
            format!(
                "`businessDateTo` is more than {} days after `businessDateFrom`: a range is at most {MAX_RANGE_DAYS} days.",
                MAX_RANGE_DAYS - 1
            ),
        ));
    }
    let mut days: Vec<TimeDate> = std::iter::successors(Some(first), |day| {
        day.next_day().filter(|next| *next <= last)
    })
    .collect();
    if newest_first {
        days.reverse();
    }
    Ok(days)
}

#[utoipa::path(
    get,
    path = "/outlets/{outletId}/day-close-reports/{businessDate}",
    operation_id = "getDayCloseReport",
    tag = crate::api::TILL_CLOSE_TAG,
    summary = "Get the day close of an outlet for a business date",
    description = "Returns the day close of one outlet and one business date: the totals per tender, the cash of the shifts added up, the shifts opened on the date, and the devices that may still hold sales of the day. It needs `day-close-reports.view`. An `outletId` that the user does not work in, an unknown one included, answers 403 `E-180002`. A cashier device calls it for its staff member, in its own outlet only. A `businessDate` that is not written `YYYY-MM-DD`, that no day has, or that is after the current business date of the outlet answers 400 `E-100008`. The server applies the cut-off and the time zone the outlet had on that date. Every figure is computed on each read from what the tills have pushed, and there is no day lock, so the report changes when a device that was offline syncs or when a refund is made. `isComplete` false means the totals are not final. `tenderTotals`, `cash` and `shifts` cover the shifts whose `businessDate` is the day: a sale counts in the day of its shift, whatever its own date, and a refund that names a shift counts in the day of that shift. A refund that names no shift, which is a non-cash refund made without one, counts in `tenderTotals` and in the non-cash payments of the day in which it was made, and in no shift. A sale that names a shift the server does not hold is in no total, and `unknownShiftOperationCount` counts it until the shift arrives. `listDayCloseTenderPayments` lists the non-cash payments. It works when the tenant is `read_only`. A statement that takes longer than 10 seconds answers 503 `E-100004`.",
    params(
        ("outletId" = String, Path, format = "uuid", description = "The outlet.", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca0"),
        ("businessDate" = String, Path, format = Date, description = "The business date, written `YYYY-MM-DD`.", example = "2026-12-20"),
        StaffPrincipal,
    ),
    security(("session" = []), ("bearer" = []), ("device" = [])),
    responses(
        (status = OK, description = "The day close.", body = DayCloseReportBody),
        (status = BAD_REQUEST, response = inline(InvalidQueryRequest)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(DayCloseRefused)),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(in crate::api) async fn get_day_close_report(
    principal: StaffPrincipal<AnyPrincipal>,
    State(database): State<Database>,
    Path((outlet_id, business_date)): Path<(String, String)>,
) -> Result<Json<DayCloseReportBody>, Response> {
    principal.require(Permission::DayCloseReportsView)?;
    let outlet_id = path_uuid(&outlet_id, "outletId")?;
    check_date(&business_date, "businessDate")?;
    let person = principal.person_for_read();
    in_scope(person, outlet_id)?;

    let tx = report_tx(&database, person.tenant_id).await?;
    let date = read_day(&tx, outlet_id, &business_date).await?;
    let facts = day::facts(&tx, outlet_id, date).await?;
    let report = day::report(&tx, facts).await?;
    tx.commit().await.map_err(database_error)?;
    Ok(Json(DayCloseReportBody::new(report, Meta::default())))
}

#[utoipa::path(
    get,
    path = "/outlets/{outletId}/day-close-reports",
    operation_id = "listDayCloseReports",
    tag = crate::api::TILL_CLOSE_TAG,
    summary = "List the day closes of an outlet over a range of business dates",
    description = "Returns one summary for each business date from `businessDateFrom` to `businessDateTo`, both required and both included, so the owner sees which days are incomplete without opening each one. It needs `day-close-reports.view`. An `outletId` that the user does not work in, an unknown one included, answers 403 `E-180002`. A cashier device calls it for its staff member, in its own outlet only. A date that is not written `YYYY-MM-DD` or that no day has, `businessDateFrom` after `businessDateTo`, a range of more than 93 days, a `businessDateTo` after the current business date of the outlet, and a `sort` that is not listed answer 400 `E-100008`. Each summary is worked out on the same basis as `getDayCloseReport`, so a past day changes when a device syncs or a refund is made. The days are cut into pages by `page` and `pageSize`, and `meta.total` is the number of days in the range. It works when the tenant is `read_only`. A statement that takes longer than 10 seconds answers 503 `E-100004`.",
    params(
        ("outletId" = String, Path, format = "uuid", description = "The outlet.", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca0"),
        DayCloseListQuery,
        StaffPrincipal,
    ),
    security(("session" = []), ("bearer" = []), ("device" = [])),
    responses(
        (status = OK, description = "A page of day close summaries.", body = DayCloseSummaryListBody),
        (status = BAD_REQUEST, response = inline(InvalidQueryRequest)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(DayCloseRefused)),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(in crate::api) async fn list_day_close_reports(
    principal: StaffPrincipal<AnyPrincipal>,
    State(database): State<Database>,
    Path(outlet_id): Path<String>,
    query: Result<ApiQuery<DayCloseListQuery>, Response>,
) -> Result<Json<DayCloseSummaryListBody>, Response> {
    principal.require(Permission::DayCloseReportsView)?;
    let outlet_id = path_uuid(&outlet_id, "outletId")?;
    let ApiQuery(query) = query?;
    let paging = Paging::new(
        query.page,
        Some(query.page_size.unwrap_or(DEFAULT_DAY_PAGE_SIZE)),
    )?;
    let newest_first = newest_first(query.sort.as_deref())?;
    check_date(&query.business_date_from, "businessDateFrom")?;
    check_date(&query.business_date_to, "businessDateTo")?;
    check_order(&query.business_date_from, &query.business_date_to)?;
    let person = principal.person_for_read();
    in_scope(person, outlet_id)?;

    let tx = report_tx(&database, person.tenant_id).await?;
    let (first, last) = read_days(
        &tx,
        outlet_id,
        &query.business_date_from,
        &query.business_date_to,
    )
    .await?;
    let days = days_of(first, last, newest_first)?;
    let (page, total) = paging.slice(&days);
    let mut summaries = Vec::with_capacity(page.len());
    for date in page {
        summaries.push(day::summary(&tx, outlet_id, *date).await?);
    }
    tx.commit().await.map_err(database_error)?;
    Ok(Json(DayCloseSummaryListBody::new(
        summaries,
        paging.meta(total),
    )))
}
