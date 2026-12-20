// What the tests of `pushOperations` and `pullChanges` share: the requests of a cashier device and
// an operation to push.

use axum::{
    body::Body,
    http::{Request, header},
};
use serde_json::{Value, json};

use super::{
    Reply,
    device::Till,
    fixture::{Fixture, id, ok},
    send,
};

pub const PUSH: &str = "/api/sync/push";
pub const PULL: &str = "/api/sync/pull";
pub const APP_HEADER: &str = "x-lumio-app";
// The device clock of every operation the tests make.
pub const NOW: &str = "2026-12-20T09:00:00.000Z";

// The results of a push, which must have answered 200.
pub fn results(reply: &Reply) -> &Vec<Value> {
    ok(reply)["results"].as_array().unwrap()
}

pub fn statuses(reply: &Reply) -> Vec<&str> {
    results(reply)
        .iter()
        .map(|result| result["status"].as_str().unwrap())
        .collect()
}

// The code and the field of the one error of a result.
pub fn error(result: &Value) -> (&str, &str) {
    let errors = result["errors"].as_array().unwrap();
    assert_eq!(errors.len(), 1, "{result}");
    (
        errors[0]["code"].as_str().unwrap(),
        errors[0]["field"].as_str().unwrap(),
    )
}

// A sync request with the device credential, and the app header when there is one.
pub fn sync_post(path: &str, access: &str, app: Option<&str>, body: String) -> Request<Body> {
    let mut builder = Request::post(path)
        .header(header::AUTHORIZATION, format!("Bearer {access}"))
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(app) = app {
        builder = builder.header(APP_HEADER, app);
    }
    builder.body(Body::from(body)).unwrap()
}

impl Till {
    pub fn body(&self, cursor: Option<&str>, limit: i64) -> Value {
        json!({
            "deviceEpoch": self.device.epoch,
            "clientVersion": "1.4.2",
            "cursor": cursor,
            "limit": limit,
        })
    }
}

pub fn push_body(till: &Till, operations: &[Value], pending: i64) -> Value {
    json!({
        "deviceEpoch": till.device.epoch,
        "clientVersion": "1.4.2",
        "operations": operations,
        "pendingOperationCount": pending,
    })
}

// A staff lock report that only a timed lock says, so it changes nothing but the log.
pub fn op(epoch: &str, sequence: i64, number: u32) -> Value {
    json!({
        "id": id(number),
        "createdEpoch": epoch,
        "sequence": sequence,
        "type": "staff_lock.report",
        "version": 1,
        "createdAt": NOW,
        "staffLockReport": {
            "id": id(number + 5000),
            "staffId": id(20),
            "event": "timed_lock",
            "failedAttempts": 3,
            "occurredAt": NOW,
        },
    })
}

impl Fixture {
    pub async fn push_with(&self, access: &str, app: Option<&str>, body: &Value) -> Reply {
        send(&self.app, sync_post(PUSH, access, app, body.to_string())).await
    }

    // For the cashier app on Android.
    pub async fn push(&self, till: &Till, operations: &[Value], pending: i64) -> Reply {
        self.push_with(
            &till.access,
            Some("cashier-android"),
            &push_body(till, operations, pending),
        )
        .await
    }

    pub async fn pull_with(&self, access: &str, app: Option<&str>, body: &Value) -> Reply {
        send(&self.app, sync_post(PULL, access, app, body.to_string())).await
    }

    // One page, for the cashier app on Android with the version in the body.
    pub async fn pull(&self, till: &Till, cursor: Option<&str>, limit: i64) -> Reply {
        self.pull_with(
            &till.access,
            Some("cashier-android"),
            &till.body(cursor, limit),
        )
        .await
    }
}

// What the outlet body of a full pull holds, for the till.
pub async fn outlet_body(f: &Fixture, till: &Till) -> Value {
    let reply = f.pull(till, None, 500).await;
    ok(&reply)["changes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|change| change["entity"] == "outlet")
        .unwrap()["outlet"]
        .clone()
}

// The changes after a cursor, and the cursor after them.
pub async fn outlet_changes(f: &Fixture, till: &Till, cursor: &str) -> (Vec<Value>, String) {
    let reply = f.pull(till, Some(cursor), 500).await;
    let result = ok(&reply);
    let changes = result["changes"].as_array().unwrap().clone();
    (changes, result["nextCursor"].as_str().unwrap().to_owned())
}

pub async fn first_cursor(f: &Fixture, till: &Till) -> String {
    let reply = f.pull(till, None, 500).await;
    ok(&reply)["nextCursor"].as_str().unwrap().to_owned()
}
