// `pushOperations`: what a cashier device uploads, and the acknowledgement that keeps a retry, a
// replay and a gap from losing or doubling an operation.

use std::time::Duration;

use axum::{
    body::Body,
    http::{Request, StatusCode, header},
};
use serde_json::{Value, json};

mod common;
use common::{
    EMAIL, Reply, SignedIn, assert_error, assert_not_signed_in,
    device::{KEY_A, KEY_B, Till, revoke_path},
    fixture::{Fixture, commit_later, id, ok},
    send, sign_up,
};

const PUSH: &str = "/api/sync/push";
const OTHER_EMAIL: &str = "budi@kopibudi.example";
const APP_HEADER: &str = "x-lumio-app";
const NOW: &str = "2026-12-20T09:00:00.000Z";
const BODY_LIMIT: usize = 1024 * 1024;

impl Fixture {
    async fn push_with(&self, access: &str, app: Option<&str>, body: &Value) -> Reply {
        send(&self.app, push_request(access, app, body.to_string())).await
    }

    // For the cashier app on Android.
    async fn push(&self, till: &Till, operations: &[Value], pending: i64) -> Reply {
        self.push_with(
            &till.access,
            Some("cashier-android"),
            &body(till, operations, pending),
        )
        .await
    }

    async fn contact_at(&mut self, device: &str, interval: &str) {
        self.run(&format!(
            "update device set last_contact_at = now() - interval '{interval}' where id = '{device}'"
        ))
        .await;
    }

    async fn drained_at(&mut self, device: &str) -> Option<String> {
        self.scalar(&format!(
            "select drained_at::text from device where id = '{device}'"
        ))
        .await
    }

    async fn last_sync_at(&mut self, device: &str) -> Option<String> {
        self.scalar(&format!(
            "select last_sync_at::text from device where id = '{device}'"
        ))
        .await
    }

    async fn stored(&mut self, table: &str, epoch: &str) -> i64 {
        self.scalar(&format!(
            "select count(*) from {table} where created_epoch::text = '{epoch}'"
        ))
        .await
    }
}

fn push_request(access: &str, app: Option<&str>, body: String) -> Request<Body> {
    let mut builder = Request::post(PUSH)
        .header(header::AUTHORIZATION, format!("Bearer {access}"))
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(app) = app {
        builder = builder.header(APP_HEADER, app);
    }
    builder.body(Body::from(body)).unwrap()
}

fn body(till: &Till, operations: &[Value], pending: i64) -> Value {
    json!({
        "deviceEpoch": till.device.epoch,
        "clientVersion": "1.4.2",
        "operations": operations,
        "pendingOperationCount": pending,
    })
}

// A staff lock report that only a timed lock says, so it changes nothing but the log.
fn op(epoch: &str, sequence: i64, number: u32) -> Value {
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

fn results(reply: &Reply) -> &Vec<Value> {
    ok(reply)["results"].as_array().unwrap()
}

fn statuses(reply: &Reply) -> Vec<&str> {
    results(reply)
        .iter()
        .map(|result| result["status"].as_str().unwrap())
        .collect()
}

fn acked(reply: &Reply) -> i64 {
    ok(reply)["lastAckedSequence"].as_i64().unwrap()
}

// The code and the field of the one error of a result.
fn error(result: &Value) -> (&str, &str) {
    let errors = result["errors"].as_array().unwrap();
    assert_eq!(errors.len(), 1, "{result}");
    (
        errors[0]["code"].as_str().unwrap(),
        errors[0]["field"].as_str().unwrap(),
    )
}

struct Shop {
    f: Fixture,
    owner: SignedIn,
    till: Till,
}

// Two outlets and a till in the first.
async fn shop() -> Shop {
    let f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 1, "Kedai 1").await;
    f.add_outlet(&owner, 2, "Kedai 2").await;
    let till = f.till(&owner, 1, &KEY_A).await;
    Shop { f, owner, till }
}

// ---- The request and the device ------------------------------------------------------------

#[tokio::test]
async fn an_empty_batch_is_contact_and_a_sync_when_nothing_is_pending() {
    let mut s = shop().await;
    let device = s.till.device.device.clone();
    s.f.contact_at(&device, "2 hours").await;
    let silent = s.f.last_contact(&device).await;

    // Something is still unsent, so it is contact and no sync.
    let reply = s.f.push(&s.till, &[], 3).await;
    let result = ok(&reply);
    assert_eq!(result["results"], json!([]));
    assert_eq!(result["lastAckedSequence"], 0);
    assert_eq!(result["deviceState"]["status"], "active");
    assert!(result["serverTime"].is_string());
    let contact = s.f.last_contact(&device).await;
    assert_ne!(contact, silent);
    assert_eq!(s.f.last_sync_at(&device).await, None);

    // A second call within the minute writes no contact, and an empty outbox is a sync.
    ok(&s.f.push(&s.till, &[], 0).await);
    assert_eq!(s.f.last_contact(&device).await, contact);
    assert!(s.f.last_sync_at(&device).await.is_some());
    // The lock is 7 days after the contact the call left.
    let state = &result["deviceState"];
    let gap: f64 =
        s.f.scalar(&format!(
            "select extract(epoch from '{}'::timestamptz - last_contact_at)::float8
             from device where id = '{device}'",
            state["offlineLockAt"].as_str().unwrap()
        ))
        .await;
    assert!((gap - 7.0 * 86_400.0).abs() < 1.0, "{gap}");
}

#[tokio::test]
async fn a_push_works_for_a_locked_device_and_a_read_only_tenant() {
    let mut s = shop().await;
    let device = s.till.device.device.clone();
    s.f.contact_at(&device, "8 days").await;
    s.f.run("update subscription set trial_ends_at = now() - interval '8 days'")
        .await;
    let reply =
        s.f.push(&s.till, &[op(&s.till.device.epoch, 1, 1)], 0)
            .await;
    assert_eq!(statuses(&reply), ["applied"]);
    let state = &ok(&reply)["deviceState"];
    assert_eq!(state["deviceSellingAllowed"], false);
    assert_eq!(state["subscription"]["state"], "read_only");
}

#[tokio::test]
async fn a_revoked_device_pushes_until_it_confirms_an_empty_outbox() {
    let mut s = shop().await;
    let device = s.till.device.device.clone();
    let epoch = s.till.device.epoch.clone();
    ok(&s.f.post(&revoke_path(&device), &s.owner, &json!({})).await);

    // It may push, and it is told it is revoked. Operations with something pending, or an empty
    // batch with something pending, are not the confirmation.
    let reply = s.f.push(&s.till, &[op(&epoch, 1, 1)], 0).await;
    assert_eq!(statuses(&reply), ["applied"]);
    assert_eq!(ok(&reply)["deviceState"]["status"], "revoked");
    assert_eq!(ok(&reply)["deviceState"]["deviceSellingAllowed"], false);
    let reply = s.f.push(&s.till, &[], 2).await;
    assert_eq!(ok(&reply)["deviceState"]["status"], "revoked");
    assert_eq!(s.f.drained_at(&device).await, None);

    // The empty batch of an empty outbox ends it: that answer is still 200, and the next call is
    // refused, with the token that has not expired.
    let reply = s.f.push(&s.till, &[], 0).await;
    assert_eq!(ok(&reply)["deviceState"]["status"], "revoked");
    assert!(s.f.drained_at(&device).await.is_some());
    let reply = s.f.push(&s.till, &[], 0).await;
    assert_error(&reply, StatusCode::FORBIDDEN, "E-170005", "_root");
    // The refresh is refused with it.
    let refreshed = s.f.refresh_with(&KEY_A, &s.till.device).await;
    assert_error(&refreshed, StatusCode::FORBIDDEN, "E-170005", "_root");
}

#[tokio::test]
async fn a_revoked_device_is_refused_when_the_week_after_the_revoke_is_over() {
    let mut s = shop().await;
    let device = s.till.device.device.clone();
    ok(&s.f.post(&revoke_path(&device), &s.owner, &json!({})).await);
    s.f.run(&format!(
        "update device set revoked_at = now() - interval '6 days 23 hours' where id = '{device}'"
    ))
    .await;
    ok(&s.f.push(&s.till, &[], 5).await);
    s.f.run(&format!(
        "update device set revoked_at = now() - interval '7 days' where id = '{device}'"
    ))
    .await;
    let reply = s.f.push(&s.till, &[], 5).await;
    assert_error(&reply, StatusCode::FORBIDDEN, "E-170005", "_root");
}

#[tokio::test]
async fn a_stale_epoch_is_a_409_and_nothing_is_written() {
    let mut s = shop().await;
    let device = s.till.device.device.clone();
    s.f.contact_at(&device, "2 hours").await;
    let contact = s.f.last_contact(&device).await;
    let epoch = s.till.device.epoch.clone();

    for stale in [
        id(99),
        "not a uuid".to_owned(),
        epoch.to_uppercase(),
        "x".repeat(64),
    ] {
        let mut request = body(&s.till, &[op(&epoch, 1, 1)], 0);
        request["deviceEpoch"] = json!(stale);
        let reply =
            s.f.push_with(&s.till.access, Some("cashier-android"), &request)
                .await;
        assert_error(&reply, StatusCode::CONFLICT, "E-200001", "_root");
    }
    assert_eq!(s.f.last_contact(&device).await, contact);
    assert_eq!(s.f.count("sync_operation").await, 0);
    assert_eq!(s.f.count("sync_quarantine").await, 0);
}

#[tokio::test]
async fn an_enrolment_ends_the_token_of_the_old_one() {
    let s = shop().await;
    let device = s.till.device.device.clone();
    let code = s.f.code(&s.owner, 1, Some(&device)).await;
    let enrolled = s.f.enrol(&code, &KEY_A, Some(&device)).await;
    let new_epoch = common::fixture::created(&enrolled)["deviceEpoch"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ne!(new_epoch, s.till.device.epoch);
    assert_not_signed_in(&s.f.push(&s.till, &[], 0).await);
}

#[tokio::test]
async fn a_push_without_a_device_credential_gets_401() {
    let s = shop().await;
    let request = body(&s.till, &[], 0);
    for access in ["0".repeat(64), "abc".to_owned()] {
        let reply =
            s.f.push_with(&access, Some("cashier-android"), &request)
                .await;
        assert_not_signed_in(&reply);
    }
    let anonymous = Request::post(PUSH)
        .header(header::CONTENT_TYPE, "application/json")
        .header(APP_HEADER, "cashier-android")
        .body(Body::from(request.to_string()))
        .unwrap();
    assert_not_signed_in(&send(&s.f.app, anonymous).await);
    // The owner's session is no device credential.
    let session = Request::post(PUSH)
        .header(header::COOKIE, &s.owner.cookie)
        .header("x-csrf-token", &s.owner.csrf)
        .header(header::CONTENT_TYPE, "application/json")
        .header(APP_HEADER, "cashier-android")
        .body(Body::from(request.to_string()))
        .unwrap();
    assert_not_signed_in(&send(&s.f.app, session).await);
}

// A request that breaks a rule fails whole and writes no contact and no operation.
#[tokio::test]
async fn a_request_that_breaks_a_rule_is_refused_with_the_field() {
    let mut s = shop().await;
    let device = s.till.device.device.clone();
    s.f.contact_at(&device, "2 hours").await;
    let contact = s.f.last_contact(&device).await;
    let epoch = s.till.device.epoch.clone();
    let android = Some("cashier-android");

    let refuse = async |change: &dyn Fn(&mut Value), app: Option<&str>, field: &str| {
        let mut request = body(&s.till, &[op(&epoch, 1, 1), op(&epoch, 2, 2)], 0);
        change(&mut request);
        let reply = s.f.push_with(&s.till.access, app, &request).await;
        assert_error(&reply, StatusCode::BAD_REQUEST, "E-100005", field);
    };
    let refuse_app = async |app: Option<&str>| {
        let request = body(&s.till, &[], 0);
        let reply = s.f.push_with(&s.till.access, app, &request).await;
        assert_error(&reply, StatusCode::BAD_REQUEST, "E-100008", "x-lumio-app");
    };

    refuse(
        &|b| b["pendingOperationCount"] = json!(-1),
        android,
        "pendingOperationCount",
    )
    .await;
    refuse(
        &|b| b["clientVersion"] = json!("1.2.3-beta"),
        android,
        "clientVersion",
    )
    .await;
    refuse(&|b| b["deviceEpoch"] = json!(""), android, "deviceEpoch").await;
    refuse(
        &|b| b["deviceEpoch"] = json!("a".repeat(65)),
        android,
        "deviceEpoch",
    )
    .await;
    // More than 50 operations.
    refuse(
        &|b| {
            let many: Vec<Value> = (1..=51).map(|n| op(&epoch, n, n as u32)).collect();
            b["operations"] = json!(many);
        },
        android,
        "operations",
    )
    .await;
    // The envelope of one operation: the field says which.
    refuse(
        &|b| b["operations"][1]["id"] = json!("nope"),
        android,
        "operations.1.id",
    )
    .await;
    refuse(
        &|b| b["operations"][0]["id"] = json!(null),
        android,
        "operations.0",
    )
    .await;
    refuse(
        &|b| b["operations"][1]["sequence"] = json!(0),
        android,
        "operations.1.sequence",
    )
    .await;
    refuse(
        &|b| b["operations"][1]["sequence"] = json!(1),
        android,
        "operations.1.sequence",
    )
    .await;
    refuse(
        &|b| b["operations"][1]["sequence"] = json!("2"),
        android,
        "operations.1",
    )
    .await;
    refuse(
        &|b| b["operations"][1]["id"] = json!(id(1)),
        android,
        "operations.1.id",
    )
    .await;
    refuse(
        &|b| b["operations"][0]["createdEpoch"] = json!(""),
        android,
        "operations.0.createdEpoch",
    )
    .await;
    refuse(
        &|b| b["operations"][0]["createdEpoch"] = json!("a".repeat(65)),
        android,
        "operations.0.createdEpoch",
    )
    .await;
    refuse(
        &|b| b["operations"][0]["createdEpoch"] = json!("a\u{0}b"),
        android,
        "operations.0.createdEpoch",
    )
    .await;
    refuse(
        &|b| b["operations"][0] = json!("text"),
        android,
        "operations.0",
    )
    .await;
    refuse_app(None).await;
    refuse_app(Some("owner-android")).await;
    refuse_app(Some("Cashier-Android")).await;

    // A body of the wrong shape.
    for wrong in [
        json!({}),
        json!({"deviceEpoch": epoch, "clientVersion": "1.0", "operations": {}, "pendingOperationCount": 0}),
        json!({"deviceEpoch": epoch, "clientVersion": "1.0", "operations": [], "pendingOperationCount": "0"}),
        json!({"deviceEpoch": epoch, "clientVersion": "1.0", "operations": []}),
    ] {
        let reply = s.f.push_with(&s.till.access, android, &wrong).await;
        assert_error(&reply, StatusCode::BAD_REQUEST, "E-100005", "_root");
    }

    assert_eq!(s.f.last_contact(&device).await, contact);
    assert_eq!(s.f.count("sync_operation").await, 0);
    assert_eq!(s.f.count("sync_quarantine").await, 0);
}

// The limit is on the body, so a body at the limit passes and one byte more is refused before it
// is read, with no contact.
#[tokio::test]
async fn a_body_over_one_mebibyte_gets_413() {
    let mut s = shop().await;
    let device = s.till.device.device.clone();
    s.f.contact_at(&device, "2 hours").await;
    let contact = s.f.last_contact(&device).await;
    let mut request = body(&s.till, &[], 0);
    request["padding"] = json!("");
    let base = request.to_string().len();
    let mut padded = |length: usize| {
        request["padding"] = json!("a".repeat(length - base));
        request.to_string()
    };
    let at_limit = padded(BODY_LIMIT);
    assert_eq!(at_limit.len(), BODY_LIMIT);

    let over = padded(BODY_LIMIT + 1);
    assert_eq!(over.len(), BODY_LIMIT + 1);
    let reply = send(
        &s.f.app,
        push_request(&s.till.access, Some("cashier-android"), over),
    )
    .await;
    assert_error(&reply, StatusCode::PAYLOAD_TOO_LARGE, "E-100006", "_root");
    assert_eq!(s.f.last_contact(&device).await, contact);

    let reply = send(
        &s.f.app,
        push_request(&s.till.access, Some("cashier-android"), at_limit),
    )
    .await;
    ok(&reply);
    assert_ne!(s.f.last_contact(&device).await, contact);
}

// ---- The budget ---------------------------------------------------------------------------

#[tokio::test]
async fn a_second_push_of_one_device_in_flight_gets_429_and_the_first_still_runs() {
    let mut s = shop().await;
    let device = s.till.device.device.clone();
    let epoch = s.till.device.epoch.clone();
    let first = body(&s.till, &[op(&epoch, 1, 1)], 0);
    let request = push_request(&s.till.access, Some("cashier-android"), first.to_string());
    // The first push waits for the lock of the device row, which this connection holds.
    let mut held =
        s.f.hold(&format!(
            "select 1 from device where id = '{device}' for update"
        ))
        .await;
    let app = s.f.app.clone();
    let running = tokio::spawn(async move { send(&app, request).await });
    tokio::time::sleep(Duration::from_millis(300)).await;

    let second = s.f.push(&s.till, &[op(&epoch, 2, 2)], 0).await;
    assert_error(&second, StatusCode::TOO_MANY_REQUESTS, "E-100007", "_root");
    assert_eq!(second.headers["retry-after"], "2");
    assert_eq!(second.body["meta"]["retryAfterSeconds"], 2);
    // Nothing of the refused push was read or stored.
    assert_eq!(s.f.count("sync_operation").await, 0);

    commit_later(&mut held).await;
    let first = running.await.unwrap();
    assert_eq!(statuses(&first), ["applied"]);
    // The place is free again.
    let third = s.f.push(&s.till, &[op(&epoch, 2, 2)], 0).await;
    assert_eq!(statuses(&third), ["applied"]);
}

#[tokio::test]
async fn two_pushes_run_at_once_and_a_third_device_is_refused_and_still_counts_as_contact() {
    let mut s = shop().await;
    let second = s.f.till(&s.owner, 1, &KEY_A).await;
    let third = s.f.till(&s.owner, 1, &KEY_B).await;
    let mut holds = Vec::new();
    let mut running = Vec::new();
    for (till, number) in [(&s.till, 1), (&second, 2)] {
        holds.push(
            s.f.hold(&format!(
                "select 1 from device where id = '{}' for update",
                till.device.device
            ))
            .await,
        );
        let request = push_request(
            &till.access,
            Some("cashier-android"),
            body(till, &[op(&till.device.epoch, 1, number)], 0).to_string(),
        );
        let app = s.f.app.clone();
        running.push(tokio::spawn(async move { send(&app, request).await }));
    }
    tokio::time::sleep(Duration::from_millis(300)).await;

    s.f.contact_at(&third.device.device, "2 hours").await;
    let silent = s.f.last_contact(&third.device.device).await;
    let reply = s.f.push(&third, &[op(&third.device.epoch, 1, 3)], 0).await;
    assert_error(&reply, StatusCode::TOO_MANY_REQUESTS, "E-100007", "_root");
    assert_ne!(s.f.last_contact(&third.device.device).await, silent);

    for held in &mut holds {
        commit_later(held).await;
    }
    for task in running {
        assert_eq!(statuses(&task.await.unwrap()), ["applied"]);
    }
    let reply = s.f.push(&third, &[op(&third.device.epoch, 1, 3)], 0).await;
    assert_eq!(statuses(&reply), ["applied"]);
}

// ---- Idempotency and order ---------------------------------------------------------------

#[tokio::test]
async fn operations_are_applied_in_order_and_a_replay_changes_nothing() {
    let mut s = shop().await;
    let epoch = s.till.device.epoch.clone();
    let batch = [op(&epoch, 1, 1), op(&epoch, 2, 2), op(&epoch, 3, 3)];

    let reply = s.f.push(&s.till, &batch, 0).await;
    assert_eq!(statuses(&reply), ["applied", "applied", "applied"]);
    assert_eq!(acked(&reply), 3);
    assert_eq!(results(&reply)[1]["id"], id(2));
    assert_eq!(results(&reply)[1]["sequence"], 2);
    assert_eq!(results(&reply)[1]["errors"], json!([]));
    assert_eq!(s.f.stored("sync_operation", &epoch).await, 3);

    // The same batch again, as after a lost answer.
    let reply = s.f.push(&s.till, &batch, 0).await;
    assert_eq!(statuses(&reply), ["duplicate", "duplicate", "duplicate"]);
    assert_eq!(acked(&reply), 3);
    assert_eq!(s.f.stored("sync_operation", &epoch).await, 3);
    assert_eq!(s.f.count("sync_quarantine").await, 0);

    // A batch that overlaps the acknowledged part.
    let reply =
        s.f.push(
            &s.till,
            &[batch[1].clone(), batch[2].clone(), op(&epoch, 4, 4)],
            0,
        )
        .await;
    assert_eq!(statuses(&reply), ["duplicate", "duplicate", "applied"]);
    assert_eq!(acked(&reply), 4);
    assert_eq!(s.f.stored("sync_operation", &epoch).await, 4);
}

// The hash is of the content and not of how the JSON was written.
#[tokio::test]
async fn a_replay_with_the_keys_in_another_order_is_a_duplicate() {
    let mut s = shop().await;
    let epoch = s.till.device.epoch.clone();
    ok(&s.f.push(&s.till, &[op(&epoch, 1, 1)], 0).await);
    let reordered = json!({
        "staffLockReport": {
            "occurredAt": NOW,
            "event": "timed_lock",
            "failedAttempts": 3,
            "staffId": id(20),
            "id": id(5001),
        },
        "version": 1,
        "type": "staff_lock.report",
        "createdAt": "2027-01-01T00:00:00.000Z",
        "sequence": 1,
        "createdEpoch": epoch,
        "id": id(1),
    });
    let reply = s.f.push(&s.till, &[reordered], 0).await;
    assert_eq!(statuses(&reply), ["duplicate"]);
    assert_eq!(s.f.count("sync_quarantine").await, 0);
}

#[tokio::test]
async fn a_gap_stops_the_batch_and_nothing_after_it_is_stored() {
    let mut s = shop().await;
    let device = s.till.device.device.clone();
    let epoch = s.till.device.epoch.clone();
    ok(&s.f.push(&s.till, &[op(&epoch, 1, 1)], 0).await);

    // Sequence 2 is missing.
    let reply =
        s.f.push(
            &s.till,
            &[op(&epoch, 3, 3), op(&epoch, 4, 4), op(&epoch, 5, 5)],
            0,
        )
        .await;
    assert_eq!(
        statuses(&reply),
        ["not_processed", "not_processed", "not_processed"]
    );
    for result in results(&reply) {
        assert_eq!(error(result), ("E-200005", "_root"));
    }
    assert_eq!(acked(&reply), 1);
    assert_eq!(s.f.stored("sync_operation", &epoch).await, 1);
    // An empty outbox is not claimed while an operation was skipped.
    s.f.run(&format!(
        "update device set last_sync_at = null where id = '{device}'"
    ))
    .await;
    let reply = s.f.push(&s.till, &[op(&epoch, 3, 3)], 0).await;
    assert_eq!(statuses(&reply), ["not_processed"]);
    assert_eq!(s.f.last_sync_at(&device).await, None);

    // Operations before the gap are applied, the rest wait.
    let reply =
        s.f.push(
            &s.till,
            &[op(&epoch, 2, 2), op(&epoch, 4, 4), op(&epoch, 5, 5)],
            2,
        )
        .await;
    assert_eq!(
        statuses(&reply),
        ["applied", "not_processed", "not_processed"]
    );
    assert_eq!(acked(&reply), 2);
    // Filling the gap lets them through, in the same order.
    let reply =
        s.f.push(
            &s.till,
            &[op(&epoch, 3, 3), op(&epoch, 4, 4), op(&epoch, 5, 5)],
            0,
        )
        .await;
    assert_eq!(statuses(&reply), ["applied", "applied", "applied"]);
    assert_eq!(acked(&reply), 5);
    assert!(s.f.last_sync_at(&device).await.is_some());
}

#[tokio::test]
async fn another_content_at_a_sequence_or_for_an_id_is_a_clash_and_is_acknowledged_or_kept_aside() {
    let mut s = shop().await;
    let epoch = s.till.device.epoch.clone();
    ok(&s.f.push(&s.till, &[op(&epoch, 1, 1)], 0).await);

    // Sequence 1 with another payload, with an unknown field and with another id: a clone or a
    // restored device. Each is a push of its own, since one request holds a sequence once.
    let mut other_payload = op(&epoch, 1, 1);
    other_payload["staffLockReport"]["failedAttempts"] = json!(4);
    let mut other_field = op(&epoch, 1, 1);
    other_field["staffLockReport"]["note"] = json!("extra");
    let other_id = op(&epoch, 1, 9);
    for clash in [other_payload, other_field, other_id] {
        let reply = s.f.push(&s.till, &[clash], 0).await;
        assert_eq!(statuses(&reply), ["quarantined"]);
        assert_eq!(error(&results(&reply)[0]), ("E-200004", "_root"));
        assert_eq!(acked(&reply), 1);
    }
    // What was held stays, and each clash is kept aside as it was sent.
    assert_eq!(s.f.stored("sync_operation", &epoch).await, 1);
    assert_eq!(s.f.count("sync_quarantine").await, 3);
    let kept: String =
        s.f.scalar("select operation::text from sync_quarantine order by id limit 1")
            .await;
    let kept: Value = serde_json::from_str(&kept).unwrap();
    assert_eq!(kept["staffLockReport"]["failedAttempts"], 4);
    let outlet: String =
        s.f.scalar("select distinct outlet_id::text from sync_quarantine")
            .await;
    assert_eq!(outlet, id(1));

    // An id that is applied under another sequence: the sequence is taken by a quarantined row, so
    // the device moves on.
    let reply = s.f.push(&s.till, &[op(&epoch, 2, 1)], 0).await;
    assert_eq!(statuses(&reply), ["quarantined"]);
    assert_eq!(error(&results(&reply)[0]), ("E-200004", "_root"));
    assert_eq!(acked(&reply), 2);
    let reply = s.f.push(&s.till, &[op(&epoch, 3, 3)], 0).await;
    assert_eq!(statuses(&reply), ["applied"]);
    // Its replay answers as before, and another content there is a clash again.
    let reply = s.f.push(&s.till, &[op(&epoch, 2, 1)], 0).await;
    assert_eq!(statuses(&reply), ["quarantined"]);
    assert_eq!(error(&results(&reply)[0]), ("E-200004", "_root"));
    let reply = s.f.push(&s.till, &[op(&epoch, 2, 7)], 0).await;
    assert_eq!(statuses(&reply), ["quarantined"]);
    assert_eq!(error(&results(&reply)[0]), ("E-200004", "_root"));
}

// ---- Quarantine --------------------------------------------------------------------------

#[tokio::test]
async fn an_operation_the_server_cannot_read_is_quarantined_and_its_sequence_is_acknowledged() {
    let mut s = shop().await;
    let epoch = s.till.device.epoch.clone();
    let mut unknown_type = op(&epoch, 1, 1);
    unknown_type["type"] = json!("sale.create");
    let mut unknown_version = op(&epoch, 2, 2);
    unknown_version["version"] = json!(2);
    let mut text_version = op(&epoch, 3, 3);
    text_version["version"] = json!("1");
    let mut no_type = op(&epoch, 4, 4);
    no_type.as_object_mut().unwrap().remove("type");
    let mut garbage_type = op(&epoch, 5, 5);
    garbage_type["type"] = json!("x\u{0}y");
    let batch = [
        unknown_type,
        unknown_version,
        text_version,
        no_type,
        garbage_type,
        op(&epoch, 6, 6),
    ];

    let reply = s.f.push(&s.till, &batch, 0).await;
    assert_eq!(
        statuses(&reply),
        [
            "quarantined",
            "quarantined",
            "quarantined",
            "quarantined",
            "quarantined",
            "applied"
        ]
    );
    let fields = ["type", "version", "version", "type", "type"];
    for (result, field) in results(&reply).iter().zip(fields) {
        assert_eq!(error(result), ("E-200002", field));
    }
    // Quarantined, so acknowledged: the device is not stuck behind them.
    assert_eq!(acked(&reply), 6);
    assert_eq!(s.f.stored("sync_operation", &epoch).await, 6);
    assert_eq!(s.f.count("sync_quarantine").await, 5);
    let applied: i64 =
        s.f.scalar("select count(*) from sync_operation where outcome = 'applied'")
            .await;
    assert_eq!(applied, 1);

    // A replay of a quarantined operation says it was quarantined, not that it was applied.
    let reply = s.f.push(&s.till, &batch, 0).await;
    assert_eq!(
        statuses(&reply),
        [
            "quarantined",
            "quarantined",
            "quarantined",
            "quarantined",
            "quarantined",
            "duplicate"
        ]
    );
    assert_eq!(error(&results(&reply)[0]), ("E-200002", "_root"));
    assert_eq!(s.f.count("sync_quarantine").await, 5);
}

#[tokio::test]
async fn a_payload_that_does_not_fit_its_type_is_quarantined_with_the_field() {
    let s = shop().await;
    let epoch = s.till.device.epoch.clone();
    let broken = |sequence: i64, change: &dyn Fn(&mut Value)| {
        let mut operation = op(&epoch, sequence, sequence as u32);
        change(&mut operation);
        operation
    };
    let batch = [
        broken(1, &|o| o["staffLockReport"] = json!(null)),
        broken(2, &|o| {
            o.as_object_mut().unwrap().remove("staffLockReport");
        }),
        broken(3, &|o| o["saleCreate"] = json!({})),
        broken(4, &|o| o["staffLockReport"]["failedAttempts"] = json!(11)),
        broken(5, &|o| o["staffLockReport"]["staffId"] = json!("nope")),
        broken(6, &|o| o["staffLockReport"]["event"] = json!("soft_lock")),
        broken(7, &|o| o["staffLockReport"]["occurredAt"] = json!("now")),
        broken(8, &|o| o["staffLockReport"] = json!("text")),
        broken(9, &|o| {
            o["staffLockReport"]["note"] = json!("unknown fields are ignored")
        }),
    ];
    let reply = s.f.push(&s.till, &batch, 0).await;
    let expected = [
        "staffLockReport",
        "staffLockReport",
        "saleCreate",
        "staffLockReport.failedAttempts",
        "staffLockReport.staffId",
        "staffLockReport",
        "staffLockReport.occurredAt",
        "staffLockReport",
    ];
    assert_eq!(
        statuses(&reply),
        ["quarantined"; 8]
            .into_iter()
            .chain(["applied"])
            .collect::<Vec<_>>()
    );
    for (result, field) in results(&reply).iter().zip(expected) {
        assert_eq!(error(result), ("E-200003", field));
    }
    assert_eq!(acked(&reply), 9);
}

#[tokio::test]
async fn an_epoch_that_is_no_enrolment_of_the_device_is_quarantined_and_not_acknowledged() {
    let mut s = shop().await;
    let epoch = s.till.device.epoch.clone();
    // The epoch of another device is no enrolment of this one.
    let other = s.f.till(&s.owner, 1, &KEY_B).await;
    let foreign = op(&other.device.epoch, 1, 1);
    let unknown = op(&id(77), 1, 2);
    let text = op("not an epoch", 1, 3);

    let reply = s.f.push(&s.till, &[foreign, unknown, text], 0).await;
    assert_eq!(
        statuses(&reply),
        ["quarantined", "quarantined", "quarantined"]
    );
    for result in results(&reply) {
        assert_eq!(error(result), ("E-200003", "createdEpoch"));
    }
    // No epoch to acknowledge, so none moved, and no sequence of any epoch was taken.
    assert_eq!(acked(&reply), 0);
    assert_eq!(s.f.count("sync_operation").await, 0);
    assert_eq!(s.f.count("sync_quarantine").await, 3);
    let outlets: i64 =
        s.f.scalar("select count(outlet_id) from sync_quarantine")
            .await;
    assert_eq!(outlets, 0);
    let stored: Vec<String> =
        sqlx::query_scalar("select created_epoch from sync_quarantine order by created_epoch")
            .fetch_all(&mut s.f.superuser)
            .await
            .unwrap();
    assert!(stored.contains(&"not an epoch".to_owned()));

    // The operations of the epoch that is enrolled go on, and the answer names that epoch.
    let reply =
        s.f.push(&s.till, &[op(&id(77), 2, 4), op(&epoch, 1, 5)], 0)
            .await;
    assert_eq!(statuses(&reply), ["quarantined", "applied"]);
    assert_eq!(acked(&reply), 1);
    // Sent again, it is quarantined again: the server has nothing to say it held it.
    let reply = s.f.push(&s.till, &[op(&id(77), 2, 4)], 0).await;
    assert_eq!(statuses(&reply), ["quarantined"]);
    assert_eq!(acked(&reply), 0);
}

// The outbox survives a new enrolment: its operations arrive under the new epoch with the epoch
// and the sequence they were queued with, and each epoch keeps its own count.
#[tokio::test]
async fn the_outbox_of_an_old_enrolment_is_acknowledged_by_its_own_epoch() {
    let mut s = shop().await;
    let device = s.till.device.device.clone();
    let old = s.till.device.epoch.clone();
    ok(&s.f.push(&s.till, &[op(&old, 1, 1)], 0).await);

    // Enrolled again, for the other outlet.
    let code = s.f.code(&s.owner, 2, Some(&device)).await;
    let reply = s.f.enrol(&code, &KEY_A, Some(&device)).await;
    let renewed = common::fixture::created(&reply);
    let current = renewed["deviceEpoch"].as_str().unwrap().to_owned();
    let till = Till {
        device: common::device::Enrolled::of(&reply),
        access: renewed["tokens"]["accessToken"]
            .as_str()
            .unwrap()
            .to_owned(),
    };
    assert_ne!(current, old);

    let mut unreadable = op(&old, 3, 3);
    unreadable["type"] = json!("sale.create");
    let batch = [
        op(&old, 1, 1),
        op(&old, 2, 2),
        unreadable,
        op(&current, 1, 4),
        op(&current, 2, 5),
    ];
    let reply = s.f.push(&till, &batch, 0).await;
    assert_eq!(
        statuses(&reply),
        ["duplicate", "applied", "quarantined", "applied", "applied"]
    );
    // The answer is about the epoch of the last operation.
    assert_eq!(acked(&reply), 2);
    assert_eq!(s.f.stored("sync_operation", &old).await, 3);
    assert_eq!(s.f.stored("sync_operation", &current).await, 2);
    // The operation that was set aside is booked to the outlet it was made in.
    let outlet: String =
        s.f.scalar("select outlet_id::text from sync_quarantine")
            .await;
    assert_eq!(outlet, id(1));
    // The old epoch goes on from where it stopped.
    let reply = s.f.push(&till, &[op(&old, 4, 6)], 0).await;
    assert_eq!(statuses(&reply), ["applied"]);
    assert_eq!(acked(&reply), 4);
}

#[tokio::test]
async fn an_operation_text_that_the_database_cannot_hold_is_kept_aside_as_a_string() {
    let mut s = shop().await;
    let epoch = s.till.device.epoch.clone();
    let mut operation = op(&epoch, 1, 1);
    operation["type"] = json!("sale.create");
    operation["createdAt"] = json!("2026-13-45T25:61:61Z");
    operation["saleCreate"] = json!({"note": "a\u{0}b"});
    let reply = s.f.push(&s.till, &[operation], 0).await;
    assert_eq!(statuses(&reply), ["quarantined"]);
    assert_eq!(acked(&reply), 1);
    // The instant is no date, so it is left null, and the text that jsonb refuses is stored whole.
    let (created, kept): (Option<String>, String) = sqlx::query_as(
        "select op_created_at::text, jsonb_typeof(operation) || ':' || operation::text
         from sync_quarantine",
    )
    .fetch_one(&mut s.f.superuser)
    .await
    .unwrap();
    assert_eq!(created, None);
    assert!(kept.starts_with("string:"), "{kept}");
    assert!(kept.contains("sale.create"), "{kept}");
    // A valid instant is stored as sent.
    let mut valid = op(&epoch, 2, 2);
    valid["type"] = json!("sale.create");
    ok(&s.f.push(&s.till, &[valid], 0).await);
    let created: String =
        s.f.scalar("select op_created_at::text from sync_quarantine where sequence = 2")
            .await;
    assert!(created.starts_with("2026-12-20 09:00:00"), "{created}");
}

// ---- Tenants -----------------------------------------------------------------------------

#[tokio::test]
async fn an_operation_id_is_applied_once_per_tenant_not_once_in_all() {
    let mut s = shop().await;
    sign_up(&s.f.app, &mut s.f.inbox, OTHER_EMAIL).await;
    let other = s.f.sign_in(OTHER_EMAIL).await;
    s.f.add_outlet(&other, 1, "Warung").await;
    let warung = s.f.till(&other, 1, &KEY_B).await;

    let ours =
        s.f.push(&s.till, &[op(&s.till.device.epoch, 1, 1)], 0)
            .await;
    let theirs =
        s.f.push(&warung, &[op(&warung.device.epoch, 1, 1)], 0)
            .await;
    assert_eq!(statuses(&ours), ["applied"]);
    assert_eq!(statuses(&theirs), ["applied"]);
    // A till cannot reach the sequence of another tenant's device by naming its epoch.
    let reply =
        s.f.push(&warung, &[op(&s.till.device.epoch, 1, 2)], 0)
            .await;
    assert_eq!(statuses(&reply), ["quarantined"]);
    assert_eq!(error(&results(&reply)[0]), ("E-200003", "createdEpoch"));
    assert_eq!(acked(&reply), 0);
}
