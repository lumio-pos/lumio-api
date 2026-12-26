// The state of the tills of a shop and which of their operations failed (`docs/contract/platform.md`,
// "Failed operations"). The functions that this calls are in
// migrations/20261226000012_read_platform_tills.sql. The shop allowed neither read, so neither answer
// may hold anything of an operation, its type included.

use axum::{Json, extract::Path, response::Response};
use sea_orm::{
    ConnectionTrait, DbBackend, FromQueryResult, Statement,
    prelude::{TimeDateTimeWithTimeZone, Uuid},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use utoipa::{IntoParams, ToSchema};

use super::{ReadRefused, principal::PlatformPrincipal, tenants::PlatformTenantMissing};
use crate::{
    api::{
        cursor::{Cursor, CursorPaging},
        devices::{DeviceState, OFFLINE_LIMIT},
        envelope::{Meta, array_result, success_body},
        error::{
            ApiError, DatabaseUnavailable, Internal, InvalidQueryOrCursorRequest,
            InvalidQueryRequest, NotSignedIn, database_error, response_examples,
        },
        fields::path_uuid,
        query::ApiQuery,
        subscription::utc_text,
    },
    platform::{Console, permission::PlatformPermission},
};

/// Whether a till may sell by its last contact. It says nothing about the subscription: a till of a suspended shop can be `active`.
///
/// - `active`: the last contact was at most 7 days ago.
/// - `locked`: the last contact was more than 7 days ago. The next contact makes the till `active`.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[schema(examples("active"))]
enum PlatformTillState {
    Active,
    Locked,
}

/// The state of one till of a shop. It holds nothing that the till sold.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct PlatformTill {
    /// Device id of the till.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d10")
    )]
    id: String,
    /// The name of the till in the back office of the shop. Not unique.
    #[schema(min_length = 1, max_length = 100, examples("Till A"))]
    name: String,
    /// The outlet the till is enrolled to.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca0")
    )]
    outlet_id: String,
    /// The name of that outlet.
    #[schema(min_length = 1, max_length = 100, examples("Cabang Sudirman"))]
    outlet_name: String,
    #[schema(inline)]
    state: PlatformTillState,
    /// The last sync call of the till that counted as contact, or its enrolment when there was none since.
    #[schema(format = DateTime, examples("2026-12-20T09:00:00.000Z"))]
    last_contact_at: String,
    /// When the till locks unless it makes contact before, or since when it is locked: 7 days after `lastContactAt`.
    #[schema(format = DateTime, examples("2026-12-27T09:00:00.000Z"))]
    locks_at: String,
    /// How many operations of the till `listPlatformTillFailedOperations` lists.
    #[schema(format = Int32, minimum = 0, examples(1))]
    failed_operation_count: i32,
}

fn till_example() -> Value {
    json!({
        "id": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d10",
        "name": "Till A",
        "outletId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca0",
        "outletName": "Cabang Sudirman",
        "state": "active",
        "lastContactAt": "2026-12-20T09:00:00.000Z",
        "locksAt": "2026-12-27T09:00:00.000Z",
        "failedOperationCount": 1,
    })
}

success_body!(
    pub(super) PlatformTillListBody,
    "Body of a successful response that returns the tills of a shop.",
    Vec<PlatformTill>,
    array_result(
        PlatformTill::name(),
        "The tills of the shop.",
        json!([till_example()])
    )
);

/// One operation of a till that the server put aside, because it could not read it or holds another one in its place. It says nothing about the content.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct PlatformFailedOperation {
    /// The id that the server gave the record. It is not the id of the operation on the till, which the server can hold twice.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8e01")
    )]
    id: String,
    /// The till that sent it.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d10")
    )]
    device_id: String,
    /// The name of the till now.
    #[schema(min_length = 1, max_length = 100, examples("Till A"))]
    device_name: String,
    /// The outlet the till was enrolled to when it made the operation. Null when the server does not know that enrolment, for example after a restore of the database.
    #[schema(
        required = true,
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca0")
    )]
    outlet_id: Option<String>,
    /// The name of that outlet now. Null when `outletId` is null.
    #[schema(
        required = true,
        min_length = 1,
        max_length = 100,
        examples("Cabang Sudirman")
    )]
    outlet_name: Option<String>,
    /// When the server put it aside, by its own clock.
    #[schema(format = DateTime, examples("2026-12-20T09:00:00.000Z"))]
    failed_at: String,
    /// Why, as a `SyncOperationErrorCode`: `E-200002`, `E-200003` or `E-200004`. A later release can add a code, so show one you do not know as unknown.
    #[schema(examples("E-200003"))]
    error_code: String,
}

success_body!(
    pub(super) PlatformFailedOperationListBody,
    "Body of a successful response that returns a page of failed operations.",
    Vec<PlatformFailedOperation>,
    array_result(
        PlatformFailedOperation::name(),
        "The failed operations of the page, newest first.",
        json!([{
            "id": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8e01",
            "deviceId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d10",
            "deviceName": "Till A",
            "outletId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca0",
            "outletName": "Cabang Sudirman",
            "failedAt": "2026-12-20T09:00:00.000Z",
            "errorCode": "E-200003",
        }])
    )
);

/// Query of `listPlatformTillFailedOperations`.
#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(rename_all = "camelCase")]
pub(super) struct PlatformFailedOperationListQuery {
    /// Where the page starts: the `meta.nextCursor` of the previous page, sent unchanged. Absent starts at the newest operation.
    #[param(example = "1797757200000000~0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8e01")]
    cursor: Option<String>,
    /// How many operations a page holds, 1 to 200. Default 50.
    #[param(minimum = 1, maximum = 200, example = 50)]
    limit: Option<u64>,
}

response_examples!(
    TillMissing,
    "The shop does not exist, or is deleted (`E-700011`), or the till is removed or is not one of this shop (`E-170001`), or the request is not on the host of the console, or the console is off (`E-100002`).",
    [
        (
            "tenant",
            "The shop does not exist.",
            ApiError::PlatformTenantNotFound
        ),
        (
            "till",
            "The shop has no such till.",
            ApiError::DeviceNotFound
        ),
        (
            "console",
            "The request is not on the host of the console.",
            ApiError::NotFound
        ),
    ]
);

#[derive(FromQueryResult)]
struct TillRow {
    id: Uuid,
    name: String,
    outlet_id: Uuid,
    outlet_name: String,
    last_contact_at: TimeDateTimeWithTimeZone,
    failed_operations: i32,
}

impl TillRow {
    fn into_till(self, now: TimeDateTimeWithTimeZone) -> PlatformTill {
        // The function leaves out a revoked till.
        let state = match DeviceState::of(None, self.last_contact_at, now) {
            DeviceState::Locked => PlatformTillState::Locked,
            DeviceState::Active | DeviceState::Revoked => PlatformTillState::Active,
        };
        PlatformTill {
            id: self.id.to_string(),
            name: self.name,
            outlet_id: self.outlet_id.to_string(),
            outlet_name: self.outlet_name,
            state,
            last_contact_at: utc_text(self.last_contact_at),
            locks_at: utc_text(self.last_contact_at + OFFLINE_LIMIT),
            failed_operation_count: self.failed_operations,
        }
    }
}

#[derive(FromQueryResult)]
struct FailedRow {
    id: Uuid,
    device_id: Uuid,
    device_name: String,
    outlet_id: Option<Uuid>,
    outlet_name: Option<String>,
    failed_at: TimeDateTimeWithTimeZone,
    code: String,
}

impl From<FailedRow> for PlatformFailedOperation {
    fn from(row: FailedRow) -> Self {
        Self {
            id: row.id.to_string(),
            device_id: row.device_id.to_string(),
            device_name: row.device_name,
            outlet_id: row.outlet_id.map(|id| id.to_string()),
            outlet_name: row.outlet_name,
            failed_at: utc_text(row.failed_at),
            error_code: row.code,
        }
    }
}

// Answers with `missing` when the statement, which takes these ids, finds no row.
async fn must_find(
    tx: &impl ConnectionTrait,
    sql: &str,
    ids: impl IntoIterator<Item = Uuid>,
    missing: ApiError,
) -> Result<(), ApiError> {
    let ids = ids.into_iter().map(Into::into);
    tx.query_one_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        sql,
        ids,
    ))
    .await
    .map_err(database_error)?
    .map(|_| ())
    .ok_or(missing)
}

async fn find_tenant(tx: &impl ConnectionTrait, tenant_id: Uuid) -> Result<(), ApiError> {
    must_find(
        tx,
        "select 1 from operator_tenants($1, null)",
        [tenant_id],
        ApiError::PlatformTenantNotFound,
    )
    .await
}

#[utoipa::path(
    get,
    path = "/platform/tenants/{tenantId}/tills",
    operation_id = "listPlatformTills",
    tag = crate::api::PLATFORM_TAG,
    summary = "List the tills of a shop",
    description = "Returns every till of the shop that is not removed, by the name of its outlet, then by its own name, both ignoring letter case, and then by `id`. It needs `tills.view`. All tills are in one answer. The list is empty when the shop never connected a till or removed all of them. The shop does not have to allow this read, because the answer holds nothing that a till sold, and the log does not record it. A shop that does not exist or is deleted answers 404 `E-700011`.",
    params(("tenantId" = String, Path, format = "uuid", description = "The shop.", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8c9e")),
    security(("platformSession" = [])),
    responses(
        (status = OK, description = "The tills of the shop.", body = PlatformTillListBody),
        (status = BAD_REQUEST, response = inline(InvalidQueryRequest)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(ReadRefused)),
        (status = NOT_FOUND, response = inline(PlatformTenantMissing)),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn list_platform_tills(
    principal: PlatformPrincipal,
    console: Console,
    Path(tenant_id): Path<String>,
) -> Result<Json<PlatformTillListBody>, Response> {
    principal.require(PlatformPermission::TillsView)?;
    let tenant_id = path_uuid(&tenant_id, "tenantId")?;

    let tx = console
        .database
        .begin_snapshot()
        .await
        .map_err(database_error)?;
    find_tenant(&tx, tenant_id).await?;
    let rows = TillRow::find_by_statement(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "select * from operator_tenant_tills($1) order by lower(outlet_name), lower(name), id",
        [tenant_id.into()],
    ))
    .all(&tx)
    .await
    .map_err(database_error)?;
    tx.commit().await.map_err(database_error)?;
    let now = TimeDateTimeWithTimeZone::now_utc();
    let tills = rows.into_iter().map(|row| row.into_till(now)).collect();
    Ok(Json(PlatformTillListBody::new(tills, Meta::default())))
}

#[utoipa::path(
    get,
    path = "/platform/tenants/{tenantId}/tills/{deviceId}/failed-operations",
    operation_id = "listPlatformTillFailedOperations",
    tag = crate::api::PLATFORM_TAG,
    summary = "List the failed operations of a till",
    description = "Returns one page of the operations of a till that the server put aside, newest first, by `failedAt` and then `id`, so operations with the same time never skip or repeat across pages. It needs `tills.view`. An operation with `E-200002` or `E-200003` leaves the list when the server later applies one with the same id, or one of the same type for the same sale, shift, movement or refund. One with `E-200004` stays, and so does one whose `outletId` is null. The shop does not have to allow this read, because the answer holds nothing of an operation, and the log does not record it. A shop that does not exist or is deleted answers 404 `E-700011`, and a till that is removed or is not one of this shop 404 `E-170001`. A malformed `cursor` answers 400 `E-100011`. The page holds no total: `meta.hasMore` says whether operations follow, and `meta.nextCursor` is the `cursor` of the next page.",
    params(
        ("tenantId" = String, Path, format = "uuid", description = "The shop.", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8c9e"),
        ("deviceId" = String, Path, format = "uuid", description = "The till.", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d10"),
        PlatformFailedOperationListQuery,
    ),
    security(("platformSession" = [])),
    responses(
        (status = OK, description = "A page of failed operations.", body = PlatformFailedOperationListBody),
        (status = BAD_REQUEST, response = inline(InvalidQueryOrCursorRequest)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(ReadRefused)),
        (status = NOT_FOUND, response = inline(TillMissing)),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn list_platform_till_failed_operations(
    principal: PlatformPrincipal,
    console: Console,
    Path((tenant_id, device_id)): Path<(String, String)>,
    query: Result<ApiQuery<PlatformFailedOperationListQuery>, Response>,
) -> Result<Json<PlatformFailedOperationListBody>, Response> {
    principal.require(PlatformPermission::TillsView)?;
    let tenant_id = path_uuid(&tenant_id, "tenantId")?;
    let device_id = path_uuid(&device_id, "deviceId")?;
    let ApiQuery(query) = query?;
    let paging = CursorPaging::new(query.cursor.as_deref(), query.limit)?;

    let tx = console
        .database
        .begin_snapshot()
        .await
        .map_err(database_error)?;
    find_tenant(&tx, tenant_id).await?;
    must_find(
        &tx,
        "select 1 from operator_tenant_tills($1) where id = $2",
        [tenant_id, device_id],
        ApiError::DeviceNotFound,
    )
    .await?;
    let [at, id, limit] = paging.values();
    let mut rows = FailedRow::find_by_statement(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "select * from operator_till_failed_operations($1, $2, $3, $4, $5)
         order by failed_at desc, id desc",
        [tenant_id.into(), device_id.into(), at, id, limit],
    ))
    .all(&tx)
    .await
    .map_err(database_error)?;
    tx.commit().await.map_err(database_error)?;
    let meta = paging.finish(&mut rows, |row| Cursor::new(row.failed_at, row.id));
    let operations = rows
        .into_iter()
        .map(PlatformFailedOperation::from)
        .collect();
    Ok(Json(PlatformFailedOperationListBody::new(operations, meta)))
}
