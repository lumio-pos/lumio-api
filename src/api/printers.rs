use axum::{
    Json,
    extract::{FromRef, FromRequestParts, Path, State},
    http::{StatusCode, request::Parts},
    response::Response,
};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, EntityTrait, IntoActiveModel, PaginatorTrait, QueryFilter,
    QueryOrder, QuerySelect, Set,
    prelude::{Expr, Uuid},
    sea_query::LockType,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use utoipa::{
    IntoParams, ToSchema,
    openapi::{ObjectBuilder, Schema, Type, schema::SchemaType},
};

use super::{
    create::{self, CreateHash, Created},
    devices::{manage, principal::DevicePrincipal},
    envelope::{EmptySuccessBody, Meta, array_result, object_result, success_body},
    error::{
        ApiError, DatabaseUnavailable, Internal, InvalidBodyOrPathRequest, InvalidQueryRequest,
        NotSignedIn, PayloadTooLarge, database_error, invalid_field, response_examples,
        response_type,
    },
    fields::{body_uuid, display_text, path_uuid},
    json::ApiJson,
    outlets::{not_null, present},
    paging::Paging,
    principal::Principal,
    query::ApiQuery,
    read_only::ensure_writable,
    receipt_settings::{PaperWidth, nullable_paper_width},
    subscription::utc_text,
    sync::change::{SyncChangeAction, stamp_outlet},
};
use crate::{
    audit::{self, Actor, Changes},
    db::{
        Database, TenantTx,
        entity::{device, device_printer},
    },
    identity::{DeviceSession, Identity},
    permission::Permission,
};

const NAME_MAX: usize = 40;
const ADDRESS_MAX: usize = 100;
// The most printers a device holds.
const MAX_PRINTERS: u64 = 5;

/// How the device reaches a printer.
///
/// - `bluetooth`: a Bluetooth thermal printer.
/// - `usb`: a printer on a USB cable. Android only in release 1.
/// - `network`: a printer on the local network, by address and port.
// The value is also the `connection` column of `device_printer`.
#[derive(Clone, Copy, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[schema(examples("bluetooth"))]
enum PrinterConnection {
    Bluetooth,
    Usb,
    Network,
}

impl PrinterConnection {
    const ALL: [Self; 3] = [Self::Bluetooth, Self::Usb, Self::Network];

    fn name(self) -> &'static str {
        match self {
            Self::Bluetooth => "bluetooth",
            Self::Usb => "usb",
            Self::Network => "network",
        }
    }

    fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.name() == name)
    }
}

/// A printer that a cashier device prints to.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct DevicePrinter {
    /// Printer id, made by the client.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8f01")
    )]
    id: String,
    /// The device that owns the printer.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d10")
    )]
    device_id: String,
    /// Label of the printer, such as `Counter`.
    #[schema(min_length = 1, max_length = 40, examples("Counter"))]
    name: String,
    #[schema(inline)]
    connection: PrinterConnection,
    /// Where the device finds the printer: a Bluetooth address, `host:port` for a network printer, or the identifier of a USB printer as the device reports it.
    #[schema(min_length = 1, max_length = 100, examples("66:22:AA:10:4B:07"))]
    address: String,
    #[schema(required = true, schema_with = printer_paper_width)]
    paper_width: Option<PaperWidth>,
    /// True for the printer that prints receipts and order tickets. A device that holds a printer has exactly one default.
    #[schema(examples(true))]
    is_default: bool,
    /// When the printer was added.
    #[schema(format = DateTime, examples("2026-12-20T09:00:00.000Z"))]
    created_at: String,
    /// When the printer last changed.
    #[schema(format = DateTime, examples("2026-12-20T09:00:00.000Z"))]
    updated_at: String,
}

fn printer_paper_width() -> Schema {
    nullable_paper_width(
        "Paper width of this printer. Null uses the paper width of the outlet.",
        "mm80",
    )
}

fn printer_example() -> Value {
    json!({
        "id": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8f01",
        "deviceId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d10",
        "name": "Counter",
        "connection": "bluetooth",
        "address": "66:22:AA:10:4B:07",
        "paperWidth": null,
        "isDefault": true,
        "createdAt": "2026-12-20T09:00:00.000Z",
        "updatedAt": "2026-12-20T09:00:00.000Z",
    })
}

success_body!(
    pub(super) DevicePrinterBody,
    "Body of a successful response that returns one printer of a device.",
    DevicePrinter,
    object_result(DevicePrinter::name(), "The printer.", printer_example())
);

success_body!(
    pub(super) DevicePrinterListBody,
    "Body of a successful response that returns a page of the printers of a device.",
    Vec<DevicePrinter>,
    array_result(
        DevicePrinter::name(),
        "The printers of the page.",
        json!([printer_example()])
    )
);

/// The `printers` of the outlet body a device pulls, as a schema of its own: the printers of the pulling device only.
pub(super) fn pulled_printers_schema() -> Schema {
    array_result(
        DevicePrinter::name(),
        "The printers of the pulling device, oldest first. Another device of the outlet has its own.",
        json!([printer_example()]),
    )
}

/// Request body of `createDevicePrinter`.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct DevicePrinterCreate {
    /// Id of the new printer, made by the client. A UUID in its 36-character form.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8f01")
    )]
    id: String,
    /// Label of the printer. 1 to 40 characters, no blank at either end and no control character.
    #[schema(min_length = 1, max_length = 40, examples("Counter"))]
    name: String,
    #[schema(inline)]
    connection: PrinterConnection,
    /// Where the device finds the printer. 1 to 100 characters, no blank at either end and no control character.
    #[schema(min_length = 1, max_length = 100, examples("66:22:AA:10:4B:07"))]
    address: String,
    #[schema(schema_with = create_paper_width)]
    paper_width: Option<PaperWidth>,
    /// Whether the printer is the default. Absent or null means false. The first printer of a device is the default whatever this says, and true on a later one takes the default from the printer that has it.
    #[schema(examples(false))]
    is_default: Option<bool>,
}

fn create_paper_width() -> Schema {
    nullable_paper_width(
        "Paper width of this printer. Null or absent uses the paper width of the outlet.",
        "mm80",
    )
}

/// Request body of `updateDevicePrinter`. A field that is absent stays as it is.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct DevicePrinterUpdate {
    /// New label, with the rules of `name` in `createDevicePrinter`.
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = String, min_length = 1, max_length = 40, examples("Kitchen"))]
    name: Option<Option<String>>,
    #[serde(default, deserialize_with = "present")]
    #[schema(schema_with = new_connection)]
    connection: Option<Option<PrinterConnection>>,
    /// New address, with the rules of `address` in `createDevicePrinter`.
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = String, min_length = 1, max_length = 100, examples("192.168.1.50:9100"))]
    address: Option<Option<String>>,
    #[serde(default, deserialize_with = "present")]
    #[schema(schema_with = update_paper_width)]
    paper_width: Option<Option<PaperWidth>>,
    /// True makes this printer the default and takes the default from the printer that has it. False is refused on the printer that is the default, because a device with a printer always has one default.
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = bool, examples(true))]
    is_default: Option<Option<bool>>,
}

// The derive gives an optional inline enum neither its description nor its example.
fn new_connection() -> Schema {
    ObjectBuilder::new()
        .schema_type(SchemaType::new(Type::String))
        .enum_values(Some(PrinterConnection::ALL.map(PrinterConnection::name)))
        .description(Some(
            "New connection: `bluetooth` for a Bluetooth printer, `usb` for a printer on a USB cable, `network` for a printer on the local network.",
        ))
        .examples(["network"])
        .into()
}

fn update_paper_width() -> Schema {
    nullable_paper_width(
        "New paper width of this printer. Null clears it, so the printer uses the paper width of the outlet.",
        "mm58",
    )
}

/// Query of `listDevicePrinters`.
#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(rename_all = "camelCase")]
pub(super) struct DevicePrinterListQuery {
    /// The page, counted from 1. Default 1.
    #[param(minimum = 1, example = 1)]
    page: Option<u64>,
    /// How many printers a page holds, 1 to 200. Default 50.
    #[param(minimum = 1, maximum = 200, example = 50)]
    page_size: Option<u64>,
}

response_examples!(
    PrinterReadRefused,
    "The user lacks `selling-settings.view` (`E-110011`), or the caller is a cashier device that is revoked (`E-170005`).",
    [
        (
            "permission",
            "The user lacks the permission.",
            ApiError::PermissionDenied
        ),
        (
            "deviceRevoked",
            "The cashier device is revoked.",
            ApiError::DeviceRevoked
        ),
    ]
);

response_examples!(
    PrinterWriteRefused,
    "A request from another site or without a matching CSRF token (`E-110007`), a user who lacks `printers.manage` (`E-110011`), a tenant whose subscription is read-only (`E-100010`), or a caller that is a cashier device that is revoked (`E-170005`).",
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
            "deviceRevoked",
            "The cashier device is revoked.",
            ApiError::DeviceRevoked
        ),
    ]
);

response_type!(
    PrinterDeviceMissing,
    ApiError::DeviceNotFound,
    "The device does not exist, belongs to another tenant, is in an outlet the user does not work in, or is not the cashier device that calls (`E-170001`)."
);

response_examples!(
    PrinterMissing,
    "The device is not found (`E-170001`), or it holds no printer with this id (`E-140011`).",
    [
        (
            "deviceNotFound",
            "The device is not found.",
            ApiError::DeviceNotFound
        ),
        (
            "printerNotFound",
            "The device holds no printer with this id.",
            ApiError::PrinterNotFound
        ),
    ]
);

response_examples!(
    CreatePrinterConflict,
    "The `id` belongs to a printer with other values (`E-100009`), or the device holds 5 printers already (`E-140010`).",
    [
        (
            "idConflict",
            "The `id` belongs to another printer.",
            ApiError::IdConflict
        ),
        (
            "limitReached",
            "The device holds 5 printers.",
            ApiError::PrinterLimitReached
        ),
    ]
);

impl CreateHash for device_printer::Model {
    fn create_hash(&self) -> Option<&[u8]> {
        Some(&self.create_hash)
    }
}

impl TryFrom<device_printer::Model> for DevicePrinter {
    type Error = ApiError;

    fn try_from(row: device_printer::Model) -> Result<Self, ApiError> {
        let connection = PrinterConnection::from_name(&row.connection).ok_or_else(|| {
            tracing::error!(printer_id = %row.id, "the printer has an unknown connection");
            ApiError::Internal
        })?;
        let paper_width = row
            .paper_width
            .as_deref()
            .map(|name| {
                PaperWidth::from_name(name).ok_or_else(|| {
                    tracing::error!(printer_id = %row.id, "the printer has an unknown paper width");
                    ApiError::Internal
                })
            })
            .transpose()?;
        Ok(Self {
            id: row.id.to_string(),
            device_id: row.device_id.to_string(),
            name: row.name,
            connection,
            address: row.address,
            paper_width,
            is_default: row.is_default,
            created_at: utc_text(row.created_at),
            updated_at: utc_text(row.updated_at),
        })
    }
}

/// Who calls a printer route: a signed-in user of the back office, or the cashier device itself.
/// A request with neither is 401 `E-110006`, one with a wrong CSRF token on a cookie 403
/// `E-110007`, and one from a device that is revoked 403 `E-170005`. The owner app is read-only
/// at launch, so its token is not a user here: it reaches the device lookup and is refused there.
pub(super) enum PrinterCaller {
    Staff(Principal),
    Device(DeviceSession),
}

impl<S> FromRequestParts<S> for PrinterCaller
where
    S: Send + Sync,
    Identity: FromRef<S>,
{
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, ApiError> {
        // Only a request with no live user session tries the device credential. A refusal of the
        // session itself, such as the CSRF check, is the answer.
        match Principal::from_request_parts(parts, state).await {
            Ok(principal) => Ok(Self::Staff(principal)),
            Err(ApiError::NotSignedIn) => {
                let device = DevicePrincipal::from_request_parts(parts, state).await?;
                Ok(Self::Device(device.session))
            }
            Err(error) => Err(error),
        }
    }
}

impl PrinterCaller {
    fn tenant_id(&self) -> Uuid {
        match self {
            Self::Staff(principal) => principal.session.tenant_id,
            Self::Device(session) => session.tenant_id,
        }
    }

    /// Refuses with 403 `E-110011` a user whose role lacks the permission. A device needs none, and
    /// `own_device` limits it to itself. A handler calls this first, as for any route.
    fn require(&self, permission: Permission) -> Result<(), ApiError> {
        match self {
            Self::Staff(principal) => principal.require(permission),
            Self::Device(_) => Ok(()),
        }
    }

    /// Refuses a device that names another device, as if that one were unknown.
    fn own_device(&self, device_id: Uuid) -> Result<(), ApiError> {
        match self {
            Self::Device(session) if session.device_id != device_id => {
                Err(ApiError::DeviceNotFound)
            }
            _ => Ok(()),
        }
    }

    fn actor(&self) -> Actor {
        match self {
            Self::Staff(principal) => Actor::Staff(principal.session.staff_id),
            Self::Device(session) => Actor::Device(session.device_id),
        }
    }
}

// The device of the path. A write locks the row until the commit, so two writes of one device's
// printers run one after the other: that is what keeps the count and the one default exact. The
// credential of a device caller was read before this transaction, so an enrolment or a revoke that
// committed in between is found here, as `pullChanges` and `pushOperations` find it.
async fn find_device(
    tx: &TenantTx,
    caller: &PrinterCaller,
    device_id: Uuid,
    lock: bool,
) -> Result<device::Model, ApiError> {
    match caller {
        PrinterCaller::Staff(principal) => {
            manage::find(tx, &principal.session, device_id, lock).await
        }
        PrinterCaller::Device(session) => {
            let mut select = device::Entity::find_by_id((tx.tenant_id(), device_id));
            if lock {
                select = select.lock(LockType::NoKeyUpdate);
            }
            let row = select
                .one(tx)
                .await
                .map_err(database_error)?
                .ok_or(ApiError::NotSignedIn)?;
            if row.epoch != session.epoch {
                return Err(ApiError::NotSignedIn);
            }
            if row.revoked_at.is_some() {
                return Err(ApiError::DeviceRevoked);
            }
            Ok(row)
        }
    }
}

async fn find_printer(
    tx: &TenantTx,
    device_id: Uuid,
    printer_id: Uuid,
) -> Result<device_printer::Model, ApiError> {
    device_printer::Entity::find_by_id((tx.tenant_id(), printer_id))
        .filter(device_printer::Column::DeviceId.eq(device_id))
        .one(tx)
        .await
        .map_err(database_error)?
        .ok_or(ApiError::PrinterNotFound)
}

fn oldest_first(
    select: sea_orm::Select<device_printer::Entity>,
) -> sea_orm::Select<device_printer::Entity> {
    select
        .order_by_asc(device_printer::Column::CreatedAt)
        .order_by_asc(device_printer::Column::Id)
}

/// The printers of a device, oldest first, as the outlet body of its pull holds them.
pub(super) async fn pulled(tx: &TenantTx, device_id: Uuid) -> Result<Vec<DevicePrinter>, ApiError> {
    oldest_first(
        device_printer::Entity::find().filter(device_printer::Column::DeviceId.eq(device_id)),
    )
    .all(tx)
    .await
    .map_err(database_error)?
    .into_iter()
    .map(DevicePrinter::try_from)
    .collect()
}

// A printer as the audit log keeps it. The id is the entity id of the entry.
fn audit_values(row: &device_printer::Model) -> Value {
    json!({
        "deviceId": row.device_id.to_string(),
        "name": row.name,
        "connection": row.connection,
        "address": row.address,
        "paperWidth": row.paper_width,
        "isDefault": row.is_default,
    })
}

// Takes the default from the printer that has it, which is the one record the unique index would
// refuse a second default beside. It is a statement of its own and runs before the new default is
// written, because one statement that swaps two flags can meet the index half way. The printer
// that lost it gets an audit entry of its own, because it changed too.
async fn clear_default(
    tx: &TenantTx,
    caller: &PrinterCaller,
    device_id: Uuid,
) -> Result<(), ApiError> {
    let cleared = device_printer::Entity::update_many()
        .col_expr(device_printer::Column::IsDefault, Expr::value(false))
        .filter(device_printer::Column::DeviceId.eq(device_id))
        .filter(device_printer::Column::IsDefault.eq(true))
        .exec_with_returning(tx)
        .await
        .map_err(database_error)?;
    for printer in cleared {
        let mut changes = Changes::default();
        changes.record("isDefault", true, false);
        changes
            .write(
                tx,
                caller.actor(),
                "device_printer.update",
                "device_printer",
                printer.id,
            )
            .await
            .map_err(database_error)?;
    }
    Ok(())
}

async fn make_default(
    tx: &TenantTx,
    row: device_printer::Model,
) -> Result<device_printer::Model, ApiError> {
    let mut active = row.into_active_model();
    active.is_default = Set(true);
    active.update(tx).await.map_err(database_error)
}

#[utoipa::path(
    get,
    path = "/devices/{deviceId}/printers",
    operation_id = "listDevicePrinters",
    tag = super::PRINTERS_TAG,
    summary = "List the printers of a cashier device",
    description = "Returns one page of the printers of one device, the oldest first. It needs `selling-settings.view` for a user, and the device must be in an outlet the user works in. A cashier device calls it with its own access token and no other permission, and only for itself. A cashier device that is locked can call it, and the call is not a contact that unlocks it. A device that does not exist, belongs to another tenant, is in an outlet the user does not work in, or is not the device that calls answers 404 `E-170001`. A revoked device answers 403 `E-170005`.",
    params(
        ("deviceId" = String, Path, format = "uuid", description = "The device.", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d10"),
        DevicePrinterListQuery
    ),
    security(("session" = []), ("device" = [])),
    responses(
        (status = OK, description = "A page of printers.", body = DevicePrinterListBody),
        (status = BAD_REQUEST, response = inline(InvalidQueryRequest)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(PrinterReadRefused)),
        (status = NOT_FOUND, response = inline(PrinterDeviceMissing)),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn list_device_printers(
    caller: PrinterCaller,
    State(database): State<Database>,
    Path(device_id): Path<String>,
    query: Result<ApiQuery<DevicePrinterListQuery>, Response>,
) -> Result<Json<DevicePrinterListBody>, Response> {
    caller.require(Permission::SellingSettingsView)?;
    let ApiQuery(query) = query?;
    let device_id = path_uuid(&device_id, "deviceId")?;
    let paging = Paging::new(query.page, query.page_size)?;
    caller.own_device(device_id)?;

    let tx = TenantTx::begin(&database, caller.tenant_id())
        .await
        .map_err(database_error)?;
    find_device(&tx, &caller, device_id, false).await?;
    let select = oldest_first(
        device_printer::Entity::find().filter(device_printer::Column::DeviceId.eq(device_id)),
    );
    let (rows, total) = paging.fetch(&tx, select).await?;
    tx.commit().await.map_err(database_error)?;
    let printers = rows
        .into_iter()
        .map(DevicePrinter::try_from)
        .collect::<Result<_, _>>()?;
    Ok(Json(DevicePrinterListBody::new(
        printers,
        paging.meta(total),
    )))
}

#[utoipa::path(
    post,
    path = "/devices/{deviceId}/printers",
    operation_id = "createDevicePrinter",
    tag = super::PRINTERS_TAG,
    summary = "Add a printer to a cashier device",
    description = "Adds a printer with the `id` the client made. It needs `printers.manage` for a user, and the device must be in an outlet the user works in. A cashier device calls it with its own access token and no other permission, and only for itself. A cashier device that is locked can call it, and the call is not a contact that unlocks it. A device holds at most 5 printers, and a sixth answers 409 `E-140010`. The first printer of a device is the default whatever `isDefault` says, and `isDefault` true on a later one takes the default from the printer that has it. A repeat of the same `id` with the same values answers 200 with the stored printer and changes nothing, and the same `id` with other values, or on another device, answers 409 `E-100009`. A repeat is told by the values sent, so a first printer that was made the default still matches a body that left `isDefault` out. A device that does not exist, belongs to another tenant, is in an outlet the user does not work in, or is not the device that calls answers 404 `E-170001`. The write reaches the other tills of the outlet as a changed outlet at their next pull, and they ignore the printer, which is not theirs. The write is recorded as `device_printer.create`, and a printer that loses the default is recorded as `device_printer.update`.",
    params(("deviceId" = String, Path, format = "uuid", description = "The device.", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d10")),
    request_body(
        content = DevicePrinterCreate,
        description = "The new printer.",
        example = json!({
            "id": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8f01",
            "name": "Counter",
            "connection": "bluetooth",
            "address": "66:22:AA:10:4B:07",
            "paperWidth": "mm80",
            "isDefault": true,
        }),
    ),
    security(("session" = [], "csrf" = []), ("device" = [])),
    responses(
        (status = CREATED, description = "The printer is added.", body = DevicePrinterBody),
        (status = OK, description = "The `id` and the values repeat an earlier create, so the stored printer is returned and nothing changed.", body = DevicePrinterBody),
        (status = BAD_REQUEST, response = inline(InvalidBodyOrPathRequest)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(PrinterWriteRefused)),
        (status = NOT_FOUND, response = inline(PrinterDeviceMissing)),
        (status = CONFLICT, response = inline(CreatePrinterConflict)),
        (status = PAYLOAD_TOO_LARGE, response = PayloadTooLarge),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn create_device_printer(
    caller: PrinterCaller,
    State(database): State<Database>,
    Path(device_id): Path<String>,
    body: Result<ApiJson<DevicePrinterCreate>, Response>,
) -> Result<(StatusCode, Json<DevicePrinterBody>), Response> {
    caller.require(Permission::PrintersManage)?;
    let ApiJson(body) = body?;
    let device_id = path_uuid(&device_id, "deviceId")?;
    caller.own_device(device_id)?;
    let id = body_uuid(&body.id, "id")?;
    let name = display_text(body.name, "name", NAME_MAX)?;
    let address = display_text(body.address, "address", ADDRESS_MAX)?;
    let is_default = body.is_default.unwrap_or(false);

    let tx = TenantTx::begin(&database, caller.tenant_id())
        .await
        .map_err(database_error)?;
    ensure_writable(&tx).await?;
    let device = find_device(&tx, &caller, device_id, true).await?;
    // The request, not the stored row: the default of a first printer is forced, and the device
    // is in it so that an id of another device's printer is a clash, not a repeat.
    let values = json!({
        "deviceId": device_id.to_string(),
        "name": name,
        "connection": body.connection.name(),
        "address": address,
        "paperWidth": body.paper_width.map(PaperWidth::name),
        "isDefault": is_default,
    });
    let hash = create::hash(&values);
    // A repeat is answered before the count, so a retry of the fifth create is not refused.
    if let Some(stored) = create::find::<device_printer::Entity>(&tx, id, &hash).await? {
        tx.commit().await.map_err(database_error)?;
        return Ok((
            StatusCode::OK,
            Json(DevicePrinterBody::new(stored.try_into()?, Meta::default())),
        ));
    }
    let held = device_printer::Entity::find()
        .filter(device_printer::Column::DeviceId.eq(device_id))
        .count(&tx)
        .await
        .map_err(database_error)?;
    if held >= MAX_PRINTERS {
        return Err(ApiError::PrinterLimitReached.into());
    }
    let row = device_printer::ActiveModel {
        tenant_id: Set(tx.tenant_id()),
        id: Set(id),
        device_id: Set(device_id),
        name: Set(name),
        connection: Set(body.connection.name().to_owned()),
        address: Set(address),
        paper_width: Set(body.paper_width.map(|width| width.name().to_owned())),
        is_default: Set(held == 0),
        create_hash: Set(hash.clone()),
        ..Default::default()
    };
    let (status, printer) =
        match create::insert::<device_printer::Entity>(&tx, id, row, &hash).await? {
            Created::New(mut row) => {
                if is_default && held > 0 {
                    clear_default(&tx, &caller, device_id).await?;
                    row = make_default(&tx, row).await?;
                }
                audit::record(
                    &tx,
                    caller.actor(),
                    "device_printer.create",
                    "device_printer",
                    id,
                    None,
                    Some(audit_values(&row)),
                )
                .await
                .map_err(database_error)?;
                // The stamp is the last statement. The outlet is the one the locked row holds now, not
                // the one in the token, because an enrolment can move a device.
                stamp_outlet(&tx, device.outlet_id, SyncChangeAction::Upsert)
                    .await
                    .map_err(database_error)?;
                (StatusCode::CREATED, row)
            }
            Created::Repeat(row) => (StatusCode::OK, row),
        };
    tx.commit().await.map_err(database_error)?;
    Ok((
        status,
        Json(DevicePrinterBody::new(printer.try_into()?, Meta::default())),
    ))
}

// The values of an update request, checked. A field that is `None` is not in the request.
struct PrinterChange {
    name: Option<String>,
    connection: Option<PrinterConnection>,
    address: Option<String>,
    paper_width: Option<Option<PaperWidth>>,
    is_default: Option<bool>,
}

impl DevicePrinterUpdate {
    fn check(self) -> Result<PrinterChange, Response> {
        Ok(PrinterChange {
            name: not_null(self.name, "name")?
                .map(|name| display_text(name, "name", NAME_MAX))
                .transpose()?,
            connection: not_null(self.connection, "connection")?,
            address: not_null(self.address, "address")?
                .map(|address| display_text(address, "address", ADDRESS_MAX))
                .transpose()?,
            paper_width: self.paper_width,
            is_default: not_null(self.is_default, "isDefault")?,
        })
    }
}

#[utoipa::path(
    patch,
    path = "/devices/{deviceId}/printers/{printerId}",
    operation_id = "updateDevicePrinter",
    tag = super::PRINTERS_TAG,
    summary = "Change a printer of a cashier device",
    description = "Changes the fields that the body names and leaves the others. It needs `printers.manage` for a user, and the device must be in an outlet the user works in. A cashier device calls it with its own access token and no other permission, and only for itself. A null `paperWidth` clears the override, and an absent one leaves it. Any other field cannot be null. `isDefault` true takes the default from the printer that has it. `isDefault` false on the printer that is the default answers 400 `E-100005` on `isDefault`, because a device with a printer always has one default: make another printer the default instead. A device that does not exist, belongs to another tenant, is in an outlet the user does not work in, or is not the device that calls answers 404 `E-170001`, and a printer that the device does not hold answers 404 `E-140011`. A body that changes nothing records no audit entry and reaches no till. The write is recorded as `device_printer.update`, with the changed fields only, and a printer that loses the default is recorded the same way.",
    params(
        ("deviceId" = String, Path, format = "uuid", description = "The device.", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d10"),
        ("printerId" = String, Path, format = "uuid", description = "The printer.", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8f01"),
    ),
    request_body(
        content = DevicePrinterUpdate,
        description = "The fields to change.",
        example = json!({"name": "Kitchen", "paperWidth": null}),
    ),
    security(("session" = [], "csrf" = []), ("device" = [])),
    responses(
        (status = OK, description = "The printer after the change.", body = DevicePrinterBody),
        (status = BAD_REQUEST, response = inline(InvalidBodyOrPathRequest)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(PrinterWriteRefused)),
        (status = NOT_FOUND, response = inline(PrinterMissing)),
        (status = PAYLOAD_TOO_LARGE, response = PayloadTooLarge),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn update_device_printer(
    caller: PrinterCaller,
    State(database): State<Database>,
    Path((device_id, printer_id)): Path<(String, String)>,
    body: Result<ApiJson<DevicePrinterUpdate>, Response>,
) -> Result<Json<DevicePrinterBody>, Response> {
    caller.require(Permission::PrintersManage)?;
    let ApiJson(body) = body?;
    let device_id = path_uuid(&device_id, "deviceId")?;
    let printer_id = path_uuid(&printer_id, "printerId")?;
    caller.own_device(device_id)?;
    let change = body.check()?;

    let tx = TenantTx::begin(&database, caller.tenant_id())
        .await
        .map_err(database_error)?;
    ensure_writable(&tx).await?;
    let device = find_device(&tx, &caller, device_id, true).await?;
    let row = find_printer(&tx, device_id, printer_id).await?;
    if change.is_default == Some(false) && row.is_default {
        return Err(invalid_field(
            "isDefault",
            "The default printer cannot be switched off. Make another printer the default instead."
                .to_owned(),
        ));
    }

    let mut changes = Changes::default();
    let mut active = row.clone().into_active_model();
    if let Some(name) = change.name.filter(|name| *name != row.name) {
        changes.record("name", row.name.clone(), name.clone());
        active.name = Set(name);
    }
    if let Some(connection) = change
        .connection
        .filter(|connection| connection.name() != row.connection)
    {
        changes.record("connection", row.connection.clone(), connection.name());
        active.connection = Set(connection.name().to_owned());
    }
    if let Some(address) = change.address.filter(|address| *address != row.address) {
        changes.record("address", row.address.clone(), address.clone());
        active.address = Set(address);
    }
    if let Some(width) = change
        .paper_width
        .map(|width| width.map(PaperWidth::name))
        .filter(|width| *width != row.paper_width.as_deref())
    {
        changes.record("paperWidth", row.paper_width.clone(), width);
        active.paper_width = Set(width.map(str::to_owned));
    }
    let takes_default = change.is_default == Some(true) && !row.is_default;
    if takes_default {
        changes.record("isDefault", false, true);
    }

    let printer = if changes.is_empty() {
        row
    } else {
        if takes_default {
            clear_default(&tx, &caller, device_id).await?;
            active.is_default = Set(true);
        }
        let updated = active.update(&tx).await.map_err(database_error)?;
        changes
            .write(
                &tx,
                caller.actor(),
                "device_printer.update",
                "device_printer",
                printer_id,
            )
            .await
            .map_err(database_error)?;
        // The stamp is the last statement.
        stamp_outlet(&tx, device.outlet_id, SyncChangeAction::Upsert)
            .await
            .map_err(database_error)?;
        updated
    };
    tx.commit().await.map_err(database_error)?;
    Ok(Json(DevicePrinterBody::new(
        printer.try_into()?,
        Meta::default(),
    )))
}

#[utoipa::path(
    delete,
    path = "/devices/{deviceId}/printers/{printerId}",
    operation_id = "deleteDevicePrinter",
    tag = super::PRINTERS_TAG,
    summary = "Remove a printer from a cashier device",
    description = "Deletes a printer. It needs `printers.manage` for a user, and the device must be in an outlet the user works in. A cashier device calls it with its own access token and no other permission, and only for itself. When the printer is the default, the oldest printer that remains becomes the default. No sale names a printer, so the record is gone for good. A device that does not exist, belongs to another tenant, is in an outlet the user does not work in, or is not the device that calls answers 404 `E-170001`, and a printer that the device does not hold answers 404 `E-140011`. The write is recorded as `device_printer.delete`, and a printer that becomes the default is recorded as `device_printer.update`.",
    params(
        ("deviceId" = String, Path, format = "uuid", description = "The device.", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d10"),
        ("printerId" = String, Path, format = "uuid", description = "The printer.", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8f01"),
    ),
    security(("session" = [], "csrf" = []), ("device" = [])),
    responses(
        (status = OK, description = "The printer is deleted.", body = EmptySuccessBody, example = EmptySuccessBody::ok),
        (status = BAD_REQUEST, response = inline(InvalidQueryRequest)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(PrinterWriteRefused)),
        (status = NOT_FOUND, response = inline(PrinterMissing)),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn delete_device_printer(
    caller: PrinterCaller,
    State(database): State<Database>,
    Path((device_id, printer_id)): Path<(String, String)>,
) -> Result<Json<EmptySuccessBody>, Response> {
    caller.require(Permission::PrintersManage)?;
    let device_id = path_uuid(&device_id, "deviceId")?;
    let printer_id = path_uuid(&printer_id, "printerId")?;
    caller.own_device(device_id)?;

    let tx = TenantTx::begin(&database, caller.tenant_id())
        .await
        .map_err(database_error)?;
    ensure_writable(&tx).await?;
    let device = find_device(&tx, &caller, device_id, true).await?;
    let row = find_printer(&tx, device_id, printer_id).await?;
    device_printer::Entity::delete_by_id((tx.tenant_id(), printer_id))
        .exec(&tx)
        .await
        .map_err(database_error)?;
    audit::record(
        &tx,
        caller.actor(),
        "device_printer.delete",
        "device_printer",
        printer_id,
        Some(audit_values(&row)),
        None,
    )
    .await
    .map_err(database_error)?;
    if row.is_default {
        let oldest = oldest_first(
            device_printer::Entity::find().filter(device_printer::Column::DeviceId.eq(device_id)),
        )
        .one(&tx)
        .await
        .map_err(database_error)?;
        if let Some(oldest) = oldest {
            let promoted = oldest.id;
            make_default(&tx, oldest).await?;
            let mut changes = Changes::default();
            changes.record("isDefault", false, true);
            changes
                .write(
                    &tx,
                    caller.actor(),
                    "device_printer.update",
                    "device_printer",
                    promoted,
                )
                .await
                .map_err(database_error)?;
        }
    }
    // The stamp is the last statement.
    stamp_outlet(&tx, device.outlet_id, SyncChangeAction::Upsert)
        .await
        .map_err(database_error)?;
    tx.commit().await.map_err(database_error)?;
    Ok(Json(EmptySuccessBody::ok()))
}
