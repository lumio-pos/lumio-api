use std::time::Duration;

use axum::{
    body::Bytes,
    extract::{FromRequest, Request, rejection::JsonRejection},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::de::DeserializeOwned;
use tokio::time::timeout;

use super::error::{ApiError, invalid_body};

// A request that waits for its body holds a file descriptor, and about 1,000 of them leave none for
// a new connection or for the database. Caddy gives a body 2 minutes, for the uploads and pushes.
const BODY_DEADLINE: Duration = Duration::from_secs(30);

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
        read_within(BODY_DEADLINE, request, state).await.map(Self)
    }
}

async fn read_within<S, T>(deadline: Duration, request: Request, state: &S) -> Result<T, Response>
where
    S: Send + Sync,
    T: DeserializeOwned,
{
    timeout(deadline, axum::Json::<T>::from_request(request, state))
        .await
        .map_err(|_| invalid_body("The request body took too long to arrive.".to_owned()))?
        .map(|axum::Json(body)| body)
        .map_err(reject)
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

#[cfg(test)]
mod tests {
    use axum::body::{Body, to_bytes};
    use serde_json::{Value, json};

    use super::*;

    #[tokio::test]
    async fn a_body_that_does_not_arrive_in_time_answers_400() {
        let request = Request::post("/")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from_stream(tokio_stream::pending::<
                Result<Bytes, std::io::Error>,
            >()))
            .unwrap();
        let read = read_within::<_, Value>(Duration::from_millis(20), request, &());
        let response = timeout(Duration::from_secs(10), read)
            .await
            .expect("the read ends at its deadline")
            .unwrap_err();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let body: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(body["errors"][0]["code"], json!("E-100005"));
        assert_eq!(body["errors"][0]["field"], json!("_root"));
    }
}
