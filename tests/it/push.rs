// The push alerts of the owner app (`docs/contract/reports-owner-app.md`, "registerPushToken"):
// the token routes, the events that raise an alert, and the two jobs that send and raise them.
// Google is a pair of servers on a loopback port that record what they get and answer as a test
// scripts them, so no test reaches the internet. Every wait is a job run that the test starts
// itself, so nothing here sleeps.

use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
};

use axum::{
    Json, Router,
    body::{Body, Bytes},
    extract::State,
    http::{HeaderMap, Method, Request, StatusCode, Uri, header},
    response::{IntoResponse, Response},
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use jsonwebtoken::{Algorithm, DecodingKey, crypto};
use lumio_api::{FcmClient, FcmServiceAccount, JobOutcome, JobReport, Runner};
use serde_json::{Value, json};
use tokio::{net::TcpListener, sync::Notify};

use crate::common::{
    self, CHANGE, EMAIL, NEW_PASSWORD, PASSWORD, REFRESH, Reply, SIGN_OUT, SignedIn,
    assert_not_signed_in, bad_body, bearer,
    device::{KEY_A, Till},
    fcm::{PUBLIC_KEY_DER, key_file},
    fixture::{AppTokens, Fixture, ITEMS, commit_later, created, id, item, ok},
    post_json, post_json_with, send, sign_up,
    sync::{Ctx, free_line, free_sale, statuses, till_shop},
};

const TOKENS: &str = "/push-tokens/current";
const MANAGER: &str = "dewi@warungsiti.example";
const OTHER_OWNER: &str = "budi@warungbudi.example";
const CASHIER: &str = "agus@warungsiti.example";
const OWNER_PHONE: &str = "owner-phone-token";
const MANAGER_PHONE: &str = "manager-phone-token";
const CASHIER_PHONE: &str = "cashier-phone-token";

// Items of the shop: two that are stocked, and one that is not.
const PLAIN: u32 = 3004;
const OTHER: u32 = 3005;
const TEA: u32 = 3006;

// One answer of the stand-in for FCM, in place of the 200.
struct Answer {
    status: u16,
    error_code: Option<&'static str>,
    retry_after: Option<u32>,
}

// A request the stand-in for FCM got.
#[derive(Clone)]
struct Received {
    authorization: String,
    body: Value,
}

// Holds an FCM answer until the test lets it go.
#[derive(Clone)]
struct Gate {
    arrived: Arc<Notify>,
    release: Arc<Notify>,
}

#[derive(Default)]
struct GoogleState {
    gate: Option<Gate>,
    // The body of each request to the token endpoint.
    exchanges: Vec<String>,
    messages: Vec<Received>,
    token_status: Option<u16>,
    token_lifetime: Option<u64>,
    answers: VecDeque<Answer>,
}

// The token endpoint and FCM of Google on one loopback port.
#[derive(Clone)]
struct Google {
    state: Arc<Mutex<GoogleState>>,
    base: String,
}

async fn google_endpoint(
    State(state): State<Arc<Mutex<GoogleState>>>,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let gate = if uri.path().ends_with(":send") {
        state.lock().unwrap().gate.take()
    } else {
        None
    };
    if let Some(gate) = gate {
        gate.arrived.notify_one();
        gate.release.notified().await;
    }
    let mut state = state.lock().unwrap();
    match uri.path() {
        "/token" => {
            state
                .exchanges
                .push(String::from_utf8(body.to_vec()).unwrap());
            if let Some(status) = state.token_status {
                return (StatusCode::from_u16(status).unwrap(), "{}").into_response();
            }
            let n = state.exchanges.len();
            Json(json!({
                "access_token": format!("stand-in-token-{n}"),
                "expires_in": state.token_lifetime.unwrap_or(3600),
                "token_type": "Bearer",
            }))
            .into_response()
        }
        "/v1/projects/lumio-test/messages:send" => {
            state.messages.push(Received {
                authorization: headers[header::AUTHORIZATION].to_str().unwrap().to_owned(),
                body: serde_json::from_slice(&body).unwrap(),
            });
            let Some(answer) = state.answers.pop_front() else {
                return Json(json!({"name": "projects/lumio-test/messages/1"})).into_response();
            };
            // FCM names a bad message and a dead token with the same status, and only the dead
            // token with an `errorCode`.
            let name = if answer.status == 400 {
                "INVALID_ARGUMENT"
            } else {
                "X"
            };
            let mut error = json!({"code": answer.status, "message": "stand-in", "status": name});
            if let Some(code) = answer.error_code {
                error["details"] = json!([{
                    "@type": "type.googleapis.com/google.firebase.fcm.v1.FcmError",
                    "errorCode": code,
                }]);
            }
            let mut response = (
                StatusCode::from_u16(answer.status).unwrap(),
                Json(json!({"error": error})),
            )
                .into_response();
            if let Some(seconds) = answer.retry_after {
                response
                    .headers_mut()
                    .insert(header::RETRY_AFTER, seconds.to_string().parse().unwrap());
            }
            response
        }
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

impl Google {
    async fn start() -> Self {
        let state = Arc::new(Mutex::new(GoogleState::default()));
        let router = Router::new()
            .fallback(google_endpoint)
            .with_state(state.clone());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, router).await });
        Self { state, base }
    }

    // The fixture key with the token endpoint of this stand-in.
    fn account_file(&self) -> String {
        key_file(&format!("{}/token", self.base)).to_string()
    }

    fn client(&self) -> FcmClient {
        let account = FcmServiceAccount::parse(&self.account_file(), true).unwrap();
        lumio_api::install_crypto_provider();
        FcmClient::new(&self.base, account).unwrap()
    }

    // The next FCM request is answered with this error.
    fn fail_next(&self, status: u16, error_code: Option<&'static str>, retry_after: Option<u32>) {
        self.state.lock().unwrap().answers.push_back(Answer {
            status,
            error_code,
            retry_after,
        });
    }

    // The next message waits for the test before it is answered.
    fn hold_next_message(&self) -> Gate {
        let gate = Gate {
            arrived: Arc::new(Notify::new()),
            release: Arc::new(Notify::new()),
        };
        self.state.lock().unwrap().gate = Some(gate.clone());
        gate
    }

    // The `expires_in` that the token endpoint answers with.
    fn token_lifetime(&self, seconds: u64) {
        self.state.lock().unwrap().token_lifetime = Some(seconds);
    }

    fn fail_token_endpoint(&self, status: Option<u16>) {
        self.state.lock().unwrap().token_status = status;
    }

    fn exchanges(&self) -> Vec<String> {
        self.state.lock().unwrap().exchanges.clone()
    }

    fn requests(&self) -> Vec<Received> {
        self.state.lock().unwrap().messages.clone()
    }

    // Who got which kind, in the order of the requests, whatever FCM answered.
    fn sent(&self) -> Vec<(String, String)> {
        self.requests()
            .iter()
            .map(|received| {
                let message = &received.body["message"];
                (
                    message["token"].as_str().unwrap().to_owned(),
                    message["data"]["type"].as_str().unwrap().to_owned(),
                )
            })
            .collect()
    }
}

// The registration of a token, as the owner app with this access token sends it.
fn put_token(access: &str, body: &Value) -> Request<Body> {
    Request::builder()
        .method(Method::PUT)
        .uri(TOKENS)
        .header(header::AUTHORIZATION, format!("Bearer {access}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap()
}

struct World {
    f: Fixture,
    owner: SignedIn,
    till: Till,
    ctx: Ctx,
    google: Google,
    client: FcmClient,
    // The sequence of the next operation of the till.
    next: i64,
}

impl World {
    // Two outlets, a till at the first, and the items of the shop with 100 of each stocked item
    // at the first outlet.
    async fn start() -> Self {
        let (f, owner, till, ctx) = till_shop(&["Kedai 1", "Kedai 2"]).await;
        for (number, name, stocked) in [
            (PLAIN, "Plain", true),
            (OTHER, "Other", true),
            (TEA, "Tea", false),
        ] {
            let mut body = item(number, name);
            body["isStocked"] = json!(stocked);
            created(&f.post(ITEMS, &owner, &body).await);
        }
        let google = Google::start().await;
        let client = google.client();
        let world = Self {
            f,
            owner,
            till,
            ctx,
            google,
            client,
            next: 1,
        };
        world.receive(1, &[(PLAIN, "100"), (OTHER, "100")]).await;
        world
    }

    fn seq(&mut self) -> i64 {
        self.next += 1;
        self.next - 1
    }

    async fn push(&mut self, operations: Vec<Value>) -> Reply {
        self.f.push(&self.till, &operations, 0).await
    }

    async fn open_shift(&mut self, shift: u32) {
        let n = self.seq();
        let op = self.ctx.open(n, shift, 0);
        assert_eq!(statuses(&self.push(vec![op]).await), ["applied"]);
    }

    async fn close_shift(&mut self, shift: u32, counted: i64) -> Reply {
        let n = self.seq();
        let op = self.ctx.close(n, shift, counted);
        self.push(vec![op]).await
    }

    // Sells `quantity` of an item on shift 1 as the next operation, which the server applies.
    async fn sell(&mut self, sale: u32, item: u32, quantity: i64) {
        assert_eq!(self.sell_all(&[(sale, item, quantity)]).await, ["applied"]);
    }

    // Several sales in one push, each a free sale of one line.
    async fn sell_all(&mut self, sales: &[(u32, u32, i64)]) -> Vec<String> {
        let mut operations = Vec::new();
        for (sale, item, quantity) in sales {
            let n = self.seq();
            let line = free_line(5000 + sale, 1, *item, *quantity, None, &[]);
            let payload = free_sale(&self.ctx, *sale, vec![line]);
            operations.push(self.ctx.sale(n, payload));
        }
        let reply = self.push(operations).await;
        statuses(&reply).into_iter().map(str::to_owned).collect()
    }

    async fn receive(&self, number: u32, lines: &[(u32, &str)]) {
        let body = json!({
            "id": id(number),
            "reference": null,
            "note": null,
            "lines": lines
                .iter()
                .map(|(item, quantity)| json!({
                    "itemId": id(*item), "quantity": quantity, "unitCostAmount": "100",
                }))
                .collect::<Vec<_>>(),
        });
        let path = format!("/outlets/{}/stock-receipts", id(1));
        created(&self.f.post(&path, &self.owner, &body).await);
    }

    async fn set_threshold(&self, item: u32, threshold: Option<&str>) {
        let path = format!(
            "/outlets/{}/stock-levels/{}/low-stock-threshold",
            id(1),
            id(item)
        );
        ok(&self
            .f
            .put(&path, &self.owner, &json!({"lowStockThreshold": threshold}))
            .await);
    }

    async fn adjust(&self, number: u32, item: u32, delta: &str) {
        let body = json!({
            "id": id(number), "itemId": id(item), "quantityDelta": delta,
            "reason": "correction", "note": null,
        });
        let path = format!("/outlets/{}/stock-adjustments", id(1));
        created(&self.f.post(&path, &self.owner, &body).await);
    }

    async fn count(&self, number: u32, item: u32, counted: &str) {
        let body = json!({
            "id": id(number), "name": null,
            "lines": [{"itemId": id(item), "countedQuantity": counted}],
        });
        let path = format!("/outlets/{}/stock-counts", id(1));
        created(&self.f.post(&path, &self.owner, &body).await);
    }

    async fn register(&self, app: &AppTokens, token: &str) -> Reply {
        send(
            &self.f.app,
            put_token(&app.access, &json!({"token": token})),
        )
        .await
    }

    // An owner app that signed in as the person and registered the token.
    async fn phone(&self, email: &str, token: &str) -> AppTokens {
        let app = self.f.sign_in_app(email).await;
        ok(&self.register(&app, token).await);
        app
    }

    async fn owner_phone(&self) -> AppTokens {
        self.phone(EMAIL, OWNER_PHONE).await
    }

    // One run of the jobs, as the runner does it on its tick. A job that failed fails the test.
    async fn run(&self) -> Vec<JobReport> {
        self.run_with(Some(self.client.clone())).await
    }

    async fn run_with(&self, client: Option<FcmClient>) -> Vec<JobReport> {
        let mut runner = Runner::purge(self.f.db.database()).with_push(client);
        let reports = runner.run_once().await;
        for report in &reports {
            assert!(
                !matches!(report.outcome, JobOutcome::Failed(_)),
                "{} failed",
                report.name
            );
        }
        reports
    }

    async fn outbox(&mut self) -> i64 {
        self.f.count("push_outbox").await
    }

    async fn tokens(&mut self) -> i64 {
        self.f.count("push_token").await
    }

    // The device with the letter A of the first outlet.
    async fn set_device(&mut self, set: &str) {
        self.f
            .run(&format!(
                "update device set {set} where device_letter = 'A'"
            ))
            .await;
    }
}

fn expected(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(token, kind)| ((*token).to_owned(), (*kind).to_owned()))
        .collect()
}

fn decode(part: &str) -> Value {
    serde_json::from_slice(&URL_SAFE_NO_PAD.decode(part).unwrap()).unwrap()
}

// ---- the routes

#[tokio::test]
async fn registering_stores_one_token_for_the_session_and_replaces_it() {
    let mut w = World::start().await;
    let app = w.f.sign_in_app(EMAIL).await;
    let reply = w.register(&app, "first-token").await;
    let registered = ok(&reply)["registeredAt"].as_str().unwrap();
    assert!(registered.ends_with('Z'), "{registered}");
    assert_eq!(w.tokens().await, 1);

    ok(&w.register(&app, "second-token").await);
    ok(&w.register(&app, "second-token").await);
    assert_eq!(w.tokens().await, 1);
    assert_eq!(
        w.f.scalar::<String>("select token from push_token").await,
        "second-token"
    );

    // Another sign-in of the same person is another session with a token of its own.
    let other = w.f.sign_in_app(EMAIL).await;
    ok(&w.register(&other, "third-token").await);
    assert_eq!(w.tokens().await, 2);
}

#[tokio::test]
async fn a_token_that_another_session_of_the_tenant_held_moves_to_the_caller() {
    let mut w = World::start().await;
    let old = w.f.sign_in_app(EMAIL).await;
    ok(&w.register(&old, "the-phone").await);
    // The same phone signs in again, and FCM gives it the same token.
    let new = w.f.sign_in_app(EMAIL).await;
    ok(&w.register(&new, "the-phone").await);
    assert_eq!(w.tokens().await, 1);
    // The old session registers nothing new and its token is gone, so it can register again.
    ok(&w.register(&old, "the-phone").await);
    assert_eq!(w.tokens().await, 1);
}

#[tokio::test]
async fn a_token_must_be_one_to_4096_printable_ascii_characters_with_no_space() {
    let mut w = World::start().await;
    let app = w.f.sign_in_app(EMAIL).await;
    let too_long = "x".repeat(4097);
    for token in [
        "",
        &too_long,
        "with space",
        "tab\there",
        "nul\0here",
        "é",
        "\u{7f}",
    ] {
        bad_body(&w.register(&app, token).await, "token");
    }
    assert_eq!(w.tokens().await, 0);
    ok(&w.register(&app, &"x".repeat(4096)).await);
    ok(&w.register(&app, "fE3kQ9xJTt2m8Zp1vL0aWb:APA91b-_Hq7").await);
    assert_eq!(w.tokens().await, 1);
    for body in [json!({}), json!({"token": 5}), json!({"token": null})] {
        bad_body(
            &send(&w.f.app, put_token(&app.access, &body)).await,
            "_root",
        );
    }
}

#[tokio::test]
async fn a_longest_token_of_random_characters_is_stored_and_moves_between_sessions() {
    let mut w = World::start().await;
    // Random characters do not compress, so the token is far over what an index entry can hold.
    let mut state: u64 = 1;
    let token: String = (0..4096)
        .map(|_| {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            char::from(33 + u8::try_from((state >> 33) % 94).unwrap())
        })
        .collect();
    let old = w.f.sign_in_app(EMAIL).await;
    ok(&w.register(&old, &token).await);
    let new = w.f.sign_in_app(EMAIL).await;
    ok(&w.register(&new, &token).await);
    assert_eq!(w.tokens().await, 1);
    assert_eq!(
        w.f.scalar::<String>("select token from push_token").await,
        token
    );
}

#[tokio::test]
async fn deleting_is_idempotent_and_leaves_other_sessions_alone() {
    let mut w = World::start().await;
    let app = w.f.sign_in_app(EMAIL).await;
    let other = w.f.sign_in_app(EMAIL).await;
    ok(&w.register(&app, "phone-a").await);
    ok(&w.register(&other, "phone-b").await);
    for _ in 0..2 {
        let reply = send(&w.f.app, bearer(Method::DELETE, TOKENS, &app.access)).await;
        assert_eq!(ok(&reply), &Value::Null);
    }
    assert_eq!(
        w.f.scalar::<String>("select token from push_token").await,
        "phone-b"
    );
}

#[tokio::test]
async fn the_routes_take_the_bearer_token_and_never_the_cookie_or_nothing() {
    let w = World::start().await;
    let body = json!({"token": "x"});
    assert_not_signed_in(&w.f.put(TOKENS, &w.owner, &body).await);
    assert_not_signed_in(&w.f.delete(TOKENS, &w.owner).await);
    for method in [Method::PUT, Method::DELETE] {
        let request = Request::builder()
            .method(method)
            .uri(TOKENS)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        assert_not_signed_in(&send(&w.f.app, request).await);
    }
    let unknown = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    let reply = send(&w.f.app, put_token(unknown, &body)).await;
    assert_not_signed_in(&reply);
}

#[tokio::test]
async fn both_routes_work_in_a_read_only_tenant_and_write_no_audit_entry() {
    let mut w = World::start().await;
    let app = w.f.sign_in_app(EMAIL).await;
    w.f.run("update subscription set trial_ends_at = now() - interval '8 days'")
        .await;
    let before = w.f.count("audit_event").await;
    ok(&w.register(&app, "phone").await);
    assert_eq!(w.tokens().await, 1);
    let reply = send(&w.f.app, bearer(Method::DELETE, TOKENS, &app.access)).await;
    ok(&reply);
    assert_eq!(w.tokens().await, 0);
    assert_eq!(w.f.count("audit_event").await, before);
}

// ---- the token exchange and the message

#[tokio::test]
async fn the_assertion_is_signed_with_the_key_and_the_access_token_is_reused() {
    let mut w = World::start().await;
    w.owner_phone().await;
    w.open_shift(1).await;
    assert_eq!(statuses(&w.close_shift(1, 0).await), ["applied"]);
    w.run().await;

    let exchanges = w.google.exchanges();
    assert_eq!(exchanges.len(), 1);
    let prefix = "grant_type=urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Ajwt-bearer&assertion=";
    let assertion = exchanges[0].strip_prefix(prefix).unwrap();
    let (message, signature) = assertion.rsplit_once('.').unwrap();
    let key = DecodingKey::from_rsa_der(PUBLIC_KEY_DER);
    assert!(crypto::verify(signature, message.as_bytes(), &key, Algorithm::RS256).unwrap());
    let (header, claims) = message.split_once('.').unwrap();
    assert_eq!(
        decode(header),
        json!({"alg": "RS256", "typ": "JWT", "kid": "0123456789abcdef0123456789abcdef01234567"})
    );
    let claims = decode(claims);
    assert_eq!(
        claims["iss"],
        "fcm-sender@lumio-test.iam.gserviceaccount.com"
    );
    assert_eq!(
        claims["scope"],
        "https://www.googleapis.com/auth/firebase.messaging"
    );
    assert_eq!(claims["aud"], format!("{}/token", w.google.base));
    assert_eq!(
        claims["exp"].as_u64().unwrap() - claims["iat"].as_u64().unwrap(),
        3600
    );
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    assert!(now.abs_diff(claims["iat"].as_u64().unwrap()) < 120);
}

#[tokio::test]
async fn an_absurd_token_lifetime_is_capped_and_does_not_stop_the_runner() {
    let mut w = World::start().await;
    w.owner_phone().await;
    w.google.token_lifetime(u64::MAX);
    one_alert(&mut w).await;
    w.run().await;
    assert_eq!(w.google.requests().len(), 1);
    assert_eq!(w.outbox().await, 0);
}

#[tokio::test]
async fn a_later_run_uses_the_access_token_of_the_first() {
    let mut w = World::start().await;
    w.owner_phone().await;
    for shift in [1, 2] {
        w.open_shift(shift).await;
        w.close_shift(shift, 0).await;
        w.run().await;
    }
    assert_eq!(w.google.exchanges().len(), 1);
    let requests = w.google.requests();
    assert_eq!(requests.len(), 2);
    assert!(
        requests
            .iter()
            .all(|r| r.authorization == "Bearer stand-in-token-1")
    );
}

#[tokio::test]
async fn a_closed_shift_sends_one_message_that_holds_only_its_kind() {
    let mut w = World::start().await;
    w.owner_phone().await;
    w.open_shift(1).await;
    assert_eq!(w.outbox().await, 0);
    assert_eq!(statuses(&w.close_shift(1, 0).await), ["applied"]);
    assert_eq!(w.outbox().await, 1);
    w.run().await;
    assert_eq!(w.outbox().await, 0);
    let requests = w.google.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(
        requests[0].body,
        json!({"message": {
            "token": OWNER_PHONE,
            "data": {"type": "shift_closed"},
            "android": {"priority": "HIGH", "collapse_key": "shift_closed", "ttl": "86400s"},
        }})
    );
}

#[tokio::test]
async fn only_the_first_close_of_a_shift_alerts() {
    let mut w = World::start().await;
    w.owner_phone().await;
    w.open_shift(1).await;
    assert_eq!(statuses(&w.close_shift(1, 5).await), ["applied"]);
    w.run().await;
    assert_eq!(w.google.sent(), expected(&[(OWNER_PHONE, "shift_closed")]));

    // The same close again under a new sequence, a close with another count, and the close of a
    // shift that was never opened.
    assert_eq!(statuses(&w.close_shift(1, 5).await), ["applied"]);
    assert_eq!(statuses(&w.close_shift(1, 9).await), ["applied"]);
    assert_eq!(statuses(&w.close_shift(7, 0).await), ["applied"]);
    assert_eq!(w.outbox().await, 0);
    w.run().await;
    assert_eq!(w.google.requests().len(), 1);
}

#[tokio::test]
async fn a_force_close_sends_nothing_and_neither_does_the_till_close_after_it() {
    let mut w = World::start().await;
    w.owner_phone().await;
    w.open_shift(1).await;
    let path = format!("/shifts/{}/close", id(1001));
    let forced =
        w.f.post(
            &path,
            &w.owner,
            &json!({"countedCash": 0, "note": "The till was lost"}),
        )
        .await;
    assert_eq!(ok(&forced)["shift"]["closeSource"], "back_office");
    assert_eq!(w.outbox().await, 0);
    assert_eq!(statuses(&w.close_shift(1, 0).await), ["applied"]);
    assert_eq!(w.outbox().await, 0);
    w.run().await;
    assert!(w.google.requests().is_empty());
}

#[tokio::test]
async fn many_closes_before_a_run_give_one_message_for_each_token() {
    let mut w = World::start().await;
    w.owner_phone().await;
    w.phone(EMAIL, "second-phone").await;
    for shift in 1..=3 {
        w.open_shift(shift).await;
        w.close_shift(shift, 0).await;
    }
    assert_eq!(w.outbox().await, 6);
    w.run().await;
    let mut got = w.google.sent();
    got.sort();
    assert_eq!(
        got,
        expected(&[
            (OWNER_PHONE, "shift_closed"),
            ("second-phone", "shift_closed")
        ])
    );
    assert_eq!(w.outbox().await, 0);
}

#[tokio::test]
async fn a_close_applies_while_another_transaction_deletes_a_token_it_would_alert() {
    let mut w = World::start().await;
    w.owner_phone().await;
    w.phone(EMAIL, "second-phone").await;
    w.open_shift(1).await;
    let mut held =
        w.f.hold(&format!(
            "delete from push_token where token = '{OWNER_PHONE}'"
        ))
        .await;
    let n = w.seq();
    let close = w.ctx.close(n, 1, 0);
    let (reply, ()) = tokio::join!(w.push(vec![close]), commit_later(&mut held));
    assert_eq!(statuses(&reply), ["applied"]);
    assert_eq!(w.outbox().await, 1);
}

// ---- low stock

#[tokio::test]
async fn a_level_that_falls_to_its_threshold_alerts_once_for_each_crossing() {
    let mut w = World::start().await;
    w.owner_phone().await;
    w.open_shift(1).await;
    w.set_threshold(PLAIN, Some("50")).await;
    assert_eq!(w.outbox().await, 0);

    // 100 falls to 60, 45 and 35: the second sale crosses, and the third is already low.
    let statuses = w
        .sell_all(&[(1, PLAIN, 40), (2, PLAIN, 15), (3, PLAIN, 10)])
        .await;
    assert_eq!(statuses, ["applied"; 3]);
    assert_eq!(w.outbox().await, 1);
    w.run().await;
    assert_eq!(w.google.sent(), expected(&[(OWNER_PHONE, "low_stock")]));

    // Above the threshold again, which alerts nothing, and down again, which does.
    w.receive(2, &[(PLAIN, "100")]).await;
    assert_eq!(w.outbox().await, 0);
    w.sell(4, PLAIN, 100).await;
    assert_eq!(w.outbox().await, 1);
    w.run().await;
    assert_eq!(w.google.requests().len(), 2);
}

#[tokio::test]
async fn a_sale_that_is_quarantined_after_its_stock_was_written_alerts_nothing() {
    let mut w = World::start().await;
    w.owner_phone().await;
    w.open_shift(1).await;
    w.set_threshold(PLAIN, Some("50")).await;
    // The audit entry of a sale is the last write of it, so a failure there takes the level and
    // the alert back with the savepoint of the operation.
    w.f.run(
        "create function refuse_audit() returns trigger language plpgsql as
         $$ begin raise exception 'refused' using errcode = '23514'; end $$",
    )
    .await;
    w.f.run(
        "create trigger refuse_audit before insert on audit_event
         for each row execute function refuse_audit()",
    )
    .await;
    assert_eq!(w.sell_all(&[(1, PLAIN, 60)]).await, ["quarantined"]);
    assert_eq!(w.outbox().await, 0);
    w.f.run("drop trigger refuse_audit on audit_event").await;
    assert_eq!(
        w.f.scalar::<String>(&format!(
            "select on_hand_milli::text from stock_level where item_id = '{}'",
            id(PLAIN)
        ))
        .await,
        "100000"
    );
}

#[tokio::test]
async fn a_sale_applies_while_another_transaction_deletes_a_token_it_would_alert() {
    let mut w = World::start().await;
    w.owner_phone().await;
    w.open_shift(1).await;
    w.set_threshold(PLAIN, Some("50")).await;
    let mut held = w.f.hold("delete from push_token").await;
    let (statuses, ()) = tokio::join!(w.sell_all(&[(1, PLAIN, 60)]), commit_later(&mut held));
    assert_eq!(statuses, ["applied"]);
    assert_eq!(w.outbox().await, 0);
}

#[tokio::test]
async fn setting_a_threshold_alerts_nothing_even_above_the_quantity_on_hand() {
    let mut w = World::start().await;
    w.owner_phone().await;
    w.open_shift(1).await;
    w.set_threshold(PLAIN, Some("500")).await;
    // The level is low from now on, and a sale that leaves it low is not a crossing.
    w.sell(1, PLAIN, 1).await;
    assert_eq!(w.outbox().await, 0);
}

#[tokio::test]
async fn no_threshold_means_no_alert_even_when_the_stock_goes_negative() {
    let mut w = World::start().await;
    w.owner_phone().await;
    w.open_shift(1).await;
    w.sell(1, OTHER, 150).await;
    assert_eq!(w.outbox().await, 0);
}

#[tokio::test]
async fn an_item_that_is_not_stocked_or_not_active_and_an_archived_outlet_alert_nothing() {
    let mut w = World::start().await;
    w.owner_phone().await;
    w.open_shift(1).await;
    // A tea has no stock to fall.
    w.sell(1, TEA, 5).await;
    assert_eq!(w.outbox().await, 0);

    w.set_threshold(OTHER, Some("50")).await;
    let mut body = item(OTHER, "Other");
    body["isStocked"] = json!(true);
    body["isActive"] = json!(false);
    body.as_object_mut().unwrap().remove("id");
    ok(&w
        .f
        .put(&format!("{ITEMS}/{}", id(OTHER)), &w.owner, &body)
        .await);
    w.sell(2, OTHER, 60).await;
    assert_eq!(w.outbox().await, 0);

    w.set_threshold(PLAIN, Some("50")).await;
    w.f.run("update outlet set archived_at = now() where name = 'Kedai 1'")
        .await;
    w.sell(3, PLAIN, 60).await;
    assert_eq!(w.outbox().await, 0);
}

#[tokio::test]
async fn an_adjustment_and_a_count_that_cross_the_threshold_alert_once_each() {
    let mut w = World::start().await;
    w.owner_phone().await;
    w.set_threshold(PLAIN, Some("50")).await;
    w.adjust(1, PLAIN, "-60").await;
    assert_eq!(w.outbox().await, 1);
    w.receive(2, &[(PLAIN, "100")]).await;
    assert_eq!(w.outbox().await, 1);
    w.count(3, PLAIN, "10").await;
    assert_eq!(w.outbox().await, 2);
    w.run().await;
    // Two crossings before the run are one message of the kind.
    assert_eq!(w.google.sent(), expected(&[(OWNER_PHONE, "low_stock")]));
}

// ---- silent devices

#[tokio::test]
async fn a_device_silent_for_a_day_alerts_once_until_it_makes_contact_and_goes_silent_again() {
    let mut w = World::start().await;
    w.owner_phone().await;
    w.run().await;
    assert!(w.google.requests().is_empty());

    w.set_device("last_contact_at = now() - interval '23 hours'")
        .await;
    w.run().await;
    assert!(w.google.requests().is_empty());

    w.set_device("last_contact_at = now() - interval '25 hours'")
        .await;
    w.run().await;
    assert_eq!(w.google.sent(), expected(&[(OWNER_PHONE, "device_silent")]));
    w.run().await;
    assert_eq!(w.google.requests().len(), 1);

    // It made contact 25 hours ago, after the alert of 26 hours ago, and has been silent since.
    w.set_device("silent_alerted_at = now() - interval '26 hours', last_contact_at = now() - interval '25 hours'")
        .await;
    w.run().await;
    assert_eq!(w.google.requests().len(), 2);

    // A revoked device is not silent, it is gone.
    w.set_device("silent_alerted_at = null, last_contact_at = now() - interval '30 hours', revoked_at = now()")
        .await;
    w.run().await;
    assert_eq!(w.google.requests().len(), 2);
}

#[tokio::test]
async fn a_silent_device_at_an_archived_outlet_is_flagged_and_alerts_nothing() {
    let mut w = World::start().await;
    w.owner_phone().await;
    w.f.run("update outlet set archived_at = now() where name = 'Kedai 1'")
        .await;
    w.set_device("last_contact_at = now() - interval '25 hours'")
        .await;
    w.run().await;
    assert!(w.google.requests().is_empty());
    assert_eq!(
        w.f.scalar::<i64>("select count(*) from device where silent_alerted_at is not null")
            .await,
        1
    );
}

#[tokio::test]
async fn a_tenant_that_fails_does_not_stop_the_silent_device_alerts_of_the_others() {
    let mut w = World::start().await;
    sign_up(&w.f.app, &mut w.f.inbox, OTHER_OWNER).await;
    let other = w.f.sign_in(OTHER_OWNER).await;
    w.f.add_outlet(&other, 11, "Kedai B").await;
    w.f.add_devices(11, &["A"]).await;
    w.owner_phone().await;
    let app = w.f.sign_in_app(OTHER_OWNER).await;
    ok(&w.register(&app, "other-owner-phone").await);
    w.f.run("update device set last_contact_at = now() - interval '25 hours'")
        .await;

    // The tenant that comes first by id fails when its device is flagged.
    let first: String =
        w.f.scalar("select id::text from tenant order by id limit 1")
            .await;
    let second: String =
        w.f.scalar("select id::text from tenant order by id desc limit 1")
            .await;
    w.f.run(&format!(
        "create function refuse_flag() returns trigger language plpgsql as
         $$ begin
                if new.tenant_id = '{first}' then
                    raise exception 'refused' using errcode = '23514';
                end if;
                return new;
            end $$;
         create trigger refuse_flag before update of silent_alerted_at on device
         for each row execute function refuse_flag()"
    ))
    .await;
    let reports = Runner::purge(w.f.db.database())
        .with_push(None)
        .run_once()
        .await;
    let silent = reports
        .iter()
        .find(|report| report.name == "check_silent_devices")
        .unwrap();
    assert!(matches!(silent.outcome, JobOutcome::Failed(_)));
    assert_eq!(
        w.f.scalar::<i64>(&format!(
            "select count(*) from push_outbox where tenant_id = '{second}'"
        ))
        .await,
        1
    );
    assert_eq!(w.outbox().await, 1);
    assert_eq!(
        w.f.scalar::<i64>(&format!(
            "select count(*) from device
             where tenant_id = '{first}' and silent_alerted_at is not null"
        ))
        .await,
        0
    );

    // Once the tenant works again, the next run raises its alert.
    w.f.run("drop trigger refuse_flag on device").await;
    let reports = Runner::purge(w.f.db.database())
        .with_push(None)
        .run_once()
        .await;
    assert!(
        reports
            .iter()
            .all(|report| !matches!(report.outcome, JobOutcome::Failed(_)))
    );
    assert_eq!(w.outbox().await, 2);
}

// ---- who gets an alert

#[tokio::test]
async fn a_person_gets_the_alerts_of_their_own_outlets_only() {
    let mut w = World::start().await;
    w.owner_phone().await;
    w.f.add_staff(MANAGER, "Manager", &[&id(1)]).await;
    w.f.add_staff("citra@warungsiti.example", "Manager", &[&id(2)])
        .await;
    w.phone(MANAGER, MANAGER_PHONE).await;
    w.phone("citra@warungsiti.example", "second-manager-phone")
        .await;

    w.open_shift(1).await;
    w.close_shift(1, 0).await;
    w.run().await;
    let mut got = w.google.sent();
    got.sort();
    assert_eq!(
        got,
        expected(&[
            (MANAGER_PHONE, "shift_closed"),
            (OWNER_PHONE, "shift_closed")
        ])
    );
}

#[tokio::test]
async fn the_close_of_a_moved_till_alerts_the_outlet_of_the_shift() {
    let mut w = World::start().await;
    w.owner_phone().await;
    w.f.add_staff(MANAGER, "Manager", &[&id(1)]).await;
    w.f.add_staff("citra@warungsiti.example", "Manager", &[&id(2)])
        .await;
    w.phone(MANAGER, MANAGER_PHONE).await;
    w.phone("citra@warungsiti.example", "second-manager-phone")
        .await;

    w.open_shift(1).await;
    let device = w.till.device.device.clone();
    w.till = w.f.till_of(&w.owner, 2, &KEY_A, Some(&device)).await;
    w.ctx.base = 500;
    w.ctx.epoch = w.till.device.epoch.clone();
    w.next = 1;
    assert_eq!(statuses(&w.close_shift(1, 0).await), ["applied"]);
    w.run().await;
    let mut got = w.google.sent();
    got.sort();
    assert_eq!(
        got,
        expected(&[
            (MANAGER_PHONE, "shift_closed"),
            (OWNER_PHONE, "shift_closed")
        ])
    );
}

#[tokio::test]
async fn a_role_without_the_permission_of_the_screen_gets_no_alert() {
    let mut w = World::start().await;
    w.owner_phone().await;
    w.f.add_staff(CASHIER, "Cashier", &[]).await;
    w.phone(CASHIER, CASHIER_PHONE).await;
    w.f.add_staff(MANAGER, "Manager", &[]).await;
    w.phone(MANAGER, MANAGER_PHONE).await;
    // The manager role loses `stock.view`, which the stock alert needs.
    w.f.run(
        "update role set permissions = array_remove(permissions, 'stock.view') where name = 'Manager'",
    )
    .await;

    w.open_shift(1).await;
    w.close_shift(1, 0).await;
    w.set_threshold(PLAIN, Some("50")).await;
    w.sell(1, PLAIN, 60).await;
    w.run().await;
    let mut got = w.google.sent();
    got.sort();
    assert_eq!(
        got,
        expected(&[
            (MANAGER_PHONE, "shift_closed"),
            (OWNER_PHONE, "low_stock"),
            (OWNER_PHONE, "shift_closed"),
        ])
    );
}

#[tokio::test]
async fn another_tenant_never_gets_an_alert_of_this_one() {
    let mut w = World::start().await;
    w.owner_phone().await;
    let other = "budi@kopibudi.example";
    common::sign_up(&w.f.app, &mut w.f.inbox, other).await;
    w.phone(other, "other-tenant-phone").await;
    w.open_shift(1).await;
    w.close_shift(1, 0).await;
    w.run().await;
    assert_eq!(w.google.sent(), expected(&[(OWNER_PHONE, "shift_closed")]));
}

// ---- a session that ends

#[tokio::test]
async fn a_signed_out_session_gets_nothing_and_its_token_is_dropped() {
    let mut w = World::start().await;
    let gone = w.phone(EMAIL, "gone-phone").await;
    w.phone(EMAIL, "kept-phone").await;
    let reply = send(&w.f.app, bearer(Method::POST, SIGN_OUT, &gone.access)).await;
    ok(&reply);
    w.open_shift(1).await;
    w.close_shift(1, 0).await;
    w.run().await;
    assert_eq!(w.google.sent(), expected(&[("kept-phone", "shift_closed")]));
    assert_eq!(w.tokens().await, 1);
    assert_eq!(w.outbox().await, 0);
}

#[tokio::test]
async fn a_reused_refresh_token_ends_the_session_and_with_it_the_alerts() {
    let mut w = World::start().await;
    let app = w.phone(EMAIL, OWNER_PHONE).await;
    for _ in 0..3 {
        // The second use is the grace, and the third is a reuse that ends the family.
        post_json(&w.f.app, REFRESH, json!({"refreshToken": app.refresh})).await;
    }
    w.open_shift(1).await;
    w.close_shift(1, 0).await;
    w.run().await;
    assert!(w.google.requests().is_empty());
    assert_eq!(w.tokens().await, 0);
}

#[tokio::test]
async fn a_refreshed_session_keeps_its_token() {
    let mut w = World::start().await;
    let app = w.phone(EMAIL, OWNER_PHONE).await;
    let reply = post_json(&w.f.app, REFRESH, json!({"refreshToken": app.refresh})).await;
    ok(&reply);
    w.open_shift(1).await;
    w.close_shift(1, 0).await;
    w.run().await;
    assert_eq!(w.google.sent(), expected(&[(OWNER_PHONE, "shift_closed")]));
}

#[tokio::test]
async fn a_password_change_and_a_deactivation_end_the_alerts() {
    let mut w = World::start().await;
    w.f.add_staff(MANAGER, "Manager", &[]).await;
    w.phone(MANAGER, MANAGER_PHONE).await;
    w.phone(EMAIL, OWNER_PHONE).await;
    let staff: String =
        w.f.scalar(&format!(
            "select id::text from staff where name = '{MANAGER}'"
        ))
        .await;
    let deactivated =
        w.f.post(&format!("/staff/{staff}/deactivate"), &w.owner, &json!({}))
            .await;
    ok(&deactivated);
    w.open_shift(1).await;
    w.close_shift(1, 0).await;
    w.run().await;
    assert_eq!(w.google.sent(), expected(&[(OWNER_PHONE, "shift_closed")]));
    assert_eq!(w.tokens().await, 1);

    let body = json!({"currentPassword": PASSWORD, "newPassword": NEW_PASSWORD});
    let changed = send(
        &w.f.app,
        post_json_with(CHANGE, Some(&w.owner.cookie), Some(&w.owner.csrf), &body),
    )
    .await;
    ok(&changed);
    w.open_shift(2).await;
    w.close_shift(2, 0).await;
    w.run().await;
    assert_eq!(w.google.requests().len(), 1);
    assert_eq!(w.tokens().await, 0);
}

// ---- what FCM answers

async fn one_alert(w: &mut World) {
    w.open_shift(1).await;
    w.close_shift(1, 0).await;
}

#[tokio::test]
async fn a_dead_token_is_dropped_with_its_alerts() {
    for (status, code) in [
        (404, "UNREGISTERED"),
        (400, "INVALID_ARGUMENT"),
        (403, "SENDER_ID_MISMATCH"),
    ] {
        let mut w = World::start().await;
        w.owner_phone().await;
        w.phone(EMAIL, "live-phone").await;
        one_alert(&mut w).await;
        w.google.fail_next(status, Some(code), None);
        w.run().await;
        // The first token of the run is the dead one, whichever the order of the two.
        assert_eq!(w.google.requests().len(), 2, "{code}");
        assert_eq!(w.tokens().await, 1, "{code}");
        assert_eq!(w.outbox().await, 0, "{code}");
    }
}

#[tokio::test]
async fn an_answer_no_rule_covers_defers_that_message_and_the_next_run_sends_the_rest() {
    // A 404 that is not UNREGISTERED and a 403 about one token: the token stays and its message
    // backs off.
    for (status, code) in [(404, "NOT_FOUND"), (403, "THIRD_PARTY_PERMISSION_DENIED")] {
        let mut w = World::start().await;
        w.owner_phone().await;
        w.phone(EMAIL, "second-phone").await;
        one_alert(&mut w).await;
        w.google.fail_next(status, Some(code), None);
        w.run().await;
        assert_eq!(w.google.requests().len(), 1, "{code}");
        assert_eq!(w.tokens().await, 2, "{code}");
        assert_eq!(w.outbox().await, 2, "{code}");
        assert_eq!(
            w.f.scalar::<i64>("select count(*) from push_outbox where attempts = 1")
                .await,
            1,
            "{code}"
        );
        // The message that backs off is not first any more, so the other one goes.
        w.run().await;
        assert_eq!(w.google.requests().len(), 2, "{code}");
        assert_eq!(w.outbox().await, 1, "{code}");
        let sent = w.google.sent();
        assert_ne!(sent[0].0, sent[1].0, "{code}");
    }
}

#[tokio::test]
async fn a_token_that_rotated_during_the_send_is_not_deleted_by_the_answer_for_the_old_one() {
    let mut w = World::start().await;
    let app = w.owner_phone().await;
    one_alert(&mut w).await;
    let gate = w.google.hold_next_message();
    w.google.fail_next(404, Some("UNREGISTERED"), None);
    let mut runner = Runner::purge(w.f.db.database()).with_push(Some(w.client.clone()));
    let run = tokio::spawn(async move { runner.run_once().await });
    // FCM has the message of the old token, and the app registers the new one before it answers.
    gate.arrived.notified().await;
    ok(&w.register(&app, "rotated-token").await);
    gate.release.notify_one();
    run.await.unwrap();
    assert_eq!(
        w.f.scalar::<String>("select token from push_token").await,
        "rotated-token"
    );
    // The alert waits for the new token.
    assert_eq!(w.outbox().await, 1);
    w.run().await;
    assert_eq!(
        w.google.sent().last().unwrap(),
        &("rotated-token".to_owned(), "shift_closed".to_owned())
    );
}

#[tokio::test]
async fn an_invalid_message_is_dropped_and_the_token_stays() {
    let mut w = World::start().await;
    w.owner_phone().await;
    one_alert(&mut w).await;
    w.google.fail_next(400, None, None);
    w.run().await;
    assert_eq!(w.tokens().await, 1);
    assert_eq!(w.outbox().await, 0);
    // Nothing is sent again.
    w.run().await;
    assert_eq!(w.google.requests().len(), 1);
}

#[tokio::test]
async fn an_unavailable_fcm_keeps_the_rows_waits_and_ends_the_run() {
    let mut w = World::start().await;
    w.owner_phone().await;
    w.phone(EMAIL, "second-phone").await;
    one_alert(&mut w).await;
    w.google.fail_next(503, Some("UNAVAILABLE"), Some(120));
    w.run().await;
    // The run ended at the first failure, so the other token was not tried.
    assert_eq!(w.google.requests().len(), 1);
    assert_eq!(w.outbox().await, 2);
    let attempts: i64 =
        w.f.scalar("select count(*) from push_outbox where attempts = 1")
            .await;
    assert_eq!(attempts, 1);
    let wait: f64 =
        w.f.scalar(
            "select extract(epoch from next_attempt_at - now())::float8 from push_outbox
             where attempts = 1",
        )
        .await;
    assert!((100.0..=125.0).contains(&wait), "{wait}");

    // Until the wait is over the next run sends the other token only.
    w.run().await;
    assert_eq!(w.google.requests().len(), 2);
    assert_eq!(w.outbox().await, 1);
    w.f.run("update push_outbox set next_attempt_at = now()")
        .await;
    w.run().await;
    assert_eq!(w.google.requests().len(), 3);
    assert_eq!(w.outbox().await, 0);
}

#[tokio::test]
async fn the_wait_after_a_failure_grows_and_stops_at_an_hour() {
    let mut w = World::start().await;
    w.owner_phone().await;
    one_alert(&mut w).await;
    let mut waits = Vec::new();
    for _ in 0..8 {
        w.google.fail_next(429, Some("QUOTA_EXCEEDED"), None);
        w.run().await;
        let wait: f64 = w
            .f
            .scalar("select extract(epoch from next_attempt_at - now())::float8 from push_outbox")
            .await;
        waits.push(wait.round() as i64 / 60);
        w.f.run("update push_outbox set next_attempt_at = now()")
            .await;
    }
    assert_eq!(waits, [1, 2, 4, 8, 16, 32, 60, 60]);
    assert_eq!(
        w.f.scalar::<i64>("select attempts::bigint from push_outbox")
            .await,
        8
    );
}

#[tokio::test]
async fn a_new_alert_does_not_skip_the_wait_of_an_earlier_failure() {
    let mut w = World::start().await;
    w.owner_phone().await;
    one_alert(&mut w).await;
    w.google.fail_next(503, Some("UNAVAILABLE"), None);
    w.run().await;
    w.open_shift(2).await;
    w.close_shift(2, 0).await;
    assert_eq!(w.outbox().await, 2);
    w.run().await;
    assert_eq!(w.google.requests().len(), 1);
}

#[tokio::test]
async fn an_alert_older_than_a_day_is_dropped_without_a_send() {
    let mut w = World::start().await;
    w.owner_phone().await;
    one_alert(&mut w).await;
    w.f.run("update push_outbox set created_at = now() - interval '25 hours'")
        .await;
    w.run().await;
    assert!(w.google.requests().is_empty());
    assert_eq!(w.outbox().await, 0);
    assert_eq!(w.tokens().await, 1);
}

#[tokio::test]
async fn a_token_endpoint_that_refuses_ends_the_run_and_loses_nothing() {
    let mut w = World::start().await;
    w.owner_phone().await;
    one_alert(&mut w).await;
    w.google.fail_token_endpoint(Some(400));
    w.run().await;
    assert!(w.google.requests().is_empty());
    assert_eq!(w.outbox().await, 1);
    assert_eq!(w.tokens().await, 1);
    // The refusal defers nothing: the next run goes on as soon as the endpoint answers.
    w.google.fail_token_endpoint(None);
    w.run().await;
    assert_eq!(w.google.exchanges().len(), 2);
    assert_eq!(w.outbox().await, 0);
}

#[tokio::test]
async fn a_token_endpoint_that_cannot_answer_now_is_tried_again_later() {
    for status in [429, 503] {
        let mut w = World::start().await;
        w.owner_phone().await;
        one_alert(&mut w).await;
        w.google.fail_token_endpoint(Some(status));
        w.run().await;
        assert!(w.google.requests().is_empty());
        assert_eq!(
            w.f.scalar::<i64>("select count(*) from push_outbox where attempts = 1")
                .await,
            1,
            "{status}"
        );
    }
}

#[tokio::test]
async fn a_refused_key_keeps_the_alerts_and_the_next_run_exchanges_again() {
    // 403 is what FCM answers when the key lacks its role or the API is off.
    for status in [401, 403] {
        let mut w = World::start().await;
        w.owner_phone().await;
        one_alert(&mut w).await;
        w.google.fail_next(status, None, None);
        w.run().await;
        assert_eq!(w.outbox().await, 1);
        assert_eq!(
            w.f.scalar::<i64>("select count(*) from push_outbox where attempts = 0")
                .await,
            1,
            "{status}"
        );
        w.run().await;
        assert_eq!(w.google.exchanges().len(), 2, "{status}");
        assert_eq!(w.outbox().await, 0);
        assert_eq!(
            w.google.requests().last().unwrap().authorization,
            "Bearer stand-in-token-2"
        );
    }
}

#[tokio::test]
async fn without_a_client_nothing_is_sent_and_the_dead_rows_are_still_purged() {
    let mut w = World::start().await;
    let gone = w.phone(EMAIL, "gone-phone").await;
    w.phone(EMAIL, "kept-phone").await;
    one_alert(&mut w).await;
    send(&w.f.app, bearer(Method::POST, SIGN_OUT, &gone.access)).await;
    w.run_with(None).await;
    assert!(w.google.requests().is_empty());
    assert_eq!(w.tokens().await, 1);
    // The rows of the live token wait for a client.
    assert_eq!(w.outbox().await, 1);
    w.run().await;
    assert_eq!(w.google.sent(), expected(&[("kept-phone", "shift_closed")]));
}

#[tokio::test]
async fn the_logs_never_show_a_key_a_token_or_an_assertion() {
    let (logs, _guard) = common::capture_logs();
    let mut w = World::start().await;
    w.owner_phone().await;
    one_alert(&mut w).await;
    w.google.fail_next(503, Some("UNAVAILABLE"), None);
    w.run().await;
    w.f.run("update push_outbox set next_attempt_at = now()")
        .await;
    w.google.fail_next(400, None, None);
    w.run().await;
    let text = logs.text();
    assert!(text.contains("FCM could not take a push message"), "{text}");
    assert!(text.contains("FCM refused a push message"), "{text}");
    for secret in [
        OWNER_PHONE,
        "stand-in-token",
        "BEGIN PRIVATE KEY",
        "assertion",
    ] {
        assert!(!text.contains(secret), "{secret} is in the logs");
    }
}
