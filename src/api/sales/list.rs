// `listSales`: a cursor list of the sales of the outlets the caller can see.

use axum::{Json, extract::State, response::Response};
use sea_orm::{
    ColumnTrait, Condition, EntityTrait, ExprTrait, QueryFilter,
    prelude::Uuid,
    sea_query::{Expr, Query},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use utoipa::{IntoParams, ToSchema, openapi::Schema};

use super::{
    SaleCaller, SaleFlag, SaleNames, SaleStatus, flags_of, flags_schema, status_of, tenders_of,
};
use crate::{
    api::{
        business_dates::filter_range,
        cursor::{Cursor, CursorPaging, order_of},
        envelope::{array_result, success_body},
        error::{
            ApiError, DatabaseUnavailable, Internal, InvalidQueryOrCursorRequest, NotSignedIn,
            database_error, invalid_query, response_examples,
        },
        fields::{stored_name, text_param, uuid_param},
        query::ApiQuery,
        subscription::utc_text,
        tenders::TenderKind,
    },
    db::{
        Database, TenantTx,
        entity::{sale, sale_tender},
    },
};

/// What a till took for one payment of a sale.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(in crate::api) struct SaleTenderSummary {
    /// The configured tender, as the till held it.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8e01")
    )]
    tender_id: String,
    #[schema(inline)]
    kind: TenderKind,
    /// The name of the tender at the time of sale.
    #[schema(min_length = 1, examples("Cash"))]
    name: String,
    /// The amount applied to the bill, in rupiah. For cash it is net of the change given.
    #[schema(format = Int64, examples(44_000))]
    amount: i64,
}

fn tender_summary_example() -> Value {
    json!({
        "tenderId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8e01",
        "kind": "cash",
        "name": "Cash",
        "amount": 44_000,
    })
}

fn summary_tenders() -> Schema {
    array_result(
        "SaleTenderSummary",
        "How the sale was paid. More than one is a split payment.",
        json!([tender_summary_example()]),
    )
}

/// One row of the list of sales.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(in crate::api) struct SaleSummary {
    /// Sale id, made on the till.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b9a01")
    )]
    id: String,
    /// The shift the sale belongs to. The server may not know it, and then the sale is flagged `unknown_reference`.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8e10")
    )]
    shift_id: String,
    /// The staff member who rang the sale.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8c20")
    )]
    staff_id: String,
    /// The name of the staff member now, not when the sale was made. Null when the tenant has no profile with `staffId`, and then the sale is flagged `unknown_reference`.
    #[schema(required = true, min_length = 1, max_length = 100, examples("Siti"))]
    staff_name: Option<String>,
    /// The till clock when the sale was paid, in UTC, to the millisecond.
    #[schema(format = DateTime, examples("2026-12-20T10:15:00.000Z"))]
    sold_at: String,
    /// The short daily order number, such as `A-017`. It is for display and is not unique.
    #[schema(examples("A-017"))]
    order_number: String,
    /// The receipt number, made of the `deviceLetter` of the till and a counter of the till that a new enrolment does not restart.
    #[schema(examples("A-000412"))]
    receipt_number: String,
    /// The sum of the discounts of every line, in rupiah.
    #[schema(format = Int64, examples(4_000))]
    discount_amount: i64,
    /// The sum of the taxes, in rupiah.
    #[schema(format = Int64, examples(4_000))]
    tax_amount: i64,
    /// What the customer owed, in rupiah.
    #[schema(format = Int64, examples(44_000))]
    total_amount: i64,
    #[schema(schema_with = summary_tenders)]
    tenders: Vec<SaleTenderSummary>,
    /// The outlet the till was enrolled to when it made the sale. A till that is enrolled to another outlet later does not move its sales.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca0")
    )]
    outlet_id: String,
    /// The till that made the sale.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d10")
    )]
    device_id: String,
    /// The name of the till now, not when it made the sale.
    #[schema(min_length = 1, max_length = 100, examples("Till A"))]
    device_name: String,
    /// The business date of `soldAt` by the cut-off and the time zone the outlet had then. A later change of the cut-off never moves it.
    #[schema(format = Date, examples("2026-12-20"))]
    business_date: String,
    #[schema(inline)]
    status: SaleStatus,
    #[schema(schema_with = flags_schema)]
    flags: Vec<SaleFlag>,
}

fn summary_example() -> Value {
    json!({
        "id": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b9a01",
        "shiftId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8e10",
        "staffId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8c20",
        "staffName": "Siti",
        "soldAt": "2026-12-20T10:15:00.000Z",
        "orderNumber": "A-017",
        "receiptNumber": "A-000412",
        "discountAmount": 4_000,
        "taxAmount": 4_000,
        "totalAmount": 44_000,
        "tenders": [tender_summary_example()],
        "outletId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca0",
        "deviceId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d10",
        "deviceName": "Till A",
        "businessDate": "2026-12-20",
        "status": "paid",
        "flags": [],
    })
}

success_body!(
    pub(in crate::api) SaleListBody,
    "Body of a successful response that returns a page of sales.",
    Vec<SaleSummary>,
    array_result(
        SaleSummary::name(),
        "The sales of the page.",
        json!([summary_example()])
    )
);

/// Query of `listSales`.
#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(rename_all = "camelCase")]
pub(in crate::api) struct SaleListQuery {
    /// Where the page starts: the `meta.nextCursor` of the previous page, sent unchanged, with the same `sort`. Absent starts at the first sale.
    #[param(example = "1797674400000000~0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b9a01")]
    cursor: Option<String>,
    /// How many sales a page holds, 1 to 200. Default 50.
    #[param(minimum = 1, maximum = 200, example = 50)]
    limit: Option<u64>,
    /// `soldAt`, or `-soldAt` for the newest first. Default `-soldAt`.
    #[param(example = "-soldAt")]
    sort: Option<String>,
    /// Only the sales of this outlet.
    #[param(format = "uuid", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca0")]
    outlet_id: Option<String>,
    /// Only the sales whose business date is this day or later, written `YYYY-MM-DD`.
    #[param(format = Date, example = "2026-12-01")]
    business_date_from: Option<String>,
    /// Only the sales whose business date is this day or earlier, written `YYYY-MM-DD`.
    #[param(format = Date, example = "2026-12-31")]
    business_date_to: Option<String>,
    /// Only the sales of this shift.
    #[param(format = "uuid", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8e10")]
    shift_id: Option<String>,
    /// Only the sales rung by this staff member.
    #[param(format = "uuid", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8c20")]
    staff_id: Option<String>,
    /// Only the sales made on this till.
    #[param(format = "uuid", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d10")]
    device_id: Option<String>,
    /// Only the sales with a payment on this tender.
    #[param(format = "uuid", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8e01")]
    tender_id: Option<String>,
    /// Only the sales with a payment of this kind. With `tenderId`, one payment must match both.
    #[param(inline, example = "cash")]
    tender_kind: Option<TenderKind>,
    /// Only the sales with this order number, matched whole and ignoring letter case. Needs `outletId`, or `businessDateFrom` and `businessDateTo`.
    #[param(example = "A-017")]
    order_number: Option<String>,
    /// Only the sales with this receipt number, matched whole. Needs `outletId`, or `businessDateFrom` and `businessDateTo`.
    #[param(example = "A-000412")]
    receipt_number: Option<String>,
    /// Only the sales in this refund state.
    #[param(inline, example = "paid")]
    status: Option<SaleStatus>,
}

response_examples!(
    ListSalesRefused,
    "The user lacks `sales.view` (`E-110011`), `outletId` is not an outlet the caller works in (`E-180002`), or the caller is a revoked cashier device (`E-170005`).",
    [
        (
            "permission",
            "The user lacks the permission.",
            ApiError::PermissionDenied
        ),
        (
            "outOfScope",
            "The outlet is outside the caller's outlets.",
            ApiError::OutletOutOfScope
        ),
        (
            "deviceRevoked",
            "The cashier device is revoked.",
            ApiError::DeviceRevoked
        ),
    ]
);

// A sale with a payment that matches the filter, whatever else it was paid with. Both conditions
// are on the same payment, and no join is made, so a sale paid in two parts is listed once.
fn paid_with(tender_id: Option<Uuid>, kind: Option<TenderKind>) -> Condition {
    let column = |column| Expr::col((sale_tender::Entity, column));
    let mut payment = Query::select();
    payment
        .expr(Expr::val(1))
        .from(sale_tender::Entity)
        .and_where(
            column(sale_tender::Column::TenantId).equals((sale::Entity, sale::Column::TenantId)),
        )
        .and_where(column(sale_tender::Column::SaleId).equals((sale::Entity, sale::Column::Id)));
    if let Some(tender_id) = tender_id {
        payment.and_where(column(sale_tender::Column::TenderId).eq(tender_id));
    }
    if let Some(kind) = kind {
        payment.and_where(column(sale_tender::Column::Kind).eq(kind.name()));
    }
    Condition::all().add(Expr::exists(payment))
}

// Whole and ignoring case. The key column is compared first, because an index on it is the only
// one that the row-level security policy lets the planner use, and the whole number after it.
fn order_number_is(number: &str) -> Expr {
    Expr::cust_with_values(
        "\"sale\".\"order_number_key\" = lower(left($1, 64)) \
         and lower(\"sale\".\"order_number\") = lower($2)",
        [number, number],
    )
}

fn summary_of(
    row: &sale::Model,
    tenders: Vec<sale_tender::Model>,
    names: &SaleNames,
) -> Result<SaleSummary, ApiError> {
    let tenders = tenders
        .into_iter()
        .map(|tender| {
            Ok(SaleTenderSummary {
                tender_id: tender.tender_id.to_string(),
                kind: stored_name("tender kind", &tender.kind)?,
                name: tender.name,
                amount: tender.amount,
            })
        })
        .collect::<Result<_, ApiError>>()?;
    Ok(SaleSummary {
        id: row.id.to_string(),
        shift_id: row.shift_id.to_string(),
        staff_id: row.staff_id.to_string(),
        staff_name: names.staff.get(&row.staff_id).cloned(),
        sold_at: utc_text(row.sold_at),
        order_number: row.order_number.clone(),
        receipt_number: row.receipt_number.clone(),
        discount_amount: row.discount_amount,
        tax_amount: row.tax_amount,
        total_amount: row.total_amount,
        tenders,
        outlet_id: row.outlet_id.to_string(),
        device_id: row.device_id.to_string(),
        device_name: names.device(row)?,
        business_date: row.business_date.to_string(),
        status: status_of(row)?,
        flags: flags_of(row)?,
    })
}

#[utoipa::path(
    get,
    path = "/sales",
    operation_id = "listSales",
    tag = crate::api::SALES_TAG,
    summary = "List the sales of the outlets the caller can see",
    description = "Returns one page of sales, newest first unless `sort` says otherwise, as the tills have pushed them. A sale is listed once its push is acknowledged, flagged or not, so a sale on a till that has not synced is missing. A user needs `sales.view` and sees the sales of the outlets the user works in. A cashier device needs no permission and sees the sales of its own outlet. The server does not know who is signed in on the till, so the till shows sales only to a staff member whose role has `sales.refund` or `sales.view`. An `outletId` that the caller does not work in, an unknown one included, answers 403 `E-180002`. The filters combine with and. The date filters bound `businessDate` and include both days. A sale matches `tenderId` and `tenderKind` when one of its payments matches both, and it is listed once however it was paid. `orderNumber` matches the whole number ignoring letter case, and it is not unique. `receiptNumber` matches the whole number, and several sales can have it, because it is unique per till only. Each of them needs `outletId`, or `businessDateFrom` and `businessDateTo` together, and the outlet of a device counts as `outletId`. Otherwise the call answers 400 `E-100008`, naming the parameter. `businessDateFrom` after `businessDateTo`, a date that is not written `YYYY-MM-DD` or does not exist, and a `sort`, `status` or `tenderKind` that is not listed answer 400 `E-100008` too. The order is `sort`, then `id` in the same direction, so sales with the same time never skip or repeat across pages. Send a `cursor` only with the `sort` it came from. A malformed `cursor` answers 400 `E-100011`. The page holds no total: `meta.hasMore` says whether sales follow, and `meta.nextCursor` is the `cursor` of the next page. A device that is revoked answers 403 `E-170005`, and one that is locked is served. It works when the tenant is `read_only`.",
    params(SaleListQuery),
    security(("session" = []), ("bearer" = []), ("device" = [])),
    responses(
        (status = OK, description = "A page of sales.", body = SaleListBody),
        (status = BAD_REQUEST, response = inline(InvalidQueryOrCursorRequest)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(ListSalesRefused)),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(in crate::api) async fn list_sales(
    caller: SaleCaller,
    State(database): State<Database>,
    query: Result<ApiQuery<SaleListQuery>, Response>,
) -> Result<Json<SaleListBody>, Response> {
    caller.require_view()?;
    let ApiQuery(query) = query?;
    let paging = CursorPaging::new(query.cursor.as_deref(), query.limit)?;
    let order = order_of(query.sort.as_deref(), "soldAt")?;
    let outlet_id = uuid_param(query.outlet_id.as_deref(), "outletId")?;
    let shift_id = uuid_param(query.shift_id.as_deref(), "shiftId")?;
    let staff_id = uuid_param(query.staff_id.as_deref(), "staffId")?;
    let device_id = uuid_param(query.device_id.as_deref(), "deviceId")?;
    let tender_id = uuid_param(query.tender_id.as_deref(), "tenderId")?;
    let order_number = text_param(query.order_number.as_deref(), "orderNumber")?;
    let receipt_number = text_param(query.receipt_number.as_deref(), "receiptNumber")?;
    if outlet_id.is_some_and(|id| !caller.works_in(id)) {
        return Err(ApiError::OutletOutOfScope.into());
    }
    // Without the outlet or a date range the number would be looked for in every sale of the tenant.
    let narrowed = outlet_id.is_some()
        || matches!(caller, SaleCaller::Device(_))
        || (query.business_date_from.is_some() && query.business_date_to.is_some());
    for (name, value) in [
        ("orderNumber", order_number),
        ("receiptNumber", receipt_number),
    ] {
        if value.is_some() && !narrowed {
            return Err(invalid_query(
                name,
                format!(
                    "`{name}` needs `outletId`, or `businessDateFrom` and `businessDateTo` together."
                ),
            ));
        }
    }

    let mut select = sale::Entity::find().filter(caller.in_scope());
    for (column, value) in [
        (sale::Column::OutletId, outlet_id),
        (sale::Column::ShiftId, shift_id),
        (sale::Column::StaffId, staff_id),
        (sale::Column::DeviceId, device_id),
    ] {
        if let Some(value) = value {
            select = select.filter(column.eq(value));
        }
    }
    if let Some(status) = query.status {
        select = select.filter(sale::Column::Status.eq(status.name()));
    }
    if let Some(number) = order_number {
        select = select.filter(order_number_is(number));
    }
    if let Some(number) = receipt_number {
        select = select.filter(sale::Column::ReceiptNumber.eq(number));
    }
    if tender_id.is_some() || query.tender_kind.is_some() {
        select = select.filter(paid_with(tender_id, query.tender_kind));
    }
    let select = filter_range(
        select,
        sale::Column::BusinessDate,
        sale::Column::SoldAt,
        query.business_date_from.as_deref(),
        query.business_date_to.as_deref(),
    )?;
    let select = paging.page(select, order, sale::Column::SoldAt, sale::Column::Id);

    let tx = TenantTx::begin(&database, caller.tenant_id())
        .await
        .map_err(database_error)?;
    let mut rows = select.all(&tx).await.map_err(database_error)?;
    let meta = paging.finish(&mut rows, |row| Cursor::new(row.sold_at, row.id));
    let mut tenders = tenders_of(&tx, rows.iter().map(|row| row.id).collect()).await?;
    let names = SaleNames::of(&tx, &rows).await?;
    tx.commit().await.map_err(database_error)?;
    let sales = rows
        .iter()
        .map(|row| summary_of(row, tenders.remove(&row.id).unwrap_or_default(), &names))
        .collect::<Result<_, _>>()?;
    Ok(Json(SaleListBody::new(sales, meta)))
}
