use axum::{
    extract::{FromRequest, Request},
    response::Response,
};
use serde::de::DeserializeOwned;

use super::error::invalid_body;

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
            .map_err(|rejection| invalid_body(rejection.body_text()))
    }
}
