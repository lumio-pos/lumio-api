// The invitation of a staff profile to the back office (`docs/contract/auth.md`, "createInvitation").
// Every write of an invitation takes the lock of its profile first, as the writes of the profile do,
// so a create, a cancel, a deactivation and an accept of one profile run one after the other. The
// exception is the deactivation of a maker: it cancels the invitations the maker made without the
// lock of their profiles. It holds the maker's lock and then only invitation rows, and no other
// write waits for the maker's lock while it holds an invitation row, so the two cannot deadlock.

use std::time::Duration;

use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
    response::Response,
};
use sea_orm::{
    ColumnTrait, Condition, EntityTrait, Order, QueryFilter, QueryOrder, QuerySelect, Set,
    prelude::{Expr, TimeDateTimeWithTimeZone, Uuid},
    sea_query::LockType,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use utoipa::{IntoParams, ToSchema};

use super::{StaffMissing, guard, scope};
use crate::{
    api::{
        create::{self, CreateHash, Created},
        envelope::{EmptySuccessBody, Meta, array_result, object_result, success_body},
        error::{
            ApiError, CrossSiteRequest, DatabaseUnavailable, Internal, InvalidQueryRequest,
            NotSignedIn, PayloadTooLarge, PermissionRefused, RateLimited, RateLimitedOrBusy,
            database_error, identity_error, invalid_query, rate_limited, response_examples,
            response_type,
        },
        fields::{body_uuid, path_uuid},
        json::ApiJson,
        paging::Paging,
        principal::Principal,
        query::ApiQuery,
        read_only::ensure_writable,
        subscription::utc_text,
    },
    audit::{self, Actor, Changes},
    db::{
        Database, TenantTx,
        entity::{audit_event, invitation, staff},
    },
    identity::{Email, Identity, InvitationToken, Password},
    mail::{INVITATION_DAYS, Mailer, Message},
    permission::Permission,
};

const VALID_FOR: Duration = Duration::from_secs(INVITATION_DAYS as u64 * 24 * 60 * 60);
const HOUR: Duration = Duration::from_secs(60 * 60);
const INVITATIONS_PER_TENANT_PER_HOUR: u64 = 20;

/// Where an invitation is.
///
/// - `pending`: the link can still be used.
/// - `accepted`: the person set a password and the account exists.
/// - `cancelled`: a manager cancelled it, its profile changed role or was deactivated, or the profile that made it was deactivated.
/// - `expired`: 7 days passed without an accept. This value is worked out when read, not stored.
#[derive(Clone, Copy, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[schema(examples("pending"))]
pub(in crate::api) enum InvitationStatus {
    Pending,
    Accepted,
    Cancelled,
    Expired,
}

/// An invitation of a staff profile to the back office. The token is never returned: it exists only in the email link.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(in crate::api) struct Invitation {
    /// Invitation id.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ce1")
    )]
    id: String,
    /// The staff profile the account will be linked to.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8cd1")
    )]
    staff_id: String,
    /// The address the link was sent to, in lowercase.
    #[schema(min_length = 3, max_length = 254, examples("dewi@warungsiti.example"))]
    email: String,
    #[schema(inline)]
    status: InvitationStatus,
    /// When the link stops working: 7 days after the invitation was made.
    #[schema(format = DateTime, examples("2026-12-26T09:00:00.000Z"))]
    expires_at: String,
    /// When the invitation was made.
    #[schema(format = DateTime, examples("2026-12-19T09:00:00.000Z"))]
    created_at: String,
    /// The staff member who invited.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8c9f")
    )]
    created_by_staff_id: String,
}

fn invitation_example() -> Value {
    json!({
        "id": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ce1",
        "staffId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8cd1",
        "email": "dewi@warungsiti.example",
        "status": "pending",
        "expiresAt": "2026-12-26T09:00:00.000Z",
        "createdAt": "2026-12-19T09:00:00.000Z",
        "createdByStaffId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8c9f",
    })
}

success_body!(
    pub(in crate::api) InvitationBody,
    "Body of a successful response that returns one invitation.",
    Invitation,
    object_result(
        Invitation::name(),
        "The invitation.",
        invitation_example()
    )
);

success_body!(
    pub(in crate::api) InvitationListBody,
    "Body of a successful response that returns a page of invitations.",
    Vec<Invitation>,
    array_result(
        Invitation::name(),
        "The invitations of the page, newest first.",
        json!([invitation_example()])
    )
);

/// Request body of `createInvitation`.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(in crate::api) struct InvitationCreate {
    /// Id of the new invitation, made by the client. A UUID in its 36-character form.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ce1")
    )]
    id: String,
    /// The staff profile to invite.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8cd1")
    )]
    staff_id: String,
    /// Where the link is sent, and the email the person signs in with. The server trims it and makes it lowercase. A plain ASCII address: `local@domain`, with dots only between the atoms of the local part and at least two labels in the domain.
    #[schema(min_length = 3, max_length = 254, examples("dewi@warungsiti.example"))]
    email: String,
}

/// Request body of `acceptInvitation`.
#[derive(Deserialize, ToSchema)]
pub(in crate::api) struct InvitationAccept {
    /// The token of the invitation link: 64 lowercase hex characters.
    #[schema(
        pattern = "^[0-9a-f]{64}$",
        examples("3f9a1c5e7b2d40869e1a7c3b5d8f02a46c9e1b7d3a5f80c2e4b6d9a1c3e5f708")
    )]
    token: String,
    /// The password of the new account.
    #[schema(format = Password, min_length = 8, max_length = 128, examples("teh-manis-sore"))]
    password: String,
}

/// Query of `listInvitations`.
#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(rename_all = "camelCase")]
pub(in crate::api) struct InvitationListQuery {
    /// The page, counted from 1. Default 1.
    #[param(minimum = 1, example = 1)]
    page: Option<u64>,
    /// How many invitations a page holds, 1 to 200. Default 50.
    #[param(minimum = 1, maximum = 200, example = 50)]
    page_size: Option<u64>,
    /// `createdAt`, with `-` in front for descending order. Default `-createdAt`. Invitations with the same value come in the order of `id`.
    #[param(example = "-createdAt")]
    sort: Option<String>,
    /// Only the invitations in this state. Absent lists every state.
    #[param(inline, example = "pending")]
    status: Option<InvitationStatus>,
    /// Only the invitations of this staff profile.
    #[param(format = "uuid", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8cd1")]
    staff_id: Option<String>,
}

response_examples!(
    CreateInvitationInvalid,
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
    CreateInvitationRefused,
    "A request from another site or without a matching CSRF token (`E-110007`), a user who lacks `staff.manage` (`E-110011`), a tenant whose subscription is read-only (`E-100010`), a profile that works in an outlet the user does not work in (`E-180002`), or a profile whose role holds a permission the user lacks (`E-130005`).",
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
            "outOfScope",
            "The profile works in an outlet the user does not work in.",
            ApiError::OutletOutOfScope
        ),
        (
            "exceedsOwn",
            "The role of the profile holds a permission the user lacks.",
            ApiError::RoleExceedsOwnPermissions
        ),
    ]
);

response_examples!(
    CreateInvitationConflict,
    "The staff profile is inactive, has an account or has a pending invitation (`E-110016`), or the `id` belongs to an invitation with other values (`E-100009`).",
    [
        (
            "notInvitable",
            "The staff profile cannot be invited.",
            ApiError::StaffNotInvitable
        ),
        (
            "idConflict",
            "The `id` belongs to another invitation.",
            ApiError::IdConflict
        ),
    ]
);

response_type!(
    InvitationMissing,
    ApiError::InvitationNotFound,
    "The invitation does not exist, belongs to another tenant, or belongs to a profile that works in no outlet the user works in (`E-110015`)."
);

response_examples!(
    CancelInvitationRefused,
    "A request from another site or without a matching CSRF token (`E-110007`), a user who lacks `staff.manage` (`E-110011`), or a profile whose role holds a permission the user lacks (`E-130005`).",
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
            "exceedsOwn",
            "The role of the profile holds a permission the user lacks.",
            ApiError::RoleExceedsOwnPermissions
        ),
    ]
);

response_examples!(
    AcceptInvitationInvalid,
    "The body is not valid JSON or does not match the schema (`E-100005`), `token` is malformed, unknown, used, cancelled or expired, or its profile is inactive (`E-110013`), or `password` is not 8 to 128 characters (`E-110002`). The first field to fail is reported.",
    [
        ("invalidBody", "The body is refused.", ApiError::InvalidBody),
        (
            "invalidToken",
            "The invitation cannot be accepted.",
            ApiError::InvalidInvitation
        ),
        (
            "invalidPassword",
            "The password is not 8 to 128 characters.",
            ApiError::InvalidPassword
        ),
    ]
);

response_type!(
    AccountExistsRefused,
    ApiError::AccountExists,
    "The email of the invitation already has an account (`E-110014`). The invitation stays pending."
);

impl CreateHash for invitation::Model {
    fn create_hash(&self) -> Option<&[u8]> {
        Some(&self.create_hash)
    }

    fn taken() -> ApiError {
        ApiError::StaffNotInvitable
    }
}

// The values of a create request, checked.
struct NewInvitation {
    id: Uuid,
    staff_id: Uuid,
    email: Email,
}

impl InvitationCreate {
    fn check(self) -> Result<NewInvitation, Response> {
        Ok(NewInvitation {
            id: body_uuid(&self.id, "id")?,
            staff_id: body_uuid(&self.staff_id, "staffId")?,
            email: Email::parse(&self.email).ok_or(ApiError::InvalidEmail)?,
        })
    }
}

impl NewInvitation {
    // Written by the code, so it does not depend on the request's key order, its unknown fields or
    // the case of the email.
    fn values(&self) -> Value {
        json!({
            "staffId": self.staff_id.to_string(),
            "email": self.email.as_str(),
        })
    }
}

fn now() -> TimeDateTimeWithTimeZone {
    TimeDateTimeWithTimeZone::now_utc()
}

// The state of an invitation is worked out here and in `is_status`, with the same rule: accepted,
// then cancelled, then expired, else pending.
fn status_of(row: &invitation::Model, now: TimeDateTimeWithTimeZone) -> InvitationStatus {
    if row.accepted_at.is_some() {
        InvitationStatus::Accepted
    } else if row.cancelled_at.is_some() {
        InvitationStatus::Cancelled
    } else if row.expires_at <= now {
        InvitationStatus::Expired
    } else {
        InvitationStatus::Pending
    }
}

fn is_status(status: InvitationStatus, now: TimeDateTimeWithTimeZone) -> Condition {
    let open = || {
        Condition::all()
            .add(invitation::Column::AcceptedAt.is_null())
            .add(invitation::Column::CancelledAt.is_null())
    };
    match status {
        InvitationStatus::Accepted => {
            Condition::all().add(invitation::Column::AcceptedAt.is_not_null())
        }
        InvitationStatus::Cancelled => {
            Condition::all().add(invitation::Column::CancelledAt.is_not_null())
        }
        InvitationStatus::Expired => open().add(invitation::Column::ExpiresAt.lte(now)),
        InvitationStatus::Pending => open().add(invitation::Column::ExpiresAt.gt(now)),
    }
}

fn view(row: invitation::Model, now: TimeDateTimeWithTimeZone) -> Invitation {
    let status = status_of(&row, now);
    Invitation {
        id: row.id.to_string(),
        staff_id: row.staff_id.to_string(),
        email: row.email,
        status,
        expires_at: utc_text(row.expires_at),
        created_at: utc_text(row.created_at),
        created_by_staff_id: row.created_by.to_string(),
    }
}

fn single(row: invitation::Model, now: TimeDateTimeWithTimeZone) -> Json<InvitationBody> {
    Json(InvitationBody::new(view(row, now), Meta::default()))
}

/// Cancels the pending invitations that `which` picks out and records `invitation.cancel` for each.
/// A profile has one open invitation, but a profile can have made many.
async fn cancel(
    tx: &TenantTx,
    actor: Uuid,
    which: Condition,
    now: TimeDateTimeWithTimeZone,
) -> Result<Vec<invitation::Model>, ApiError> {
    let rows = invitation::Entity::update_many()
        .col_expr(invitation::Column::CancelledAt, Expr::value(now))
        .filter(which)
        .filter(is_status(InvitationStatus::Pending, now))
        .exec_with_returning(tx)
        .await
        .map_err(database_error)?;
    for row in &rows {
        let mut changes = Changes::default();
        changes.record("status", "pending", "cancelled");
        changes
            .write(
                tx,
                Actor::Staff(actor),
                "invitation.cancel",
                "invitation",
                row.id,
            )
            .await
            .map_err(database_error)?;
    }
    Ok(rows)
}

/// Cancels the pending invitation of a profile and records `invitation.cancel`. The caller holds
/// the lock of the profile and has changed its role or deactivated it, so the link must stop
/// working in the same transaction.
pub(super) async fn cancel_pending(
    tx: &TenantTx,
    actor: Uuid,
    staff_id: Uuid,
) -> Result<(), ApiError> {
    let which = Condition::all().add(invitation::Column::StaffId.eq(staff_id));
    cancel(tx, actor, which, now()).await?;
    Ok(())
}

/// Cancels the pending invitation of a deactivated profile and the pending invitations it made, so
/// no link outlives its person or its maker.
pub(super) async fn cancel_pending_of_or_by(
    tx: &TenantTx,
    actor: Uuid,
    staff_id: Uuid,
) -> Result<(), ApiError> {
    let which = Condition::any()
        .add(invitation::Column::StaffId.eq(staff_id))
        .add(invitation::Column::CreatedBy.eq(staff_id));
    cancel(tx, actor, which, now()).await?;
    Ok(())
}

#[utoipa::path(
    post,
    path = "/invitations",
    operation_id = "createInvitation",
    tag = crate::api::INVITATIONS_TAG,
    summary = "Invite a staff profile to the back office",
    description = "Emails a single-use link that lets the person of a staff profile set a password and sign in to the back office. It needs `staff.manage`. The role and the outlets of the person stay those of the profile. The profile must be one the user can see, else 404 `E-160001`, the user must work in every outlet of the profile, else 403 `E-180002`, and its role must not hold a permission the user lacks, else 403 `E-130005`, so a manager cannot invite an owner. A profile that is inactive, has an account or has a pending invitation answers 409 `E-110016`. An invitation that has expired is not pending, so a new one can be made, and the old one stays `expired`. The token is 32 random bytes shown as 64 lowercase hex characters, valid 7 days and single use. Only its hash is stored. The link is built from the configured web origin, never from the `Host` header, and holds the token after `#`. The email goes out after the answer, and a send that fails is logged without the link and does not change the answer: cancel the invitation and make a new one. An email that already has an account, here or in another tenant, is not refused here, so the answer does not tell which emails have accounts. It is refused when the link is accepted. A tenant in `read_only` gets 403 `E-100010`. A repeat of the same `id` with the same values answers 200 with the stored invitation and sends no second email, and the same `id` with other values answers 409 `E-100009`. A tenant can make at most 20 invitations an hour, counted by the `invitation.create` entries, so cancelling does not free the budget, and the next ones answer 429 `E-100007`, with the time until the oldest of the last 20 is an hour old as the time to retry. A repeat is not counted, because it sends nothing. The write is recorded as `invitation.create`, with the profile only.",
    request_body(
        content = InvitationCreate,
        description = "The profile to invite and where to send the link.",
        example = json!({
            "id": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ce1",
            "staffId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8cd1",
            "email": "dewi@warungsiti.example",
        }),
    ),
    security(("session" = [], "csrf" = [])),
    responses(
        (status = CREATED, description = "The invitation is made and its email is on its way.", body = InvitationBody),
        (status = OK, description = "The `id` and the values repeat an earlier create, so the stored invitation is returned and no email is sent.", body = InvitationBody),
        (status = BAD_REQUEST, response = inline(CreateInvitationInvalid)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(CreateInvitationRefused)),
        (status = NOT_FOUND, response = inline(StaffMissing)),
        (status = CONFLICT, response = inline(CreateInvitationConflict)),
        (status = PAYLOAD_TOO_LARGE, response = PayloadTooLarge),
        (status = TOO_MANY_REQUESTS, response = RateLimited),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(in crate::api) async fn create_invitation(
    principal: Principal,
    State(database): State<Database>,
    State(mailer): State<Mailer>,
    body: Result<ApiJson<InvitationCreate>, Response>,
) -> Result<(StatusCode, Json<InvitationBody>), Response> {
    principal.require(Permission::StaffManage)?;
    let ApiJson(body) = body?;
    let new = body.check()?;
    let session = &principal.session;

    let tx = TenantTx::begin(&database, session.tenant_id)
        .await
        .map_err(database_error)?;
    // `FOR SHARE` waits for the `FOR NO KEY UPDATE` of `deactivateStaff`, which the foreign key on
    // `created_by` (`FOR KEY SHARE`) does not, so no invitation outlives a deactivation.
    let maker = staff::Entity::find_by_id((tx.tenant_id(), session.staff_id))
        .lock(LockType::Share)
        .one(&tx)
        .await
        .map_err(database_error)?;
    if maker.is_none_or(|row| row.deactivated_at.is_some()) {
        return Err(ApiError::NotSignedIn.into());
    }
    ensure_writable(&tx).await?;
    let target = scope::load(&tx, session, new.staff_id).await?;
    guard::ensure_within_outlets(session, &target)?;
    guard::ensure_within_rights(session, &target.role)?;

    let hash = create::hash(&new.values());
    let now = now();
    // A repeat is answered before the checks below, which its own invitation would now fail.
    let (status, row, token) = if let Some(stored) =
        create::find::<invitation::Entity>(&tx, new.id, &hash).await?
    {
        (StatusCode::OK, stored, None)
    } else {
        if target.row.deactivated_at.is_some() || target.row.account_id.is_some() {
            return Err(ApiError::StaffNotInvitable.into());
        }
        // A trial tenant costs nothing to make, so one tenant must not spend the invitation mail of
        // the others. The audit rows count, because invitations go with a deleted profile.
        let twentieth = audit_event::Entity::find()
            .filter(audit_event::Column::Action.eq("invitation.create"))
            .filter(audit_event::Column::At.gt(now - HOUR))
            .order_by_desc(audit_event::Column::At)
            .offset(INVITATIONS_PER_TENANT_PER_HOUR - 1)
            .one(&tx)
            .await
            .map_err(database_error)?;
        // A slot opens when that entry is an hour old.
        if let Some(entry) = twentieth {
            return Err(rate_limited(
                Duration::try_from(entry.at + HOUR - now).unwrap_or(HOUR),
            ));
        }

        // An expired invitation that was never accepted or cancelled still holds the profile's slot
        // in `invitation_staff_live_key`. A pending one stays, and the insert below refuses it.
        invitation::Entity::update_many()
            .col_expr(invitation::Column::ReplacedAt, Expr::value(now))
            .filter(invitation::Column::StaffId.eq(new.staff_id))
            .filter(invitation::Column::ReplacedAt.is_null())
            .filter(is_status(InvitationStatus::Expired, now))
            .exec(&tx)
            .await
            .map_err(database_error)?;

        let token = InvitationToken::generate().map_err(|error| identity_error(error.into()))?;
        let row = invitation::ActiveModel {
            tenant_id: Set(tx.tenant_id()),
            id: Set(new.id),
            staff_id: Set(new.staff_id),
            email: Set(new.email.as_str().to_owned()),
            token_hash: Set(token.hash()),
            expires_at: Set(now + VALID_FOR),
            created_by: Set(session.staff_id),
            create_hash: Set(hash.clone()),
            ..Default::default()
        };
        match create::insert::<invitation::Entity>(&tx, new.id, row, &hash).await? {
            Created::New(row) => {
                // The email is personal data, and `auth.md` does not list it for the entry.
                audit::record(
                    &tx,
                    Actor::Staff(session.staff_id),
                    "invitation.create",
                    "invitation",
                    new.id,
                    None,
                    Some(json!({"staffId": new.staff_id.to_string()})),
                )
                .await
                .map_err(database_error)?;
                (StatusCode::CREATED, row, Some(token))
            }
            Created::Repeat(row) => (StatusCode::OK, row, None),
        }
    };
    let response = single(row, now);
    tx.commit().await.map_err(database_error)?;
    if let Some(token) = token {
        // After the commit, so the link never reaches a person whose invitation was rolled back.
        mailer.send(Message::Invitation {
            to: new.email,
            token,
        });
    }
    Ok((status, response))
}

// `createdAt` is the only field. The default is newest first.
fn sort_order(raw: Option<&str>) -> Result<Order, Response> {
    match raw {
        None | Some("-createdAt") => Ok(Order::Desc),
        Some("createdAt") => Ok(Order::Asc),
        Some(_) => Err(invalid_query(
            "sort",
            "`sort` is `createdAt`, with `-` in front for descending order.".to_owned(),
        )),
    }
}

#[utoipa::path(
    get,
    path = "/invitations",
    operation_id = "listInvitations",
    tag = crate::api::INVITATIONS_TAG,
    summary = "List the invitations of the tenant",
    description = "Returns one page of the invitations of the profiles the user can see, and `meta.total` counts only those. A user who works in all outlets sees every profile. A user who works in some outlets sees a profile only when it does not work in all outlets and shares an outlet with the user. It needs `staff.manage`. `status` keeps the invitations in one state, worked out as `status` of the invitation is, and `staffId` keeps those of one profile. Without them the list holds every state. The order is `sort`, then `id`.",
    params(InvitationListQuery),
    security(("session" = [])),
    responses(
        (status = OK, description = "A page of invitations.", body = InvitationListBody),
        (status = BAD_REQUEST, response = inline(InvalidQueryRequest)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(PermissionRefused)),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(in crate::api) async fn list_invitations(
    principal: Principal,
    State(database): State<Database>,
    query: Result<ApiQuery<InvitationListQuery>, Response>,
) -> Result<Json<InvitationListBody>, Response> {
    principal.require(Permission::StaffManage)?;
    let ApiQuery(query) = query?;
    let paging = Paging::new(query.page, query.page_size)?;
    let order = sort_order(query.sort.as_deref())?;
    let staff_id = query
        .staff_id
        .as_deref()
        .map(|id| path_uuid(id, "staffId"))
        .transpose()?;
    let session = &principal.session;
    let now = now();

    let mut select = invitation::Entity::find();
    if !session.has_all_outlets {
        select =
            select.filter(invitation::Column::StaffId.in_subquery(scope::visible_ids(session)));
    }
    if let Some(status) = query.status {
        select = select.filter(is_status(status, now));
    }
    if let Some(staff_id) = staff_id {
        select = select.filter(invitation::Column::StaffId.eq(staff_id));
    }
    let select = select
        .order_by(invitation::Column::CreatedAt, order)
        .order_by_asc(invitation::Column::Id);

    let tx = TenantTx::begin(&database, session.tenant_id)
        .await
        .map_err(database_error)?;
    let (rows, total) = paging.fetch(&tx, select).await?;
    tx.commit().await.map_err(database_error)?;
    let invitations = rows.into_iter().map(|row| view(row, now)).collect();
    Ok(Json(InvitationListBody::new(
        invitations,
        paging.meta(total),
    )))
}

#[utoipa::path(
    post,
    path = "/invitations/{invitationId}/cancel",
    operation_id = "cancelInvitation",
    tag = crate::api::INVITATIONS_TAG,
    summary = "Cancel a pending invitation",
    description = "Ends a pending invitation, so its link stops working at once. It needs `staff.manage`. An invitation that is accepted, cancelled or expired changes nothing and is returned as it is, so a repeat is safe, and only the first cancel is recorded, as `invitation.cancel`. An invitation that does not exist, belongs to another tenant or belongs to a profile the user cannot see answers 404 `E-110015`. A profile whose role holds a permission the user lacks answers 403 `E-130005`, so a manager cannot cancel the invitation of an owner. It works when the tenant is `read_only`, because it only removes access. To send the link again, cancel the invitation and make a new one.",
    params(("invitationId" = String, Path, format = "uuid", description = "The invitation.", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ce1")),
    security(("session" = [], "csrf" = [])),
    responses(
        (status = OK, description = "The invitation after the call, cancelled when it was pending.", body = InvitationBody),
        (status = BAD_REQUEST, response = inline(InvalidQueryRequest)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(CancelInvitationRefused)),
        (status = NOT_FOUND, response = inline(InvitationMissing)),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(in crate::api) async fn cancel_invitation(
    principal: Principal,
    State(database): State<Database>,
    Path(invitation_id): Path<String>,
) -> Result<Json<InvitationBody>, Response> {
    principal.require(Permission::StaffManage)?;
    let invitation_id = path_uuid(&invitation_id, "invitationId")?;
    let session = &principal.session;

    let tx = TenantTx::begin(&database, session.tenant_id)
        .await
        .map_err(database_error)?;
    let stored = invitation::Entity::find_by_id((tx.tenant_id(), invitation_id))
        .one(&tx)
        .await
        .map_err(database_error)?
        .ok_or(ApiError::InvitationNotFound)?;
    // The profile first (see the top of the file). A profile the user cannot see hides its
    // invitation too.
    let target = scope::load(&tx, session, stored.staff_id)
        .await
        .map_err(|error| match error {
            ApiError::StaffNotFound => ApiError::InvitationNotFound,
            other => other,
        })?;
    guard::ensure_within_rights(session, &target.role)?;
    let now = now();
    let which = Condition::all().add(invitation::Column::Id.eq(invitation_id));
    let row = match cancel(&tx, session.staff_id, which, now)
        .await?
        .into_iter()
        .next()
    {
        Some(row) => row,
        // Read again under the lock of the profile: the copy above may predate an accept.
        None => invitation::Entity::find_by_id((tx.tenant_id(), invitation_id))
            .one(&tx)
            .await
            .map_err(database_error)?
            .ok_or(ApiError::InvitationNotFound)?,
    };
    let response = single(row, now);
    tx.commit().await.map_err(database_error)?;
    Ok(response)
}

#[utoipa::path(
    post,
    path = "/invitations/accept",
    operation_id = "acceptInvitation",
    tag = crate::api::INVITATIONS_TAG,
    summary = "Accept an invitation and set a password",
    description = "Makes the account of the invitation with the email it was sent to and the password, and links it to the staff profile, so the person has the role and the outlets of the profile. It signs nobody in: the person calls `createSession`. The token is the credential, so the route needs no session. The password is hashed before the token is looked at, also for a token that will fail, so the time of the answer says nothing about the token. A token that is malformed, unknown, used, cancelled or expired, or whose profile is deactivated or already has an account, answers the same `E-110013`. An email that already has an account, in this tenant or another, answers 409 `E-110014` and the invitation stays pending. When too many passwords are being hashed, it answers 429 `E-110009` and the token stays valid. Of two accepts of one token at once, one succeeds. A tenant in `read_only` can accept. The write is recorded as `invitation.accept`, with the profile as the actor. A client address gets at most 20 requests an hour on this route, `requestPasswordReset`, `confirmPasswordReset` and `changePassword` together, and the next ones answer 429 `E-100007`.",
    request_body(
        content = InvitationAccept,
        description = "The token of the link and the password of the new account.",
        example = json!({
            "token": "3f9a1c5e7b2d40869e1a7c3b5d8f02a46c9e1b7d3a5f80c2e4b6d9a1c3e5f708",
            "password": "teh-manis-sore",
        }),
    ),
    responses(
        (status = OK, description = "The account is made and linked to the profile.", body = EmptySuccessBody, example = EmptySuccessBody::ok),
        (status = BAD_REQUEST, response = inline(AcceptInvitationInvalid)),
        (status = FORBIDDEN, response = CrossSiteRequest),
        (status = CONFLICT, response = inline(AccountExistsRefused)),
        (status = PAYLOAD_TOO_LARGE, response = PayloadTooLarge),
        (status = TOO_MANY_REQUESTS, response = RateLimitedOrBusy),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(in crate::api) async fn accept_invitation(
    State(identity): State<Identity>,
    ApiJson(body): ApiJson<InvitationAccept>,
) -> Result<Json<EmptySuccessBody>, ApiError> {
    // A token of another shape cannot be one of ours, so refusing it before the hashing tells
    // nothing about a token of ours.
    let token = InvitationToken::parse(&body.token).ok_or(ApiError::InvalidInvitation)?;
    let password = Password::parse(body.password).ok_or(ApiError::InvalidPassword)?;
    identity
        .accept_invitation(&token, password)
        .await
        .map_err(identity_error)?;
    Ok(Json(EmptySuccessBody::ok()))
}
