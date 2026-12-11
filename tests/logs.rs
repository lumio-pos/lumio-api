// Alone in its own test binary: tracing caches whether a callsite is enabled, so a test in
// another thread that logs first, with no subscriber, can hide these logs from the one set here.

use std::{
    io,
    sync::{Arc, Mutex},
};

use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use tower::ServiceExt;

mod common;

#[derive(Clone, Default)]
struct Logs(Arc<Mutex<Vec<u8>>>);

impl io::Write for Logs {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

// A path or query string can carry a secret, so request logs name only the matched route.
#[tokio::test]
async fn request_logs_name_the_route_not_the_path() {
    let logs = Logs::default();
    let writer = logs.clone();
    let subscriber = tracing_subscriber::fmt()
        .json()
        .with_max_level(tracing::Level::TRACE)
        .with_writer(move || writer.clone())
        .finish();
    let _default = tracing::subscriber::set_default(subscriber);

    let app = lumio_api::app(common::unreachable_database());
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

    let logs = String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
    assert!(logs.contains(r#""route":"<unmatched>""#), "{logs}");
    assert!(logs.contains(r#""request_id":"till-7-0042""#), "{logs}");
    assert!(!logs.contains("secret"), "{logs}");
    assert!(!logs.contains("/no/such"), "{logs}");
}
