// `listDayCloseTenderPayments`: the non-cash payments and refunds of one business day, for checking
// against a bank statement or an EDC slip. Nothing records a row as matched in release 1.

use axum::{
    Json,
    extract::{Path, State},
    response::Response,
};
use sea_orm::{
    ConnectionTrait, DbBackend, FromQueryResult, Statement, Value,
    prelude::{TimeDateTimeWithTimeZone, Uuid},
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use utoipa::{IntoParams, ToSchema};

use super::{DayCloseRefused, ONE_DAY, date_shape, in_scope, read_days, report_tx};
use crate::{
    api::{
        business_day::BusinessDay,
        envelope::{array_result, success_body},
        error::{
            ApiError, DatabaseUnavailable, Internal, InvalidQueryRequest, NotSignedIn,
            database_error, invalid_query,
        },
        fields::{path_uuid, stored_name, uuid_param},
        paging::Paging,
        principal::Principal,
        query::ApiQuery,
        shifts::totals::{DAY_REFUNDS, DAY_SALES, day_values},
        subscription::utc_text,
    },
    db::{Database, TenantTx},
    permission::Permission,
};

/// Whether a row of the list is a payment taken or a refund paid back.
///
/// - `sale_payment`: a non-cash payment of a sale.
/// - `refund`: a non-cash refund paid back to the customer.
#[derive(Clone, Copy, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[schema(examples("sale_payment"))]
pub(in crate::api) enum DayCloseTenderPaymentKind {
    SalePayment,
    Refund,
}

/// One non-cash payment or refund, for checking against a bank statement or an EDC slip.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(in crate::api) struct DayCloseTenderPayment {
    #[schema(inline)]
    kind: DayCloseTenderPaymentKind,
    /// The payment of the sale, or the refund when `kind` is `refund`.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b9b01")
    )]
    payment_id: String,
    /// The sale.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b9a01")
    )]
    sale_id: String,
    /// The receipt number of the sale, as the till sent it.
    #[schema(max_length = 64, examples("A01-000412"))]
    receipt_number: String,
    /// The shift of the sale payment, or the shift the refund names. Null for a refund made without a shift.
    #[schema(
        required = true,
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8e10")
    )]
    shift_id: Option<String>,
    /// The device that took the payment, or made the refund on a till. Null for a refund made in the back office.
    #[schema(
        required = true,
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d10")
    )]
    device_id: Option<String>,
    /// The tender.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8f31")
    )]
    tender_id: String,
    /// The name of the tender as the till sent it with the payment. For a refund, the name the tender has now.
    #[schema(max_length = 1000, examples("QRIS"))]
    tender_name: String,
    /// The amount paid in, in rupiah. For a row of kind `refund` it is the amount paid out. A till can send an amount below 1, so it has no minimum.
    #[schema(format = Int64, examples(44_000))]
    amount: i64,
    /// The reference number the cashier typed, as the till sent it. Null when there is none.
    #[schema(required = true, max_length = 1000, examples("QR-20261220-0042"))]
    reference_number: Option<String>,
    /// When it was paid: the till clock for a payment, and the server clock for a refund.
    #[schema(format = DateTime, examples("2026-12-20T10:15:00.000Z"))]
    paid_at: String,
}

fn payment_example() -> serde_json::Value {
    json!({
        "kind": "sale_payment",
        "paymentId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b9b01",
        "saleId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b9a01",
        "receiptNumber": "A01-000412",
        "shiftId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8e10",
        "deviceId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d10",
        "tenderId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8f31",
        "tenderName": "QRIS",
        "amount": 44_000,
        "referenceNumber": "QR-20261220-0042",
        "paidAt": "2026-12-20T10:15:00.000Z",
    })
}

success_body!(
    pub(in crate::api) DayCloseTenderPaymentListBody,
    "Body of a successful response that returns a page of non-cash payments of a business day.",
    Vec<DayCloseTenderPayment>,
    array_result(
        DayCloseTenderPayment::name(),
        "The non-cash payments and refunds of the page.",
        json!([payment_example()])
    )
);

/// Query of `listDayCloseTenderPayments`.
#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(rename_all = "camelCase")]
pub(in crate::api) struct DayCloseTenderPaymentQuery {
    /// Only the rows of this tender.
    #[param(format = "uuid", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8f31")]
    tender_id: Option<String>,
    /// Only the rows with this reference number, matched whole. Use it to find a line of a bank statement.
    #[param(example = "QR-20261220-0042")]
    reference_number: Option<String>,
    /// `false` finds the rows with no reference number, and `true` the rows that have one.
    #[param(example = false)]
    has_reference: Option<bool>,
    /// Only the rows of this device.
    #[param(format = "uuid", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d10")]
    device_id: Option<String>,
    /// Only the rows of this shift.
    #[param(format = "uuid", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8e10")]
    shift_id: Option<String>,
    /// The page, counted from 1. Default 1.
    #[param(minimum = 1, example = 1)]
    page: Option<u64>,
    /// How many rows a page holds, 1 to 200. Default 50.
    #[param(minimum = 1, maximum = 200, example = 50)]
    page_size: Option<u64>,
    /// `paidAt`, `amount` or `referenceNumber`, with `-` in front for descending order. Default `paidAt`. Rows with no reference number come last in either direction.
    #[param(example = "paidAt")]
    sort: Option<String>,
}

#[derive(FromQueryResult)]
struct PaymentRow {
    kind: String,
    payment_id: Uuid,
    sale_id: Uuid,
    receipt_number: String,
    shift_id: Option<Uuid>,
    device_id: Option<Uuid>,
    tender_id: Uuid,
    tender_name: String,
    amount: i64,
    reference_number: Option<String>,
    paid_at: TimeDateTimeWithTimeZone,
}

// The payments of the sales of the shifts of the day, then the refunds that the totals of the day
// count, with the parameters of `day_values`. Cash is never listed, and a refund of 0 has nothing to
// match.
fn rows_sql() -> String {
    format!(
        "select 'sale_payment'::text as kind, t.id as payment_id, s.id as sale_id,
                s.receipt_number, s.shift_id as shift_id, s.device_id as device_id, t.tender_id,
                t.name as tender_name, t.amount, t.reference_number, s.sold_at as paid_at
         from sale s
         join sale_tender t on t.tenant_id = s.tenant_id and t.sale_id = s.id
         where s.tenant_id = $1 and t.kind <> 'cash' and {DAY_SALES}
         union all
         select 'refund'::text, r.id, r.sale_id, s.receipt_number, r.shift_id, r.device_id,
                r.tender_id, d.name::text, r.total_amount, r.reference_number, r.created_at
         from refund r
         join sale s on s.tenant_id = r.tenant_id and s.id = r.sale_id
         join tender d on d.tenant_id = r.tenant_id and d.id = r.tender_id
         where r.tenant_id = $1 and r.kind <> 'cash' and r.total_amount > 0 and {DAY_REFUNDS}"
    )
}

/// How many rows the list holds for the day, with no filter.
pub(super) async fn count(tx: &TenantTx, day: &BusinessDay) -> Result<i64, ApiError> {
    tx.query_one_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        format!("select count(*) as n from ({}) p", rows_sql()),
        day_values(tx, day),
    ))
    .await
    .map_err(database_error)?
    .ok_or(ApiError::Internal)?
    .try_get("", "n")
    .map_err(database_error)
}

// PostgreSQL cannot hold a NUL in a text, so one in a filter would fail in the database.
fn reference_filter(raw: Option<&str>) -> Result<Option<&str>, Response> {
    match raw {
        Some(text) if text.contains('\0') => Err(invalid_query(
            "`referenceNumber` has no NUL character.".to_owned(),
        )),
        other => Ok(other),
    }
}

// The order of the list: the sort field, then the payment in the same direction, so rows that tie
// never skip or repeat across pages.
fn order_of(sort: Option<&str>) -> Result<String, Response> {
    let sort = sort.unwrap_or("paidAt");
    let (direction, name) = sort
        .strip_prefix('-')
        .map_or(("asc", sort), |name| ("desc", name));
    let (column, nulls) = match name {
        "paidAt" => ("p.paid_at", ""),
        "amount" => ("p.amount", ""),
        "referenceNumber" => ("p.reference_number", " nulls last"),
        _ => {
            return Err(invalid_query(
                "`sort` is `paidAt`, `amount` or `referenceNumber`, with `-` in front for descending order."
                    .to_owned(),
            ));
        }
    };
    Ok(format!(
        "{column} {direction}{nulls}, p.payment_id {direction}"
    ))
}

#[utoipa::path(
    get,
    path = "/outlets/{outletId}/day-close-reports/{businessDate}/non-cash-payments",
    operation_id = "listDayCloseTenderPayments",
    tag = crate::api::TILL_CLOSE_TAG,
    summary = "List the non-cash payments of a business day",
    description = "Returns one page of the non-cash payments and refunds of one outlet and one business date, so the owner can check them against a bank statement or an EDC slip. It needs `day-close-reports.view` and the session cookie of the back office, and a bearer token answers 401. An `outletId` that the user does not work in, an unknown one included, answers 403 `E-180002`. A date that is not written `YYYY-MM-DD`, that no day has, or that is after the current business date of the outlet, a filter id that is not a UUID, and a `sort` that is not listed answer 400 `E-100008`. Cash is never listed. A refund is a row of kind `refund` with the amount paid out, and a refund of 0 is not listed. The rows are those behind `tenderTotals` of `getDayCloseReport`: the payments of the sales of the shifts whose business date is the day, the refunds that name one of those shifts, and the refunds made in the business day that name no shift. The filters combine with and. The order is `sort`, then the payment id in the same direction. `meta.total` counts the rows after the filters. There is no way to mark a row as matched. It works when the tenant is `read_only`. A request that takes longer than 10 seconds answers 503 `E-100004`.",
    params(
        ("outletId" = String, Path, format = "uuid", description = "The outlet.", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca0"),
        ("businessDate" = String, Path, format = Date, description = "The business date, written `YYYY-MM-DD`.", example = "2026-12-20"),
        DayCloseTenderPaymentQuery,
    ),
    security(("session" = [])),
    responses(
        (status = OK, description = "A page of non-cash payments and refunds.", body = DayCloseTenderPaymentListBody),
        (status = BAD_REQUEST, response = inline(InvalidQueryRequest)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(DayCloseRefused)),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(in crate::api) async fn list_day_close_tender_payments(
    principal: Principal,
    State(database): State<Database>,
    Path((outlet_id, business_date)): Path<(String, String)>,
    query: Result<ApiQuery<DayCloseTenderPaymentQuery>, Response>,
) -> Result<Json<DayCloseTenderPaymentListBody>, Response> {
    principal.require(Permission::DayCloseReportsView)?;
    let outlet_id = path_uuid(&outlet_id, "outletId")?;
    let ApiQuery(query) = query?;
    let paging = Paging::new(query.page, query.page_size)?;
    let order_by = order_of(query.sort.as_deref())?;
    let tender_id = uuid_param(query.tender_id.as_deref(), "tenderId")?;
    let device_id = uuid_param(query.device_id.as_deref(), "deviceId")?;
    let shift_id = uuid_param(query.shift_id.as_deref(), "shiftId")?;
    let reference_number = reference_filter(query.reference_number.as_deref())?;
    date_shape(&business_date, "businessDate")?;
    let session = &principal.session;
    in_scope(session, outlet_id)?;

    let tx = report_tx(&database, session.tenant_id).await?;
    let (date, _) = read_days(&tx, outlet_id, &business_date, &business_date, ONE_DAY).await?;
    let day = BusinessDay::of(&tx, outlet_id, date).await?;

    let mut values = day_values(&tx, &day);
    let mut sql = format!("select * from ({}) p where true", rows_sql());
    let mut filter = |condition: &str, value: Value| {
        values.push(value);
        sql.push_str(&format!(" and p.{condition} = ${}", values.len()));
    };
    if let Some(id) = tender_id {
        filter("tender_id", id.into());
    }
    if let Some(id) = device_id {
        filter("device_id", id.into());
    }
    if let Some(id) = shift_id {
        filter("shift_id", id.into());
    }
    if let Some(number) = reference_number {
        filter("reference_number", number.into());
    }
    match query.has_reference {
        Some(true) => sql.push_str(" and p.reference_number is not null"),
        Some(false) => sql.push_str(" and p.reference_number is null"),
        None => {}
    }
    let (rows, total) = paging
        .fetch_sql::<PaymentRow>(&tx, &sql, &order_by, values)
        .await?;
    tx.commit().await.map_err(database_error)?;

    let payments = rows
        .into_iter()
        .map(|row| {
            Ok(DayCloseTenderPayment {
                kind: stored_name("payment kind", &row.kind)?,
                payment_id: row.payment_id.to_string(),
                sale_id: row.sale_id.to_string(),
                receipt_number: row.receipt_number,
                shift_id: row.shift_id.map(|id| id.to_string()),
                device_id: row.device_id.map(|id| id.to_string()),
                tender_id: row.tender_id.to_string(),
                tender_name: row.tender_name,
                amount: row.amount,
                reference_number: row.reference_number,
                paid_at: utc_text(row.paid_at),
            })
        })
        .collect::<Result<_, ApiError>>()?;
    Ok(Json(DayCloseTenderPaymentListBody::new(
        payments,
        paging.meta(total),
    )))
}
