use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
    response::Response,
};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DbBackend, DbErr, EntityTrait, IntoActiveModel,
    Order, QueryFilter, QueryOrder, QuerySelect, Set, SqlErr, Statement, prelude::Uuid,
    sea_query::LockType,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use utoipa::{
    IntoParams, ToSchema,
    openapi::{
        ObjectBuilder, Schema, Type,
        schema::{ArrayBuilder, SchemaFormat},
    },
};

use super::{
    create::{self, CreateHash, Created},
    envelope::{Meta, array_result, object_result, success_body},
    error::{
        ApiError, DatabaseUnavailable, Internal, InvalidQueryRequest, NotSignedIn, PayloadTooLarge,
        PermissionRefused, database_error, invalid_field, invalid_query, response_examples,
        response_type,
    },
    fields::{body_uuid, display_text, path_uuid, uuid},
    json::ApiJson,
    outlets::{
        OutletMissing, OutletReadRefused, OutletSettingWriteRefused, UpdateOutletConflict,
        find_in_scope,
    },
    paging::Paging,
    principal::Principal,
    query::ApiQuery,
    read_only::ensure_writable,
    subscription::utc_text,
    sync::change::{SyncChangeAction, stamp_outlet, stamp_outlets},
};
use crate::{
    audit::{self, Actor, Changes},
    db::{
        Database, TenantTx,
        entity::{outlet_tender, tender},
    },
    permission::Permission,
};

const NAME_MAX: usize = 40;
// The column behind `position` ends at 19.
const MAX_SELECTED: usize = 20;

/// What kind of payment a tender stands for. Every kind but `cash` is one that the cashier confirms by hand.
///
/// - `cash`: cash. One per tenant, made with the tenant.
/// - `edc_card`: a card paid on an EDC terminal.
/// - `edc_qris`: a QRIS paid on an EDC terminal.
/// - `static_qris`: the merchant's printed QRIS code.
/// - `bank_transfer`: a bank transfer.
// The value is also the `kind` column of `tender`.
#[derive(Clone, Copy, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[schema(examples("edc_qris"))]
pub(super) enum TenderKind {
    Cash,
    EdcCard,
    EdcQris,
    StaticQris,
    BankTransfer,
}

impl TenderKind {
    const ALL: [Self; 5] = [
        Self::Cash,
        Self::EdcCard,
        Self::EdcQris,
        Self::StaticQris,
        Self::BankTransfer,
    ];

    fn name(self) -> &'static str {
        match self {
            Self::Cash => "cash",
            Self::EdcCard => "edc_card",
            Self::EdcQris => "edc_qris",
            Self::StaticQris => "static_qris",
            Self::BankTransfer => "bank_transfer",
        }
    }

    pub(super) fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.name() == name)
    }
}

/// Gives a new outlet the cash tender and nothing else. The cash row is read `FOR SHARE` first. A
/// rename in flight makes this wait, and the stamp of the new outlet then carries the new name. A
/// rename that starts later waits for this commit, and its list of outlets holds the new outlet.
pub(super) async fn start_outlet(tx: &TenantTx, outlet_id: Uuid) -> Result<(), ApiError> {
    let cash = tender::Entity::find()
        .filter(tender::Column::Kind.eq(TenderKind::Cash.name()))
        .lock(LockType::Share)
        .one(tx)
        .await
        .map_err(database_error)?
        .ok_or_else(|| {
            tracing::error!("the tenant has no cash tender");
            ApiError::Internal
        })?;
    outlet_tender::Entity::insert(outlet_tender::ActiveModel {
        tenant_id: Set(tx.tenant_id()),
        outlet_id: Set(outlet_id),
        tender_id: Set(cash.id),
        position: Set(0),
    })
    .exec_without_returning(tx)
    .await
    .map_err(database_error)?;
    Ok(())
}

/// A way a customer can pay, defined once for the tenant.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct Tender {
    /// Tender id.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8e01")
    )]
    id: String,
    #[schema(inline)]
    kind: TenderKind,
    /// Label the cashier and the day-close report show. Unique in the tenant ignoring letter case.
    #[schema(min_length = 1, max_length = 40, examples("BCA EDC"))]
    name: String,
    /// False when the tender is turned off: it is hidden from new sales and kept for old ones.
    #[schema(examples(true))]
    is_active: bool,
    /// Position in the list of tenders of the tenant, lowest first. The order a cashier sees is the order of `tenderIds` in `replaceOutletTenders`.
    #[schema(minimum = 0, examples(1))]
    sort_order: i32,
    /// When the tender was created.
    #[schema(format = DateTime, examples("2026-12-19T09:00:00.000Z"))]
    created_at: String,
    /// When the tender last changed.
    #[schema(format = DateTime, examples("2026-12-19T09:00:00.000Z"))]
    updated_at: String,
}

fn tender_example() -> serde_json::Value {
    json!({
        "id": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8e01",
        "kind": "edc_card",
        "name": "BCA EDC",
        "isActive": true,
        "sortOrder": 1,
        "createdAt": "2026-12-19T09:00:00.000Z",
        "updatedAt": "2026-12-19T09:00:00.000Z",
    })
}

success_body!(
    pub(super) TenderBody,
    "Body of a successful response that returns one tender.",
    Tender,
    object_result(Tender::name(), "The tender.", tender_example())
);

success_body!(
    pub(super) TenderListBody,
    "Body of a successful response that returns tenders.",
    Vec<Tender>,
    array_result(Tender::name(), "The tenders.", json!([tender_example()]))
);

/// Request body of `createTender`.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct TenderCreate {
    /// Id of the new tender, made by the client. A UUID in its 36-character form.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8e01")
    )]
    id: String,
    #[schema(inline)]
    kind: TenderKind,
    /// Name of the new tender. 1 to 40 characters, no blank at either end and no control character.
    #[schema(min_length = 1, max_length = 40, examples("BCA EDC"))]
    name: String,
    /// Whether the tender is on. Absent means true.
    #[schema(examples(true))]
    is_active: Option<bool>,
    /// Position in the list of tenders of the tenant, 0 or more. Absent or null puts the tender after the others.
    #[schema(minimum = 0, examples(1))]
    sort_order: Option<i32>,
}

/// Request body of `updateTender`. A field that is absent or null stays as it is.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct TenderUpdate {
    /// New name, with the rules of `name` in `createTender`.
    #[schema(min_length = 1, max_length = 40, examples("BCA EDC"))]
    name: Option<String>,
    /// False turns the tender off, which also takes it out of every outlet. True turns it on again but does not put it back in an outlet. The `cash` tender cannot be turned off.
    #[schema(examples(false))]
    is_active: Option<bool>,
    /// New position in the list of tenders of the tenant, 0 or more.
    #[schema(minimum = 0, examples(2))]
    sort_order: Option<i32>,
}

// The derive gives an array of strings no example and no `uuid` format on its items.
fn tender_ids_schema() -> Schema {
    ArrayBuilder::new()
        .items(
            ObjectBuilder::new()
                .schema_type(Type::String)
                .format(Some(SchemaFormat::Custom("uuid".to_owned())))
                .description(Some("Id of one tender."))
                .examples(["0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8e01"]),
        )
        .min_items(Some(1))
        .max_items(Some(MAX_SELECTED))
        .unique_items(true)
        .description(Some("The tenders the outlet accepts, in the order a cashier sees them. 1 to 20 ids of active tenders of the tenant, none twice, and the `cash` tender among them."))
        .examples([json!([
            "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8e00",
            "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8e01"
        ])])
        .into()
}

/// Request body of `replaceOutletTenders`.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct OutletTenderSelection {
    #[schema(schema_with = tender_ids_schema)]
    tender_ids: Vec<String>,
}

/// Query of `listTenders`.
#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(rename_all = "camelCase")]
pub(super) struct TenderListQuery {
    /// The page, counted from 1. Default 1.
    #[param(minimum = 1, example = 1)]
    page: Option<u64>,
    /// How many tenders a page holds, 1 to 200. Default 50.
    #[param(minimum = 1, maximum = 200, example = 50)]
    page_size: Option<u64>,
    /// `sortOrder`, `name` or `createdAt`, with `-` in front for descending order. Default `sortOrder`. Tenders with the same value come in the order of `id`.
    #[param(example = "sortOrder")]
    sort: Option<String>,
    /// `true` lists tenders that are on and `false` those that are off. Absent lists both.
    #[param(example = true)]
    is_active: Option<bool>,
    /// Only the tenders of this kind: `cash`, `edc_card`, `edc_qris`, `static_qris` or `bank_transfer`.
    #[param(example = "edc_card")]
    kind: Option<String>,
}

/// Query of `listOutletTenders`.
#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(rename_all = "camelCase")]
pub(super) struct OutletTenderListQuery {
    /// The page, counted from 1. Default 1.
    #[param(minimum = 1, example = 1)]
    page: Option<u64>,
    /// How many tenders a page holds, 1 to 200. Default 50.
    #[param(minimum = 1, maximum = 200, example = 50)]
    page_size: Option<u64>,
}

response_examples!(
    CreateTenderInvalid,
    "The body is not valid JSON, does not match the schema, or breaks a rule of one field (`E-100005`, which names the field), or the `kind` is `cash` (`E-140002`).",
    [
        ("invalidBody", "The body is refused.", ApiError::InvalidBody),
        (
            "cashKind",
            "A cash tender cannot be created.",
            ApiError::CashTenderCreate
        ),
    ]
);

response_examples!(
    CreateTenderConflict,
    "A tender with this name exists (`E-140001`), or the `id` belongs to a tender with other values (`E-100009`).",
    [
        (
            "nameTaken",
            "Another tender has this name.",
            ApiError::TenderNameTaken
        ),
        (
            "idConflict",
            "The `id` belongs to another tender.",
            ApiError::IdConflict
        ),
    ]
);

response_examples!(
    TenderWriteRefused,
    "A request from another site or without a matching CSRF token (`E-110007`), a user who lacks the permission the operation needs (`E-110011`), a user who does not work in all outlets (`E-180002`), or a tenant whose subscription is read-only (`E-100010`).",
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
            "The user does not work in all outlets.",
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
    UpdateTenderInvalid,
    "The body is not valid JSON, does not match the schema, or breaks a rule of one field (`E-100005`, which names the field), or a path parameter is malformed (`E-100008`).",
    [
        ("invalidBody", "The body is refused.", ApiError::InvalidBody),
        (
            "invalidPath",
            "A path parameter is malformed.",
            ApiError::InvalidQuery
        ),
    ]
);

response_examples!(
    UpdateTenderConflict,
    "Another tender has this name, ignoring letter case (`E-140001`), or the change turns the `cash` tender off (`E-140004`).",
    [
        (
            "nameTaken",
            "Another tender has this name.",
            ApiError::TenderNameTaken
        ),
        (
            "cashInactive",
            "The cash tender cannot be turned off.",
            ApiError::CashTenderInactive
        ),
    ]
);

response_type!(
    TenderMissing,
    ApiError::TenderNotFound,
    "The tender does not exist, or belongs to another tenant (`E-140003`)."
);

response_examples!(
    ReplaceOutletTendersInvalid,
    "The body is not valid JSON, does not match the schema, or breaks a rule of one field (`E-100005`, which names the field), a path parameter is malformed (`E-100008`), or the list lacks the `cash` tender or holds an unknown or inactive tender (`E-140005`).",
    [
        ("invalidBody", "The body is refused.", ApiError::InvalidBody),
        (
            "invalidPath",
            "A path parameter is malformed.",
            ApiError::InvalidQuery
        ),
        (
            "invalidList",
            "The list is not a valid selection.",
            ApiError::OutletTendersInvalid
        ),
    ]
);

// A tender insert or update that the unique index on the lowercase name refuses. The primary key
// is never the cause: an insert names it as its conflict target, and an update never changes it,
// and the one-cash-tender index is not reachable because `createTender` refuses `cash`.
fn write_error(error: DbErr) -> ApiError {
    match error.sql_err() {
        Some(SqlErr::UniqueConstraintViolation(_)) => ApiError::TenderNameTaken,
        _ => database_error(error),
    }
}

impl CreateHash for tender::Model {
    fn create_hash(&self) -> Option<&[u8]> {
        self.create_hash.as_deref()
    }

    fn insert_error(error: DbErr) -> ApiError {
        write_error(error)
    }
}

impl TryFrom<tender::Model> for Tender {
    type Error = ApiError;

    fn try_from(row: tender::Model) -> Result<Self, ApiError> {
        let kind = TenderKind::from_name(&row.kind).ok_or_else(|| {
            tracing::error!(tender_id = %row.id, "the tender has an unknown kind");
            ApiError::Internal
        })?;
        Ok(Self {
            id: row.id.to_string(),
            kind,
            name: row.name,
            is_active: row.is_active,
            sort_order: row.sort_order,
            created_at: utc_text(row.created_at),
            updated_at: utc_text(row.updated_at),
        })
    }
}

fn views(rows: Vec<tender::Model>) -> Result<Vec<Tender>, ApiError> {
    rows.into_iter().map(Tender::try_from).collect()
}

/// The tender `id` of the tenant. Another tenant's tender is not found, because row-level security
/// hides it from the transaction. A write locks the row until it commits, so two writes of one
/// tender run one after the other. `NO KEY UPDATE` leaves the selections that point at it alone.
async fn find(tx: &TenantTx, id: Uuid, lock: bool) -> Result<tender::Model, ApiError> {
    let mut select = tender::Entity::find_by_id((tx.tenant_id(), id));
    if lock {
        select = select.lock(LockType::NoKeyUpdate);
    }
    select
        .one(tx)
        .await
        .map_err(database_error)?
        .ok_or(ApiError::TenderNotFound)
}

// A `sortOrder` of a body is 0 or more, as the column says.
fn sort_order_field(value: i32) -> Result<i32, Response> {
    if value < 0 {
        return Err(invalid_field(
            "sortOrder",
            "`sortOrder` is 0 or more.".to_owned(),
        ));
    }
    Ok(value)
}

// The column and the direction of `sort` in `listTenders`.
fn parse_sort(raw: Option<&str>) -> Result<(tender::Column, Order), Response> {
    let raw = raw.unwrap_or("sortOrder");
    let (order, name) = raw
        .strip_prefix('-')
        .map_or((Order::Asc, raw), |name| (Order::Desc, name));
    let column = match name {
        "sortOrder" => tender::Column::SortOrder,
        "name" => tender::Column::Name,
        "createdAt" => tender::Column::CreatedAt,
        _ => {
            return Err(invalid_query(
                "`sort` is `sortOrder`, `name` or `createdAt`, with `-` in front for descending order."
                    .to_owned(),
            ));
        }
    };
    Ok((column, order))
}

/// The tenders of `ids`, in the order of `ids`. An id that names no row is left out.
fn in_order(ids: &[Uuid], mut rows: Vec<tender::Model>) -> Vec<tender::Model> {
    ids.iter()
        .filter_map(|id| {
            let at = rows.iter().position(|row| row.id == *id)?;
            Some(rows.swap_remove(at))
        })
        .collect()
}

// The ids of the tenders an outlet accepts, in cashier order.
async fn selection(tx: &TenantTx, outlet_id: Uuid) -> Result<Vec<Uuid>, ApiError> {
    Ok(outlet_tender::Entity::find()
        .filter(outlet_tender::Column::OutletId.eq(outlet_id))
        .order_by_asc(outlet_tender::Column::Position)
        .all(tx)
        .await
        .map_err(database_error)?
        .into_iter()
        .map(|row| row.tender_id)
        .collect())
}

// The outlets that still exist and accept the tender, which is who must hear of a change to it.
async fn holders(tx: &TenantTx, tender_id: Uuid) -> Result<Vec<Uuid>, ApiError> {
    let rows = tx
        .query_all_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "select o.id
             from outlet o
             join outlet_tender t on t.tenant_id = o.tenant_id and t.outlet_id = o.id
             where t.tender_id = $1 and o.archived_at is null",
            [tender_id.into()],
        ))
        .await
        .map_err(database_error)?;
    rows.iter()
        .map(|row| row.try_get("", "id").map_err(database_error))
        .collect()
}

#[utoipa::path(
    get,
    path = "/tenders",
    operation_id = "listTenders",
    tag = super::TENDERS_TAG,
    summary = "List the tenders of the tenant",
    description = "Returns one page of the tenders of the tenant, the ones that are off included unless `isActive` says otherwise. It needs `selling-settings.view`. The order is `sort`, then `id`. A cashier device does not call it: it gets the tenders of its outlet in the pull of the outlet.",
    params(TenderListQuery),
    security(("session" = [])),
    responses(
        (status = OK, description = "A page of tenders.", body = TenderListBody),
        (status = BAD_REQUEST, response = inline(InvalidQueryRequest)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(PermissionRefused)),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn list_tenders(
    principal: Principal,
    State(database): State<Database>,
    query: Result<ApiQuery<TenderListQuery>, Response>,
) -> Result<Json<TenderListBody>, Response> {
    principal.require(Permission::SellingSettingsView)?;
    let ApiQuery(query) = query?;
    let paging = Paging::new(query.page, query.page_size)?;
    let (column, order) = parse_sort(query.sort.as_deref())?;
    let kind = query
        .kind
        .as_deref()
        .map(|raw| {
            TenderKind::from_name(raw).ok_or_else(|| {
                invalid_query(
                    "`kind` is `cash`, `edc_card`, `edc_qris`, `static_qris` or `bank_transfer`."
                        .to_owned(),
                )
            })
        })
        .transpose()?;
    let mut select = tender::Entity::find();
    if let Some(is_active) = query.is_active {
        select = select.filter(tender::Column::IsActive.eq(is_active));
    }
    if let Some(kind) = kind {
        select = select.filter(tender::Column::Kind.eq(kind.name()));
    }
    let select = select
        .order_by(column, order)
        .order_by_asc(tender::Column::Id);

    let tx = TenantTx::begin(&database, principal.session.tenant_id)
        .await
        .map_err(database_error)?;
    let (rows, total) = paging.fetch(&tx, select).await?;
    tx.commit().await.map_err(database_error)?;
    Ok(Json(TenderListBody::new(views(rows)?, paging.meta(total))))
}

#[utoipa::path(
    post,
    path = "/tenders",
    operation_id = "createTender",
    tag = super::TENDERS_TAG,
    summary = "Create a tender",
    description = "Creates a tender with the `id` the client made. It needs `tenders.manage`, and a user who works in some outlets only gets 403 `E-180002`, because a tender belongs to the tenant. `kind` is one of `edc_card`, `edc_qris`, `static_qris` and `bank_transfer`: every tenant has its `cash` tender already, so `cash` answers 400 `E-140002`. A name that another tender has, ignoring letter case, answers 409 `E-140001`. A new tender is not offered at any outlet until `replaceOutletTenders` adds it. A repeat of the same `id` with the same values answers 200 with the stored tender and changes nothing, and the same `id` with other values answers 409 `E-100009`. The write is recorded as `tender.create`.",
    request_body(
        content = TenderCreate,
        description = "The new tender.",
        example = json!({
            "id": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8e01",
            "kind": "edc_card",
            "name": "BCA EDC",
        }),
    ),
    security(("session" = [], "csrf" = [])),
    responses(
        (status = CREATED, description = "The tender is created.", body = TenderBody),
        (status = OK, description = "The `id` and the values repeat an earlier create, so the stored tender is returned and nothing changed.", body = TenderBody),
        (status = BAD_REQUEST, response = inline(CreateTenderInvalid)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(TenderWriteRefused)),
        (status = CONFLICT, response = inline(CreateTenderConflict)),
        (status = PAYLOAD_TOO_LARGE, response = PayloadTooLarge),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn create_tender(
    principal: Principal,
    State(database): State<Database>,
    body: Result<ApiJson<TenderCreate>, Response>,
) -> Result<(StatusCode, Json<TenderBody>), Response> {
    principal.require(Permission::TendersManage)?;
    let ApiJson(body) = body?;
    let id = body_uuid(&body.id, "id")?;
    if matches!(body.kind, TenderKind::Cash) {
        return Err(ApiError::CashTenderCreate.into());
    }
    let name = display_text(body.name, "name", NAME_MAX)?;
    let sent_sort_order = body.sort_order.map(sort_order_field).transpose()?;
    if !principal.session.has_all_outlets {
        return Err(ApiError::OutletOutOfScope.into());
    }
    let is_active = body.is_active.unwrap_or(true);

    let tx = TenantTx::begin(&database, principal.session.tenant_id)
        .await
        .map_err(database_error)?;
    ensure_writable(&tx).await?;
    let sort_order = match sent_sort_order {
        Some(sort_order) => sort_order,
        // After the others. Two creates at once may pick the same place, which the order does not mind.
        None => tender::Entity::find()
            .select_only()
            .column_as(tender::Column::SortOrder.max(), "last")
            .into_tuple::<Option<i32>>()
            .one(&tx)
            .await
            .map_err(database_error)?
            .flatten()
            .map_or(0, |last| last.saturating_add(1)),
    };
    // What the client sent, so a repeat matches even after another create moved "last".
    let values = json!({
        "kind": body.kind.name(),
        "name": name,
        "isActive": is_active,
        "sortOrder": sent_sort_order,
    });
    let hash = create::hash(&values);
    let row = tender::ActiveModel {
        tenant_id: Set(tx.tenant_id()),
        id: Set(id),
        kind: Set(body.kind.name().to_owned()),
        name: Set(name.clone()),
        is_active: Set(is_active),
        sort_order: Set(sort_order),
        create_hash: Set(Some(hash.clone())),
        ..Default::default()
    };
    let created = create::insert::<tender::Entity>(&tx, id, row, &hash).await?;
    let status = match &created {
        Created::New(_) => {
            audit::record(
                &tx,
                Actor::Staff(principal.session.staff_id),
                "tender.create",
                "tender",
                id,
                None,
                Some(json!({
                    "kind": body.kind.name(),
                    "name": name,
                    "isActive": is_active,
                    "sortOrder": sort_order,
                })),
            )
            .await
            .map_err(database_error)?;
            StatusCode::CREATED
        }
        Created::Repeat(_) => StatusCode::OK,
    };
    tx.commit().await.map_err(database_error)?;
    Ok((
        status,
        Json(TenderBody::new(
            created.into_row().try_into()?,
            Meta::default(),
        )),
    ))
}

#[utoipa::path(
    patch,
    path = "/tenders/{tenderId}",
    operation_id = "updateTender",
    tag = super::TENDERS_TAG,
    summary = "Rename, turn on or off, or move a tender",
    description = "Changes the fields that the body names and leaves the others. The `kind` never changes. It needs `tenders.manage`, and a user who works in some outlets only gets 403 `E-180002`, because a tender belongs to the tenant. A name that another tender has, ignoring letter case, answers 409 `E-140001`, and an unknown tender answers 404 `E-140003`. Turning the `cash` tender off answers 409 `E-140004`. Turning a tender off takes it out of the list of every outlet in the same transaction, and the tills lose it at their next pull. Turning it on again does not put it back: `replaceOutletTenders` does. A sale that a till made offline with the tender is still accepted. A rename reaches the tills of the outlets that accept the tender. A body that changes nothing records no audit entry. The write is recorded as `tender.update`, with the changed fields only.",
    params(("tenderId" = String, Path, format = "uuid", description = "The tender.", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8e01")),
    request_body(
        content = TenderUpdate,
        description = "The fields to change.",
        example = json!({"name": "BCA EDC 2", "isActive": true}),
    ),
    security(("session" = [], "csrf" = [])),
    responses(
        (status = OK, description = "The tender after the change.", body = TenderBody),
        (status = BAD_REQUEST, response = inline(UpdateTenderInvalid)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(TenderWriteRefused)),
        (status = NOT_FOUND, response = inline(TenderMissing)),
        (status = CONFLICT, response = inline(UpdateTenderConflict)),
        (status = PAYLOAD_TOO_LARGE, response = PayloadTooLarge),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn update_tender(
    principal: Principal,
    State(database): State<Database>,
    Path(tender_id): Path<String>,
    body: Result<ApiJson<TenderUpdate>, Response>,
) -> Result<Json<TenderBody>, Response> {
    principal.require(Permission::TendersManage)?;
    let ApiJson(body) = body?;
    let tender_id = path_uuid(&tender_id, "tenderId")?;
    let name = body
        .name
        .map(|name| display_text(name, "name", NAME_MAX))
        .transpose()?;
    let sort_order = body.sort_order.map(sort_order_field).transpose()?;
    if !principal.session.has_all_outlets {
        return Err(ApiError::OutletOutOfScope.into());
    }

    let tx = TenantTx::begin(&database, principal.session.tenant_id)
        .await
        .map_err(database_error)?;
    ensure_writable(&tx).await?;
    let row = find(&tx, tender_id, true).await?;
    if body.is_active == Some(false) && row.kind == TenderKind::Cash.name() {
        return Err(ApiError::CashTenderInactive.into());
    }

    let mut changes = Changes::default();
    let mut active = row.clone().into_active_model();
    let renamed = name.filter(|name| *name != row.name);
    if let Some(name) = &renamed {
        changes.record("name", row.name.clone(), name.clone());
        active.name = Set(name.clone());
    }
    let switched = body.is_active.filter(|value| *value != row.is_active);
    if let Some(is_active) = switched {
        changes.record("isActive", row.is_active, is_active);
        active.is_active = Set(is_active);
    }
    if let Some(sort_order) = sort_order.filter(|value| *value != row.sort_order) {
        changes.record("sortOrder", row.sort_order, sort_order);
        active.sort_order = Set(sort_order);
    }

    let row = if changes.is_empty() {
        row
    } else {
        let updated = active.update(&tx).await.map_err(write_error)?;
        // A new name reaches the outlets that accept the tender, and a tender that is turned off
        // leaves them. Turning it on again does not bring it back.
        let turned_off = switched == Some(false);
        let reached = if renamed.is_some() || turned_off {
            holders(&tx, tender_id).await?
        } else {
            Vec::new()
        };
        if turned_off {
            outlet_tender::Entity::delete_many()
                .filter(outlet_tender::Column::TenderId.eq(tender_id))
                .exec(&tx)
                .await
                .map_err(database_error)?;
        }
        changes
            .write(
                &tx,
                Actor::Staff(principal.session.staff_id),
                "tender.update",
                "tender",
                tender_id,
            )
            .await
            .map_err(database_error)?;
        // The stamp is the last statement.
        stamp_outlets(&tx, &reached).await.map_err(database_error)?;
        updated
    };
    tx.commit().await.map_err(database_error)?;
    Ok(Json(TenderBody::new(row.try_into()?, Meta::default())))
}

#[utoipa::path(
    get,
    path = "/outlets/{outletId}/tenders",
    operation_id = "listOutletTenders",
    tag = super::TENDERS_TAG,
    summary = "List the tenders an outlet accepts",
    description = "Returns one page of the tenders the outlet accepts, in the order a cashier sees them. It needs `selling-settings.view`, and the outlet must be one the user works in. A tender that is off is never listed. A new outlet accepts the `cash` tender only. An archived outlet is returned as well. An outlet that exists but is not among the outlets the user works in answers 403 `E-180002`, and an unknown outlet, or one of another tenant, answers 404 `E-180001`.",
    params(
        ("outletId" = String, Path, format = "uuid", description = "The outlet.", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca0"),
        OutletTenderListQuery
    ),
    security(("session" = [])),
    responses(
        (status = OK, description = "A page of tenders.", body = TenderListBody),
        (status = BAD_REQUEST, response = inline(InvalidQueryRequest)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(OutletReadRefused)),
        (status = NOT_FOUND, response = inline(OutletMissing)),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn list_outlet_tenders(
    principal: Principal,
    State(database): State<Database>,
    Path(outlet_id): Path<String>,
    query: Result<ApiQuery<OutletTenderListQuery>, Response>,
) -> Result<Json<TenderListBody>, Response> {
    principal.require(Permission::SellingSettingsView)?;
    let ApiQuery(query) = query?;
    let outlet_id = path_uuid(&outlet_id, "outletId")?;
    let paging = Paging::new(query.page, query.page_size)?;

    let tx = TenantTx::begin(&database, principal.session.tenant_id)
        .await
        .map_err(database_error)?;
    find_in_scope(&tx, &principal.session, outlet_id, false).await?;
    let ids = selection(&tx, outlet_id).await?;
    let rows = tender::Entity::find()
        .filter(tender::Column::Id.is_in(ids.iter().copied()))
        .filter(tender::Column::IsActive.eq(true))
        .all(&tx)
        .await
        .map_err(database_error)?;
    tx.commit().await.map_err(database_error)?;
    let ordered = in_order(&ids, rows);
    let (page, total) = paging.slice(&ordered);
    Ok(Json(TenderListBody::new(
        views(page.to_vec())?,
        paging.meta(total),
    )))
}

// The ids of a `tenderIds` list: 1 to 20, each a UUID, none twice.
fn selected_ids(raw: &[String]) -> Result<Vec<Uuid>, Response> {
    if !(1..=MAX_SELECTED).contains(&raw.len()) {
        return Err(invalid_field(
            "tenderIds",
            format!("`tenderIds` holds 1 to {MAX_SELECTED} tenders."),
        ));
    }
    let mut ids: Vec<Uuid> = Vec::with_capacity(raw.len());
    for (position, text) in raw.iter().enumerate() {
        let field = format!("tenderIds.{position}");
        let id = uuid(text).ok_or_else(|| {
            let message = format!("`{field}` is not a UUID.");
            invalid_field(field.clone(), message)
        })?;
        if ids.contains(&id) {
            let message = format!("`{field}` is in the list already.");
            return Err(invalid_field(field, message));
        }
        ids.push(id);
    }
    Ok(ids)
}

#[utoipa::path(
    put,
    path = "/outlets/{outletId}/tenders",
    operation_id = "replaceOutletTenders",
    tag = super::TENDERS_TAG,
    summary = "Replace the tenders an outlet accepts",
    description = "Replaces the whole list of the outlet. The order of `tenderIds` is the order a cashier sees. It needs `tenders.manage`, and the outlet must be one the user works in. The list holds 1 to 20 ids, none twice, and a malformed id is refused as `E-100005` on its position. A list that lacks the `cash` tender, or holds an unknown tender or one that is off, answers 400 `E-140005`. An archived outlet answers 409 `E-180004`. The same list in the same order changes nothing and records no audit entry. The change reaches the tills of the outlet at their next pull. The write is recorded as `outlet_tenders.replace`, with the ids before and after.",
    params(("outletId" = String, Path, format = "uuid", description = "The outlet.", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca0")),
    request_body(
        content = OutletTenderSelection,
        description = "The tenders the outlet accepts, in cashier order.",
        example = json!({"tenderIds": ["0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8e00", "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8e01"]}),
    ),
    security(("session" = [], "csrf" = [])),
    responses(
        (status = OK, description = "The tenders of the outlet after the change, in cashier order.", body = TenderListBody),
        (status = BAD_REQUEST, response = inline(ReplaceOutletTendersInvalid)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(OutletSettingWriteRefused)),
        (status = NOT_FOUND, response = inline(OutletMissing)),
        (status = CONFLICT, response = inline(UpdateOutletConflict)),
        (status = PAYLOAD_TOO_LARGE, response = PayloadTooLarge),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn replace_outlet_tenders(
    principal: Principal,
    State(database): State<Database>,
    Path(outlet_id): Path<String>,
    body: Result<ApiJson<OutletTenderSelection>, Response>,
) -> Result<Json<TenderListBody>, Response> {
    principal.require(Permission::TendersManage)?;
    let ApiJson(body) = body?;
    let outlet_id = path_uuid(&outlet_id, "outletId")?;
    let ids = selected_ids(&body.tender_ids)?;

    let tx = TenantTx::begin(&database, principal.session.tenant_id)
        .await
        .map_err(database_error)?;
    ensure_writable(&tx).await?;
    let outlet = find_in_scope(&tx, &principal.session, outlet_id, true).await?;
    if outlet.archived_at.is_some() {
        return Err(ApiError::OutletArchived.into());
    }
    // `SHARE` conflicts with the `NO KEY UPDATE` of a tender being turned off, which the key check
    // of the insert below does not: without it a tender that is turned off at this moment could
    // still be put in the list, and its deactivation would miss the outlet.
    let rows = tender::Entity::find()
        .filter(tender::Column::Id.is_in(ids.iter().copied()))
        .lock(LockType::Share)
        .all(&tx)
        .await
        .map_err(database_error)?;
    if rows.len() != ids.len()
        || rows.iter().any(|row| !row.is_active)
        || !rows.iter().any(|row| row.kind == TenderKind::Cash.name())
    {
        return Err(ApiError::OutletTendersInvalid.into());
    }

    let before = selection(&tx, outlet_id).await?;
    if before != ids {
        outlet_tender::Entity::delete_many()
            .filter(outlet_tender::Column::OutletId.eq(outlet_id))
            .exec(&tx)
            .await
            .map_err(database_error)?;
        let added =
            ids.iter()
                .zip(0_i16..)
                .map(|(tender_id, position)| outlet_tender::ActiveModel {
                    tenant_id: Set(tx.tenant_id()),
                    outlet_id: Set(outlet_id),
                    tender_id: Set(*tender_id),
                    position: Set(position),
                });
        outlet_tender::Entity::insert_many(added)
            .exec_without_returning(&tx)
            .await
            .map_err(database_error)?;
        let texts = |ids: &[Uuid]| ids.iter().map(Uuid::to_string).collect::<Vec<_>>();
        audit::record(
            &tx,
            Actor::Staff(principal.session.staff_id),
            "outlet_tenders.replace",
            "outlet_tenders",
            outlet_id,
            Some(json!({"tenderIds": texts(&before)})),
            Some(json!({"tenderIds": texts(&ids)})),
        )
        .await
        .map_err(database_error)?;
        // The stamp is the last statement.
        stamp_outlet(&tx, outlet_id, SyncChangeAction::Upsert)
            .await
            .map_err(database_error)?;
    }
    tx.commit().await.map_err(database_error)?;
    Ok(Json(TenderListBody::new(
        views(in_order(&ids, rows))?,
        Meta::default(),
    )))
}
