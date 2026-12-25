// The roles of Lumio staff (`docs/contract/platform.md`). They belong to the Owner role: every
// handler starts with `require_owner`, and every write gets its transaction from
// `begin_owner_write`, whose lock lets one of them run at a time.

use axum::{Json, extract::Path, http::StatusCode, response::Response};
use sea_orm::{
    ActiveModelTrait, ConnectionTrait, EntityTrait, IntoActiveModel, QueryOrder, Set, prelude::Uuid,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use utoipa::{
    IntoParams, ToSchema,
    openapi::{
        Ref, Schema, Type,
        schema::{ArrayBuilder, SchemaType},
    },
};

use super::{ConsoleMissing, ReadRefused, principal::PlatformPrincipal};
use crate::{
    api::{
        create,
        envelope::{EmptySuccessBody, Meta, array_result, object_result, success_body},
        error::{
            ApiError, DatabaseUnavailable, Internal, InvalidBodyOrPathRequest, InvalidBodyRequest,
            InvalidQueryRequest, NotSignedIn, PayloadTooLarge, constraint, database_error,
            invalid_field, response_examples, response_type,
        },
        fields::{body_uuid, display_text, optional_text, path_uuid},
        json::ApiJson,
        paging::{Paging, sort_key},
        query::ApiQuery,
        subscription::utc_text,
    },
    audit::Changes,
    db::entity::platform_role,
    platform::{
        Console, audit,
        permission::{self, PlatformPermission},
    },
};

const NAME_MAX: usize = 60;
// The key from staff to role. It is `on delete restrict`, so the database refuses to delete a role
// that somebody has, also when they are given it while the delete runs.
const STAFF_ROLE_KEY: &str = "platform_staff_role_id_fkey";

/// A role of the Lumio staff: a name and the permissions that a person has through it.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct PlatformRole {
    /// Role id.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d02")
    )]
    id: String,
    /// The name of the role. No other role has it, ignoring letter case.
    #[schema(min_length = 1, max_length = 60, examples("Finance"))]
    name: String,
    /// True for the built-in Owner role, which cannot be changed or deleted.
    #[schema(examples(false))]
    is_owner: bool,
    #[schema(schema_with = role_permissions)]
    permissions: Vec<&'static str>,
    /// When the role was created.
    #[schema(format = DateTime, examples("2026-12-24T09:00:00.000Z"))]
    created_at: String,
}

// The derive drops the description and the example of a list of references, so the lists are built
// here.
fn permission_array(description: &'static str, nullable: bool) -> Schema {
    let types = if nullable {
        SchemaType::from_iter([Type::Array, Type::Null])
    } else {
        SchemaType::new(Type::Array)
    };
    ArrayBuilder::new()
        .schema_type(types)
        .items(Ref::from_schema_name(
            <PlatformPermission as ToSchema>::name(),
        ))
        .unique_items(true)
        .description(Some(description))
        .examples([json!(["invoices.view", "invoices.mark-paid"])])
        .into()
}

fn role_permissions() -> Schema {
    permission_array(
        "Every permission of the role, in the order of `PlatformPermission`. Empty for a role that sees the shops and nothing else. The Owner role lists all of them.",
        false,
    )
}

fn new_permissions() -> Schema {
    permission_array(
        "The permissions of the new role, none twice. Empty for a role that sees the shops and nothing else.",
        false,
    )
}

fn changed_permissions() -> Schema {
    permission_array(
        "The whole new list, none twice. It replaces the old one.",
        true,
    )
}

fn shown_permissions() -> Schema {
    permission_array(
        "The permissions of the role that the person saw when they made the change, in any order. When they are not those of the role any more, `permissions` is refused. Absent, the last change wins.",
        true,
    )
}

fn role_example() -> Value {
    json!({
        "id": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d02",
        "name": "Finance",
        "isOwner": false,
        "permissions": ["invoices.view", "invoices.mark-paid"],
        "createdAt": "2026-12-24T09:00:00.000Z",
    })
}

success_body!(
    pub(super) PlatformRoleBody,
    "Body of a successful response that returns one role of the Lumio staff.",
    PlatformRole,
    object_result(PlatformRole::name(), "The role.", role_example())
);

success_body!(
    pub(super) PlatformRoleListBody,
    "Body of a successful response that returns a page of the roles of the Lumio staff.",
    Vec<PlatformRole>,
    array_result(
        PlatformRole::name(),
        "The roles of the page.",
        json!([role_example()])
    )
);

/// Query of `listPlatformRoles`.
#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(rename_all = "camelCase")]
pub(super) struct PlatformRoleListQuery {
    /// The page, counted from 1. Default 1.
    #[param(minimum = 1, example = 1)]
    page: Option<u64>,
    /// How many roles a page holds, 1 to 200. Default 50.
    #[param(minimum = 1, maximum = 200, example = 50)]
    page_size: Option<u64>,
}

/// Request body of `createPlatformRole`.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct PlatformRoleCreate {
    /// Id of the new role, made by the client. A UUID in its 36-character form.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d02")
    )]
    id: String,
    /// The name of the new role. 1 to 60 characters, no blank at either end and no control character.
    #[schema(min_length = 1, max_length = 60, examples("Finance"))]
    name: String,
    #[schema(schema_with = new_permissions)]
    permissions: Vec<String>,
}

/// Request body of `updatePlatformRole`. A field that is absent or null stays as it is.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct PlatformRoleUpdate {
    /// The new name, with the rules of `name` in `createPlatformRole`.
    #[schema(min_length = 1, max_length = 60, examples("Finance"))]
    name: Option<String>,
    #[schema(schema_with = changed_permissions)]
    permissions: Option<Vec<String>>,
    #[schema(schema_with = shown_permissions)]
    shown_permissions: Option<Vec<String>>,
}

response_examples!(
    CreateRoleRefused,
    "A request from another site or without a matching CSRF token (`E-110007`), or a staff member who is not an Owner (`E-110011`).",
    [
        (
            "crossSite",
            "The request comes from another site.",
            ApiError::CrossSiteRequest
        ),
        (
            "notOwner",
            "The staff member is not an Owner.",
            ApiError::PermissionDenied
        ),
    ]
);

response_examples!(
    ChangeRoleRefused,
    "A request from another site or without a matching CSRF token (`E-110007`), a staff member who is not an Owner (`E-110011`), or the Owner role (`E-700010`).",
    [
        (
            "crossSite",
            "The request comes from another site.",
            ApiError::CrossSiteRequest
        ),
        (
            "notOwner",
            "The staff member is not an Owner.",
            ApiError::PermissionDenied
        ),
        (
            "ownerRole",
            "The role is the Owner role.",
            ApiError::PlatformRoleIsOwner
        ),
    ]
);

response_examples!(
    CreateRoleConflict,
    "A role with this name exists, ignoring letter case (`E-700008`), or the `id` belongs to a role with other values (`E-100009`).",
    [
        (
            "nameTaken",
            "Another role has this name.",
            ApiError::PlatformRoleNameTaken
        ),
        (
            "idConflict",
            "The `id` belongs to another role.",
            ApiError::IdConflict
        ),
    ]
);

response_examples!(
    UpdateRoleConflict,
    "Another role has this name, ignoring letter case (`E-700008`), or the role has other permissions than `shownPermissions` (`E-700018`).",
    [
        (
            "nameTaken",
            "Another role has this name.",
            ApiError::PlatformRoleNameTaken
        ),
        (
            "permissionsChanged",
            "Somebody else changed the permissions of the role.",
            ApiError::PlatformRolePermissionsChanged
        ),
    ]
);

response_type!(
    DeleteRoleConflict,
    ApiError::PlatformRoleInUse,
    "A staff member has the role (`E-700009`)."
);

response_examples!(
    RoleMissing,
    "The request is not on the host of the console, or the console is off (`E-100002`), or the role does not exist (`E-700007`).",
    [
        (
            "console",
            "The request is not on the host of the console.",
            ApiError::NotFound
        ),
        (
            "role",
            "The role does not exist.",
            ApiError::PlatformRoleNotFound
        ),
    ]
);

impl From<platform_role::Model> for PlatformRole {
    fn from(row: platform_role::Model) -> Self {
        Self {
            id: row.id.to_string(),
            name: row.name,
            is_owner: row.is_owner,
            permissions: permission::held(row.is_owner, &row.permissions),
            created_at: utc_text(row.created_at),
        }
    }
}

// A rule of the list that the name at `position` breaks.
fn bad_permission(position: usize, what: &str) -> Response {
    let field = format!("permissions.{position}");
    let message = format!("`{field}` {what}.");
    invalid_field(field, message)
}

// In the order of the permission list, so neither what is stored nor the hash of a create depends on
// the order of the request.
fn check_permissions(names: &[String]) -> Result<Vec<String>, Response> {
    for (position, name) in names.iter().enumerate() {
        if PlatformPermission::from_name(name).is_none() {
            return Err(bad_permission(position, "is not a permission"));
        }
        if names[..position].contains(name) {
            return Err(bad_permission(position, "is in the list already"));
        }
    }
    Ok(permission::held(false, names)
        .into_iter()
        .map(str::to_owned)
        .collect())
}

// The role that a change names. This is what keeps the Owner role as it is: the database would let
// its name and its permissions change.
async fn find_changeable(
    tx: &impl ConnectionTrait,
    id: Uuid,
) -> Result<platform_role::Model, ApiError> {
    let role = platform_role::Entity::find_by_id(id)
        .one(tx)
        .await
        .map_err(database_error)?
        .ok_or(ApiError::PlatformRoleNotFound)?;
    if role.is_owner {
        Err(ApiError::PlatformRoleIsOwner)
    } else {
        Ok(role)
    }
}

// What the log keeps of a role that is created or deleted.
fn log_details(role: &platform_role::Model) -> Value {
    json!({
        "roleId": role.id.to_string(),
        "name": role.name,
        "permissions": role.permissions,
    })
}

#[utoipa::path(
    get,
    path = "/platform/roles",
    operation_id = "listPlatformRoles",
    tag = crate::api::PLATFORM_TAG,
    summary = "List the roles of the Lumio staff",
    description = "Returns one page of the roles, the Owner role included, by name ignoring letter case and then by `id`. It needs the Owner role.",
    params(PlatformRoleListQuery),
    security(("platformSession" = [])),
    responses(
        (status = OK, description = "A page of roles.", body = PlatformRoleListBody),
        (status = BAD_REQUEST, response = inline(InvalidQueryRequest)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(ReadRefused)),
        (status = NOT_FOUND, response = inline(ConsoleMissing)),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn list_platform_roles(
    principal: PlatformPrincipal,
    console: Console,
    query: Result<ApiQuery<PlatformRoleListQuery>, Response>,
) -> Result<Json<PlatformRoleListBody>, Response> {
    principal.require_owner()?;
    let ApiQuery(query) = query?;
    let paging = Paging::new(query.page, query.page_size)?;
    let select = platform_role::Entity::find()
        .order_by_asc(sort_key(platform_role::Column::Name))
        .order_by_asc(platform_role::Column::Id);

    let tx = console.database.begin().await.map_err(database_error)?;
    let (rows, total) = paging.fetch(&tx, select).await?;
    tx.commit().await.map_err(database_error)?;
    Ok(Json(PlatformRoleListBody::new(
        rows.into_iter().map(PlatformRole::from).collect(),
        paging.meta(total),
    )))
}

#[utoipa::path(
    post,
    path = "/platform/roles",
    operation_id = "createPlatformRole",
    tag = crate::api::PLATFORM_TAG,
    summary = "Create a role for the Lumio staff",
    description = "Creates a role with the `id` the client made. It needs the Owner role. A permission that `PlatformPermission` does not list and one given twice answer 400 `E-100005` on its position, such as `permissions.1`. Managing staff and roles is not in that list, so no other role can do it. A `name` that another role has, ignoring letter case, answers 409 `E-700008`. A repeat of the same `id` with the same values, the permissions in any order, answers 200 with the stored role and changes nothing, and the same `id` with other values answers 409 `E-100009`. The write is recorded in the log as `role.create`.",
    request_body(
        content = PlatformRoleCreate,
        description = "The new role.",
        example = json!({
            "id": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d02",
            "name": "Finance",
            "permissions": ["invoices.view", "invoices.mark-paid"],
        }),
    ),
    security(("platformSession" = [], "csrf" = [])),
    responses(
        (status = CREATED, description = "The role is created.", body = PlatformRoleBody),
        (status = OK, description = "The `id` and the values repeat an earlier create, so the stored role is returned and nothing changed.", body = PlatformRoleBody),
        (status = BAD_REQUEST, response = inline(InvalidBodyRequest)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(CreateRoleRefused)),
        (status = NOT_FOUND, response = inline(ConsoleMissing)),
        (status = CONFLICT, response = inline(CreateRoleConflict)),
        (status = PAYLOAD_TOO_LARGE, response = PayloadTooLarge),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn create_platform_role(
    principal: PlatformPrincipal,
    console: Console,
    body: Result<ApiJson<PlatformRoleCreate>, Response>,
) -> Result<(StatusCode, Json<PlatformRoleBody>), Response> {
    principal.require_owner()?;
    let ApiJson(body) = body?;
    let id = body_uuid(&body.id, "id")?;
    let name = display_text(body.name, "name", NAME_MAX)?;
    let permissions = check_permissions(&body.permissions)?;
    let hash = create::hash(&json!({"name": name, "permissions": permissions}));

    let tx = principal.begin_owner_write(&console.database).await?;
    // Nobody else writes a role now, so an `id` that is free here stays free until the insert.
    let stored = platform_role::Entity::find_by_id(id)
        .one(&tx)
        .await
        .map_err(database_error)?;
    let (status, role) = match stored {
        Some(role) if role.create_hash.as_ref() == Some(&hash) => (StatusCode::OK, role),
        Some(_) => return Err(ApiError::IdConflict.into()),
        None => {
            let role = platform_role::ActiveModel {
                id: Set(id),
                name: Set(name),
                permissions: Set(permissions),
                create_hash: Set(Some(hash)),
                ..Default::default()
            }
            .insert(&tx)
            .await
            .map_err(|error| create::name_taken(error, ApiError::PlatformRoleNameTaken))?;
            audit::record(
                &tx,
                principal.actor(),
                "role.create",
                Some(log_details(&role)),
            )
            .await
            .map_err(database_error)?;
            (StatusCode::CREATED, role)
        }
    };
    tx.commit().await.map_err(database_error)?;
    Ok((
        status,
        Json(PlatformRoleBody::new(role.into(), Meta::default())),
    ))
}

#[utoipa::path(
    patch,
    path = "/platform/roles/{roleId}",
    operation_id = "updatePlatformRole",
    tag = crate::api::PLATFORM_TAG,
    summary = "Change a role of the Lumio staff",
    description = "Changes the fields that the body names and leaves the others. It needs the Owner role. Everyone with the role gets the change at their next request. The Owner role answers 403 `E-700010`. A name in `permissions` that `PlatformPermission` does not list, and one given twice there, are refused as in `createPlatformRole`. A `name` that another role has, ignoring letter case, answers 409 `E-700008`. When `permissions` would change the role and `shownPermissions` is not the list that it has now, somebody else changed the role in between: the answer is 409 `E-700018` and nothing is written, so the console reads the role again and asks the person. A body that changes nothing, a list with the same permissions in another order included, writes nothing and records nothing. The write is recorded in the log as `role.update`, with the changed fields only.",
    params(("roleId" = String, Path, format = "uuid", description = "The role.", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d02")),
    request_body(
        content = PlatformRoleUpdate,
        description = "The fields to change.",
        example = json!({
            "name": "Finance",
            "permissions": ["invoices.view", "audit.view"],
            "shownPermissions": ["invoices.view", "invoices.mark-paid"],
        }),
    ),
    security(("platformSession" = [], "csrf" = [])),
    responses(
        (status = OK, description = "The role after the change.", body = PlatformRoleBody),
        (status = BAD_REQUEST, response = inline(InvalidBodyOrPathRequest)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(ChangeRoleRefused)),
        (status = NOT_FOUND, response = inline(RoleMissing)),
        (status = CONFLICT, response = inline(UpdateRoleConflict)),
        (status = PAYLOAD_TOO_LARGE, response = PayloadTooLarge),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn update_platform_role(
    principal: PlatformPrincipal,
    console: Console,
    Path(role_id): Path<String>,
    body: Result<ApiJson<PlatformRoleUpdate>, Response>,
) -> Result<Json<PlatformRoleBody>, Response> {
    principal.require_owner()?;
    let role_id = path_uuid(&role_id, "roleId")?;
    let ApiJson(body) = body?;
    let name = optional_text(body.name, "name", NAME_MAX)?;
    let permissions = body
        .permissions
        .map(|names| check_permissions(&names))
        .transpose()?;

    let tx = principal.begin_owner_write(&console.database).await?;
    let mut role = find_changeable(&tx, role_id).await?;
    let mut changes = Changes::default();
    let mut changed = role.clone().into_active_model();
    if let Some(name) = name.filter(|name| *name != role.name) {
        changes.record("name", role.name.clone(), name.clone());
        changed.name = Set(name);
    }
    if let Some(permissions) = permissions.filter(|list| *list != role.permissions) {
        // Checked only for a change, so a repeat after a lost answer succeeds.
        if let Some(shown) = body.shown_permissions
            && permission::held(false, &shown) != permission::held(false, &role.permissions)
        {
            return Err(ApiError::PlatformRolePermissionsChanged.into());
        }
        changes.record("permissions", role.permissions.clone(), permissions.clone());
        changed.permissions = Set(permissions);
    }
    if !changes.is_empty() {
        let (before, after) = changes.into_before_and_after();
        // The name people knew the role by. A new one is in `after`.
        let details = json!({
            "roleId": role_id.to_string(),
            "name": role.name,
            "before": before,
            "after": after,
        });
        role = changed
            .update(&tx)
            .await
            .map_err(|error| create::name_taken(error, ApiError::PlatformRoleNameTaken))?;
        audit::record(&tx, principal.actor(), "role.update", Some(details))
            .await
            .map_err(database_error)?;
    }
    tx.commit().await.map_err(database_error)?;
    Ok(Json(PlatformRoleBody::new(role.into(), Meta::default())))
}

#[utoipa::path(
    delete,
    path = "/platform/roles/{roleId}",
    operation_id = "deletePlatformRole",
    tag = crate::api::PLATFORM_TAG,
    summary = "Delete a role of the Lumio staff that nobody has",
    description = "Deletes a role. It needs the Owner role. The Owner role itself answers 403 `E-700010`. A role that a staff member has answers 409 `E-700009`, so an Owner gives those staff another role first. The database refuses the delete, so a role that is given to somebody at the same moment stays too. The write is recorded in the log as `role.delete`.",
    params(("roleId" = String, Path, format = "uuid", description = "The role.", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d02")),
    security(("platformSession" = [], "csrf" = [])),
    responses(
        (status = OK, description = "The role is deleted.", body = EmptySuccessBody, example = EmptySuccessBody::ok),
        (status = BAD_REQUEST, response = inline(InvalidQueryRequest)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(ChangeRoleRefused)),
        (status = NOT_FOUND, response = inline(RoleMissing)),
        (status = CONFLICT, response = inline(DeleteRoleConflict)),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn delete_platform_role(
    principal: PlatformPrincipal,
    console: Console,
    Path(role_id): Path<String>,
) -> Result<Json<EmptySuccessBody>, Response> {
    principal.require_owner()?;
    let role_id = path_uuid(&role_id, "roleId")?;

    let tx = principal.begin_owner_write(&console.database).await?;
    let role = find_changeable(&tx, role_id).await?;
    platform_role::Entity::delete_by_id(role_id)
        .exec(&tx)
        .await
        .map_err(|error| {
            if constraint(&error).as_deref() == Some(STAFF_ROLE_KEY) {
                ApiError::PlatformRoleInUse
            } else {
                database_error(error)
            }
        })?;
    audit::record(
        &tx,
        principal.actor(),
        "role.delete",
        Some(log_details(&role)),
    )
    .await
    .map_err(database_error)?;
    tx.commit().await.map_err(database_error)?;
    Ok(Json(EmptySuccessBody::ok()))
}
