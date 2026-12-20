use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
    response::Response,
};
use sea_orm::{
    ActiveModelTrait, DbErr, EntityTrait, IntoActiveModel, QuerySelect, Set, SqlErr, prelude::Uuid,
    sea_query::LockType,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use utoipa::{
    IntoParams, ToSchema,
    openapi::{
        Ref, Schema, Type,
        schema::{AllOfBuilder, ArrayBuilder, SchemaType},
    },
};

use super::{
    create::{self, CreateHash, Created},
    envelope::{EmptySuccessBody, Meta, array_result, object_result, success_body},
    error::{
        ApiError, DatabaseUnavailable, Internal, InvalidBodyRequest, InvalidQueryRequest,
        NotSignedIn, PayloadTooLarge, PermissionRefused, constraint, database_error, invalid_field,
        response_examples, response_type,
    },
    fields::{body_uuid, display_text, path_uuid},
    json::ApiJson,
    paging::{Paging, Sort},
    principal::Principal,
    query::ApiQuery,
    read_only::ensure_writable,
    subscription::utc_text,
    sync::change::{SyncChangeAction, stamp_role},
};
use crate::{
    audit::{self, Actor, Changes},
    db::{Database, TenantTx, entity::role},
    permission::{self, Permission},
};

const NAME_MAX: usize = 60;
// The key from staff to role. It is `on delete restrict`, so the delete fails at once while a
// profile holds the role, an assignment that commits during the delete included.
pub(super) const STAFF_ROLE_KEY: &str = "staff_tenant_id_role_id_fkey";

/// A permission of the tenant's roles, as `listPermissions` returns it.
#[derive(Serialize, ToSchema)]
pub(super) struct PermissionInfo {
    #[schema(schema_with = permission_code)]
    code: &'static str,
    /// The part of `code` before the dot.
    #[schema(examples("sales"))]
    area: &'static str,
    /// One English sentence on what the permission allows.
    #[schema(examples(
        "Type a discount amount or percent. Preset discounts need no permission beyond `sales.sell`."
    ))]
    description: &'static str,
}

// The three schemas below refer to the one `Permission` enum. The derive drops the description and
// the example of a property that has such a reference, so they are built here.
fn permission_code() -> Schema {
    AllOfBuilder::new()
        .item(Ref::from_schema_name(<Permission as ToSchema>::name()))
        .schema_type(Type::String)
        .description(Some("The permission name, `<area>.<action>`."))
        .examples(["sales.manual-discount"])
        .into()
}

fn permission_array(description: &'static str, nullable: bool) -> Schema {
    let types = if nullable {
        SchemaType::from_iter([Type::Array, Type::Null])
    } else {
        SchemaType::new(Type::Array)
    };
    ArrayBuilder::new()
        .schema_type(types)
        .items(Ref::from_schema_name(<Permission as ToSchema>::name()))
        .description(Some(description))
        .examples([json!(["sales.sell", "shifts.open"])])
        .into()
}

fn role_permissions() -> Schema {
    permission_array(
        "The permissions of the role. The Owner role always lists all of them.",
        false,
    )
}

fn new_permissions() -> Schema {
    permission_array(
        "The whole new list, which replaces the old one. No value twice, and never `roles.manage`.",
        true,
    )
}

fn permission_example() -> serde_json::Value {
    json!({
        "code": "sales.manual-discount",
        "area": "sales",
        "description": Permission::SalesManualDiscount.description(),
    })
}

success_body!(
    pub(super) PermissionListBody,
    "Body of a successful response that returns a page of permissions.",
    Vec<PermissionInfo>,
    array_result(
        PermissionInfo::name(),
        "The permissions of the page.",
        json!([permission_example()])
    )
);

/// A role of the tenant: a name and a list of permissions that a person holds through it.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct Role {
    /// Role id.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8cb1")
    )]
    id: String,
    /// Label of the role. Unique in the tenant ignoring letter case.
    #[schema(min_length = 1, max_length = 60, examples("Cashier"))]
    name: String,
    /// True for the Owner role, which cannot be edited or deleted.
    #[schema(examples(false))]
    is_owner: bool,
    #[schema(schema_with = role_permissions)]
    permissions: Vec<String>,
    /// Goes up by one each time `name` or `permissions` change. A device compares it to its copy.
    #[schema(minimum = 1, examples(1))]
    version: i32,
    /// When the role was created.
    #[schema(format = DateTime, examples("2026-12-19T09:00:00.000Z"))]
    created_at: String,
    /// When the role last changed.
    #[schema(format = DateTime, examples("2026-12-19T09:00:00.000Z"))]
    updated_at: String,
}

fn role_example() -> serde_json::Value {
    json!({
        "id": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8cb1",
        "name": "Cashier",
        "isOwner": false,
        "permissions": ["sales.sell", "shifts.open"],
        "version": 1,
        "createdAt": "2026-12-19T09:00:00.000Z",
        "updatedAt": "2026-12-19T09:00:00.000Z",
    })
}

success_body!(
    pub(super) RoleBody,
    "Body of a successful response that returns one role.",
    Role,
    object_result(Role::name(), "The role.", role_example())
);

success_body!(
    pub(super) RoleListBody,
    "Body of a successful response that returns a page of roles.",
    Vec<Role>,
    array_result(Role::name(), "The roles of the page.", json!([role_example()]))
);

/// Request body of `createRole`.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct RoleCreate {
    /// Id of the new role, made by the client. A UUID in its 36-character form.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8cb2")
    )]
    id: String,
    /// Name of the new role. 1 to 60 characters, no blank at either end and no control character.
    #[schema(min_length = 1, max_length = 60, examples("Senior cashier"))]
    name: String,
    /// The role to copy the permissions from, one of the tenant. `roles.manage` is never copied.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8cb1")
    )]
    source_role_id: String,
}

/// Request body of `updateRole`. A field that is absent or null stays as it is.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct RoleUpdate {
    /// New name, with the rules of `name` in `createRole`.
    #[schema(min_length = 1, max_length = 60, examples("Senior cashier"))]
    name: Option<String>,
    #[schema(schema_with = new_permissions)]
    permissions: Option<Vec<String>>,
}

/// Query of `listPermissions`.
#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(rename_all = "camelCase")]
pub(super) struct PermissionListQuery {
    /// The page, counted from 1. Default 1.
    #[param(minimum = 1, example = 1)]
    page: Option<u64>,
    /// How many permissions a page holds, 1 to 200. Default 50.
    #[param(minimum = 1, maximum = 200, example = 50)]
    page_size: Option<u64>,
}

/// Query of `listRoles`.
#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(rename_all = "camelCase")]
pub(super) struct RoleListQuery {
    /// The page, counted from 1. Default 1.
    #[param(minimum = 1, example = 1)]
    page: Option<u64>,
    /// How many roles a page holds, 1 to 200. Default 50.
    #[param(minimum = 1, maximum = 200, example = 50)]
    page_size: Option<u64>,
    /// `name` or `createdAt`, with `-` in front for descending order. Default `name`. Roles with the same value come in the order of `id`.
    #[param(example = "name")]
    sort: Option<String>,
}

response_examples!(
    CreateRoleConflict,
    "A role with this name exists (`E-130002`), or the `id` belongs to a role with other values (`E-100009`).",
    [
        (
            "nameTaken",
            "Another role has this name.",
            ApiError::RoleNameTaken
        ),
        (
            "idConflict",
            "The `id` belongs to another role.",
            ApiError::IdConflict
        ),
    ]
);

response_examples!(
    CreateRoleRefused,
    "A request from another site or without a matching CSRF token (`E-110007`), a user who lacks the permission the operation needs (`E-110011`), a tenant whose subscription is read-only (`E-100010`), or a source role that has a permission the user lacks (`E-130005`).",
    [
        (
            "crossSite",
            "The request comes from another site.",
            ApiError::CrossSiteRequest
        ),
        (
            "permission",
            "The user lacks the permission.",
            ApiError::PermissionDenied
        ),
        (
            "readOnly",
            "The tenant is read-only.",
            ApiError::TenantReadOnly
        ),
        (
            "exceedsOwn",
            "The source role has a permission the user lacks.",
            ApiError::RoleExceedsOwnPermissions
        ),
    ]
);

response_type!(
    UpdateRoleConflict,
    ApiError::RoleNameTaken,
    "Another role has this name, ignoring letter case (`E-130002`)."
);

response_type!(
    DeleteRoleConflict,
    ApiError::RoleInUse,
    "A staff profile holds the role (`E-130004`)."
);

response_type!(
    RoleMissing,
    ApiError::RoleNotFound,
    "The role does not exist, or belongs to another tenant (`E-130003`). For `createRole` it is the source role."
);

response_examples!(
    UpdateRoleRefused,
    "A request from another site or without a matching CSRF token (`E-110007`), a user who lacks the permission the operation needs (`E-110011`), a tenant whose subscription is read-only (`E-100010`), the Owner role (`E-130001`), or a list that gives the role a permission the user lacks (`E-130005`).",
    [
        (
            "crossSite",
            "The request comes from another site.",
            ApiError::CrossSiteRequest
        ),
        (
            "permission",
            "The user lacks the permission.",
            ApiError::PermissionDenied
        ),
        (
            "readOnly",
            "The tenant is read-only.",
            ApiError::TenantReadOnly
        ),
        (
            "ownerRole",
            "The role is the Owner role.",
            ApiError::RoleIsOwner
        ),
        (
            "exceedsOwn",
            "The list adds a permission the user lacks.",
            ApiError::RoleExceedsOwnPermissions
        ),
    ]
);

response_examples!(
    DeleteRoleRefused,
    "A request from another site or without a matching CSRF token (`E-110007`), a user who lacks the permission the operation needs (`E-110011`), a tenant whose subscription is read-only (`E-100010`), or the Owner role (`E-130001`).",
    [
        (
            "crossSite",
            "The request comes from another site.",
            ApiError::CrossSiteRequest
        ),
        (
            "permission",
            "The user lacks the permission.",
            ApiError::PermissionDenied
        ),
        (
            "readOnly",
            "The tenant is read-only.",
            ApiError::TenantReadOnly
        ),
        (
            "ownerRole",
            "The role is the Owner role.",
            ApiError::RoleIsOwner
        ),
    ]
);

response_examples!(
    UpdateRoleInvalid,
    "The body is not valid JSON, does not match the schema, or breaks a rule of one field (`E-100005`, which names the field), a path parameter is malformed (`E-100008`), or the list holds `roles.manage` (`E-130008`, on `permissions.<n>`).",
    [
        ("invalidBody", "The body is refused.", ApiError::InvalidBody),
        (
            "invalidPath",
            "A path parameter is malformed.",
            ApiError::InvalidQuery
        ),
        (
            "permissionForbidden",
            "The list holds `roles.manage`.",
            ApiError::RolePermissionForbidden
        ),
    ]
);

// A role insert or update that the unique index on the lowercase name refuses. The primary key is
// never the cause: an insert names it as its conflict target, and an update never changes it.
fn write_error(error: DbErr) -> ApiError {
    match error.sql_err() {
        Some(SqlErr::UniqueConstraintViolation(_)) => ApiError::RoleNameTaken,
        _ => database_error(error),
    }
}

impl CreateHash for role::Model {
    fn create_hash(&self) -> Option<&[u8]> {
        self.create_hash.as_deref()
    }

    fn insert_error(error: DbErr) -> ApiError {
        write_error(error)
    }
}

// The Owner role holds every permission, even one added after its list was stored.
pub(super) fn held(row: &role::Model) -> Vec<String> {
    if row.is_owner {
        permission::all_names()
    } else {
        row.permissions.clone()
    }
}

impl From<role::Model> for Role {
    fn from(row: role::Model) -> Self {
        Self {
            id: row.id.to_string(),
            permissions: held(&row),
            name: row.name,
            is_owner: row.is_owner,
            version: row.version,
            created_at: utc_text(row.created_at),
            updated_at: utc_text(row.updated_at),
        }
    }
}

/// The role `id` of the tenant. Another tenant's role is not found, because row-level security
/// hides it from the transaction. A write locks the row until it commits, so two writes of one
/// role run one after the other and the second sees what the first wrote. `NO KEY UPDATE` leaves
/// the inserts of staff that point at the role alone.
async fn find(tx: &TenantTx, id: Uuid, lock: bool) -> Result<role::Model, ApiError> {
    let mut select = role::Entity::find_by_id((tx.tenant_id(), id));
    if lock {
        select = select.lock(LockType::NoKeyUpdate);
    }
    select
        .one(tx)
        .await
        .map_err(database_error)?
        .ok_or(ApiError::RoleNotFound)
}

#[utoipa::path(
    get,
    path = "/permissions",
    operation_id = "listPermissions",
    tag = super::ROLES_TAG,
    summary = "List the permissions",
    description = "Returns one page of every permission that Lumio defines, in a fixed order, so a client can show the choices of a role. It needs `roles.view`.",
    params(PermissionListQuery),
    security(("session" = [])),
    responses(
        (status = OK, description = "A page of permissions.", body = PermissionListBody),
        (status = BAD_REQUEST, response = inline(InvalidQueryRequest)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(PermissionRefused)),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn list_permissions(
    principal: Principal,
    query: Result<ApiQuery<PermissionListQuery>, Response>,
) -> Result<Json<PermissionListBody>, Response> {
    principal.require(Permission::RolesView)?;
    let ApiQuery(query) = query?;
    let paging = Paging::new(query.page, query.page_size)?;
    let (page, total) = paging.slice(&permission::ALL);
    let permissions = page
        .iter()
        .map(|permission| PermissionInfo {
            code: permission.name(),
            area: permission.area(),
            description: permission.description(),
        })
        .collect();
    Ok(Json(PermissionListBody::new(
        permissions,
        paging.meta(total),
    )))
}

#[utoipa::path(
    get,
    path = "/roles",
    operation_id = "listRoles",
    tag = super::ROLES_TAG,
    summary = "List the roles",
    description = "Returns one page of the roles of the tenant. It needs `roles.view`. The order is `sort`, then `id`.",
    params(RoleListQuery),
    security(("session" = [])),
    responses(
        (status = OK, description = "A page of roles.", body = RoleListBody),
        (status = BAD_REQUEST, response = inline(InvalidQueryRequest)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(PermissionRefused)),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn list_roles(
    principal: Principal,
    State(database): State<Database>,
    query: Result<ApiQuery<RoleListQuery>, Response>,
) -> Result<Json<RoleListBody>, Response> {
    principal.require(Permission::RolesView)?;
    let ApiQuery(query) = query?;
    let paging = Paging::new(query.page, query.page_size)?;
    let sort = Sort::parse(query.sort.as_deref())?;
    let select = sort.apply(
        role::Entity::find(),
        role::Column::Name,
        role::Column::CreatedAt,
        role::Column::Id,
    );

    let tx = TenantTx::begin(&database, principal.session.tenant_id)
        .await
        .map_err(database_error)?;
    let (rows, total) = paging.fetch(&tx, select).await?;
    tx.commit().await.map_err(database_error)?;
    Ok(Json(RoleListBody::new(
        rows.into_iter().map(Role::from).collect(),
        paging.meta(total),
    )))
}

#[utoipa::path(
    get,
    path = "/roles/{roleId}",
    operation_id = "getRole",
    tag = super::ROLES_TAG,
    summary = "Get a role",
    description = "Returns one role. It needs `roles.view`. A role that does not exist, or belongs to another tenant, answers 404 `E-130003`.",
    params(("roleId" = String, Path, format = "uuid", description = "The role.", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8cb1")),
    security(("session" = [])),
    responses(
        (status = OK, description = "The role.", body = RoleBody),
        (status = BAD_REQUEST, response = inline(InvalidQueryRequest)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(PermissionRefused)),
        (status = NOT_FOUND, response = inline(RoleMissing)),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn get_role(
    principal: Principal,
    State(database): State<Database>,
    Path(role_id): Path<String>,
) -> Result<Json<RoleBody>, Response> {
    principal.require(Permission::RolesView)?;
    let role_id = path_uuid(&role_id, "roleId")?;
    let tx = TenantTx::begin(&database, principal.session.tenant_id)
        .await
        .map_err(database_error)?;
    let row = find(&tx, role_id, false).await?;
    tx.commit().await.map_err(database_error)?;
    Ok(Json(RoleBody::new(row.into(), Meta::default())))
}

#[utoipa::path(
    post,
    path = "/roles",
    operation_id = "createRole",
    tag = super::ROLES_TAG,
    summary = "Create a role as a copy of another",
    description = "Creates a role with the `id` the client made, as a copy of the permissions of `sourceRoleId`, with version 1. The Owner role can be the source. `roles.manage` is never copied, so a copy of the Owner role lacks it. It needs `roles.manage`. A source role with a permission that the user lacks answers 403 `E-130005`, because the copy would give it. A source role that is not one of the tenant answers 404 `E-130003`. A tenant in `read_only` gets 403 `E-100010`. A name that another role has, ignoring letter case, answers 409 `E-130002`. A repeat of the same `id` with the same values answers 200 with the stored role and changes nothing, and the same `id` with other values answers 409 `E-100009`. The write is recorded as `role.create`.",
    request_body(
        content = RoleCreate,
        description = "The new role and the role to copy.",
        example = json!({
            "id": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8cb2",
            "name": "Senior cashier",
            "sourceRoleId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8cb1",
        }),
    ),
    security(("session" = [], "csrf" = [])),
    responses(
        (status = CREATED, description = "The role is created.", body = RoleBody),
        (status = OK, description = "The `id` and the values repeat an earlier create, so the stored role is returned and nothing changed.", body = RoleBody),
        (status = BAD_REQUEST, response = inline(InvalidBodyRequest)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(CreateRoleRefused)),
        (status = NOT_FOUND, response = inline(RoleMissing)),
        (status = CONFLICT, response = inline(CreateRoleConflict)),
        (status = PAYLOAD_TOO_LARGE, response = PayloadTooLarge),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn create_role(
    principal: Principal,
    State(database): State<Database>,
    body: Result<ApiJson<RoleCreate>, Response>,
) -> Result<(StatusCode, Json<RoleBody>), Response> {
    principal.require(Permission::RolesManage)?;
    let ApiJson(body) = body?;
    let id = body_uuid(&body.id, "id")?;
    let source_id = body_uuid(&body.source_role_id, "sourceRoleId")?;
    let name = display_text(body.name, "name", NAME_MAX)?;

    let tx = TenantTx::begin(&database, principal.session.tenant_id)
        .await
        .map_err(database_error)?;
    ensure_writable(&tx).await?;
    let source = find(&tx, source_id, false).await?;
    let permissions: Vec<String> = held(&source)
        .into_iter()
        .filter(|name| name != Permission::RolesManage.name())
        .collect();
    if permission::exceeds(&permissions, &principal.session.permissions) {
        return Err(ApiError::RoleExceedsOwnPermissions.into());
    }
    let values = json!({"name": name, "sourceRoleId": source_id.to_string()});
    let hash = create::hash(&values);
    let row = role::ActiveModel {
        tenant_id: Set(tx.tenant_id()),
        id: Set(id),
        name: Set(name.clone()),
        permissions: Set(permissions.clone()),
        create_hash: Set(Some(hash.clone())),
        ..Default::default()
    };
    let created = create::insert::<role::Entity>(&tx, id, row, &hash).await?;
    let status = match &created {
        Created::New(_) => {
            audit::record(
                &tx,
                Actor::Staff(principal.session.staff_id),
                "role.create",
                "role",
                id,
                None,
                Some(json!({
                    "name": name,
                    "sourceRoleId": source_id.to_string(),
                    "permissions": permissions,
                })),
            )
            .await
            .map_err(database_error)?;
            stamp_role(&tx, id, SyncChangeAction::Upsert)
                .await
                .map_err(database_error)?;
            StatusCode::CREATED
        }
        Created::Repeat(_) => StatusCode::OK,
    };
    tx.commit().await.map_err(database_error)?;
    Ok((
        status,
        Json(RoleBody::new(created.into_row().into(), Meta::default())),
    ))
}

// The values of an update request, checked. A field that is `None` is not in the request.
struct RoleChange {
    name: Option<String>,
    permissions: Option<Vec<Permission>>,
}

// A rule of the list that the entry at `position` breaks.
fn bad_permission(position: usize, what: &str) -> Response {
    let field = format!("permissions.{position}");
    let message = format!("`{field}` {what}.");
    invalid_field(field, message)
}

impl RoleUpdate {
    fn check(self) -> Result<RoleChange, Response> {
        let name = self
            .name
            .map(|name| display_text(name, "name", NAME_MAX))
            .transpose()?;
        let permissions = self
            .permissions
            .map(|names| {
                let mut list: Vec<Permission> = Vec::with_capacity(names.len());
                for (position, name) in names.iter().enumerate() {
                    let permission = Permission::from_name(name)
                        .ok_or_else(|| bad_permission(position, "is not a permission"))?;
                    if list.contains(&permission) {
                        return Err(bad_permission(position, "is in the list already"));
                    }
                    list.push(permission);
                }
                Ok(list)
            })
            .transpose()?;
        Ok(RoleChange { name, permissions })
    }
}

#[utoipa::path(
    patch,
    path = "/roles/{roleId}",
    operation_id = "updateRole",
    tag = super::ROLES_TAG,
    summary = "Change the name or the permissions of a role",
    description = "Changes the fields that the body names and leaves the others. It needs `roles.manage`. The Owner role answers 403 `E-130001`. A list that holds `roles.manage` is refused as 400 `E-130008` on its position, because only the Owner role holds it. A list that adds a permission the user lacks answers 403 `E-130005`. A permission name that Lumio does not define, or a name twice, is refused as `E-100005` on its position. A name that another role has, ignoring letter case, answers 409 `E-130002`. `version` goes up by one when `name` or `permissions` change. A body that changes nothing, a list with the same permissions in another order included, writes nothing and records no audit entry. A signed-in user gets a change at the next request, and a device at its next sync. The write is recorded as `role.update`, with the changed fields only.",
    params(("roleId" = String, Path, format = "uuid", description = "The role.", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8cb1")),
    request_body(
        content = RoleUpdate,
        description = "The fields to change.",
        example = json!({"name": "Senior cashier", "permissions": ["sales.sell", "sales.manual-discount"]}),
    ),
    security(("session" = [], "csrf" = [])),
    responses(
        (status = OK, description = "The role after the change.", body = RoleBody),
        (status = BAD_REQUEST, response = inline(UpdateRoleInvalid)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(UpdateRoleRefused)),
        (status = NOT_FOUND, response = inline(RoleMissing)),
        (status = CONFLICT, response = inline(UpdateRoleConflict)),
        (status = PAYLOAD_TOO_LARGE, response = PayloadTooLarge),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn update_role(
    principal: Principal,
    State(database): State<Database>,
    Path(role_id): Path<String>,
    body: Result<ApiJson<RoleUpdate>, Response>,
) -> Result<Json<RoleBody>, Response> {
    principal.require(Permission::RolesManage)?;
    let ApiJson(body) = body?;
    let role_id = path_uuid(&role_id, "roleId")?;
    let change = body.check()?;

    let tx = TenantTx::begin(&database, principal.session.tenant_id)
        .await
        .map_err(database_error)?;
    ensure_writable(&tx).await?;
    let row = find(&tx, role_id, true).await?;
    if row.is_owner {
        return Err(ApiError::RoleIsOwner.into());
    }

    let mut changes = Changes::default();
    let mut active = row.clone().into_active_model();
    if let Some(name) = change.name.filter(|name| *name != row.name) {
        changes.record("name", row.name.clone(), name.clone());
        active.name = Set(name);
    }
    if let Some(list) = change.permissions {
        if let Some(position) = list.iter().position(|p| *p == Permission::RolesManage) {
            return Err(ApiError::RolePermissionForbidden
                .into_response_in_field(format!("permissions.{position}")));
        }
        // In the order of the permission list, so the stored order never depends on the request.
        let wanted: Vec<String> = permission::ALL
            .into_iter()
            .filter(|permission| list.contains(permission))
            .map(|permission| permission.name().to_owned())
            .collect();
        let added: Vec<String> = wanted
            .iter()
            .filter(|name| !row.permissions.contains(name))
            .cloned()
            .collect();
        if permission::exceeds(&added, &principal.session.permissions) {
            return Err(ApiError::RoleExceedsOwnPermissions.into());
        }
        if !added.is_empty() || wanted.len() != row.permissions.len() {
            changes.record("permissions", row.permissions.clone(), wanted.clone());
            active.permissions = Set(wanted);
        }
    }

    let row = if changes.is_empty() {
        row
    } else {
        active.version = Set(row.version + 1);
        let updated = active.update(&tx).await.map_err(write_error)?;
        changes
            .write(
                &tx,
                Actor::Staff(principal.session.staff_id),
                "role.update",
                "role",
                role_id,
            )
            .await
            .map_err(database_error)?;
        stamp_role(&tx, role_id, SyncChangeAction::Upsert)
            .await
            .map_err(database_error)?;
        updated
    };
    tx.commit().await.map_err(database_error)?;
    Ok(Json(RoleBody::new(row.into(), Meta::default())))
}

#[utoipa::path(
    delete,
    path = "/roles/{roleId}",
    operation_id = "deleteRole",
    tag = super::ROLES_TAG,
    summary = "Delete a role that nobody holds",
    description = "Deletes a role. It needs `roles.manage`. The Owner role answers 403 `E-130001`. A role that a staff profile holds answers 409 `E-130004`, so the caller changes the role of those staff first. The database refuses the delete while a profile holds the role, so an assignment made at the same time cannot slip past. A deleted role reaches devices as a tombstone in the sync pull. The write is recorded as `role.delete`.",
    params(("roleId" = String, Path, format = "uuid", description = "The role.", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8cb1")),
    security(("session" = [], "csrf" = [])),
    responses(
        (status = OK, description = "The role is deleted.", body = EmptySuccessBody, example = EmptySuccessBody::ok),
        (status = BAD_REQUEST, response = inline(InvalidQueryRequest)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(DeleteRoleRefused)),
        (status = NOT_FOUND, response = inline(RoleMissing)),
        (status = CONFLICT, response = inline(DeleteRoleConflict)),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn delete_role(
    principal: Principal,
    State(database): State<Database>,
    Path(role_id): Path<String>,
) -> Result<Json<EmptySuccessBody>, Response> {
    principal.require(Permission::RolesManage)?;
    let role_id = path_uuid(&role_id, "roleId")?;

    let tx = TenantTx::begin(&database, principal.session.tenant_id)
        .await
        .map_err(database_error)?;
    ensure_writable(&tx).await?;
    let row = find(&tx, role_id, true).await?;
    if row.is_owner {
        return Err(ApiError::RoleIsOwner.into());
    }
    role::Entity::delete_by_id((tx.tenant_id(), role_id))
        .exec(&tx)
        .await
        .map_err(|error| {
            if constraint(&error).as_deref() == Some(STAFF_ROLE_KEY) {
                ApiError::RoleInUse
            } else {
                database_error(error)
            }
        })?;
    audit::record(
        &tx,
        Actor::Staff(principal.session.staff_id),
        "role.delete",
        "role",
        role_id,
        Some(json!({"name": row.name, "permissions": row.permissions})),
        None,
    )
    .await
    .map_err(database_error)?;
    stamp_role(&tx, role_id, SyncChangeAction::Delete)
        .await
        .map_err(database_error)?;
    tx.commit().await.map_err(database_error)?;
    Ok(Json(EmptySuccessBody::ok()))
}
