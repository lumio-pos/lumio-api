use axum::{Json, response::Response};
use sea_orm::{
    ColumnTrait, EntityTrait, ExprTrait, FromQueryResult, Order, QueryFilter, QuerySelect,
    prelude::{TimeDateTimeWithTimeZone, Uuid},
    sea_query::Expr,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use utoipa::{
    IntoParams, ToSchema,
    openapi::{ObjectBuilder, Schema, Type, schema::SchemaType},
};

use super::{ConsoleMissing, ReadRefused, principal::PlatformPrincipal};
use crate::{
    api::{
        audit_events::{check_instants, instant_bound, json_of},
        cursor::{Cursor, CursorPaging},
        envelope::{array_result, success_body},
        error::{
            ApiError, DatabaseUnavailable, Internal, InvalidQueryOrCursorRequest, NotSignedIn,
            database_error,
        },
        fields::{text_param, uuid_param},
        query::ApiQuery,
        subscription::utc_text,
    },
    db::entity::platform_audit,
    platform::{Console, permission::PlatformPermission},
};

/// One entry of the log of Lumio staff. It never changes, and it is deleted 3 years after its `at`.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct PlatformAuditEntry {
    /// Entry id.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d10")
    )]
    id: String,
    /// Server time of the action.
    #[schema(format = DateTime, examples("2027-01-20T03:12:00.000Z"))]
    at: String,
    /// The account that acted, which may be deleted since. Null for a server command, for the job that deletes a lapsed tenant and for an entry written before the console existed.
    #[schema(
        required = true,
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d01")
    )]
    actor_staff_id: Option<String>,
    /// The name of the person at that time, which outlives the account. For a server command it is the name typed at `--staff`, and for the job that deletes a lapsed tenant it is `system`.
    #[schema(min_length = 1, max_length = 100, examples("Rina"))]
    actor_name: String,
    /// What was done: `staff.sign_in`, `staff.sign_in_failed`, `staff.sign_out`, `staff.set_up`, `staff.create`, `staff.update`, `staff.delete`, `staff.send_setup_link`, `staff.owner_link`, `role.create`, `role.update`, `role.delete`, `invoice.mark_paid`, `tenant.extend`, `tenant.suspend`, `tenant.unsuspend` or `tenant.deleted`.
    #[schema(examples("invoice.mark_paid"))]
    action: String,
    /// The shop. Null when the action is about no shop.
    #[schema(
        required = true,
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8c9e")
    )]
    tenant_id: Option<String>,
    /// The name of the shop at that time. Null when `tenantId` is null, in a `tenant.deleted` entry, and in an entry written before the console existed.
    #[schema(
        required = true,
        min_length = 1,
        max_length = 100,
        examples("Warung Bu Siti")
    )]
    tenant_name: Option<String>,
    /// The number of the invoice. Null when the action is about no invoice.
    #[schema(
        required = true,
        min_length = 1,
        max_length = 32,
        examples("INV-100001")
    )]
    invoice_number: Option<String>,
    #[schema(required = true, schema_with = details)]
    details: Option<Value>,
}

fn details() -> Schema {
    ObjectBuilder::new()
        .schema_type(SchemaType::from_iter([Type::Object, Type::Null]))
        .description(Some(
            "What changed. The keys follow from `action`: `clientAddress` and `factor` for `staff.sign_in` and `staff.sign_in_failed`; `clientAddress` for `staff.set_up`; `staffId`, `name`, `email`, `roleId` and `roleName` for `staff.create` and `staff.delete`; `staffId`, `name` and `email` for `staff.send_setup_link` and `staff.owner_link`; `roleId`, `name` and `permissions` for `role.create` and `role.delete`; `total`, `paidOn` and `reference`, which is null when none was entered, for `invoice.mark_paid`; `state` (`trial` or `grace`), `days`, `endsAt` and `reason` for `tenant.extend`; `reason` for `tenant.suspend` and `tenant.unsuspend`. `staff.update` and `role.update` have the id, the `name`, and `before` and `after` with the changed fields only. Null for `staff.sign_out`, for `tenant.deleted` and for an entry written before the console existed. Never a password, a code, a secret or a token.",
        ))
        .examples([details_example()])
        .into()
}

fn details_example() -> Value {
    json!({"total": 100_000, "paidOn": "2027-01-20", "reference": "TRF-0001"})
}

success_body!(
    pub(super) PlatformAuditEntryListBody,
    "Body of a successful response that returns a page of the log of Lumio staff.",
    Vec<PlatformAuditEntry>,
    array_result(
        PlatformAuditEntry::name(),
        "The entries of the page, newest first.",
        json!([{
            "id": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d10",
            "at": "2027-01-20T03:12:00.000Z",
            "actorStaffId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d01",
            "actorName": "Rina",
            "action": "invoice.mark_paid",
            "tenantId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8c9e",
            "tenantName": "Warung Bu Siti",
            "invoiceNumber": "INV-100001",
            "details": details_example(),
        }])
    )
);

/// Query of `listPlatformAuditEntries`.
#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(rename_all = "camelCase")]
pub(super) struct PlatformAuditEntryListQuery {
    /// Where the page starts: the `meta.nextCursor` of the previous page, sent unchanged. Absent starts at the newest entry.
    #[param(example = "1800414720000000~0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d10")]
    cursor: Option<String>,
    /// How many entries a page holds, 1 to 200. Default 50.
    #[param(minimum = 1, maximum = 200, example = 50)]
    limit: Option<u64>,
    /// Only entries at or after this instant, written as an RFC 3339 date-time with its zone.
    #[param(format = DateTime, example = "2027-01-19T17:00:00Z")]
    from: Option<String>,
    /// Only entries before this instant, written as an RFC 3339 date-time with its zone.
    #[param(format = DateTime, example = "2027-01-20T17:00:00Z")]
    to: Option<String>,
    /// Only entries of this account, a `staffId` of `listPlatformAuditActors`. It may be removed since.
    #[param(format = "uuid", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d01")]
    actor_staff_id: Option<String>,
    /// Only entries about this shop.
    #[param(format = "uuid", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8c9e")]
    tenant_id: Option<String>,
    /// Only entries of this action, such as `staff.sign_in`.
    #[param(example = "staff.sign_in")]
    action: Option<String>,
}

#[derive(FromQueryResult)]
struct Row {
    id: Uuid,
    at: TimeDateTimeWithTimeZone,
    actor: String,
    staff_id: Option<Uuid>,
    action: String,
    tenant_id: Option<Uuid>,
    tenant_name: Option<String>,
    invoice_number: Option<String>,
    details: Option<String>,
}

impl TryFrom<Row> for PlatformAuditEntry {
    type Error = ApiError;

    fn try_from(row: Row) -> Result<Self, ApiError> {
        Ok(Self {
            id: row.id.to_string(),
            at: utc_text(row.at),
            actor_staff_id: row.staff_id.map(|id| id.to_string()),
            actor_name: row.actor,
            action: row.action,
            tenant_id: row.tenant_id.map(|id| id.to_string()),
            tenant_name: row.tenant_name,
            invoice_number: row.invoice_number,
            details: json_of(row.details)?,
        })
    }
}

#[utoipa::path(
    get,
    path = "/platform/audit-entries",
    operation_id = "listPlatformAuditEntries",
    tag = crate::api::PLATFORM_TAG,
    summary = "List the log of Lumio staff",
    description = "Returns one page of what Lumio staff did, newest first, by `at` and then `id`, so entries with the same time never skip or repeat across pages. It needs `audit.view` and `invoices.view` together, because the entry of a payment shows its total. There is no `sort`. `from` is included and `to` is not. Every other filter is an exact match, and the filters combine with and. A failed sign-in, `staff.sign_in_failed`, is listed only for the Owner role: for any other role the page leaves it out, and is empty when `action` asks for it. A malformed `cursor` answers 400 `E-100011`. The page holds no total: `meta.hasMore` says whether entries follow, and `meta.nextCursor` is the `cursor` of the next page.",
    params(PlatformAuditEntryListQuery),
    security(("platformSession" = [])),
    responses(
        (status = OK, description = "A page of the log.", body = PlatformAuditEntryListBody),
        (status = BAD_REQUEST, response = inline(InvalidQueryOrCursorRequest)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(ReadRefused)),
        (status = NOT_FOUND, response = inline(ConsoleMissing)),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn list_platform_audit_entries(
    console: Console,
    principal: PlatformPrincipal,
    query: Result<ApiQuery<PlatformAuditEntryListQuery>, Response>,
) -> Result<Json<PlatformAuditEntryListBody>, Response> {
    principal.require(PlatformPermission::InvoicesView)?;
    principal.require(PlatformPermission::AuditView)?;
    let ApiQuery(query) = query?;
    let paging = CursorPaging::new(query.cursor.as_deref(), query.limit)?;

    // The columns of the entity leave out `details`, which is jsonb and is read as text.
    let mut select = platform_audit::Entity::find().column_as(
        Expr::cust("\"platform_audit\".\"details\"::text"),
        "details",
    );
    if let Some(from) = query.from.as_deref() {
        select =
            select.filter(Expr::col(platform_audit::Column::At).gte(instant_bound(from, "from")?));
    }
    if let Some(to) = query.to.as_deref() {
        select = select.filter(Expr::col(platform_audit::Column::At).lt(instant_bound(to, "to")?));
    }
    if let Some(actor) = uuid_param(query.actor_staff_id.as_deref(), "actorStaffId")? {
        select = select.filter(platform_audit::Column::StaffId.eq(actor));
    }
    if let Some(tenant) = uuid_param(query.tenant_id.as_deref(), "tenantId")? {
        select = select.filter(platform_audit::Column::TenantId.eq(tenant));
    }
    if let Some(action) = text_param(query.action.as_deref(), "action")? {
        select = select.filter(platform_audit::Column::Action.eq(action));
    }
    // A sign-in with a guessed password and a wrong code always writes this entry when the guess is
    // right, and not always when it is wrong. So the entry alone tells a colleague that it was right.
    if !principal.session.is_owner {
        select = select.filter(platform_audit::Column::Action.ne("staff.sign_in_failed"));
    }
    let select = paging.page(
        select,
        Order::Desc,
        platform_audit::Column::At,
        platform_audit::Column::Id,
    );

    let tx = console.database.begin().await.map_err(database_error)?;
    check_instants(&tx, query.from.as_deref(), query.to.as_deref()).await?;
    let mut rows = select
        .into_model::<Row>()
        .all(&tx)
        .await
        .map_err(database_error)?;
    tx.commit().await.map_err(database_error)?;
    let meta = paging.finish(&mut rows, |row| Cursor::new(row.at, row.id));
    let entries = rows
        .into_iter()
        .map(PlatformAuditEntry::try_from)
        .collect::<Result<_, _>>()?;
    Ok(Json(PlatformAuditEntryListBody::new(entries, meta)))
}
