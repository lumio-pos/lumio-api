use std::time::Duration;

use axum::{Json, extract::State};
use utoipa::{
    ToResponse,
    openapi::{RefOr, Response},
};

use super::{
    envelope::EmptySuccessBody,
    error::{ApiError, error_response},
};
use crate::db::Database;

// A pooled ping that times out cannot say why, so it gets 1 s and one direct connection gets the
// other second to find the cause for the log. The route answers within 2 s.
const PING_TIMEOUT: Duration = Duration::from_secs(1);
const CAUSE_TIMEOUT: Duration = Duration::from_secs(1);

#[utoipa::path(
    get,
    path = "/health/live",
    operation_id = "getLiveness",
    tag = super::HEALTH_TAG,
    summary = "Check that the process is up",
    description = "Succeeds while the process accepts HTTP requests. It checks no dependency, so a failure means the process itself is down or stuck.",
    responses(
        (status = OK, description = "The process is up.", body = EmptySuccessBody, example = EmptySuccessBody::ok),
    ),
)]
pub(super) async fn liveness() -> Json<EmptySuccessBody> {
    Json(EmptySuccessBody::ok())
}

#[utoipa::path(
    get,
    path = "/health/ready",
    operation_id = "getReadiness",
    tag = super::HEALTH_TAG,
    summary = "Check that the service can reach its database",
    description = "Takes a connection from the shared database pool and waits for PostgreSQL to answer, at most 1 second in all, including the wait for a free pooled connection. Answers 200 when PostgreSQL answered in time. Otherwise it answers 503 with the code `E-100004`, within 2 seconds, for one of four causes: PostgreSQL refused the connection or could not be reached, no pooled connection was free, PostgreSQL did not answer in time, or the configured database role can bypass row-level security. It reads no table and needs no tenant. The cause of a 503 is logged, never returned.",
    responses(
        (status = OK, description = "PostgreSQL answered within 1 second.", body = EmptySuccessBody, example = EmptySuccessBody::ok),
        (status = SERVICE_UNAVAILABLE, response = inline(DatabaseUnavailable)),
    ),
)]
pub(super) async fn readiness(
    State(database): State<Database>,
) -> Result<Json<EmptySuccessBody>, ApiError> {
    match tokio::time::timeout(PING_TIMEOUT, database.ping()).await {
        Ok(Ok(())) => return Ok(Json(EmptySuccessBody::ok())),
        Ok(Err(error)) => tracing::warn!(%error, "database readiness check failed"),
        Err(_) => match tokio::time::timeout(CAUSE_TIMEOUT, database.connect_once()).await {
            Ok(None) => tracing::warn!(
                "database readiness check failed: no answer within 1 s, another request is checking why"
            ),
            Ok(Some(Err(error))) => tracing::warn!(%error, "database readiness check failed"),
            Ok(Some(Ok(()))) => tracing::warn!(
                "database readiness check failed: no free pooled connection within 1 s"
            ),
            Err(_) => tracing::warn!(
                "database readiness check failed: PostgreSQL did not answer within 2 s"
            ),
        },
    }
    Err(ApiError::DatabaseUnavailable)
}

// Documents the readiness 503 with the body the handler really sends.
struct DatabaseUnavailable;

impl<'r> ToResponse<'r> for DatabaseUnavailable {
    fn response() -> (&'r str, RefOr<Response>) {
        let response = error_response(
            ApiError::DatabaseUnavailable,
            "PostgreSQL could not be reached, within 1 second no pooled connection was free or PostgreSQL did not answer, or the configured database role can bypass row-level security.",
        );
        ("DatabaseUnavailable", RefOr::T(response.build()))
    }
}
