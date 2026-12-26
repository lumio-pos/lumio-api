mod app_session;
mod audit_events;
mod auth;
mod bearer;
mod bill_settings;
mod billing;
mod browser_errors;
mod business_dates;
mod business_day;
mod categories;
mod client_key;
mod cookie;
mod create;
mod cursor;
mod decimal;
mod devices;
mod discounts;
mod envelope;
mod error;
mod expenses;
mod fields;
mod health;
mod item_photos;
mod items;
mod json;
mod legal_entities;
mod modifier_groups;
mod origin;
mod outlets;
mod owner_dashboard;
mod paging;
mod password;
mod places;
mod platform;
mod principal;
mod printers;
mod push_tokens;
mod quantity;
mod query;
mod rate_limit;
mod read_only;
mod receipt_settings;
mod recipe_versions;
mod refunds;
mod reports;
mod roles;
mod sales;
mod session;
mod shifts;
mod staff;
mod stock;
mod subscription;
mod sync;
mod tenant;
mod tenders;
mod till_close;

use std::{any::Any, time::Duration};

use axum::{
    Router,
    body::{Body, Bytes},
    extract::{DefaultBodyLimit, FromRef, MatchedPath, Request, State},
    http::{HeaderName, HeaderValue, StatusCode, header},
    middleware,
    response::{self, IntoResponse},
};
use tokio_stream::StreamExt;
use tower::ServiceBuilder;
use tower_http::{
    catch_panic::CatchPanicLayer,
    classify::ServerErrorsFailureClass,
    request_id::{MakeRequestUuid, PropagateRequestIdLayer, SetRequestIdLayer},
    set_header::SetResponseHeaderLayer,
    trace::{DefaultOnFailure, DefaultOnResponse, OnFailure, TraceLayer},
};
use tracing::{Level, Span};
use utoipa::openapi::{
    ComponentsBuilder, InfoBuilder, ObjectBuilder, OpenApi, OpenApiBuilder, Ref, RefOr, Required,
    Response, Type,
    header::HeaderBuilder,
    path::{ParameterBuilder, ParameterIn},
    security::{ApiKey, ApiKeyValue, Http, HttpAuthScheme, SecurityScheme},
    tag::TagBuilder,
};
use utoipa_axum::{
    router::{OpenApiRouter, UtoipaMethodRouterExt},
    routes,
};

use crate::{
    WebOrigin,
    billing::BillingConfig,
    client_version::MinVersions,
    db::Database,
    identity::{Identity, PinIterations},
    mail::{MailTransport, Mailer},
    permission,
    photos::{PhotoStorage, PhotoUrls},
    platform::Console,
    push::{PushAlertPayload, PushAlertType},
    turnstile::Turnstile,
};
use error::{ApiError, RateLimited};
pub(crate) use item_photos::{PhotoOutcome, finish_photo};
pub use json::ApiJson;
use rate_limit::RateLimiter;
pub(crate) use subscription::{deletion_due, utc_text};

const AUDIT_TAG: &str = "audit";
const AUTH_TAG: &str = "auth";
const BILL_SETTINGS_TAG: &str = "bill-settings";
const BILLING_TAG: &str = "billing";
const CATALOGUE_TAG: &str = "catalogue";
const CLIENT_REPORTS_TAG: &str = "client-reports";
const DEVICES_TAG: &str = "devices";
const DISCOUNTS_TAG: &str = "discounts";
const EXPENSES_TAG: &str = "expenses";
const HEALTH_TAG: &str = "health";
const INVITATIONS_TAG: &str = "invitations";
const META_TAG: &str = "meta";
const OUTLETS_TAG: &str = "outlets";
const OWNER_DASHBOARD_TAG: &str = "owner-dashboard";
const PLATFORM_TAG: &str = "platform";
const PRINTERS_TAG: &str = "printers";
const PUSH_TOKENS_TAG: &str = "push-tokens";
const RECEIPT_SETTINGS_TAG: &str = "receipt-settings";
const REFUNDS_TAG: &str = "refunds";
const REPORTS_TAG: &str = "reports";
const ROLES_TAG: &str = "roles";
const SALES_TAG: &str = "sales";
const SHIFTS_TAG: &str = "shifts";
const STAFF_TAG: &str = "staff";
const STOCK_TAG: &str = "stock";
const SYNC_TAG: &str = "sync";
const TENANT_TAG: &str = "tenant";
const TENDERS_TAG: &str = "tenders";
const TILL_CLOSE_TAG: &str = "till-close";

const X_REQUEST_ID: HeaderName = HeaderName::from_static("x-request-id");
const MAX_REQUEST_ID_LEN: usize = 64;
const REQUEST_ID_COMPONENT: &str = "RequestId";
const CACHE_CONTROL_COMPONENT: &str = "CacheControl";
/// Most bytes of a request body. The largest valid JSON body but that of `pushOperations` is an
/// import of 500 items of about 212 KiB in plain ASCII. Push, photos and browser errors set their
/// own limit.
const BODY_LIMIT: usize = 256 * 1024;
/// The same for a route that answers without a credential: a client with no account can hold as
/// many of those bodies open as it can open connections.
const PUBLIC_BODY_LIMIT: usize = 16 * 1024;

#[derive(Clone)]
struct OpenApiDocument(Bytes);

#[derive(Clone)]
struct AppState {
    openapi: OpenApiDocument,
    database: Database,
    identity: Identity,
    mailer: Mailer,
    turnstile: Option<Turnstile>,
    limiter: RateLimiter,
    min_versions: MinVersions,
    push_budget: sync::budget::PushBudget,
    export_budget: reports::ExportBudget,
    upload_room: item_photos::UploadRoom,
    photos: Option<PhotoStorage>,
    hub: owner_dashboard::Hub,
    billing: BillingConfig,
    console: Option<Console>,
}

impl FromRef<AppState> for OpenApiDocument {
    fn from_ref(state: &AppState) -> Self {
        state.openapi.clone()
    }
}

impl FromRef<AppState> for Database {
    fn from_ref(state: &AppState) -> Self {
        state.database.clone()
    }
}

impl FromRef<AppState> for Identity {
    fn from_ref(state: &AppState) -> Self {
        state.identity.clone()
    }
}

impl FromRef<AppState> for Mailer {
    fn from_ref(state: &AppState) -> Self {
        state.mailer.clone()
    }
}

impl FromRef<AppState> for Option<Turnstile> {
    fn from_ref(state: &AppState) -> Self {
        state.turnstile.clone()
    }
}

impl FromRef<AppState> for RateLimiter {
    fn from_ref(state: &AppState) -> Self {
        state.limiter.clone()
    }
}

impl FromRef<AppState> for MinVersions {
    fn from_ref(state: &AppState) -> Self {
        state.min_versions.clone()
    }
}

impl FromRef<AppState> for sync::budget::PushBudget {
    fn from_ref(state: &AppState) -> Self {
        state.push_budget.clone()
    }
}

impl FromRef<AppState> for reports::ExportBudget {
    fn from_ref(state: &AppState) -> Self {
        state.export_budget.clone()
    }
}

impl FromRef<AppState> for item_photos::UploadRoom {
    fn from_ref(state: &AppState) -> Self {
        state.upload_room.clone()
    }
}

impl FromRef<AppState> for owner_dashboard::Hub {
    fn from_ref(state: &AppState) -> Self {
        state.hub.clone()
    }
}

impl FromRef<AppState> for BillingConfig {
    fn from_ref(state: &AppState) -> Self {
        state.billing.clone()
    }
}

impl FromRef<AppState> for Option<PhotoStorage> {
    fn from_ref(state: &AppState) -> Self {
        state.photos.clone()
    }
}

impl FromRef<AppState> for Option<PhotoUrls> {
    fn from_ref(state: &AppState) -> Self {
        state.photos.as_ref().map(PhotoStorage::urls)
    }
}

impl FromRef<AppState> for Option<Console> {
    fn from_ref(state: &AppState) -> Self {
        state.console.clone()
    }
}

/// What the API is made of.
pub struct AppParts {
    pub database: Database,
    pub web_origin: WebOrigin,
    pub mail: MailTransport,
    /// None: `startRegistration` checks no Turnstile token.
    pub turnstile: Option<Turnstile>,
    pub pin_iterations: PinIterations,
    pub min_versions: MinVersions,
    pub photos: Option<PhotoStorage>,
    pub billing: BillingConfig,
    /// None switches the console of Lumio staff off: every path under `/platform` answers 404.
    pub console: Option<Console>,
}

pub fn app(parts: AppParts) -> Router {
    let (router, openapi) = api_router().split_for_parts();
    let limiter = RateLimiter::new();
    let origins = origin::Origins {
        web: parts.web_origin.clone(),
        console: parts.console.as_ref().map(|console| console.origin.clone()),
    };
    with_middleware(
        router
            .method_not_allowed_fallback(|| async { ApiError::MethodNotAllowed })
            .fallback(|| async { ApiError::NotFound })
            .with_state(AppState {
                openapi: OpenApiDocument(Bytes::from(to_json(&openapi))),
                identity: Identity::new(parts.database.clone(), parts.pin_iterations),
                database: parts.database,
                mailer: Mailer::new(parts.mail, parts.web_origin),
                turnstile: parts.turnstile,
                limiter: limiter.clone(),
                min_versions: parts.min_versions,
                push_budget: sync::budget::PushBudget::new(),
                export_budget: reports::ExportBudget::new(),
                upload_room: item_photos::UploadRoom::new(),
                photos: parts.photos,
                hub: owner_dashboard::Hub::new(),
                billing: parts.billing,
                console: parts.console,
            })
            // Added before the origin check, so it runs after it: a cross-site request from a
            // browser is refused without spending the budget of the address it comes from. The origin
            // check passes every GET, so the budget of the OpenAPI document has a table of its own.
            .layer(middleware::from_fn_with_state(
                limiter,
                rate_limit::limit_clients,
            ))
            .layer(middleware::from_fn_with_state(
                origins,
                origin::refuse_cross_site,
            )),
    )
}

fn with_middleware(router: Router) -> Router {
    router.layer(
        ServiceBuilder::new()
            // Outermost, so every response carries it: the 404, 405 and 503 and the panic 500 too.
            // Responses hold one tenant's sales and money data, so no cache may keep them.
            .layer(SetResponseHeaderLayer::overriding(
                header::CACHE_CONTROL,
                HeaderValue::from_static("no-store"),
            ))
            .layer(middleware::map_request(drop_unusable_request_id))
            .layer(SetRequestIdLayer::x_request_id(MakeRequestUuid))
            .layer(
                TraceLayer::new_for_http()
                    .make_span_with(request_span)
                    .on_response(DefaultOnResponse::new().level(Level::INFO))
                    .on_failure(log_failure),
            )
            .layer(PropagateRequestIdLayer::x_request_id())
            .layer(middleware::map_request(copy_body_pieces))
            // Innermost, so the 500 still gets the request id and the request log.
            .layer(CatchPanicLayer::custom(internal_error)),
    )
}

// Hyper reads into a buffer of 8 KiB, and a piece of a body keeps that buffer until the whole body
// is read, so a body that comes a byte at a time took about 4 KiB of memory for each byte. With a
// copy of each piece the buffer is free for the next read.
async fn copy_body_pieces(request: Request) -> Request {
    request.map(|body| {
        Body::from_stream(
            body.into_data_stream()
                .map(|piece| piece.map(|bytes| Bytes::copy_from_slice(&bytes))),
        )
    })
}

// Without this a panic drops the connection with no response, no body and no request id.
fn internal_error(panic: Box<dyn Any + Send + 'static>) -> response::Response {
    let message = panic
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| panic.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("panic payload is not a string");
    tracing::error!(panic = message, "request handler panicked");
    ApiError::Internal.into_response()
}

pub fn openapi_json() -> String {
    to_json(&api_router().into_openapi())
}

fn api_router() -> OpenApiRouter<AppState> {
    let mut router = OpenApiRouter::with_openapi(base_document())
        .merge(public_router())
        .merge(platform::router())
        .routes(routes!(auth::get_session))
        .routes(routes!(auth::delete_session))
        .routes(routes!(password::change_password))
        .routes(routes!(subscription::get_subscription_status))
        .routes(routes!(
            billing::get_subscription,
            billing::update_subscription_interval
        ))
        .routes(routes!(billing::get_billing_plan))
        .routes(routes!(billing::list_invoices))
        .routes(routes!(billing::get_invoice))
        .routes(routes!(tenant::get_tenant, tenant::update_tenant))
        .routes(routes!(outlets::list_outlets, outlets::create_outlet))
        .routes(routes!(outlets::get_outlet, outlets::update_outlet))
        .routes(routes!(outlets::archive_outlet))
        .routes(routes!(
            legal_entities::list_legal_entities,
            legal_entities::create_legal_entity
        ))
        .routes(routes!(legal_entities::update_legal_entity))
        .routes(routes!(
            bill_settings::get_bill_settings,
            bill_settings::update_bill_settings
        ))
        .routes(routes!(
            bill_settings::get_outlet_bill_settings,
            bill_settings::update_outlet_bill_settings
        ))
        .routes(routes!(tenders::list_tenders, tenders::create_tender))
        .routes(routes!(tenders::update_tender))
        .routes(routes!(
            tenders::list_outlet_tenders,
            tenders::replace_outlet_tenders
        ))
        .routes(routes!(
            discounts::list_discounts,
            discounts::create_discount
        ))
        .routes(routes!(discounts::get_discount, discounts::update_discount))
        .routes(routes!(
            categories::list_categories,
            categories::create_category
        ))
        .routes(routes!(
            categories::get_category,
            categories::update_category
        ))
        .routes(routes!(items::list_items, items::create_item))
        .routes(routes!(items::get_item, items::update_item))
        .routes(routes!(items::import::import_items))
        // The limit sits on the path, and a DELETE has no body to limit.
        .routes(
            routes!(
                item_photos::upload_item_photo,
                item_photos::delete_item_photo
            )
            .layer(DefaultBodyLimit::max(item_photos::ROUTE_BODY_LIMIT)),
        )
        .routes(routes!(
            modifier_groups::list_modifier_groups,
            modifier_groups::create_modifier_group
        ))
        .routes(routes!(
            modifier_groups::get_modifier_group,
            modifier_groups::update_modifier_group
        ))
        .routes(routes!(
            recipe_versions::list_recipe_versions,
            recipe_versions::create_recipe_version
        ))
        .routes(routes!(
            receipt_settings::get_outlet_receipt_settings,
            receipt_settings::update_outlet_receipt_settings
        ))
        .routes(routes!(roles::list_permissions))
        .routes(routes!(roles::list_roles, roles::create_role))
        .routes(routes!(
            roles::get_role,
            roles::update_role,
            roles::delete_role
        ))
        .routes(routes!(staff::list_staff, staff::create_staff))
        .routes(routes!(
            staff::get_staff,
            staff::update_staff,
            staff::delete_staff
        ))
        .routes(routes!(staff::pin::set_staff_pin))
        .routes(routes!(staff::deactivate_staff))
        .routes(routes!(staff::reactivate_staff))
        .routes(routes!(
            staff::invitations::list_invitations,
            staff::invitations::create_invitation
        ))
        .routes(routes!(staff::invitations::cancel_invitation))
        .routes(routes!(devices::enrolment_code::create_enrolment_code))
        .routes(routes!(devices::manage::list_devices))
        .routes(routes!(
            devices::manage::get_device,
            devices::manage::update_device
        ))
        .routes(routes!(devices::manage::revoke_device))
        .routes(routes!(
            printers::list_device_printers,
            printers::create_device_printer
        ))
        .routes(routes!(
            printers::update_device_printer,
            printers::delete_device_printer
        ))
        .routes(routes!(sync::pull::pull_changes))
        .routes(
            routes!(sync::push::push_operations)
                .layer(DefaultBodyLimit::max(sync::budget::BODY_LIMIT)),
        )
        .routes(routes!(sales::list::list_sales))
        .routes(routes!(sales::detail::get_sale))
        .routes(routes!(refunds::create::create_refund))
        .routes(routes!(refunds::read::list_refunds))
        .routes(routes!(refunds::read::get_refund))
        .routes(routes!(shifts::list_shifts))
        .routes(routes!(shifts::get_shift))
        .routes(routes!(shifts::list_shift_cash_movements))
        .routes(routes!(shifts::force_close_shift))
        .routes(routes!(shifts::report::get_shift_report))
        .routes(routes!(reports::get_sales_summary_report))
        .routes(routes!(reports::list_item_sales_report))
        .routes(routes!(reports::list_item_sales_totals))
        .routes(routes!(reports::export_report))
        .routes(routes!(reports::cash::get_cash_summary_report))
        .routes(routes!(reports::cash::list_cash_movement_report))
        .routes(routes!(reports::profit::get_profit_report))
        .routes(routes!(expenses::list_expenses, expenses::create_expense))
        .routes(routes!(expenses::delete_expense))
        .routes(routes!(owner_dashboard::get_owner_dashboard))
        .routes(routes!(owner_dashboard::stream::stream_owner_dashboard))
        .routes(routes!(
            push_tokens::register_push_token,
            push_tokens::delete_push_token
        ))
        .routes(routes!(till_close::get_day_close_report))
        .routes(routes!(till_close::list_day_close_reports))
        .routes(routes!(
            till_close::payments::list_day_close_tender_payments
        ))
        .routes(routes!(stock::levels::list_stock_levels))
        .routes(routes!(stock::levels::get_stock_level))
        .routes(routes!(stock::levels::set_low_stock_threshold))
        .routes(routes!(stock::levels::list_stock_alerts))
        .routes(routes!(stock::movements::list_stock_movements))
        .routes(routes!(stock::writes::create_stock_receipt))
        .routes(routes!(stock::writes::create_stock_adjustment))
        .routes(routes!(stock::writes::create_waste_entry))
        .routes(routes!(stock::counts::create_stock_count))
        .routes(routes!(stock::counts::list_stock_counts))
        .routes(routes!(stock::counts::get_stock_count))
        .routes(routes!(audit_events::list_audit_events))
        // Answers before a session exists, so it has no session extractor, and its body is small.
        .routes(
            routes!(browser_errors::create_browser_error)
                .layer(DefaultBodyLimit::max(browser_errors::BODY_LIMIT)),
        )
        .routes(routes!(health::liveness))
        .routes(routes!(health::readiness))
        .routes(routes!(openapi_document))
        // A route with a limit of its own runs that layer after this one, so its own holds.
        .layer(DefaultBodyLimit::max(BODY_LIMIT));
    document_common_headers(router.get_openapi_mut());
    router
}

// The routes that read a body before they know who sends it, but `createBrowserError`.
fn public_router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(auth::start_registration))
        .routes(routes!(auth::confirm_registration))
        .routes(routes!(auth::create_session))
        .routes(routes!(app_session::create_app_session))
        .routes(routes!(app_session::refresh_app_session))
        .routes(routes!(password::request_password_reset))
        .routes(routes!(password::confirm_password_reset))
        .routes(routes!(staff::invitations::accept_invitation))
        .routes(routes!(devices::enrol::enrol_device))
        .routes(routes!(devices::refresh::refresh_device_token))
        .layer(DefaultBodyLimit::max(PUBLIC_BODY_LIMIT))
}

fn base_document() -> OpenApi {
    OpenApiBuilder::new()
        .info(
            InfoBuilder::new()
                .title("Lumio API")
                .version(env!("CARGO_PKG_VERSION"))
                .description(Some(
                    "HTTP API of Lumio, a multi-tenant cloud point of sale. A PUT replaces the whole record and the last one wins, so a form that stayed open undoes what someone else changed since. A client reads the record again right before it saves and asks the user when it differs from what the form was opened with. A cashier device that sends a change from the time it was offline reads the record again too, decides for each field which change is the last one, and tells the staff member where there were two. `updatedAt` does not show every change. A later release can add a field to a response or a value to an enum of a response, such as a permission, a flag or an error code. A client ignores a field it does not know, reads an unknown value as unknown, and never refuses the response for it. Every response carries `Cache-Control: no-store`, because responses hold one tenant's sales and money data, except the hyper rejections described below. Every response body except the OpenAPI document of `getOpenApiDocument`, the CSV file that `exportReport` sends and the event stream of `streamOwnerDashboard` has the same five fields: `success`, `message`, `meta`, `errors` and `result`. A success has `success` true, an empty `errors` and its data in `result`. An error is an `ErrorBody`, and clients branch on the `code` of each entry in its `errors`. A request to a path no route matches gets the `NotFound` response (404), a known path called with a method it does not accept gets the `MethodNotAllowed` response (405), and a request that hits an unexpected error gets the `Internal` response (500). A request with any method but GET, HEAD, OPTIONS or TRACE whose `Origin` is not the web back office, or whose `Sec-Fetch-Site` is not `same-origin` or `none`, gets the `CrossSiteRequest` response (403) before any other outcome, 404 and 405 included. A request with neither header, as the apps send, is not checked. The paths under `/platform` are for the console of Lumio staff. On any host but the one of the console, and while the console is off, they get the `NotFound` response before every other check. Their `Origin` has to be the console in place of the web back office, and is checked on every method, as is `Sec-Fetch-Site`. Every response carries an `x-request-id` header, as the `x-request-id` parameter of each operation describes, except one case: hyper rejects malformed HTTP before routing with 400 (bad request line or headers), 414 (request target longer than 65534 bytes) or 431 (headers too large or too many), an empty body, no `x-request-id` and no `Cache-Control`. A proxy in front of the API can also answer by itself, for example with a status from 520 to 526, with a body that is not an `ErrorBody` and no `x-request-id`, so clients go by the status. After a 524 the write may already be stored, so a client repeats a write with the same `id`. Every GET route also answers HEAD with the same status and headers and no body.",
                )),
        )
        .tags(Some([
            TagBuilder::new()
                .name(AUDIT_TAG)
                .description(Some("The audit log of a tenant: who changed what and when. It is written by every write of the API and never edited."))
                .build(),
            TagBuilder::new()
                .name(AUTH_TAG)
                .description(Some("Sign-up of a business owner with an emailed code, sign-in to the back office with a session cookie and to the owner app with access and refresh tokens, and password reset and change."))
                .build(),
            TagBuilder::new()
                .name(BILL_SETTINGS_TAG)
                .description(Some("How a bill is built: the PBJT rate of the tenant, the rate an outlet sets for itself, and the switch that says whether item prices include PBJT. The tills bill with these values after their next pull."))
                .build(),
            TagBuilder::new()
                .name(BILLING_TAG)
                .description(Some("The subscription of a tenant: the state every signed-in client can read, which says whether the tenant may sell. The web back office also reads the subscription, the price of the plan and the invoices with the bank details to pay them, and picks monthly or yearly billing. The API issues each invoice 14 days before a period ends."))
                .build(),
            TagBuilder::new()
                .name(CATALOGUE_TAG)
                .description(Some("The categories and items a tenant sells: a name, a price, a unit, a barcode, whether PBJT applies and the outlets where an item is not sold. Also the modifier groups with their options that a cashier picks from, and the versioned recipes that say which ingredients an item uses. A manager edits them in the back office or on a cashier device that is online, and the tills get them in their pull."))
                .build(),
            TagBuilder::new()
                .name(CLIENT_REPORTS_TAG)
                .description(Some("What the web back office reports about itself: the errors its pages hit in the browser. A report becomes one line of the server log and is never stored."))
                .build(),
            TagBuilder::new()
                .name(DEVICES_TAG)
                .description(Some("The cashier devices of a tenant: a manager makes an enrolment code for an outlet, the till exchanges it for its credential with a key of its own, and keeps the credential fresh with a signed proof."))
                .build(),
            TagBuilder::new()
                .name(DISCOUNTS_TAG)
                .description(Some("The preset discounts a manager makes: a percent or an amount of rupiah, for a line or a whole order, which a cashier picks when selling, and offers such as buy 2 get 1 free, which the till gives by itself. The tills get the ones that are on in their pull."))
                .build(),
            TagBuilder::new()
                .name(EXPENSES_TAG)
                .description(Some("The costs of the shop that were not paid from the drawer, such as rent and wages sent by transfer, which the back office enters with a date, a kind and an amount. A cost is deleted and entered again, never edited. No accounts, debts or balances."))
                .build(),
            TagBuilder::new()
                .name(INVITATIONS_TAG)
                .description(Some("The invitation of a staff profile to the back office: a manager emails a single-use link, the invited person sets a password, and the account is linked to the profile. A manager can list and cancel invitations."))
                .build(),
            TagBuilder::new()
                .name(OUTLETS_TAG)
                .description(Some("The outlets of a tenant, with their time zone and business-day cut-off, and the legal entities that outlets belong to."))
                .build(),
            TagBuilder::new()
                .name(OWNER_DASHBOARD_TAG)
                .description(Some("The live sales of the owner app: the sales and refunds of today at each outlet and at all of them, as one read and as a stream of server-sent events that sends the figures again when a sale or a refund is stored. Only the owner app calls them."))
                .build(),
            TagBuilder::new()
                .name(PLATFORM_TAG)
                .description(Some("The console of Lumio staff: the session of a staff member, and the log of what staff did. Its paths exist on the host of the console only. No credential of a tenant opens them, and the session of the console opens no other path."))
                .build(),
            TagBuilder::new()
                .name(PRINTERS_TAG)
                .description(Some("The printers of a cashier device: the device, or a manager for it, records each printer it prints to, and one of them is the default. Printing happens on the device. The server never prints."))
                .build(),
            TagBuilder::new()
                .name(PUSH_TOKENS_TAG)
                .description(Some("The push token of the owner app: the app registers the FCM token of its sign-in session, and the server sends push alerts to it for a shift closed on a device, an item that fell to its low-stock threshold and a device that went silent. Only the owner app calls them."))
                .build(),
            TagBuilder::new()
                .name(RECEIPT_SETTINGS_TAG)
                .description(Some("What an outlet prints on its receipts: a header, a footer, the paper width, and whether the order ticket prints as a second slip. The tills print with these values after their next pull."))
                .build(),
            TagBuilder::new()
                .name(REFUNDS_TAG)
                .description(Some("The refunds of sales: a manager pays back part or all of a sale by any tender the outlet accepts, each line going back to stock or being written off as waste, and the cash leaving an open shift. A cashier device refunds too, and pushes the refunds it made offline with `pushOperations`. A refund is never edited or deleted."))
                .build(),
            TagBuilder::new()
                .name(REPORTS_TAG)
                .description(Some("The reports of the back office, some of which a cashier device reads too: the sales summary per outlet and business date, what each item sold, and their CSV export, with a list of every sale and refund line. Also the cash records of the tills and the net profit, which have no CSV. A range covers at most 93 days."))
                .build(),
            TagBuilder::new()
                .name(ROLES_TAG)
                .description(Some("The permissions Lumio defines and the roles of a tenant: a name and a list of permissions that a tenant clones from a template and edits."))
                .build(),
            TagBuilder::new()
                .name(SALES_TAG)
                .description(Some("The sales that the cashier devices have pushed: the back office and the owner app list and open them with their lines, taxes, payments and flags, and a till that is online finds a sale of its own outlet. A sale is never edited."))
                .build(),
            TagBuilder::new()
                .name(SHIFTS_TAG)
                .description(Some("The shifts of the tills: a till opens a shift, adds the cash that goes in and out of its drawer and closes it, and the back office reads them with the expected cash and the flags the server set. A manager can close a shift on a till that is lost."))
                .build(),
            TagBuilder::new()
                .name(STAFF_TAG)
                .description(Some("The staff profiles of a tenant: the people who work in it, each with one role and the outlets they work in. A profile is deactivated, never lost, and deleted only when no record names it."))
                .build(),
            TagBuilder::new()
                .name(STOCK_TAG)
                .description(Some("The stock of each item in each outlet and the ledger of every change to it: goods received, adjustments, waste and counts written in the back office or by a staff member on a cashier device, the levels with their average cost and low-stock thresholds, and the list of items that are low or negative. A sale takes stock out when the server applies it."))
                .build(),
            TagBuilder::new()
                .name(SYNC_TAG)
                .description(Some("What a cashier device downloads to sell offline: the reference data of its outlet, by a cursor that skips nothing, and the state it must obey."))
                .build(),
            TagBuilder::new()
                .name(TENANT_TAG)
                .description(Some("The business that holds the account: its name."))
                .build(),
            TagBuilder::new()
                .name(TENDERS_TAG)
                .description(Some("The ways a customer can pay: cash plus the non-cash tenders that a cashier confirms by hand, and which of them each outlet accepts, in the order a cashier sees them."))
                .build(),
            TagBuilder::new()
                .name(TILL_CLOSE_TAG)
                .description(Some("The day close of an outlet: for a business date, the totals per tender, the cash of the shifts, the shifts, the devices that may still hold sales, and the non-cash payments with their reference numbers to check against bank statements. Everything is computed on each read from what the tills have pushed, and there is no day lock, so a day changes when a device syncs late or a refund is made."))
                .build(),
            TagBuilder::new()
                .name(HEALTH_TAG)
                .description(Some("Health checks of the process and its database, for the reverse proxy and uptime monitors."))
                .build(),
            TagBuilder::new()
                .name(META_TAG)
                .description(Some("This API's own description."))
                .build(),
        ]))
        .components(Some(
            error::document(ComponentsBuilder::new())
                .schema_from::<session::Session>()
                .schema_from::<tenant::Tenant>()
                .schema_from::<outlets::Outlet>()
                .schema_from::<legal_entities::LegalEntity>()
                .schema_from::<bill_settings::BillSettings>()
                .schema_from::<bill_settings::OutletBillSettings>()
                .schema_from::<tenders::Tender>()
                .schema_from::<discounts::Discount>()
                .schema_from::<expenses::Expense>()
                .schema_from::<categories::Category>()
                .schema_from::<items::Item>()
                .schema_from::<items::import::ItemImportRow>()
                .schema_from::<items::import::ItemImportOutcome>()
                .schema_from::<items::import::ItemImportRowOutcome>()
                .schema_from::<item_photos::ItemPhoto>()
                .schema_from::<item_photos::PhotoThumbnail>()
                .schema_from::<item_photos::ItemPhotoFile>()
                .schema_from::<modifier_groups::ModifierGroup>()
                .schema_from::<modifier_groups::ModifierOption>()
                .schema_from::<modifier_groups::ModifierOptionInput>()
                .schema_from::<quantity::IngredientQuantity>()
                .schema_from::<recipe_versions::RecipeVersion>()
                .schema_from::<receipt_settings::ReceiptSettings>()
                .schema_from::<printers::DevicePrinter>()
                .schema_from::<permission::Permission>()
                .schema_from::<roles::PermissionInfo>()
                .schema_from::<roles::Role>()
                .schema_from::<staff::Staff>()
                .schema_from::<staff::invitations::Invitation>()
                .schema_from::<sales::detail::Sale>()
                .schema_from::<sales::list::SaleSummary>()
                .schema_from::<sales::list::SaleTenderSummary>()
                .schema_from::<sales::detail::SaleLineDetail>()
                .schema_from::<sales::SaleStatus>()
                .schema_from::<sales::SaleFlag>()
                .schema_from::<refunds::RefundSummary>()
                .schema_from::<refunds::RefundReason>()
                .schema_from::<refunds::RefundFlag>()
                .schema_from::<refunds::StockAction>()
                .schema_from::<refunds::Refund>()
                .schema_from::<refunds::RefundLine>()
                .schema_from::<refunds::create::RefundCreate>()
                .schema_from::<refunds::create::RefundLineCreate>()
                .schema_from::<shifts::StaffRef>()
                .schema_from::<shifts::Shift>()
                .schema_from::<shifts::ShiftFlag>()
                .schema_from::<shifts::ShiftCloseSource>()
                .schema_from::<shifts::ShiftCashBreakdown>()
                .schema_from::<shifts::TenderTotal>()
                .schema_from::<shifts::ShiftDetail>()
                .schema_from::<shifts::report::ShiftReport>()
                .schema_from::<reports::SalesTotals>()
                .schema_from::<reports::SalesSummaryRow>()
                .schema_from::<reports::SalesSummaryReport>()
                .schema_from::<reports::ItemSalesRow>()
                .schema_from::<reports::ItemSalesTotal>()
                .schema_from::<reports::ReportKind>()
                .schema_from::<reports::cash::CashSummaryRow>()
                .schema_from::<reports::cash::CashSummaryReport>()
                .schema_from::<reports::cash::CashMovementReportRow>()
                .schema_from::<reports::profit::ProfitTotals>()
                .schema_from::<reports::profit::ProfitRow>()
                .schema_from::<reports::profit::ProfitReport>()
                .schema_from::<owner_dashboard::OwnerDashboardOutlet>()
                .schema_from::<owner_dashboard::OwnerDashboard>()
                .schema_from::<owner_dashboard::OwnerDashboardEventName>()
                .schema_from::<owner_dashboard::DashboardStreamClosing>()
                .schema_from::<push_tokens::PushTokenRegistration>()
                .schema_from::<PushAlertPayload>()
                .schema_from::<PushAlertType>()
                .schema_from::<till_close::DayCloseReport>()
                .schema_from::<till_close::DayCloseCashSummary>()
                .schema_from::<till_close::DayCloseDevice>()
                .schema_from::<till_close::DayCloseSummary>()
                .schema_from::<till_close::payments::DayCloseTenderPayment>()
                .schema_from::<till_close::payments::DayCloseTenderPaymentKind>()
                .schema_from::<shifts::CashMovement>()
                .schema_from::<shifts::CashMovementReason>()
                .schema_from::<stock::StockMovement>()
                .schema_from::<stock::StockReason>()
                .schema_from::<stock::writes::StockReceiptLineCreate>()
                .schema_from::<stock::counts::StockCountLineCreate>()
                .schema_from::<stock::counts::StockCount>()
                .schema_from::<stock::counts::StockCountLine>()
                .schema_from::<stock::levels::StockLevel>()
                .schema_from::<stock::levels::StockAlert>()
                .schema_from::<audit_events::AuditEvent>()
                .schema_from::<subscription::SubscriptionStatus>()
                .schema_from::<billing::Subscription>()
                .schema_from::<billing::PlanPrice>()
                .schema_from::<billing::Invoice>()
                .schema_from::<billing::InvoiceTransfer>()
                .schema_from::<billing::InvoiceLine>()
                .schema_from::<billing::InvoiceStatus>()
                .schema_from::<billing::InvoiceLineKind>()
                .schema_from::<billing::InvoiceTaxMode>()
                .schema_from::<crate::billing::BillingInterval>()
                .schema_from::<app_session::AppTokens>()
                .schema_from::<devices::Device>()
                .schema_from::<devices::DeviceState>()
                .schema_from::<devices::DeviceTokens>()
                .schema_from::<devices::enrol::DeviceEnrolment>()
                .schema_from::<devices::enrolment_code::EnrolmentCode>()
                .schema_from::<sync::ClientApp>()
                .schema_from::<sync::SyncDeviceState>()
                .schema_from::<sync::DeviceOutletConfig>()
                .schema_from::<sync::DeviceTender>()
                .schema_from::<sync::DeviceStaffProfile>()
                .schema_from::<sync::DeviceItem>()
                .schema_from::<sync::DeviceModifierGroup>()
                .schema_from::<sync::DeviceModifier>()
                .schema_from::<sync::DeviceIngredient>()
                .schema_from::<sync::DeviceSaleRefund>()
                .schema_from::<sync::DeviceSaleRefundLine>()
                .schema_from::<sync::SyncPullChange>()
                .schema_from::<sync::SyncPullResult>()
                .schema_from::<sync::SyncOperationType>()
                .schema_from::<sync::SyncOperation>()
                .schema_from::<sync::StaffLockEvent>()
                .schema_from::<sync::StaffLockReportPayload>()
                .schema_from::<sync::SaleCreatePayload>()
                .schema_from::<sync::SaleLine>()
                .schema_from::<sync::SaleLineModifier>()
                .schema_from::<sync::SaleLineDiscount>()
                .schema_from::<sync::SaleTax>()
                .schema_from::<sync::SaleTender>()
                .schema_from::<sync::RefundCreatePayload>()
                .schema_from::<sync::RefundCreatePayloadLine>()
                .schema_from::<sync::ShiftOpenPayload>()
                .schema_from::<sync::ShiftClosePayload>()
                .schema_from::<sync::CashMovementCreatePayload>()
                .schema_from::<sync::CashMovementPayloadKind>()
                .schema_from::<sync::SyncOperationStatus>()
                .schema_from::<sync::SyncOperationErrorCode>()
                .schema_from::<sync::SyncOperationError>()
                .schema_from::<sync::SyncOperationFlag>()
                .schema_from::<sync::SyncOperationResult>()
                .schema_from::<sync::SyncPushResult>()
                .security_scheme(
                    "session",
                    SecurityScheme::ApiKey(ApiKey::Cookie(ApiKeyValue::with_description(
                        "__Host-lumio_session",
                        "The session cookie that `createSession` sets. It holds an opaque token of 64 lowercase hex characters.",
                    ))),
                )
                .security_scheme(
                    "platformSession",
                    SecurityScheme::ApiKey(ApiKey::Cookie(ApiKeyValue::with_description(
                        "__Host-lumio_console",
                        "The session cookie of the console of Lumio staff. It holds an opaque token of 64 lowercase hex characters. Only the paths under `/platform` read it.",
                    ))),
                )
                .security_scheme(
                    "platformSignIn",
                    SecurityScheme::ApiKey(ApiKey::Cookie(ApiKeyValue::with_description(
                        "__Host-lumio_console_sign_in",
                        "The cookie of a sign-in to the console that waits for its second step, set by `confirmPlatformEmailSignIn`. It holds an opaque token of 64 lowercase hex characters and lives 10 minutes. It is no session: only the sign-in reads it.",
                    ))),
                )
                .security_scheme(
                    "csrf",
                    SecurityScheme::ApiKey(ApiKey::Header(ApiKeyValue::with_description(
                        "x-csrf-token",
                        "The `csrfToken` of the `Session`, or of the `PlatformSession` on a path under `/platform`. Required with `session` and with `platformSession` on every POST, PUT, PATCH and DELETE request.",
                    ))),
                )
                .security_scheme(
                    "device",
                    SecurityScheme::Http({
                        let mut http = Http::new(HttpAuthScheme::Bearer);
                        http.bearer_format = Some("opaque".to_owned());
                        http.description = Some(
                            "The `accessToken` of a cashier device, from `enrolDevice` or `refreshDeviceToken`, sent as `Authorization: Bearer <accessToken>`. It is 64 lowercase hex characters and lives 15 minutes. A revoked device gets 403 `E-170005` on every route except `pushOperations`.".to_owned(),
                        );
                        http
                    }),
                )
                .security_scheme(
                    "bearer",
                    SecurityScheme::Http({
                        let mut http = Http::new(HttpAuthScheme::Bearer);
                        http.bearer_format = Some("opaque".to_owned());
                        http.description = Some(
                            "The `accessToken` of `createAppSession` or `refreshAppSession`, sent as `Authorization: Bearer <accessToken>`. It is 64 lowercase hex characters and lives 15 minutes. It needs no CSRF token.".to_owned(),
                        );
                        http
                    }),
                )
                .build(),
        ))
        .build()
}

// Runs on the finished document in api_router, so every registered operation gets it.
fn document_common_headers(openapi: &mut OpenApi) {
    let id = |examples: &[&str]| {
        ObjectBuilder::new()
            .schema_type(Type::String)
            .min_length(Some(1))
            .max_length(Some(MAX_REQUEST_ID_LEN))
            .pattern(Some("^[A-Za-z0-9._-]+$"))
            .examples(examples.iter().copied())
    };
    let components = openapi.components.get_or_insert_default();
    components.parameters.insert(
        REQUEST_ID_COMPONENT.into(),
        ParameterBuilder::new()
            .name(X_REQUEST_ID.as_str())
            .parameter_in(ParameterIn::Header)
            .required(Required::False)
            .description(Some(
                "Optional correlation id for this request. Used when it is 1 to 64 characters, each a letter A to Z (either case), a digit, a dot, an underscore or a hyphen. Otherwise it is ignored and the service generates a UUID v4. If the header is sent more than once, only the first value is checked.",
            ))
            .schema(Some(id(&["till-7-0042"])))
            .build()
            .into(),
    );
    components.headers.insert(
        REQUEST_ID_COMPONENT.into(),
        HeaderBuilder::new()
            .description(Some(
                "Always present. Correlation id of this request: the id the client sent when it was usable, otherwise a generated UUID v4. Quote it when reporting a problem.",
            ))
            .schema(Some(id(&["till-7-0042", "66d7ad82-d118-41ed-8c42-1c3e2535c06d"])))
            .build()
            .into(),
    );

    components.headers.insert(
        CACHE_CONTROL_COMPONENT.into(),
        HeaderBuilder::new()
            .description(Some(
                "Always `no-store`: no client or proxy may keep a copy of the response.",
            ))
            .schema(Some(
                ObjectBuilder::new()
                    .schema_type(Type::String)
                    .enum_values(Some(["no-store"]))
                    .examples(["no-store"]),
            ))
            .build()
            .into(),
    );

    for response in components.responses.values_mut() {
        reference_common_headers(response);
    }

    for item in openapi.paths.paths.values_mut() {
        for operation in [
            &mut item.get,
            &mut item.put,
            &mut item.post,
            &mut item.delete,
            &mut item.options,
            &mut item.head,
            &mut item.patch,
            &mut item.trace,
            &mut item.query,
        ]
        .into_iter()
        .flatten()
        .chain(item.additional_operations.values_mut())
        {
            operation
                .parameters
                .get_or_insert_default()
                .push(RefOr::Ref(Ref::new(format!(
                    "#/components/parameters/{REQUEST_ID_COMPONENT}"
                ))));
            for response in operation.responses.responses.values_mut() {
                reference_common_headers(response);
            }
        }
    }
}

fn reference_common_headers(response: &mut RefOr<Response>) {
    reference_header(response, X_REQUEST_ID.as_str(), REQUEST_ID_COMPONENT);
    reference_header(
        response,
        header::CACHE_CONTROL.as_str(),
        CACHE_CONTROL_COMPONENT,
    );
}

fn reference_header(response: &mut RefOr<Response>, name: &str, component: &str) {
    if let RefOr::T(response) = response {
        response.headers.insert(
            name.to_owned(),
            RefOr::Ref(Ref::new(format!("#/components/headers/{component}"))),
        );
    }
}

fn to_json(openapi: &OpenApi) -> String {
    openapi
        .to_pretty_json()
        .expect("the OpenAPI document serialises to JSON")
}

#[utoipa::path(
    get,
    path = "/openapi.json",
    operation_id = "getOpenApiDocument",
    tag = META_TAG,
    summary = "Get this OpenAPI document",
    description = "Returns the description of every route of this API, including this one. The body is this API's OpenAPI 3.1 document. Its structure is defined by the OpenAPI Specification 3.1 (https://spec.openapis.org/oas/v3.1.0), not by a schema of this API. One client address may ask 30 times in 10 minutes, and more answers 429 `E-100007`.",
    responses(
        (status = OK, description = "The OpenAPI 3.1 document of this API, as JSON.", content_type = "application/json", body = Object),
        (status = TOO_MANY_REQUESTS, response = RateLimited),
    ),
)]
async fn openapi_document(
    State(OpenApiDocument(json)): State<OpenApiDocument>,
) -> impl IntoResponse {
    ([(header::CONTENT_TYPE, "application/json")], json)
}

// A client id ends up in every log line, so only short ids of safe characters are kept.
async fn drop_unusable_request_id(mut request: Request) -> Request {
    let usable = request.headers().get(&X_REQUEST_ID).is_none_or(|value| {
        let id = value.as_bytes();
        (1..=MAX_REQUEST_ID_LEN).contains(&id.len())
            && id
                .iter()
                .all(|byte| byte.is_ascii_alphanumeric() || b"-._".contains(byte))
    });
    if !usable {
        request.headers_mut().remove(&X_REQUEST_ID);
    }
    request
}

// A 503 is an answer a client retries, such as a busy export slot, and an ERROR line raises an
// incident. A 503 with a fault behind it logs that fault at ERROR where it is found.
fn log_failure(class: ServerErrorsFailureClass, latency: Duration, span: &Span) {
    let level = match class {
        ServerErrorsFailureClass::StatusCode(StatusCode::SERVICE_UNAVAILABLE) => Level::WARN,
        _ => Level::ERROR,
    };
    DefaultOnFailure::new()
        .level(level)
        .on_failure(class, latency, span);
}

fn request_span(request: &Request) -> Span {
    let request_id = request
        .headers()
        .get(&X_REQUEST_ID)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    tracing::info_span!(
        "request",
        request_id,
        method = %request.method(),
        route = request
            .extensions()
            .get::<MatchedPath>()
            .map_or("<unmatched>", MatchedPath::as_str),
    )
}

#[cfg(test)]
mod tests {
    use std::{
        io,
        sync::{Arc, Mutex},
    };

    use axum::{body::to_bytes, http::StatusCode, routing::get};
    use tower::ServiceExt;

    use super::*;

    // Calls the function, not the router: a request through `with_middleware` here would cache the
    // log callsites of the test below as disabled.
    #[tokio::test]
    async fn a_body_piece_is_copied() {
        let piece = Bytes::from(vec![b' '; 10]);
        let request = copy_body_pieces(Request::new(Body::from(piece.clone()))).await;
        let read = to_bytes(request.into_body(), usize::MAX).await.unwrap();
        assert_eq!(read, piece);
        assert_ne!(read.as_ptr(), piece.as_ptr());
    }

    #[derive(Clone, Default)]
    struct Logs(Arc<Mutex<Vec<u8>>>);

    impl io::Write for Logs {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    async fn panics() -> StatusCode {
        panic!("handler bug")
    }

    // The only test in this binary, so no other thread caches the log callsites as disabled.
    #[tokio::test]
    #[expect(
        clippy::disallowed_methods,
        reason = "a route only this test needs, kept out of the documented API"
    )]
    async fn a_panicking_handler_gets_the_internal_response_and_a_log_with_the_request_id() {
        let logs = Logs::default();
        let writer = logs.clone();
        let subscriber = tracing_subscriber::fmt()
            .json()
            .with_writer(move || writer.clone())
            .finish();
        let _default = tracing::subscriber::set_default(subscriber);

        let router = with_middleware(Router::new().route("/panic", get(panics)));
        let response = router
            .oneshot(
                Request::get("/panic")
                    .header(&X_REQUEST_ID, "till-7-0042")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(response.headers()[&X_REQUEST_ID], "till-7-0042");
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
        let document: serde_json::Value = serde_json::from_str(&openapi_json()).unwrap();
        assert_eq!(
            body,
            document["components"]["responses"]["Internal"]["content"]["application/json"]["example"]
        );
        assert_eq!(body["errors"][0]["code"], "E-100001");

        let logs = String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
        let panic_event = logs
            .lines()
            .find(|line| line.contains("request handler panicked"))
            .unwrap_or_else(|| panic!("no panic event in {logs}"));
        assert!(
            panic_event.contains(r#""request_id":"till-7-0042""#),
            "{panic_event}"
        );
        assert!(panic_event.contains("handler bug"), "{panic_event}");
    }
}
