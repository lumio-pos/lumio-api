use axum::{
    extract::{Request, State},
    http::{HeaderMap, HeaderName, header},
    middleware::Next,
    response::{IntoResponse, Response},
};

use super::error::ApiError;
use crate::WebOrigin;

const SEC_FETCH_SITE: HeaderName = HeaderName::from_static("sec-fetch-site");

// Browsers always send `Origin` on an unsafe request, so a browser request from another site is
// refused here, before any handler or extractor reads it. The Android and desktop apps send
// neither header, so they pass.
pub(super) async fn refuse_cross_site(
    State(web_origin): State<WebOrigin>,
    request: Request,
    next: Next,
) -> Response {
    if !request.method().is_safe() && !from_web_origin(&web_origin, request.headers()) {
        return ApiError::CrossSiteRequest.into_response();
    }
    next.run(request).await
}

fn from_web_origin(web_origin: &WebOrigin, headers: &HeaderMap) -> bool {
    let origin_ok = headers
        .get(header::ORIGIN)
        .is_none_or(|origin| origin.as_bytes() == web_origin.as_str().as_bytes());
    let site_ok = headers
        .get(SEC_FETCH_SITE)
        .is_none_or(|site| [b"same-origin".as_slice(), b"none"].contains(&site.as_bytes()));
    origin_ok && site_ok
}
