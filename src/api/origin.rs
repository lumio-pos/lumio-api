use axum::{
    extract::{Request, State},
    http::{HeaderMap, HeaderName, header},
    middleware::Next,
    response::{IntoResponse, Response},
};

use super::error::ApiError;
use crate::WebOrigin;

const SEC_FETCH_SITE: HeaderName = HeaderName::from_static("sec-fetch-site");

/// The origins whose pages may call the API: the console for the paths under `/platform`, and the
/// web back office for every other path.
#[derive(Clone)]
pub(super) struct Origins {
    pub(super) web: WebOrigin,
    /// None while the console is off.
    pub(super) console: Option<WebOrigin>,
}

// Browsers always send `Origin` on an unsafe request, so a browser request from another site is
// refused here, before any handler or extractor reads it. The Android and desktop apps send
// neither header, so they pass.
//
// A platform path exists on the host of the console only. The check is here and not only in the
// proxy, so a mistake in the proxy cannot open these paths on the host of the API or of the web
// back office. A read is checked there too, because it moves the idle limit of the session: a page
// of the back office gets the cookie of the console sent along, and could keep that session alive.
pub(super) async fn refuse_cross_site(
    State(origins): State<Origins>,
    request: Request,
    next: Next,
) -> Response {
    let platform = is_platform(request.uri().path());
    let origin = if platform {
        match origins.console {
            Some(console) if is_host_of(&console, request.headers()) => console,
            _ => return ApiError::NotFound.into_response(),
        }
    } else {
        origins.web
    };
    let checked = platform || !request.method().is_safe();
    if checked && !from_origin(&origin, request.headers()) {
        return ApiError::CrossSiteRequest.into_response();
    }
    next.run(request).await
}

// The router matches the raw path, and so does this.
fn is_platform(path: &str) -> bool {
    path.strip_prefix("/platform")
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

fn is_host_of(origin: &WebOrigin, headers: &HeaderMap) -> bool {
    headers
        .get(header::HOST)
        .is_some_and(|host| host == origin.authority())
}

fn from_origin(allowed: &WebOrigin, headers: &HeaderMap) -> bool {
    let origin_ok = headers
        .get(header::ORIGIN)
        .is_none_or(|origin| origin == allowed.as_str());
    let site_ok = headers
        .get(SEC_FETCH_SITE)
        .is_none_or(|site| site == "same-origin" || site == "none");
    origin_ok && site_ok
}
