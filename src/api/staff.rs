mod guard;
pub(super) mod invitations;
pub(super) mod pin;
pub(in crate::api) mod scope;

use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
    response::Response,
};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DbErr, EntityTrait, IntoActiveModel, QueryFilter, Set,
    prelude::{Expr, TimeDateTimeWithTimeZone, Uuid},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use utoipa::{
    IntoParams, ToSchema,
    openapi::{
        ObjectBuilder, Schema, Type,
        schema::{ArrayBuilder, SchemaFormat, SchemaType},
    },
};

use super::{
    create::{self, CreateHash, Created},
    devices::enrolment_code,
    envelope::{EmptySuccessBody, Meta, array_result, object_result, success_body},
    error::{
        ApiError, DatabaseUnavailable, Internal, InvalidBodyOrPathRequest, InvalidBodyRequest,
        InvalidQueryRequest, NotSignedIn, PayloadTooLarge, StaffReadRefused, constraint,
        database_error, invalid_field, invalid_query, response_examples, response_type, sqlstate,
    },
    fields::{body_uuid, display_text, path_uuid, text_param, uuid},
    items::{SEARCH_MAX, contains_pattern},
    json::ApiJson,
    paging::{Paging, Sort},
    principal::{Principal, StaffPrincipal},
    query::ApiQuery,
    read_only::ensure_writable,
    roles::STAFF_ROLE_KEY,
    subscription::utc_text,
    sync::change::{Reach, stamp_staff},
};
use crate::{
    audit::{self, Changes},
    db::{
        Database, TenantTx,
        entity::{role, sale_line_discount, staff},
    },
    identity::{self, Person},
    permission::Permission,
};
use scope::Target;

const NAME_MAX: usize = 100;
const OUTLETS_MAX: usize = 50;

const ID_PATTERN: &str = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$";

fn outlet_array(description: &'static str, nullable: bool) -> Schema {
    let types = if nullable {
        SchemaType::from_iter([Type::Array, Type::Null])
    } else {
        SchemaType::new(Type::Array)
    };
    ArrayBuilder::new()
        .schema_type(types)
        .items(
            ObjectBuilder::new()
                .schema_type(Type::String)
                .format(Some(SchemaFormat::Custom("uuid".to_owned())))
                .pattern(Some(ID_PATTERN))
                .description(Some("The id of an outlet."))
                .examples(["0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca0"]),
        )
        .unique_items(true)
        .max_items(Some(OUTLETS_MAX))
        .description(Some(description))
        .examples([json!(["0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca0"])])
        .into()
}

fn staff_outlets() -> Schema {
    outlet_array(
        "The outlets the person works in, archived ones included. Empty when `hasAllOutlets` is true. A user who works in some outlets only gets the ones they work in too.",
        false,
    )
}

fn new_staff_outlets() -> Schema {
    outlet_array(
        "The outlets the person works in. 1 to 50 outlets of the tenant, none twice, when `hasAllOutlets` is false, and empty when it is true.",
        false,
    )
}

fn changed_staff_outlets() -> Schema {
    outlet_array(
        "The whole new list, with the rules of `outletIds` in `createStaff`, checked against the result of the update. It replaces the outlets of the profile that the user works in. Outlets of the profile that the user does not work in stay.",
        true,
    )
}

/// The lock the server holds on a staff profile. A timed lock of 15 minutes lives on the till and on the refund check only and is not shown here. `setStaffPin` ends both, on a till at its next pull.
///
/// - `none`: not locked.
/// - `hard`: ten wrong PINs in a row were counted. No till accepts the profile until a manager sets a new PIN.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[schema(examples("none"))]
pub(in crate::api) enum StaffLockState {
    None,
    Hard,
}

impl From<staff::LockState> for StaffLockState {
    fn from(state: staff::LockState) -> Self {
        match state {
            staff::LockState::None => Self::None,
            staff::LockState::Hard => Self::Hard,
        }
    }
}

/// A person who works in the tenant: a name, one role and the outlets they work in.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct Staff {
    /// Staff profile id.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8cd1")
    )]
    id: String,
    /// Name shown on the till and in reports. Not unique.
    #[schema(min_length = 1, max_length = 100, examples("Agus Santoso"))]
    name: String,
    /// The one role of the person.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8cb1")
    )]
    role_id: String,
    /// True when the person works in every outlet of the tenant, also in outlets created later.
    #[schema(examples(false))]
    has_all_outlets: bool,
    #[schema(schema_with = staff_outlets)]
    outlet_ids: Vec<String>,
    /// False when the profile is deactivated: it cannot sign in on a till or in the back office, and it is kept for history.
    #[schema(examples(true))]
    is_active: bool,
    /// True when the profile is linked to a back-office account.
    #[schema(examples(false))]
    has_back_office_access: bool,
    /// True when the profile has a PIN. The PIN and its verifier are never returned.
    #[schema(examples(true))]
    is_pin_set: bool,
    #[schema(inline)]
    lock_state: StaffLockState,
    /// When the profile was created.
    #[schema(format = DateTime, examples("2026-12-19T09:00:00.000Z"))]
    created_at: String,
    /// When the profile last changed.
    #[schema(format = DateTime, examples("2026-12-19T09:00:00.000Z"))]
    updated_at: String,
}

fn staff_example() -> Value {
    json!({
        "id": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8cd1",
        "name": "Agus Santoso",
        "roleId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8cb1",
        "hasAllOutlets": false,
        "outletIds": ["0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca0"],
        "isActive": true,
        "hasBackOfficeAccess": false,
        "isPinSet": true,
        "lockState": "none",
        "createdAt": "2026-12-19T09:00:00.000Z",
        "updatedAt": "2026-12-19T09:00:00.000Z",
    })
}

success_body!(
    pub(super) StaffBody,
    "Body of a successful response that returns one staff profile.",
    Staff,
    object_result(Staff::name(), "The staff profile.", staff_example())
);

success_body!(
    pub(super) StaffListBody,
    "Body of a successful response that returns a page of staff profiles.",
    Vec<Staff>,
    array_result(
        Staff::name(),
        "The staff profiles of the page.",
        json!([staff_example()])
    )
);

/// Request body of `createStaff`.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct StaffCreate {
    /// Id of the new profile, made by the client. A UUID in its 36-character form.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8cd1")
    )]
    id: String,
    /// Name of the new profile. 1 to 100 characters, no blank at either end and no control character.
    #[schema(min_length = 1, max_length = 100, examples("Agus Santoso"))]
    name: String,
    /// The role of the person, one of the tenant.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8cb1")
    )]
    role_id: String,
    /// True when the person works in every outlet of the tenant. Only a user who works in all outlets may set it.
    #[schema(examples(false))]
    has_all_outlets: bool,
    #[schema(schema_with = new_staff_outlets)]
    outlet_ids: Vec<String>,
}

/// Request body of `updateStaff`. A field that is absent or null stays as it is.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct StaffUpdate {
    /// New name, with the rules of `name` in `createStaff`.
    #[schema(min_length = 1, max_length = 100, examples("Agus Santoso"))]
    name: Option<String>,
    /// New role, one of the tenant.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8cb1")
    )]
    role_id: Option<String>,
    /// Whether the person works in every outlet of the tenant. Only a user who works in all outlets may set it to true.
    #[schema(examples(false))]
    has_all_outlets: Option<bool>,
    #[schema(schema_with = changed_staff_outlets)]
    outlet_ids: Option<Vec<String>>,
}

/// Query of `listStaff`.
#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(rename_all = "camelCase")]
pub(super) struct StaffListQuery {
    /// The page, counted from 1. Default 1.
    #[param(minimum = 1, example = 1)]
    page: Option<u64>,
    /// How many profiles a page holds, 1 to 200. Default 50.
    #[param(minimum = 1, maximum = 200, example = 50)]
    page_size: Option<u64>,
    /// `name` or `createdAt`, with `-` in front for descending order. Default `name`. Profiles with the same value come in the order of `id`.
    #[param(example = "name")]
    sort: Option<String>,
    /// Only the profiles that work in this outlet, those that work in all outlets included.
    #[param(format = "uuid", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca0")]
    outlet_id: Option<String>,
    /// `true` lists active profiles only and `false` deactivated ones only. Absent lists both.
    #[param(example = true)]
    is_active: Option<bool>,
    /// 1 to 120 characters. Only the profiles whose name holds this text, ignoring letter case.
    #[param(min_length = 1, max_length = 120, example = "agus")]
    search: Option<String>,
}

response_examples!(
    StaffListRefused,
    "The signed-in user or the staff member of a cashier device lacks the permission the operation needs (`E-110011`), or `outletId` is not an outlet the user works in, or not the one of the device (`E-180002`).",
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

response_examples!(
    StaffWriteRefused,
    "A request from another site or without a matching CSRF token (`E-110007`), a user or a staff member of a cashier device who lacks the permission the operation needs (`E-110011`), a tenant whose subscription is read-only (`E-100010`), an outlet the user does not work in, or another one than that of the device, also one that a profile whose role changes works in, `hasAllOutlets` set by a device or by a user who does not work in all outlets (`E-180002`), a role that holds a permission the caller lacks, or a new role from a device for a profile with a back-office account (`E-130005`).",
    [
        (
            "crossSite",
            "The request comes from another site.",
            ApiError::CrossSiteRequest
        ),
        (
            "permission",
            "The user or the staff member lacks the permission.",
            ApiError::PermissionDenied
        ),
        (
            "readOnly",
            "The tenant is read-only.",
            ApiError::TenantReadOnly
        ),
        (
            "outOfScope",
            "The outlet is outside the caller's outlets.",
            ApiError::OutletOutOfScope
        ),
        (
            "exceedsOwn",
            "The profile holds, or would hold, a role with a permission the caller lacks.",
            ApiError::RoleExceedsOwnPermissions
        ),
    ],
    staff_on_till
);

response_examples!(
    StaffManageRefused,
    "A request from another site or without a matching CSRF token (`E-110007`), a user who lacks the permission the operation needs (`E-110011`), a tenant whose subscription is read-only (`E-100010`), or a profile whose role holds a permission the user lacks (`E-130005`).",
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
            "The role of the profile holds a permission the user lacks.",
            ApiError::RoleExceedsOwnPermissions
        ),
    ]
);

response_examples!(
    DeactivateStaffRefused,
    "A request from another site or without a matching CSRF token (`E-110007`), a user or a staff member of a cashier device who lacks the permission the operation needs (`E-110011`), a profile whose role holds a permission the caller lacks, or one with a back-office account that a device deactivates (`E-130005`).",
    [
        (
            "crossSite",
            "The request comes from another site.",
            ApiError::CrossSiteRequest
        ),
        (
            "permission",
            "The user or the staff member lacks the permission.",
            ApiError::PermissionDenied
        ),
        (
            "exceedsOwn",
            "The role of the profile holds a permission the caller lacks.",
            ApiError::RoleExceedsOwnPermissions
        ),
    ],
    staff_on_till
);

response_examples!(
    CreateStaffConflict,
    "The `id` belongs to a profile with other values (`E-100009`), or the request adds an archived outlet (`E-180004`).",
    [
        (
            "idConflict",
            "The `id` belongs to another profile.",
            ApiError::IdConflict
        ),
        (
            "outletArchived",
            "An outlet of the request is archived.",
            ApiError::OutletArchived
        ),
    ]
);

response_examples!(
    UpdateStaffConflict,
    "The change would leave the tenant without an active profile that holds the Owner role, works in all outlets and has a back-office account (`E-130007`), or the request adds an archived outlet (`E-180004`).",
    [
        (
            "lastOwner",
            "The profile is the last active Owner that works in all outlets and has a back-office account.",
            ApiError::LastOwner
        ),
        (
            "outletArchived",
            "An outlet the request adds is archived.",
            ApiError::OutletArchived
        ),
    ]
);

response_examples!(
    DeleteStaffConflict,
    "The change would leave the tenant without an active profile that holds the Owner role, works in all outlets and has a back-office account (`E-130007`), or a record names it (`E-160004`).",
    [
        (
            "lastOwner",
            "The profile is the last active Owner that works in all outlets and has a back-office account.",
            ApiError::LastOwner
        ),
        (
            "hasRecords",
            "A record names the profile.",
            ApiError::StaffHasRecords
        ),
    ]
);

response_type!(
    DeactivateStaffConflict,
    ApiError::LastOwner,
    "The change would leave the tenant without an active profile that holds the Owner role, works in all outlets and has a back-office account (`E-130007`)."
);

response_type!(
    StaffMissing,
    ApiError::StaffNotFound,
    "The profile does not exist, belongs to another tenant, or works in no outlet the user works in (`E-160001`)."
);

response_type!(
    StaffRoleMissing,
    ApiError::RoleNotFound,
    "The role was deleted while the request ran (`E-130003`)."
);

response_examples!(
    UpdateStaffMissing,
    "The profile does not exist, belongs to another tenant, or works in no outlet the user works in (`E-160001`), or its new role was deleted while the request ran (`E-130003`).",
    [
        (
            "staffMissing",
            "The profile is not found.",
            ApiError::StaffNotFound
        ),
        (
            "roleMissing",
            "The new role was deleted.",
            ApiError::RoleNotFound
        ),
    ]
);

// A role that is deleted between the read of the request and the write fails the key to it.
fn write_error(error: DbErr) -> ApiError {
    if constraint(&error).as_deref() == Some(STAFF_ROLE_KEY) {
        ApiError::RoleNotFound
    } else {
        database_error(error)
    }
}

impl CreateHash for staff::Model {
    fn create_hash(&self) -> Option<&[u8]> {
        self.create_hash.as_deref()
    }

    fn insert_error(error: DbErr) -> ApiError {
        write_error(error)
    }
}

fn single(staff: Staff) -> Json<StaffBody> {
    Json(StaffBody::new(staff, Meta::default()))
}

fn texts(ids: &[Uuid]) -> Vec<String> {
    ids.iter().map(Uuid::to_string).collect()
}

// What the audit entry of a create or a delete records of a profile.
fn describe(row: &staff::Model, outlet_ids: &[Uuid]) -> Value {
    json!({
        "name": row.name,
        "roleId": row.role_id.to_string(),
        "hasAllOutlets": row.has_all_outlets,
        "outletIds": texts(outlet_ids),
    })
}

fn view(person: &Person, row: staff::Model, outlet_ids: &[Uuid]) -> Staff {
    Staff {
        id: row.id.to_string(),
        name: row.name,
        role_id: row.role_id.to_string(),
        has_all_outlets: row.has_all_outlets,
        outlet_ids: texts(&scope::shown(person, outlet_ids)),
        is_active: row.deactivated_at.is_none(),
        has_back_office_access: row.account_id.is_some(),
        is_pin_set: row.pin_set_at.is_some(),
        lock_state: row.lock_state.into(),
        created_at: utc_text(row.created_at),
        updated_at: utc_text(row.updated_at),
    }
}

async fn one(tx: &TenantTx, person: &Person, row: staff::Model) -> Result<Staff, ApiError> {
    let outlet_ids = scope::outlet_ids_of(tx, row.id).await?;
    Ok(view(person, row, &outlet_ids))
}

// The role of a request, which must be one of the tenant.
async fn find_role(tx: &TenantTx, id: Uuid) -> Result<role::Model, Response> {
    role::Entity::find_by_id((tx.tenant_id(), id))
        .one(tx)
        .await
        .map_err(database_error)?
        .ok_or_else(|| invalid_field("roleId", "`roleId` is not a role of the tenant.".to_owned()))
}

// The outlets of a request: UUIDs, none twice, at most 50, in the order of the request.
fn outlet_list(raw: &[String]) -> Result<Vec<Uuid>, Response> {
    if raw.len() > OUTLETS_MAX {
        return Err(invalid_field(
            "outletIds",
            format!("`outletIds` holds at most {OUTLETS_MAX} outlets."),
        ));
    }
    let mut ids: Vec<Uuid> = Vec::with_capacity(raw.len());
    for (position, text) in raw.iter().enumerate() {
        let field = format!("outletIds.{position}");
        let id = uuid(text)
            .ok_or_else(|| invalid_field(field.clone(), format!("`{field}` is not a UUID.")))?;
        if ids.contains(&id) {
            let message = format!("`{field}` is in the list already.");
            return Err(invalid_field(field, message));
        }
        ids.push(id);
    }
    Ok(ids)
}

fn outlets_mismatch() -> Response {
    invalid_field(
        "outletIds",
        "`outletIds` is empty when `hasAllOutlets` is true, and holds 1 to 50 outlets when it is false."
            .to_owned(),
    )
}

// The values of a create request, checked.
struct NewStaff {
    id: Uuid,
    name: String,
    role_id: Uuid,
    has_all_outlets: bool,
    outlet_ids: Vec<Uuid>,
}

impl StaffCreate {
    fn check(self) -> Result<NewStaff, Response> {
        let outlet_ids = outlet_list(&self.outlet_ids)?;
        if self.has_all_outlets != outlet_ids.is_empty() {
            return Err(outlets_mismatch());
        }
        Ok(NewStaff {
            id: body_uuid(&self.id, "id")?,
            name: display_text(self.name, "name", NAME_MAX)?,
            role_id: body_uuid(&self.role_id, "roleId")?,
            has_all_outlets: self.has_all_outlets,
            outlet_ids,
        })
    }
}

impl NewStaff {
    // Written by the code, so it does not depend on the request's key order, its unknown fields or
    // the order of `outletIds`, which is kept for the checks and sorted here.
    fn values(&self) -> Value {
        let mut outlet_ids = self.outlet_ids.clone();
        outlet_ids.sort();
        json!({
            "name": self.name,
            "roleId": self.role_id.to_string(),
            "hasAllOutlets": self.has_all_outlets,
            "outletIds": texts(&outlet_ids),
        })
    }
}

// The values of an update request, checked. A field that is `None` is not in the request.
struct StaffChange {
    name: Option<String>,
    role_id: Option<Uuid>,
    has_all_outlets: Option<bool>,
    outlet_ids: Option<Vec<Uuid>>,
}

impl StaffUpdate {
    fn check(self) -> Result<StaffChange, Response> {
        let outlet_ids = self.outlet_ids.as_deref().map(outlet_list).transpose()?;
        Ok(StaffChange {
            name: self
                .name
                .map(|name| display_text(name, "name", NAME_MAX))
                .transpose()?,
            role_id: self
                .role_id
                .as_deref()
                .map(|id| body_uuid(id, "roleId"))
                .transpose()?,
            has_all_outlets: self.has_all_outlets,
            outlet_ids,
        })
    }
}

#[utoipa::path(
    get,
    path = "/staff",
    operation_id = "listStaff",
    tag = super::STAFF_TAG,
    summary = "List the staff profiles the user can see",
    description = "Returns one page of the staff profiles of the tenant that the user can see, and `meta.total` counts only those. A user who works in all outlets sees every profile. A user who works in some outlets sees a profile only when it does not work in all outlets and shares an outlet with the user. A cashier device calls it for its staff member, in its own outlet only, so a profile that works in all outlets is not listed. It needs `staff.view`. `outletId` keeps the profiles that work in that outlet, those that work in all outlets included, and an outlet the user does not work in, an unknown one included, answers 403 `E-180002`. `isActive` keeps active or deactivated profiles. Without it the list holds both. `search` keeps the profiles whose name holds that text, ignoring letter case. The order is `sort`, then `id`.",
    params(StaffListQuery, StaffPrincipal),
    security(("session" = []), ("device" = [])),
    responses(
        (status = OK, description = "A page of staff profiles.", body = StaffListBody),
        (status = BAD_REQUEST, response = inline(InvalidQueryRequest)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(StaffListRefused)),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn list_staff(
    principal: StaffPrincipal,
    State(database): State<Database>,
    query: Result<ApiQuery<StaffListQuery>, Response>,
) -> Result<Json<StaffListBody>, Response> {
    principal.require(Permission::StaffView)?;
    let ApiQuery(query) = query?;
    let paging = Paging::new(query.page, query.page_size)?;
    let sort = Sort::parse(query.sort.as_deref())?;
    let outlet_id = query
        .outlet_id
        .as_deref()
        .map(|id| path_uuid(id, "outletId"))
        .transpose()?;
    let person = principal.person_for_read();
    if outlet_id.is_some_and(|id| !person.outlet_ids.contains(&id)) {
        return Err(ApiError::OutletOutOfScope.into());
    }

    let mut select = staff::Entity::find().filter(scope::visible_to(person));
    match query.is_active {
        Some(true) => select = select.filter(staff::Column::DeactivatedAt.is_null()),
        Some(false) => select = select.filter(staff::Column::DeactivatedAt.is_not_null()),
        None => {}
    }
    if let Some(outlet_id) = outlet_id {
        select = select.filter(scope::works_in(outlet_id));
    }
    if let Some(search) = text_param(query.search.as_deref(), "search")? {
        if !(1..=SEARCH_MAX).contains(&search.chars().count()) {
            return Err(invalid_query(
                "search",
                format!("`search` is 1 to {SEARCH_MAX} characters."),
            ));
        }
        select = select.filter(staff::Column::Name.ilike(contains_pattern(search)));
    }
    let select = sort.apply(
        select,
        staff::Column::Name,
        staff::Column::CreatedAt,
        staff::Column::Id,
    );

    let tx = TenantTx::begin(&database, person.tenant_id)
        .await
        .map_err(database_error)?;
    let (rows, total) = paging.fetch(&tx, select).await?;
    let ids: Vec<Uuid> = rows.iter().map(|row| row.id).collect();
    let mut outlets = scope::outlet_ids_by_staff(&tx, &ids).await?;
    tx.commit().await.map_err(database_error)?;
    let staff = rows
        .into_iter()
        .map(|row| {
            let outlet_ids = outlets.remove(&row.id).unwrap_or_default();
            view(person, row, &outlet_ids)
        })
        .collect();
    Ok(Json(StaffListBody::new(staff, paging.meta(total))))
}

#[utoipa::path(
    get,
    path = "/staff/{staffId}",
    operation_id = "getStaff",
    tag = super::STAFF_TAG,
    summary = "Get a staff profile",
    description = "Returns one staff profile, active or not. It needs `staff.view`. A profile that does not exist, belongs to another tenant, or that the user cannot see, because it works in all outlets or in none the user works in, answers 404 `E-160001`. A cashier device calls it for its staff member, in its own outlet only, so a profile that works in all outlets is not found.",
    params(
        ("staffId" = String, Path, format = "uuid", description = "The staff profile.", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8cd1"),
        StaffPrincipal,
    ),
    security(("session" = []), ("device" = [])),
    responses(
        (status = OK, description = "The staff profile.", body = StaffBody),
        (status = BAD_REQUEST, response = inline(InvalidQueryRequest)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(StaffReadRefused)),
        (status = NOT_FOUND, response = inline(StaffMissing)),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn get_staff(
    principal: StaffPrincipal,
    State(database): State<Database>,
    Path(staff_id): Path<String>,
) -> Result<Json<StaffBody>, Response> {
    principal.require(Permission::StaffView)?;
    let staff_id = path_uuid(&staff_id, "staffId")?;
    let person = principal.person_for_read();
    let tx = TenantTx::begin(&database, person.tenant_id)
        .await
        .map_err(database_error)?;
    let (row, outlet_ids) = scope::read(&tx, person, staff_id).await?;
    tx.commit().await.map_err(database_error)?;
    Ok(single(view(person, row, &outlet_ids)))
}

#[utoipa::path(
    post,
    path = "/staff",
    operation_id = "createStaff",
    tag = super::STAFF_TAG,
    summary = "Create a staff profile",
    description = "Creates a staff profile with the `id` the client made, with no account. It needs `staff.manage`. A `roleId` or an outlet that is not one of the tenant is refused as `E-100005` on that field. A role that holds a permission the user lacks answers 403 `E-130005`, so a manager cannot create an owner. An outlet the user does not work in, an unknown one included, and `hasAllOutlets` true from a user who does not work in all outlets, answer 403 `E-180002`. An archived outlet answers 409 `E-180004`. A tenant in `read_only` gets 403 `E-100010`. Two profiles may share a name. A repeat of the same `id` with the same values answers 200 with the stored profile and changes nothing, and the same `id` with other values answers 409 `E-100009`. A cashier device calls it for its staff member, in its own outlet only: `outletIds` holds that outlet and `hasAllOutlets` is false, else 403 `E-180002`. The write is recorded as `staff.create`.",
    params(StaffPrincipal),
    request_body(
        content = StaffCreate,
        description = "The new profile.",
        example = json!({
            "id": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8cd1",
            "name": "Agus Santoso",
            "roleId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8cb1",
            "hasAllOutlets": false,
            "outletIds": ["0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca0"],
        }),
    ),
    security(("session" = [], "csrf" = []), ("device" = [])),
    responses(
        (status = CREATED, description = "The profile is created.", body = StaffBody),
        (status = OK, description = "The `id` and the values repeat an earlier create, so the stored profile is returned and nothing changed.", body = StaffBody),
        (status = BAD_REQUEST, response = inline(InvalidBodyRequest)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(StaffWriteRefused)),
        (status = NOT_FOUND, response = inline(StaffRoleMissing)),
        (status = CONFLICT, response = inline(CreateStaffConflict)),
        (status = PAYLOAD_TOO_LARGE, response = PayloadTooLarge),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn create_staff(
    principal: StaffPrincipal,
    State(database): State<Database>,
    body: Result<ApiJson<StaffCreate>, Response>,
) -> Result<(StatusCode, Json<StaffBody>), Response> {
    principal.require(Permission::StaffManage)?;
    let ApiJson(body) = body?;
    let new = body.check()?;

    let (tx, person) = principal
        .begin_access_write(&database, Permission::StaffManage, None)
        .await?;
    let person = &person;
    ensure_writable(&tx).await?;
    if !person.has_all_outlets() && new.has_all_outlets {
        return Err(ApiError::OutletOutOfScope.into());
    }
    let outlets = scope::lock_outlets(&tx, person, &new.outlet_ids).await?;
    let role = find_role(&tx, new.role_id).await?;
    guard::ensure_within_rights(person, &role)?;

    let values = new.values();
    let hash = create::hash(&values);
    let row = staff::ActiveModel {
        tenant_id: Set(tx.tenant_id()),
        id: Set(new.id),
        name: Set(new.name),
        role_id: Set(new.role_id),
        has_all_outlets: Set(new.has_all_outlets),
        create_hash: Set(Some(hash.clone())),
        ..Default::default()
    };
    let created = create::insert::<staff::Entity>(&tx, new.id, row, &hash).await?;
    let (status, staff) = match created {
        Created::New(row) => {
            // Only for a new row: a repeat of a create must answer 200 also after its outlet was
            // archived. The transaction is dropped without a commit when this refuses.
            scope::refuse_archived_additions(&outlets, &[])?;
            scope::assign(&tx, new.id, &[], &new.outlet_ids).await?;
            audit::record(
                &tx,
                person.actor(),
                "staff.create",
                "staff",
                new.id,
                None,
                Some(values),
            )
            .await
            .map_err(database_error)?;
            let reach = Reach::of(&row, &new.outlet_ids);
            // The stamp is the last statement, so the read comes before it.
            let staff = one(&tx, person, row).await?;
            stamp_staff(&tx, new.id, &Reach::none(), &reach)
                .await
                .map_err(database_error)?;
            (StatusCode::CREATED, staff)
        }
        Created::Repeat(row) => (StatusCode::OK, one(&tx, person, row).await?),
    };
    tx.commit().await.map_err(database_error)?;
    Ok((status, single(staff)))
}

#[utoipa::path(
    patch,
    path = "/staff/{staffId}",
    operation_id = "updateStaff",
    tag = super::STAFF_TAG,
    summary = "Change a staff profile",
    description = "Changes the fields that the body names and leaves the others. It needs `staff.manage`. A profile that the user cannot see answers 404 `E-160001`. `roleId` and the outlets are refused as `E-100005` on that field when they are not ones of the tenant, and so is a result that breaks the rules of `outletIds` in `createStaff`. An outlet the user does not work in, an unknown one included, and `hasAllOutlets` true from a user who does not work in all outlets, answer 403 `E-180002`. A user who works in some outlets replaces only the part of the profile's outlets that they work in, and cannot change the role of a profile that also works in another outlet, which answers 403 `E-180002`. A profile whose current role or new role holds a permission the user lacks answers 403 `E-130005`, so a manager cannot edit or move an owner. Moving the last active holder of the Owner role to another role answers 409 `E-130007`, and so does taking the last holder that works in all outlets out of all outlets. An archived outlet that the request adds answers 409 `E-180004`, and one the profile holds already may stay or go. A tenant in `read_only` gets 403 `E-100010`. A body that changes nothing writes nothing and records no audit entry. A role change reaches a signed-in user at their next request, and cancels the pending invitation of the profile in the same transaction, recorded as `invitation.cancel`. A change of the outlets does not. A cashier device calls it for its staff member, in its own outlet only, and `hasAllOutlets` or `outletIds` in its body is refused as `E-100005` on that field. A new role from a device for a profile with a back-office account answers 403 `E-130005`. The write is recorded as `staff.update`, with the changed fields only.",
    params(
        ("staffId" = String, Path, format = "uuid", description = "The staff profile.", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8cd1"),
        StaffPrincipal,
    ),
    request_body(
        content = StaffUpdate,
        description = "The fields to change.",
        example = json!({"name": "Agus S.", "outletIds": ["0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca0"]}),
    ),
    security(("session" = [], "csrf" = []), ("device" = [])),
    responses(
        (status = OK, description = "The staff profile after the change.", body = StaffBody),
        (status = BAD_REQUEST, response = inline(InvalidBodyOrPathRequest)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(StaffWriteRefused)),
        (status = NOT_FOUND, response = inline(UpdateStaffMissing)),
        (status = CONFLICT, response = inline(UpdateStaffConflict)),
        (status = PAYLOAD_TOO_LARGE, response = PayloadTooLarge),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn update_staff(
    principal: StaffPrincipal,
    State(database): State<Database>,
    Path(staff_id): Path<String>,
    body: Result<ApiJson<StaffUpdate>, Response>,
) -> Result<Json<StaffBody>, Response> {
    principal.require(Permission::StaffManage)?;
    let ApiJson(body) = body?;
    let staff_id = path_uuid(&staff_id, "staffId")?;
    principal.refuse_from_till(&[
        ("hasAllOutlets", body.has_all_outlets.is_some()),
        ("outletIds", body.outlet_ids.is_some()),
    ])?;
    let change = body.check()?;

    let (tx, person) = principal
        .begin_access_write(&database, Permission::StaffManage, Some(staff_id))
        .await?;
    let person = &person;
    ensure_writable(&tx).await?;
    let target = scope::load(&tx, person, staff_id).await?;
    if !person.has_all_outlets() && change.has_all_outlets == Some(true) {
        return Err(ApiError::OutletOutOfScope.into());
    }

    // The outlets after the update. A profile that works in all outlets keeps none of its own.
    let has_all_outlets = change.has_all_outlets.unwrap_or(target.row.has_all_outlets);
    let requested = change.outlet_ids.as_deref().unwrap_or_default();
    if has_all_outlets && !requested.is_empty() {
        return Err(outlets_mismatch());
    }
    let outlets = scope::lock_outlets(&tx, person, requested).await?;
    let outlet_ids = match (&change.outlet_ids, has_all_outlets) {
        (_, true) => Vec::new(),
        (Some(requested), false) => scope::merged(person, &target.outlet_ids, requested),
        (None, false) => target.outlet_ids.clone(),
    };
    if !has_all_outlets && !(1..=OUTLETS_MAX).contains(&outlet_ids.len()) {
        return Err(outlets_mismatch());
    }

    let new_role = match change.role_id {
        Some(role_id) if role_id != target.row.role_id => Some(find_role(&tx, role_id).await?),
        _ => None,
    };
    if new_role.is_some() {
        guard::ensure_within_outlets(person, &target)?;
        guard::ensure_no_login_on_till(person, &target)?;
    }
    guard::ensure_within_rights(person, &target.role)?;
    if let Some(role) = &new_role {
        guard::ensure_within_rights(person, role)?;
    }
    if new_role.is_some() || (target.row.has_all_outlets && !has_all_outlets) {
        guard::ensure_owner_stays(&tx, &target).await?;
    }
    scope::refuse_archived_additions(&outlets, &target.outlet_ids)?;

    let mut changes = Changes::default();
    let mut active = target.row.clone().into_active_model();
    if let Some(name) = change.name.filter(|name| *name != target.row.name) {
        changes.record("name", target.row.name.clone(), name.clone());
        active.name = Set(name);
    }
    if let Some(role) = &new_role {
        changes.record(
            "roleId",
            target.row.role_id.to_string(),
            role.id.to_string(),
        );
        active.role_id = Set(role.id);
    }
    if has_all_outlets != target.row.has_all_outlets {
        changes.record("hasAllOutlets", target.row.has_all_outlets, has_all_outlets);
        active.has_all_outlets = Set(has_all_outlets);
    }
    let outlets_changed = outlet_ids != target.outlet_ids;
    if outlets_changed {
        changes.record("outletIds", texts(&target.outlet_ids), texts(&outlet_ids));
        // The outlets belong to the profile, so their change moves `updatedAt` too.
        active.has_all_outlets = Set(has_all_outlets);
    }

    let row = if changes.is_empty() {
        target.row
    } else {
        let updated = active.update(&tx).await.map_err(write_error)?;
        if outlets_changed {
            scope::assign(&tx, staff_id, &target.outlet_ids, &outlet_ids).await?;
        }
        if new_role.is_some() {
            invitations::cancel_pending(&tx, person.actor(), staff_id).await?;
        }
        changes
            .write(&tx, person.actor(), "staff.update", "staff", staff_id)
            .await
            .map_err(database_error)?;
        stamp_staff(
            &tx,
            staff_id,
            &Reach::of(&target.row, &target.outlet_ids),
            &Reach::of(&updated, &outlet_ids),
        )
        .await
        .map_err(database_error)?;
        updated
    };
    let staff = view(person, row, &outlet_ids);
    tx.commit().await.map_err(database_error)?;
    Ok(single(staff))
}

#[utoipa::path(
    post,
    path = "/staff/{staffId}/deactivate",
    operation_id = "deactivateStaff",
    tag = super::STAFF_TAG,
    summary = "Deactivate a staff profile",
    description = "Deactivates a profile, which stays for history with its role and outlets. It needs `staff.manage`. A profile that the user cannot see answers 404 `E-160001`. A profile whose role holds a permission the user lacks answers 403 `E-130005`. The last active holder of the Owner role answers 409 `E-130007`, and a holder that works in all outlets counts only others that do too. It ends every session, owner-app access token and refresh token of the linked account at once, so the next request with one answers 401 `E-110006` (`E-110012` for a refresh token), and a new sign-in answers `E-110005`. It also cancels the pending invitation of the profile and the pending invitations the profile made, each recorded as `invitation.cancel`, and ends the enrolment codes the profile made that are still live. A profile that is deactivated already is returned as it is, so a repeat is safe, and only the first deactivation is recorded, as `staff.deactivate`. A cashier device calls it for its staff member, in its own outlet only, and a profile with a back-office account answers it 403 `E-130005`. It works when the tenant is `read_only`.",
    params(
        ("staffId" = String, Path, format = "uuid", description = "The staff profile.", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8cd1"),
        StaffPrincipal,
    ),
    security(("session" = [], "csrf" = []), ("device" = [])),
    responses(
        (status = OK, description = "The deactivated profile, with `isActive` false.", body = StaffBody),
        (status = BAD_REQUEST, response = inline(InvalidQueryRequest)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(DeactivateStaffRefused)),
        (status = NOT_FOUND, response = inline(StaffMissing)),
        (status = CONFLICT, response = inline(DeactivateStaffConflict)),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn deactivate_staff(
    principal: StaffPrincipal,
    State(database): State<Database>,
    Path(staff_id): Path<String>,
) -> Result<Json<StaffBody>, Response> {
    principal.require(Permission::StaffManage)?;
    let staff_id = path_uuid(&staff_id, "staffId")?;
    let now = TimeDateTimeWithTimeZone::now_utc();

    // No `ensure_writable`: a lapsed tenant may still lock people out (`docs/contract/conventions.md`,
    // "Read-only tenant").
    let (tx, person) = principal
        .begin_access_write(&database, Permission::StaffManage, Some(staff_id))
        .await?;
    let person = &person;
    let mut target = scope::load(&tx, person, staff_id).await?;
    guard::ensure_no_login_on_till(person, &target)?;
    guard::ensure_within_rights(person, &target.role)?;
    guard::ensure_owner_stays(&tx, &target).await?;
    if target.row.deactivated_at.is_none() {
        let before = Reach::of(&target.row, &target.outlet_ids);
        target.row = staff::Entity::update_many()
            .col_expr(staff::Column::DeactivatedAt, Expr::current_timestamp())
            .filter(staff::Column::Id.eq(staff_id))
            .exec_with_returning(&tx)
            .await
            .map_err(database_error)?
            .into_iter()
            .next()
            .ok_or_else(|| {
                tracing::error!(%staff_id, "a staff profile that was deactivated is not there after its update");
                ApiError::Internal
            })?;
        identity::revoke_staff_access(&tx, staff_id)
            .await
            .map_err(database_error)?;
        invitations::cancel_pending_of_or_by(&tx, person.actor(), staff_id).await?;
        enrolment_code::end_codes_made_by(&tx, staff_id, now).await?;
        record_activity(&tx, person, staff_id, false).await?;
        let after = Reach::of(&target.row, &target.outlet_ids);
        stamp_staff(&tx, staff_id, &before, &after)
            .await
            .map_err(database_error)?;
    }
    let Target {
        row, outlet_ids, ..
    } = target;
    tx.commit().await.map_err(database_error)?;
    Ok(single(view(person, row, &outlet_ids)))
}

// The audit entry of a deactivation or a reactivation.
async fn record_activity(
    tx: &TenantTx,
    person: &Person,
    staff_id: Uuid,
    is_active: bool,
) -> Result<(), ApiError> {
    let action = if is_active {
        "staff.reactivate"
    } else {
        "staff.deactivate"
    };
    let mut changes = Changes::default();
    changes.record("isActive", !is_active, is_active);
    changes
        .write(tx, person.actor(), action, "staff", staff_id)
        .await
        .map_err(database_error)
}

#[utoipa::path(
    post,
    path = "/staff/{staffId}/reactivate",
    operation_id = "reactivateStaff",
    tag = super::STAFF_TAG,
    summary = "Reactivate a staff profile",
    description = "Reactivates a deactivated profile with its role, outlets and account link as they were. No earlier session or token comes back, so the person signs in again. It needs `staff.manage`. A profile that the user cannot see answers 404 `E-160001`. A profile whose role holds a permission the user lacks answers 403 `E-130005`. A tenant in `read_only` gets 403 `E-100010`. A profile that is active already is returned as it is, so a repeat is safe, and only the first reactivation is recorded, as `staff.reactivate`.",
    params(("staffId" = String, Path, format = "uuid", description = "The staff profile.", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8cd1")),
    security(("session" = [], "csrf" = [])),
    responses(
        (status = OK, description = "The reactivated profile, with `isActive` true.", body = StaffBody),
        (status = BAD_REQUEST, response = inline(InvalidQueryRequest)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(StaffManageRefused)),
        (status = NOT_FOUND, response = inline(StaffMissing)),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn reactivate_staff(
    principal: Principal,
    State(database): State<Database>,
    Path(staff_id): Path<String>,
) -> Result<Json<StaffBody>, Response> {
    principal.require(Permission::StaffManage)?;
    let staff_id = path_uuid(&staff_id, "staffId")?;

    let (tx, session) = principal
        .begin_access_write(&database, Permission::StaffManage, Some(staff_id))
        .await?;
    let session = &session;
    ensure_writable(&tx).await?;
    let mut target = scope::load(&tx, session, staff_id).await?;
    guard::ensure_within_rights(session, &target.role)?;
    if target.row.deactivated_at.is_some() {
        let mut active = target.row.into_active_model();
        active.deactivated_at = Set(None);
        target.row = active.update(&tx).await.map_err(database_error)?;
        record_activity(&tx, session, staff_id, true).await?;
        let after = Reach::of(&target.row, &target.outlet_ids);
        stamp_staff(&tx, staff_id, &Reach::none(), &after)
            .await
            .map_err(database_error)?;
    }
    let Target {
        row, outlet_ids, ..
    } = target;
    tx.commit().await.map_err(database_error)?;
    Ok(single(view(session, row, &outlet_ids)))
}

#[utoipa::path(
    delete,
    path = "/staff/{staffId}",
    operation_id = "deleteStaff",
    tag = super::STAFF_TAG,
    summary = "Delete a staff profile that no record names",
    description = "Deletes a profile that no record names. It needs `staff.manage`. A profile that a record names, such as an audit entry it made or a discount that names it as beneficiary, or that is linked to a back-office account or ever had a PIN set, answers 409 `E-160004`: deactivate it instead. The invitations of a profile that is deleted go with it, so a pending, cancelled or expired invitation does not make it undeletable. A profile that the user cannot see answers 404 `E-160001`. A profile whose role holds a permission the user lacks answers 403 `E-130005`. The last active holder of the Owner role answers 409 `E-130007`, and a holder that works in all outlets counts only others that do too. A tenant in `read_only` gets 403 `E-100010`. The write is recorded as `staff.delete`.",
    params(("staffId" = String, Path, format = "uuid", description = "The staff profile.", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8cd1")),
    security(("session" = [], "csrf" = [])),
    responses(
        (status = OK, description = "The profile is deleted.", body = EmptySuccessBody, example = EmptySuccessBody::ok),
        (status = BAD_REQUEST, response = inline(InvalidQueryRequest)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(StaffManageRefused)),
        (status = NOT_FOUND, response = inline(StaffMissing)),
        (status = CONFLICT, response = inline(DeleteStaffConflict)),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn delete_staff(
    principal: Principal,
    State(database): State<Database>,
    Path(staff_id): Path<String>,
) -> Result<Json<EmptySuccessBody>, Response> {
    principal.require(Permission::StaffManage)?;
    let staff_id = path_uuid(&staff_id, "staffId")?;

    let (tx, session) = principal
        .begin_access_write(&database, Permission::StaffManage, Some(staff_id))
        .await?;
    let session = &session;
    ensure_writable(&tx).await?;
    let target = scope::load(&tx, session, staff_id).await?;
    guard::ensure_within_rights(session, &target.role)?;
    guard::ensure_owner_stays(&tx, &target).await?;
    // Neither the account nor a PIN that was ever set has a key that points at the profile, so no
    // key refuses this delete. A PIN means the profile could have acted on a till.
    if target.row.account_id.is_some() || target.row.pin_set_at.is_some() {
        return Err(ApiError::StaffHasRecords.into());
    }
    // A sale may name a beneficiary the tenant does not hold, so no key points at the profile.
    let discounted = sale_line_discount::Entity::find()
        .filter(sale_line_discount::Column::TenantId.eq(tx.tenant_id()))
        .filter(sale_line_discount::Column::BeneficiaryStaffId.eq(staff_id))
        .one(&tx)
        .await
        .map_err(database_error)?;
    if discounted.is_some() {
        return Err(ApiError::StaffHasRecords.into());
    }
    staff::Entity::delete_by_id((tx.tenant_id(), staff_id))
        .exec(&tx)
        .await
        .map_err(|error| {
            // The only keys that can fail a delete are the ones that point at the profile, so any
            // of them means a record names it. PostgreSQL raises 23001 for a key that is `on
            // delete restrict` and 23503 for one that is not. `staff_outlet` and `invitation` are
            // neither: they go with the profile.
            match sqlstate(&error).as_deref() {
                Some("23001" | "23503") => ApiError::StaffHasRecords,
                _ => database_error(error),
            }
        })?;
    audit::record(
        &tx,
        session.actor(),
        "staff.delete",
        "staff",
        staff_id,
        Some(describe(&target.row, &target.outlet_ids)),
        None,
    )
    .await
    .map_err(database_error)?;
    stamp_staff(
        &tx,
        staff_id,
        &Reach::of(&target.row, &target.outlet_ids),
        &Reach::none(),
    )
    .await
    .map_err(database_error)?;
    tx.commit().await.map_err(database_error)?;
    Ok(Json(EmptySuccessBody::ok()))
}
