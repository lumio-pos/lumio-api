// `createBrowserError` (`docs/contract/reports-owner-app.md`). The web back office reports a browser
// error, from the sign-in page too, and the server writes it as one log line. Nothing is stored.
// The origin check and the per-address budget are layers around every route (`origin`,
// `rate_limit`), so this handler adds only the budget of the whole service, the field rules, the
// redaction and the log line.

mod redact;

use std::time::Instant;

use axum::{Json, extract::State, http::HeaderMap, response::Response};
use sea_orm::prelude::Uuid;
use serde::Deserialize;
use utoipa::ToSchema;

use super::{
    cookie,
    envelope::EmptySuccessBody,
    error::{
        CrossSiteRequest, InvalidBodyRequest, PayloadTooLarge, RateLimited, invalid_field,
        rate_limited,
    },
    json::ApiJson,
    rate_limit::RateLimiter,
    sync::instant::is_utc_instant,
};
use crate::{display_name, identity::Identity};
use redact::redact;

// A report of the longest allowed message and stack, at 4 UTF-8 bytes a character, is about 36 KB
// before the path and the version, so 64 KiB holds any honest report (assessment).
pub(super) const BODY_LIMIT: usize = 64 * 1024;

const MESSAGE_MAX: usize = 1000;
const STACK_MAX: usize = 8000;
const PAGE_PATH_MAX: usize = 1000;
const APP_VERSION_MAX: usize = 64;

/// Request body of `createBrowserError`.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct BrowserErrorReport {
    /// The text of the error. 1 to 1,000 characters, counted as Unicode characters and not bytes. It may hold line breaks.
    #[schema(
        min_length = 1,
        max_length = 1000,
        examples("TypeError: Cannot read properties of undefined (reading 'name')")
    )]
    message: String,
    /// The stack trace of the error, with file paths and line numbers. Null or missing when the browser gave none. Up to 8,000 characters.
    #[schema(
        max_length = 8000,
        examples(
            "TypeError: Cannot read properties of undefined (reading 'name')\n    at renderRow (https://app.lumio.test/assets/items-3f9a1c5e.js:12:34)"
        )
    )]
    stack: Option<String>,
    /// The path of the page where the error happened. It starts with `/`, has no query and no fragment, and holds no control character. 1 to 1,000 characters.
    #[schema(pattern = "^/[^?#]*$", max_length = 1000, examples("/items/new"))]
    page_path: String,
    /// The version of the web app build that reported the error. 1 to 64 characters with no control character.
    #[schema(min_length = 1, max_length = 64, examples("1.4.2"))]
    app_version: String,
    /// When the error happened on the browser clock. An RFC 3339 instant in UTC, such as `2026-12-21T09:30:00.000Z`. The server logs its own receive time too.
    #[schema(format = DateTime, examples("2026-12-21T09:30:00.000Z"))]
    occurred_at: String,
}

#[utoipa::path(
    post,
    path = "/browser-errors",
    operation_id = "createBrowserError",
    tag = super::CLIENT_REPORTS_TAG,
    summary = "Report an error from the web back office",
    description = "Writes the report as one line of the server log. Nothing is stored. It needs no session, no permission and no CSRF token, because errors also happen on the sign-in page. A request that carries the session cookie of a live session adds the tenant to the log line. A missing, malformed, unknown or expired cookie is not an error: the report is logged without a tenant and the answer is the same 200, and the call never ends or extends a session. It works in a tenant in `read_only`. Before logging, the server cuts the query and the fragment of every URL and path in the text, drops the user name and password of a URL, replaces email addresses and runs of 32 or more hex digits, which are tokens, with `[email]` and `[hex]`, and replaces DEL, the C1 control characters and the bidirectional control characters with U+FFFD. It logs no header, no cookie and no client address. The body is at most 64 KiB and must be sent as `application/json`. A client address may send 30 reports a minute and the whole service 60 a minute, and over either budget the call answers 429 `E-100007`. Any other site than the web back office gets 403 `E-110007`.",
    request_body(
        content = BrowserErrorReport,
        description = "The error as the browser saw it.",
        example = json!({
            "message": "TypeError: Cannot read properties of undefined (reading 'name')",
            "stack": "TypeError: Cannot read properties of undefined (reading 'name')\n    at renderRow (https://app.lumio.test/assets/items-3f9a1c5e.js:12:34)",
            "pagePath": "/items/new",
            "appVersion": "1.4.2",
            "occurredAt": "2026-12-21T09:30:00.000Z",
        }),
    ),
    responses(
        (status = OK, description = "The report is logged.", body = EmptySuccessBody, example = EmptySuccessBody::ok),
        (status = BAD_REQUEST, response = inline(InvalidBodyRequest)),
        (status = FORBIDDEN, response = CrossSiteRequest),
        (status = PAYLOAD_TOO_LARGE, response = PayloadTooLarge),
        (status = TOO_MANY_REQUESTS, response = RateLimited),
    ),
)]
pub(super) async fn create_browser_error(
    State(identity): State<Identity>,
    State(limiter): State<RateLimiter>,
    headers: HeaderMap,
    ApiJson(report): ApiJson<BrowserErrorReport>,
) -> Result<Json<EmptySuccessBody>, Response> {
    validate(&report)?;
    // After the checks and before the database, so a report that is refused or over the budget
    // costs no query.
    limiter
        .browser_error_within_budget(Instant::now())
        .map_err(rate_limited)?;
    let tenant_id = session_tenant(&identity, &headers).await;

    // The report text goes in `error_message`, not `message`: the event's own message is fixed, so
    // a report cannot imitate or hide a line that an alert looks for. The values are `&str`, which
    // the JSON formatter escapes, so a line break or a quote in a report cannot start a second line.
    let error_message = redact(&report.message);
    let stack = report.stack.as_deref().map(redact);
    let page_path = redact(&report.page_path);
    let app_version = redact(&report.app_version);
    tracing::info!(
        target: "browser_error",
        error_message = error_message.as_str(),
        stack = stack.as_deref(),
        page_path = page_path.as_str(),
        app_version = app_version.as_str(),
        occurred_at = report.occurred_at.as_str(),
        tenant_id = tenant_id.map(tracing::field::display),
        "browser error reported"
    );
    Ok(Json(EmptySuccessBody::ok()))
}

// A report is best effort, so a database that cannot say whose session it is does not fail it.
async fn session_tenant(identity: &Identity, headers: &HeaderMap) -> Option<Uuid> {
    let token = cookie::BACK_OFFICE.token(headers)?;
    match identity.session_tenant(&token).await {
        Ok(tenant_id) => tenant_id,
        Err(error) => {
            tracing::warn!(%error, "the session of a browser error report could not be read");
            None
        }
    }
}

// Lengths count characters, as a JSON Schema `maxLength` does. A browser counts UTF-16 units, which
// are never fewer, so a client that cuts by its own length always passes.
fn validate(report: &BrowserErrorReport) -> Result<(), Response> {
    if !(1..=MESSAGE_MAX).contains(&report.message.chars().count()) {
        return Err(invalid_field(
            "message",
            format!("`message` must be 1 to {MESSAGE_MAX} characters."),
        ));
    }
    if report
        .stack
        .as_ref()
        .is_some_and(|stack| stack.chars().count() > STACK_MAX)
    {
        return Err(invalid_field(
            "stack",
            format!("`stack` must be null or at most {STACK_MAX} characters."),
        ));
    }
    let page_path = &report.page_path;
    if !is_plain(page_path, PAGE_PATH_MAX)
        || !page_path.starts_with('/')
        || page_path.contains(['?', '#'])
    {
        return Err(invalid_field(
            "pagePath",
            format!(
                "`pagePath` must be a path of 1 to {PAGE_PATH_MAX} characters that starts with `/`, with no `?`, no `#` and no control character."
            ),
        ));
    }
    if !is_plain(&report.app_version, APP_VERSION_MAX) {
        return Err(invalid_field(
            "appVersion",
            format!(
                "`appVersion` must be 1 to {APP_VERSION_MAX} characters with no control character."
            ),
        ));
    }
    if !is_utc_instant(&report.occurred_at) {
        return Err(invalid_field(
            "occurredAt",
            "`occurredAt` must be an RFC 3339 instant in UTC, such as `2026-12-21T09:30:00.000Z`."
                .to_owned(),
        ));
    }
    Ok(())
}

// 1 to `max` characters and no control character.
fn is_plain(text: &str, max: usize) -> bool {
    (1..=max).contains(&text.chars().count()) && !text.chars().any(display_name::is_control)
}
