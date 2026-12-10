use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde::Serialize;

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ApiError {
    NotFound,
    MethodNotAllowed,
}

#[derive(Serialize)]
pub struct ErrorBody {
    code: ApiError,
    message: &'static str,
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, message) = match self {
            Self::NotFound => (StatusCode::NOT_FOUND, "No route matches this path."),
            Self::MethodNotAllowed => (
                StatusCode::METHOD_NOT_ALLOWED,
                "This path does not accept this method. The Allow header lists the methods it does accept.",
            ),
        };
        (
            status,
            Json(ErrorBody {
                code: self,
                message,
            }),
        )
            .into_response()
    }
}
