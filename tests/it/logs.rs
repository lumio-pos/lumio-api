use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use tower::ServiceExt;

use crate::common::{app, capture_logs, unreachable_database};

// A path or query string can carry a secret, so request logs name only the matched route.
#[tokio::test]
async fn request_logs_name_the_route_not_the_path() {
    let (logs, _guard) = capture_logs();

    let app = app(unreachable_database());
    let response = app
        .oneshot(
            Request::get("/no/such/route?token=secret")
                .header("x-request-id", "till-7-0042")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);

    let logs = logs.text();
    assert!(logs.contains(r#""route":"<unmatched>""#), "{logs}");
    assert!(logs.contains(r#""request_id":"till-7-0042""#), "{logs}");
    assert!(!logs.contains("secret"), "{logs}");
    assert!(!logs.contains("/no/such"), "{logs}");
}
