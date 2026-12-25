// `pullChanges` (`docs/contract/sync.md`, "pullChanges"): what a cashier device downloads to keep
// its reference data, by a cursor that skips nothing.
//
// The order of the reads is the whole proof that no change is skipped. A writer takes the next
// version of its tenant as its last statement, and the lock on the counter row lasts to its commit
// (`change.rs`), so the committed versions are always 1 to `v`. A pull therefore reads `v` first,
// then the changes up to `v`. The purge horizon is read after the change rows: a purge that commits
// between the two reads is seen, and one that commits later removed rows the pull had already read.

use std::collections::HashMap;

use axum::{Json, extract::State, http::HeaderMap, response::Response};
use sea_orm::{
    ConnectionTrait, DbBackend, EntityTrait, Statement,
    prelude::{TimeDateTimeWithTimeZone, Uuid},
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use utoipa::{ToSchema, openapi::Schema};

use super::{
    body::{
        self, Body, DeviceIngredient, DeviceItem, DeviceModifier, DeviceModifierGroup,
        DeviceOutletConfig, DeviceSaleRefund, DeviceStaffProfile, Puller, Which,
    },
    change::{SyncChangeAction, SyncEntityType},
    contact,
    cursor::{self, Cursor},
    state::SyncDeviceState,
};
use crate::{
    api::{
        categories::Category,
        devices::principal::DevicePrincipal,
        discounts::Discount,
        envelope::{Meta, array_result, nullable_result, object_result, success_body},
        error::{
            ApiError, DatabaseUnavailable, Internal, NotSignedIn, PayloadTooLarge, database_error,
            invalid_field, response_examples, response_type,
        },
        json::ApiJson,
        roles::Role,
        shifts::CashMovement,
        subscription::{self, utc_text},
    },
    client_version::{ClientVersion, MinVersions},
    db::{Database, TenantTx, entity::device},
    photos::PhotoUrls,
};

const X_LUMIO_APP: &str = "x-lumio-app";
// The schema attributes of `SyncPullRequest` take literals only, so the test at the end of this
// file keeps them equal to these.
const DEFAULT_LIMIT: usize = 200;
const MAX_LIMIT: usize = 500;
pub(super) const DEVICE_EPOCH_MAX_LEN: usize = 64;
const CURSOR_MAX_LEN: usize = 512;

/// The app that makes the call, which decides the minimum version it is held to.
///
/// - `cashier-android`: the Android cashier app.
/// - `cashier-desktop`: the desktop cashier app.
#[derive(Clone, Copy, ToSchema)]
#[schema(examples("cashier-android"))]
pub(in crate::api) enum ClientApp {
    #[schema(rename = "cashier-android")]
    CashierAndroid,
    #[schema(rename = "cashier-desktop")]
    CashierDesktop,
}

impl ClientApp {
    pub(super) fn from_headers(headers: &HeaderMap) -> Result<Self, Response> {
        match headers
            .get(X_LUMIO_APP)
            .and_then(|value| value.to_str().ok())
        {
            Some("cashier-android") => Ok(Self::CashierAndroid),
            Some("cashier-desktop") => Ok(Self::CashierDesktop),
            _ => Err(ApiError::InvalidQuery.into_response_in_field(X_LUMIO_APP)),
        }
    }

    pub(super) fn minimum(self, versions: &MinVersions) -> &ClientVersion {
        match self {
            Self::CashierAndroid => &versions.cashier_android,
            Self::CashierDesktop => &versions.cashier_desktop,
        }
    }
}

/// Request body of `pullChanges`.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(in crate::api) struct SyncPullRequest {
    /// The enrolment the device holds, as `enrolDevice` returned it in `deviceEpoch`. A value that is not the current enrolment answers 409 `E-200001`.
    #[schema(
        min_length = 1,
        max_length = 64,
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d30")
    )]
    device_epoch: String,
    /// The version of the app, such as `1.4.2`: 1 to 4 numbers of up to 9 digits, separated by dots.
    #[schema(min_length = 1, max_length = 39, examples("1.4.2"))]
    client_version: String,
    /// The `nextCursor` of the last page stored. Null for the first sync. A cursor the server does not accept starts a full download, so a client never needs to read it.
    #[schema(max_length = 512, examples(json!(null)))]
    cursor: Option<String>,
    /// Most changes in one page.
    #[schema(format = Int32, minimum = 1, maximum = 500, default = 200, examples(200))]
    limit: Option<i32>,
}

// A request whose fields passed their rules.
struct Checked {
    device_epoch: String,
    client_version: ClientVersion,
    cursor: Option<String>,
    limit: usize,
}

// The rules of the two fields that a pull and a push both take.
pub(super) fn check_device_epoch(device_epoch: &str) -> Result<(), Response> {
    if (1..=DEVICE_EPOCH_MAX_LEN).contains(&device_epoch.chars().count()) {
        return Ok(());
    }
    Err(invalid_field(
        "deviceEpoch",
        format!("`deviceEpoch` is 1 to {DEVICE_EPOCH_MAX_LEN} characters."),
    ))
}

pub(super) fn check_client_version(client_version: &str) -> Result<ClientVersion, Response> {
    ClientVersion::parse(client_version).ok_or_else(|| {
        invalid_field(
            "clientVersion",
            "`clientVersion` is 1 to 4 numbers of up to 9 digits, separated by dots, such as `1.4.2`.".to_owned(),
        )
    })
}

impl SyncPullRequest {
    fn check(self) -> Result<Checked, Response> {
        check_device_epoch(&self.device_epoch)?;
        let client_version = check_client_version(&self.client_version)?;
        if self
            .cursor
            .as_ref()
            .is_some_and(|cursor| cursor.chars().count() > CURSOR_MAX_LEN)
        {
            return Err(invalid_field(
                "cursor",
                format!("`cursor` is at most {CURSOR_MAX_LEN} characters."),
            ));
        }
        let limit = match self.limit {
            None => DEFAULT_LIMIT,
            Some(limit) => usize::try_from(limit)
                .ok()
                .filter(|limit| (1..=MAX_LIMIT).contains(limit))
                .ok_or_else(|| {
                    invalid_field(
                        "limit",
                        format!("`limit` is a whole number from 1 to {MAX_LIMIT}."),
                    )
                })?,
        };
        Ok(Checked {
            device_epoch: self.device_epoch,
            client_version,
            cursor: self.cursor,
            limit,
        })
    }
}

/// One record that changed, in its latest state for this device.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(in crate::api) struct SyncPullChange {
    #[schema(inline)]
    entity: SyncEntityType,
    #[schema(inline)]
    action: SyncChangeAction,
    /// Record id.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca0")
    )]
    id: String,
    /// The version of the tenant that stamped the record. In the pages of a full download it is the version the download was fixed at. A device only stores it.
    #[schema(format = Int64, minimum = 0, examples(42))]
    version: i64,
    #[schema(schema_with = outlet_body)]
    outlet: Option<DeviceOutletConfig>,
    #[schema(schema_with = role_body)]
    role: Option<Role>,
    #[schema(schema_with = staff_profile_body)]
    staff_profile: Option<DeviceStaffProfile>,
    #[schema(schema_with = discount_body)]
    discount: Option<Discount>,
    #[schema(schema_with = category_body)]
    category: Option<Category>,
    #[schema(schema_with = item_body)]
    item: Option<DeviceItem>,
    #[schema(schema_with = modifier_group_body)]
    modifier_group: Option<DeviceModifierGroup>,
    #[schema(schema_with = modifier_body)]
    modifier: Option<DeviceModifier>,
    #[schema(schema_with = cash_refund_body)]
    cash_refund: Option<CashMovement>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(schema_with = ingredient_body)]
    ingredient: Option<DeviceIngredient>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(schema_with = sale_refund_body)]
    sale_refund: Option<DeviceSaleRefund>,
}

pub(super) fn device_state_example() -> serde_json::Value {
    json!({
        "status": "active",
        "subscription": subscription::example(),
        "deviceSellingAllowed": true,
        "offlineLockAt": "2026-12-27T09:00:00.000Z",
        "minClientVersion": "1.4.0",
        "updateRequired": false,
    })
}

fn device_state() -> Schema {
    object_result(
        "SyncDeviceState",
        "The state the device must obey: its status, the subscription, whether it may sell, when it locks and whether the app must be updated.",
        device_state_example(),
    )
}

fn changes() -> Schema {
    array_result(
        "SyncPullChange",
        "The latest state of each record changed after the cursor. A device must accept any order inside one page.",
        json!([]),
    )
}

// A body is a reference or null, and a reference cannot carry a description of its own.
pub(super) fn nullable_body(name: &str, description: &str) -> Schema {
    nullable_result(name, description, serde_json::Value::Null)
}

fn outlet_body() -> Schema {
    nullable_body(
        "DeviceOutletConfig",
        "Filled when `entity` is `outlet` and `action` is `upsert`, else null.",
    )
}

fn role_body() -> Schema {
    nullable_body(
        "Role",
        "Filled when `entity` is `role` and `action` is `upsert`, else null. It has the version of the role, so permission checks work offline.",
    )
}

fn staff_profile_body() -> Schema {
    nullable_body(
        "DeviceStaffProfile",
        "Filled when `entity` is `staff_profile` and `action` is `upsert`, else null.",
    )
}

fn discount_body() -> Schema {
    nullable_body(
        "Discount",
        "Filled when `entity` is `discount` and `action` is `upsert`, else null.",
    )
}

fn category_body() -> Schema {
    nullable_body(
        "Category",
        "Filled when `entity` is `category` and `action` is `upsert`, else null.",
    )
}

fn item_body() -> Schema {
    nullable_body(
        "DeviceItem",
        "Filled when `entity` is `item` and `action` is `upsert`, else null.",
    )
}

fn modifier_group_body() -> Schema {
    nullable_body(
        "DeviceModifierGroup",
        "Filled when `entity` is `modifier_group` and `action` is `upsert`, else null.",
    )
}

fn modifier_body() -> Schema {
    nullable_body(
        "DeviceModifier",
        "Filled when `entity` is `modifier` and `action` is `upsert`, else null.",
    )
}

fn cash_refund_body() -> Schema {
    nullable_body(
        "CashMovement",
        "Filled when `entity` is `cash_refund` and `action` is `upsert`, else null. It is cash paid back from a shift of this device, so the device adds it to the cash refunds of that shift once, by `id`, which is the id of the refund. A refund that the device made itself has the same id, and when the amounts differ this one is right. A refund that the device pushed is not sent, except in a full download. A cash refund of another device is never sent, and a cash refund is never a `delete`.",
    )
}

fn ingredient_body() -> Schema {
    nullable_body(
        "DeviceIngredient",
        "Filled when `entity` is `ingredient` and `action` is `upsert`, else absent. Only the desktop cashier gets it.",
    )
}

fn sale_refund_body() -> Schema {
    nullable_body(
        "DeviceSaleRefund",
        "Filled when `entity` is `sale_refund` and `action` is `upsert`, else absent. It is a refund of a sale that this device made, whoever refunded and by any tender. The device counts what is left of each line from its own refunds and these, each once by `id`. A refund of the sale of another device is never sent, and a refund is never a `delete`.",
    )
}

impl SyncPullChange {
    fn new(entity: SyncEntityType, id: Uuid, version: i64, body: Option<Body>) -> Self {
        let action = if body.is_some() {
            SyncChangeAction::Upsert
        } else {
            SyncChangeAction::Delete
        };
        let mut change = Self {
            entity,
            action,
            id: id.to_string(),
            version,
            outlet: None,
            role: None,
            staff_profile: None,
            discount: None,
            category: None,
            item: None,
            modifier_group: None,
            modifier: None,
            cash_refund: None,
            ingredient: None,
            sale_refund: None,
        };
        match body {
            Some(Body::Outlet(outlet)) => change.outlet = Some(outlet),
            Some(Body::Role(role)) => change.role = Some(role),
            Some(Body::StaffProfile(profile)) => change.staff_profile = Some(profile),
            Some(Body::Discount(discount)) => change.discount = Some(discount),
            Some(Body::Category(category)) => change.category = Some(category),
            Some(Body::Item(item)) => change.item = Some(item),
            Some(Body::ModifierGroup(group)) => change.modifier_group = Some(group),
            Some(Body::Modifier(modifier)) => change.modifier = Some(modifier),
            Some(Body::CashRefund(movement)) => change.cash_refund = Some(movement),
            Some(Body::Ingredient(ingredient)) => change.ingredient = Some(ingredient),
            Some(Body::SaleRefund(refund)) => change.sale_refund = Some(refund),
            None => {}
        }
        change
    }
}

/// One page of what a device pulls.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(in crate::api) struct SyncPullResult {
    /// True when this page starts a full download, which replaces the reference data of the device. The device keeps selling with the data it holds, stores the pages beside it and replaces the old data in the local transaction of the page with `hasMore` false, and a new `reset` true starts over. After a new enrolment it deletes the old data first and sells only after that last page. It is sent for a null cursor, a cursor older than the 30 days that deletions are kept, and a cursor that is unknown, malformed or from another enrolment, and after a restore of the server. Only the first page of a full download has it. In the local transaction of that page the device also puts back into its outbox every stock record it still keeps, and every operation it still keeps that it made under its current `deviceId`, as `pushOperations` says.
    #[schema(examples(false))]
    reset: bool,
    #[schema(schema_with = changes)]
    changes: Vec<SyncPullChange>,
    /// Store it in the same local transaction as `changes`, and send it as `cursor` in the next call.
    #[schema(
        min_length = 1,
        max_length = 512,
        examples("v8.3f9a21c4.0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d30.c.42")
    )]
    next_cursor: String,
    /// True when another page follows. Keep pulling until it is false.
    #[schema(examples(false))]
    has_more: bool,
    /// The server clock when the answer was made. The till counts on from it for every time it sends, `soldAt` and the `occurredAt` of a stock record included.
    #[schema(format = DateTime, examples("2026-12-20T09:00:00.000Z"))]
    server_time: String,
    #[schema(schema_with = device_state)]
    device_state: SyncDeviceState,
}

success_body!(
    pub(in crate::api) SyncPullBody,
    "Body of a successful response that returns a page of changes.",
    SyncPullResult,
    object_result(
        "SyncPullResult",
        "One page of changes, with the state the device must obey.",
        json!({
            "reset": false,
            "changes": [{
                "entity": "role",
                "action": "upsert",
                "id": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8cb1",
                "version": 42,
                "outlet": null,
                "role": {
                    "id": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8cb1",
                    "name": "Cashier",
                    "isOwner": false,
                    "permissions": ["sales.sell"],
                    "version": 1,
                    "createdAt": "2026-12-19T09:00:00.000Z",
                    "updatedAt": "2026-12-19T09:00:00.000Z",
                },
                "staffProfile": null,
                "discount": null,
                "category": null,
                "item": null,
                "modifierGroup": null,
                "modifier": null,
                "cashRefund": null,
            }],
            "nextCursor": "v8.3f9a21c4.0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d30.c.42",
            "hasMore": false,
            "serverTime": "2026-12-20T09:00:00.000Z",
            "deviceState": device_state_example(),
        })
    )
);

response_examples!(
    PullRefused,
    "The body is not valid JSON, does not match the schema, or breaks a rule of one field (`E-100005`, which names the field), or the `x-lumio-app` header is missing or not one of the two values (`E-100008`).",
    [
        ("invalidBody", "The body is refused.", ApiError::InvalidBody),
        (
            "invalidApp",
            "The `x-lumio-app` header is refused.",
            ApiError::InvalidQuery
        ),
    ]
);

response_type!(
    PullDeviceRevoked,
    ApiError::DeviceRevoked,
    "The device is revoked (`E-170005`). It may push its queue, then it must wipe its local data."
);

response_type!(
    pub(super) StaleEpoch,
    ApiError::StaleDeviceEpoch,
    "The `deviceEpoch` is not the current enrolment of the device (`E-200001`). The device was reset or enrolled again, so it stops and asks for a new enrolment."
);

#[utoipa::path(
    post,
    path = "/sync/pull",
    operation_id = "pullChanges",
    tag = crate::api::SYNC_TAG,
    summary = "Pull the reference data of the outlet of the device",
    description = "Returns the outlet of the device, every role of the tenant, every active discount, category and modifier group of the tenant, the active options of the active modifier groups, the active items that the outlet sells, the active staff profiles that work in the outlet, the cash refunds paid out of the shifts of the device and the refunds of the sales that the device made in the outlet, and for `cashier-desktop` the active ingredients, as the changes after `cursor`, in pages of at most `limit`. A null or refused cursor starts a full download, whose first page has `reset` true and whose rows all have the version the download was fixed at. A record that was deleted, archived, deactivated or taken out of the outlet arrives as `delete`. A cash refund arrives only as `upsert`, once, to the device whose shift it was paid from, in `cashRefund`, and the full download holds the cash refunds of the open shifts of the device. A refund of a sale that the device made arrives as `upsert` in `saleRefund`, whatever its tender, and the full download holds those of the sales of the last 14 days. A refund that the device itself pushed for its own sale is in no page of changes. Send each `nextCursor` back until `hasMore` is false, and store it in the same local transaction as the page. A cursor older than the 30 days deletions are kept starts a full download. The call is contact: the server writes `lastContactAt` of the device at most once a minute, and `deviceState.offlineLockAt` is that time plus 7 days. It works when the tenant is `read_only` and when the device is locked, and it unlocks the device. A revoked device gets 403 `E-170005`. A `deviceEpoch` that is not the current enrolment gets 409 `E-200001`, and nothing is written. The `x-lumio-app` header says which app calls, which decides `minClientVersion` and what is sent: only `cashier-desktop` gets the entity `ingredient` and the `costAmount` and `recipeLines` of an item, and the header is taken as sent. A `clientVersion` below it gets `updateRequired` true and the pull works as usual.",
    params(("x-lumio-app" = ClientApp, Header, description = "The app that calls: `cashier-android` or `cashier-desktop`.", example = "cashier-android")),
    request_body(
        content = SyncPullRequest,
        description = "The enrolment, the app version, the cursor and the page size.",
        example = json!({
            "deviceEpoch": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d30",
            "clientVersion": "1.4.2",
            "cursor": null,
            "limit": 200,
        }),
    ),
    security(("device" = [])),
    responses(
        (status = OK, description = "One page of changes.", body = SyncPullBody),
        (status = BAD_REQUEST, response = inline(PullRefused)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(PullDeviceRevoked)),
        (status = CONFLICT, response = inline(StaleEpoch)),
        (status = PAYLOAD_TOO_LARGE, response = PayloadTooLarge),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(in crate::api) async fn pull_changes(
    State(database): State<Database>,
    State(min_versions): State<MinVersions>,
    State(photos): State<Option<PhotoUrls>>,
    principal: DevicePrincipal,
    headers: HeaderMap,
    body: Result<ApiJson<SyncPullRequest>, Response>,
) -> Result<Json<SyncPullBody>, Response> {
    let ApiJson(request) = body?;
    let checked = request.check()?;
    let app = ClientApp::from_headers(&headers)?;
    let session = &principal.session;
    // Compared as text on purpose: a device that sends an epoch in any other spelling does not
    // hold the enrolment it names.
    if checked.device_epoch != session.epoch.to_string() {
        return Err(ApiError::StaleDeviceEpoch.into());
    }

    let tx = TenantTx::begin(&database, session.tenant_id)
        .await
        .map_err(database_error)?;
    let device = touch(&tx, session.device_id, session.epoch).await?;
    let cursor = cursor::parse(checked.cursor.as_deref(), app, session.epoch);
    let puller = Puller {
        app,
        device_id: session.device_id,
        outlet_id: session.outlet_id,
        device_letter: device.device_letter.clone(),
        photos,
    };
    let page = read(&tx, &puller, session.epoch, cursor, checked.limit).await?;
    let state = SyncDeviceState::new(
        device.revoked_at,
        device.last_contact_at,
        subscription::load_in(&tx).await?,
        &checked.client_version,
        app.minimum(&min_versions),
    );
    tx.commit().await.map_err(database_error)?;
    Ok(Json(SyncPullBody::new(
        SyncPullResult {
            reset: page.reset,
            changes: page.changes,
            next_cursor: page.next_cursor,
            has_more: page.has_more,
            server_time: utc_text(TimeDateTimeWithTimeZone::now_utc()),
            device_state: state,
        },
        Meta::default(),
    )))
}

async fn touch(tx: &TenantTx, device_id: Uuid, epoch: Uuid) -> Result<device::Model, Response> {
    contact::record(tx, device_id)
        .await
        .map_err(database_error)?;
    let device = device::Entity::find_by_id((tx.tenant_id(), device_id))
        .one(tx)
        .await
        .map_err(database_error)?
        .ok_or(ApiError::NotSignedIn)?;
    // An enrolment that committed after the credential was read: the token belongs to the old one.
    if device.epoch != epoch {
        return Err(ApiError::NotSignedIn.into());
    }
    // A revoke that committed after the credential was read.
    if device.revoked_at.is_some() {
        return Err(ApiError::DeviceRevoked.into());
    }
    Ok(device)
}

struct Page {
    reset: bool,
    changes: Vec<SyncPullChange>,
    next_cursor: String,
    has_more: bool,
}

async fn read(
    tx: &TenantTx,
    puller: &Puller,
    epoch: Uuid,
    cursor: Cursor,
    limit: usize,
) -> Result<Page, ApiError> {
    let version = current_version(tx).await?;
    match cursor {
        Cursor::Changes { after } if after <= version => {
            let rows = change_rows(tx, puller, after, version, limit).await?;
            // After the change rows, as the head of this file says.
            if after >= purged_through(tx).await? {
                return changes_page(tx, puller, epoch, version, rows, limit).await;
            }
        }
        // A snapshot reads no change row, so its own horizon check needs no order. One taken before
        // a purge is started again, as a cursor of changes is: it would end on a cursor that resets.
        Cursor::Snapshot { at, last } if at <= version && at >= purged_through(tx).await? => {
            return snapshot_page(tx, puller, epoch, at, Some(last), limit).await;
        }
        _ => {}
    }
    snapshot_page(tx, puller, epoch, version, None, limit).await
}

// The last version handed out to the tenant. A tenant that never wrote has no counter row.
async fn current_version(tx: &TenantTx) -> Result<i64, ApiError> {
    counter(tx, "select coalesce(max(v), 0) from tenant_change_seq").await
}

// The highest version whose deletion the purge may have removed.
async fn purged_through(tx: &TenantTx) -> Result<i64, ApiError> {
    counter(
        tx,
        "select coalesce(max(purged_through), 0) from tenant_change_seq",
    )
    .await
}

async fn counter(tx: &TenantTx, sql: &str) -> Result<i64, ApiError> {
    let row = tx
        .query_one_raw(Statement::from_string(DbBackend::Postgres, sql))
        .await
        .map_err(database_error)?
        .ok_or_else(|| {
            tracing::error!("an aggregate query returned no row");
            ApiError::Internal
        })?;
    row.try_get_by_index(0).map_err(database_error)
}

struct ChangeRow {
    entity: SyncEntityType,
    id: Uuid,
    version: i64,
}

// The latest version of each record of this device in the window, oldest first, one row more than
// `limit` so the caller can tell whether another page follows. A record that has a row in the nil
// scope and in the scope of the outlet appears once, at its highest version.
// `distinct on` sorts every row after the cursor before it takes a page. Items and categories sit
// in the nil scope, so every device reads them, and that sort is cheap at release 1 scale. Look at
// it again when a pull of a tenant with more than about 20,000 `sync_change` rows after its oldest
// live cursor takes over 100 ms. The fix would read the two scopes apart, each in order of version,
// join them with `union all` and drop the older row of a record in Rust.
async fn change_rows(
    tx: &TenantTx,
    puller: &Puller,
    after: i64,
    up_to: i64,
    limit: usize,
) -> Result<Vec<ChangeRow>, ApiError> {
    // One row more than the page, to tell whether another follows. An integer, so it is formatted
    // into the statement and not bound.
    let fetch = limit + 1;
    // Android knows no ingredient, and a change it never gets must not take a place on its page.
    let known = match puller.app {
        ClientApp::CashierDesktop => "",
        ClientApp::CashierAndroid => "and entity <> 'ingredient'",
    };
    let rows = tx
        .query_all_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            format!(
                "select entity, record_id, version from (
                     select distinct on (entity, record_id) entity, record_id, version
                     from sync_change
                     where scope_outlet_id in ($1, $2) and version > $3 and version <= $4 {known}
                     order by entity, record_id, version desc
                 ) latest
                 order by version
                 limit {fetch}"
            ),
            [
                Uuid::nil().into(),
                puller.outlet_id.into(),
                after.into(),
                up_to.into(),
            ],
        ))
        .await
        .map_err(database_error)?;
    rows.iter()
        .map(|row| {
            let name: String = row.try_get("", "entity").map_err(database_error)?;
            Ok(ChangeRow {
                entity: SyncEntityType::from_name(&name).ok_or_else(|| {
                    tracing::error!(entity = name, "the change log has an unknown entity");
                    ApiError::Internal
                })?,
                id: row.try_get("", "record_id").map_err(database_error)?,
                version: row.try_get("", "version").map_err(database_error)?,
            })
        })
        .collect()
}

async fn changes_page(
    tx: &TenantTx,
    puller: &Puller,
    epoch: Uuid,
    version: i64,
    mut rows: Vec<ChangeRow>,
    limit: usize,
) -> Result<Page, ApiError> {
    let has_more = rows.len() > limit;
    rows.truncate(limit);
    let mut bodies: HashMap<(SyncEntityType, Uuid), Body> = HashMap::new();
    for entity in SyncEntityType::ALL {
        let ids: Vec<Uuid> = rows
            .iter()
            .filter(|row| row.entity == entity)
            .map(|row| row.id)
            .collect();
        if ids.is_empty() {
            continue;
        }
        for (id, body) in body::load(tx, puller, entity, Which::Ids(&ids)).await? {
            bodies.insert((entity, id), body);
        }
    }
    let next = match (has_more, rows.last()) {
        (true, Some(last)) => last.version,
        _ => version,
    };
    // A record the device may not see now is a delete, whatever the writer saw. A cash refund and a
    // refund of a sale are the exceptions: each is stamped for every device of the outlet and only
    // one of them owns its shift or made its sale, so for the others it is not a record they held
    // and nothing is sent.
    let changes = rows
        .iter()
        .filter_map(|row| {
            let body = bodies.remove(&(row.entity, row.id));
            let is_refund = matches!(
                row.entity,
                SyncEntityType::CashRefund | SyncEntityType::SaleRefund
            );
            (body.is_some() || !is_refund)
                .then(|| SyncPullChange::new(row.entity, row.id, row.version, body))
        })
        .collect();
    Ok(Page {
        reset: false,
        changes,
        next_cursor: cursor::changes(puller.app, epoch, next),
        has_more,
    })
}

// A full download, fixed at version `at`, which the caller read before any body. A change after
// `at` is sent again by the pull that follows, so a body newer than `at` does no harm.
async fn snapshot_page(
    tx: &TenantTx,
    puller: &Puller,
    epoch: Uuid,
    at: i64,
    last: Option<(SyncEntityType, Uuid)>,
    limit: usize,
) -> Result<Page, ApiError> {
    let mut rows: Vec<(SyncEntityType, Uuid, Body)> = Vec::new();
    for entity in SyncEntityType::ALL {
        if last.is_some_and(|(done, _)| entity < done) {
            continue;
        }
        let after = last.and_then(|(done, id)| (done == entity).then_some(id));
        let want = limit + 1 - rows.len();
        let loaded = body::load(tx, puller, entity, Which::After { after, limit: want }).await?;
        rows.extend(loaded.into_iter().map(|(id, body)| (entity, id, body)));
        if rows.len() > limit {
            break;
        }
    }
    let has_more = rows.len() > limit;
    rows.truncate(limit);
    let next_cursor = match (has_more, rows.last()) {
        (true, Some((entity, id, _))) => cursor::snapshot(puller.app, epoch, at, *entity, *id),
        _ => cursor::changes(puller.app, epoch, at),
    };
    Ok(Page {
        reset: last.is_none(),
        changes: rows
            .into_iter()
            .map(|(entity, id, body)| SyncPullChange::new(entity, id, at, Some(body)))
            .collect(),
        next_cursor,
        has_more,
    })
}

#[cfg(test)]
mod tests {
    use utoipa::PartialSchema;

    use super::*;

    #[test]
    fn the_schema_states_the_limits_of_the_check() {
        let schema = serde_json::to_value(SyncPullRequest::schema()).unwrap();
        let property = |name: &str, key: &str| schema["properties"][name][key].clone();
        assert_eq!(property("deviceEpoch", "maxLength"), DEVICE_EPOCH_MAX_LEN);
        assert_eq!(
            property("clientVersion", "maxLength"),
            ClientVersion::MAX_LEN
        );
        assert_eq!(property("cursor", "maxLength"), CURSOR_MAX_LEN);
        assert_eq!(property("limit", "maximum"), MAX_LIMIT);
        assert_eq!(property("limit", "default"), DEFAULT_LIMIT);
    }
}
