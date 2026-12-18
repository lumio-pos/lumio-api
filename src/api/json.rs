use axum::{
    extract::{FromRequest, Request, rejection::JsonRejection},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde::de::DeserializeOwned;

use super::error::{ApiError, invalid_body};

/// A JSON request body that answers a bad body with the shared `E-100005` error body, not with
/// axum's plain text rejection.
pub struct ApiJson<T>(pub T);

impl<S, T> FromRequest<S> for ApiJson<T>
where
    S: Send + Sync,
    T: DeserializeOwned,
{
    type Rejection = Response;

    async fn from_request(request: Request, state: &S) -> Result<Self, Self::Rejection> {
        axum::Json::<T>::from_request(request, state)
            .await
            .map(|axum::Json(body)| Self(body))
            .map_err(reject)
    }
}

fn reject(rejection: JsonRejection) -> Response {
    if rejection.status() == StatusCode::PAYLOAD_TOO_LARGE {
        return ApiError::PayloadTooLarge.into_response();
    }
    match rejection {
        // serde's text quotes the rejected value, which can be a PIN.
        JsonRejection::JsonDataError(_) => {
            invalid_body("The request body does not match the schema of this operation.".to_owned())
        }
        other => invalid_body(other.body_text()),
    }
}
