// `listDevices`, `getDevice`, `updateDevice` and `revokeDevice` (`docs/contract/devices.md`,
// "Operations"). A device of an outlet the caller does not work in is not found, as one of another
// tenant is (C110).

use axum::{
    Json,
    extract::{Path, State},
    response::Response,
};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, EntityTrait, IntoActiveModel, Order, QueryFilter, QueryOrder,
    QuerySelect, Set,
    prelude::{Expr, TimeDateTimeWithTimeZone, Uuid},
    sea_query::LockType,
};
use serde::Deserialize;
use serde_json::{Value, json};
use utoipa::{IntoParams, ToSchema};

use super::{Device, DeviceState, device_example, enrolment_code};
use crate::{
    api::{
        envelope::{Meta, array_result, object_result, success_body},
        error::{
            ApiError, DatabaseUnavailable, Internal, InvalidBodyOrPathRequest, InvalidQueryRequest,
            NotSignedIn, PayloadTooLarge, PermissionRefused, WriteRefused, database_error,
            invalid_query, response_examples, response_type,
        },
        fields::{display_text, path_uuid},
        json::ApiJson,
        paging::{Paging, sort_key},
        principal::Principal,
        query::ApiQuery,
        read_only::ensure_writable,
        subscription::utc_text,
    },
    audit::{Actor, Changes},
    db::{Database, TenantTx, entity::device},
    identity::Session,
    permission::Permission,
};

const NAME_MAX: usize = 100;

/// Request body of `updateDevice`.
#[derive(Deserialize, ToSchema)]
pub(in crate::api) struct DeviceUpdate {
    /// New label in the back office. 1 to 100 characters, no blank at either end and no control character. Not unique.
    #[schema(min_length = 1, max_length = 100, examples("Kasir depan"))]
    name: String,
}

/// Query of `listDevices`.
#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(rename_all = "camelCase")]
pub(in crate::api) struct DeviceListQuery {
    /// The page, counted from 1. Default 1.
    #[param(minimum = 1, example = 1)]
    page: Option<u64>,
    /// How many devices a page holds, 1 to 200. Default 50.
    #[param(minimum = 1, maximum = 200, example = 50)]
    page_size: Option<u64>,
    /// `name`, `enrolledAt` or `lastContactAt`, with `-` in front for descending order. Default `name`.
    #[param(example = "name")]
    sort: Option<String>,
    /// Only the devices of this outlet.
    #[param(format = "uuid", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca0")]
    outlet_id: Option<String>,
    /// Only the devices in this state at the time of the call. Absent lists every state.
    #[param(inline, example = "active")]
    state: Option<DeviceState>,
}

success_body!(
    pub(in crate::api) DeviceBody,
    "Body of a successful response that returns one device.",
    Device,
    object_result(Device::name(), "The device.", device_example())
);

success_body!(
    pub(in crate::api) DeviceListBody,
    "Body of a successful response that returns a page of devices.",
    Vec<Device>,
    array_result(
        Device::name(),
        "The devices of the page.",
        json!([device_example()])
    )
);

response_examples!(
    pub(in crate::api) ListDevicesRefused,
    "The user lacks `devices.view` (`E-110011`), or `outletId` is not an outlet the user works in (`E-180002`).",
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
    pub(in crate::api) RevokeDeviceRefused,
    "A request from another site or without a matching CSRF token (`E-110007`), or a user who lacks `devices.manage` (`E-110011`).",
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
    ]
);

response_type!(
    pub(in crate::api) DeviceMissing,
    ApiError::DeviceNotFound,
    "The device does not exist, belongs to another tenant, or is in an outlet the user does not work in (`E-170001`)."
);

// A device the caller may see. A write locks the row, so two writes of one device run one after the other and the second sees what the first wrote.
pub(in crate::api) async fn find(
    tx: &TenantTx,
    session: &Session,
    device_id: Uuid,
    lock: bool,
) -> Result<device::Model, ApiError> {
    let mut select = device::Entity::find_by_id((tx.tenant_id(), device_id))
        .filter(session.outlet_filter(device::Column::OutletId));
    if lock {
        select = select.lock(LockType::NoKeyUpdate);
    }
    select
        .one(tx)
        .await
        .map_err(database_error)?
        .ok_or(ApiError::DeviceNotFound)
}

fn single(device: Device) -> Json<DeviceBody> {
    Json(DeviceBody::new(device, Meta::default()))
}

fn sort_order(raw: Option<&str>) -> Result<(device::Column, Order), Response> {
    let raw = raw.unwrap_or("name");
    let (order, name) = raw
        .strip_prefix('-')
        .map_or((Order::Asc, raw), |name| (Order::Desc, name));
    let column = match name {
        "name" => device::Column::Name,
        "enrolledAt" => device::Column::EnrolledAt,
        "lastContactAt" => device::Column::LastContactAt,
        _ => {
            return Err(invalid_query(
                "sort",
                "`sort` is `name`, `enrolledAt` or `lastContactAt`, with `-` in front for descending order."
                    .to_owned(),
            ));
        }
    };
    Ok((column, order))
}

#[utoipa::path(
    get,
    path = "/devices",
    operation_id = "listDevices",
    tag = crate::api::DEVICES_TAG,
    summary = "List the cashier devices the user can see",
    description = "Returns one page of the devices of the outlets the user works in, and `meta.total` counts only those. It needs `devices.view`. An `outletId` that the user does not work in, an unknown one included, answers 403 `E-180002`. `state` is the state a device has at the time of the call, and it filters before the page is cut. The order is `sort`, then `id`.",
    params(DeviceListQuery),
    security(("session" = [])),
    responses(
        (status = OK, description = "A page of devices.", body = DeviceListBody),
        (status = BAD_REQUEST, response = inline(InvalidQueryRequest)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(ListDevicesRefused)),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(in crate::api) async fn list_devices(
    principal: Principal,
    State(database): State<Database>,
    query: Result<ApiQuery<DeviceListQuery>, Response>,
) -> Result<Json<DeviceListBody>, Response> {
    principal.require(Permission::DevicesView)?;
    let ApiQuery(query) = query?;
    let paging = Paging::new(query.page, query.page_size)?;
    let (column, order) = sort_order(query.sort.as_deref())?;
    let outlet_id = query
        .outlet_id
        .as_deref()
        .map(|id| path_uuid(id, "outletId"))
        .transpose()?;
    let session = &principal.session;
    if outlet_id.is_some_and(|id| !session.outlet_ids.contains(&id)) {
        return Err(ApiError::OutletOutOfScope.into());
    }
    let now = TimeDateTimeWithTimeZone::now_utc();

    let mut select = device::Entity::find().filter(session.outlet_filter(device::Column::OutletId));
    if let Some(outlet_id) = outlet_id {
        select = select.filter(device::Column::OutletId.eq(outlet_id));
    }
    if let Some(state) = query.state {
        select = select.filter(state.holds(now));
    }
    let select = select
        .order_by(sort_key(column), order)
        .order_by_asc(device::Column::Id);

    let tx = TenantTx::begin(&database, session.tenant_id)
        .await
        .map_err(database_error)?;
    let (rows, total) = paging.fetch(&tx, select).await?;
    tx.commit().await.map_err(database_error)?;
    let devices = rows.into_iter().map(|row| Device::new(row, now)).collect();
    Ok(Json(DeviceListBody::new(devices, paging.meta(total))))
}

#[utoipa::path(
    get,
    path = "/devices/{deviceId}",
    operation_id = "getDevice",
    tag = crate::api::DEVICES_TAG,
    summary = "Get a cashier device",
    description = "Returns one device, revoked or not. It needs `devices.view`. A device that does not exist, belongs to another tenant, or is in an outlet the user does not work in answers 404 `E-170001`.",
    params(("deviceId" = String, Path, format = "uuid", description = "The device.", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d10")),
    security(("session" = [])),
    responses(
        (status = OK, description = "The device.", body = DeviceBody),
        (status = BAD_REQUEST, response = inline(InvalidQueryRequest)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(PermissionRefused)),
        (status = NOT_FOUND, response = inline(DeviceMissing)),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(in crate::api) async fn get_device(
    principal: Principal,
    State(database): State<Database>,
    Path(device_id): Path<String>,
) -> Result<Json<DeviceBody>, Response> {
    principal.require(Permission::DevicesView)?;
    let device_id = path_uuid(&device_id, "deviceId")?;
    let session = &principal.session;
    let now = TimeDateTimeWithTimeZone::now_utc();

    let tx = TenantTx::begin(&database, session.tenant_id)
        .await
        .map_err(database_error)?;
    let row = find(&tx, session, device_id, false).await?;
    tx.commit().await.map_err(database_error)?;
    Ok(single(Device::new(row, now)))
}

#[utoipa::path(
    patch,
    path = "/devices/{deviceId}",
    operation_id = "updateDevice",
    tag = crate::api::DEVICES_TAG,
    summary = "Rename a cashier device",
    description = "Changes the name of a device, which is all that can change. It needs `devices.manage`. The name has the rules of `name` of the device, else `E-100005` on that field. A device that does not exist, belongs to another tenant, or is in an outlet the user does not work in answers 404 `E-170001`. A name equal to the current one changes nothing and records no audit entry. A tenant in `read_only` gets 403 `E-100010`. The write is recorded as `device.update`, with the name before and after.",
    params(("deviceId" = String, Path, format = "uuid", description = "The device.", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d10")),
    request_body(
        content = DeviceUpdate,
        description = "The new name.",
        example = json!({"name": "Kasir depan"}),
    ),
    security(("session" = [], "csrf" = [])),
    responses(
        (status = OK, description = "The device after the change.", body = DeviceBody),
        (status = BAD_REQUEST, response = inline(InvalidBodyOrPathRequest)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(WriteRefused)),
        (status = NOT_FOUND, response = inline(DeviceMissing)),
        (status = PAYLOAD_TOO_LARGE, response = PayloadTooLarge),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(in crate::api) async fn update_device(
    principal: Principal,
    State(database): State<Database>,
    Path(device_id): Path<String>,
    body: Result<ApiJson<DeviceUpdate>, Response>,
) -> Result<Json<DeviceBody>, Response> {
    principal.require(Permission::DevicesManage)?;
    let ApiJson(body) = body?;
    let device_id = path_uuid(&device_id, "deviceId")?;
    let name = display_text(body.name, "name", NAME_MAX)?;
    let session = &principal.session;
    let now = TimeDateTimeWithTimeZone::now_utc();

    let tx = TenantTx::begin(&database, session.tenant_id)
        .await
        .map_err(database_error)?;
    ensure_writable(&tx).await?;
    let mut row = find(&tx, session, device_id, true).await?;
    if row.name != name {
        let mut changes = Changes::default();
        changes.record("name", row.name.as_str(), name.as_str());
        let mut active = row.into_active_model();
        active.name = Set(name);
        row = active.update(&tx).await.map_err(database_error)?;
        changes
            .write(
                &tx,
                Actor::Staff(session.staff_id),
                "device.update",
                "device",
                device_id,
            )
            .await
            .map_err(database_error)?;
    }
    tx.commit().await.map_err(database_error)?;
    Ok(single(Device::new(row, now)))
}

#[utoipa::path(
    post,
    path = "/devices/{deviceId}/revoke",
    operation_id = "revokeDevice",
    tag = crate::api::DEVICES_TAG,
    summary = "Revoke a cashier device",
    description = "Revokes a device at once, for a till that is lost or retired. It needs `devices.manage`. A revoked device gets 403 `E-170005` on every route except `pushOperations` and `refreshDeviceToken`, and no enrolment code can enrol it again. Its credential is kept, so it can push the operations it has not sent and then wipe itself. Do not revoke a till that is only signed out (`E-170004`): it cannot push any more, and after the revoke no code can enrol it again, so its unsent sales could never be booked. Make an enrolment code for that device instead. Its live enrolment codes end in the same transaction. Its letter is free for a later enrolment, and its outlet can be archived. A device that is revoked already is returned as it is, with the first `revokedAt`, so a repeat is safe, and only the first revoke is recorded, as `device.revoke`. A device that does not exist, belongs to another tenant, or is in an outlet the user does not work in answers 404 `E-170001`. It works when the tenant is `read_only`, because it only removes access.",
    params(("deviceId" = String, Path, format = "uuid", description = "The device.", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d10")),
    security(("session" = [], "csrf" = [])),
    responses(
        (status = OK, description = "The device after the call, with `state` `revoked`.", body = DeviceBody),
        (status = BAD_REQUEST, response = inline(InvalidQueryRequest)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(RevokeDeviceRefused)),
        (status = NOT_FOUND, response = inline(DeviceMissing)),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(in crate::api) async fn revoke_device(
    principal: Principal,
    State(database): State<Database>,
    Path(device_id): Path<String>,
) -> Result<Json<DeviceBody>, Response> {
    principal.require(Permission::DevicesManage)?;
    let device_id = path_uuid(&device_id, "deviceId")?;
    let session = &principal.session;
    let now = TimeDateTimeWithTimeZone::now_utc();

    // No `ensure_writable`: a lapsed tenant may still cut a till off (`docs/contract/conventions.md`,
    // "Read-only tenant").
    let tx = TenantTx::begin(&database, session.tenant_id)
        .await
        .map_err(database_error)?;
    let mut row = find(&tx, session, device_id, true).await?;
    if row.revoked_at.is_none() {
        row = device::Entity::update_many()
            // Read under the row lock, so a push that held it has a `last_sync_at` before the revoke.
            .col_expr(device::Column::RevokedAt, Expr::cust("clock_timestamp()"))
            .filter(device::Column::Id.eq(device_id))
            .exec_with_returning(&tx)
            .await
            .map_err(database_error)?
            .into_iter()
            .next()
            .ok_or_else(|| {
                tracing::error!(%device_id, "a device that was revoked is not there after its update");
                ApiError::Internal
            })?;
        enrolment_code::end_codes_of_device(&tx, device_id, now).await?;
        let mut changes = Changes::default();
        changes.record("revokedAt", Value::Null, row.revoked_at.map(utc_text));
        changes
            .write(
                &tx,
                Actor::Staff(session.staff_id),
                "device.revoke",
                "device",
                device_id,
            )
            .await
            .map_err(database_error)?;
    }
    tx.commit().await.map_err(database_error)?;
    Ok(single(Device::new(row, now)))
}
