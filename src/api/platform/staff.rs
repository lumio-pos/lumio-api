// The staff of Lumio and their access (`docs/contract/platform.md`). Like the roles, they belong to
// the Owner role: every handler starts with `require_owner`, and every write gets its transaction
// from `begin_owner_write`, whose lock lets one of them run at a time.

use std::time::Duration;

use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
    response::Response,
};
use sea_orm::{
    ConnectionTrait, DbBackend, EntityTrait, FromQueryResult, Statement,
    prelude::{TimeDateTimeWithTimeZone, Uuid},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use utoipa::{IntoParams, ToSchema, openapi::Schema};

use super::{
    ConsoleMissing, ReadRefused,
    principal::PlatformPrincipal,
    session::{PlatformRoleRef, role_example},
};
use crate::{
    api::{
        create,
        envelope::{EmptySuccessBody, Meta, array_result, object_result, success_body},
        error::{
            ApiError, DatabaseUnavailable, Internal, InvalidBodyOrPathRequest, InvalidQueryRequest,
            NotSignedIn, PayloadTooLarge, RateLimited, database_error, identity_error,
            invalid_field, rate_limited, response_examples, response_type,
        },
        fields::{body_uuid, display_text, optional_text, path_uuid, uuid_param},
        json::ApiJson,
        paging::Paging,
        query::ApiQuery,
        subscription::utc_text,
    },
    audit::Changes,
    db::entity::platform_role,
    identity::Email,
    mail::{Mailer, Message},
    platform::{
        Console, audit,
        setup_link::{self, SetupLinkError},
    },
};

const NAME_MAX: usize = 100;
const SETUP_LINKS_PER_HOUR: i64 = 30;
// The columns of `StaffRow`. No entity holds the secrets of these tables, so none of them is read
// by accident.
const STAFF: &str = "select s.id, s.name::text as name, s.email, s.role_id,
        r.name::text as role_name, r.is_owner, s.totp_seed is not null as has_access,
        l.expires_at as setup_link_expires_at, s.create_hash, s.created_at
    from platform_staff s
    join platform_role r on r.id = s.role_id
    left join platform_setup_link l on l.staff_id = s.id";

/// A member of the Lumio staff.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct PlatformStaff {
    /// Staff id.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d01")
    )]
    id: String,
    /// The name of the person, as the log shows it.
    #[schema(min_length = 1, max_length = 100, examples("Rina"))]
    name: String,
    /// The email the person signs in with, lowercase. It never changes: another address is another staff member.
    #[schema(min_length = 3, max_length = 254, examples("rina@example.com"))]
    email: String,
    #[schema(schema_with = role)]
    role: PlatformRoleRef,
    /// True when the person has finished the set-up and can sign in. False from an invitation or a new set-up link until then, and for everybody after a restore of the database.
    #[schema(examples(false))]
    has_access: bool,
    /// When the pending set-up link ends. It can be in the past, and the person then needs a new link. Null when there is no link, which alone does not mean that the person can sign in: `hasAccess` says that.
    #[schema(required = true, format = DateTime, examples("2026-12-25T09:00:00.000Z"))]
    setup_link_expires_at: Option<String>,
    /// When the staff member was created.
    #[schema(format = DateTime, examples("2026-12-24T09:00:00.000Z"))]
    created_at: String,
}

fn role() -> Schema {
    object_result(
        PlatformRoleRef::name(),
        "The one role of the staff member.",
        role_example(),
    )
}

fn staff_example() -> Value {
    json!({
        "id": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d01",
        "name": "Rina",
        "email": "rina@example.com",
        "role": role_example(),
        "hasAccess": false,
        "setupLinkExpiresAt": "2026-12-25T09:00:00.000Z",
        "createdAt": "2026-12-24T09:00:00.000Z",
    })
}

success_body!(
    pub(super) PlatformStaffBody,
    "Body of a successful response that returns one member of the Lumio staff.",
    PlatformStaff,
    object_result(PlatformStaff::name(), "The staff member.", staff_example())
);

success_body!(
    pub(super) PlatformStaffListBody,
    "Body of a successful response that returns a page of the Lumio staff.",
    Vec<PlatformStaff>,
    array_result(
        PlatformStaff::name(),
        "The staff members of the page.",
        json!([staff_example()])
    )
);

/// Query of `listPlatformStaff`.
#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(rename_all = "camelCase")]
pub(super) struct PlatformStaffListQuery {
    /// The page, counted from 1. Default 1.
    #[param(minimum = 1, example = 1)]
    page: Option<u64>,
    /// How many staff members a page holds, 1 to 200. Default 50.
    #[param(minimum = 1, maximum = 200, example = 50)]
    page_size: Option<u64>,
    /// Only the staff members with this role. An unknown role gives an empty list.
    #[param(format = "uuid", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d02")]
    role_id: Option<String>,
}

/// Request body of `createPlatformStaff`.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct PlatformStaffCreate {
    /// Id of the new staff member, made by the client. A UUID in its 36-character form.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d01")
    )]
    id: String,
    /// The name of the person. 1 to 100 characters, no blank at either end and no control character.
    #[schema(min_length = 1, max_length = 100, examples("Rina"))]
    name: String,
    /// Where the set-up link goes, and the email the person signs in with. The server trims it and makes it lowercase. A plain ASCII address: `local@domain`, with dots only between the atoms of the local part and at least two labels in the domain.
    #[schema(min_length = 3, max_length = 254, examples("rina@example.com"))]
    email: String,
    /// The role of the person, which can be the Owner role.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d02")
    )]
    role_id: String,
}

/// Request body of `updatePlatformStaff`. A field that is absent or null stays as it is.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct PlatformStaffUpdate {
    /// The new name, with the rules of `name` in `createPlatformStaff`.
    #[schema(min_length = 1, max_length = 100, examples("Rina"))]
    name: Option<String>,
    /// The new role, which can be the Owner role.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d02")
    )]
    role_id: Option<String>,
}

response_examples!(
    CreateStaffInvalid,
    "The body is not valid JSON, does not match the schema, or breaks a rule of one field (`E-100005`, which names the field), or `email` is not a plain ASCII address (`E-110001`).",
    [
        ("invalidBody", "The body is refused.", ApiError::InvalidBody),
        (
            "invalidEmail",
            "The email is not a plain ASCII address.",
            ApiError::InvalidEmail
        ),
    ]
);

response_examples!(
    StaffWriteRefused,
    "A request from another site or without a matching CSRF token (`E-110007`), or a staff member who is not an Owner (`E-110011`).",
    [
        (
            "crossSite",
            "The request comes from another site.",
            ApiError::CrossSiteRequest
        ),
        (
            "notOwner",
            "The signed-in staff member is not an Owner.",
            ApiError::PermissionDenied
        ),
    ]
);

response_examples!(
    CreateStaffConflict,
    "A staff member with this email exists (`E-700006`), or the `id` belongs to a staff member with other values or to one who was removed (`E-100009`).",
    [
        (
            "emailTaken",
            "Another staff member has this email.",
            ApiError::PlatformStaffEmailTaken
        ),
        (
            "idConflict",
            "The `id` belongs to another staff member or to one who was removed.",
            ApiError::IdConflict
        ),
    ]
);

response_type!(
    LastOwnerRefused,
    ApiError::PlatformLastOwner,
    "The change would leave the console without an Owner who has finished the set-up (`E-700005`)."
);

response_examples!(
    StaffMissing,
    "The request is not on the host of the console, or the console is off (`E-100002`), or the staff member does not exist (`E-700004`).",
    [
        (
            "console",
            "The request is not on the host of the console.",
            ApiError::NotFound
        ),
        (
            "staff",
            "The staff member does not exist.",
            ApiError::PlatformStaffNotFound
        ),
    ]
);

#[derive(FromQueryResult)]
struct StaffRow {
    id: Uuid,
    name: String,
    email: String,
    role_id: Uuid,
    role_name: String,
    is_owner: bool,
    has_access: bool,
    setup_link_expires_at: Option<TimeDateTimeWithTimeZone>,
    create_hash: Option<Vec<u8>>,
    created_at: TimeDateTimeWithTimeZone,
}

impl From<StaffRow> for PlatformStaff {
    fn from(row: StaffRow) -> Self {
        Self {
            id: row.id.to_string(),
            name: row.name,
            email: row.email,
            role: PlatformRoleRef {
                id: row.role_id.to_string(),
                name: row.role_name,
                is_owner: row.is_owner,
            },
            has_access: row.has_access,
            setup_link_expires_at: row.setup_link_expires_at.map(utc_text),
            created_at: utc_text(row.created_at),
        }
    }
}

fn single(row: StaffRow) -> Json<PlatformStaffBody> {
    Json(PlatformStaffBody::new(row.into(), Meta::default()))
}

async fn find(tx: &impl ConnectionTrait, id: Uuid) -> Result<Option<StaffRow>, ApiError> {
    StaffRow::find_by_statement(Statement::from_sql_and_values(
        DbBackend::Postgres,
        format!("{STAFF} where s.id = $1"),
        [id.into()],
    ))
    .one(tx)
    .await
    .map_err(database_error)
}

// The person that a change names, locked until the end of the transaction, so no sign-in and no
// set-up of theirs runs beside it. The lock is a statement of its own: one that waits would return
// the set-up link from before the wait.
async fn find_locked(tx: &impl ConnectionTrait, id: Uuid) -> Result<StaffRow, ApiError> {
    execute(
        tx,
        "select from platform_staff where id = $1 for no key update",
        [id.into()],
    )
    .await?;
    find(tx, id).await?.ok_or(ApiError::PlatformStaffNotFound)
}

async fn execute(
    tx: &impl ConnectionTrait,
    sql: &str,
    values: impl IntoIterator<Item = sea_orm::Value>,
) -> Result<(), ApiError> {
    tx.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        sql,
        values,
    ))
    .await
    .map_err(database_error)?;
    Ok(())
}

// Every write of a role has the lock of `begin_owner_write`, so the role stays until the commit.
async fn find_role(tx: &impl ConnectionTrait, id: Uuid) -> Result<platform_role::Model, Response> {
    platform_role::Entity::find_by_id(id)
        .one(tx)
        .await
        .map_err(database_error)?
        .ok_or_else(|| {
            invalid_field(
                "roleId",
                "`roleId` is not a role of the Lumio staff.".to_owned(),
            )
        })
}

// Refuses a change that takes the Owner role or the access from `staff_id` when nobody else could
// let people in again. Whoever acts is an Owner with access, so it only ever refuses somebody who
// does it to themself.
async fn ensure_owner_left(tx: &impl ConnectionTrait, staff_id: Uuid) -> Result<(), ApiError> {
    tx.query_one_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "select 1 from platform_staff s join platform_role r on r.id = s.role_id
         where r.is_owner and s.totp_seed is not null and s.id <> $1
         limit 1",
        [staff_id.into()],
    ))
    .await
    .map_err(database_error)?
    .ok_or(ApiError::PlatformLastOwner)?;
    Ok(())
}

// The `id` of a person who was removed stays used. A late repeat of the invitation would let them in
// again, and the log, which outlives the account, would show two people as one.
async fn ensure_not_removed(tx: &impl ConnectionTrait, id: Uuid) -> Result<(), ApiError> {
    let removed = tx
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "select 1 from platform_audit
             where action = 'staff.delete' and details->>'staffId' = $1
             limit 1",
            [id.to_string().into()],
        ))
        .await
        .map_err(database_error)?;
    if removed.is_some() {
        Err(ApiError::IdConflict)
    } else {
        Ok(())
    }
}

// Refuses a link over the hourly limit before it ends the access of a person. Each entry counted here
// is one email, and the lock of `begin_owner_write` makes the count exact.
async fn ensure_link_left(tx: &impl ConnectionTrait) -> Result<(), Response> {
    let thirtieth = tx
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "select ceil(extract(epoch from at + interval '1 hour' - now()))::bigint
             from platform_audit
             where action in ('staff.create', 'staff.send_setup_link')
                 and at > now() - interval '1 hour'
             order by at desc
             offset $1 limit 1",
            [(SETUP_LINKS_PER_HOUR - 1).into()],
        ))
        .await
        .map_err(database_error)?;
    let Some(entry) = thirtieth else {
        return Ok(());
    };
    let seconds: i64 = entry.try_get_by_index(0).map_err(database_error)?;
    Err(rate_limited(Duration::from_secs(seconds.unsigned_abs())))
}

fn setup_link_error(error: SetupLinkError) -> ApiError {
    match error {
        SetupLinkError::Random(error) => identity_error(error.into()),
        SetupLinkError::Database(error) => database_error(error),
    }
}

// What the log keeps of a person who is created or removed.
fn log_details(staff: &StaffRow) -> Value {
    json!({
        "staffId": staff.id.to_string(),
        "name": staff.name,
        "email": staff.email,
        "roleId": staff.role_id.to_string(),
        "roleName": staff.role_name,
    })
}

#[utoipa::path(
    get,
    path = "/platform/staff",
    operation_id = "listPlatformStaff",
    tag = crate::api::PLATFORM_TAG,
    summary = "List the Lumio staff",
    description = "Returns one page of the staff members by name, ignoring letter case, and then by `id`. It needs the Owner role. `roleId` keeps those with one role, which shows who holds a role that cannot be deleted.",
    params(PlatformStaffListQuery),
    security(("platformSession" = [])),
    responses(
        (status = OK, description = "A page of staff members.", body = PlatformStaffListBody),
        (status = BAD_REQUEST, response = inline(InvalidQueryRequest)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(ReadRefused)),
        (status = NOT_FOUND, response = inline(ConsoleMissing)),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn list_platform_staff(
    principal: PlatformPrincipal,
    console: Console,
    query: Result<ApiQuery<PlatformStaffListQuery>, Response>,
) -> Result<Json<PlatformStaffListBody>, Response> {
    principal.require_owner()?;
    let ApiQuery(query) = query?;
    let paging = Paging::new(query.page, query.page_size)?;
    let role_id = uuid_param(query.role_id.as_deref(), "roleId")?;

    let tx = console.database.begin().await.map_err(database_error)?;
    let (rows, total) = paging
        .fetch_sql::<StaffRow>(
            &tx,
            &format!("{STAFF} where $1::uuid is null or s.role_id = $1"),
            "lower(s.name), s.id",
            vec![role_id.into()],
        )
        .await?;
    tx.commit().await.map_err(database_error)?;
    Ok(Json(PlatformStaffListBody::new(
        rows.into_iter().map(PlatformStaff::from).collect(),
        paging.meta(total),
    )))
}

#[utoipa::path(
    post,
    path = "/platform/staff",
    operation_id = "createPlatformStaff",
    tag = crate::api::PLATFORM_TAG,
    summary = "Invite a person to the Lumio staff",
    description = "Creates a staff member with the `id` the client made and emails them a set-up link, which works once and for 24 hours. It needs the Owner role. The link is in no response. The email goes out after the answer, and one that does not arrive changes nothing here: `createPlatformSetupLink` sends another. A `roleId` that is no role answers 400 `E-100005` on `roleId`. An `email` that another staff member has answers 409 `E-700006`. A tenant account with the same email does not matter. A repeat of the same `id` with the same values answers 200 with the stored staff member and sends no email. When the first answer was lost, its email may never have gone out, and `createPlatformSetupLink` sends another. The same `id` with other values answers 409 `E-100009`, and so does the `id` of a person who was removed, so a late repeat lets nobody in again. At most 30 set-up links an hour go out for the whole service, those of `createPlatformSetupLink` included. Over that it answers 429 `E-100007` and creates nobody. The write is recorded in the log as `staff.create`.",
    request_body(
        content = PlatformStaffCreate,
        description = "The new staff member.",
        example = json!({
            "id": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d01",
            "name": "Rina",
            "email": "rina@example.com",
            "roleId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d02",
        }),
    ),
    security(("platformSession" = [], "csrf" = [])),
    responses(
        (status = CREATED, description = "The staff member is created and the email with the link is on its way.", body = PlatformStaffBody),
        (status = OK, description = "The `id` and the values repeat an earlier create, so the stored staff member is returned and no email is sent.", body = PlatformStaffBody),
        (status = BAD_REQUEST, response = inline(CreateStaffInvalid)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(StaffWriteRefused)),
        (status = NOT_FOUND, response = inline(ConsoleMissing)),
        (status = CONFLICT, response = inline(CreateStaffConflict)),
        (status = PAYLOAD_TOO_LARGE, response = PayloadTooLarge),
        (status = TOO_MANY_REQUESTS, response = RateLimited),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn create_platform_staff(
    principal: PlatformPrincipal,
    console: Console,
    State(mailer): State<Mailer>,
    body: Result<ApiJson<PlatformStaffCreate>, Response>,
) -> Result<(StatusCode, Json<PlatformStaffBody>), Response> {
    principal.require_owner()?;
    let ApiJson(body) = body?;
    let id = body_uuid(&body.id, "id")?;
    let name = display_text(body.name, "name", NAME_MAX)?;
    let email = Email::parse(&body.email).ok_or(ApiError::InvalidEmail)?;
    let role_id = body_uuid(&body.role_id, "roleId")?;
    let hash = create::hash(&json!({
        "name": name,
        "email": email.as_str(),
        "roleId": role_id.to_string(),
    }));

    let tx = principal.begin_owner_write(&console.database).await?;
    // Nobody else writes staff now, so an `id` that is free here stays free until the insert.
    if let Some(stored) = find(&tx, id).await? {
        if stored.create_hash != Some(hash) {
            return Err(ApiError::IdConflict.into());
        }
        tx.commit().await.map_err(database_error)?;
        return Ok((StatusCode::OK, single(stored)));
    }
    ensure_not_removed(&tx, id).await?;
    let role = find_role(&tx, role_id).await?;
    ensure_link_left(&tx).await?;
    tx.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "insert into platform_staff (id, email, name, role_id, create_hash)
         values ($1, $2, $3, $4, $5)",
        [
            id.into(),
            email.as_str().into(),
            name.into(),
            role.id.into(),
            hash.into(),
        ],
    ))
    .await
    .map_err(|error| create::name_taken(error, ApiError::PlatformStaffEmailTaken))?;
    let link = setup_link::replace(&tx, id)
        .await
        .map_err(setup_link_error)?;
    let staff = find(&tx, id).await?.ok_or(ApiError::Internal)?;
    audit::record(
        &tx,
        principal.actor(),
        "staff.create",
        Some(log_details(&staff)),
    )
    .await
    .map_err(database_error)?;
    tx.commit().await.map_err(database_error)?;
    // After the commit, so no link reaches a person whose account was rolled back.
    mailer.send(Message::PlatformSetup {
        to: email,
        token: link.token,
        console_origin: console.origin,
    });
    Ok((StatusCode::CREATED, single(staff)))
}

#[utoipa::path(
    patch,
    path = "/platform/staff/{staffId}",
    operation_id = "updatePlatformStaff",
    tag = crate::api::PLATFORM_TAG,
    summary = "Change the name or the role of a member of the Lumio staff",
    description = "Changes the fields that the body names and leaves the others. It needs the Owner role. A new role applies at the next request of the person, who stays signed in. A `roleId` that is no role answers 400 `E-100005` on `roleId`. Taking the Owner role from the last Owner who has finished the set-up answers 409 `E-700005`. The email never changes: another address is another staff member. A body that changes nothing writes nothing and records nothing. The write is recorded in the log as `staff.update`, with the changed fields only.",
    params(("staffId" = String, Path, format = "uuid", description = "The staff member.", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d01")),
    request_body(
        content = PlatformStaffUpdate,
        description = "The fields to change.",
        example = json!({"name": "Rina", "roleId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d02"}),
    ),
    security(("platformSession" = [], "csrf" = [])),
    responses(
        (status = OK, description = "The staff member after the change.", body = PlatformStaffBody),
        (status = BAD_REQUEST, response = inline(InvalidBodyOrPathRequest)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(StaffWriteRefused)),
        (status = NOT_FOUND, response = inline(StaffMissing)),
        (status = CONFLICT, response = inline(LastOwnerRefused)),
        (status = PAYLOAD_TOO_LARGE, response = PayloadTooLarge),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn update_platform_staff(
    principal: PlatformPrincipal,
    console: Console,
    Path(staff_id): Path<String>,
    body: Result<ApiJson<PlatformStaffUpdate>, Response>,
) -> Result<Json<PlatformStaffBody>, Response> {
    principal.require_owner()?;
    let staff_id = path_uuid(&staff_id, "staffId")?;
    let ApiJson(body) = body?;
    let name = optional_text(body.name, "name", NAME_MAX)?;
    let role_id = body
        .role_id
        .map(|id| body_uuid(&id, "roleId"))
        .transpose()?;

    let tx = principal.begin_owner_write(&console.database).await?;
    let mut staff = find_locked(&tx, staff_id).await?;
    let name = name.unwrap_or_else(|| staff.name.clone());
    let role_id = role_id.unwrap_or(staff.role_id);
    let mut changes = Changes::default();
    if name != staff.name {
        changes.record("name", staff.name.as_str(), name.as_str());
    }
    if role_id != staff.role_id {
        let role = find_role(&tx, role_id).await?;
        ensure_owner_left(&tx, staff_id).await?;
        changes.record("roleId", staff.role_id.to_string(), role_id.to_string());
        changes.record("roleName", staff.role_name.as_str(), role.name);
    }
    if !changes.is_empty() {
        execute(
            &tx,
            "update platform_staff set name = $2, role_id = $3 where id = $1",
            [staff_id.into(), name.into(), role_id.into()],
        )
        .await?;
        let (before, after) = changes.into_before_and_after();
        // The name people knew the person by. A new one is in `after`.
        let details = json!({
            "staffId": staff_id.to_string(),
            "name": staff.name,
            "before": before,
            "after": after,
        });
        audit::record(&tx, principal.actor(), "staff.update", Some(details))
            .await
            .map_err(database_error)?;
        staff = find(&tx, staff_id).await?.ok_or(ApiError::Internal)?;
    }
    tx.commit().await.map_err(database_error)?;
    Ok(single(staff))
}

#[utoipa::path(
    delete,
    path = "/platform/staff/{staffId}",
    operation_id = "deletePlatformStaff",
    tag = crate::api::PLATFORM_TAG,
    summary = "Remove a person from the Lumio staff",
    description = "Deletes the account with its password, second factor, recovery codes, email codes, set-up link and sessions, so the next request of the person answers 401 `E-110006`. It needs the Owner role. The last Owner who has finished the set-up answers 409 `E-700005`, and any other Owner can remove themself. The log keeps the name and the id. The same email can be invited again and is then a new account. The write is recorded in the log as `staff.delete`.",
    params(("staffId" = String, Path, format = "uuid", description = "The staff member.", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d01")),
    security(("platformSession" = [], "csrf" = [])),
    responses(
        (status = OK, description = "The staff member is removed.", body = EmptySuccessBody, example = EmptySuccessBody::ok),
        (status = BAD_REQUEST, response = inline(InvalidQueryRequest)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(StaffWriteRefused)),
        (status = NOT_FOUND, response = inline(StaffMissing)),
        (status = CONFLICT, response = inline(LastOwnerRefused)),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn delete_platform_staff(
    principal: PlatformPrincipal,
    console: Console,
    Path(staff_id): Path<String>,
) -> Result<Json<EmptySuccessBody>, Response> {
    principal.require_owner()?;
    let staff_id = path_uuid(&staff_id, "staffId")?;

    let tx = principal.begin_owner_write(&console.database).await?;
    let staff = find_locked(&tx, staff_id).await?;
    ensure_owner_left(&tx, staff_id).await?;
    // The other tables of the person go with the row (`on delete cascade`).
    execute(
        &tx,
        "delete from platform_staff where id = $1",
        [staff_id.into()],
    )
    .await?;
    audit::record(
        &tx,
        principal.actor(),
        "staff.delete",
        Some(log_details(&staff)),
    )
    .await
    .map_err(database_error)?;
    tx.commit().await.map_err(database_error)?;
    Ok(Json(EmptySuccessBody::ok()))
}

#[utoipa::path(
    post,
    path = "/platform/staff/{staffId}/setup-link",
    operation_id = "createPlatformSetupLink",
    tag = crate::api::PLATFORM_TAG,
    summary = "Send a member of the Lumio staff a new set-up link",
    description = "Emails the person a new set-up link, which works once and for 24 hours. It is for an invitation that ended, a lost password and a lost phone. It needs the Owner role. The access of the person ends at once, and not when the link is used: the sessions, the password, the second factor, the recovery codes, the email codes, a sign-in that waits for its second step, a lock and the link before this one. The link is in no response. The email goes out after the answer, and one that does not arrive changes nothing here: call this again. At most 30 set-up links an hour go out for the whole service, those of `createPlatformStaff` included. Over that it answers 429 `E-100007` and changes nothing, so the person keeps the access they have. `deletePlatformStaff` ends an access at once and has no such limit. The last Owner who has finished the set-up answers 409 `E-700005`, because nobody would be left to send another link. The write is recorded in the log as `staff.send_setup_link`.",
    params(("staffId" = String, Path, format = "uuid", description = "The staff member.", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d01")),
    security(("platformSession" = [], "csrf" = [])),
    responses(
        (status = OK, description = "The staff member with the end of the new link, whose email is on its way.", body = PlatformStaffBody),
        (status = BAD_REQUEST, response = inline(InvalidQueryRequest)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(StaffWriteRefused)),
        (status = NOT_FOUND, response = inline(StaffMissing)),
        (status = CONFLICT, response = inline(LastOwnerRefused)),
        (status = TOO_MANY_REQUESTS, response = RateLimited),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn create_platform_setup_link(
    principal: PlatformPrincipal,
    console: Console,
    State(mailer): State<Mailer>,
    Path(staff_id): Path<String>,
) -> Result<Json<PlatformStaffBody>, Response> {
    principal.require_owner()?;
    let staff_id = path_uuid(&staff_id, "staffId")?;

    let tx = principal.begin_owner_write(&console.database).await?;
    let staff = find_locked(&tx, staff_id).await?;
    ensure_owner_left(&tx, staff_id).await?;
    ensure_link_left(&tx).await?;
    let to = Email::parse(&staff.email).ok_or_else(|| {
        tracing::error!(%staff_id, "the stored email of a staff member is not an address");
        ApiError::Internal
    })?;
    let link = setup_link::replace(&tx, staff_id)
        .await
        .map_err(setup_link_error)?;
    let staff = find(&tx, staff_id).await?.ok_or(ApiError::Internal)?;
    let details = json!({
        "staffId": staff_id.to_string(),
        "name": staff.name,
        "email": staff.email,
    });
    audit::record(
        &tx,
        principal.actor(),
        "staff.send_setup_link",
        Some(details),
    )
    .await
    .map_err(database_error)?;
    tx.commit().await.map_err(database_error)?;
    // After the commit, so the link works when it arrives.
    mailer.send(Message::PlatformSetup {
        to,
        token: link.token,
        console_origin: console.origin,
    });
    Ok(single(staff))
}
