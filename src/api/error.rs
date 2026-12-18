use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde::Serialize;
use std::borrow::Cow;
use utoipa::{
    ToSchema,
    openapi::{
        ComponentsBuilder, ContentBuilder, ObjectBuilder, Ref, Schema, Type, header::HeaderBuilder,
        response::ResponseBuilder, schema::ArrayBuilder,
    },
};

use super::envelope::{Meta, meta, no_result, success_false};

const ALLOW: &str = "Allow";
const NOT_FOUND_COMPONENT: &str = "NotFound";
const METHOD_NOT_ALLOWED_COMPONENT: &str = "MethodNotAllowed";
const INTERNAL_COMPONENT: &str = "Internal";
const CROSS_SITE_COMPONENT: &str = "CrossSiteRequest";
// core's ROOT_FIELD: the reason is not about one request field.
const ROOT_FIELD: &str = "_root";

// The format follows the core API. The numbers are Lumio's own and are not shared with core. A code
// is never renumbered or reused.
/// Machine-readable error code, `E-` then a 2-digit feature block and a 4-digit serial. Block `10` holds the codes any route can return. The HTTP status is not part of the code. Clients branch on this value, never on `message`.
///
/// - `E-100001`: status 500. An unexpected error in the service. The cause is logged with the request id, never returned.
/// - `E-100002`: status 404. No route matches the path.
/// - `E-100003`: status 405. The path exists but not for this method. The `Allow` header lists the methods it accepts.
/// - `E-100004`: status 503. The database cannot serve the request now. Retry later.
/// - `E-100005`: status 400. The request body is not JSON, is not valid JSON, or does not match the schema of the operation. `field` is `_root`.
/// - `E-100006`: status 413. The request body is over the size limit of the operation.
/// - `E-110007`: status 403. A browser request that comes from another site.
#[derive(Serialize, ToSchema)]
#[schema(examples("E-100002"))]
pub enum ApiError {
    #[serde(rename = "E-100001")]
    Internal,
    #[serde(rename = "E-100002")]
    NotFound,
    #[serde(rename = "E-100003")]
    MethodNotAllowed,
    #[serde(rename = "E-100004")]
    DatabaseUnavailable,
    #[serde(rename = "E-100005")]
    InvalidBody,
    #[serde(rename = "E-100006")]
    PayloadTooLarge,
    #[serde(rename = "E-110007")]
    CrossSiteRequest,
}

/// One reason the request failed.
#[derive(Serialize, ToSchema)]
pub(super) struct ErrorDetail {
    #[schema(inline)]
    code: ApiError,
    /// Name of the request field this reason is about, or `_root` when it is not about one field.
    #[schema(min_length = 1, examples("_root"))]
    field: Cow<'static, str>,
    /// Explanation in English for developers. Not meant to be shown to end users.
    #[schema(min_length = 1, examples("No route matches this path."))]
    message: Cow<'static, str>,
}

/// Body of every error response.
#[derive(Serialize, ToSchema)]
pub(super) struct ErrorBody {
    #[schema(schema_with = success_false)]
    success: bool,
    /// Explanation in English for developers. Not meant to be shown to end users.
    #[schema(min_length = 1, examples("No route matches this path."))]
    message: Cow<'static, str>,
    #[schema(schema_with = meta)]
    meta: Meta,
    #[schema(schema_with = error_details)]
    errors: Vec<ErrorDetail>,
    #[schema(schema_with = no_result)]
    result: (),
}

impl ApiError {
    fn parts(self) -> (StatusCode, ErrorBody) {
        let (status, message) = match self {
            Self::NotFound => (StatusCode::NOT_FOUND, "No route matches this path."),
            Self::MethodNotAllowed => (
                StatusCode::METHOD_NOT_ALLOWED,
                "This path does not accept this method. The Allow header lists the methods it does accept.",
            ),
            Self::DatabaseUnavailable => (
                StatusCode::SERVICE_UNAVAILABLE,
                "The database cannot serve the request now. Retry later.",
            ),
            Self::Internal => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "An unexpected error stopped this request. Quote the x-request-id when reporting it.",
            ),
            Self::InvalidBody => (
                StatusCode::BAD_REQUEST,
                "The request body is not valid JSON or does not match the schema of this operation.",
            ),
            Self::PayloadTooLarge => (
                StatusCode::PAYLOAD_TOO_LARGE,
                "The request body is over the size limit of this operation.",
            ),
            Self::CrossSiteRequest => (
                StatusCode::FORBIDDEN,
                "This request comes from another site and is refused.",
            ),
        };
        (status, self.body(Cow::Borrowed(message)))
    }

    fn body(self, message: Cow<'static, str>) -> ErrorBody {
        ErrorBody {
            success: false,
            message: message.clone(),
            meta: Meta {},
            errors: vec![ErrorDetail {
                code: self,
                field: Cow::Borrowed(ROOT_FIELD),
                message,
            }],
            result: (),
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, body) = self.parts();
        (status, Json(body)).into_response()
    }
}

// The caller's own text says what is wrong with this body, so it replaces the generic message.
pub(super) fn invalid_body(message: String) -> Response {
    (
        StatusCode::BAD_REQUEST,
        Json(ApiError::InvalidBody.body(Cow::Owned(message))),
    )
        .into_response()
}

fn error_details() -> Schema {
    let (_, body) = ApiError::NotFound.parts();
    ArrayBuilder::new()
        .items(Ref::from_schema_name(ErrorDetail::name()))
        .min_items(Some(1))
        .description(Some(
            "Why the request failed, never empty. A reason that is not about one request field has the field `_root`.",
        ))
        .examples([serde_json::to_value(body.errors).expect("error details serialise to JSON")])
        .into()
}

// The examples are serialised from the bodies the service really sends, so they cannot drift.
pub(super) fn error_response(error: ApiError, description: &str) -> ResponseBuilder {
    let (_, body) = error.parts();
    ResponseBuilder::new().description(description).content(
        "application/json",
        ContentBuilder::new()
            .schema(Some(Ref::from_schema_name(ErrorBody::name())))
            .example(Some(
                serde_json::to_value(body).expect("an error body serialises to JSON"),
            )),
    )
}

// The 404 and 405 come from the router's fallbacks and the 500 from the panic handler, not from
// any one route, so no operation can declare them. They are reusable responses that clients and
// tools can reference by name.
pub(super) fn document(components: ComponentsBuilder) -> ComponentsBuilder {
    let allow = ObjectBuilder::new()
        .schema_type(Type::String)
        .examples(["GET,HEAD"]);
    components
        .schema_from::<ErrorBody>()
        .schema_from::<ErrorDetail>()
        .response(
            NOT_FOUND_COMPONENT,
            error_response(ApiError::NotFound, "No route matches the request path."),
        )
        .response(
            METHOD_NOT_ALLOWED_COMPONENT,
            error_response(
                ApiError::MethodNotAllowed,
                "The path exists but does not accept the request method.",
            )
            .header_ref(ALLOW, Ref::new(format!("#/components/headers/{ALLOW}"))),
        )
        .response(
            INTERNAL_COMPONENT,
            error_response(
                ApiError::Internal,
                "An unexpected error stopped the request. The cause is logged, never returned.",
            ),
        )
        .response(
            CROSS_SITE_COMPONENT,
            error_response(
                ApiError::CrossSiteRequest,
                "A browser on another site sent a request with a method other than GET, HEAD, OPTIONS or TRACE.",
            ),
        )
        .header(
            ALLOW,
            HeaderBuilder::new()
                .description(Some("Comma-separated methods this path accepts."))
                .schema(Some(allow))
                .build(),
        )
}
