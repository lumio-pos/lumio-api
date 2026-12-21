// Alone in its own test binary: tracing caches whether a callsite is enabled, so a test in
// another thread that logs first, with no subscriber, can hide these logs from the one set here.

use axum::{
    body::Body,
    http::{Request, header},
};
use serde_json::{Value, json};

mod common;
use common::{
    capture_logs,
    fixture::{id, ok},
    holds_token, send,
    sync::{sync_post, till_shop},
};

const PIN: &str = "482916";
const WRONG: &str = "135792";

fn refund(staff: &str, pin: Value) -> Value {
    json!({
        "id": id(8001),
        "staffId": staff,
        "staffPin": pin,
        "reason": "customer_returned",
        "note": null,
        "lines": [{"saleLineId": id(5001), "quantity": 1, "stockAction": "return_to_stock"}],
        "tenderId": id(6001),
        "referenceNumber": null,
        "shiftId": null,
    })
}

// The PIN of a refund reaches the service in a body, so no request log, error log or body
// rejection may print it, whether it is right, wrong, of the wrong type or not even JSON.
#[tokio::test]
async fn no_log_line_holds_the_pin_of_a_refund() {
    let (logs, _default) = capture_logs();
    let (mut f, owner, till, ctx) = till_shop(&["Kedai 1"]).await;
    let path = format!("/api/staff/{}/pin", ctx.staff);
    ok(&f.put(&path, &owner, &json!({"pin": PIN})).await);
    let verifier: String = f
        .scalar(&format!(
            "select pin_verifier from staff where id = '{}'",
            ctx.staff
        ))
        .await;
    let refunds = format!("/api/sales/{}/refunds", id(4001));

    for body in [
        refund(&ctx.staff, json!(PIN)),
        refund(&ctx.staff, json!(WRONG)),
        refund(&ctx.staff, json!(482_916)),
        refund(&ctx.staff, json!("48291")),
    ] {
        send(
            &f.app,
            sync_post(&refunds, &till.access, None, body.to_string()),
        )
        .await;
    }
    let not_json = Request::builder()
        .method("POST")
        .uri(&refunds)
        .header(header::AUTHORIZATION, format!("Bearer {}", till.access))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(format!(
            r#"{{"staffId": "{}", "staffPin": "{PIN}""#,
            ctx.staff
        )))
        .unwrap();
    send(&f.app, not_json).await;

    let text = logs.text();
    assert!(text.contains("/api/sales/{saleId}/refunds"), "{text}");
    for secret in [PIN, WRONG, "48291"] {
        assert!(!holds_token(&text, secret), "a log line holds {secret}");
    }
    for secret in [verifier.as_str(), "pbkdf2"] {
        assert!(!text.contains(secret), "a log line holds {secret}");
    }
}
