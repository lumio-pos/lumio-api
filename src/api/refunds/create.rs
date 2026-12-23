// `createRefund`. The handler reads the body and who calls, and `refund_sale` does the work in the
// transaction it is given. A cashier device first proves the staff member with a PIN (`pin.rs`),
// in transactions of their own, and then refunds in a new one.
//
// The order of the locks is the order of the steps: the sale row, which makes every refund of one
// sale run one after another and the twins of one id with it, then the shift (the advisory lock and
// the row, as a push takes them), then the outlet stock lock and the levels of the items, and last
// the rollup rows of the sales reports (`reports::rollup`, which takes the stock lock again for a
// refund that restocks nothing). A push of a till takes the shift and the levels in the same order
// and never waits on a sale row, so there is no cycle in normal use. One remains: a push that holds
// the stock lock of the outlet for a sale of one shift and then takes another open shift of the
// same till (the flag `second_open_on_device`) against a refund that names that other shift.
// PostgreSQL stops one of the two, and the push is retried. The refund itself is claimed after the
// levels, because its time is read once the locks are held (`stock/ledger.rs`), and the app has no
// right to change that time later.

use std::collections::HashSet;

use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
    response::Response,
};
use sea_orm::{
    ActiveValue::Set, ColumnTrait, Condition, EntityTrait, QueryFilter, QueryOrder, QuerySelect,
    prelude::Uuid, sea_query::LockType,
};
use serde::Deserialize;
use serde_json::{Value, json};
use utoipa::ToSchema;

use super::{
    RefundCaller, RefundReason, StockAction,
    amounts::{self, LineFacts},
    pin::{self, StaffProof},
    read::{self, RefundBody},
    write::{Planned, count_refunded, lock_open_shift, pay_cash, refund_tender, set_status, sum},
};
use crate::{
    api::{
        create::{self, CreateHash, Created},
        envelope::{Meta, capped_array_result},
        error::{
            ApiError, DatabaseUnavailable, Internal, NotSignedIn, PayloadTooLarge,
            RateLimitedOrBusy, database_error, invalid_field, response_examples, response_type,
        },
        fields::{body_uuid, optional_text, path_uuid},
        json::ApiJson,
        rate_limit::RateLimiter,
        read_only::ensure_writable,
        reports::rollup,
        stock::{
            self, Costs,
            refunds::{self as stock_refunds, RefundedLine},
        },
        sync::change::stamp_cash_refund,
        tenders::TenderKind,
    },
    audit::{self, Actor},
    db::{
        Database, TenantTx,
        entity::{refund, refund_line, sale, sale_line, staff},
    },
    identity::{DeviceSession, Identity, Pin, Session},
    permission::Permission,
};

/// The most lines one refund holds.
const LINES_MAX: usize = 200;
const NOTE_MAX: usize = 500;
const REFERENCE_MAX: usize = 64;

impl CreateHash for refund::Model {
    fn create_hash(&self) -> Option<&[u8]> {
        Some(&self.create_hash)
    }
}

fn create_lines() -> utoipa::openapi::Schema {
    capped_array_result(
        RefundLineCreate::name(),
        "The lines to refund, 1 to 200, each sale line at most once.",
        json!([{
            "saleLineId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b9b01",
            "quantity": 1,
            "stockAction": "return_to_stock",
        }]),
        LINES_MAX,
    )
}

/// Request body of `createRefund`.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(in crate::api) struct RefundCreate {
    /// Id of the refund, made by the client. A UUID in its 36-character form.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7ba001")
    )]
    id: String,
    /// The staff member who refunds, who proves it with `staffPin`. Required from a cashier device. It must be null or absent from the back office, where the signed-in user is the staff member.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8c20")
    )]
    staff_id: Option<String>,
    /// The PIN of `staffId`: exactly 6 digits. Required from a cashier device and refused from the back office. It is never logged or stored.
    #[schema(pattern = "^[0-9]{6}$", examples("482916"))]
    staff_pin: Option<String>,
    #[schema(inline)]
    reason: RefundReason,
    /// Free text, 1 to 500 characters with no blank at either end and no control character. Required when `reason` is `other`.
    #[schema(min_length = 1, max_length = 500, examples("The cup was cracked"))]
    note: Option<String>,
    #[schema(schema_with = create_lines)]
    lines: Vec<RefundLineCreate>,
    /// The tender to pay back by. It must be on, and accepted at the outlet of the sale. It need not be the tender the sale was paid with.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8e01")
    )]
    tender_id: String,
    /// The reference of the pay-back, 1 to 64 characters with no blank at either end and no control character. Null or absent when there is none.
    #[schema(min_length = 1, max_length = 64, examples("TRF-20261221-0042"))]
    reference_number: Option<String>,
    /// The open shift of the outlet of the sale that the cash leaves from. Required when the tender is cash. With another tender it is optional, and the refund then counts in the totals of that shift. From a cashier device it must be an open shift of that device.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8e10")
    )]
    shift_id: Option<String>,
}

/// One line of a refund.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(in crate::api) struct RefundLineCreate {
    /// The line of the sale to refund.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b9b01")
    )]
    sale_line_id: String,
    /// The quantity to refund, a whole number from 1 up to what remains refundable on the line.
    #[schema(format = Int32, minimum = 1, examples(1))]
    quantity: i32,
    #[schema(inline)]
    stock_action: StockAction,
}

response_examples!(
    CreateRefundInvalid,
    "The body is not valid JSON, does not match the schema, or breaks a rule of one field (`E-100005`, which names the field, such as a device without `staffId` or `staffPin`, a user with either, or a `staffPin` that is not 6 digits), a path parameter is malformed (`E-100008`), a refund line names a line that is not on the sale or names one twice (`E-400003`), the tender is unknown, off, or not accepted at the outlet (`E-400005`), a cash refund names no shift (`E-400006`), or the reason is `other` and there is no note (`E-400008`). The `field` of a line names its position, such as `lines.2.saleLineId`.",
    [
        ("invalidBody", "The body is refused.", ApiError::InvalidBody),
        (
            "invalidPath",
            "A path parameter is malformed.",
            ApiError::InvalidQuery
        ),
        (
            "lineInvalid",
            "A line is not on the sale, or is named twice.",
            ApiError::RefundLineInvalid
        ),
        (
            "tenderInvalid",
            "The tender cannot be paid back by here.",
            ApiError::RefundTenderInvalid
        ),
        (
            "shiftRequired",
            "A cash refund names no shift.",
            ApiError::RefundShiftRequired
        ),
        (
            "noteRequired",
            "The reason is `other` and there is no note.",
            ApiError::RefundNoteRequired
        ),
    ]
);

response_examples!(
    CreateRefundRefused,
    "A request from another site or without a matching CSRF token (`E-110007`), a user or a staff member of a device whose role lacks `sales.refund` (`E-110011`), a tenant whose subscription is read-only (`E-100010`), a revoked device (`E-170005`), or a device call whose staff PIN is wrong (`E-160005`), whose staff profile is locked (`E-160006`) or is no longer active in the outlet of the device (`E-160007`).",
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
            "deviceRevoked",
            "The device is revoked.",
            ApiError::DeviceRevoked
        ),
        (
            "wrongStaffPin",
            "The staff PIN is wrong, or the profile is unknown or has no PIN.",
            ApiError::WrongStaffPin
        ),
        (
            "staffPinLocked",
            "The staff profile is locked.",
            ApiError::StaffPinLocked
        ),
        (
            "staffNotInOutlet",
            "The staff profile is no longer active in the outlet of the device.",
            ApiError::StaffNotInOutlet
        ),
    ]
);

response_type!(
    CreateRefundMissing,
    ApiError::SaleNotFound,
    "The sale does not exist, belongs to another tenant, or is in an outlet the user or the device does not work in (`E-400001`)."
);

response_examples!(
    CreateRefundConflict,
    "The `id` belongs to a refund with other values (`E-100009`), a quantity is above what remains refundable (`E-400004`), or the shift is not an open shift of the outlet of the sale, or from a device not an open shift of that device (`E-400007`).",
    [
        (
            "idConflict",
            "The id belongs to a refund with other values.",
            ApiError::IdConflict
        ),
        (
            "quantityTooHigh",
            "A quantity is above what remains refundable.",
            ApiError::RefundQuantityTooHigh
        ),
        (
            "shiftNotOpen",
            "The shift is not an open shift of the outlet of the sale, or of the device.",
            ApiError::RefundShiftNotOpen
        ),
    ]
);

struct RequestLine {
    sale_line_id: Uuid,
    quantity: i32,
    action: StockAction,
}

/// A refund as the body asked for it, checked for its shape and ready to run.
pub(in crate::api) struct RefundRequest {
    id: Uuid,
    sale_id: Uuid,
    // The staff member a device names and the PIN it typed. None from the back office.
    proof: Option<StaffProof>,
    reason: RefundReason,
    note: Option<String>,
    lines: Vec<RequestLine>,
    tender_id: Uuid,
    reference_number: Option<String>,
    shift_id: Option<Uuid>,
    hash: Vec<u8>,
}

impl RefundRequest {
    // The body in the order of its fields, so the first rule it breaks is the one named. A line is
    // named by its position. Every rule that the body alone decides is checked here, before any
    // transaction, so a request that can never refund never counts a PIN.
    pub(in crate::api) fn read(
        sale_id: Uuid,
        body: RefundCreate,
        from_device: bool,
    ) -> Result<Self, Response> {
        let id = body_uuid(&body.id, "id")?;
        let proof = staff_proof(body.staff_id, body.staff_pin, from_device)?;
        let note = optional_text(body.note, "note", NOTE_MAX)?;
        if body.reason == RefundReason::Other && note.is_none() {
            return Err(ApiError::RefundNoteRequired.into());
        }
        if body.lines.is_empty() || body.lines.len() > LINES_MAX {
            return Err(invalid_field(
                "lines",
                format!("`lines` holds 1 to {LINES_MAX} lines."),
            ));
        }
        let mut seen = HashSet::new();
        let mut lines = Vec::with_capacity(body.lines.len());
        for (index, line) in body.lines.iter().enumerate() {
            let line_field = format!("lines.{index}.saleLineId");
            let sale_line_id = body_uuid(&line.sale_line_id, line_field.clone())?;
            if !seen.insert(sale_line_id) {
                return Err(ApiError::RefundLineInvalid.into_response_in_field(line_field));
            }
            if line.quantity < 1 {
                return Err(invalid_field(
                    format!("lines.{index}.quantity"),
                    "`quantity` is a whole number of 1 or more.".to_owned(),
                ));
            }
            lines.push(RequestLine {
                sale_line_id,
                quantity: line.quantity,
                action: line.stock_action,
            });
        }
        let tender_id = body_uuid(&body.tender_id, "tenderId")?;
        let reference_number =
            optional_text(body.reference_number, "referenceNumber", REFERENCE_MAX)?;
        let shift_id = body
            .shift_id
            .map(|raw| body_uuid(&raw, "shiftId"))
            .transpose()?;
        let mut request = Self {
            id,
            sale_id,
            proof,
            reason: body.reason,
            note,
            lines,
            tender_id,
            reference_number,
            shift_id,
            hash: Vec::new(),
        };
        request.hash = request.hash_of();
        Ok(request)
    }

    // The values that the hash covers, with the lines in ascending order of sale line, so the order
    // of the body does not make another refund. The staff member is in it only for a device, so the
    // hash of a refund of the back office is the one it had before devices refunded. The PIN never
    // is: it proves who asks and is not a value of the refund.
    fn hash_of(&self) -> Vec<u8> {
        let mut lines: Vec<&RequestLine> = self.lines.iter().collect();
        lines.sort_by_key(|line| line.sale_line_id);
        let mut values = json!({
            "saleId": self.sale_id.to_string(),
            "reason": self.reason.name(),
            "note": self.note,
            "tenderId": self.tender_id.to_string(),
            "referenceNumber": self.reference_number,
            "shiftId": self.shift_id.map(|id| id.to_string()),
            "lines": lines
                .iter()
                .map(|line| json!({
                    "saleLineId": line.sale_line_id.to_string(),
                    "quantity": line.quantity,
                    "stockAction": line.action.name(),
                }))
                .collect::<Vec<Value>>(),
        });
        if let Some(proof) = &self.proof {
            values["staffId"] = json!(proof.staff_id.to_string());
        }
        create::hash(&values)
    }
}

// The two fields of the staff member. A device needs both, and the back office neither: its staff
// member is the signed-in user. The PIN is parsed at once, so the text of it goes no further.
fn staff_proof(
    staff_id: Option<String>,
    staff_pin: Option<String>,
    from_device: bool,
) -> Result<Option<StaffProof>, Response> {
    if !from_device {
        for (field, given) in [
            ("staffId", staff_id.is_some()),
            ("staffPin", staff_pin.is_some()),
        ] {
            if given {
                return Err(invalid_field(
                    field,
                    format!("`{field}` is only for a cashier device."),
                ));
            }
        }
        return Ok(None);
    }
    let staff_id = staff_id.ok_or_else(|| {
        invalid_field(
            "staffId",
            "`staffId` is required from a cashier device.".to_owned(),
        )
    })?;
    let staff_id = body_uuid(&staff_id, "staffId")?;
    let staff_pin = staff_pin.ok_or_else(|| {
        invalid_field(
            "staffPin",
            "`staffPin` is required from a cashier device.".to_owned(),
        )
    })?;
    let pin = Pin::attempt(&staff_pin)
        .ok_or_else(|| invalid_field("staffPin", "`staffPin` is exactly 6 digits.".to_owned()))?;
    Ok(Some(StaffProof { staff_id, pin }))
}

/// Who refunds: the staff member, the name the profile has now, and the device when a staff member
/// refunds on one.
pub(in crate::api) struct Refunder {
    pub(in crate::api) staff_id: Uuid,
    pub(in crate::api) staff_name: String,
    pub(in crate::api) device_id: Option<Uuid>,
}

impl Refunder {
    fn actor(&self) -> Actor {
        match self.device_id {
            Some(device_id) => Actor::StaffOnDevice {
                staff_id: self.staff_id,
                device_id,
            },
            None => Actor::Staff(self.staff_id),
        }
    }

    // The name is kept on the refund, so a later rename leaves it.
    async fn user(tx: &TenantTx, session: &Session) -> Result<Self, ApiError> {
        let staff = staff::Entity::find_by_id((tx.tenant_id(), session.staff_id))
            .one(tx)
            .await
            .map_err(database_error)?
            .ok_or_else(|| {
                tracing::error!(staff_id = %session.staff_id, "the staff member of a session is not there");
                ApiError::Internal
            })?;
        Ok(Self {
            staff_id: staff.id,
            staff_name: staff.name,
            device_id: None,
        })
    }
}

#[utoipa::path(
    post,
    path = "/sales/{saleId}/refunds",
    operation_id = "createRefund",
    tag = crate::api::REFUNDS_TAG,
    summary = "Refund part or all of a sale",
    description = "Pays back the lines of one sale by one tender, in one step. The back office calls it with `sales.refund`, for a sale of an outlet the user works in, an archived one included. A cashier device that is online calls it for a sale of its own outlet, and then `staffId` and `staffPin` name and prove the staff member, whose role needs `sales.refund`. The back office sends neither. For a device the checks run in this order: the shape of the body, the state of the device and of the tenant, the PIN, the staff member, then every other rule. A wrong PIN counts whatever else the refund is refused for, and a profile that does not exist, has no PIN or does not work in the outlet is not told apart from one (403 `E-160005`). The fifth wrong PIN in a row locks the profile for 15 minutes and the tenth until a manager sets a new PIN, and a locked profile answers 403 `E-160006` even for the right PIN. Too many checks from one device answer 429 `E-100007` or `E-110009`, and nothing is counted. The `id` is the id of the refund. Each line names a sale line, a whole `quantity` and a `stockAction`, and the server works out the amount: the line total times all units refunded so far, these included, over the units sold, rounded half up, less the `refundedAmount` of the line, so the refunds of one line add up to the line total exactly. A line that was free pays back 0 and can still go back to stock. The tax inside the amount follows from it. `tenderId` is a tender that is on and accepted at the outlet of the sale, which need not be the one the sale was paid with. Cash needs a `shiftId`, an open shift of that outlet, and the cash is taken out of it so its expected cash falls and a cash movement of the kind `cash_refund` is listed for it. From a device the shift must be an open shift of that device, and the device gets the movement with its next pull, not in this answer. The till pulls right after a cash refund it made and, while online, before it shows the difference at a close. Another tender takes a `shiftId` only if the refund should count in that shift. `reason` is `customer_returned`, `wrong_item`, `quality_issue`, `cashier_error` or `other`, and `other` needs a `note`. Each line goes back to stock or is written off as waste, and `costAmount` shows the cost only to a user with `costs.view`, never to a device. The status of the sale becomes `partially_refunded` or `refunded`, and `refundedQuantity` and `refundedAmount` of its lines go up. A line is named once, and a quantity above what remains answers 409 `E-400004` on `lines.<n>.quantity`. A line that is not on the sale answers 400 `E-400003` on `lines.<n>.saleLineId`, a tender that cannot be used 400 `E-400005`, a cash refund without a shift 400 `E-400006`, a shift that is unknown, closed, of another outlet or, from a device, of another device 409 `E-400007`, and `other` without a note 400 `E-400008`. A shift that the back office closed counts as closed, and no pull tells the till: the cashier closes it on the till and opens a new one. A tenant in `read_only` answers 403 `E-100010`. Nothing of the refund is written when a rule fails, but the count of a PIN stays. A repeat of the same `id` with the same values answers 200 with the stored refund and changes nothing, and from a device it needs the right PIN again. The same `id` with other values, or for another sale, or another `staffId`, answers 409 `E-100009`. The write is recorded as `refund.create`, without any cost, and never with a PIN.",
    params(("saleId" = String, Path, format = "uuid", description = "The sale to refund.", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b9a01")),
    request_body(
        content = RefundCreate,
        description = "The refund and its lines.",
        example = json!({
            "id": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7ba001",
            "staffId": null,
            "staffPin": null,
            "reason": "customer_returned",
            "note": null,
            "lines": [{
                "saleLineId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b9b01",
                "quantity": 1,
                "stockAction": "return_to_stock",
            }],
            "tenderId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8e01",
            "referenceNumber": null,
            "shiftId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8e10",
        }),
    ),
    security(("session" = [], "csrf" = []), ("device" = [])),
    responses(
        (status = CREATED, description = "The refund is made.", body = RefundBody),
        (status = OK, description = "The `id` and the values repeat an earlier refund, so the stored refund is returned and nothing changed.", body = RefundBody),
        (status = BAD_REQUEST, response = inline(CreateRefundInvalid)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(CreateRefundRefused)),
        (status = NOT_FOUND, response = inline(CreateRefundMissing)),
        (status = CONFLICT, response = inline(CreateRefundConflict)),
        (status = PAYLOAD_TOO_LARGE, response = PayloadTooLarge),
        (status = TOO_MANY_REQUESTS, response = RateLimitedOrBusy),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(in crate::api) async fn create_refund(
    caller: RefundCaller,
    State(database): State<Database>,
    State(identity): State<Identity>,
    State(limiter): State<RateLimiter>,
    Path(sale_id): Path<String>,
    body: Result<ApiJson<RefundCreate>, Response>,
) -> Result<(StatusCode, Json<RefundBody>), Response> {
    if let RefundCaller::User(principal) = &caller {
        principal.require(Permission::SalesRefund)?;
    }
    let ApiJson(body) = body?;
    let sale_id = path_uuid(&sale_id, "saleId")?;
    let request = RefundRequest::read(sale_id, body, matches!(caller, RefundCaller::Device(_)))?;
    match caller {
        RefundCaller::User(principal) => by_user(&database, &principal.session, &request).await,
        RefundCaller::Device(session) => {
            by_device(&database, &identity, &limiter, &session, &request).await
        }
    }
}

async fn by_user(
    database: &Database,
    session: &Session,
    request: &RefundRequest,
) -> Result<(StatusCode, Json<RefundBody>), Response> {
    let tx = TenantTx::begin(database, session.tenant_id)
        .await
        .map_err(database_error)?;
    let refunder = Refunder::user(&tx, session).await?;
    let scope = session.outlet_filter(sale::Column::OutletId);
    let created = refund_sale(&tx, &refunder, scope, request).await?;
    finish(tx, created, Costs::of(session)).await
}

// The PIN first, in transactions of their own, and then the refund in a new one that reads the
// staff member again.
async fn by_device(
    database: &Database,
    identity: &Identity,
    limiter: &RateLimiter,
    session: &DeviceSession,
    request: &RefundRequest,
) -> Result<(StatusCode, Json<RefundBody>), Response> {
    let Some(proof) = &request.proof else {
        tracing::error!("a refund of a device has no staff proof");
        return Err(ApiError::Internal.into());
    };
    pin::prove(database, identity, limiter, session, proof).await?;

    let tx = TenantTx::begin(database, session.tenant_id)
        .await
        .map_err(database_error)?;
    pin::ensure_device_usable(&tx, session).await?;
    let refunder = pin::refunder(&tx, session, proof.staff_id).await?;
    let scope = Condition::all().add(sale::Column::OutletId.eq(session.outlet_id));
    let created = refund_sale(&tx, &refunder, scope, request).await?;
    finish(tx, created, Costs::none()).await
}

async fn finish(
    tx: TenantTx,
    created: Created<refund::Model>,
    costs: Costs,
) -> Result<(StatusCode, Json<RefundBody>), Response> {
    let status = match created {
        Created::New(_) => StatusCode::CREATED,
        Created::Repeat(_) => StatusCode::OK,
    };
    let refund = read::detail_of(&tx, created.into_row(), costs).await?;
    tx.commit().await.map_err(database_error)?;
    Ok((status, Json(RefundBody::new(refund, Meta::default()))))
}

/// Refunds the lines of a sale in the open transaction `tx`, for `refunder`, if the sale is in
/// `scope`. The caller has checked who may refund and commits afterwards. The audit entry and the
/// stamp of the cash refund are the last writes, in that order.
pub(in crate::api) async fn refund_sale(
    tx: &TenantTx,
    refunder: &Refunder,
    scope: Condition,
    request: &RefundRequest,
) -> Result<Created<refund::Model>, Response> {
    ensure_writable(tx).await?;
    // The lock serialises every refund of the sale, and so the twins of one id.
    let sale = sale::Entity::find_by_id((tx.tenant_id(), request.sale_id))
        .filter(scope)
        .lock(LockType::NoKeyUpdate)
        .one(tx)
        .await
        .map_err(database_error)?
        .ok_or(ApiError::SaleNotFound)?;
    if let Some(stored) = create::find::<refund::Entity>(tx, request.id, &request.hash).await? {
        return Ok(Created::Repeat(stored));
    }

    let sold = sale_line::Entity::find()
        .filter(sale_line::Column::TenantId.eq(tx.tenant_id()))
        .filter(sale_line::Column::SaleId.eq(sale.id))
        .order_by_asc(sale_line::Column::Position)
        .order_by_asc(sale_line::Column::Id)
        .all(tx)
        .await
        .map_err(database_error)?;
    let chosen = choose_lines(request, &sold)?;
    let kind = refund_tender(tx, sale.outlet_id, request.tender_id).await?;
    let is_cash = matches!(kind, TenderKind::Cash);
    if is_cash && request.shift_id.is_none() {
        return Err(ApiError::RefundShiftRequired.into());
    }
    if let Some(shift_id) = request.shift_id {
        lock_open_shift(tx, sale.outlet_id, shift_id, refunder.device_id).await?;
    }
    ensure_remaining(&chosen, &sold)?;

    let planned = plan_lines(&sale, &sold, &chosen);
    let total_amount = sum(planned.iter().map(|line| line.amount))?;
    let tax_amount = sum(planned.iter().map(|line| line.tax))?;
    let stock = stock_refunds::plan(
        tx,
        sale.outlet_id,
        sale.id,
        &planned
            .iter()
            .map(|line| RefundedLine {
                id: line.row.id,
                position: line.row.position,
                sold: line.row.quantity,
                refunded: line.row.refunded_quantity,
                quantity: line.quantity,
                action: line.action,
            })
            .collect::<Vec<_>>(),
    )
    .await?;
    let clock = stock::clock(tx, sale.outlet_id).await?;

    let header = refund::ActiveModel {
        tenant_id: Set(tx.tenant_id()),
        id: Set(request.id),
        sale_id: Set(sale.id),
        outlet_id: Set(sale.outlet_id),
        business_date: Set(clock.business_date),
        created_at: Set(clock.at),
        reason: Set(request.reason.name().to_owned()),
        note: Set(request.note.clone()),
        tender_id: Set(request.tender_id),
        kind: Set(kind.name().to_owned()),
        reference_number: Set(request.reference_number.clone()),
        total_amount: Set(total_amount),
        tax_amount: Set(tax_amount),
        staff_id: Set(refunder.staff_id),
        staff_name: Set(refunder.staff_name.clone()),
        shift_id: Set(request.shift_id),
        device_id: Set(refunder.device_id),
        create_hash: Set(request.hash.clone()),
    };
    let stored =
        match create::insert::<refund::Entity>(tx, request.id, header, &request.hash).await? {
            Created::New(stored) => stored,
            // Not reached today: the sale lock above has serialised the twins of one sale, and a twin
            // on another sale has another hash. It stays because `insert` can answer it.
            repeat @ Created::Repeat(_) => return Ok(repeat),
        };

    refund_line::Entity::insert_many(planned.iter().map(|line| refund_line::ActiveModel {
        tenant_id: Set(tx.tenant_id()),
        refund_id: Set(request.id),
        sale_id: Set(sale.id),
        sale_line_id: Set(line.row.id),
        quantity: Set(line.quantity),
        amount: Set(line.amount),
        tax_amount: Set(line.tax),
        stock_action: Set(line.action.name().to_owned()),
        cost_e4: Set(stock.line_cost(line.row.id)),
    }))
    .exec_without_returning(tx)
    .await
    .map_err(database_error)?;
    stock
        .write(
            tx,
            &stock_refunds::Stamp {
                outlet_id: sale.outlet_id,
                sale_id: sale.id,
                refund_id: request.id,
                staff_id: refunder.staff_id,
            },
            &clock,
        )
        .await?;
    count_refunded(tx, sale.id, &planned).await?;
    set_status(tx, sale.id).await?;
    let cash_movement_id = match request.shift_id {
        Some(shift_id) if is_cash && total_amount > 0 => {
            Some(pay_cash(tx, shift_id, total_amount, refunder.staff_id, &clock).await?)
        }
        _ => None,
    };
    // The refund counts on its own business date, which is the one of the clock and may be a later
    // date than the sale's. A repeat of a refund returned before any write above.
    rollup::add_refund(
        tx,
        sale.outlet_id,
        clock.business_date,
        total_amount,
        tax_amount,
    )
    .await
    .map_err(database_error)?;

    let after = audit_after(
        &sale,
        request,
        kind,
        (total_amount, tax_amount),
        &planned,
        cash_movement_id,
    );
    audit::record(
        tx,
        refunder.actor(),
        "refund.create",
        "refund",
        request.id,
        None,
        Some(after),
    )
    .await
    .map_err(database_error)?;
    // The till that owns the shift learns the cash from its pull. The stamp takes the version of
    // the tenant and holds it to the commit, so nothing is written after it.
    if let Some(movement_id) = cash_movement_id {
        stamp_cash_refund(tx, movement_id, sale.outlet_id)
            .await
            .map_err(database_error)?;
    }
    Ok(Created::New(stored))
}

// The line of the sale that each line of the body names, with its place in `sold`. A name that is
// not on the sale is told by its position in the body.
fn choose_lines<'a>(
    request: &'a RefundRequest,
    sold: &[sale_line::Model],
) -> Result<Vec<(usize, &'a RequestLine)>, Response> {
    request
        .lines
        .iter()
        .enumerate()
        .map(|(index, line)| {
            sold.iter()
                .position(|row| row.id == line.sale_line_id)
                .map(|at| (at, line))
                .ok_or_else(|| {
                    ApiError::RefundLineInvalid
                        .into_response_in_field(format!("lines.{index}.saleLineId"))
                })
        })
        .collect()
}
// Each quantity is at most what remains refundable on its line. A line of 0 or less sold nothing,
// so nothing remains.
fn ensure_remaining(
    chosen: &[(usize, &RequestLine)],
    sold: &[sale_line::Model],
) -> Result<(), Response> {
    for (index, (at, line)) in chosen.iter().enumerate() {
        let row = &sold[*at];
        if line.quantity > row.quantity.max(0) - row.refunded_quantity {
            return Err(ApiError::RefundQuantityTooHigh
                .into_response_in_field(format!("lines.{index}.quantity")));
        }
    }
    Ok(())
}

impl From<&sale_line::Model> for LineFacts {
    fn from(row: &sale_line::Model) -> Self {
        Self {
            id: row.id,
            position: row.position,
            quantity: row.quantity,
            is_taxed: row.tax_rate_bp.is_some(),
            net_amount: row.net_amount,
            total_amount: row.total_amount,
        }
    }
}

// What each chosen line pays back and the tax inside it. It reads no row, and the tax of a line
// follows from every line of the sale.
fn plan_lines<'a>(
    sale: &sale::Model,
    sold: &'a [sale_line::Model],
    chosen: &[(usize, &RequestLine)],
) -> Vec<Planned<'a>> {
    let facts: Vec<LineFacts> = sold.iter().map(LineFacts::from).collect();
    let taxes = amounts::line_taxes(&facts, sale.is_tax_inclusive, sale.tax_amount);
    chosen
        .iter()
        .map(|(at, line)| {
            let row = &sold[*at];
            let share = amounts::share(
                &facts[*at],
                taxes[*at],
                row.refunded_quantity,
                line.quantity,
            );
            Planned {
                row,
                quantity: line.quantity,
                action: line.action,
                amount: share.amount,
                tax: share.tax,
            }
        })
        .collect()
}

// What the audit entry keeps of a refund: no cost, and the cash movement only when one was
// written.
fn audit_after(
    sale: &sale::Model,
    request: &RefundRequest,
    kind: TenderKind,
    (total_amount, tax_amount): (i64, i64),
    planned: &[Planned<'_>],
    cash_movement_id: Option<Uuid>,
) -> Value {
    let mut after = json!({
        "saleId": sale.id.to_string(),
        "outletId": sale.outlet_id.to_string(),
        "tenderId": request.tender_id.to_string(),
        "kind": kind.name(),
        "shiftId": request.shift_id.map(|id| id.to_string()),
        "reason": request.reason.name(),
        "note": request.note,
        "referenceNumber": request.reference_number,
        "totalAmount": total_amount,
        "taxAmount": tax_amount,
        "lines": planned
            .iter()
            .map(|line| json!({
                "saleLineId": line.row.id.to_string(),
                "quantity": line.quantity,
                "amount": line.amount,
                "stockAction": line.action.name(),
            }))
            .collect::<Vec<Value>>(),
    });
    if let Some(id) = cash_movement_id {
        after["cashMovementId"] = json!(id.to_string());
    }
    after
}

#[cfg(test)]
mod tests {
    use utoipa::PartialSchema;

    use super::*;

    #[test]
    fn the_limits_of_the_schema_are_the_ones_the_code_enforces() {
        let schema = serde_json::to_value(RefundCreate::schema()).unwrap();
        assert_eq!(schema["properties"]["note"]["maxLength"], NOTE_MAX);
        assert_eq!(
            schema["properties"]["referenceNumber"]["maxLength"],
            REFERENCE_MAX
        );
    }

    #[test]
    fn the_order_of_the_lines_of_the_body_does_not_change_the_hash() {
        let line = |number: u128| RequestLine {
            sale_line_id: Uuid::from_u128(number),
            quantity: 1,
            action: StockAction::Waste,
        };
        let request = |lines| {
            let mut request = RefundRequest {
                id: Uuid::from_u128(1),
                sale_id: Uuid::from_u128(2),
                proof: None,
                reason: RefundReason::WrongItem,
                note: None,
                lines,
                tender_id: Uuid::from_u128(3),
                reference_number: None,
                shift_id: None,
                hash: Vec::new(),
            };
            request.hash = request.hash_of();
            request.hash
        };
        assert_eq!(
            request(vec![line(10), line(11)]),
            request(vec![line(11), line(10)])
        );
        assert_ne!(request(vec![line(10)]), request(vec![line(11)]));
    }
}
