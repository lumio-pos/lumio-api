use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde::Serialize;
use utoipa::{
    ToSchema,
    openapi::{
        ComponentsBuilder, ContentBuilder, ObjectBuilder, Ref, Type, header::HeaderBuilder,
        response::ResponseBuilder,
    },
};

const ALLOW: &str = "Allow";
const NOT_FOUND_COMPONENT: &str = "NotFound";
const METHOD_NOT_ALLOWED_COMPONENT: &str = "MethodNotAllowed";
const INTERNAL_COMPONENT: &str = "Internal";

/// Machine-readable error code. Clients branch on this value, never on `message`.
///
/// - `not_found`: status 404. No route matches the path.
/// - `method_not_allowed`: status 405. The path exists but not for this method. The `Allow` header lists the methods it accepts.
/// - `database_unavailable`: status 503. The database cannot serve the request now, because it is unreachable or busy. Retry later.
/// - `internal`: status 500. An unexpected error in the service. The cause is logged with the request id, never returned.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[schema(examples("not_found", "method_not_allowed", "database_unavailable", "internal"))]
pub enum ApiError {
    NotFound,
    MethodNotAllowed,
    DatabaseUnavailable,
    Internal,
}

/// Body of every error response.
#[derive(Serialize, ToSchema)]
pub struct ErrorBody {
    #[schema(inline)]
    code: ApiError,
    /// Explanation in English for developers. Not meant to be shown to end users.
    #[schema(min_length = 1, examples("No route matches this path."))]
    message: &'static str,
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
                "The database cannot serve the request now, because it is unreachable or busy. Retry later.",
            ),
            Self::Internal => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "An unexpected error stopped this request. Quote the x-request-id when reporting it.",
            ),
        };
        (
            status,
            ErrorBody {
                code: self,
                message,
            },
        )
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, body) = self.parts();
        (status, Json(body)).into_response()
    }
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
        .header(
            ALLOW,
            HeaderBuilder::new()
                .description(Some("Comma-separated methods this path accepts."))
                .schema(Some(allow))
                .build(),
        )
}
