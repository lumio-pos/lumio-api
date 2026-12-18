// Alone in its own test binary: tracing caches whether a callsite is enabled, so a test in
// another thread that logs first, with no subscriber, can hide these logs from the one set here.
// Every test here sets a subscriber for that reason.

use std::{
    io,
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, StatusCode, header},
};
use lumio_api::{MailFrom, MailTransport, ResendApiKey};
use serde_json::{Value, json};
use tokio::{net::TcpListener, sync::mpsc};
use tracing::subscriber::DefaultGuard;

mod common;
use common::{
    CONFIRM, EMAIL, NEW_PASSWORD, PASSWORD, REQUEST_RESET, RESET, START, TestDb, WEB_ORIGIN,
    app_with_transport, assert_ok, code_in, confirm_body, link_in, post_json,
};

const API_KEY: &str = "re_test_key_0123456789";
const SENDER: &str = "Lumio <no-reply@lumio.test>";

#[derive(Clone, Default)]
struct Logs(Arc<Mutex<Vec<u8>>>);

impl Logs {
    fn text(&self) -> String {
        String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
    }
}

impl io::Write for Logs {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn capture_logs() -> (Logs, DefaultGuard) {
    let logs = Logs::default();
    let writer = logs.clone();
    let subscriber = tracing_subscriber::fmt()
        .json()
        .with_max_level(tracing::Level::TRACE)
        .with_writer(move || writer.clone())
        .finish();
    (logs, tracing::subscriber::set_default(subscriber))
}

// What the stand-in for Resend got: the bearer header and the JSON body.
struct Received {
    authorization: String,
    body: Value,
}

#[derive(Clone)]
struct StandIn {
    status: StatusCode,
    delay: Duration,
    received: mpsc::UnboundedSender<Received>,
}

async fn resend_endpoint(
    State(stand_in): State<StandIn>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> StatusCode {
    let authorization = headers[header::AUTHORIZATION].to_str().unwrap().to_owned();
    stand_in
        .received
        .send(Received {
            authorization,
            body,
        })
        .unwrap();
    tokio::time::sleep(stand_in.delay).await;
    stand_in.status
}

// A server on a loopback port that answers like Resend's `POST /emails`, so no test reaches the
// internet. Returns its URL and the requests it gets.
async fn stand_in(
    status: StatusCode,
    delay: Duration,
) -> (String, mpsc::UnboundedReceiver<Received>) {
    let (received, requests) = mpsc::unbounded_channel();
    let router = Router::new().fallback(resend_endpoint).with_state(StandIn {
        status,
        delay,
        received,
    });
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/emails", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await });
    (url, requests)
}

fn resend_to(endpoint: &str) -> MailTransport {
    MailTransport::resend(
        endpoint,
        ResendApiKey::new(API_KEY.to_owned()),
        MailFrom::new(SENDER.to_owned()),
    )
    .unwrap()
}

async fn next(requests: &mut mpsc::UnboundedReceiver<Received>) -> Received {
    tokio::time::timeout(Duration::from_secs(10), requests.recv())
        .await
        .expect("Resend got no request")
        .unwrap()
}

#[tokio::test]
async fn resend_gets_the_code_and_the_reset_link_as_a_json_post_with_the_bearer_key() {
    let (_logs, _default) = capture_logs();
    let (endpoint, mut requests) = stand_in(StatusCode::OK, Duration::ZERO).await;
    let db = TestDb::start().await;
    let app = app_with_transport(db.database(), resend_to(&endpoint));

    assert_ok(&post_json(&app, START, json!({"email": EMAIL})).await);
    let request = next(&mut requests).await;
    assert_eq!(request.authorization, format!("Bearer {API_KEY}"));
    assert_eq!(request.body["from"], SENDER);
    assert_eq!(request.body["to"], json!([EMAIL]));
    assert_eq!(request.body["subject"], "Your Lumio sign-up code");
    let text = request.body["text"].as_str().unwrap();
    assert!(text.contains("10 minutes"), "{text}");
    let code = code_in(text);
    assert_ok(&post_json(&app, CONFIRM, confirm_body(EMAIL, &code)).await);

    assert_ok(&post_json(&app, REQUEST_RESET, json!({"email": EMAIL})).await);
    let request = next(&mut requests).await;
    assert_eq!(request.authorization, format!("Bearer {API_KEY}"));
    assert_eq!(request.body["to"], json!([EMAIL]));
    assert_eq!(request.body["subject"], "Reset your Lumio password");
    let text = request.body["text"].as_str().unwrap();
    assert!(text.contains("30 minutes"), "{text}");
    let link = link_in(text);
    let token = link
        .strip_prefix(&format!("{WEB_ORIGIN}/reset-password?token="))
        .unwrap();
    let reset = json!({"token": token, "password": NEW_PASSWORD});
    assert_ok(&post_json(&app, RESET, reset).await);
}

#[tokio::test]
async fn a_failed_send_leaves_the_answer_alone_and_logs_no_secret() {
    let (logs, _default) = capture_logs();
    let (broken, mut requests) = stand_in(StatusCode::INTERNAL_SERVER_ERROR, Duration::ZERO).await;
    // A port nothing listens on: the stand-in's listener is gone once its task ends.
    let closed = {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        format!("http://{}/emails", listener.local_addr().unwrap())
    };
    let db = TestDb::start().await;
    let broken_app = app_with_transport(db.database(), resend_to(&broken));
    let closed_app = app_with_transport(db.database(), resend_to(&closed));

    let reply = post_json(&broken_app, START, json!({"email": EMAIL})).await;
    assert_ok(&reply);
    let code = code_in(next(&mut requests).await.body["text"].as_str().unwrap());
    let refused = post_json(&closed_app, START, json!({"email": EMAIL})).await;
    assert_ok(&refused);
    assert_eq!(refused.body, reply.body);

    // Both sends have failed once their warnings are logged.
    let text = loop {
        let text = logs.text();
        if text.matches("email not sent").count() == 2 {
            break text;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    assert!(text.contains("Resend answered 500"), "{text}");
    assert!(text.contains("connection to Resend failed"), "{text}");
    for secret in [EMAIL, API_KEY, code.as_str(), PASSWORD] {
        assert!(!text.contains(secret), "a log line holds {secret}");
    }
}

#[tokio::test]
async fn a_slow_resend_does_not_slow_the_answer() {
    let (_logs, _default) = capture_logs();
    let (endpoint, mut requests) = stand_in(StatusCode::OK, Duration::from_secs(300)).await;
    let db = TestDb::start().await;
    let app = app_with_transport(db.database(), resend_to(&endpoint));

    let answer = tokio::time::timeout(
        Duration::from_secs(5),
        post_json(&app, START, json!({"email": EMAIL})),
    )
    .await
    .expect("the answer waited for Resend");
    assert_ok(&answer);
    next(&mut requests).await;
}
