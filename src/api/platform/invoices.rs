// The invoices of every shop, and marking one paid (`docs/contract/platform.md`). The functions that
// this calls are in migrations/20261224700007_read_and_pay_platform_invoices.sql.

use axum::{Json, extract::Path, response::Response};
use sea_orm::{
    ConnectionTrait, DbBackend, FromQueryResult, Statement,
    prelude::{TimeDate, TimeDateTimeWithTimeZone, Uuid},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use utoipa::{IntoParams, ToSchema, openapi::Schema};

use super::{ConsoleMissing, ReadRefused, principal::PlatformPrincipal};
use crate::{
    api::{
        billing::{self, InvoiceStatus},
        business_dates::body_date,
        envelope::{Meta, array_result, object_result, success_body},
        error::{
            ApiError, DatabaseUnavailable, Internal, InvalidQueryRequest, NotSignedIn,
            PayloadTooLarge, database_error, invalid_query, response_examples,
        },
        fields::{optional_text, path_uuid, stored_name, text_param, uuid_param},
        items::contains_pattern,
        json::ApiJson,
        paging::Paging,
        query::ApiQuery,
        subscription::{self, SubscriptionStatus, utc_text},
    },
    billing::BillingInterval,
    db::{
        entity::subscription::Model as SubscriptionRow,
        operator::{MarkPaidError, REFERENCE_LEN, check_outcome},
    },
    platform::{Console, audit::Actor, permission::PlatformPermission},
};

// The invoices that the four filters match, each with its total. PostgreSQL leaves the total out when
// it counts them, and works it out after the sort, for the rows up to the end of the page.
const INVOICES: &str = "select *, operator_invoice_total(subscription_tenant_id, id) as total
     from operator_invoices($1, $2, $3, $4)";

/// The shop an invoice belongs to.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct PlatformInvoiceTenant {
    /// Tenant id.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8c9e")
    )]
    id: String,
    /// The name of the shop now. `buyerName` of the invoice is the one it had when the invoice was issued.
    #[schema(min_length = 1, max_length = 100, examples("Warung Bu Siti"))]
    name: String,
    #[schema(schema_with = subscription_status)]
    subscription_status: SubscriptionStatus,
}

fn subscription_status() -> Schema {
    object_result(
        SubscriptionStatus::name(),
        "The subscription state of the shop now, as `getSubscriptionStatus` returns it to the shop.",
        subscription::example(),
    )
}

fn tenant_example() -> Value {
    json!({
        "id": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8c9e",
        "name": "Warung Bu Siti",
        "subscriptionStatus": subscription::example(),
    })
}

/// An invoice of a shop, as Lumio staff see it.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct PlatformInvoice {
    /// Invoice id.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b9d01")
    )]
    id: String,
    /// The number of the invoice, which the shop writes in the transfer note.
    #[schema(min_length = 1, max_length = 32, examples("INV-100001"))]
    number: String,
    #[schema(inline)]
    status: InvoiceStatus,
    #[schema(schema_with = tenant)]
    tenant: PlatformInvoiceTenant,
    /// The name of the shop when the invoice was issued.
    #[schema(min_length = 1, max_length = 100, examples("Warung Bu Siti"))]
    buyer_name: String,
    #[schema(schema_with = billing::interval)]
    billing_interval: BillingInterval,
    /// First instant the invoice covers.
    #[schema(format = DateTime, examples("2027-01-18T09:00:00.000Z"))]
    period_start: String,
    /// End of the period the invoice covers.
    #[schema(format = DateTime, examples("2027-02-18T09:00:00.000Z"))]
    period_end: String,
    /// When the invoice was issued.
    #[schema(format = DateTime, examples("2027-01-04T09:00:00.000Z"))]
    issued_at: String,
    /// When payment is due: the end of the period before.
    #[schema(format = DateTime, examples("2027-01-18T09:00:00.000Z"))]
    due_at: String,
    /// Midnight in WIB of the date the transfer was received. Null unless the invoice is paid.
    #[schema(required = true, format = DateTime, examples("2027-01-09T17:00:00.000Z"))]
    paid_at: Option<String>,
    /// The bank reference that Lumio staff entered when they marked the invoice paid. Null while the invoice is open, and when they entered none.
    #[schema(required = true, min_length = 1, max_length = 64, examples("TRF-0001"))]
    payment_reference: Option<String>,
    /// What the shop transfers for the invoice: the sum of its lines, in rupiah.
    #[schema(minimum = 0, format = Int64, examples(398_000))]
    total: i64,
}

fn tenant() -> Schema {
    object_result(
        PlatformInvoiceTenant::name(),
        "The shop that has to pay the invoice.",
        tenant_example(),
    )
}

fn invoice_example() -> Value {
    json!({
        "id": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b9d01",
        "number": "INV-100001",
        "status": "open",
        "tenant": tenant_example(),
        "buyerName": "Warung Bu Siti",
        "billingInterval": "monthly",
        "periodStart": "2027-01-18T09:00:00.000Z",
        "periodEnd": "2027-02-18T09:00:00.000Z",
        "issuedAt": "2027-01-04T09:00:00.000Z",
        "dueAt": "2027-01-18T09:00:00.000Z",
        "paidAt": null,
        "paymentReference": null,
        "total": 398_000,
    })
}

success_body!(
    pub(super) PlatformInvoiceBody,
    "Body of a successful response that returns one invoice of a shop.",
    PlatformInvoice,
    object_result(PlatformInvoice::name(), "The invoice.", invoice_example())
);

success_body!(
    pub(super) PlatformInvoiceListBody,
    "Body of a successful response that returns invoices of the shops.",
    Vec<PlatformInvoice>,
    array_result(
        PlatformInvoice::name(),
        "The invoices.",
        json!([invoice_example()])
    )
);

/// Query of `listPlatformInvoices`.
#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(rename_all = "camelCase")]
pub(super) struct PlatformInvoiceListQuery {
    /// Only the invoices that are open or only those that are paid. Absent lists both.
    #[param(example = "open")]
    status: Option<InvoiceStatus>,
    /// Only the invoices whose number, `buyerName` or name of the shop now has this text in it, in any letter case. `%` and `_` mean themselves. An empty text is no filter.
    #[param(example = "siti")]
    search: Option<String>,
    /// Only the invoices of this shop. An id that no shop has gives an empty list.
    #[param(format = "uuid", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8c9e")]
    tenant_id: Option<String>,
    /// The page, counted from 1. Default 1.
    #[param(minimum = 1, example = 1)]
    page: Option<u64>,
    /// How many invoices a page holds, 1 to 200. Default 50.
    #[param(minimum = 1, maximum = 200, example = 50)]
    page_size: Option<u64>,
    /// `dueAt` or `paidAt`, with `-` in front for descending order. Default `dueAt`, the earliest first. Invoices with the same value come in the order of `id`. By `paidAt` the open invoices are last in both directions.
    #[param(example = "dueAt")]
    sort: Option<String>,
}

/// Request body of `markPlatformInvoicePaid`.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct PlatformInvoiceMarkPaid {
    /// The `total` that was shown to the person who confirms the payment, in rupiah.
    #[schema(format = Int64, examples(398_000))]
    total: i64,
    /// The date the transfer was received, written `YYYY-MM-DD`. A date in WIB, as on the bank statement.
    #[schema(format = Date, examples("2027-01-10"))]
    paid_on: String,
    /// The reference of the bank. 1 to 64 characters, no blank at either end and no control character. Null counts as absent.
    #[schema(min_length = 1, max_length = 64, examples("TRF-0001"))]
    reference: Option<String>,
}

// The values of a payment, checked.
struct Payment {
    total: i64,
    paid_on: TimeDate,
    reference: Option<String>,
}

impl PlatformInvoiceMarkPaid {
    fn check(self) -> Result<Payment, Response> {
        Ok(Payment {
            total: self.total,
            paid_on: body_date(&self.paid_on, "paidOn")?,
            reference: optional_text(self.reference, "reference", *REFERENCE_LEN.end())?,
        })
    }
}

response_examples!(
    PlatformInvoiceMissing,
    "The invoice does not exist, or its tenant is deleted (`E-700012`), or the request is not on the host of the console, or the console is off (`E-100002`).",
    [
        (
            "invoice",
            "The invoice does not exist.",
            ApiError::PlatformInvoiceNotFound
        ),
        (
            "console",
            "The request is not on the host of the console.",
            ApiError::NotFound
        ),
    ]
);

response_examples!(
    MarkPaidInvalid,
    "The body is not valid JSON, does not match the schema, or breaks a rule of one field (`E-100005`, which names the field), the path parameter is malformed (`E-100008`), or `paidOn` is after today in WIB (`E-700015`) or before the WIB date the invoice was issued (`E-700016`).",
    [
        ("invalidBody", "The body is refused.", ApiError::InvalidBody),
        (
            "invalidPath",
            "The path parameter is malformed.",
            ApiError::InvalidQuery
        ),
        (
            "paidOnInFuture",
            "The date is after today.",
            ApiError::PaidOnInFuture
        ),
        (
            "paidOnBeforeIssue",
            "The date is before the invoice was issued.",
            ApiError::PaidOnBeforeIssue
        ),
    ]
);

response_examples!(
    MarkPaidRefused,
    "A request from another site or without a matching CSRF token (`E-110007`), or a staff member whose role lacks a permission the operation needs (`E-110011`).",
    [
        (
            "crossSite",
            "The request comes from another site.",
            ApiError::CrossSiteRequest
        ),
        (
            "permission",
            "The role lacks a permission.",
            ApiError::PermissionDenied
        ),
    ]
);

response_examples!(
    MarkPaidConflict,
    "The invoice is already paid (`E-700013`), its total is not the `total` that was sent (`E-700014`), or the date gives a period that has already ended (`E-700017`). Nothing changed.",
    [
        (
            "alreadyPaid",
            "The invoice is already paid.",
            ApiError::InvoiceAlreadyPaid
        ),
        (
            "totalChanged",
            "The total is another one now.",
            ApiError::InvoiceTotalChanged
        ),
        (
            "periodOver",
            "The period would be over already.",
            ApiError::PaidPeriodOver
        ),
    ]
);

// A row of `INVOICES`.
#[derive(FromQueryResult)]
struct InvoiceRow {
    id: Uuid,
    number: String,
    status: String,
    billing_interval: String,
    period_start: TimeDateTimeWithTimeZone,
    period_end: TimeDateTimeWithTimeZone,
    issued_at: TimeDateTimeWithTimeZone,
    due_at: TimeDateTimeWithTimeZone,
    paid_at: Option<TimeDateTimeWithTimeZone>,
    payment_reference: Option<String>,
    buyer_name: String,
    total: i64,
    tenant_name: String,
    #[sea_orm(nested(prefix = "subscription_"))]
    subscription: SubscriptionRow,
}

impl TryFrom<InvoiceRow> for PlatformInvoice {
    type Error = ApiError;

    fn try_from(row: InvoiceRow) -> Result<Self, ApiError> {
        Ok(Self {
            id: row.id.to_string(),
            number: row.number,
            status: stored_name("invoice status", &row.status)?,
            tenant: PlatformInvoiceTenant {
                id: row.subscription.tenant_id.to_string(),
                name: row.tenant_name,
                subscription_status: subscription::status_for_console(
                    &row.subscription,
                    TimeDateTimeWithTimeZone::now_utc(),
                ),
            },
            buyer_name: row.buyer_name,
            billing_interval: stored_name("billing interval", &row.billing_interval)?,
            period_start: utc_text(row.period_start),
            period_end: utc_text(row.period_end),
            issued_at: utc_text(row.issued_at),
            due_at: utc_text(row.due_at),
            paid_at: row.paid_at.map(utc_text),
            payment_reference: row.payment_reference,
            total: row.total,
        })
    }
}

async fn find(tx: &impl ConnectionTrait, id: Uuid) -> Result<InvoiceRow, ApiError> {
    InvoiceRow::find_by_statement(Statement::from_sql_and_values(
        DbBackend::Postgres,
        INVOICES,
        [
            id.into(),
            None::<Uuid>.into(),
            None::<String>.into(),
            None::<String>.into(),
        ],
    ))
    .one(tx)
    .await
    .map_err(database_error)?
    .ok_or(ApiError::PlatformInvoiceNotFound)
}

// The function writes the entry of the log itself, so a payment never stands without one.
async fn mark_paid(
    tx: &impl ConnectionTrait,
    number: String,
    payment: Payment,
    actor: Actor<'_>,
) -> Result<(), ApiError> {
    let outcome: String = tx
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "select outcome from operator_mark_invoice_paid($1, $2, $3, $4, $5, $6)",
            [
                number.into(),
                payment.paid_on.into(),
                payment.reference.into(),
                actor.name.into(),
                payment.total.into(),
                actor.staff_id.into(),
            ],
        ))
        .await
        .map_err(database_error)?
        .ok_or(ApiError::Internal)?
        .try_get("", "outcome")
        .map_err(database_error)?;
    check_outcome(&outcome).map_err(refusal)
}

// Every reason by its name, so a new one does not compile until the console has an answer for it.
fn refusal(error: MarkPaidError) -> ApiError {
    match error {
        MarkPaidError::NotFound => ApiError::PlatformInvoiceNotFound,
        MarkPaidError::NotOpen => ApiError::InvoiceAlreadyPaid,
        MarkPaidError::TotalChanged => ApiError::InvoiceTotalChanged,
        MarkPaidError::PaidOnInFuture => ApiError::PaidOnInFuture,
        MarkPaidError::PaidOnBeforeIssue => ApiError::PaidOnBeforeIssue,
        MarkPaidError::PeriodOver => ApiError::PaidPeriodOver,
        // `body_date` has refused a day that does not exist, so this is an outcome that the API does
        // not know.
        MarkPaidError::PaidOnNotADay | MarkPaidError::Database(_) => {
            tracing::error!(%error, "cannot mark the invoice paid");
            ApiError::Internal
        }
    }
}

#[utoipa::path(
    get,
    path = "/platform/invoices",
    operation_id = "listPlatformInvoices",
    tag = crate::api::PLATFORM_TAG,
    summary = "List the invoices of every shop",
    description = "Returns one page of the invoices of every shop, the earliest due date first unless `sort` says otherwise. It needs `invoices.view`. `status` `open` lists the invoices that wait for a transfer. The filters combine with and. The invoices of a deleted tenant are not listed.",
    params(PlatformInvoiceListQuery),
    security(("platformSession" = [])),
    responses(
        (status = OK, description = "A page of invoices.", body = PlatformInvoiceListBody),
        (status = BAD_REQUEST, response = inline(InvalidQueryRequest)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(ReadRefused)),
        (status = NOT_FOUND, response = inline(ConsoleMissing)),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn list_platform_invoices(
    principal: PlatformPrincipal,
    console: Console,
    query: Result<ApiQuery<PlatformInvoiceListQuery>, Response>,
) -> Result<Json<PlatformInvoiceListBody>, Response> {
    principal.require(PlatformPermission::InvoicesView)?;
    let ApiQuery(query) = query?;
    let paging = Paging::new(query.page, query.page_size)?;
    let order_by = match query.sort.as_deref() {
        None | Some("dueAt") => "due_at, id",
        Some("-dueAt") => "due_at desc, id",
        Some("paidAt") => "paid_at nulls last, id",
        Some("-paidAt") => "paid_at desc nulls last, id",
        Some(_) => {
            return Err(invalid_query(
                "sort",
                "`sort` is `dueAt` or `paidAt`, with `-` in front for descending order.".to_owned(),
            ));
        }
    };
    let tenant_id = uuid_param(query.tenant_id.as_deref(), "tenantId")?;
    let pattern = text_param(query.search.as_deref(), "search")?
        .filter(|text| !text.is_empty())
        .map(contains_pattern);

    let tx = console
        .database
        .begin_snapshot()
        .await
        .map_err(database_error)?;
    let (rows, total) = paging
        .fetch_sql::<InvoiceRow>(
            &tx,
            INVOICES,
            order_by,
            vec![
                None::<Uuid>.into(),
                tenant_id.into(),
                query.status.map(InvoiceStatus::name).into(),
                pattern.into(),
            ],
        )
        .await?;
    tx.commit().await.map_err(database_error)?;
    let invoices = rows
        .into_iter()
        .map(PlatformInvoice::try_from)
        .collect::<Result<_, _>>()?;
    Ok(Json(PlatformInvoiceListBody::new(
        invoices,
        paging.meta(total),
    )))
}

#[utoipa::path(
    get,
    path = "/platform/invoices/{invoiceId}",
    operation_id = "getPlatformInvoice",
    tag = crate::api::PLATFORM_TAG,
    summary = "Get an invoice of a shop",
    description = "Returns one invoice of any shop as it is now. It needs `invoices.view`. An open invoice can change its total under the same number, so the console reads it again before somebody confirms the payment, and after `E-700014`. An invoice that does not exist, or whose tenant is deleted, answers 404 `E-700012`.",
    params(("invoiceId" = String, Path, format = "uuid", description = "The invoice.", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b9d01")),
    security(("platformSession" = [])),
    responses(
        (status = OK, description = "The invoice.", body = PlatformInvoiceBody),
        (status = BAD_REQUEST, response = inline(InvalidQueryRequest)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(ReadRefused)),
        (status = NOT_FOUND, response = inline(PlatformInvoiceMissing)),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn get_platform_invoice(
    principal: PlatformPrincipal,
    console: Console,
    Path(invoice_id): Path<String>,
) -> Result<Json<PlatformInvoiceBody>, Response> {
    principal.require(PlatformPermission::InvoicesView)?;
    let invoice_id = path_uuid(&invoice_id, "invoiceId")?;
    let tx = console.database.begin().await.map_err(database_error)?;
    let invoice = find(&tx, invoice_id).await?;
    tx.commit().await.map_err(database_error)?;
    Ok(Json(PlatformInvoiceBody::new(
        invoice.try_into()?,
        Meta::default(),
    )))
}

#[utoipa::path(
    post,
    path = "/platform/invoices/{invoiceId}/mark-paid",
    operation_id = "markPlatformInvoicePaid",
    tag = crate::api::PLATFORM_TAG,
    summary = "Mark an invoice paid",
    description = "Marks an open invoice paid after its transfer arrived, which gives the shop the period of the invoice. It needs `invoices.view` and `invoices.mark-paid`. Paid is final: nothing undoes it, and there is no partial payment. `total` must be the total of the invoice now, so nobody confirms an amount that changed after it was shown. The checks run in this order, and a payment that fails one of them changes nothing: an unknown invoice answers 404 `E-700012`, a paid one 409 `E-700013`, another total 409 `E-700014`, a `paidOn` after today in WIB 400 `E-700015`, one before the WIB date the invoice was issued 400 `E-700016`, and one that gives a period that has already ended 409 `E-700017`. After `E-700014` the console reads the invoice again and shows its new total. A repeat after a lost answer is `E-700013`. When the shop is `read_only`, the period moves to start at `paidOn`, unless the period before it ended later, so the answer can hold another period than the open invoice did. The write is recorded in the log as `invoice.mark_paid`, with the total, the date and the reference.",
    params(("invoiceId" = String, Path, format = "uuid", description = "The invoice.", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b9d01")),
    request_body(
        content = PlatformInvoiceMarkPaid,
        description = "The transfer that paid the invoice.",
        example = json!({"total": 398_000, "paidOn": "2027-01-10", "reference": "TRF-0001"}),
    ),
    security(("platformSession" = [], "csrf" = [])),
    responses(
        (status = OK, description = "The invoice, now `paid`.", body = PlatformInvoiceBody),
        (status = BAD_REQUEST, response = inline(MarkPaidInvalid)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(MarkPaidRefused)),
        (status = NOT_FOUND, response = inline(PlatformInvoiceMissing)),
        (status = CONFLICT, response = inline(MarkPaidConflict)),
        (status = PAYLOAD_TOO_LARGE, response = PayloadTooLarge),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn mark_platform_invoice_paid(
    principal: PlatformPrincipal,
    console: Console,
    Path(invoice_id): Path<String>,
    body: Result<ApiJson<PlatformInvoiceMarkPaid>, Response>,
) -> Result<Json<PlatformInvoiceBody>, Response> {
    principal.require(PlatformPermission::InvoicesView)?;
    principal.require(PlatformPermission::InvoicesMarkPaid)?;
    let invoice_id = path_uuid(&invoice_id, "invoiceId")?;
    let ApiJson(body) = body?;
    let payment = body.check()?;

    let tx = console.database.begin().await.map_err(database_error)?;
    let open = find(&tx, invoice_id).await?;
    mark_paid(&tx, open.number, payment, principal.actor()).await?;
    // Read again, because a payment can move the period. Before the commit, so an invoice that
    // cannot be shown is not paid either.
    let paid = find(&tx, invoice_id).await?.try_into()?;
    tx.commit().await.map_err(database_error)?;
    Ok(Json(PlatformInvoiceBody::new(paid, Meta::default())))
}
