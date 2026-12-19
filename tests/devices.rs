use axum::http::{Method, StatusCode};
use base64::{
    Engine as _,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use jsonwebtoken::{Algorithm, EncodingKey, crypto};
use serde_json::{Value, json};

mod common;
use common::{
    APP_SIGN_IN, DEVICE_KEY_A, DEVICE_KEY_B, EMAIL, ENROL_DEVICE, PASSWORD, REFRESH_DEVICE, Reply,
    assert_error, assert_not_signed_in, bearer, capture_logs,
    fixture::{Fixture, created, id, ok},
    is_token, key_der, post_json, request, send,
};

const MANAGER_EMAIL: &str = "dewi@warungsiti.example";
const CASHIER_EMAIL: &str = "agus@warungsiti.example";
const CROCKFORD: &str = "0123456789ABCDEFGHJKMNPQRSTVWXYZ";

// Test keys only: `tests/fixtures/device_keys/README.md`.
struct TestKey {
    pem: &'static str,
    public: &'static str,
}

const KEY_A: TestKey = TestKey {
    pem: include_str!("fixtures/device_keys/device_a.key.pem"),
    public: DEVICE_KEY_A,
};
const KEY_B: TestKey = TestKey {
    pem: include_str!("fixtures/device_keys/device_b.key.pem"),
    public: DEVICE_KEY_B,
};

fn sign_with(key: &TestKey, header: &Value, payload: &Value) -> String {
    let body: String = key
        .pem
        .lines()
        .filter(|line| !line.starts_with("-----"))
        .collect();
    let der = STANDARD.decode(body).unwrap();
    let encode = |value: &Value| URL_SAFE_NO_PAD.encode(value.to_string());
    let input = format!("{}.{}", encode(header), encode(payload));
    let signature = crypto::sign(
        input.as_bytes(),
        &EncodingKey::from_ec_der(&der),
        Algorithm::ES256,
    )
    .unwrap();
    format!("{input}.{signature}")
}

fn header() -> Value {
    json!({"alg": "ES256", "typ": "JWT"})
}

fn enrol_proof(key: &TestKey, typed_code: &str) -> String {
    sign_with(
        key,
        &header(),
        &json!({"code": typed_code, "iat": 1_797_068_400}),
    )
}

fn refresh_proof(key: &TestKey, device: &str, refresh_token_id: &str) -> String {
    sign_with(
        key,
        &header(),
        &json!({"deviceId": device, "refreshTokenId": refresh_token_id, "iat": 1_797_068_400}),
    )
}

fn codes_path(outlet: u32) -> String {
    format!("/api/outlets/{}/enrolment-codes", id(outlet))
}

// A secret that differs from the right one in its last character, still in the alphabet.
fn wrong_secret(code: &str) -> String {
    let last = if code.ends_with('0') { '1' } else { '0' };
    format!("{}{last}", &code[..code.len() - 1])
}

fn invalid_code(reply: &Reply) {
    assert_error(reply, StatusCode::BAD_REQUEST, "E-170002", "code");
}

fn invalid_key(reply: &Reply) {
    assert_error(reply, StatusCode::BAD_REQUEST, "E-170003", "publicKey");
}

fn invalid_proof(reply: &Reply) {
    assert_error(reply, StatusCode::UNAUTHORIZED, "E-170004", "_root");
}

struct Enrolled {
    device: String,
    epoch: String,
    letter: String,
    access: String,
    refresh: String,
    refresh_id: String,
}

impl Enrolled {
    fn of(reply: &Reply) -> Self {
        let result = created(reply);
        let tokens = &result["tokens"];
        let text = |value: &Value| value.as_str().unwrap().to_owned();
        Self {
            device: text(&result["device"]["id"]),
            epoch: text(&result["deviceEpoch"]),
            letter: text(&result["device"]["deviceLetter"]),
            access: text(&tokens["accessToken"]),
            refresh: text(&tokens["refreshToken"]),
            refresh_id: text(&tokens["refreshTokenId"]),
        }
    }
}

impl Fixture {
    // Makes a code for an outlet and checks that it answered 201.
    async fn code(&self, who: &common::SignedIn, outlet: u32, device: Option<&str>) -> String {
        let body = device.map_or(json!({}), |device| json!({"deviceId": device}));
        let reply = self.post(&codes_path(outlet), who, &body).await;
        created(&reply)["code"].as_str().unwrap().to_owned()
    }

    async fn enrol_with(&self, body: Value) -> Reply {
        post_json(&self.app, ENROL_DEVICE, body).await
    }

    // The code is sent as typed, and the proof is made over it.
    async fn enrol(&self, typed: &str, key: &TestKey, device: Option<&str>) -> Reply {
        let mut body = json!({
            "code": typed,
            "publicKey": key.public.trim(),
            "proof": enrol_proof(key, typed),
        });
        if let Some(device) = device {
            body["deviceId"] = json!(device);
        }
        self.enrol_with(body).await
    }

    async fn enrolled(&self, who: &common::SignedIn, outlet: u32, key: &TestKey) -> Enrolled {
        let code = self.code(who, outlet, None).await;
        Enrolled::of(&self.enrol(&code, key, None).await)
    }

    async fn refresh(&self, device: &str, token: &str, proof: &str) -> Reply {
        post_json(
            &self.app,
            REFRESH_DEVICE,
            json!({"deviceId": device, "refreshToken": token, "proof": proof}),
        )
        .await
    }

    async fn refresh_with(&self, key: &TestKey, device: &Enrolled) -> Reply {
        let proof = refresh_proof(key, &device.device, &device.refresh_id);
        self.refresh(&device.device, &device.refresh, &proof).await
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

    async fn codes_for(&mut self, device: &str) -> i64 {
        self.scalar(&format!(
            "select count(*) from device_enrolment_code where device_id = '{device}'"
        ))
        .await
    }

    async fn devices(&mut self) -> i64 {
        self.count("device").await
    }
}

#[tokio::test]
async fn a_manager_makes_a_code_and_a_till_enrols_with_it() {
    let (logs, _default) = capture_logs();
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

    // The device wrote the entry itself, and no entry or log holds the code or a token.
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
    let text = logs.text();
    for secret in [&code[4..], access, refresh] {
        assert!(!text.contains(secret), "a log holds {secret}");
    }

    // The code works once.
    invalid_code(&f.enrol(&typed, &KEY_A, None).await);
    assert_eq!(f.devices().await, 1);

    // The second till of the outlet gets the next letter.
    let second = f.enrolled(&owner, 1, &KEY_B).await;
    assert_eq!(second.letter, "B");

    // A device token is no back-office credential.
    assert_not_signed_in(&send(&f.app, bearer(Method::GET, "/api/outlets", access)).await);
    assert_not_signed_in(&send(&f.app, bearer(Method::GET, "/api/auth/get-session", access)).await);
    assert_not_signed_in(&send(&f.app, bearer(Method::GET, "/api/outlets", refresh)).await);

    // Only a device access token is a device session: the lookup finds nothing for the others.
    let app_tokens = post_json(
        &f.app,
        APP_SIGN_IN,
        json!({"email": EMAIL, "password": PASSWORD}),
    )
    .await;
    let app_access = ok(&app_tokens)["accessToken"].as_str().unwrap().to_owned();
    for (token, found) in [
        (access, 1),
        (app_access.as_str(), 0),
        (refresh, 0),
        (owner.csrf.as_str(), 0),
    ] {
        let rows: i64 = f
            .scalar(&format!(
                "select count(*) from identity_find_device_session(sha256(convert_to('{token}', 'UTF8')))"
            ))
            .await;
        assert_eq!(rows, found, "{token}");
    }
    let session: (String, bool) = sqlx::query_as(
        "select outlet_id::text, push_only
         from identity_find_device_session(sha256(convert_to($1, 'UTF8')))",
    )
    .bind(access)
    .fetch_one(&mut f.superuser)
    .await
    .unwrap();
    assert_eq!(session, (id(1), false));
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

    let der = key_der(KEY_A.public);
    let with_key = |der: &[u8]| STANDARD.encode(der);
    let mut compressed = der.clone();
    compressed[26] = 0x02;
    let mut other_curve = der.clone();
    other_curve[20] ^= 1;
    let mut off_curve = der.clone();
    off_curve[90] ^= 1;
    let proof = enrol_proof(&KEY_A, &code);
    let long_proof = format!("{proof}{}", "A".repeat(1024));

    let keys_and_proofs = [
        ("not base64", "not base64".to_owned(), proof.clone()),
        ("empty key", String::new(), proof.clone()),
        ("a short key", with_key(&der[..90]), proof.clone()),
        (
            "a long key",
            with_key(&[der.clone(), vec![0]].concat()),
            proof.clone(),
        ),
        ("compressed point", with_key(&compressed), proof.clone()),
        ("another curve", with_key(&other_curve), proof.clone()),
        ("off the curve", with_key(&off_curve), proof.clone()),
        ("another key", KEY_B.public.trim().to_owned(), proof.clone()),
        ("a long proof", KEY_A.public.trim().to_owned(), long_proof),
        ("no proof", KEY_A.public.trim().to_owned(), String::new()),
        (
            "another code",
            KEY_A.public.trim().to_owned(),
            enrol_proof(&KEY_A, "ZZZZZZZZZZ"),
        ),
        (
            "an extra header member",
            KEY_A.public.trim().to_owned(),
            sign_with(
                &KEY_A,
                &json!({"alg": "ES256", "typ": "JWT", "kid": "1"}),
                &json!({"code": code, "iat": 1}),
            ),
        ),
        (
            "an extra claim",
            KEY_A.public.trim().to_owned(),
            sign_with(
                &KEY_A,
                &header(),
                &json!({"code": code, "iat": 1, "exp": 2}),
            ),
        ),
        (
            "the refresh payload",
            KEY_A.public.trim().to_owned(),
            refresh_proof(&KEY_A, &id(1), &id(2)),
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
    for refresh in [
        json!({}),
        json!({"deviceId": "x", "refreshToken": "y", "proof": "z"}),
    ] {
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
    invalid_proof(&f.refresh(&first.device, &first.refresh, &old_proof).await);
    let old_access: i64 = f
        .scalar(&format!(
            "select count(*) from identity_find_device_session(sha256(convert_to('{}', 'UTF8')))",
            first.access
        ))
        .await;
    assert_eq!(old_access, 0);
    ok(&f.refresh_with(&KEY_B, &again).await);

    // A device that moves takes the first free letter of the other outlet.
    let held = f.enrolled(&owner, 2, &KEY_A).await;
    assert_eq!(held.letter, "A");
    let code = f.code(&owner, 2, Some(&second.device)).await;
    let moved = created(&f.enrol(&code, &KEY_A, Some(&second.device)).await).clone();
    assert_eq!(moved["device"]["outletId"], id(2));
    assert_eq!(moved["device"]["deviceLetter"], "B");
    assert_eq!(moved["outletName"], "Kedai 2");
    // Its old letter is free again.
    let third = f.enrolled(&owner, 1, &KEY_B).await;
    assert_eq!(third.letter, "B");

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
async fn the_27th_device_of_an_outlet_gets_e_170006_and_a_revoked_letter_is_free() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 1, "Kedai 1").await;
    let seed = |letters: &str| {
        format!(
            "insert into device (tenant_id, outlet_id, name, public_key, device_letter)
             select o.tenant_id, o.id, 'Till ' || l, decode('{}', 'base64'), l
             from outlet o, unnest(string_to_array('{letters}', ' ')) l",
            KEY_A.public.trim()
        )
    };
    f.run(&seed("A B C D E F G H I J K L M N O P Q R S T U V W X Y"))
        .await;

    // A code made while a letter was free is refused when the last one is taken meanwhile, and it
    // is not spent.
    let code = f.code(&owner, 1, None).await;
    f.run(&seed("Z")).await;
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
        .post(
            &format!("/api/outlets/{}/archive", id(3)),
            &owner,
            &json!({}),
        )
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
        invalid_proof(&f.refresh(&device.device, &device.refresh, proof).await);
    }
    let proof = refresh_proof(&KEY_A, &device.device, &device.refresh_id);
    invalid_proof(&f.refresh(&other.device, &device.refresh, &proof).await);
    invalid_proof(&f.refresh(&device.device, &"0".repeat(64), &proof).await);
    invalid_proof(&f.refresh(&device.device, "short", &proof).await);
    let credentials: i64 = f.count("credential where device_id is not null").await;
    assert_eq!(credentials, 4);

    // The first refresh gives a new pair and a new token id.
    let reply = f.refresh_with(&KEY_A, &device).await;
    let pair = ok(&reply).clone();
    assert!(is_token(pair["accessToken"].as_str().unwrap()));
    assert_ne!(pair["refreshToken"], device.refresh.as_str());
    assert_ne!(pair["refreshTokenId"], device.refresh_id.as_str());
    let renewed = Enrolled {
        device: device.device.clone(),
        epoch: device.epoch.clone(),
        letter: device.letter.clone(),
        access: pair["accessToken"].as_str().unwrap().to_owned(),
        refresh: pair["refreshToken"].as_str().unwrap().to_owned(),
        refresh_id: pair["refreshTokenId"].as_str().unwrap().to_owned(),
    };
    let old_access: i64 = f
        .scalar(&format!(
            "select count(*) from identity_find_device_session(sha256(convert_to('{}', 'UTF8')))",
            device.access
        ))
        .await;
    assert_eq!(old_access, 0);

    // Within the 60 seconds the same token gives one more pair, once.
    ok(&f.refresh_with(&KEY_A, &device).await);
    // After a grace that is used, or after 60 seconds, a token is spent. With a bad proof it is
    // only refused: the family lives and the newest token still works.
    f.run(
        "update credential set rotated_at = rotated_at - interval '2 minutes'
           where rotated_at is not null",
    )
    .await;
    invalid_proof(
        &f.refresh(&device.device, &device.refresh, &wrong_proofs[0])
            .await,
    );
    let live: i64 = f.count("credential where device_id is not null").await;
    assert!(live >= 4, "{live}");

    // With a valid proof the same spent token is a reuse: the family is revoked, and the newest
    // token with it.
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
async fn a_revoked_device_refreshes_for_a_push_only_until_it_drains_or_7_days_pass() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 1, "Kedai 1").await;
    let device = f.enrolled(&owner, 1, &KEY_A).await;
    f.run(&format!(
        "update device set revoked_at = now() where id = '{}'",
        device.device
    ))
    .await;

    let reply = f.refresh_with(&KEY_A, &device).await;
    let pair = ok(&reply).clone();
    let push_only: i64 = f
        .count("credential where device_id is not null and push_only")
        .await;
    assert_eq!(push_only, 2);
    let renewed = Enrolled {
        device: device.device.clone(),
        epoch: device.epoch.clone(),
        letter: device.letter.clone(),
        access: pair["accessToken"].as_str().unwrap().to_owned(),
        refresh: pair["refreshToken"].as_str().unwrap().to_owned(),
        refresh_id: pair["refreshTokenId"].as_str().unwrap().to_owned(),
    };
    let session: bool = f
        .scalar(&format!(
            "select push_only from identity_find_device_session(sha256(convert_to('{}', 'UTF8')))",
            renewed.access
        ))
        .await;
    assert!(session);

    // A bad proof is a bad proof first, whatever the state of the device.
    let bad = refresh_proof(&KEY_B, &renewed.device, &renewed.refresh_id);
    invalid_proof(&f.refresh(&renewed.device, &renewed.refresh, &bad).await);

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
