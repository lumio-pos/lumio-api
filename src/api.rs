mod error;
mod health;

use axum::{Router, routing::get};

use error::ApiError;

pub fn app() -> Router {
    Router::new()
        .route("/health/live", get(health::liveness))
        .method_not_allowed_fallback(|| async { ApiError::MethodNotAllowed })
        .fallback(|| async { ApiError::NotFound })
}
