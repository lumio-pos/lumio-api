use std::collections::HashMap;

use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
    response::Response,
};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, EntityTrait, IntoActiveModel, PaginatorTrait, QueryFilter,
    QuerySelect, Set,
    prelude::{Expr, TimeDate, TimeDateTimeWithTimeZone, TimeTime, Uuid},
    sea_query::LockType,
};
use serde::{Deserialize, Deserializer};
use serde_json::json;
use utoipa::{
    IntoParams, ToSchema,
    openapi::{ObjectBuilder, Schema, Type, schema::SchemaType},
};

use super::{
    bill_settings,
    business_day::{self, OutletTimeZone, Schedule},
    create::{self, Created},
    envelope::{Meta, array_result, object_result, success_body},
    error::{
        ApiError, DatabaseUnavailable, IdConflictRefused, Internal, InvalidBodyOrPathRequest,
        InvalidBodyRequest, InvalidQueryRequest, NotSignedIn, PayloadTooLarge, PermissionRefused,
        database_error, invalid_field, response_examples, response_type,
    },
    fields::{body_uuid, display_text, path_uuid},
    json::ApiJson,
    paging::{Paging, Sort},
    principal::{AnyPrincipal, Principal, StaffPrincipal},
    query::ApiQuery,
    read_only::{ensure_can_create_outlet, ensure_writable},
    receipt_settings,
    subscription::utc_text,
    sync::change::{SyncChangeAction, stamp_outlet},
    tenders,
};
use crate::{
    audit::{self, Changes},
    db::{
        Database, TenantTx,
        entity::{device, legal_entity, outlet},
    },
    identity::Person,
    permission::Permission,
};

const NAME_MAX: usize = 100;
const ADDRESS_MAX: usize = 300;
const PHONE_MAX: usize = 32;
const RECEIPT_PREFIX_MAX: usize = 12;

/// A place where the tenant sells, such as a shop or a stall. `timeZone` and `businessDayCutoff` are the latest saved values: after a change that has not started yet, the new ones.
#[derive(serde::Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct Outlet {
    /// Outlet id.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca0")
    )]
    id: String,
    /// Name shown in every client. Not unique.
    #[schema(min_length = 1, max_length = 100, examples("Kedai Pusat"))]
    name: String,
    /// Street address, shown in the back office. A receipt prints `headerText` of the receipt settings, not this. Null means none.
    #[schema(
        required = true,
        min_length = 1,
        max_length = 300,
        examples("Jl. Pahlawan No. 12, Samarinda")
    )]
    address: Option<String>,
    /// Phone number as typed. Null means none.
    #[schema(
        required = true,
        min_length = 1,
        max_length = 32,
        examples("0541 123456")
    )]
    phone: Option<String>,
    /// The front part of the receipt numbers of the outlet, as in `FUTURA-A-000001`. Not unique. Null means the till makes it.
    #[schema(
        required = true,
        min_length = 1,
        max_length = 12,
        pattern = "^[A-Z0-9]+([-/.][A-Z0-9]+)*$",
        examples("FUTURA")
    )]
    receipt_prefix: Option<String>,
    /// The legal entity the outlet belongs to. Null means none.
    #[schema(
        required = true,
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca2")
    )]
    legal_entity_id: Option<String>,
    #[schema(inline)]
    time_zone: OutletTimeZone,
    /// The local time, in `timeZone`, at which a business date starts. A sale before it belongs to the previous date. After a change that has not started yet, the new value.
    #[schema(pattern = "^([01][0-9]|2[0-3]):[0-5][0-9]$", examples("04:00"))]
    business_day_cutoff: String,
    /// The instant from which the latest change of `timeZone` or `businessDayCutoff` applies. Instants before it keep the earlier values. Null when they never changed. A value in the future means a change is waiting.
    #[schema(required = true, format = DateTime, examples("2026-12-20T21:00:00.000Z"))]
    business_day_effective_from: Option<String>,
    /// The business date of the outlet at the time of the request, by the time zone and the cut-off in force then. While a change is waiting, these are not the values of `timeZone` and `businessDayCutoff`.
    #[schema(format = Date, examples("2026-12-20"))]
    current_business_date: String,
    /// False when the outlet is archived: no new device, staff assignment or enrolment code, kept for history and reports.
    #[schema(examples(true))]
    is_active: bool,
    /// When the outlet was created.
    #[schema(format = DateTime, examples("2026-12-19T09:00:00.000Z"))]
    created_at: String,
    /// When the outlet last changed.
    #[schema(format = DateTime, examples("2026-12-19T09:00:00.000Z"))]
    updated_at: String,
}

fn outlet_example() -> serde_json::Value {
    json!({
        "id": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca0",
        "name": "Kedai Pusat",
        "address": "Jl. Pahlawan No. 12, Samarinda",
        "phone": "0541 123456",
        "receiptPrefix": "FUTURA",
        "legalEntityId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca2",
        "timeZone": "Asia/Makassar",
        "businessDayCutoff": "04:00",
        "businessDayEffectiveFrom": null,
        "currentBusinessDate": "2026-12-20",
        "isActive": true,
        "createdAt": "2026-12-19T09:00:00.000Z",
        "updatedAt": "2026-12-19T09:00:00.000Z",
    })
}

success_body!(
    pub(super) OutletBody,
    "Body of a successful response that returns one outlet.",
    Outlet,
    object_result(Outlet::name(), "The outlet.", outlet_example())
);

success_body!(
    pub(super) OutletListBody,
    "Body of a successful response that returns a page of outlets.",
    Vec<Outlet>,
    array_result(
        Outlet::name(),
        "The outlets of the page.",
        json!([outlet_example()])
    )
);

/// Request body of `createOutlet`.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct OutletCreate {
    /// Id of the new outlet, made by the client. A UUID in its 36-character form.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca0")
    )]
    id: String,
    /// Name shown in every client. 1 to 100 characters, no blank at either end and no control character.
    #[schema(min_length = 1, max_length = 100, examples("Kedai Pusat"))]
    name: String,
    #[schema(inline)]
    time_zone: OutletTimeZone,
    /// Street address, with the rules of `name` and up to 300 characters. Absent or null means none.
    #[schema(
        min_length = 1,
        max_length = 300,
        examples("Jl. Pahlawan No. 12, Samarinda")
    )]
    address: Option<String>,
    /// Phone number as typed, with the rules of `name` and up to 32 characters. Absent or null means none.
    #[schema(min_length = 1, max_length = 32, examples("0541 123456"))]
    phone: Option<String>,
    /// An existing legal entity of the tenant. Absent or null means none.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca2")
    )]
    legal_entity_id: Option<String>,
    /// The local time, in `timeZone`, at which a business date starts, in whole minutes. Absent means `00:00`.
    #[schema(pattern = "^([01][0-9]|2[0-3]):[0-5][0-9]$", examples("04:00"))]
    business_day_cutoff: Option<String>,
}

// The derive drops the example of an optional inline enum, so the schema is built here.
fn new_time_zone() -> Schema {
    ObjectBuilder::new()
        .schema_type(SchemaType::new(Type::String))
        .enum_values(Some(OutletTimeZone::ALL.map(OutletTimeZone::name)))
        .description(Some(
            "New zone. It applies from the instant `businessDayEffectiveFrom` returns, not at once. One of `Asia/Jakarta` (WIB, UTC+7), `Asia/Makassar` (WITA, UTC+8) and `Asia/Jayapura` (WIT, UTC+9).",
        ))
        .examples(["Asia/Jayapura"])
        .into()
}

/// Request body of `updateOutlet`. A field that is absent stays as it is.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct OutletUpdate {
    /// New name, with the rules of `name` in `createOutlet`.
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = String, min_length = 1, max_length = 100, examples("Kedai Pusat Baru"))]
    name: Option<Option<String>>,
    #[serde(default, deserialize_with = "present")]
    #[schema(schema_with = new_time_zone)]
    time_zone: Option<Option<OutletTimeZone>>,
    /// New cut-off, in whole minutes. It applies from the instant `businessDayEffectiveFrom` returns, not at once.
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = String, pattern = "^([01][0-9]|2[0-3]):[0-5][0-9]$", examples("05:00"))]
    business_day_cutoff: Option<Option<String>>,
    /// New street address. Null clears it.
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = Option<String>, min_length = 1, max_length = 300, examples("Jl. Pahlawan No. 14, Samarinda"))]
    address: Option<Option<String>>,
    /// New phone number. Null clears it.
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = Option<String>, min_length = 1, max_length = 32, examples("0541 654321"))]
    phone: Option<Option<String>>,
    /// New front part of the receipt numbers: 1 to 12 letters `A` to `Z` and digits, with single `-`, `/` or `.` between them. Small letters are stored as capitals. Null clears it.
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = Option<String>, min_length = 1, max_length = 12, pattern = "^[A-Za-z0-9]+([-/.][A-Za-z0-9]+)*$", examples("FUTURA"))]
    receipt_prefix: Option<Option<String>>,
    /// New legal entity, an existing one of the tenant. Null clears it.
    #[serde(default, deserialize_with = "present")]
    #[schema(
        value_type = Option<String>,
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca2")
    )]
    legal_entity_id: Option<Option<String>>,
}

// Tells a field that is absent (`None`) from one that is null (`Some(None)`).
pub(super) fn present<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

/// Query of `listOutlets`.
#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(rename_all = "camelCase")]
pub(super) struct OutletListQuery {
    /// The page, counted from 1. Default 1.
    #[param(minimum = 1, example = 1)]
    page: Option<u64>,
    /// How many outlets a page holds, 1 to 200. Default 50.
    #[param(minimum = 1, maximum = 200, example = 50)]
    page_size: Option<u64>,
    /// `name` or `createdAt`, with `-` in front for descending order. Default `name`. Outlets with the same value come in the order of `id`.
    #[param(example = "name")]
    sort: Option<String>,
    /// `true` lists active outlets only and `false` archived ones only. Absent lists both.
    #[param(example = true)]
    is_active: Option<bool>,
    /// Only the outlets of this legal entity.
    #[param(format = "uuid", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca2")]
    legal_entity_id: Option<String>,
}

response_examples!(
    pub(super) OutletReadRefused,
    "The user lacks the permission the operation needs (`E-110011`), or the outlet is outside the outlets the user works in (`E-180002`).",
    [
        (
            "permission",
            "The user lacks the permission.",
            ApiError::PermissionDenied
        ),
        (
            "outOfScope",
            "The outlet is outside the user's outlets.",
            ApiError::OutletOutOfScope
        ),
    ]
);

response_examples!(
    pub(super) StaffOutletReadRefused,
    "The signed-in user or the staff member of a cashier device lacks the permission the operation needs (`E-110011`), or the outlet is outside the outlets the user works in, or another one than that of the device (`E-180002`).",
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
    pub(super) StaffOutletWriteRefused,
    "A request from another site or without a matching CSRF token (`E-110007`), a user or a staff member of a cashier device who lacks the permission the operation needs (`E-110011`), an outlet outside the outlets the user works in, or another one than that of the device (`E-180002`), or a tenant whose subscription is read-only (`E-100010`).",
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
            "outOfScope",
            "The outlet is outside the caller's outlets.",
            ApiError::OutletOutOfScope
        ),
        (
            "readOnly",
            "The tenant is read-only.",
            ApiError::TenantReadOnly
        ),
    ],
    staff_on_till
);

response_examples!(
    OutletWriteRefused,
    "A request from another site or without a matching CSRF token (`E-110007`), a user who lacks the permission the operation needs (`E-110011`), an outlet outside the outlets the user works in, or a user who does not work in all outlets creating one (`E-180002`), or a tenant whose subscription is read-only (`E-100010`).",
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
            "outOfScope",
            "The outlet is outside the user's outlets.",
            ApiError::OutletOutOfScope
        ),
        (
            "readOnly",
            "The tenant is read-only.",
            ApiError::TenantReadOnly
        ),
    ]
);

response_examples!(
    pub(super) OutletSettingWriteRefused,
    "A request from another site or without a matching CSRF token (`E-110007`), a user who lacks the permission the operation needs (`E-110011`), an outlet outside the outlets the user works in (`E-180002`), or a tenant whose subscription is read-only (`E-100010`).",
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
            "outOfScope",
            "The outlet is outside the user's outlets.",
            ApiError::OutletOutOfScope
        ),
        (
            "readOnly",
            "The tenant is read-only.",
            ApiError::TenantReadOnly
        ),
    ]
);

response_type!(
    pub(super) UpdateOutletConflict,
    ApiError::OutletArchived,
    "The outlet is archived (`E-180004`)."
);

response_type!(
    ArchiveOutletConflict,
    ApiError::OutletHasDevices,
    "The outlet has a device that is not revoked (`E-180003`)."
);

response_type!(
    pub(super) OutletMissing,
    ApiError::OutletNotFound,
    "The outlet does not exist, or belongs to another tenant (`E-180001`)."
);

/// The outlet `id`, when it exists in the tenant and the caller works in it. Another tenant's
/// outlet is not found, because row-level security hides it from the transaction. A write locks
/// the row until it commits, so two writes of one outlet run one after the other and the second
/// sees what the first wrote. `NO KEY UPDATE` leaves the inserts that point at the outlet alone.
pub(super) async fn find_in_scope(
    tx: &TenantTx,
    person: &Person,
    id: Uuid,
    lock: bool,
) -> Result<outlet::Model, ApiError> {
    find_locked_in_scope(tx, person, id, lock.then_some(LockType::NoKeyUpdate)).await
}

/// As `find_in_scope`, with a `SHARE` lock: it waits for a write that holds the outlet, and holds
/// off the archive and the edits that need `NO KEY UPDATE`, but not another reader that shares it.
pub(super) async fn find_shared_in_scope(
    tx: &TenantTx,
    person: &Person,
    id: Uuid,
) -> Result<outlet::Model, ApiError> {
    find_locked_in_scope(tx, person, id, Some(LockType::Share)).await
}

async fn find_locked_in_scope(
    tx: &TenantTx,
    person: &Person,
    id: Uuid,
    lock: Option<LockType>,
) -> Result<outlet::Model, ApiError> {
    let mut select = outlet::Entity::find_by_id((tx.tenant_id(), id));
    if let Some(lock) = lock {
        select = select.lock(lock);
    }
    let row = select
        .one(tx)
        .await
        .map_err(database_error)?
        .ok_or(ApiError::OutletNotFound)?;
    if !person.outlet_ids.contains(&id) {
        return Err(ApiError::OutletOutOfScope);
    }
    Ok(row)
}

pub(super) fn schedule_of(row: &outlet::Model) -> Result<Schedule, ApiError> {
    let zone = OutletTimeZone::from_name(&row.time_zone).ok_or_else(|| {
        tracing::error!(outlet_id = %row.id, zone = row.time_zone, "the outlet has an unknown time zone");
        ApiError::Internal
    })?;
    Ok(Schedule {
        zone,
        cutoff: row.business_day_cutoff,
    })
}

fn view(
    row: outlet::Model,
    changes: &HashMap<Uuid, TimeDateTimeWithTimeZone>,
    todays: &HashMap<Uuid, TimeDate>,
) -> Result<Outlet, ApiError> {
    let schedule = schedule_of(&row)?;
    let today = todays.get(&row.id).ok_or_else(|| {
        tracing::error!(outlet_id = %row.id, "the outlet has no business day schedule");
        ApiError::Internal
    })?;
    Ok(Outlet {
        id: row.id.to_string(),
        name: row.name,
        address: row.address,
        phone: row.phone,
        receipt_prefix: row.receipt_prefix,
        legal_entity_id: row.legal_entity_id.map(|id| id.to_string()),
        time_zone: schedule.zone,
        business_day_cutoff: business_day::cutoff_text(schedule.cutoff),
        business_day_effective_from: changes.get(&row.id).copied().map(utc_text),
        current_business_date: today.to_string(),
        is_active: row.archived_at.is_none(),
        created_at: utc_text(row.created_at),
        updated_at: utc_text(row.updated_at),
    })
}

async fn one(tx: &TenantTx, row: outlet::Model) -> Result<Outlet, ApiError> {
    let changes = business_day::latest_changes(tx, &[row.id]).await?;
    let todays = business_day::todays(tx, &[row.id]).await?;
    view(row, &changes, &todays)
}

async fn ensure_legal_entity(tx: &TenantTx, id: Uuid) -> Result<(), Response> {
    let exists = legal_entity::Entity::find_by_id((tx.tenant_id(), id))
        .count(tx)
        .await
        .map_err(database_error)?
        > 0;
    if exists {
        Ok(())
    } else {
        Err(invalid_field(
            "legalEntityId",
            "`legalEntityId` is not a legal entity of the tenant.".to_owned(),
        ))
    }
}

fn cutoff(raw: &str) -> Result<TimeTime, Response> {
    business_day::parse_cutoff(raw).ok_or_else(|| {
        invalid_field(
            "businessDayCutoff",
            "`businessDayCutoff` is a time of day in whole minutes, written `HH:MM`.".to_owned(),
        )
    })
}

fn receipt_prefix(raw: &str) -> Result<String, Response> {
    let valid = raw.len() <= RECEIPT_PREFIX_MAX
        && raw
            .split(['-', '/', '.'])
            .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_alphanumeric()));
    if valid {
        Ok(raw.to_ascii_uppercase())
    } else {
        Err(invalid_field(
            "receiptPrefix",
            format!(
                "`receiptPrefix` is null, or 1 to {RECEIPT_PREFIX_MAX} letters A to Z and digits, with single `-`, `/` or `.` between them."
            ),
        ))
    }
}

// The values of a create request, checked.
struct NewOutlet {
    id: Uuid,
    name: String,
    schedule: Schedule,
    address: Option<String>,
    phone: Option<String>,
    legal_entity_id: Option<Uuid>,
}

impl OutletCreate {
    fn check(self) -> Result<NewOutlet, Response> {
        Ok(NewOutlet {
            id: body_uuid(&self.id, "id")?,
            name: display_text(self.name, "name", NAME_MAX)?,
            schedule: Schedule {
                zone: self.time_zone,
                cutoff: self
                    .business_day_cutoff
                    .as_deref()
                    .map_or(Ok(TimeTime::MIDNIGHT), cutoff)?,
            },
            address: self
                .address
                .map(|text| display_text(text, "address", ADDRESS_MAX))
                .transpose()?,
            phone: self
                .phone
                .map(|text| display_text(text, "phone", PHONE_MAX))
                .transpose()?,
            legal_entity_id: self
                .legal_entity_id
                .as_deref()
                .map(|id| body_uuid(id, "legalEntityId"))
                .transpose()?,
        })
    }
}

impl NewOutlet {
    // Written by the code, so it does not depend on the request's key order or unknown fields.
    fn values(&self) -> serde_json::Value {
        json!({
            "name": self.name,
            "timeZone": self.schedule.zone.name(),
            "businessDayCutoff": business_day::cutoff_text(self.schedule.cutoff),
            "address": self.address,
            "phone": self.phone,
            "legalEntityId": self.legal_entity_id.map(|id| id.to_string()),
        })
    }
}

#[utoipa::path(
    get,
    path = "/outlets",
    operation_id = "listOutlets",
    tag = super::OUTLETS_TAG,
    summary = "List the outlets the user works in",
    description = "Returns one page of the outlets the signed-in user works in, and `meta.total` counts only those. It needs `outlets.view`. Without `isActive` the list holds active and archived outlets. The order is `sort`, then `id`.",
    params(OutletListQuery),
    security(("session" = []), ("bearer" = [])),
    responses(
        (status = OK, description = "A page of outlets.", body = OutletListBody),
        (status = BAD_REQUEST, response = inline(InvalidQueryRequest)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(PermissionRefused)),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn list_outlets(
    principal: AnyPrincipal,
    State(database): State<Database>,
    query: Result<ApiQuery<OutletListQuery>, Response>,
) -> Result<Json<OutletListBody>, Response> {
    principal.require(Permission::OutletsView)?;
    let ApiQuery(query) = query?;
    let paging = Paging::new(query.page, query.page_size)?;
    let sort = Sort::parse(query.sort.as_deref())?;
    let legal_entity_id = query
        .legal_entity_id
        .as_deref()
        .map(|id| path_uuid(id, "legalEntityId"))
        .transpose()?;

    let mut select = outlet::Entity::find();
    if !principal.session.has_all_outlets() {
        select =
            select.filter(outlet::Column::Id.is_in(principal.session.outlet_ids.iter().copied()));
    }
    match query.is_active {
        Some(true) => select = select.filter(outlet::Column::ArchivedAt.is_null()),
        Some(false) => select = select.filter(outlet::Column::ArchivedAt.is_not_null()),
        None => {}
    }
    if let Some(id) = legal_entity_id {
        select = select.filter(outlet::Column::LegalEntityId.eq(id));
    }
    let select = sort.apply(
        select,
        outlet::Column::Name,
        outlet::Column::CreatedAt,
        outlet::Column::Id,
    );

    let tx = TenantTx::begin(&database, principal.session.tenant_id)
        .await
        .map_err(database_error)?;
    let (rows, total) = paging.fetch(&tx, select).await?;
    let ids: Vec<Uuid> = rows.iter().map(|row| row.id).collect();
    let changes = business_day::latest_changes(&tx, &ids).await?;
    let todays = business_day::todays(&tx, &ids).await?;
    tx.commit().await.map_err(database_error)?;
    let outlets = rows
        .into_iter()
        .map(|row| view(row, &changes, &todays))
        .collect::<Result<_, _>>()?;
    Ok(Json(OutletListBody::new(outlets, paging.meta(total))))
}

#[utoipa::path(
    get,
    path = "/outlets/{outletId}",
    operation_id = "getOutlet",
    tag = super::OUTLETS_TAG,
    summary = "Get an outlet",
    description = "Returns one outlet, archived or not. It needs `outlets.view`. An outlet that exists but is not among the outlets the user works in answers 403 `E-180002`, and an unknown outlet, or one of another tenant, answers 404 `E-180001`. A cashier device calls it for its staff member, in its own outlet only.",
    params(
        ("outletId" = String, Path, format = "uuid", description = "The outlet.", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca0"),
        StaffPrincipal,
    ),
    security(("session" = []), ("bearer" = []), ("device" = [])),
    responses(
        (status = OK, description = "The outlet.", body = OutletBody),
        (status = BAD_REQUEST, response = inline(InvalidQueryRequest)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(StaffOutletReadRefused)),
        (status = NOT_FOUND, response = inline(OutletMissing)),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn get_outlet(
    principal: StaffPrincipal<AnyPrincipal>,
    State(database): State<Database>,
    Path(outlet_id): Path<String>,
) -> Result<Json<OutletBody>, Response> {
    principal.require(Permission::OutletsView)?;
    let outlet_id = path_uuid(&outlet_id, "outletId")?;
    let person = principal.person_for_read();
    let tx = TenantTx::begin(&database, person.tenant_id)
        .await
        .map_err(database_error)?;
    let row = find_in_scope(&tx, person, outlet_id, false).await?;
    let outlet = one(&tx, row).await?;
    tx.commit().await.map_err(database_error)?;
    Ok(Json(OutletBody::new(outlet, Meta::default())))
}

#[utoipa::path(
    post,
    path = "/outlets",
    operation_id = "createOutlet",
    tag = super::OUTLETS_TAG,
    summary = "Create an outlet",
    description = "Creates an outlet with the `id` the client made. It needs `outlets.manage`, and a user who works in some outlets only gets 403 `E-180002`, because the new outlet would be outside their scope. A tenant in `read_only` gets 403 `E-100010`, except that one with no outlet that is not archived may create one, so that it can be invoiced and pay. A repeat of the same `id` with the same values answers 200 with the stored outlet and changes nothing, and the same `id` with other values answers 409 `E-100009`. A `legalEntityId` that is not a legal entity of the tenant is refused as `E-100005` on that field. The new outlet starts with no devices and no staff, accepts the cash tender only, and has no PBJT rate of its own. Adding an outlet changes the next invoice. The write is recorded as `outlet.create`.",
    request_body(
        content = OutletCreate,
        description = "The new outlet.",
        example = json!({
            "id": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca0",
            "name": "Kedai Pusat",
            "timeZone": "Asia/Makassar",
            "address": "Jl. Pahlawan No. 12, Samarinda",
            "phone": "0541 123456",
            "legalEntityId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca2",
            "businessDayCutoff": "04:00",
        }),
    ),
    security(("session" = [], "csrf" = [])),
    responses(
        (status = CREATED, description = "The outlet is created.", body = OutletBody),
        (status = OK, description = "The `id` and the values repeat an earlier create, so the stored outlet is returned and nothing changed.", body = OutletBody),
        (status = BAD_REQUEST, response = inline(InvalidBodyRequest)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(OutletWriteRefused)),
        (status = CONFLICT, response = inline(IdConflictRefused)),
        (status = PAYLOAD_TOO_LARGE, response = PayloadTooLarge),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn create_outlet(
    principal: Principal,
    State(database): State<Database>,
    body: Result<ApiJson<OutletCreate>, Response>,
) -> Result<(StatusCode, Json<OutletBody>), Response> {
    principal.require(Permission::OutletsManage)?;
    let ApiJson(body) = body?;
    principal.require_all_outlets()?;
    let new = body.check()?;

    let tx = TenantTx::begin(&database, principal.session.tenant_id)
        .await
        .map_err(database_error)?;
    ensure_can_create_outlet(&tx, new.id).await?;
    if let Some(legal_entity_id) = new.legal_entity_id {
        ensure_legal_entity(&tx, legal_entity_id).await?;
    }
    let values = new.values();
    let hash = create::hash(&values);
    let row = outlet::ActiveModel {
        tenant_id: Set(tx.tenant_id()),
        id: Set(new.id),
        legal_entity_id: Set(new.legal_entity_id),
        name: Set(new.name),
        address: Set(new.address),
        phone: Set(new.phone),
        time_zone: Set(new.schedule.zone.name().to_owned()),
        business_day_cutoff: Set(new.schedule.cutoff),
        create_hash: Set(Some(hash.clone())),
        ..Default::default()
    };
    let created = create::insert::<outlet::Entity>(&tx, new.id, row, &hash).await?;
    let (status, outlet) = match created {
        Created::New(row) => {
            business_day::start(&tx, new.id, new.schedule).await?;
            tenders::start_outlet(&tx, new.id).await?;
            bill_settings::start_outlet(&tx, new.id).await?;
            receipt_settings::start_outlet(&tx, new.id).await?;
            audit::record(
                &tx,
                principal.session.actor(),
                "outlet.create",
                "outlet",
                new.id,
                None,
                Some(values),
            )
            .await
            .map_err(database_error)?;
            // The stamp is the last statement, so the reads come before it.
            let outlet = one(&tx, row).await?;
            stamp_outlet(&tx, new.id, SyncChangeAction::Upsert)
                .await
                .map_err(database_error)?;
            (StatusCode::CREATED, outlet)
        }
        Created::Repeat(row) => (StatusCode::OK, one(&tx, row).await?),
    };
    tx.commit().await.map_err(database_error)?;
    Ok((status, Json(OutletBody::new(outlet, Meta::default()))))
}

// The values of an update request, checked. A field that is `None` is not in the request.
struct OutletChange {
    name: Option<String>,
    time_zone: Option<OutletTimeZone>,
    cutoff: Option<TimeTime>,
    address: Option<Option<String>>,
    phone: Option<Option<String>>,
    receipt_prefix: Option<Option<String>>,
    legal_entity_id: Option<Option<Uuid>>,
}

// A field that a request may change but not clear.
pub(super) fn not_null<T>(
    value: Option<Option<T>>,
    field: &'static str,
) -> Result<Option<T>, Response> {
    value
        .map(|value| {
            value.ok_or_else(|| invalid_field(field, format!("`{field}` cannot be null.")))
        })
        .transpose()
}

impl OutletUpdate {
    fn check(self) -> Result<OutletChange, Response> {
        Ok(OutletChange {
            name: not_null(self.name, "name")?
                .map(|name| display_text(name, "name", NAME_MAX))
                .transpose()?,
            time_zone: not_null(self.time_zone, "timeZone")?,
            cutoff: not_null(self.business_day_cutoff, "businessDayCutoff")?
                .as_deref()
                .map(cutoff)
                .transpose()?,
            address: self
                .address
                .map(|text| {
                    text.map(|text| display_text(text, "address", ADDRESS_MAX))
                        .transpose()
                })
                .transpose()?,
            phone: self
                .phone
                .map(|text| {
                    text.map(|text| display_text(text, "phone", PHONE_MAX))
                        .transpose()
                })
                .transpose()?,
            receipt_prefix: self
                .receipt_prefix
                .map(|text| text.as_deref().map(receipt_prefix).transpose())
                .transpose()?,
            legal_entity_id: self
                .legal_entity_id
                .map(|id| {
                    id.as_deref()
                        .map(|id| body_uuid(id, "legalEntityId"))
                        .transpose()
                })
                .transpose()?,
        })
    }
}

#[utoipa::path(
    patch,
    path = "/outlets/{outletId}",
    operation_id = "updateOutlet",
    tag = super::OUTLETS_TAG,
    summary = "Change an outlet",
    description = "Changes the fields that the body names and leaves the others. It needs `outlets.manage`, and the outlet must be one the user works in. An archived outlet answers 409 `E-180004`. A change to `timeZone` or `businessDayCutoff` does not apply at once. T1 is the next start of a business date under the values in force. T2 is the first instant at or after T1 at which the new values also start a business date. The new values apply from T2, which `businessDayEffectiveFrom` returns, and until then the old ones stay, so a business date around the change can be shorter or longer than 24 hours. A second change before T2 replaces the first. The business date of a stored sale, refund or shift never changes. `timeZone` and `businessDayCutoff` in the answer are the new values. A new `receiptPrefix` reaches the tills of the outlet at their next pull. The receipts that exist keep their number, and the counter of a till goes on. A body that changes nothing records no audit entry. A new `timeZone` and `businessDayCutoff` that would start a business date that has already run, which happens only when the zone moves west and the cut-off is late in the evening, are refused as `E-100005` on `businessDayCutoff`, and the two can be changed in two steps. A `legalEntityId` that is not a legal entity of the tenant is refused as `E-100005` on that field. A cashier device calls it for its staff member, in its own outlet only, and `timeZone`, `businessDayCutoff` or `legalEntityId` in its body is refused as `E-100005` on that field. The write is recorded as `outlet.update`, with the changed fields only.",
    params(
        ("outletId" = String, Path, format = "uuid", description = "The outlet.", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca0"),
        StaffPrincipal,
    ),
    request_body(
        content = OutletUpdate,
        description = "The fields to change.",
        example = json!({"businessDayCutoff": "05:00", "phone": null}),
    ),
    security(("session" = [], "csrf" = []), ("device" = [])),
    responses(
        (status = OK, description = "The outlet after the change.", body = OutletBody),
        (status = BAD_REQUEST, response = inline(InvalidBodyOrPathRequest)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(StaffOutletWriteRefused)),
        (status = NOT_FOUND, response = inline(OutletMissing)),
        (status = CONFLICT, response = inline(UpdateOutletConflict)),
        (status = PAYLOAD_TOO_LARGE, response = PayloadTooLarge),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn update_outlet(
    principal: StaffPrincipal,
    State(database): State<Database>,
    Path(outlet_id): Path<String>,
    body: Result<ApiJson<OutletUpdate>, Response>,
) -> Result<Json<OutletBody>, Response> {
    principal.require(Permission::OutletsManage)?;
    let ApiJson(body) = body?;
    let outlet_id = path_uuid(&outlet_id, "outletId")?;
    principal.refuse_from_till(&[
        ("legalEntityId", body.legal_entity_id.is_some()),
        ("timeZone", body.time_zone.is_some()),
        ("businessDayCutoff", body.business_day_cutoff.is_some()),
    ])?;
    let change = body.check()?;

    let (tx, person) = principal
        .begin_write(&database, Permission::OutletsManage)
        .await?;
    ensure_writable(&tx).await?;
    let row = find_in_scope(&tx, &person, outlet_id, true).await?;
    if row.archived_at.is_some() {
        return Err(ApiError::OutletArchived.into());
    }
    if let Some(Some(legal_entity_id)) = change.legal_entity_id {
        ensure_legal_entity(&tx, legal_entity_id).await?;
    }

    let mut changes = Changes::default();
    let mut active = row.clone().into_active_model();
    if let Some(name) = change.name.filter(|name| *name != row.name) {
        changes.record("name", row.name.clone(), name.clone());
        active.name = Set(name);
    }
    if let Some(address) = change.address.filter(|address| *address != row.address) {
        changes.record("address", row.address.clone(), address.clone());
        active.address = Set(address);
    }
    if let Some(phone) = change.phone.filter(|phone| *phone != row.phone) {
        changes.record("phone", row.phone.clone(), phone.clone());
        active.phone = Set(phone);
    }
    if let Some(prefix) = change
        .receipt_prefix
        .filter(|prefix| *prefix != row.receipt_prefix)
    {
        changes.record("receiptPrefix", row.receipt_prefix.clone(), prefix.clone());
        active.receipt_prefix = Set(prefix);
    }
    if let Some(legal_entity_id) = change
        .legal_entity_id
        .filter(|id| *id != row.legal_entity_id)
    {
        changes.record(
            "legalEntityId",
            row.legal_entity_id.map(|id| id.to_string()),
            legal_entity_id.map(|id| id.to_string()),
        );
        active.legal_entity_id = Set(legal_entity_id);
    }
    let saved = schedule_of(&row)?;
    let new = Schedule {
        zone: change.time_zone.unwrap_or(saved.zone),
        cutoff: change.cutoff.unwrap_or(saved.cutoff),
    };
    if new.zone != saved.zone {
        changes.record("timeZone", saved.zone.name(), new.zone.name());
        active.time_zone = Set(new.zone.name().to_owned());
    }
    if new.cutoff != saved.cutoff {
        changes.record(
            "businessDayCutoff",
            business_day::cutoff_text(saved.cutoff),
            business_day::cutoff_text(new.cutoff),
        );
        active.business_day_cutoff = Set(new.cutoff);
    }

    let outlet = if changes.is_empty() {
        one(&tx, row).await?
    } else {
        if new != saved {
            business_day::change(&tx, outlet_id, new).await?;
        }
        let updated = active.update(&tx).await.map_err(database_error)?;
        changes
            .write(&tx, person.actor(), "outlet.update", "outlet", outlet_id)
            .await
            .map_err(database_error)?;
        // The stamp is the last statement, so the read comes before it.
        let outlet = one(&tx, updated).await?;
        stamp_outlet(&tx, outlet_id, SyncChangeAction::Upsert)
            .await
            .map_err(database_error)?;
        outlet
    };
    tx.commit().await.map_err(database_error)?;
    Ok(Json(OutletBody::new(outlet, Meta::default())))
}

#[utoipa::path(
    post,
    path = "/outlets/{outletId}/archive",
    operation_id = "archiveOutlet",
    tag = super::OUTLETS_TAG,
    summary = "Archive an outlet",
    description = "Archives an outlet, which stays in reports and keeps its staff assignments. There is no unarchive and no delete. It needs `outlets.manage`, and the outlet must be one the user works in. It is refused with 409 `E-180003` while a device of the outlet exists that is not revoked. An outlet that is archived already is returned as it is, so a repeat is safe, and only the first archive is recorded, as `outlet.archive`. The outlet counts for billing until the end of the paid period.",
    params(("outletId" = String, Path, format = "uuid", description = "The outlet.", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca0")),
    security(("session" = [], "csrf" = [])),
    responses(
        (status = OK, description = "The archived outlet, with `isActive` false.", body = OutletBody),
        (status = BAD_REQUEST, response = inline(InvalidQueryRequest)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(OutletWriteRefused)),
        (status = NOT_FOUND, response = inline(OutletMissing)),
        (status = CONFLICT, response = inline(ArchiveOutletConflict)),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn archive_outlet(
    principal: Principal,
    State(database): State<Database>,
    Path(outlet_id): Path<String>,
) -> Result<Json<OutletBody>, Response> {
    principal.require(Permission::OutletsManage)?;
    let outlet_id = path_uuid(&outlet_id, "outletId")?;

    let tx = TenantTx::begin(&database, principal.session.tenant_id)
        .await
        .map_err(database_error)?;
    ensure_writable(&tx).await?;
    let row = find_in_scope(&tx, &principal.session, outlet_id, true).await?;
    let outlet = if row.archived_at.is_none() {
        // A revoked device does not block the archive (C90): it only has its last pushes left.
        let devices = device::Entity::find()
            .filter(device::Column::OutletId.eq(outlet_id))
            .filter(device::Column::RevokedAt.is_null())
            .count(&tx)
            .await
            .map_err(database_error)?;
        if devices > 0 {
            return Err(ApiError::OutletHasDevices.into());
        }
        let row = outlet::Entity::update_many()
            .col_expr(outlet::Column::ArchivedAt, Expr::current_timestamp())
            .filter(outlet::Column::Id.eq(outlet_id))
            .exec_with_returning(&tx)
            .await
            .map_err(database_error)?
            .into_iter()
            .next()
            .ok_or_else(|| {
                tracing::error!(%outlet_id, "an outlet that was archived is not there after its update");
                ApiError::Internal
            })?;
        // The stamp is the last statement, so the read comes before the writes.
        let outlet = one(&tx, row).await?;
        let mut changes = Changes::default();
        changes.record("isActive", true, false);
        changes
            .write(
                &tx,
                principal.session.actor(),
                "outlet.archive",
                "outlet",
                outlet_id,
            )
            .await
            .map_err(database_error)?;
        stamp_outlet(&tx, outlet_id, SyncChangeAction::Delete)
            .await
            .map_err(database_error)?;
        outlet
    } else {
        one(&tx, row).await?
    };
    tx.commit().await.map_err(database_error)?;
    Ok(Json(OutletBody::new(outlet, Meta::default())))
}
