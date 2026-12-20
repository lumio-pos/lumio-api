// Alone in its own test binary: tracing caches whether a callsite is enabled, so a test in
// another thread that logs first, with no subscriber, can hide these logs from the one set here.

use serde_json::json;

mod common;
use common::{
    EMAIL, capture_logs,
    device::KEY_A,
    fixture::{Fixture, id, ok},
    sync::op,
};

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
    operation["type"] = json!("refund.create");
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
    assert!(alerts[0].contains(r#""op_type":"refund.create""#));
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
