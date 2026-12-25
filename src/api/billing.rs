// The billing of the subscription for the web back office (`docs/contract/billing.md`). The one
// operation that every client may call, `getSubscriptionStatus`, is in `subscription.rs`.

use std::collections::BTreeMap;

use axum::{
    Json,
    extract::{FromRef, FromRequestParts, Path, State},
    http::request::Parts,
    response::Response,
};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, EntityTrait, IntoActiveModel, PaginatorTrait, QueryFilter,
    QueryOrder, Set,
    prelude::{TimeDateTimeWithTimeZone, Uuid},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use utoipa::{
    IntoParams, ToSchema,
    openapi::{ArrayBuilder, Ref, Schema, Type, schema::AllOfBuilder},
};

use super::{
    envelope::{Meta, array_result, nullable_result, object_result, success_body},
    error::{
        ApiError, DatabaseUnavailable, Internal, InvalidBodyRequest, InvalidQueryRequest,
        NotSignedIn, PayloadTooLarge, database_error, response_examples, response_type,
    },
    fields::{path_uuid, stored_name},
    json::ApiJson,
    paging::{Paging, SortBy},
    principal::{AnyPrincipal, Credential, UserOrDevice, require, user_or_device},
    query::ApiQuery,
    subscription::{self, SubscriptionStatus, utc_text},
};
use crate::{
    audit::{Actor, Changes},
    billing::{
        BankAccount, BillingConfig, BillingInterval, PlanPrices, lock_subscription, sync_invoice,
    },
    db::{
        Database, TenantTx,
        entity::{invoice, invoice_line, outlet, subscription::Model as SubscriptionRow},
    },
    identity::{Identity, Session},
    permission::Permission,
};

/// Whether an invoice still waits for the transfer.
///
/// - `open`: issued and not paid. It changes when outlets are added or archived before the later of the start of its period and its issue, or when the interval changes.
/// - `paid`: paid in full. A paid invoice never changes.
#[derive(Clone, Copy, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[schema(examples("open"))]
pub(super) enum InvoiceStatus {
    Open,
    Paid,
}

impl InvoiceStatus {
    // The value is also the text of the `status` column.
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Paid => "paid",
        }
    }
}

/// What a line of an invoice charges.
///
/// - `outlet_period`: the outlets that were open when the period the invoice covers started.
/// - `outlet_pro_rata`: one outlet added during an earlier paid period and not billed for it, for the whole local days from `coveredFrom` to `coveredTo`.
#[derive(Clone, Copy, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[schema(examples("outlet_period"))]
pub(super) enum InvoiceLineKind {
    OutletPeriod,
    OutletProRata,
}

/// How tax is added to a price.
///
/// - `none`: the price carries no tax. Lumio does not charge PPN while it is not a taxable business.
#[derive(Clone, Copy, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[schema(examples("none"))]
pub(super) enum InvoiceTaxMode {
    None,
}

/// The subscription of the tenant as the web back office shows it.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct Subscription {
    #[schema(schema_with = subscription_status)]
    status: SubscriptionStatus,
    #[schema(required = true, schema_with = nullable_interval)]
    billing_interval: Option<BillingInterval>,
    /// End of the 30-day trial.
    #[schema(format = DateTime, examples("2027-01-18T09:00:00.000Z"))]
    trial_ends_at: String,
    /// Start of the paid run. A payment made while the state is `active` moves only `currentPeriodEnd`, so the two can be several intervals apart. The dates of one period are on its invoice. Null before the first payment.
    #[schema(required = true, format = DateTime, examples("2027-01-18T09:00:00.000Z"))]
    current_period_start: Option<String>,
    /// End of the paid period. Null before the first payment.
    #[schema(required = true, format = DateTime, examples("2027-02-18T09:00:00.000Z"))]
    current_period_end: Option<String>,
    /// End of the grace period. Null unless the state is `grace`.
    #[schema(required = true, format = DateTime, examples("2027-01-25T09:00:00.000Z"))]
    grace_ends_at: Option<String>,
    /// When the data of the tenant is deleted: 12 months after `read_only` started, and not before 30 days after a suspension ended. Null unless the state is `read_only`, and null while the tenant is suspended. A payment before it moves the tenant out of `read_only` and removes it.
    #[schema(required = true, format = DateTime, examples("2028-01-25T09:00:00.000Z"))]
    deletion_scheduled_at: Option<String>,
    /// How many outlets are not archived now. An invoice counts the outlets of the period it covers, so after a period has started its count can differ from this one: an outlet archived later stays on that invoice, with no refund and no credit.
    #[schema(minimum = 0, examples(2))]
    billable_outlets: u64,
}

/// The documented example of a `Subscription`, also embedded in the `PlatformTenantDetail` example.
pub(super) fn subscription_example() -> Value {
    json!({
        "status": subscription::example(),
        "billingInterval": "monthly",
        "trialEndsAt": "2027-01-18T09:00:00.000Z",
        "currentPeriodStart": null,
        "currentPeriodEnd": null,
        "graceEndsAt": null,
        "deletionScheduledAt": null,
        "billableOutlets": 2,
    })
}

success_body!(
    pub(super) SubscriptionBody,
    "Body of a successful response that returns the subscription.",
    Subscription,
    object_result(
        Subscription::name(),
        "The subscription of the tenant.",
        subscription_example()
    )
);

/// The price of the one plan.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct PlanPrice {
    /// Rupiah for one outlet for one month.
    #[schema(minimum = 1, format = Int64, examples(199_000))]
    monthly_per_outlet: i64,
    /// Rupiah for one outlet for one year.
    #[schema(minimum = 1, format = Int64, examples(1_990_000))]
    yearly_per_outlet: i64,
    #[schema(inline)]
    tax_mode: InvoiceTaxMode,
    /// The PPN rate as a percent. Null while `taxMode` is `none`.
    #[schema(
        required = true,
        pattern = "^[0-9]{1,2}(\\.[0-9]{1,2})?$",
        examples("11")
    )]
    tax_rate_percent: Option<String>,
}

impl From<PlanPrices> for PlanPrice {
    fn from(prices: PlanPrices) -> Self {
        Self {
            monthly_per_outlet: prices.per_outlet(BillingInterval::Monthly),
            yearly_per_outlet: prices.per_outlet(BillingInterval::Yearly),
            tax_mode: InvoiceTaxMode::None,
            tax_rate_percent: None,
        }
    }
}

fn plan_price_example() -> Value {
    json!({
        "monthlyPerOutlet": 199_000,
        "yearlyPerOutlet": 1_990_000,
        "taxMode": "none",
        "taxRatePercent": null,
    })
}

success_body!(
    pub(super) PlanPriceBody,
    "Body of a successful response that returns the price of the plan.",
    PlanPrice,
    object_result(
        PlanPrice::name(),
        "The prices of the plan.",
        plan_price_example()
    )
);

/// What a tenant needs to pay an open invoice by bank transfer.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct InvoiceTransfer {
    /// The bank that holds the account of Lumio.
    #[schema(min_length = 1, max_length = 100, examples("Bank Contoh"))]
    bank_name: String,
    /// The account number to transfer to.
    #[schema(min_length = 1, max_length = 40, examples("1234567890"))]
    account_number: String,
    /// The name on the account.
    #[schema(min_length = 1, max_length = 100, examples("PT Lumio Contoh"))]
    account_holder: String,
    /// The text to write in the transfer note, so Lumio can match the transfer: the `number` of the invoice. The amount to transfer is the `total` of the invoice.
    #[schema(min_length = 1, max_length = 32, examples("INV-100001"))]
    reference: String,
}

/// One charge on an invoice.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct InvoiceLine {
    #[schema(inline)]
    kind: InvoiceLineKind,
    /// What the line charges, in English. Clients show it as it is.
    #[schema(min_length = 1, max_length = 200, examples("2 outlets, monthly"))]
    description: String,
    /// How many outlets the line charges for. 1 on a pro rata line.
    #[schema(minimum = 1, examples(2))]
    quantity: i32,
    /// Rupiah for one outlet for the period, as it was when the invoice was issued. On a pro rata line, the price of the paid period times the days the outlet was open in it, over the days of that period, rounded half up.
    #[schema(minimum = 0, format = Int64, examples(199_000))]
    unit_amount: i64,
    /// `quantity` times `unitAmount`, in rupiah.
    #[schema(minimum = 0, format = Int64, examples(398_000))]
    amount: i64,
    /// Start of the days a line for part of a period covers, which is 00:00 of the first day in the time zone of the outlet. Null on a line for a whole period.
    #[schema(required = true, format = DateTime, examples("2027-02-05T17:00:00.000Z"))]
    covered_from: Option<String>,
    /// End of the days a line for part of a period covers, which is 00:00 of the day after the last day in the time zone of the outlet. Null on a line for a whole period.
    #[schema(required = true, format = DateTime, examples("2027-02-17T17:00:00.000Z"))]
    covered_to: Option<String>,
}

/// An invoice for one period of the subscription.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct Invoice {
    /// Invoice id.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b9d01")
    )]
    id: String,
    /// The number of the invoice, from one sequence for every tenant. Numbers can skip.
    #[schema(min_length = 1, max_length = 32, examples("INV-100001"))]
    number: String,
    #[schema(inline)]
    status: InvoiceStatus,
    #[schema(schema_with = interval)]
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
    /// When Lumio received the transfer. Null unless the invoice is paid.
    #[schema(required = true, format = DateTime, examples("2027-01-10T09:00:00.000Z"))]
    paid_at: Option<String>,
    /// The bank reference or note that Lumio staff entered when they marked the invoice paid. Null unless the invoice is paid.
    #[schema(required = true, min_length = 1, max_length = 64, examples("TRF-0001"))]
    payment_reference: Option<String>,
    #[schema(required = true, schema_with = transfer)]
    transfer: Option<InvoiceTransfer>,
    #[schema(schema_with = lines_schema)]
    lines: Vec<InvoiceLine>,
    /// Sum of the amounts of the lines, in rupiah, before tax.
    #[schema(minimum = 0, format = Int64, examples(398_000))]
    subtotal: i64,
    #[schema(inline)]
    tax_mode: InvoiceTaxMode,
    /// The PPN rate as a percent, frozen when the invoice was issued. Null while `taxMode` is `none`.
    #[schema(
        required = true,
        pattern = "^[0-9]{1,2}(\\.[0-9]{1,2})?$",
        examples("11")
    )]
    tax_rate_percent: Option<String>,
    /// The amount PPN is worked out on, in rupiah. Null while `taxMode` is `none`.
    #[schema(required = true, format = Int64, examples(398_000))]
    tax_base: Option<i64>,
    /// PPN in rupiah. 0 while `taxMode` is `none`.
    #[schema(minimum = 0, format = Int64, examples(0))]
    tax_amount: i64,
    /// What to transfer: `subtotal` plus `taxAmount`, in rupiah.
    #[schema(minimum = 0, format = Int64, examples(398_000))]
    total: i64,
    /// The name of the tenant when the invoice was issued.
    #[schema(min_length = 1, max_length = 100, examples("Warung Bu Siti"))]
    buyer_name: String,
    /// The tax number of the buyer, frozen when the invoice was issued. Null when none is on file.
    #[schema(required = true, min_length = 1, examples("01.234.567.8-901.000"))]
    buyer_tax_id: Option<String>,
}

fn invoice_example() -> Value {
    json!({
        "id": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b9d01",
        "number": "INV-100001",
        "status": "open",
        "billingInterval": "monthly",
        "periodStart": "2027-01-18T09:00:00.000Z",
        "periodEnd": "2027-02-18T09:00:00.000Z",
        "issuedAt": "2027-01-04T09:00:00.000Z",
        "dueAt": "2027-01-18T09:00:00.000Z",
        "paidAt": null,
        "paymentReference": null,
        "transfer": transfer_example(),
        "lines": [{
            "kind": "outlet_period",
            "description": "2 outlets, monthly",
            "quantity": 2,
            "unitAmount": 199_000,
            "amount": 398_000,
            "coveredFrom": null,
            "coveredTo": null,
        }],
        "subtotal": 398_000,
        "taxMode": "none",
        "taxRatePercent": null,
        "taxBase": null,
        "taxAmount": 0,
        "total": 398_000,
        "buyerName": "Warung Bu Siti",
        "buyerTaxId": null,
    })
}

fn transfer_example() -> Value {
    json!({
        "bankName": "Bank Contoh",
        "accountNumber": "1234567890",
        "accountHolder": "PT Lumio Contoh",
        "reference": "INV-100001",
    })
}

success_body!(
    pub(super) InvoiceBody,
    "Body of a successful response that returns one invoice.",
    Invoice,
    object_result(Invoice::name(), "The invoice.", invoice_example())
);

success_body!(
    pub(super) InvoiceListBody,
    "Body of a successful response that returns invoices.",
    Vec<Invoice>,
    array_result(
        Invoice::name(),
        "The invoices.",
        json!([invoice_example()])
    )
);

/// Request body of `updateSubscriptionInterval`.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct SubscriptionIntervalUpdate {
    /// The interval of the next invoice.
    #[schema(schema_with = interval)]
    billing_interval: BillingInterval,
}

/// Query of `listInvoices`.
#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(rename_all = "camelCase")]
pub(super) struct InvoiceListQuery {
    /// The page, counted from 1. Default 1.
    #[param(minimum = 1, example = 1)]
    page: Option<u64>,
    /// How many invoices a page holds, 1 to 200. Default 50.
    #[param(minimum = 1, maximum = 200, example = 50)]
    page_size: Option<u64>,
    /// `issuedAt`, with `-` in front for descending order. Default `-issuedAt`, the newest first. Invoices issued at the same instant come in the order of their ids.
    #[param(example = "-issuedAt")]
    sort: Option<String>,
    /// Only the invoices that are open or only those that are paid. Absent lists both.
    #[param(example = "open")]
    status: Option<InvoiceStatus>,
}

// The embedded schemas are references, which carry no description or example of their own.
fn subscription_status() -> Schema {
    object_result(
        SubscriptionStatus::name(),
        "The subscription state of the tenant, as `getSubscriptionStatus` returns it.",
        subscription::example(),
    )
}

pub(super) fn interval() -> Schema {
    AllOfBuilder::new()
        .item(Ref::from_schema_name("BillingInterval"))
        .schema_type(Type::String)
        .description(Some("The interval the invoice is billed for."))
        .examples([json!("monthly")])
        .into()
}

fn nullable_interval() -> Schema {
    nullable_result(
        "BillingInterval",
        "The interval the tenant chose. Null while it has not chosen, which bills monthly.",
        json!("monthly"),
    )
}

fn lines_schema() -> Schema {
    ArrayBuilder::new()
        .items(Ref::from_schema_name(InvoiceLine::name()))
        .min_items(Some(1))
        .description(Some("The charges of the invoice, at least one."))
        .examples([invoice_example()["lines"].clone()])
        .into()
}

fn transfer() -> Schema {
    nullable_result(
        InvoiceTransfer::name(),
        "What to transfer and where. Null unless the invoice is open.",
        transfer_example(),
    )
}

response_examples!(
    BillingReadRefused,
    "The caller is a bearer token or a cashier device (`E-120001`), a cashier device that is revoked (`E-170005`), or a user who lacks the permission the operation needs (`E-110011`).",
    [
        (
            "webOnly",
            "The caller is not a web session.",
            ApiError::BillingWebOnly
        ),
        (
            "deviceRevoked",
            "The cashier device is revoked.",
            ApiError::DeviceRevoked
        ),
        (
            "permission",
            "The user lacks the permission.",
            ApiError::PermissionDenied
        ),
    ]
);

response_examples!(
    BillingWriteRefused,
    "A request from another site or without a matching CSRF token (`E-110007`), a bearer token or a cashier device (`E-120001`), a cashier device that is revoked (`E-170005`), or a user who lacks the permission the operation needs (`E-110011`).",
    [
        (
            "crossSite",
            "The request comes from another site.",
            ApiError::CrossSiteRequest
        ),
        (
            "webOnly",
            "The caller is not a web session.",
            ApiError::BillingWebOnly
        ),
        (
            "deviceRevoked",
            "The cashier device is revoked.",
            ApiError::DeviceRevoked
        ),
        (
            "permission",
            "The user lacks the permission.",
            ApiError::PermissionDenied
        ),
    ]
);

response_type!(
    InvoiceMissing,
    ApiError::InvoiceNotFound,
    "The invoice does not exist, or belongs to another tenant (`E-120002`)."
);

// The signed-in user of a back-office session. An owner-app token and a cashier device are signed
// in too, but billing is for the web only, and they are told so before the permission is checked.
pub(super) struct BillingCaller {
    session: Session,
}

impl BillingCaller {
    fn require(&self, permission: Permission) -> Result<(), ApiError> {
        require(&self.session, permission)
    }

    fn tenant_id(&self) -> Uuid {
        self.session.tenant_id
    }

    fn actor(&self) -> Actor {
        self.session.actor()
    }
}

impl<S> FromRequestParts<S> for BillingCaller
where
    S: Send + Sync,
    Identity: FromRef<S>,
{
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, ApiError> {
        match user_or_device::<AnyPrincipal, _>(parts, state).await? {
            UserOrDevice::User(AnyPrincipal {
                session,
                credential: Credential::Cookie(_),
            }) => Ok(Self { session }),
            _ => Err(ApiError::BillingWebOnly),
        }
    }
}

// The subscription as the back office shows it, from its row and the outlet count of the
// transaction.
async fn read_subscription(tx: &TenantTx, row: SubscriptionRow) -> Result<Subscription, ApiError> {
    let billable_outlets = outlet::Entity::find()
        .filter(outlet::Column::ArchivedAt.is_null())
        .count(tx)
        .await
        .map_err(database_error)?;
    let status = subscription::status(&row, TimeDateTimeWithTimeZone::now_utc());
    subscription_of(row, status, billable_outlets)
}

/// The subscription of a tenant now, from its row, its state and the number of its outlets that are
/// not archived. The console builds it here too, with the state that Lumio staff get.
pub(super) fn subscription_of(
    row: SubscriptionRow,
    status: SubscriptionStatus,
    billable_outlets: u64,
) -> Result<Subscription, ApiError> {
    Ok(Subscription {
        grace_ends_at: status.grace_ends_at(),
        deletion_scheduled_at: status.deletion_scheduled_at(),
        status,
        billing_interval: row
            .billing_interval
            .as_deref()
            .map(|name| stored_name("billing interval", name))
            .transpose()?,
        trial_ends_at: utc_text(row.trial_ends_at),
        current_period_start: row.current_period_start.map(utc_text),
        current_period_end: row.current_period_end.map(utc_text),
        billable_outlets,
    })
}

#[utoipa::path(
    get,
    path = "/subscription",
    operation_id = "getSubscription",
    tag = super::BILLING_TAG,
    summary = "Get the subscription of the tenant",
    description = "Returns the subscription with its state, the interval, the trial and the paid period, and how many outlets it has that are not archived. It needs `billing.view` and the session cookie of the back office: a bearer token or a cashier device answers 403 `E-120001`, before the permission is checked. It works in every state, `read_only` included, so the owner can see what to pay. `status` is the object `getSubscriptionStatus` returns for the same instant. `deletionScheduledAt` says when the data of a `read_only` tenant is deleted.",
    security(("session" = [])),
    responses(
        (status = OK, description = "The subscription.", body = SubscriptionBody),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(BillingReadRefused)),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn get_subscription(
    caller: BillingCaller,
    State(database): State<Database>,
) -> Result<Json<SubscriptionBody>, ApiError> {
    caller.require(Permission::BillingView)?;
    let tx = TenantTx::begin(&database, caller.tenant_id())
        .await
        .map_err(database_error)?;
    let row = subscription::row_in(&tx).await?;
    let subscription = read_subscription(&tx, row).await?;
    tx.commit().await.map_err(database_error)?;
    Ok(Json(SubscriptionBody::new(subscription, Meta::default())))
}

#[utoipa::path(
    get,
    path = "/billing/plan",
    operation_id = "getBillingPlan",
    tag = super::BILLING_TAG,
    summary = "Get the price of the plan",
    description = "Returns what one outlet costs for a month and for a year. There is one plan with everything included. It needs `billing.view` and the session cookie of the back office: a bearer token or a cashier device answers 403 `E-120001`, because no Android app may show a price. It works in every state, `read_only` included. A change of price applies from the next invoice that is issued.",
    security(("session" = [])),
    responses(
        (status = OK, description = "The prices of the plan.", body = PlanPriceBody),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(BillingReadRefused)),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn get_billing_plan(
    caller: BillingCaller,
    State(billing): State<BillingConfig>,
) -> Result<Json<PlanPriceBody>, ApiError> {
    caller.require(Permission::BillingView)?;
    Ok(Json(PlanPriceBody::new(
        billing.prices.into(),
        Meta::default(),
    )))
}

#[utoipa::path(
    patch,
    path = "/subscription",
    operation_id = "updateSubscriptionInterval",
    tag = super::BILLING_TAG,
    summary = "Choose monthly or yearly billing",
    description = "Sets the interval of the next invoice. It needs `billing.manage` and the session cookie of the back office with its CSRF token: a bearer token or a cashier device answers 403 `E-120001`, before the permission is checked. An open invoice is amended in place for the new interval, with the price of that interval, and keeps its `number` and its `issuedAt`. Inside the 14 days before the next period starts, a tenant that has no invoice yet gets it with this call. A paid invoice never changes. The call moves the tenant to no other state: only the payment of an invoice does. It works in `read_only`, because paying is how a tenant leaves that state. The same interval again answers the same and records no audit entry. The write is recorded as `subscription.update`, with the interval before and after.",
    request_body(
        content = SubscriptionIntervalUpdate,
        description = "The interval of the next invoice.",
        example = json!({"billingInterval": "yearly"}),
    ),
    security(("session" = [], "csrf" = [])),
    responses(
        (status = OK, description = "The subscription after the change.", body = SubscriptionBody),
        (status = BAD_REQUEST, response = inline(InvalidBodyRequest)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(BillingWriteRefused)),
        (status = PAYLOAD_TOO_LARGE, response = PayloadTooLarge),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn update_subscription_interval(
    caller: BillingCaller,
    State(database): State<Database>,
    State(billing): State<BillingConfig>,
    body: Result<ApiJson<SubscriptionIntervalUpdate>, Response>,
) -> Result<Json<SubscriptionBody>, Response> {
    caller.require(Permission::BillingManage)?;
    let ApiJson(body) = body?;

    let tx = TenantTx::begin(&database, caller.tenant_id())
        .await
        .map_err(database_error)?;
    // No `ensure_writable`: a lapsed tenant picks its interval before it pays.
    // The lock comes first, as in `sync_invoice`, so the job and this call never wait on each other
    // in different orders.
    let row = lock_subscription(&tx)
        .await
        .map_err(database_error)?
        .ok_or_else(|| subscription::missing_row(&tx))?;
    let row = if row.billing_interval.as_deref() == Some(body.billing_interval.name()) {
        row
    } else {
        let mut changes = Changes::default();
        changes.record(
            "billingInterval",
            row.billing_interval.clone(),
            body.billing_interval.name(),
        );
        let mut active = row.into_active_model();
        active.billing_interval = Set(Some(body.billing_interval.name().to_owned()));
        let updated = active.update(&tx).await.map_err(database_error)?;
        changes
            .write(
                &tx,
                caller.actor(),
                "subscription.update",
                "subscription",
                tx.tenant_id(),
            )
            .await
            .map_err(database_error)?;
        sync_invoice(&tx, billing.prices, TimeDateTimeWithTimeZone::now_utc())
            .await
            .map_err(database_error)?;
        updated
    };
    let subscription = read_subscription(&tx, row).await?;
    tx.commit().await.map_err(database_error)?;
    Ok(Json(SubscriptionBody::new(subscription, Meta::default())))
}

// The lines of each invoice, in the order of their positions, with one query for all of them.
async fn lines_of(
    tx: &TenantTx,
    invoice_ids: Vec<Uuid>,
) -> Result<BTreeMap<Uuid, Vec<invoice_line::Model>>, ApiError> {
    let rows = invoice_line::Entity::find()
        .filter(invoice_line::Column::InvoiceId.is_in(invoice_ids))
        .order_by_asc(invoice_line::Column::Position)
        .all(tx)
        .await
        .map_err(database_error)?;
    let mut by_invoice: BTreeMap<Uuid, Vec<invoice_line::Model>> = BTreeMap::new();
    for row in rows {
        by_invoice.entry(row.invoice_id).or_default().push(row);
    }
    Ok(by_invoice)
}

fn invoice_line(row: invoice_line::Model) -> Result<InvoiceLine, ApiError> {
    // The amount is not stored. The caps of the prices keep it far from the limit, so an overflow
    // is a bug.
    let amount = i64::from(row.quantity)
        .checked_mul(row.unit_amount)
        .ok_or_else(|| {
            tracing::error!(invoice_id = %row.invoice_id, "the amount of an invoice line does not fit");
            ApiError::Internal
        })?;
    Ok(InvoiceLine {
        kind: stored_name("invoice line kind", &row.kind)?,
        description: row.description,
        quantity: row.quantity,
        unit_amount: row.unit_amount,
        amount,
        covered_from: row.covered_from.map(utc_text),
        covered_to: row.covered_to.map(utc_text),
    })
}

fn invoice_of(
    row: invoice::Model,
    lines: Vec<invoice_line::Model>,
    bank: &BankAccount,
) -> Result<Invoice, ApiError> {
    let status: InvoiceStatus = stored_name("invoice status", &row.status)?;
    let lines = lines
        .into_iter()
        .map(invoice_line)
        .collect::<Result<Vec<_>, _>>()?;
    let subtotal = lines
        .iter()
        .try_fold(0_i64, |sum, line| sum.checked_add(line.amount))
        .ok_or_else(|| {
            tracing::error!(invoice_id = %row.id, "the amount of an invoice does not fit");
            ApiError::Internal
        })?;
    let transfer = matches!(status, InvoiceStatus::Open).then(|| InvoiceTransfer {
        bank_name: bank.bank_name.clone(),
        account_number: bank.account_number.clone(),
        account_holder: bank.account_holder.clone(),
        reference: row.number.clone(),
    });
    Ok(Invoice {
        id: row.id.to_string(),
        number: row.number,
        status,
        billing_interval: stored_name("billing interval", &row.billing_interval)?,
        period_start: utc_text(row.period_start),
        period_end: utc_text(row.period_end),
        issued_at: utc_text(row.issued_at),
        due_at: utc_text(row.due_at),
        paid_at: row.paid_at.map(utc_text),
        payment_reference: row.payment_reference,
        transfer,
        lines,
        subtotal,
        tax_mode: InvoiceTaxMode::None,
        tax_rate_percent: None,
        tax_base: None,
        tax_amount: 0,
        // `operator_invoice_total` gives the console the same amount, and a payment is checked
        // against that. Change both together.
        total: subtotal,
        buyer_name: row.buyer_name,
        buyer_tax_id: None,
    })
}

#[utoipa::path(
    get,
    path = "/invoices",
    operation_id = "listInvoices",
    tag = super::BILLING_TAG,
    summary = "List the invoices of the tenant",
    description = "Returns one page of the invoices of the tenant with their lines, the newest first unless `sort` says otherwise. It needs `billing.view` and the session cookie of the back office: a bearer token or a cashier device answers 403 `E-120001`, before the permission is checked. An open invoice carries the bank details in `transfer`. It works in every state, `read_only` included.",
    params(InvoiceListQuery),
    security(("session" = [])),
    responses(
        (status = OK, description = "A page of invoices.", body = InvoiceListBody),
        (status = BAD_REQUEST, response = inline(InvalidQueryRequest)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(BillingReadRefused)),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn list_invoices(
    caller: BillingCaller,
    State(database): State<Database>,
    State(billing): State<BillingConfig>,
    query: Result<ApiQuery<InvoiceListQuery>, Response>,
) -> Result<Json<InvoiceListBody>, Response> {
    caller.require(Permission::BillingView)?;
    let ApiQuery(query) = query?;
    let paging = Paging::new(query.page, query.page_size)?;
    let sort = SortBy::parse(
        Some(query.sort.as_deref().unwrap_or("-issuedAt")),
        ("issuedAt", invoice::Column::IssuedAt),
        &[],
    )?;
    let mut select = invoice::Entity::find();
    if let Some(status) = query.status {
        select = select.filter(invoice::Column::Status.eq(status.name()));
    }
    let select = sort.apply(select, &[invoice::Column::Id]);

    let tx = TenantTx::begin(&database, caller.tenant_id())
        .await
        .map_err(database_error)?;
    let (rows, total) = paging.fetch(&tx, select).await?;
    let mut lines = lines_of(&tx, rows.iter().map(|row| row.id).collect()).await?;
    tx.commit().await.map_err(database_error)?;
    let invoices = rows
        .into_iter()
        .map(|row| {
            let lines = lines.remove(&row.id).unwrap_or_default();
            invoice_of(row, lines, &billing.bank)
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Json(InvoiceListBody::new(invoices, paging.meta(total))))
}

#[utoipa::path(
    get,
    path = "/invoices/{invoiceId}",
    operation_id = "getInvoice",
    tag = super::BILLING_TAG,
    summary = "Get an invoice",
    description = "Returns one invoice as it was issued, or as it was amended while it was open, with its lines and, while it is open, the bank details to pay it. It needs `billing.view` and the session cookie of the back office: a bearer token or a cashier device answers 403 `E-120001`, before the permission is checked. An invoice that does not exist, or belongs to another tenant, answers 404 `E-120002`. It works in every state, `read_only` included.",
    params(("invoiceId" = String, Path, format = "uuid", description = "The invoice.", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b9d01")),
    security(("session" = [])),
    responses(
        (status = OK, description = "The invoice.", body = InvoiceBody),
        (status = BAD_REQUEST, response = inline(InvalidQueryRequest)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(BillingReadRefused)),
        (status = NOT_FOUND, response = inline(InvoiceMissing)),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn get_invoice(
    caller: BillingCaller,
    State(database): State<Database>,
    State(billing): State<BillingConfig>,
    Path(invoice_id): Path<String>,
) -> Result<Json<InvoiceBody>, Response> {
    caller.require(Permission::BillingView)?;
    let invoice_id = path_uuid(&invoice_id, "invoiceId")?;
    let tx = TenantTx::begin(&database, caller.tenant_id())
        .await
        .map_err(database_error)?;
    let row = invoice::Entity::find()
        .filter(invoice::Column::Id.eq(invoice_id))
        .one(&tx)
        .await
        .map_err(database_error)?
        .ok_or(ApiError::InvoiceNotFound)?;
    let lines = invoice_line::Entity::find()
        .filter(invoice_line::Column::InvoiceId.eq(row.id))
        .order_by_asc(invoice_line::Column::Position)
        .all(&tx)
        .await
        .map_err(database_error)?;
    tx.commit().await.map_err(database_error)?;
    Ok(Json(InvoiceBody::new(
        invoice_of(row, lines, &billing.bank)?,
        Meta::default(),
    )))
}
