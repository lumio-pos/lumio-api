use axum::{
    extract::{FromRequestParts, Query},
    http::request::Parts,
    response::Response,
};
use serde::de::DeserializeOwned;

use super::error::{ROOT_FIELD, invalid_query};

/// A query string that answers a bad one with the shared `E-100008` error body, not with axum's
/// plain text rejection. A query that cannot be read as a whole is on `_root`, as a body is: the
/// message names the parameter, but a missing one has no name to read from it.
pub(super) struct ApiQuery<T>(pub(super) T);

impl<S, T> FromRequestParts<S> for ApiQuery<T>
where
    S: Send + Sync,
    T: DeserializeOwned,
{
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Response> {
        Query::<T>::from_request_parts(parts, state)
            .await
            .map(|Query(query)| Self(query))
            .map_err(|rejection| invalid_query(ROOT_FIELD, rejection.body_text()))
    }
}
