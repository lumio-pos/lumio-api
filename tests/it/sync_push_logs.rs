use axum::http::StatusCode;
use serde_json::{Value, json};

use crate::common::{
    EMAIL, capture_logs,
    device::KEY_A,
    fixture::{Fixture, id, ok},
    sync::{op, statuses},
};

// The fields of every `ERROR` line with this alert.
fn alerts(text: &str, name: &str) -> Vec<Value> {
    text.lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|line| line["level"] == "ERROR" && line["fields"]["alert"] == name)
        .map(|mut line| line["fields"].take())
        .collect()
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
    operation["type"] = json!("refund.update");
    operation["saleCreate"] = json!({"note": "SECRET-MARKER"});
    ok(&f.push(&till, &[operation], 0).await);
    // An id applied twice goes through the savepoint and raises a database error that quotes the key.
    ok(&f.push(&till, &[op(&epoch, 2, 2)], 0).await);
    ok(&f.push(&till, &[op(&epoch, 3, 2)], 0).await);

    let text = logs.text();
    let alerts: Vec<&str> = text
        .lines()
        .filter(|line| line.contains(r#""alert":"sync_quarantine""#))
        .collect();
    assert_eq!(alerts.len(), 2, "{alerts:?}");
    assert!(alerts[0].contains(r#""code":"E-200002""#));
    assert!(alerts[0].contains(&format!(r#""op_id":"{}""#, id(1))));
    assert!(alerts[0].contains(r#""op_type":"refund.update""#));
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

// The operations are kept once, and Lumio staff get one line for a push whatever it holds.
#[tokio::test]
async fn a_repeated_operation_adds_no_row_and_no_alert() {
    let (logs, _default) = capture_logs();
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 1, "Kedai 1").await;
    let till = f.till(&owner, 1, &KEY_A).await;
    let epoch = till.device.epoch.clone();
    ok(&f.push(&till, &[op(&epoch, 1, 1)], 0).await);

    // Two of no enrolment of the till, and another content for a sequence that is taken.
    let batch = [
        op(&id(77), 1, 2),
        op("not an epoch", 1, 3),
        op(&epoch, 1, 4),
    ];
    for _ in 0..3 {
        let reply = f.push(&till, &batch, 0).await;
        assert_eq!(statuses(&reply), ["quarantined"; 3]);
    }
    assert_eq!(f.count("sync_quarantine").await, 3);
    let alerts = alerts(&logs.text(), "sync_quarantine");
    assert_eq!(alerts.len(), 1, "{alerts:?}");
    assert_eq!(alerts[0]["count"], 3);
    assert_eq!(alerts[0]["codes"], "E-200003,E-200004");
    assert_eq!(alerts[0]["op_id"], id(2));

    // The same id with other content is another operation.
    let mut changed = batch[0].clone();
    changed["staffLockReport"]["failedAttempts"] = json!(4);
    ok(&f.push(&till, &[changed], 0).await);
    assert_eq!(f.count("sync_quarantine").await, 4);
}

#[tokio::test]
async fn a_spent_quarantine_budget_alerts_once_and_not_at_each_retry() {
    let (logs, _default) = capture_logs();
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 1, "Kedai 1").await;
    let till = f.till(&owner, 1, &KEY_A).await;
    f.fill_quarantine(&till).await;

    ok(&f.push(&till, &[op(&id(77), 1, 1)], 0).await);
    for _ in 0..2 {
        let reply = f.push(&till, &[op(&id(77), 2, 2)], 0).await;
        assert_eq!(reply.status, StatusCode::TOO_MANY_REQUESTS);
    }
    // The one that was taken is in the quarantine already, so it needs no room.
    let rows = f.count("sync_quarantine").await;
    let reply = f.push(&till, &[op(&id(77), 1, 1)], 0).await;
    assert_eq!(statuses(&reply), ["quarantined"]);
    assert_eq!(f.count("sync_quarantine").await, rows);
    let text = logs.text();
    assert_eq!(alerts(&text, "sync_quarantine_budget").len(), 1);
    let errors = text
        .lines()
        .filter(|line| line.contains(r#""level":"ERROR""#))
        .count();
    // The other is the alert of the operation that was taken.
    assert_eq!(errors, 2, "{text}");
}
