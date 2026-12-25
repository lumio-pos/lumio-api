// `pushOperations`: what a cashier device uploads, and the acknowledgement that keeps a retry, a
// replay and a gap from losing or doubling an operation.

use std::{
    collections::HashSet,
    time::{Duration, Instant},
};

use axum::{
    body::Body,
    http::{Request, StatusCode, header},
};
use proptest::{
    collection::vec,
    prelude::*,
    test_runner::{Config, TestCaseError, TestError, TestRunner},
};
use serde_json::{Value, json};

use crate::common::{
    self, EMAIL, Reply, SignedIn, assert_error, assert_not_signed_in,
    device::{KEY_A, KEY_B, Till, revoke_path},
    fixture::{Fixture, commit_later, id, ok},
    send, sign_up,
    sync::{APP_HEADER, NOW, PUSH, error, op, push_body, results, statuses, sync_post},
};

const OTHER_EMAIL: &str = "budi@kopibudi.example";
const BODY_LIMIT: usize = 1024 * 1024;
// How long a push waits for an ingest place (`docs/contract/sync.md`, "pushOperations", Budget).
const INGEST_WAIT: Duration = Duration::from_secs(5);

impl Fixture {
    // One push for each of `tills`, with `sequence` and operations numbered from `first_number`.
    // Each is stopped at the lock of its device row once it has an ingest place, so it keeps the
    // place until the transaction of the lock is committed or the statement times out. The first
    // call of a token needs that row before the place, so it is made before.
    async fn running_pushes(
        &mut self,
        tills: &[&Till],
        sequence: i64,
        first_number: u32,
    ) -> (Vec<sqlx::PgConnection>, Vec<tokio::task::JoinHandle<Reply>>) {
        let mut holds = Vec::new();
        let mut running = Vec::new();
        for (till, number) in tills.iter().zip(first_number..) {
            ok(&self.status_by(&till.access).await);
            holds.push(
                self.hold(&format!(
                    "select 1 from device where id = '{}' for update",
                    till.device.device
                ))
                .await,
            );
            let request = sync_post(
                PUSH,
                &till.access,
                Some("cashier-android"),
                push_body(till, &[op(&till.device.epoch, sequence, number)], 0).to_string(),
            );
            let app = self.app.clone();
            running.push(tokio::spawn(async move { send(&app, request).await }));
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
        (holds, running)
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

    async fn unsent(&mut self, device: &str) -> i64 {
        self.scalar(&format!(
            "select last_pending_operation_count::bigint from device where id = '{device}'"
        ))
        .await
    }

    async fn device_updated_at(&mut self, device: &str) -> String {
        self.scalar(&format!(
            "select updated_at::text from device where id = '{device}'"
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

fn acked(reply: &Reply) -> i64 {
    ok(reply)["lastAckedSequence"].as_i64().unwrap()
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
async fn an_idle_ping_does_not_confirm_a_revoke_the_device_has_not_heard_of() {
    let mut s = shop().await;
    let device = s.till.device.device.clone();
    let epoch = s.till.device.epoch.clone();
    ok(&s.f.push(&s.till, &[], 0).await);
    ok(&s.f.post(&revoke_path(&device), &s.owner, &json!({})).await);

    // This answer is the first that says `revoked`, so the till may still hold something.
    let reply = s.f.push(&s.till, &[], 0).await;
    assert_eq!(ok(&reply)["deviceState"]["status"], "revoked");
    assert_eq!(s.f.drained_at(&device).await, None);
    let reply = s.f.push(&s.till, &[op(&epoch, 1, 1)], 0).await;
    assert_eq!(statuses(&reply), ["applied"]);

    ok(&s.f.push(&s.till, &[], 0).await);
    assert!(s.f.drained_at(&device).await.is_some());
    let reply = s.f.push(&s.till, &[], 0).await;
    assert_error(&reply, StatusCode::FORBIDDEN, "E-170005", "_root");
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
    // A minute more, because the clock of a database in a virtual machine can run ahead of the API.
    s.f.run(&format!(
        "update device set revoked_at = now() - interval '7 days 1 minute' where id = '{device}'"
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
        let mut request = push_body(&s.till, &[op(&epoch, 1, 1)], 0);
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
    let request = push_body(&s.till, &[], 0);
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
        let mut request = push_body(&s.till, &[op(&epoch, 1, 1), op(&epoch, 2, 2)], 0);
        change(&mut request);
        let reply = s.f.push_with(&s.till.access, app, &request).await;
        assert_error(&reply, StatusCode::BAD_REQUEST, "E-100005", field);
    };
    let refuse_app = async |app: Option<&str>| {
        let request = push_body(&s.till, &[], 0);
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
    // An array is no operation, though serde would read it by position.
    refuse(
        &|b| {
            b["operations"][0] = json!([id(1), epoch, 1, "staff_lock.report", 1, NOW, {}]);
        },
        android,
        "operations.0",
    )
    .await;
    // The id is written as the contract writes it, so the answer echoes what was sent.
    refuse(
        &|b| b["operations"][0]["id"] = json!(id(1).to_uppercase()),
        android,
        "operations.0.id",
    )
    .await;
    refuse(
        &|b| b["operations"][0]["id"] = json!(id(1).replace('-', "")),
        android,
        "operations.0.id",
    )
    .await;
    // Two spellings of one epoch are one epoch.
    refuse(
        &|b| {
            b["operations"][1]["createdEpoch"] = json!(epoch.to_uppercase());
            b["operations"][1]["sequence"] = json!(1);
        },
        android,
        "operations.1.sequence",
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
    let mut request = push_body(&s.till, &[], 0);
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
        sync_post(PUSH, &s.till.access, Some("cashier-android"), over),
    )
    .await;
    assert_error(&reply, StatusCode::PAYLOAD_TOO_LARGE, "E-100006", "_root");
    assert_eq!(s.f.last_contact(&device).await, contact);

    let reply = send(
        &s.f.app,
        sync_post(PUSH, &s.till.access, Some("cashier-android"), at_limit),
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
    let first = push_body(&s.till, &[op(&epoch, 1, 1)], 0);
    let request = sync_post(
        PUSH,
        &s.till.access,
        Some("cashier-android"),
        first.to_string(),
    );
    s.f.contact_at(&device, "2 hours").await;
    let silent = s.f.last_contact(&device).await;
    // The token has made its first call, which waits for the device row too.
    ok(&s.f.status_by(&s.till.access).await);
    // The first push waits for the lock of the device row, which this connection holds.
    let mut held =
        s.f.hold(&format!(
            "select 1 from device where id = '{device}' for update"
        ))
        .await;
    let app = s.f.app.clone();
    let running = tokio::spawn(async move { send(&app, request).await });
    tokio::time::sleep(Duration::from_millis(300)).await;

    // The contact is stale and the row is locked by the push that runs. The refusal must not wait
    // for that lock, and it writes no contact, because the running push writes it.
    let second = tokio::time::timeout(
        Duration::from_secs(2),
        s.f.push(&s.till, &[op(&epoch, 2, 2)], 0),
    )
    .await
    .expect("the refusal does not wait for the device row");
    assert_error(&second, StatusCode::TOO_MANY_REQUESTS, "E-100007", "_root");
    assert_eq!(second.headers["retry-after"], "2");
    assert_eq!(second.body["meta"]["retryAfterSeconds"], 2);
    assert_eq!(s.f.last_contact(&device).await, silent);
    // Nothing of the refused push was read or stored.
    assert_eq!(s.f.count("sync_operation").await, 0);

    commit_later(&mut held).await;
    let first = running.await.unwrap();
    assert_eq!(statuses(&first), ["applied"]);
    // The running push wrote the contact, and the place is free again.
    assert_ne!(s.f.last_contact(&device).await, silent);
    let third = s.f.push(&s.till, &[op(&epoch, 2, 2)], 0).await;
    assert_eq!(statuses(&third), ["applied"]);
}

#[tokio::test]
async fn a_third_device_waits_for_a_place_and_is_refused_with_contact_when_none_comes_free() {
    let mut s = shop().await;
    let second = s.f.till(&s.owner, 1, &KEY_A).await;
    let third = s.f.till(&s.owner, 1, &KEY_B).await;
    let tills = [&s.till, &second];

    // Two pushes hold the two places, each at the lock of its device row.
    let (mut holds, running) = s.f.running_pushes(&tills, 1, 1).await;
    let app = s.f.app.clone();
    let request = sync_post(
        PUSH,
        &third.access,
        Some("cashier-android"),
        push_body(&third, &[op(&third.device.epoch, 1, 3)], 0).to_string(),
    );
    let waiting = tokio::spawn(async move { send(&app, request).await });
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!waiting.is_finished(), "the third push waits for a place");

    // One place comes free, and the push that waited takes it and is applied.
    commit_later(&mut holds[0]).await;
    let mut running = running.into_iter();
    assert_eq!(
        statuses(&running.next().unwrap().await.unwrap()),
        ["applied"]
    );
    assert_eq!(statuses(&waiting.await.unwrap()), ["applied"]);
    commit_later(&mut holds[1]).await;
    assert_eq!(
        statuses(&running.next().unwrap().await.unwrap()),
        ["applied"]
    );

    // Two pushes hold the places again and are stuck on their device rows. A statement of the
    // server is cut off after 5 s, as long as the wait, so they let go of the places a moment
    // before a push that comes later gives up. Two more pushes queue ahead of the ones under
    // test and take the places over then, so the places stay taken for the whole wait.
    let next_two = [
        s.f.till(&s.owner, 1, &KEY_A).await,
        s.f.till(&s.owner, 1, &KEY_A).await,
    ];
    let fourth = s.f.till(&s.owner, 1, &KEY_A).await;
    ok(&s.f.status_by(&fourth.access).await);
    let (mut holds, running) = s.f.running_pushes(&tills, 2, 4).await;
    // The queued pushes must still be waiting when the holders are cut off, so their wait has to
    // end well after that: this margin absorbs a slow runner, and it is under the 5 s of the cut.
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let (mut queued_holds, queued) =
        s.f.running_pushes(&[&next_two[0], &next_two[1]], 1, 7)
            .await;

    // The first is refused after the wait and the refusal is contact. The second has its device
    // row locked by another transaction: its refusal does not wait for it, and the contact it
    // would have written is left to that transaction.
    for device in [&third.device.device, &fourth.device.device] {
        s.f.contact_at(device, "2 hours").await;
    }
    let silent = s.f.last_contact(&third.device.device).await;
    let silent_locked = s.f.last_contact(&fourth.device.device).await;
    let mut locked =
        s.f.hold(&format!(
            "select 1 from device where id = '{}' for update",
            fourth.device.device
        ))
        .await;
    let third_ops = [op(&third.device.epoch, 2, 6)];
    let fourth_ops = [op(&fourth.device.epoch, 1, 9)];
    let started = Instant::now();
    let (reply, locked_reply) = tokio::join!(
        s.f.push(&third, &third_ops, 0),
        tokio::time::timeout(
            INGEST_WAIT + Duration::from_secs(2),
            s.f.push(&fourth, &fourth_ops, 0)
        ),
    );
    assert!(started.elapsed() >= INGEST_WAIT);
    assert_error(&reply, StatusCode::TOO_MANY_REQUESTS, "E-100007", "_root");
    assert_eq!(reply.headers["retry-after"], "2");
    assert_ne!(s.f.last_contact(&third.device.device).await, silent);
    let locked_reply = locked_reply.expect("the refusal does not wait for the device row");
    assert_error(
        &locked_reply,
        StatusCode::TOO_MANY_REQUESTS,
        "E-100007",
        "_root",
    );
    assert_eq!(s.f.last_contact(&fourth.device.device).await, silent_locked);
    commit_later(&mut locked).await;

    // The holders are cut off already. The queued pushes hold the places until about 10 s.
    for held in queued_holds.iter_mut().chain(&mut holds) {
        commit_later(held).await;
    }
    for task in running {
        assert_eq!(
            task.await.unwrap().status,
            StatusCode::SERVICE_UNAVAILABLE,
            "the pushes that held the places were cut off by the statement timeout"
        );
    }
    for task in queued {
        assert_eq!(statuses(&task.await.unwrap()), ["applied"]);
    }
    let reply = s.f.push(&third, &[op(&third.device.epoch, 2, 6)], 0).await;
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

// A till keeps what it sent (`docs/contract/sync.md`, "Restore") because the server takes it again.
#[tokio::test]
async fn operations_lost_by_a_restore_are_applied_when_the_till_sends_them_again() {
    let mut s = shop().await;
    let epoch = s.till.device.epoch.clone();
    let batch = [op(&epoch, 1, 1), op(&epoch, 2, 2), op(&epoch, 3, 3)];
    ok(&s.f.push(&s.till, &batch, 0).await);
    s.f.run("delete from sync_operation where sequence > 1")
        .await;

    let reply = s.f.push(&s.till, &[op(&epoch, 4, 4)], 0).await;
    assert_eq!(statuses(&reply), ["not_processed"]);
    assert_eq!(acked(&reply), 1);
    let again = [batch[1].clone(), batch[2].clone(), op(&epoch, 4, 4)];
    let reply = s.f.push(&s.till, &again, 0).await;
    assert_eq!(statuses(&reply), ["applied", "applied", "applied"]);
}

#[tokio::test]
async fn a_push_keeps_how_many_operations_the_device_has_not_sent() {
    let mut s = shop().await;
    let device = s.till.device.device.clone();
    let epoch = s.till.device.epoch.clone();
    assert_eq!(s.f.unsent(&device).await, 0);

    ok(&s.f.push(&s.till, &[], 3).await);
    assert_eq!(s.f.unsent(&device).await, 3);
    // A push with the same number and nothing else to write leaves the row as it is.
    let written = s.f.device_updated_at(&device).await;
    ok(&s.f.push(&s.till, &[], 3).await);
    assert_eq!(s.f.device_updated_at(&device).await, written);

    ok(&s.f.push(&s.till, &[op(&epoch, 1, 1)], 2).await);
    assert_eq!(s.f.unsent(&device).await, 2);

    // The device counted its outbox before the results, so the skipped operations stay in it. Three
    // of them at a gap, with nothing else unsent, are three.
    let gap = [op(&epoch, 3, 3), op(&epoch, 4, 4), op(&epoch, 5, 5)];
    let reply = s.f.push(&s.till, &gap, 0).await;
    assert_eq!(statuses(&reply), ["not_processed"; 3]);
    assert_eq!(s.f.unsent(&device).await, 3);
    ok(&s.f.push(&s.till, &gap[..1], 1).await);
    assert_eq!(s.f.unsent(&device).await, 2);

    // A refused push writes nothing.
    let refused = s.f.push(&s.till, &[], -1).await;
    assert_eq!(refused.status, StatusCode::BAD_REQUEST);
    assert_eq!(s.f.unsent(&device).await, 2);

    // The gap is filled and the outbox is empty.
    let all = [
        op(&epoch, 2, 2),
        op(&epoch, 3, 3),
        op(&epoch, 4, 4),
        op(&epoch, 5, 5),
    ];
    assert_eq!(
        statuses(&s.f.push(&s.till, &all, 0).await),
        ["applied", "applied", "applied", "applied"]
    );
    assert_eq!(s.f.unsent(&device).await, 0);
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
    unknown_type["type"] = json!("refund.update");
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
    // Sent again, it gets the same answer.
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
    let till = s.f.till_of(&s.owner, 2, &KEY_A, Some(&device)).await;
    let current = till.device.epoch.clone();
    assert_ne!(current, old);

    let mut unreadable = op(&old, 3, 3);
    unreadable["type"] = json!("refund.update");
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
    operation["type"] = json!("refund.update");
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
    assert!(kept.contains("refund.update"), "{kept}");
    // A valid instant is stored as sent.
    let mut valid = op(&epoch, 2, 2);
    valid["type"] = json!("refund.update");
    ok(&s.f.push(&s.till, &[valid], 0).await);
    let created: String =
        s.f.scalar("select op_created_at::text from sync_quarantine where sequence = 2")
            .await;
    assert!(created.starts_with("2026-12-20 09:00:00"), "{created}");
}

#[tokio::test]
async fn an_operation_without_a_readable_time_is_kept_aside_and_the_batch_goes_on() {
    let mut s = shop().await;
    let epoch = s.till.device.epoch.clone();
    let mut batch: Vec<Value> = (1..=6).map(|n| op(&epoch, n.into(), n)).collect();
    for operation in &mut batch[..5] {
        operation["type"] = json!("refund.update");
    }
    batch[0].as_object_mut().unwrap().remove("createdAt");
    batch[1]["createdAt"] = json!("2026-12-23T10:00:00+07:00");
    batch[2]["createdAt"] = json!(null);
    batch[3]["createdAt"] = json!(1_766_466_000);
    batch[4]["createdAt"] = json!(format!("\u{0}{}", "9".repeat(10_000)));
    let reply = s.f.push(&s.till, &batch, 0).await;
    let mut expected = ["quarantined"; 6];
    expected[5] = "applied";
    assert_eq!(statuses(&reply), expected);
    assert_eq!(acked(&reply), 6);
    let timed: i64 =
        s.f.scalar("select count(op_created_at) from sync_quarantine")
            .await;
    assert_eq!(timed, 0);
    assert_eq!(s.f.count("sync_quarantine").await, 5);
}

// PostgreSQL writes such a number out with all its zeros when it turns the operation into text.
#[tokio::test]
async fn a_quarantined_operation_counts_for_its_size_and_not_for_its_text() {
    let mut s = shop().await;
    let mut operation = op(&s.till.device.epoch, 1, 1);
    operation["type"] = json!("refund.update");
    operation["extra"] = json!(vec![1e300; 10_000]);
    let reply = s.f.push(&s.till, &[operation], 0).await;
    assert_eq!(statuses(&reply), ["quarantined"]);
    let counted: i32 = s.f.scalar("select stored_bytes from sync_quarantine").await;
    assert!((50_000..300_000).contains(&counted), "{counted}");
}

#[tokio::test]
async fn a_spent_quarantine_budget_holds_the_till_until_rows_age_and_touches_no_other_tenant() {
    let mut s = shop().await;
    sign_up(&s.f.app, &mut s.f.inbox, OTHER_EMAIL).await;
    let other = s.f.sign_in(OTHER_EMAIL).await;
    s.f.add_outlet(&other, 1, "Warung").await;
    let warung = s.f.till(&other, 1, &KEY_B).await;
    let device = s.till.device.device.clone();
    let epoch = s.till.device.epoch.clone();
    let unreadable = |epoch: &str, sequence: i64, number: u32| {
        let mut operation = op(epoch, sequence, number);
        operation["type"] = json!("refund.update");
        operation
    };
    s.f.fill_quarantine(&s.till).await;

    // One byte is left, so the first unreadable operation is taken and spends it. What the server
    // can read goes on around it, and the second one stops the request.
    let batch = [
        op(&epoch, 1, 1),
        unreadable(&epoch, 2, 2),
        op(&epoch, 3, 3),
        unreadable(&epoch, 4, 4),
        op(&epoch, 5, 5),
    ];
    let reply = s.f.push(&s.till, &batch, 0).await;
    assert_eq!(
        statuses(&reply),
        [
            "applied",
            "quarantined",
            "applied",
            "not_processed",
            "not_processed"
        ]
    );
    assert_eq!(error(&results(&reply)[3]), ("E-200005", "_root"));
    assert_eq!(acked(&reply), 3);
    assert_eq!(s.f.count("sync_quarantine").await, 65);

    // The till goes on from there and is told to wait, whichever way the operation is unreadable.
    // It is contact, it is no sync, and nothing is stored.
    s.f.contact_at(&device, "2 hours").await;
    let silent = s.f.last_contact(&device).await;
    for first in [batch[3].clone(), op(&id(77), 1, 6), op(&epoch, 1, 7)] {
        let reply = s.f.push(&s.till, &[first, batch[4].clone()], 1).await;
        assert_error(&reply, StatusCode::TOO_MANY_REQUESTS, "E-100007", "_root");
        assert_eq!(reply.headers["retry-after"], "900");
    }
    assert_ne!(s.f.last_contact(&device).await, silent);
    assert_eq!(s.f.last_sync_at(&device).await, None);
    assert_eq!(s.f.unsent(&device).await, 3);
    assert_eq!(s.f.count("sync_quarantine").await, 65);
    assert_eq!(s.f.stored("sync_operation", &epoch).await, 3);
    // A sequence that is acknowledged gets its answer again.
    let reply = s.f.push(&s.till, &batch[..3], 0).await;
    assert_eq!(statuses(&reply), ["duplicate", "quarantined", "duplicate"]);

    let theirs = unreadable(&warung.device.epoch, 1, 1);
    let reply = s.f.push(&warung, &[theirs], 0).await;
    assert_eq!(statuses(&reply), ["quarantined"]);

    s.f.run(
        "update sync_quarantine set received_at = now() - interval '24 hours'
         where created_epoch = 'seeded' and sequence = 1",
    )
    .await;
    let reply = s.f.push(&s.till, &batch[3..], 0).await;
    assert_eq!(statuses(&reply), ["quarantined", "applied"]);
    assert_eq!(acked(&reply), 5);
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

// ---- staff_lock.report -------------------------------------------------------------------

const EARLIER: &str = "2020-01-01T00:00:00.000Z";
// Later than any PIN the tests set, whatever the clock of the machine says.
const LATER: &str = "2999-01-01T00:00:00.000Z";

fn lock_op(
    epoch: &str,
    (sequence, number): (i64, u32),
    staff: &str,
    event: &str,
    occurred_at: &str,
) -> Value {
    let mut operation = op(epoch, sequence, number);
    operation["staffLockReport"] = json!({
        "id": id(5000 + number),
        "staffId": staff,
        "event": event,
        "failedAttempts": 10,
        "occurredAt": occurred_at,
    });
    operation
}

// A shop with two tills in outlet 1 and these profiles: 10 works in outlet 1, 11 in outlet 2, 12 in
// all outlets and has no PIN, 13 works in outlet 1 and is deactivated. All but 12 have a PIN.
struct LockShop {
    f: Fixture,
    owner: SignedIn,
    till: Till,
    other: Till,
}

async fn lock_shop() -> LockShop {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 1, "Kedai 1").await;
    f.add_outlet(&owner, 2, "Kedai 2").await;
    let cashier = f.role_id("Cashier").await;
    f.create_profile(&owner, 10, &cashier, &[1]).await;
    f.create_profile(&owner, 11, &cashier, &[2]).await;
    f.create_profile(&owner, 12, &cashier, &[]).await;
    f.create_profile(&owner, 13, &cashier, &[1]).await;
    for number in [10, 11, 13] {
        set_pin(&f, &owner, number).await;
    }
    ok(&f
        .post(&format!("/staff/{}/deactivate", id(13)), &owner, &json!({}))
        .await);
    let till = f.till(&owner, 1, &KEY_A).await;
    let other = f.till(&owner, 1, &KEY_B).await;
    LockShop {
        f,
        owner,
        till,
        other,
    }
}

async fn set_pin(f: &Fixture, owner: &SignedIn, staff: u32) {
    ok(&f
        .put(
            &format!("/staff/{}/pin", id(staff)),
            owner,
            &json!({"pin": "482916"}),
        )
        .await);
}

impl LockShop {
    // One page of at most 500 changes for a till, as it pulls after `cursor`.
    async fn pull(&self, till: &Till, cursor: Option<&str>) -> Value {
        ok(&self.f.pull(till, cursor, 500).await).clone()
    }

    async fn lock_state(&mut self, staff: u32) -> String {
        self.f
            .scalar(&format!(
                "select lock_state from staff where id = '{}'",
                id(staff)
            ))
            .await
    }

    async fn audits(&mut self) -> Vec<Value> {
        let rows: Vec<String> = sqlx::query_scalar(
            "select jsonb_build_object('actorStaff', actor_staff_id, 'actorDevice', actor_device_id,
                                       'entity', entity_id, 'before', before, 'after', after)::text
             from audit_event where action = 'staff.lock' order by id",
        )
        .fetch_all(&mut self.f.superuser)
        .await
        .unwrap();
        rows.iter()
            .map(|row| serde_json::from_str(row).unwrap())
            .collect()
    }

    // Pushes the reports from the first till, sequence 1 onward.
    async fn report(&self, reports: &[(u32, &str, &str)]) -> Reply {
        let epoch = &self.till.device.epoch;
        let operations: Vec<Value> = reports
            .iter()
            .zip(1..)
            .map(|((staff, event, at), sequence)| {
                lock_op(epoch, (sequence, sequence as u32), &id(*staff), event, at)
            })
            .collect();
        self.f.push(&self.till, &operations, 0).await
    }
}

#[tokio::test]
async fn a_hard_lock_reaches_the_next_pull_of_another_till() {
    let mut s = lock_shop().await;
    let first = s.pull(&s.other, None).await;
    let cursor = first["nextCursor"].as_str().unwrap().to_owned();
    // A cursor belongs to the device that got it.
    let own = s.pull(&s.till, None).await["nextCursor"]
        .as_str()
        .unwrap()
        .to_owned();
    let profile = first["changes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|change| change["id"] == id(10))
        .unwrap();
    assert_eq!(profile["staffProfile"]["lockState"], "none");
    let tenant = s.f.tenant().await;
    let before = s.f.version(&tenant).await;

    let reply = s.report(&[(10, "hard_lock", LATER)]).await;
    assert_eq!(statuses(&reply), ["applied"]);
    assert_eq!(s.lock_state(10).await, "hard");
    let locked_at: Option<String> =
        s.f.scalar(&format!(
            "select locked_at::text from staff where id = '{}'",
            id(10)
        ))
        .await;
    assert!(locked_at.is_some());
    assert_eq!(s.f.version(&tenant).await, before + 1);

    // The other till of the outlet gets the profile as one change, and the till that pushed too.
    for (till, cursor) in [(&s.other, &cursor), (&s.till, &own)] {
        let next = s.pull(till, Some(cursor)).await;
        let changes = next["changes"].as_array().unwrap();
        assert_eq!(changes.len(), 1, "{next}");
        assert_eq!(changes[0]["entity"], "staff_profile");
        assert_eq!(changes[0]["id"], id(10));
        assert_eq!(changes[0]["action"], "upsert");
        assert_eq!(changes[0]["staffProfile"]["lockState"], "hard");
    }

    // The device is the only actor of the entry, and the entry says what happened.
    let audits = s.audits().await;
    assert_eq!(audits.len(), 1);
    assert_eq!(audits[0]["actorDevice"], s.till.device.device);
    assert_eq!(audits[0]["actorStaff"], Value::Null);
    assert_eq!(audits[0]["entity"], id(10));
    assert_eq!(audits[0]["before"], Value::Null);
    assert_eq!(
        audits[0]["after"],
        json!({"event": "hard_lock", "applied": true})
    );

    // A manager releases the lock by setting the PIN again, and that reaches the tills too.
    set_pin(&s.f, &s.owner, 10).await;
    assert_eq!(s.lock_state(10).await, "none");
    let released = s.pull(&s.other, Some(&cursor)).await;
    let latest = released["changes"]
        .as_array()
        .unwrap()
        .last()
        .unwrap()
        .clone();
    assert_eq!(latest["staffProfile"]["lockState"], "none");
}

#[tokio::test]
async fn a_report_that_changes_nothing_stamps_nothing_and_is_still_audited() {
    let mut s = lock_shop().await;
    let tenant = s.f.tenant().await;
    let before = s.f.version(&tenant).await;

    // A timed lock is kept as an operation and changes nothing. A report from before the last
    // `setStaffPin` loses to the PIN. Profile 11 is not in the pull of outlet 1, profile 12 has no
    // PIN, profile 13 is deactivated, and the last id is no profile at all.
    let reports = [
        (10, "timed_lock", LATER),
        (10, "hard_lock", EARLIER),
        (11, "hard_lock", LATER),
        (12, "hard_lock", LATER),
        (13, "hard_lock", LATER),
        (99, "hard_lock", LATER),
    ];
    let reply = s.report(&reports).await;
    assert_eq!(statuses(&reply), ["applied"; 6]);
    assert_eq!(acked(&reply), 6);
    for staff in [10, 11, 12, 13] {
        assert_eq!(s.lock_state(staff).await, "none", "{staff}");
    }
    assert_eq!(s.f.version(&tenant).await, before);
    let audits = s.audits().await;
    assert_eq!(audits.len(), 6);
    assert!(
        audits
            .iter()
            .all(|audit| audit["after"]["applied"] == false)
    );
    assert_eq!(audits[0]["after"]["event"], "timed_lock");
    assert_eq!(audits[1]["after"]["event"], "hard_lock");
    // No PIN, verifier or payload text is in an entry.
    assert!(
        audits
            .iter()
            .all(|audit| audit["after"].as_object().unwrap().len() == 2)
    );
}

#[tokio::test]
async fn a_hard_lock_from_a_revoked_device_changes_nothing() {
    let mut s = lock_shop().await;
    let tenant = s.f.tenant().await;
    ok(&s
        .f
        .post(&revoke_path(&s.till.device.device), &s.owner, &json!({}))
        .await);
    let before = s.f.version(&tenant).await;

    // The revoked device may still hand over its outbox, and the operation is stored, but the lock
    // is not applied.
    let reply = s.report(&[(10, "hard_lock", LATER)]).await;
    assert_eq!(statuses(&reply), ["applied"]);
    assert_eq!(ok(&reply)["deviceState"]["status"], "revoked");
    assert_eq!(s.lock_state(10).await, "none");
    assert_eq!(s.f.version(&tenant).await, before);
    let audits = s.audits().await;
    assert_eq!(audits.len(), 1);
    assert_eq!(audits[0]["after"]["applied"], false);
}

#[tokio::test]
async fn a_profile_that_is_locked_already_is_not_stamped_again() {
    let mut s = lock_shop().await;
    let tenant = s.f.tenant().await;
    let epoch = s.till.device.epoch.clone();
    ok(&s.report(&[(10, "hard_lock", LATER)]).await);
    let locked_at: String =
        s.f.scalar(&format!(
            "select locked_at::text from staff where id = '{}'",
            id(10)
        ))
        .await;
    let after_first = s.f.version(&tenant).await;

    // The same lock reported again by another till and by the same till.
    let second = lock_op(&epoch, (2, 2), &id(10), "hard_lock", LATER);
    let reply = s.f.push(&s.till, &[second], 0).await;
    assert_eq!(statuses(&reply), ["applied"]);
    let third = lock_op(&s.other.device.epoch, (1, 50), &id(10), "hard_lock", LATER);
    let reply = s.f.push(&s.other, &[third], 0).await;
    assert_eq!(statuses(&reply), ["applied"]);

    assert_eq!(s.f.version(&tenant).await, after_first);
    let still: String =
        s.f.scalar(&format!(
            "select locked_at::text from staff where id = '{}'",
            id(10)
        ))
        .await;
    assert_eq!(still, locked_at);
    let applied: Vec<bool> = s
        .audits()
        .await
        .iter()
        .map(|audit| audit["after"]["applied"].as_bool().unwrap())
        .collect();
    assert_eq!(applied, [true, false, false]);
}

#[tokio::test]
async fn a_batch_stamps_each_profile_it_locked_once_after_all_operations() {
    let mut s = lock_shop().await;
    // Profile 12 works in all outlets and needs a PIN to be locked.
    set_pin(&s.f, &s.owner, 12).await;
    let tenant = s.f.tenant().await;
    let before = s.f.version(&tenant).await;

    // Profile 12 twice, with profile 10 between, and one that does not apply.
    let reply = s
        .report(&[
            (12, "hard_lock", LATER),
            (10, "hard_lock", LATER),
            (12, "hard_lock", LATER),
            (11, "hard_lock", LATER),
        ])
        .await;
    assert_eq!(statuses(&reply), ["applied"; 4]);
    assert_eq!(s.lock_state(10).await, "hard");
    assert_eq!(s.lock_state(12).await, "hard");
    assert_eq!(s.lock_state(11).await, "none");
    // One stamp for the profile of outlet 1 and one for the profile of all outlets.
    assert_eq!(s.f.version(&tenant).await, before + 2);
    let stamped: i64 = s
        .f
        .scalar(
            "select count(*) from sync_change
             where entity = 'staff_profile' and version > (select max(v) - 2 from tenant_change_seq)",
        )
        .await;
    assert_eq!(stamped, 2);
}

// The date of the report is read by the database, so a date that does not exist fails the operation
// inside its savepoint: the report is quarantined, and the audit entry it wrote goes with it.
#[tokio::test]
async fn a_report_with_a_date_that_does_not_exist_is_quarantined_with_no_effect() {
    let mut s = lock_shop().await;
    let tenant = s.f.tenant().await;
    let before = s.f.version(&tenant).await;
    let epoch = s.till.device.epoch.clone();
    let broken = lock_op(
        &epoch,
        (1, 1),
        &id(10),
        "hard_lock",
        "2026-13-45T10:00:00.000Z",
    );
    let reply =
        s.f.push(
            &s.till,
            &[broken, lock_op(&epoch, (2, 2), &id(10), "hard_lock", LATER)],
            0,
        )
        .await;
    assert_eq!(statuses(&reply), ["quarantined", "applied"]);
    assert_eq!(error(&results(&reply)[0]).0, "E-200003");
    assert_eq!(acked(&reply), 2);
    assert_eq!(s.lock_state(10).await, "hard");
    assert_eq!(s.f.version(&tenant).await, before + 1);
    // Only the report that was applied has an entry.
    assert_eq!(s.audits().await.len(), 1);
}

#[tokio::test]
async fn an_operation_that_is_not_the_shape_of_its_payload_is_quarantined() {
    let mut s = shop().await;
    let epoch = s.till.device.epoch.clone();
    let mut array = op(&epoch, 1, 1);
    array["staffLockReport"] = json!([id(5001), id(20), "timed_lock", 3, NOW]);
    let mut upper_staff = op(&epoch, 2, 2);
    upper_staff["staffLockReport"]["staffId"] = json!(id(20).to_uppercase());
    let mut upper_event = op(&epoch, 3, 3);
    upper_event["staffLockReport"]["id"] = json!(id(5003).to_uppercase());

    let reply =
        s.f.push(&s.till, &[array, upper_staff, upper_event], 0)
            .await;
    assert_eq!(statuses(&reply), ["quarantined"; 3]);
    let fields = [
        "staffLockReport",
        "staffLockReport.staffId",
        "staffLockReport.id",
    ];
    for (result, field) in results(&reply).iter().zip(fields) {
        assert_eq!(error(result), ("E-200003", field));
    }
    let audits: i64 =
        s.f.scalar("select count(*) from audit_event where action = 'staff.lock'")
            .await;
    assert_eq!(audits, 0);
}

// ---- A model of one device against the server ------------------------------------------------

// One request of a device. The server has a state per epoch, which these requests move through:
// the next batch of the outbox (`offset` 0), a batch again after a lost answer or a crash after the
// commit (a negative `offset`, which the server cannot tell apart), a batch that skips ahead after
// lost ops (a positive one), a clone that sends other content for a sequence (a `variant` above 0)
// a batch whose operations arrive out of order (`reversed`) and a batch whose next new operation
// carries the id of one that was applied already (`reuse`).
//
// A failure prints the steps it shrank to. `PROPTEST_RNG_SEED` with that value, and the steps in the
// panic, reproduce it.
#[derive(Clone, Debug)]
struct Step {
    // Where the batch starts, relative to the sequence the server expects next.
    offset: i8,
    // The content of each operation of the batch. 0 is what the device queued.
    variants: Vec<u8>,
    reversed: bool,
    // The first operation that is new to the server takes the id of the last one it applied.
    reuse: bool,
}

fn step() -> impl Strategy<Value = Step> {
    (
        prop_oneof![6 => Just(0i8), 2 => -3i8..0, 2 => 1i8..4],
        vec(prop_oneof![9 => Just(0u8), 1 => 1u8..3], 1..6),
        prop::bool::weighted(0.1),
        prop::bool::weighted(0.15),
    )
        .prop_map(|(offset, variants, reversed, reuse)| Step {
            offset,
            variants,
            reversed,
            reuse,
        })
}

#[derive(Debug, PartialEq)]
enum Expect {
    Applied,
    Duplicate,
    Clash,
    Skipped,
}

// What an operation of a batch carries: the content a device queued, or the id of an operation
// that was applied at another sequence. The second is stored as a clash, which is acknowledged, so
// the device does not send it again.
#[derive(Clone, Copy)]
enum Content {
    Variant(u8),
    // The number of the operation whose id it takes.
    ReusedId(u32),
}

// What the server holds at a sequence.
#[derive(Clone, Copy, PartialEq)]
enum Slot {
    Applied(u8),
    Clash,
}

// What the server must hold, written down without looking at the server: what is stored at each
// sequence, in order, and the ops that were set aside as a clash, each once however often it came:
// the sequence, and the variant or none for a reused id.
#[derive(Default)]
struct Model {
    stored: Vec<Slot>,
    clashes: HashSet<(i64, Option<u8>)>,
}

impl Model {
    fn push(&mut self, ops: &[(i64, Content)]) -> Vec<Expect> {
        let mut expected = Vec::with_capacity(ops.len());
        let mut stopped = false;
        for &(sequence, content) in ops {
            let acked = self.stored.len() as i64;
            expected.push(if stopped {
                Expect::Skipped
            } else if sequence <= acked {
                match (self.stored[sequence as usize - 1], content) {
                    (Slot::Applied(held), Content::Variant(sent)) if held == sent => {
                        Expect::Duplicate
                    }
                    (_, content) => {
                        self.clashes.insert((
                            sequence,
                            match content {
                                Content::Variant(sent) => Some(sent),
                                Content::ReusedId(_) => None,
                            },
                        ));
                        Expect::Clash
                    }
                }
            } else if sequence == acked + 1 {
                match content {
                    Content::Variant(variant) => {
                        self.stored.push(Slot::Applied(variant));
                        Expect::Applied
                    }
                    Content::ReusedId(_) => {
                        self.stored.push(Slot::Clash);
                        self.clashes.insert((sequence, None));
                        Expect::Clash
                    }
                }
            } else {
                stopped = true;
                Expect::Skipped
            });
        }
        expected
    }

    // The content and sequence of the last operation that was applied.
    fn last_applied(&self) -> Option<(i64, u8)> {
        self.stored
            .iter()
            .enumerate()
            .rev()
            .find_map(|(index, slot)| match slot {
                Slot::Applied(variant) => Some((index as i64 + 1, *variant)),
                Slot::Clash => None,
            })
    }
}

// The id of the operation with this content at this sequence. The case number keeps the ids of two
// cases apart, since an id is applied once in a tenant.
fn model_op_number(case: u32, sequence: i64, variant: u8) -> u32 {
    case * 1000 + sequence as u32 * 8 + u32::from(variant)
}

async fn run_case(
    f: &mut Fixture,
    owner: &SignedIn,
    device: &str,
    case: u32,
    steps: &[Step],
) -> Result<(), TestCaseError> {
    // A new epoch is a device with no sequence yet, and the letter limit of the outlet is not used.
    let till = f.till_of(owner, 1, &KEY_A, Some(device)).await;
    let epoch = till.device.epoch.clone();
    let mut model = Model::default();
    for step in steps {
        let start = (model.stored.len() as i64 + 1 + i64::from(step.offset)).max(1);
        let next = model.stored.len() as i64 + 1;
        // An id twice in one request is refused whole, so the applied op must not be in the batch.
        let reused = model
            .last_applied()
            .filter(|&(applied, _)| step.reuse && applied < start);
        let mut ops: Vec<(i64, Content)> = (start..)
            .zip(step.variants.iter().copied())
            .map(|(sequence, variant)| match reused {
                Some((applied, content)) if sequence == next => (
                    sequence,
                    Content::ReusedId(model_op_number(case, applied, content)),
                ),
                _ => (sequence, Content::Variant(variant)),
            })
            .collect();
        if step.reversed {
            ops.reverse();
        }
        let operations: Vec<Value> = ops
            .iter()
            .map(|&(sequence, content)| match content {
                Content::Variant(variant) => {
                    op(&epoch, sequence, model_op_number(case, sequence, variant))
                }
                Content::ReusedId(number) => op(&epoch, sequence, number),
            })
            .collect();
        let reply = f.push(&till, &operations, 0).await;

        if step.reversed && ops.len() > 1 {
            // Out of order is a request that cannot say which sequence it is about.
            prop_assert_eq!(reply.status, StatusCode::BAD_REQUEST);
        } else {
            prop_assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
            let expected = model.push(&ops);
            let results = reply.body["result"]["results"].as_array().unwrap();
            prop_assert_eq!(results.len(), expected.len());
            for (result, expect) in results.iter().zip(&expected) {
                let (status, code) = match expect {
                    Expect::Applied => ("applied", None),
                    Expect::Duplicate => ("duplicate", None),
                    Expect::Clash => ("quarantined", Some("E-200004")),
                    Expect::Skipped => ("not_processed", Some("E-200005")),
                };
                prop_assert_eq!(result["status"].as_str(), Some(status), "{}", result);
                prop_assert_eq!(result["errors"][0]["code"].as_str(), code);
            }
            // The acknowledged sequence is the count of what is stored, so it never passes a gap.
            prop_assert_eq!(
                reply.body["result"]["lastAckedSequence"].as_i64(),
                Some(model.stored.len() as i64)
            );
        }

        // What the server stored: each sequence once, from 1 and without a gap, the applied ones with
        // the content the model says, and no other op of the epoch stored.
        let held: Vec<(i64, String)> = sqlx::query_as(
            "select sequence, op_id::text from sync_operation
             where created_epoch = $1::uuid and outcome = 'applied' order by sequence",
        )
        .bind(&epoch)
        .fetch_all(&mut f.superuser)
        .await
        .unwrap();
        let wanted: Vec<(i64, String)> = model
            .stored
            .iter()
            .zip(1..)
            .filter_map(|(slot, sequence)| match slot {
                Slot::Applied(variant) => {
                    Some((sequence, id(model_op_number(case, sequence, *variant))))
                }
                Slot::Clash => None,
            })
            .collect();
        prop_assert_eq!(held, wanted);
        let all: i64 = f
            .scalar(&format!(
                "select count(*) from sync_operation where created_epoch = '{epoch}'"
            ))
            .await;
        prop_assert_eq!(all, model.stored.len() as i64);
        let aside: i64 = f
            .scalar(&format!(
                "select count(*) from sync_quarantine where created_epoch = '{epoch}'"
            ))
            .await;
        prop_assert_eq!(aside, model.clashes.len() as i64);
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_server_stores_each_operation_once_and_never_acknowledges_past_a_gap() {
    let f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 1, "Kedai 1").await;
    let device = f.till(&owner, 1, &KEY_A).await.device.device;
    let fixture = tokio::sync::Mutex::new(f);
    let cases = std::cell::Cell::new(0u32);
    let handle = tokio::runtime::Handle::current();
    // The runner is sync, so it runs on this thread and each case blocks on the one database. The
    // count keeps the test to a few seconds, and a failing run prints the smallest steps it found.
    let mut runner = TestRunner::new(Config {
        cases: 64,
        max_shrink_iters: 64,
        failure_persistence: None,
        ..Config::default()
    });
    let outcome = tokio::task::block_in_place(|| {
        runner.run(&vec(step(), 1..12), |steps| {
            let case = cases.get() + 1;
            cases.set(case);
            handle.block_on(async {
                let mut f = fixture.lock().await;
                run_case(&mut f, &owner, &device, case, &steps).await
            })
        })
    });
    if let Err(error) = outcome {
        let reason = match error {
            TestError::Fail(reason, steps) => format!("{reason}: {steps:?}"),
            TestError::Abort(reason) => reason.to_string(),
        };
        panic!("{reason}");
    }
}
