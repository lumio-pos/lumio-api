use sea_orm::prelude::Uuid;
use serde::Serialize;
use utoipa::{
    ToSchema,
    openapi::{
        ObjectBuilder, Ref, Schema, Type,
        schema::{AllOfBuilder, ArrayBuilder, SchemaFormat},
    },
};

use super::{
    envelope::{Meta, meta, no_errors, success_true},
    error::ErrorDetail,
    subscription::{self, SubscriptionStatus},
};
use crate::{identity, permission::Permission};

// Uuid has no Serialize here, so ids are strings with the uuid format and this pattern.
const UUID_PATTERN: &str = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$";

/// The signed-in back-office user.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct Session {
    /// The back-office account.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8c9d")
    )]
    account_id: String,
    /// The tenant of the account.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8c9e")
    )]
    tenant_id: String,
    /// The staff profile linked to the account. Every audit entry of the user names it.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8c9f")
    )]
    staff_id: String,
    /// The name of the staff profile now, not the name it had at sign-in.
    #[schema(min_length = 1, examples("Siti Rahayu"))]
    staff_name: String,
    /// The email of the account, lowercase.
    #[schema(examples("siti@warungsiti.example"))]
    email: String,
    /// The value to send in the `x-csrf-token` header of every POST, PUT, PATCH and DELETE request. It belongs to this session only. Null for a bearer token, which needs none.
    #[schema(
        required = true,
        min_length = 64,
        max_length = 64,
        pattern = "^[0-9a-f]{64}$",
        examples("3f2a9c4e8b1d7f605a2c9e4b8d1f7a3c6e0b5d9f2a4c8e1b7d3f6a0c5e9b2d48")
    )]
    csrf_token: Option<String>,
    /// When the session ends if no request comes. It moves to 30 minutes after the latest request, is written at most once a minute and never passes `expiresAt`. For a bearer token it equals `expiresAt`.
    #[schema(format = DateTime, examples("2026-12-19T09:30:00.000Z"))]
    idle_expires_at: String,
    /// When the session ends whatever happens: 12 hours after sign-in. For a bearer token it is the end of the access token.
    #[schema(format = DateTime, examples("2026-12-19T21:00:00.000Z"))]
    expires_at: String,
    #[schema(schema_with = role)]
    role: SessionRole,
    #[schema(schema_with = permissions)]
    permissions: Vec<String>,
    #[schema(schema_with = outlet_ids)]
    outlet_ids: Vec<String>,
    /// True when the profile works in every outlet, the ones opened later included.
    #[schema(examples(false))]
    has_all_outlets: bool,
    #[schema(schema_with = subscription_status)]
    subscription_status: SubscriptionStatus,
}

#[derive(Serialize)]
pub(super) struct SessionRole {
    id: String,
    name: String,
}

/// Body of a successful response that returns the signed-in user.
#[derive(Serialize, ToSchema)]
pub(super) struct SessionBody {
    #[schema(schema_with = success_true)]
    success: bool,
    /// Explanation in English for developers. Not meant to be shown to end users.
    #[schema(min_length = 1, examples("OK."))]
    message: &'static str,
    #[schema(schema_with = meta)]
    meta: Meta,
    #[schema(schema_with = no_errors)]
    errors: [ErrorDetail; 0],
    #[schema(schema_with = result)]
    result: Session,
}

impl SessionBody {
    pub(super) fn new(session: identity::Session, subscription_status: SubscriptionStatus) -> Self {
        let person = *session.person;
        let has_all_outlets = person.has_all_outlets();
        Self {
            success: true,
            message: "OK.",
            meta: Meta::default(),
            errors: [],
            result: Session {
                account_id: session.account_id.to_string(),
                tenant_id: person.tenant_id.to_string(),
                staff_id: person.staff_id.to_string(),
                staff_name: person.staff_name,
                email: session.email,
                csrf_token: session.csrf_token.map(|token| token.as_str().to_owned()),
                idle_expires_at: session.idle_expires_at,
                expires_at: session.expires_at,
                role: SessionRole {
                    id: session.role.id.to_string(),
                    name: session.role.name,
                },
                permissions: person.permissions,
                outlet_ids: person.outlet_ids.iter().map(Uuid::to_string).collect(),
                has_all_outlets,
                subscription_status,
            },
        }
    }
}

fn result() -> Schema {
    AllOfBuilder::new()
        .item(Ref::from_schema_name(Session::name()))
        .schema_type(Type::Object)
        .description(Some("The signed-in user."))
        .examples([serde_json::json!({
            "accountId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8c9d",
            "tenantId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8c9e",
            "staffId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8c9f",
            "staffName": "Siti Rahayu",
            "email": "siti@warungsiti.example",
            "csrfToken": "3f2a9c4e8b1d7f605a2c9e4b8d1f7a3c6e0b5d9f2a4c8e1b7d3f6a0c5e9b2d48",
            "idleExpiresAt": "2026-12-19T09:30:00.000Z",
            "expiresAt": "2026-12-19T21:00:00.000Z",
            "role": {"id": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca1", "name": "Owner"},
            "permissions": ["sales.sell", "shifts.open"],
            "outletIds": ["0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca0"],
            "hasAllOutlets": false,
            "subscriptionStatus": subscription::example(),
        })])
        .into()
}

fn role() -> Schema {
    let text = |description: &'static str, example: &'static str| {
        ObjectBuilder::new()
            .schema_type(Type::String)
            .description(Some(description))
            .examples([example])
    };
    ObjectBuilder::new()
        .property(
            "id",
            text("The role.", "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca1")
                .format(Some(SchemaFormat::Custom("uuid".to_owned())))
                .pattern(Some(UUID_PATTERN)),
        )
        .required("id")
        .property("name", text("The name of the role.", "Owner"))
        .required("name")
        .description(Some("The role of the staff profile."))
        .examples([serde_json::json!({
            "id": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca1",
            "name": "Owner",
        })])
        .into()
}

fn subscription_status() -> Schema {
    AllOfBuilder::new()
        .item(Ref::from_schema_name(SubscriptionStatus::name()))
        .schema_type(Type::Object)
        .description(Some(
            "The subscription state of the tenant, so a client needs no second call. It is the result of `getSubscriptionStatus` at the time of the request.",
        ))
        .examples([subscription::example()])
        .into()
}

fn outlet_ids() -> Schema {
    ArrayBuilder::new()
        .items(
            ObjectBuilder::new()
                .schema_type(Type::String)
                .format(Some(SchemaFormat::Custom("uuid".to_owned())))
                .pattern(Some(UUID_PATTERN))
                .description(Some("An outlet of the tenant."))
                .examples(["0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca0"]),
        )
        .description(Some(
            "The outlets the user may act in. A profile that works in all outlets lists every outlet of the tenant. Archived outlets are included, and `isActive` of `listOutlets` tells them apart. A change to an archived outlet, its settings or its stock answers `E-180004`, but its sales can still be refunded and its shifts force-closed.",
        ))
        .examples([serde_json::json!(["0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca0"])])
        .into()
}

fn permissions() -> Schema {
    ArrayBuilder::new()
        .items(Ref::from_schema_name(<Permission as ToSchema>::name()))
        .description(Some(
            "Every permission of the role. The Owner role lists all of them.",
        ))
        .examples([serde_json::json!(["sales.sell", "shifts.open"])])
        .into()
}
