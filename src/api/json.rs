use axum::{
    body::Bytes,
    extract::{FromRequest, Request, rejection::JsonRejection},
    http::{StatusCode, header},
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

/// A JSON request body that is read but not parsed yet, for a route that must take a place in a
/// budget between the two, so only the bodies that hold a place are parsed. The refusals are those
/// of `ApiJson`.
pub struct JsonBytes(Bytes);

impl<S: Send + Sync> FromRequest<S> for JsonBytes {
    type Rejection = Response;

    async fn from_request(request: Request, state: &S) -> Result<Self, Self::Rejection> {
        let is_json = request
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .map(|value| {
                value
                    .split(';')
                    .next()
                    .unwrap_or_default()
                    .trim()
                    .to_ascii_lowercase()
            })
            .is_some_and(|essence| {
                essence == "application/json"
                    || (essence.starts_with("application/") && essence.ends_with("+json"))
            });
        if !is_json {
            return Err(invalid_body(
                "Expected request with `Content-Type: application/json`".to_owned(),
            ));
        }
        let bytes = Bytes::from_request(request, state)
            .await
            .map_err(|rejection| {
                if rejection.status() == StatusCode::PAYLOAD_TOO_LARGE {
                    ApiError::PayloadTooLarge.into_response()
                } else {
                    invalid_body(rejection.body_text())
                }
            })?;
        Ok(Self(bytes))
    }
}

impl JsonBytes {
    pub(in crate::api) fn len(&self) -> usize {
        self.0.len()
    }

    pub fn parse<T: DeserializeOwned>(&self) -> Result<T, Response> {
        axum::Json::<T>::from_bytes(&self.0)
            .map(|axum::Json(body)| body)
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
