// The routes of the console of Lumio staff (`docs/contract/platform.md`). `origin.rs` answers 404 to
// each of them on every other host.

mod audit_actors;
mod audit_entries;
mod extension;
mod invoices;
mod principal;
mod roles;
mod session;
mod setup;
mod sign_in;
mod staff;
mod suspension;
mod tenants;

use axum::{
    extract::{DefaultBodyLimit, FromRef, FromRequestParts},
    http::request::Parts,
};
use utoipa::openapi::{ComponentsBuilder, OpenApi, OpenApiBuilder};
use utoipa_axum::{router::OpenApiRouter, routes};

use super::{
    AppState, PUBLIC_BODY_LIMIT,
    error::{ApiError, response_examples, response_type},
};
use crate::platform::{Console, permission::PlatformPermission};

pub(super) fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::with_openapi(schemas())
        .routes(routes!(session::get_platform_session))
        .routes(routes!(session::delete_platform_session))
        .routes(routes!(audit_entries::list_platform_audit_entries))
        .routes(routes!(audit_actors::list_platform_audit_actors))
        .routes(routes!(tenants::list_platform_tenants))
        .routes(routes!(tenants::get_platform_tenant))
        .routes(routes!(extension::extend_platform_tenant))
        .routes(routes!(suspension::suspend_platform_tenant))
        .routes(routes!(suspension::unsuspend_platform_tenant))
        .routes(routes!(
            roles::list_platform_roles,
            roles::create_platform_role
        ))
        .routes(routes!(
            roles::update_platform_role,
            roles::delete_platform_role
        ))
        .routes(routes!(
            staff::list_platform_staff,
            staff::create_platform_staff
        ))
        .routes(routes!(
            staff::update_platform_staff,
            staff::delete_platform_staff
        ))
        .routes(routes!(staff::create_platform_setup_link))
        .routes(routes!(invoices::list_platform_invoices))
        .routes(routes!(invoices::get_platform_invoice))
        .routes(routes!(invoices::mark_platform_invoice_paid))
        .merge(public_router())
}

// The routes that read a body before they know who sends it.
fn public_router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(sign_in::create_platform_session))
        .routes(routes!(setup::start_platform_setup))
        .routes(routes!(setup::complete_platform_setup))
        .layer(DefaultBodyLimit::max(PUBLIC_BODY_LIMIT))
}

// What `origin.rs` answers before any other check, so every operation here lists it.
response_type!(
    ConsoleMissing,
    ApiError::NotFound,
    "The request is not on the host of the console, or the console is off (`E-100002`)."
);

response_examples!(
    ReadRefused,
    "A request from another site (`E-110007`), or a staff member whose role lacks the permission the operation needs (`E-110011`).",
    [
        (
            "crossSite",
            "The request comes from another site.",
            ApiError::CrossSiteRequest
        ),
        (
            "permission",
            "The role lacks the permission.",
            ApiError::PermissionDenied
        ),
    ]
);

response_examples!(
    OwnerWriteRefused,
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

// The tag and the security scheme are in `base_document`, next to those of the other routes.
fn schemas() -> OpenApi {
    OpenApiBuilder::new()
        .components(Some(
            ComponentsBuilder::new()
                .schema_from::<audit_actors::PlatformAuditActor>()
                .schema_from::<audit_entries::PlatformAuditEntry>()
                .schema_from::<invoices::PlatformInvoice>()
                .schema_from::<invoices::PlatformInvoiceTenant>()
                .schema_from::<PlatformPermission>()
                .schema_from::<roles::PlatformRole>()
                .schema_from::<session::PlatformRoleRef>()
                .schema_from::<session::PlatformSession>()
                .schema_from::<setup::PlatformSetup>()
                .schema_from::<setup::PlatformSetupResult>()
                .schema_from::<staff::PlatformStaff>()
                .schema_from::<tenants::PlatformTenant>()
                .schema_from::<tenants::PlatformTenantDetail>()
                .schema_from::<tenants::PlatformTenantExtension>()
                .schema_from::<tenants::PlatformTenantOutlet>()
                .schema_from::<tenants::PlatformTenantOwner>()
                .schema_from::<tenants::PlatformTenantSuspension>()
                .build(),
        ))
        .build()
}

// `origin.rs` has refused the request already when there is no console.
impl<S> FromRequestParts<S> for Console
where
    S: Send + Sync,
    Option<Console>: FromRef<S>,
{
    type Rejection = ApiError;

    async fn from_request_parts(_: &mut Parts, state: &S) -> Result<Self, ApiError> {
        Option::from_ref(state).ok_or(ApiError::NotFound)
    }
}
