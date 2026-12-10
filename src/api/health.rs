use axum::http::StatusCode;

pub(super) async fn liveness() -> StatusCode {
    StatusCode::NO_CONTENT
}
