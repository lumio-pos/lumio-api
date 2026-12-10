use axum::http::StatusCode;

#[utoipa::path(
    get,
    path = "/health/live",
    operation_id = "getLiveness",
    tag = super::HEALTH_TAG,
    summary = "Check that the process is up",
    description = "Answers 204 with no body while the process accepts HTTP requests. It checks no dependency, so a failure means the process itself is down or stuck.",
    responses(
        (status = NO_CONTENT, description = "The process is up."),
    ),
)]
pub(super) async fn liveness() -> StatusCode {
    StatusCode::NO_CONTENT
}
