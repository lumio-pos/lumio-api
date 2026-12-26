use std::time::Duration;

use axum::http::{Method, StatusCode};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::{Value, json};

use crate::common::{
    APP_SIGN_IN, EMAIL, PASSWORD, REFRESH_DEVICE, Reply, SignedIn, assert_error,
    assert_not_signed_in, bearer,
    device::{
        DEVICES, Enrolled, KEY_A, KEY_B, TestKey, Till, codes_path, device_path, enrol_proof,
        invalid_code, invalid_key, invalid_proof, refresh_proof, revoke_path, wrong_secret,
    },
    fixture::{Fixture, column, commit_later, commit_once_waiting, created, id, ok},
    is_token, key_der, out_of_scope, post_json, request, run, send, sign_up,
    sync::{bill, cash_id, op, statuses, till_shop},
    until_waiting,
};

const MANAGER_EMAIL: &str = "dewi@warungsiti.example";
const CASHIER_EMAIL: &str = "agus@warungsiti.example";
const OTHER_EMAIL: &str = "budi@kopibudi.example";
const CROCKFORD: &str = "0123456789ABCDEFGHJKMNPQRSTVWXYZ";

fn not_found(reply: &Reply) {
    assert_error(reply, StatusCode::NOT_FOUND, "E-170001", "_root");
}

impl Fixture {
    async fn enrolled(&self, who: &SignedIn, outlet: u32, key: &TestKey) -> Enrolled {
        let code = self.code(who, outlet, None).await;
        Enrolled::of(&self.enrol(&code, key, None).await)
    }

    async fn attempts(&mut self, code: &str) -> i16 {
        self.scalar(&format!(
            "select attempts from device_enrolment_code where handle = '{}'",
            &code[..4]
        ))
        .await
    }

    async fn code_is_spent(&mut self, code: &str) -> bool {
        self.scalar(&format!(
            "select used_at is not null from device_enrolment_code where handle = '{}'",
            &code[..4]
        ))
        .await
    }

    async fn code_is_ended(&mut self, code: &str) -> bool {
        self.scalar(&format!(
            "select ended_at is not null from device_enrolment_code where handle = '{}'",
            &code[..4]
        ))
        .await
    }

    async fn codes_for(&mut self, device: &str) -> i64 {
        self.scalar(&format!(
            "select count(*) from device_enrolment_code where device_id = '{device}'"
        ))
        .await
    }

    async fn devices(&mut self) -> i64 {
        self.count("device").await
    }

    // The till with the pair that its refresh token gives.
    async fn renew(&self, till: &Till) -> Till {
        till.renewed(ok(&self.refresh_with(&KEY_A, &till.device).await))
    }

    // Moves back the time since when each used refresh token is spent or over.
    async fn rotated_earlier(&mut self, by: &str) {
        self.run(&format!(
            "update credential set rotated_at = rotated_at - interval '{by}'
               where rotated_at is not null"
        ))
        .await;
    }

    // Every device token as it is stored, with the version of its row, so any write shows.
    async fn device_tokens(&mut self) -> String {
        self.scalar(
            "select string_agg(c.xmin::text || c::text, ' ' order by c.id) from credential c
             where c.device_id is not null",
        )
        .await
    }
}

// Two requests at the same time. The refresh token of the till is locked until both wait: the first
// one for that token, which it has to write, and the second one for the first. `second` may also be
// more than one request.
async fn in_turn<T>(
    f: &Fixture,
    till: &Till,
    first: impl Future<Output = Reply>,
    second: impl Future<Output = T>,
) -> (Reply, T) {
    let token = &till.device.refresh_id;
    let lock = format!("select from credential where id = '{token}' for update");
    let mut held = f.hold(&lock).await;
    let second = async {
        let mut watch = f.db.connect("postgres").await;
        until_waiting(&mut watch, 1).await;
        second.await
    };
    let (one, two, ()) = tokio::join!(first, second, commit_once_waiting(f, &mut held, 2));
    (one, two)
}

#[tokio::test]
async fn a_manager_makes_a_code_and_a_till_enrols_with_it() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 1, "Kedai 1").await;

    let reply = f.post(&codes_path(1), &owner, &json!({})).await;
    let made = created(&reply);
    let code = made["code"].as_str().unwrap().to_owned();
    assert_eq!(code.len(), 10);
    assert!(code.chars().all(|c| CROCKFORD.contains(c)), "{code}");
    assert_eq!(made["outletId"], id(1));
    assert_eq!(made["deviceId"], Value::Null);
    let lifetime: f64 = f
        .scalar(
            "select extract(epoch from expires_at - created_at)::float8 from device_enrolment_code",
        )
        .await;
    assert!((599.0..=601.0).contains(&lifetime), "{lifetime}");
    // Only the hash of the code is kept, and the handle that finds the row.
    let stored: i64 = f
        .scalar(&format!(
            "select count(*) from device_enrolment_code
             where handle = '{}' and secret_hash = sha256(convert_to('{code}', 'UTF8'))",
            &code[..4]
        ))
        .await;
    assert_eq!(stored, 1);

    // The till types it in lower case with a hyphen, and the proof covers what it typed.
    let typed = format!("{}-{}", code[..4].to_lowercase(), code[4..].to_lowercase());
    let reply = f.enrol(&typed, &KEY_A, None).await;
    let result = created(&reply);
    let device = &result["device"];
    assert_eq!(device["name"], "Till A");
    assert_eq!(device["deviceLetter"], "A");
    assert_eq!(device["state"], "active");
    assert_eq!(device["outletId"], id(1));
    assert_eq!(device["revokedAt"], Value::Null);
    assert_eq!(device["lastSyncAt"], Value::Null);
    assert_eq!(result["outletName"], "Kedai 1");
    assert_eq!(result["deviceEpoch"].as_str().unwrap().len(), 36);
    let tokens = &result["tokens"];
    let access = tokens["accessToken"].as_str().unwrap();
    let refresh = tokens["refreshToken"].as_str().unwrap();
    assert!(is_token(access) && is_token(refresh));
    let device_id = device["id"].as_str().unwrap().to_owned();
    let refresh_id: String = f
        .scalar(&format!(
            "select id::text from credential where device_id = '{device_id}' and kind = 'device_refresh'"
        ))
        .await;
    assert_eq!(tokens["refreshTokenId"], refresh_id);
    assert!(f.code_is_spent(&code).await);

    // The device wrote the entry itself, and no entry holds the code or a token.
    let by_device: i64 = f
        .scalar(&format!(
            "select count(*) from audit_event where action = 'device.enrol'
             and actor_staff_id is null and actor_device_id = '{device_id}'"
        ))
        .await;
    assert_eq!(by_device, 1);
    assert_eq!(f.audit_entries("enrolment_code.create").await, 1);
    let leaks: i64 = f
        .scalar(&format!(
            "select count(*) from audit_event
             where before::text ilike '%{code}%' or after::text ilike '%{code}%'
                or after::text ilike '%{access}%'"
        ))
        .await;
    assert_eq!(leaks, 0);

    // The code works once.
    invalid_code(&f.enrol(&typed, &KEY_A, None).await);
    assert_eq!(f.devices().await, 1);

    // The second till of the outlet gets the next letter.
    let second = f.enrolled(&owner, 1, &KEY_B).await;
    assert_eq!(second.letter, "B");

    // A device token is no back-office credential.
    assert_not_signed_in(&send(&f.app, bearer(Method::GET, "/outlets", access)).await);
    assert_not_signed_in(&send(&f.app, bearer(Method::GET, "/auth/get-session", access)).await);
    assert_not_signed_in(&send(&f.app, bearer(Method::GET, "/outlets", refresh)).await);

    // An owner-app access token is no refresh token of a device.
    let app_tokens = post_json(
        &f.app,
        APP_SIGN_IN,
        json!({"email": EMAIL, "password": PASSWORD}),
    )
    .await;
    let app_access = ok(&app_tokens)["accessToken"].as_str().unwrap().to_owned();
    let proof = refresh_proof(&KEY_A, &device_id, &refresh_id);
    invalid_proof(&f.refresh(&app_access, &proof).await);
}

#[tokio::test]
async fn five_wrong_secrets_end_a_code_and_every_dead_code_answers_alike() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 1, "Kedai 1").await;

    let code = f.code(&owner, 1, None).await;
    let wrong = wrong_secret(&code);
    for tries in 1..=5 {
        invalid_code(&f.enrol(&wrong, &KEY_A, None).await);
        assert_eq!(f.attempts(&code).await, tries);
    }
    // The right secret is too late, and is not counted as a sixth.
    invalid_code(&f.enrol(&code, &KEY_A, None).await);
    assert_eq!(f.attempts(&code).await, 5);
    assert_eq!(f.devices().await, 0);

    let unknown = f.enrol("ZZZZZZZZZZ", &KEY_A, None).await;
    invalid_code(&unknown);
    let mut dead = vec![
        ("exhausted", f.enrol(&code, &KEY_A, None).await),
        ("badly shaped", f.enrol("!!", &KEY_A, None).await),
        ("empty", f.enrol("", &KEY_A, None).await),
        ("too long", f.enrol(&"A".repeat(500), &KEY_A, None).await),
    ];
    let expired = f.code(&owner, 1, None).await;
    f.run(&format!(
        "update device_enrolment_code set expires_at = now() - interval '1 second'
         where handle = '{}'",
        &expired[..4]
    ))
    .await;
    dead.push(("expired", f.enrol(&expired, &KEY_A, None).await));
    let used = f.code(&owner, 1, None).await;
    created(&f.enrol(&used, &KEY_A, None).await);
    dead.push(("used", f.enrol(&used, &KEY_B, None).await));
    // A code for a device is ended by the next code for it.
    let device = f.enrolled(&owner, 1, &KEY_B).await.device;
    let replaced = f.code(&owner, 1, Some(&device)).await;
    f.code(&owner, 1, Some(&device)).await;
    dead.push(("replaced", f.enrol(&replaced, &KEY_A, Some(&device)).await));
    for (kind, reply) in &dead {
        invalid_code(reply);
        assert_eq!(reply.body["errors"], unknown.body["errors"], "{kind}");
        assert_eq!(reply.body["message"], unknown.body["message"], "{kind}");
    }
}

#[tokio::test]
async fn a_bad_key_or_proof_leaves_the_code_usable_and_uncounted() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 1, "Kedai 1").await;
    let code = f.code(&owner, 1, None).await;

    let proof = enrol_proof(&KEY_A, &code);
    let off_curve = {
        let mut der = key_der(KEY_A.public);
        der[90] ^= 1;
        STANDARD.encode(der)
    };

    let keys_and_proofs = [
        ("not base64", "not base64".to_owned(), proof.clone()),
        ("off the curve", off_curve, proof.clone()),
        ("another key", KEY_B.public.trim().to_owned(), proof),
        (
            "another code",
            KEY_A.public.trim().to_owned(),
            enrol_proof(&KEY_A, "ZZZZZZZZZZ"),
        ),
    ];
    for (what, key, proof) in keys_and_proofs {
        let reply = f
            .enrol_with(json!({"code": code, "publicKey": key, "proof": proof}))
            .await;
        invalid_key(&reply);
        assert_eq!(f.attempts(&code).await, 0, "{what}");
        assert!(!f.code_is_spent(&code).await, "{what}");
    }
    assert_eq!(f.devices().await, 0);

    created(&f.enrol(&code, &KEY_A, None).await);
    assert_eq!(f.devices().await, 1);
}

#[tokio::test]
async fn a_body_of_the_wrong_shape_is_refused_before_the_code_is_looked_at() {
    let f = Fixture::signed_up().await;
    for body in [
        json!({}),
        json!({"code": "ABCD", "publicKey": KEY_A.public.trim()}),
        json!({"code": 7, "publicKey": KEY_A.public.trim(), "proof": "x"}),
    ] {
        let reply = f.enrol_with(body).await;
        assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{}", reply.body);
        assert_eq!(reply.body["errors"][0]["code"], "E-100005");
    }
    let bad_device = f
        .enrol_with(json!({
            "code": "ABCD", "publicKey": KEY_A.public.trim(), "proof": "x", "deviceId": "not-a-uuid",
        }))
        .await;
    assert_error(&bad_device, StatusCode::BAD_REQUEST, "E-100005", "deviceId");
    for refresh in [json!({}), json!({"refreshToken": 7, "proof": "z"})] {
        let reply = post_json(&f.app, REFRESH_DEVICE, refresh).await;
        assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{}", reply.body);
    }
}

#[tokio::test]
async fn a_code_for_a_device_enrols_it_again_with_a_new_key_and_epoch() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 1, "Kedai 1").await;
    f.add_outlet(&owner, 2, "Kedai 2").await;
    let first = f.enrolled(&owner, 1, &KEY_A).await;
    let second = f.enrolled(&owner, 1, &KEY_B).await;
    assert_eq!((first.letter.as_str(), second.letter.as_str()), ("A", "B"));

    // The code that names a device needs that device, and a wrong id is not a guess.
    let code = f.code(&owner, 1, Some(&first.device)).await;
    invalid_code(&f.enrol(&code, &KEY_B, None).await);
    invalid_code(&f.enrol(&code, &KEY_B, Some(&second.device)).await);
    assert_eq!(f.attempts(&code).await, 0);

    let reply = f.enrol(&code, &KEY_B, Some(&first.device)).await;
    let again = Enrolled::of(&reply);
    assert_eq!(again.device, first.device);
    assert_ne!(again.epoch, first.epoch);
    assert_eq!(again.letter, "A");
    assert_eq!(created(&reply)["device"]["name"], "Till A");
    assert_eq!(f.devices().await, 2);

    // The history keeps both enrolments, and the device holds the new key.
    let history: i64 = f
        .scalar(&format!(
            "select count(distinct epoch) from device_enrolment where device_id = '{}'",
            first.device
        ))
        .await;
    assert_eq!(history, 2);
    let key: bool = f
        .scalar(&format!(
            "select public_key = decode('{}', 'base64') from device where id = '{}'",
            KEY_B.public.trim(),
            first.device
        ))
        .await;
    assert!(key);
    let (before, after) = f.audit_values("device.reenrol").await;
    assert_eq!(before.unwrap()["outletId"], id(1));
    assert_eq!(after.unwrap()["deviceLetter"], "A");

    // The old credentials are gone at once, and only the new pair is left.
    let credentials: i64 = f
        .scalar(&format!(
            "select count(*) from credential where device_id = '{}'",
            first.device
        ))
        .await;
    assert_eq!(credentials, 2);
    let old_proof = refresh_proof(&KEY_B, &first.device, &first.refresh_id);
    invalid_proof(&f.refresh(&first.refresh, &old_proof).await);
    ok(&f.refresh_with(&KEY_B, &again).await);

    // A device that moves takes a letter of the other outlet as a new device does.
    let held = f.enrolled(&owner, 2, &KEY_A).await;
    assert_eq!(held.letter, "A");
    let code = f.code(&owner, 2, Some(&second.device)).await;
    let moved = created(&f.enrol(&code, &KEY_A, Some(&second.device)).await).clone();
    assert_eq!(moved["device"]["outletId"], id(2));
    assert_eq!(moved["device"]["deviceLetter"], "B");
    assert_eq!(moved["outletName"], "Kedai 2");
    // Its old letter is not used again, because the numbers it printed there start with it.
    let third = f.enrolled(&owner, 1, &KEY_B).await;
    assert_eq!(third.letter, "C");

    // The audit entry of a move keeps the letter the device had.
    let code = f.code(&owner, 1, Some(&held.device)).await;
    created(&f.enrol(&code, &KEY_A, Some(&held.device)).await);
    let (before, after) = f.audit_values("device.reenrol").await;
    assert_eq!(
        before,
        Some(json!({"outletId": id(2), "deviceLetter": "A"}))
    );
    assert_eq!(after, Some(json!({"outletId": id(1), "deviceLetter": "D"})));

    // A device that comes back gets the letter it had there, so moving does not use them up.
    for (outlet, letter) in [(2, "A"), (1, "D")] {
        let code = f.code(&owner, outlet, Some(&held.device)).await;
        let back = created(&f.enrol(&code, &KEY_A, Some(&held.device)).await).clone();
        assert_eq!(back["device"]["deviceLetter"], letter);
    }

    // A revoked device is not enrolled again, and a code made before the revoke dies with it.
    let before_revoke = f.code(&owner, 1, Some(&first.device)).await;
    f.run(&format!(
        "update device set revoked_at = now() where id = '{}'",
        first.device
    ))
    .await;
    invalid_code(&f.enrol(&before_revoke, &KEY_A, Some(&first.device)).await);
    let reply = f
        .post(&codes_path(1), &owner, &json!({"deviceId": first.device}))
        .await;
    assert_error(&reply, StatusCode::FORBIDDEN, "E-170005", "_root");
}

#[tokio::test]
async fn a_till_that_sends_its_live_id_needs_a_code_made_for_it() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 1, "Kedai 1").await;
    let till = f.enrolled(&owner, 1, &KEY_A).await;

    // As a new device it would get an epoch under which nothing it queued can be booked.
    let code = f.code(&owner, 1, None).await;
    invalid_code(&f.enrol(&code, &KEY_B, Some(&till.device)).await);
    assert!(!f.code_is_spent(&code).await);
    assert_eq!(f.attempts(&code).await, 0);
    assert_eq!(f.devices().await, 1);

    // Another tenant learns nothing from the id.
    sign_up(&f.app, &mut f.inbox, OTHER_EMAIL).await;
    let other = f.sign_in(OTHER_EMAIL).await;
    f.add_outlet(&other, 2, "Kedai 2").await;
    let theirs = f.code(&other, 2, None).await;
    created(&f.enrol(&theirs, &KEY_B, Some(&till.device)).await);

    let again = f.till_of(&owner, 1, &KEY_B, Some(&till.device)).await;
    let reply = f.push(&again, &[op(&till.epoch, 1, 1)], 0).await;
    assert_eq!(statuses(&reply), ["applied"]);

    // A revoked till is a new device with the same code.
    ok(&f.revoke(&till.device, &owner).await);
    created(&f.enrol(&code, &KEY_A, Some(&till.device)).await);
}

#[tokio::test]
async fn a_new_till_gets_a_letter_that_no_till_of_the_outlet_had_while_there_is_one() {
    let (mut f, owner, first, ctx) = till_shop(&["Kedai 1", "Kedai 2"]).await;
    let cash = cash_id(&mut f).await;
    let sold = [ctx.open(1, 1, 0), ctx.sale(2, bill(&ctx, &cash, 1, 1))];
    assert_eq!(statuses(&f.push(&first, &sold, 0).await), ["applied"; 2]);
    ok(&f.revoke(&first.device.device, &owner).await);

    let second = f.enrolled(&owner, 1, &KEY_B).await;
    assert_eq!(second.letter, "B");
    ok(&f.revoke(&second.device, &owner).await);
    // Another outlet starts with its own letters.
    assert_eq!(f.enrolled(&owner, 2, &KEY_B).await.letter, "A");

    f.add_devices(
        1,
        &[
            "C", "D", "E", "F", "G", "H", "I", "J", "K", "L", "M", "N", "O", "P", "Q", "R", "S",
            "T", "U", "V", "W", "X", "Y", "Z",
        ],
    )
    .await;
    // C was given out the longest ago, and it is still in use.
    f.run(
        "update device set enrolled_at = now() - interval '1 year' where device_letter = 'C';
         update device set revoked_at = now() where device_letter = 'D'",
    )
    .await;
    // All 26 were used. The letters of the tills that are gone come back, those without a sale
    // first, and of these the one that was given out the longest ago.
    for letter in ["B", "D", "A"] {
        assert_eq!(f.enrolled(&owner, 1, &KEY_B).await.letter, letter);
    }
    let reply = f.post(&codes_path(1), &owner, &json!({})).await;
    assert_error(&reply, StatusCode::CONFLICT, "E-170006", "_root");
}

#[tokio::test]
async fn the_27th_device_of_an_outlet_gets_e_170006_until_one_is_revoked() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 1, "Kedai 1").await;
    f.add_devices(
        1,
        &[
            "A", "B", "C", "D", "E", "F", "G", "H", "I", "J", "K", "L", "M", "N", "O", "P", "Q",
            "R", "S", "T", "U", "V", "W", "X", "Y",
        ],
    )
    .await;

    // A code made while a letter was free is refused when the last one is taken meanwhile, and it
    // is not spent.
    let code = f.code(&owner, 1, None).await;
    f.add_devices(1, &["Z"]).await;
    let reply = f.enrol(&code, &KEY_B, None).await;
    assert_error(&reply, StatusCode::CONFLICT, "E-170006", "_root");
    assert!(!f.code_is_spent(&code).await);
    assert_eq!(f.devices().await, 26);
    let reply = f.post(&codes_path(1), &owner, &json!({})).await;
    assert_error(&reply, StatusCode::CONFLICT, "E-170006", "_root");

    f.run("update device set revoked_at = now() where device_letter = 'C'")
        .await;
    let enrolled = Enrolled::of(&f.enrol(&code, &KEY_B, None).await);
    assert_eq!(enrolled.letter, "C");
    assert_eq!(f.devices().await, 27);
}

#[tokio::test]
async fn a_code_is_made_only_by_who_may_and_for_what_may_have_one() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 1, "Kedai 1").await;
    f.add_outlet(&owner, 2, "Kedai 2").await;
    f.add_outlet(&owner, 3, "Kedai 3").await;
    let device = f.enrolled(&owner, 1, &KEY_A).await.device;

    // Without a session, without the permission, outside the outlets the user works in.
    let without = send(&f.app, request(Method::POST, &codes_path(1), None, None)).await;
    assert_not_signed_in(&without);
    let cashier = f.add_staff(CASHIER_EMAIL, "Cashier", &[]).await;
    let reply = f.post(&codes_path(1), &cashier, &json!({})).await;
    assert_error(&reply, StatusCode::FORBIDDEN, "E-110011", "_root");
    let outlet_2 = id(2);
    let manager = f
        .add_staff(MANAGER_EMAIL, "Manager", &[outlet_2.as_str()])
        .await;
    let reply = f.post(&codes_path(1), &manager, &json!({})).await;
    assert_error(&reply, StatusCode::FORBIDDEN, "E-180002", "_root");
    // An outlet that does not exist is not found, also for a user who works in some outlets only.
    let reply = f.post(&codes_path(99), &manager, &json!({})).await;
    assert_error(&reply, StatusCode::NOT_FOUND, "E-180001", "_root");
    created(&f.post(&codes_path(2), &manager, &json!({})).await);
    // A device of an outlet the manager does not work in does not exist for them.
    let reply = f
        .post(&codes_path(2), &manager, &json!({"deviceId": device}))
        .await;
    assert_error(&reply, StatusCode::NOT_FOUND, "E-170001", "_root");
    assert_eq!(f.codes_for(&device).await, 0);

    // A body or an outlet that does not exist.
    let reply = f
        .post(&codes_path(2), &owner, &json!({"deviceId": "not-a-uuid"}))
        .await;
    assert_error(&reply, StatusCode::BAD_REQUEST, "E-100005", "deviceId");
    let reply = f.post(&codes_path(99), &owner, &json!({})).await;
    assert_error(&reply, StatusCode::NOT_FOUND, "E-180001", "_root");
    let reply = f
        .post(&codes_path(2), &owner, &json!({"deviceId": id(99)}))
        .await;
    assert_error(&reply, StatusCode::NOT_FOUND, "E-170001", "_root");

    // An archived outlet takes no code, and a code made before the archive enrols nothing.
    let code = f.code(&owner, 3, None).await;
    ok(&f
        .post(&format!("/outlets/{}/archive", id(3)), &owner, &json!({}))
        .await);
    let reply = f.post(&codes_path(3), &owner, &json!({})).await;
    assert_error(&reply, StatusCode::CONFLICT, "E-180004", "_root");
    let reply = f.enrol(&code, &KEY_B, None).await;
    assert_error(&reply, StatusCode::CONFLICT, "E-180004", "_root");
    assert!(!f.code_is_spent(&code).await);

    // A tenant that is read-only gets no code for a new device, and can still enrol again one
    // that it has.
    f.run("update subscription set trial_ends_at = now() - interval '8 days'")
        .await;
    let reply = f.post(&codes_path(1), &owner, &json!({})).await;
    assert_error(&reply, StatusCode::FORBIDDEN, "E-100010", "_root");
    let again = f.code(&owner, 1, Some(&device)).await;
    created(&f.enrol(&again, &KEY_B, Some(&device)).await);
}

#[tokio::test]
async fn two_enrolments_with_one_code_make_one_device_and_two_codes_make_two_letters() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 1, "Kedai 1").await;

    for round in 1..=3 {
        let code = f.code(&owner, 1, None).await;
        let (one, two) = tokio::join!(f.enrol(&code, &KEY_A, None), f.enrol(&code, &KEY_B, None));
        let mut statuses = [one.status, two.status];
        statuses.sort();
        assert_eq!(
            statuses,
            [StatusCode::CREATED, StatusCode::BAD_REQUEST],
            "round {round}: {} {}",
            one.body,
            two.body
        );
        let refused = if one.status == StatusCode::CREATED {
            &two
        } else {
            &one
        };
        invalid_code(refused);
        assert_eq!(f.devices().await, round);
    }

    let (first, second) = (f.code(&owner, 1, None).await, f.code(&owner, 1, None).await);
    let (one, two) = tokio::join!(
        f.enrol(&first, &KEY_A, None),
        f.enrol(&second, &KEY_B, None)
    );
    let mut letters = [Enrolled::of(&one).letter, Enrolled::of(&two).letter];
    letters.sort();
    assert_eq!(letters, ["D", "E"]);
    let distinct: i64 = f
        .scalar("select count(distinct device_letter) from device")
        .await;
    assert_eq!(distinct, 5);
}

#[tokio::test]
async fn a_refresh_needs_a_valid_proof_and_a_bad_one_changes_nothing() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 1, "Kedai 1").await;
    let device = f.enrolled(&owner, 1, &KEY_A).await;
    let other = f.enrolled(&owner, 1, &KEY_B).await;

    // Refused alike: another key, another device, another token id, a token of nobody, no token.
    let wrong_proofs = [
        refresh_proof(&KEY_B, &device.device, &device.refresh_id),
        refresh_proof(&KEY_A, &other.device, &device.refresh_id),
        refresh_proof(&KEY_A, &device.device, &other.refresh_id),
        enrol_proof(&KEY_A, "ABCDEFGHJK"),
        String::new(),
    ];
    for proof in &wrong_proofs {
        invalid_proof(&f.refresh(&device.refresh, proof).await);
    }
    let proof = refresh_proof(&KEY_A, &device.device, &device.refresh_id);
    invalid_proof(&f.refresh(&"0".repeat(64), &proof).await);
    invalid_proof(&f.refresh("short", &proof).await);
    let credentials: i64 = f.count("credential where device_id is not null").await;
    assert_eq!(credentials, 4);

    // The first refresh gives a new pair and a new token id.
    let reply = f.refresh_with(&KEY_A, &device).await;
    let pair = ok(&reply).clone();
    assert!(is_token(pair["accessToken"].as_str().unwrap()));
    assert_ne!(pair["refreshToken"], device.refresh.as_str());
    assert_ne!(pair["refreshTokenId"], device.refresh_id.as_str());
    let renewed = device.renewed(&pair);
    // Only the access token of the new pair is live.
    let live_access: i64 = f
        .scalar(&format!(
            "select count(*) from credential
             where device_id = '{}' and kind = 'device_access' and expires_at > now()",
            device.device
        ))
        .await;
    assert_eq!(live_access, 1);

    // Two minutes after the new pair made a call, the old token is a reuse. With a bad proof it is
    // only refused, and nothing changes.
    ok(&f.status_by(pair["accessToken"].as_str().unwrap()).await);
    f.rotated_earlier("2 minutes").await;
    let tokens = f.device_tokens().await;
    invalid_proof(&f.refresh(&device.refresh, &wrong_proofs[0]).await);
    assert_eq!(f.device_tokens().await, tokens);

    // With a valid proof the family is revoked, and the newest token with it.
    invalid_proof(&f.refresh_with(&KEY_A, &device).await);
    let family: i64 = f
        .scalar(&format!(
            "select count(*) from credential where device_id = '{}'",
            device.device
        ))
        .await;
    assert_eq!(family, 0);
    invalid_proof(&f.refresh_with(&KEY_A, &renewed).await);
    // The device itself is still enrolled, and the other device is untouched.
    assert_eq!(f.devices().await, 2);
    ok(&f.refresh_with(&KEY_B, &other).await);
}

#[tokio::test]
async fn a_till_that_loses_the_answers_of_a_day_stays_signed_in() {
    let (mut f, _, till, _) = till_shop(&["Kedai 1"]).await;
    ok(&f.status_by(&till.access).await);

    // The same token gives a new pair each time, hours after its first use.
    let first = f.renew(&till).await;
    f.rotated_earlier("8 hours").await;
    let second = f.renew(&till).await;
    f.rotated_earlier("8 hours").await;
    let third = f.renew(&till).await;

    for ended in [&till, &first, &second] {
        assert_not_signed_in(&f.status_by(&ended.access).await);
    }
    ok(&f.status_by(&third.access).await);
    f.renew(&third).await;
}

#[tokio::test]
async fn the_first_call_with_a_new_pair_ends_the_old_token() {
    let (mut f, _, till, _) = till_shop(&["Kedai 1"]).await;
    f.renew(&till).await;
    f.rotated_earlier("8 hours").await;
    let pair = f.renew(&till).await;
    // It counts although its body is refused after the sign-in.
    let app = Some("cashier-android");
    let call = f.pull_with(&pair.access, app, &json!({})).await;
    assert_eq!(call.status, StatusCode::BAD_REQUEST, "{}", call.body);

    // The second call writes nothing.
    let tokens = f.device_tokens().await;
    ok(&f.status_by(&pair.access).await);
    assert_eq!(f.device_tokens().await, tokens);

    // For 60 seconds after the call, and not after the exchange hours ago, a late copy of a
    // refresh is only refused.
    f.rotated_earlier("50 seconds").await;
    let tokens = f.device_tokens().await;
    invalid_proof(&f.refresh_with(&KEY_A, &till.device).await);
    assert_eq!(f.device_tokens().await, tokens);
    ok(&f.status_by(&pair.access).await);

    // Then it is a reuse, and the pair in use ends with it.
    f.rotated_earlier("11 seconds").await;
    invalid_proof(&f.refresh_with(&KEY_A, &till.device).await);
    assert_not_signed_in(&f.status_by(&pair.access).await);
    invalid_proof(&f.refresh_with(&KEY_A, &pair.device).await);
}

#[tokio::test]
async fn a_till_goes_on_with_an_earlier_pair_until_a_newer_one_is_used() {
    let (mut f, _, till, _) = till_shop(&["Kedai 1"]).await;
    // The till has the first pair. Late copies of its request gave the other two to nobody.
    let first = f.renew(&till).await;
    let second = f.renew(&till).await;
    f.renew(&till).await;
    assert_not_signed_in(&f.status_by(&first.access).await);
    f.rotated_earlier("8 hours").await;
    f.renew(&first).await;
    // That ended the token before the first pair, and nothing after it. The 60 seconds start only
    // here, so the ended token is refused and the family stays.
    invalid_proof(&f.refresh_with(&KEY_A, &till.device).await);
    let next = f.renew(&second).await;

    invalid_proof(&f.refresh_with(&KEY_A, &first.device).await);
    ok(&f.status_by(&next.access).await);
    invalid_proof(&f.refresh_with(&KEY_A, &second.device).await);
}

#[tokio::test]
async fn a_copy_of_a_till_is_found_also_when_the_two_take_turns() {
    let (mut f, _, till, _) = till_shop(&["Kedai 1"]).await;
    // The copy has the key and the refresh token of the till. Each of the two gets a new pair as
    // long as the other makes no call.
    let copy = f.renew(&till).await;
    let till = f.renew(&till).await;
    let copy = f.renew(&copy).await;
    let till = f.renew(&till).await;
    let copy = f.renew(&copy).await;
    ok(&f.status_by(&copy.access).await);

    // Now the till is refused, and its second try a minute later ends the copy.
    assert_not_signed_in(&f.status_by(&till.access).await);
    invalid_proof(&f.refresh_with(&KEY_A, &till.device).await);
    ok(&f.status_by(&copy.access).await);
    f.rotated_earlier("61 seconds").await;
    invalid_proof(&f.refresh_with(&KEY_A, &till.device).await);
    assert_not_signed_in(&f.status_by(&copy.access).await);
    invalid_proof(&f.refresh_with(&KEY_A, &copy.device).await);
}

#[tokio::test]
async fn a_first_call_and_a_refresh_that_replaces_its_pair_never_both_work() {
    let (f, _, till, _) = till_shop(&["Kedai 1"]).await;

    let pair = f.renew(&till).await;
    let call = f.status_by(&pair.access);
    let refresh = f.refresh_with(&KEY_A, &till.device);
    let (call, refresh) = in_turn(&f, &till, call, refresh).await;
    ok(&call);
    invalid_proof(&refresh);
    ok(&f.status_by(&pair.access).await);

    let till = pair;
    let pair = f.renew(&till).await;
    let refresh = f.refresh_with(&KEY_A, &till.device);
    let call = f.status_by(&pair.access);
    let (refresh, call) = in_turn(&f, &pair, refresh, call).await;
    ok(&refresh);
    assert_not_signed_in(&call);
    // The refused call ended nothing: the token gives one more pair, and that one works.
    let pair = f.renew(&till).await;
    ok(&f.status_by(&pair.access).await);
}

#[tokio::test]
async fn two_first_calls_at_once_both_work_and_of_two_refreshes_the_last_pair_is_live() {
    let (f, _, till, _) = till_shop(&["Kedai 1"]).await;

    let refresh = || f.refresh_with(&KEY_A, &till.device);
    let (one, two) = in_turn(&f, &till, refresh(), refresh()).await;
    let (first, pair) = (till.renewed(ok(&one)), till.renewed(ok(&two)));
    assert_not_signed_in(&f.status_by(&first.access).await);

    let call = || f.status_by(&pair.access);
    let (one, two) = in_turn(&f, &till, call(), call()).await;
    ok(&one);
    ok(&two);
    // The second refresh saw the pair of the first one, so the calls ended that pair too.
    invalid_proof(&f.refresh_with(&KEY_A, &first.device).await);
}

#[tokio::test]
async fn two_reuses_at_once_are_both_refused_and_end_the_family() {
    let (mut f, _, till, _) = till_shop(&["Kedai 1"]).await;
    let first = f.renew(&till).await;
    let second = f.renew(&first).await;
    ok(&f.status_by(&second.access).await);
    f.rotated_earlier("2 minutes").await;

    let one = f.refresh_with(&KEY_A, &till.device);
    let two = f.refresh_with(&KEY_A, &first.device);
    let (one, two) = in_turn(&f, &second, one, two).await;
    invalid_proof(&one);
    invalid_proof(&two);
    assert_not_signed_in(&f.status_by(&second.access).await);
}

// The reuse waits for a refresh token while it deletes the family. A first call that did not lock
// the device would hold its access token, which the reuse deletes next, and wait for the same
// refresh token: a deadlock.
#[tokio::test]
async fn a_reuse_and_two_first_calls_at_once_all_answer_and_the_family_ends() {
    let (mut f, _, till, _) = till_shop(&["Kedai 1"]).await;
    let first = f.renew(&till).await;
    f.renew(&first).await;
    f.rotated_earlier("2 minutes").await;
    let pair = f.renew(&first).await;

    let reuse = f.refresh_with(&KEY_A, &till.device);
    let call = || f.status_by(&pair.access);
    let calls = async { tokio::join!(call(), call()) };
    let (reuse, (one, two)) = in_turn(&f, &first, reuse, calls).await;
    invalid_proof(&reuse);
    assert_not_signed_in(&one);
    assert_not_signed_in(&two);
    invalid_proof(&f.refresh_with(&KEY_A, &pair.device).await);
}

#[tokio::test]
async fn an_enrolment_refuses_the_call_and_the_refresh_that_wait_for_it() {
    let (f, owner, till, _) = till_shop(&["Kedai 1"]).await;
    let device = Some(till.device.device.as_str());

    let pair = f.renew(&till).await;
    let code = f.code(&owner, 1, device).await;
    let enrol = f.enrol(&code, &KEY_A, device);
    let (enrolled, call) = in_turn(&f, &pair, enrol, f.status_by(&pair.access)).await;
    created(&enrolled);
    assert_not_signed_in(&call);

    let till = f.till_of(&owner, 1, &KEY_A, device).await;
    let code = f.code(&owner, 1, device).await;
    let enrol = f.enrol(&code, &KEY_A, device);
    let refresh = f.refresh_with(&KEY_A, &till.device);
    let (enrolled, refresh) = in_turn(&f, &till, enrol, refresh).await;
    created(&enrolled);
    invalid_proof(&refresh);
}

#[tokio::test]
async fn a_refresh_body_is_the_token_and_the_proof_and_nothing_else() {
    let f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 1, "Kedai 1").await;
    let device = f.enrolled(&owner, 1, &KEY_A).await;

    let reply = post_json(
        &f.app,
        REFRESH_DEVICE,
        json!({
            "refreshToken": device.refresh,
            "proof": refresh_proof(&KEY_A, &device.device, &device.refresh_id),
        }),
    )
    .await;
    let pair = ok(&reply);
    assert_ne!(pair["refreshTokenId"], device.refresh_id.as_str());
}

#[tokio::test]
async fn a_revoked_device_refreshes_for_a_push_only_until_it_drains_or_7_days_pass() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 1, "Kedai 1").await;
    let device = f.enrolled(&owner, 1, &KEY_A).await;
    ok(&f
        .post(&revoke_path(&device.device), &owner, &json!({}))
        .await);

    let reply = f.refresh_with(&KEY_A, &device).await;
    let renewed = device.renewed(ok(&reply));

    // A bad proof is a bad proof first, whatever the state of the device.
    let bad = refresh_proof(&KEY_B, &renewed.device, &renewed.refresh_id);
    invalid_proof(&f.refresh(&renewed.refresh, &bad).await);

    f.run(&format!(
        "update device set drained_at = now() where id = '{}'",
        device.device
    ))
    .await;
    let reply = f.refresh_with(&KEY_A, &renewed).await;
    assert_error(&reply, StatusCode::FORBIDDEN, "E-170005", "_root");

    // Not drained, but revoked 7 days ago.
    f.run(&format!(
        "update device set drained_at = null, revoked_at = now() - interval '7 days'
         where id = '{}'",
        device.device
    ))
    .await;
    let reply = f.refresh_with(&KEY_A, &renewed).await;
    assert_error(&reply, StatusCode::FORBIDDEN, "E-170005", "_root");
}

#[tokio::test]
async fn a_revoked_device_that_lost_the_answers_to_its_refreshes_still_pushes() {
    let (mut f, owner, till, ctx) = till_shop(&["Kedai 1"]).await;
    let device = till.device;
    ok(&f.refresh_with(&KEY_A, &device).await);
    f.run(
        "update credential set rotated_at = rotated_at - interval '2 minutes'
           where rotated_at is not null",
    )
    .await;
    ok(&f
        .post(&revoke_path(&device.device), &owner, &json!({}))
        .await);

    // Past the grace, and then a third use.
    ok(&f.refresh_with(&KEY_A, &device).await);
    let reply = f.refresh_with(&KEY_A, &device).await;
    let pair = ok(&reply);
    let renewed = Till {
        device: device.renewed(pair),
        access: pair["accessToken"].as_str().unwrap().to_owned(),
    };
    let reply = f.push(&renewed, &[ctx.open(1, 1, 0)], 0).await;
    assert_eq!(statuses(&reply), ["applied"]);

    // An expired token is still refused.
    f.run(
        "update credential set expires_at = now(), idle_expires_at = now()
           where kind = 'device_refresh'",
    )
    .await;
    invalid_proof(&f.refresh_with(&KEY_A, &device).await);
}

// Five devices in two outlets, each in a known state and with its own name, enrolment and contact.
// Outlet 1: Dapur (active), Bar (locked: no contact for 8 days), Kasir (active), Gudang (revoked,
// and silent for 10 days besides). Outlet 2: Teras (locked: silent for 30 days).
async fn add_listed_devices(f: &mut Fixture) {
    f.add_devices(1, &["A", "B", "C", "D"]).await;
    f.add_devices(2, &["A"]).await;
    for (outlet, letter, name, enrolled, contact, revoked) in [
        (1, "A", "Dapur", "3 days", "1 hour", false),
        (1, "B", "Bar", "2 days", "8 days", false),
        (1, "C", "Kasir", "1 day", "2 days", false),
        (1, "D", "Gudang", "4 days", "10 days", true),
        (2, "A", "Teras", "5 days", "30 days", false),
    ] {
        f.run(&format!(
            "update device set name = '{name}',
                 enrolled_at = now() - interval '{enrolled}',
                 last_contact_at = now() - interval '{contact}',
                 revoked_at = {}
             where outlet_id = '{}' and device_letter = '{letter}'",
            if revoked {
                "now() - interval '1 day'"
            } else {
                "null"
            },
            id(outlet),
        ))
        .await;
    }
}

fn device_names(reply: &Reply) -> Vec<&str> {
    column(ok(reply), "name")
}

// The names of the devices that a list query answers, in order.
async fn names(f: &Fixture, who: &SignedIn, query: &str) -> String {
    let reply = f.get(&format!("{DEVICES}?{query}"), who).await;
    device_names(&reply).join(",")
}

#[tokio::test]
async fn the_list_pages_sorts_and_filters_by_outlet_and_by_state_before_it_pages() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 1, "Kedai 1").await;
    f.add_outlet(&owner, 2, "Kedai 2").await;
    add_listed_devices(&mut f).await;

    assert_eq!(names(&f, &owner, "").await, "Bar,Dapur,Gudang,Kasir,Teras");
    assert_eq!(
        names(&f, &owner, "sort=-name").await,
        "Teras,Kasir,Gudang,Dapur,Bar"
    );
    assert_eq!(
        names(&f, &owner, "sort=enrolledAt").await,
        "Teras,Gudang,Dapur,Bar,Kasir"
    );
    assert_eq!(
        names(&f, &owner, "sort=-enrolledAt").await,
        "Kasir,Bar,Dapur,Gudang,Teras"
    );
    assert_eq!(
        names(&f, &owner, "sort=lastContactAt").await,
        "Teras,Gudang,Bar,Kasir,Dapur"
    );
    assert_eq!(
        names(&f, &owner, "sort=-lastContactAt").await,
        "Dapur,Kasir,Bar,Gudang,Teras"
    );

    // The total counts every device, and a page past the end is empty.
    let page = f.get(&format!("{DEVICES}?pageSize=2&page=2"), &owner).await;
    assert_eq!(device_names(&page), ["Gudang", "Kasir"]);
    assert_eq!(page.body["meta"]["total"], 5);
    assert_eq!(page.body["meta"]["page"], 2);
    assert_eq!(page.body["meta"]["pageSize"], 2);
    assert_eq!(names(&f, &owner, "pageSize=2&page=3").await, "Teras");
    assert_eq!(names(&f, &owner, "pageSize=2&page=4").await, "");

    assert_eq!(
        names(&f, &owner, &format!("outletId={}", id(1))).await,
        "Bar,Dapur,Gudang,Kasir"
    );
    assert_eq!(
        names(&f, &owner, &format!("outletId={}", id(2))).await,
        "Teras"
    );
    assert_eq!(names(&f, &owner, "state=active").await, "Dapur,Kasir");
    assert_eq!(names(&f, &owner, "state=locked").await, "Bar,Teras");
    assert_eq!(names(&f, &owner, "state=revoked").await, "Gudang");
    assert_eq!(
        names(&f, &owner, &format!("state=locked&outletId={}", id(1))).await,
        "Bar"
    );
    // The filter runs before the page is cut: the total and the pages count the matches only.
    let locked = f
        .get(&format!("{DEVICES}?state=locked&pageSize=1&page=2"), &owner)
        .await;
    assert_eq!(device_names(&locked), ["Teras"]);
    assert_eq!(locked.body["meta"]["total"], 2);

    // The limit is 7 days of silence: a minute inside it is active and a minute past it is locked,
    // in the filter and in the field alike.
    f.add_devices(1, &["E", "F"]).await;
    for (letter, name, contact) in [
        (
            "E",
            "Hampir",
            "now() - interval '7 days' + interval '1 minute'",
        ),
        (
            "F",
            "Lewat",
            "now() - interval '7 days' - interval '1 minute'",
        ),
    ] {
        f.run(&format!(
            "update device set name = '{name}', last_contact_at = {contact}
             where outlet_id = '{}' and device_letter = '{letter}'",
            id(1)
        ))
        .await;
    }
    assert_eq!(
        names(&f, &owner, "state=active").await,
        "Dapur,Hampir,Kasir"
    );
    assert_eq!(names(&f, &owner, "state=locked").await, "Bar,Lewat,Teras");
    for (letter, state) in [("E", "active"), ("F", "locked")] {
        let device = f.device_id(1, letter).await;
        assert_eq!(
            ok(&f.get(&device_path(&device), &owner).await)["state"],
            state
        );
    }

    // Devices with the same value come in the order of their ids, in both directions.
    f.run("update device set name = 'Sama'").await;
    let mut by_id = column(ok(&f.get(DEVICES, &owner).await), "id")
        .into_iter()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let mut sorted = by_id.clone();
    sorted.sort();
    assert_eq!(by_id, sorted);
    by_id = column(
        ok(&f.get(&format!("{DEVICES}?sort=-name"), &owner).await),
        "id",
    )
    .into_iter()
    .map(str::to_owned)
    .collect();
    assert_eq!(by_id, sorted);

    for (query, field) in [
        ("sort=outletId", "sort"),
        ("sort=--name", "sort"),
        ("state=asleep", "_root"),
        ("state=", "_root"),
        ("page=0", "page"),
        ("pageSize=0", "pageSize"),
        ("pageSize=201", "pageSize"),
        ("outletId=not-a-uuid", "outletId"),
    ] {
        assert_error(
            &f.get(&format!("{DEVICES}?{query}"), &owner).await,
            StatusCode::BAD_REQUEST,
            "E-100008",
            field,
        );
    }
}

#[tokio::test]
async fn a_device_shows_its_fields_and_none_of_its_secrets() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 1, "Kedai 1").await;
    f.add_devices(1, &["A", "B"]).await;
    f.run(
        "update device set last_contact_at = now() - interval '8 days' where device_letter = 'B'",
    )
    .await;
    let device = f.device_id(1, "B").await;

    let reply = f.get(&device_path(&device), &owner).await;
    let shown = ok(&reply);
    let mut keys: Vec<&str> = shown
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        [
            "createdAt",
            "deviceLetter",
            "enrolledAt",
            "id",
            "lastContactAt",
            "lastSyncAt",
            "name",
            "outletId",
            "pendingOperationCount",
            "revokedAt",
            "state",
            "updatedAt",
        ]
    );
    assert_eq!(shown["id"], device);
    assert_eq!(shown["outletId"], id(1));
    assert_eq!(shown["deviceLetter"], "B");
    assert_eq!(shown["state"], "locked");
    assert_eq!(shown["lastSyncAt"], Value::Null);
    assert_eq!(shown["revokedAt"], Value::Null);
    // A list row is the same object.
    let listed = ok(&f.get(&format!("{DEVICES}?state=locked"), &owner).await).clone();
    assert_eq!(listed, json!([shown]));

    // The sync column is written by the push, so it is set here by hand.
    f.run(&format!(
        "update device set last_sync_at = '2026-12-20T09:00:00Z' where id = '{device}'"
    ))
    .await;
    let reply = f.get(&device_path(&device), &owner).await;
    assert_eq!(ok(&reply)["lastSyncAt"], "2026-12-20T09:00:00.000Z");
}

#[tokio::test]
async fn a_manager_sees_and_changes_only_the_devices_of_their_outlets() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 1, "Kedai 1").await;
    f.add_outlet(&owner, 2, "Kedai 2").await;
    add_listed_devices(&mut f).await;
    let outlet_2 = id(2);
    let manager = f
        .add_staff(MANAGER_EMAIL, "Manager", &[outlet_2.as_str()])
        .await;
    let held = f.device_id(2, "A").await;
    let foreign = f.device_id(1, "A").await;

    // The list holds the outlet they work in, and its total counts only those.
    let list = f.get(DEVICES, &manager).await;
    assert_eq!(device_names(&list), ["Teras"]);
    assert_eq!(list.body["meta"]["total"], 1);
    assert_eq!(
        device_names(
            &f.get(&format!("{DEVICES}?outletId={}", id(2)), &manager)
                .await
        ),
        ["Teras"]
    );
    assert!(
        ok(&f.get(&format!("{DEVICES}?state=active"), &manager).await)
            .as_array()
            .unwrap()
            .is_empty()
    );
    // An outlet they do not work in, one that does not exist and one of another tenant answer alike.
    out_of_scope(
        &f.get(&format!("{DEVICES}?outletId={}", id(1)), &manager)
            .await,
    );
    out_of_scope(
        &f.get(&format!("{DEVICES}?outletId={}", id(99)), &manager)
            .await,
    );
    out_of_scope(
        &f.get(&format!("{DEVICES}?outletId={}", id(99)), &owner)
            .await,
    );

    // A device of another outlet is not found by id, and nothing of it changes.
    not_found(&f.get(&device_path(&foreign), &manager).await);
    not_found(
        &f.patch(&device_path(&foreign), &manager, &json!({"name": "Baru"}))
            .await,
    );
    not_found(&f.post(&revoke_path(&foreign), &manager, &json!({})).await);
    let untouched: i64 = f
        .scalar(&format!(
            "select count(*) from device
             where id = '{foreign}' and name = 'Dapur' and revoked_at is null"
        ))
        .await;
    assert_eq!(untouched, 1);
    assert_eq!(f.audit_entries("device.update").await, 0);
    assert_eq!(f.audit_entries("device.revoke").await, 0);

    // A device of their own outlet they read, rename and revoke.
    assert_eq!(
        ok(&f.get(&device_path(&held), &manager).await)["name"],
        "Teras"
    );
    let renamed = f
        .patch(
            &device_path(&held),
            &manager,
            &json!({"name": "Teras depan"}),
        )
        .await;
    assert_eq!(ok(&renamed)["name"], "Teras depan");
    let revoked = f.post(&revoke_path(&held), &manager, &json!({})).await;
    assert_eq!(ok(&revoked)["state"], "revoked");
    assert_eq!(f.audit_entries("device.update").await, 1);
    assert_eq!(f.audit_entries("device.revoke").await, 1);

    // The owner works in every outlet.
    assert_eq!(device_names(&f.get(DEVICES, &owner).await).len(), 5);
}

#[tokio::test]
async fn another_tenants_devices_never_appear_and_are_not_found() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 1, "Kedai 1").await;
    f.add_devices(1, &["A"]).await;
    sign_up(&f.app, &mut f.inbox, OTHER_EMAIL).await;
    let other = f.sign_in(OTHER_EMAIL).await;
    f.add_outlet(&other, 7, "Kedai Budi").await;
    f.add_devices(7, &["A", "B"]).await;
    let theirs = f.device_id(7, "A").await;

    assert_eq!(device_names(&f.get(DEVICES, &owner).await), ["Till A"]);
    assert_eq!(device_names(&f.get(DEVICES, &other).await).len(), 2);
    assert_eq!(f.get(DEVICES, &owner).await.body["meta"]["total"], 1);
    out_of_scope(
        &f.get(&format!("{DEVICES}?outletId={}", id(7)), &owner)
            .await,
    );
    not_found(&f.get(&device_path(&theirs), &owner).await);
    not_found(
        &f.patch(&device_path(&theirs), &owner, &json!({"name": "Baru"}))
            .await,
    );
    not_found(&f.post(&revoke_path(&theirs), &owner, &json!({})).await);
    assert_eq!(
        ok(&f.get(&device_path(&theirs), &other).await)["name"],
        "Till A"
    );
    let revoked: i64 = f.count("device where revoked_at is not null").await;
    assert_eq!(revoked, 0);
}

#[tokio::test]
async fn without_devices_view_or_manage_every_route_answers_403_before_the_body_is_read() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 1, "Kedai 1").await;
    f.add_devices(1, &["A"]).await;
    let device = f.device_id(1, "A").await;
    let cashier = f.add_staff(CASHIER_EMAIL, "Cashier", &[]).await;

    let denied = |reply: Reply| {
        assert_error(&reply, StatusCode::FORBIDDEN, "E-110011", "_root");
    };
    denied(f.get(DEVICES, &cashier).await);
    denied(
        f.get(&format!("{DEVICES}?page=0&state=bogus"), &cashier)
            .await,
    );
    denied(f.get(&device_path(&device), &cashier).await);
    denied(f.get(&device_path("not-a-uuid"), &cashier).await);
    for body in [
        json!({"name": "Baru"}),
        json!({}),
        json!({"name": ""}),
        json!({"name": 5}),
    ] {
        denied(f.patch(&device_path(&device), &cashier, &body).await);
    }
    denied(
        f.patch(&device_path("not-a-uuid"), &cashier, &json!({}))
            .await,
    );
    denied(f.post(&revoke_path(&device), &cashier, &json!({})).await);
    denied(
        f.post(&revoke_path("not-a-uuid"), &cashier, &json!({}))
            .await,
    );
    let untouched: i64 = f
        .count("device where name = 'Till A' and revoked_at is null")
        .await;
    assert_eq!(untouched, 1);
    assert_eq!(f.audit_entries("device.update").await, 0);
    assert_eq!(f.audit_entries("device.revoke").await, 0);

    // Without a session none of them is reached.
    for (method, path) in [
        (Method::GET, DEVICES.to_owned()),
        (Method::GET, device_path(&device)),
        (Method::PATCH, device_path(&device)),
        (Method::POST, revoke_path(&device)),
    ] {
        assert_not_signed_in(&send(&f.app, request(method, &path, None, None)).await);
    }
}

// The entries of the action on the device that the owner wrote, as a staff member.
async fn staff_acted(f: &mut Fixture, action: &str, device: &str) -> i64 {
    f.scalar(&format!(
        "select count(*) from audit_event
         where action = '{action}' and entity_type = 'device' and entity_id = '{device}'
           and actor_device_id is null
           and actor_staff_id = (select s.id from staff s join account a on a.id = s.account_id
                                 where a.email = '{EMAIL}')"
    ))
    .await
}

#[tokio::test]
async fn a_rename_follows_the_name_rules_and_a_same_name_writes_no_audit_entry() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 1, "Kedai 1").await;
    f.add_devices(1, &["A", "B"]).await;
    let device = f.device_id(1, "A").await;
    let path = device_path(&device);

    for (what, name) in [
        ("empty", json!("")),
        ("blank at the start", json!(" Kasir")),
        ("blank at the end", json!("Kasir ")),
        ("too long", json!("k".repeat(101))),
        ("a control character", json!("Ka\u{7}sir")),
    ] {
        let reply = f.patch(&path, &owner, &json!({"name": name})).await;
        assert_error(&reply, StatusCode::BAD_REQUEST, "E-100005", "name");
        assert_eq!(f.audit_entries("device.update").await, 0, "{what}");
    }
    // A body that is not the schema is refused before the rules of the name apply.
    for body in [json!({}), json!({"name": null}), json!({"name": 5})] {
        let reply = f.patch(&path, &owner, &body).await;
        assert_error(&reply, StatusCode::BAD_REQUEST, "E-100005", "_root");
    }
    let still: i64 = f.count("device where name like 'Till %'").await;
    assert_eq!(still, 2);

    // A name is not unique, and 100 characters are allowed.
    let long = "k".repeat(100);
    assert_eq!(
        ok(&f.patch(&path, &owner, &json!({"name": long})).await)["name"],
        long
    );
    let renamed = f.patch(&path, &owner, &json!({"name": "Till B"})).await;
    let shown = ok(&renamed);
    assert_eq!(shown["name"], "Till B");
    assert_eq!(shown["id"], device);
    assert_eq!(shown["deviceLetter"], "A");
    assert_eq!(shown["state"], "active");
    assert_eq!(f.audit_entries("device.update").await, 2);

    // The same name changes nothing: no entry, and `updatedAt` stays.
    let before = ok(&f.get(&path, &owner).await).clone();
    let again = f.patch(&path, &owner, &json!({"name": "Till B"})).await;
    assert_eq!(ok(&again), &before);
    assert_eq!(f.audit_entries("device.update").await, 2);

    let (old, new) = f.audit_values("device.update").await;
    assert_eq!(old, Some(json!({"name": long})));
    assert_eq!(new, Some(json!({"name": "Till B"})));
    assert_eq!(staff_acted(&mut f, "device.update", &device).await, 2);

    not_found(
        &f.patch(&device_path(&id(99)), &owner, &json!({"name": "Baru"}))
            .await,
    );
    assert_error(
        &f.patch(&device_path("not-a-uuid"), &owner, &json!({"name": "Baru"}))
            .await,
        StatusCode::BAD_REQUEST,
        "E-100008",
        "deviceId",
    );

    // A tenant in read-only cannot rename, and can still read.
    f.run("update subscription set trial_ends_at = now() - interval '8 days'")
        .await;
    let reply = f.patch(&path, &owner, &json!({"name": "Baru"})).await;
    assert_error(&reply, StatusCode::FORBIDDEN, "E-100010", "_root");
    assert_eq!(ok(&f.get(&path, &owner).await)["name"], "Till B");
    assert_eq!(f.audit_entries("device.update").await, 2);
}

#[tokio::test]
async fn a_repeat_revoke_returns_the_first_record_and_audits_once() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 1, "Kedai 1").await;
    let code = f.code(&owner, 1, None).await;
    let reply = f.enrol(&code, &KEY_A, None).await;
    let access = created(&reply)["tokens"]["accessToken"]
        .as_str()
        .unwrap()
        .to_owned();
    let device = Enrolled::of(&reply).device;
    // A revoke only removes access, so it works in a tenant that is read-only.
    f.run("update subscription set trial_ends_at = now() - interval '8 days'")
        .await;

    let revoked = ok(&f.post(&revoke_path(&device), &owner, &json!({})).await).clone();
    assert_eq!(revoked["state"], "revoked");
    assert_eq!(revoked["id"], device);
    let revoked_at = revoked["revokedAt"].as_str().unwrap().to_owned();
    let again = f.post(&revoke_path(&device), &owner, &json!({})).await;
    assert_eq!(ok(&again), &revoked);
    assert_eq!(f.audit_entries("device.revoke").await, 1);
    let shown = f.get(&device_path(&device), &owner).await;
    assert_eq!(ok(&shown)["state"], "revoked");
    assert_eq!(ok(&shown)["revokedAt"], revoked_at);

    // The entry names the staff member and the device, and holds no secret.
    assert_eq!(staff_acted(&mut f, "device.revoke", &device).await, 1);
    let (before, after) = f.audit_values("device.revoke").await;
    assert_eq!(before, Some(json!({"revokedAt": null})));
    assert_eq!(after, Some(json!({"revokedAt": revoked_at})));
    let text = format!("{before:?}{after:?}");
    assert!(!text.contains(&access) && !text.contains(&code));

    not_found(&f.post(&revoke_path(&id(99)), &owner, &json!({})).await);
    assert_error(
        &f.post(&revoke_path("not-a-uuid"), &owner, &json!({})).await,
        StatusCode::BAD_REQUEST,
        "E-100008",
        "deviceId",
    );
}

#[tokio::test]
async fn a_revoke_keeps_the_credential_and_ends_the_codes_of_the_device() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 1, "Kedai 1").await;
    let code = f.code(&owner, 1, None).await;
    let reply = f.enrol(&code, &KEY_A, None).await;
    let access = created(&reply)["tokens"]["accessToken"]
        .as_str()
        .unwrap()
        .to_owned();
    let device = Enrolled::of(&reply);
    // A live code of the device, and one for a new device that has nothing to do with it.
    let for_device = f.code(&owner, 1, Some(&device.device)).await;
    let for_new = f.code(&owner, 1, None).await;

    ok(&f
        .post(&revoke_path(&device.device), &owner, &json!({}))
        .await);

    // The credential stays, so the till can still push: it refreshes with a valid proof, and its
    // access token is still no back-office credential.
    assert_not_signed_in(&send(&f.app, bearer(Method::GET, "/outlets", &access)).await);
    ok(&f.refresh_with(&KEY_A, &device).await);

    // The code that was made for the device is ended and answers like any dead code, while the
    // code for a new device is untouched and gives another letter.
    invalid_code(&f.enrol(&for_device, &KEY_B, Some(&device.device)).await);
    assert!(f.code_is_ended(&for_device).await);
    assert_eq!(f.attempts(&for_device).await, 0);
    assert!(!f.code_is_ended(&for_new).await);
    let new = Enrolled::of(&f.enrol(&for_new, &KEY_B, None).await);
    assert_eq!(new.letter, "B");
    assert_ne!(new.device, device.device);
}

#[tokio::test]
async fn a_revoke_is_later_than_a_push_that_it_waited_for() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 1, "Kedai 1").await;
    let device = f.enrolled(&owner, 1, &KEY_A).await.device;
    // A push holds the row of the device and sets `last_sync_at` after the revoke has started.
    let mut push = f
        .hold(&format!(
            "select from device where id = '{device}' for no key update"
        ))
        .await;

    let (path, body) = (revoke_path(&device), json!({}));
    let revoke = f.post(&path, &owner, &body);
    let commit = async {
        tokio::time::sleep(Duration::from_millis(300)).await;
        run(
            &mut push,
            "update device set last_sync_at = clock_timestamp()",
        )
        .await;
        run(&mut push, "commit").await;
    };
    let (reply, ()) = tokio::join!(revoke, commit);
    ok(&reply);
    let later: bool = f
        .scalar("select revoked_at > last_sync_at from device")
        .await;
    assert!(later, "the push looks like one since the revoke");
}

#[tokio::test]
async fn a_person_deactivated_while_their_revoke_waits_revokes_nothing() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 1, "Kedai 1").await;
    let device = f.enrolled(&owner, 1, &KEY_A).await.device;
    let manager = f.add_staff(MANAGER_EMAIL, "Manager", &[]).await;
    // The device is locked too, so a revoke that does not look at the profile waits as well.
    let mut other = f.hold("select from device for no key update").await;
    run(
        &mut other,
        &format!("update staff set deactivated_at = now() where name = '{MANAGER_EMAIL}'"),
    )
    .await;

    let (path, body) = (revoke_path(&device), json!({}));
    let (reply, ()) = tokio::join!(
        f.post(&path, &manager, &body),
        commit_once_waiting(&f, &mut other, 1)
    );
    assert_not_signed_in(&reply);
    let is_live: bool = f.scalar("select revoked_at is null from device").await;
    assert!(is_live);
}

#[tokio::test]
async fn a_profile_deactivated_while_the_request_ran_leaves_no_live_code() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 1, "Kedai 1").await;
    let manager = f.add_staff(MANAGER_EMAIL, "Manager", &[]).await;
    // The deactivation has not committed when the request authenticates, so the session still
    // works. The request must then wait for it and refuse.
    let mut other = f
        .hold(&format!(
            "update staff set deactivated_at = now()
             where account_id = (select id from account where email = '{MANAGER_EMAIL}')"
        ))
        .await;

    let (path, body) = (codes_path(1), json!({}));
    let create = f.post(&path, &manager, &body);
    let (reply, ()) = tokio::join!(create, commit_later(&mut other));
    assert_error(&reply, StatusCode::UNAUTHORIZED, "E-110006", "_root");
    assert_eq!(f.count("device_enrolment_code").await, 0);
    assert_eq!(f.audit_entries("enrolment_code.create").await, 0);
}

#[tokio::test]
async fn the_owner_app_reads_the_devices_and_writes_none() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 1, "Kedai 1").await;
    f.add_devices(1, &["A"]).await;
    let device = f.device_id(1, "A").await;
    let token = f.sign_in_app(EMAIL).await.access;

    let listed = send(&f.app, bearer(Method::GET, DEVICES, &token)).await;
    assert_eq!(column(ok(&listed), "id"), [device.as_str()]);
    let path = device_path(&device);
    let read = send(&f.app, bearer(Method::GET, &path, &token)).await;
    assert_eq!(ok(&read)["id"], device);
    assert_not_signed_in(&send(&f.app, bearer(Method::PATCH, &path, &token)).await);
    let revoke = revoke_path(&device);
    assert_not_signed_in(&send(&f.app, bearer(Method::POST, &revoke, &token)).await);
}
