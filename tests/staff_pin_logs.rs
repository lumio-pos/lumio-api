// Alone in its own test binary: tracing caches whether a callsite is enabled, so a test in
// another thread that logs first, with no subscriber, can hide these logs from the one set here.

use axum::{
    body::Body,
    http::{Method, Request, header},
};
use serde_json::json;

mod common;
use common::{
    EMAIL, capture_logs,
    fixture::{Fixture, created, id, ok},
    send,
};

const PIN: &str = "482916";
const PATH: &str = "/api/staff/0196a3f0-7b3c-7d2e-9c1a-000000000001/pin";

// The PIN reaches the service in a body, so no request log, error log or body rejection may print
// it, whether the request works, is refused for the PIN, or is not even JSON.
#[tokio::test]
async fn no_log_line_holds_a_pin_or_its_verifier() {
    let (logs, _default) = capture_logs();
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    let cashier = f.role_id("Cashier").await;
    created(
        &f.post(
            "/api/staff",
            &owner,
            &json!({
                "id": id(1),
                "name": "Agus",
                "roleId": cashier,
                "hasAllOutlets": true,
                "outletIds": [],
            }),
        )
        .await,
    );

    ok(&f.put(PATH, &owner, &json!({"pin": PIN})).await);
    f.put(PATH, &owner, &json!({"pin": "135790"})).await;
    f.put(PATH, &owner, &json!({"pin": "48291"})).await;
    f.put(PATH, &owner, &json!({"pin": 482916})).await;
    let not_json = Request::builder()
        .method(Method::PUT)
        .uri(PATH)
        .header(header::COOKIE, &owner.cookie)
        .header("x-csrf-token", &owner.csrf)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(format!(r#"{{"pin": "{PIN}""#)))
        .unwrap();
    send(&f.app, not_json).await;

    let verifier: String = f
        .scalar("select pin_verifier from staff where name = 'Agus'")
        .await;
    let text = logs.text();
    assert!(text.contains("/api/staff/{staffId}/pin"), "{text}");
    for secret in [PIN, "135790", verifier.as_str(), "pbkdf2"] {
        assert!(!text.contains(secret), "a log line holds {secret}");
    }
}
