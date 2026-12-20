// Alone in its own test binary: tracing caches whether a callsite is enabled, so a test in
// another thread that logs first, with no subscriber, can hide these logs from the one set here.

use axum::{
    body::Body,
    http::{Request, header},
};
use serde_json::{Value, json};

mod common;
use common::{
    EMAIL, Reply, capture_logs,
    device::{KEY_A, Till},
    fixture::{Fixture, id, ok},
    send,
};

async fn push(f: &Fixture, till: &Till, operations: &[Value], pending: i64) -> Reply {
    let body = json!({
        "deviceEpoch": till.device.epoch,
        "clientVersion": "1.4.2",
        "operations": operations,
        "pendingOperationCount": pending,
    });
    let request = Request::post("/api/sync/push")
        .header(header::AUTHORIZATION, format!("Bearer {}", till.access))
        .header(header::CONTENT_TYPE, "application/json")
        .header("x-lumio-app", "cashier-android")
        .body(Body::from(body.to_string()))
        .unwrap();
    send(&f.app, request).await
}

fn op(epoch: &str, sequence: i64, number: u32) -> Value {
    json!({
        "id": id(number),
        "createdEpoch": epoch,
        "sequence": sequence,
        "type": "staff_lock.report",
        "version": 1,
        "createdAt": "2026-12-20T09:00:00.000Z",
        "staffLockReport": {
            "id": id(number + 5000),
            "staffId": id(20),
            "event": "timed_lock",
            "failedAttempts": 3,
            "occurredAt": "2026-12-20T09:00:00.000Z",
        },
    })
}

// A quarantined operation raises an alert with its ids and its reason. The payload and the text
// of a database error never reach the log, since a device chose them.
#[tokio::test]
async fn the_alert_names_the_operation_and_never_holds_its_payload() {
    let (logs, _default) = capture_logs();
    let f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 1, "Kedai 1").await;
    let till = f.till(&owner, 1, &KEY_A).await;
    let epoch = till.device.epoch.clone();
    let mut operation = op(&epoch, 1, 1);
    operation["type"] = json!("sale.create");
    operation["saleCreate"] = json!({"note": "SECRET-MARKER"});
    ok(&push(&f, &till, &[operation], 0).await);
    // An id applied twice goes through the savepoint and raises a database error that quotes the key.
    ok(&push(&f, &till, &[op(&epoch, 2, 2)], 0).await);
    ok(&push(&f, &till, &[op(&epoch, 3, 2)], 0).await);

    let text = logs.text();
    let alerts: Vec<&str> = text
        .lines()
        .filter(|line| line.contains(r#""alert":"sync_quarantine""#))
        .collect();
    assert_eq!(alerts.len(), 2, "{alerts:?}");
    assert!(alerts[0].contains(r#""code":"E-200002""#));
    assert!(alerts[0].contains(&format!(r#""op_id":"{}""#, id(1))));
    assert!(alerts[0].contains(r#""op_type":"sale.create""#));
    assert!(alerts[1].contains(r#""code":"E-200004""#));
    assert!(alerts[1].contains(r#""sqlstate":"23505""#));
    assert!(
        alerts
            .iter()
            .all(|line| line.contains(r#""level":"ERROR""#))
    );
    assert!(!text.contains("SECRET-MARKER"));
    // The key of the index is in the database error and not in the alert.
    assert!(!text.contains("already exists"));
}
