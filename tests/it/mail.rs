use std::time::{Duration, Instant};

use axum::{Router, http::StatusCode};
use serde_json::json;
use tokio::{net::TcpListener, sync::mpsc};

use crate::common::{
    API_KEY, CONFIRM, EMAIL, Logs, NEW_PASSWORD, PASSWORD, REQUEST_RESET, RESET, Received, SENDER,
    START, TestDb, WEB_ORIGIN, app_with_transport, assert_ok, capture_logs, code_in, confirm_body,
    holds_token, link_in, post_json, resend_to, stand_in,
};

const OTHER_EMAIL: &str = "budi@warungbudi.example";

// The sends run in tasks after the answer, so the log lines they leave come a moment later. A
// regression that stops logging fails here and does not hang the run.
async fn logs_until(logs: &Logs, done: impl Fn(&str) -> bool) -> String {
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let text = logs.text();
            if done(&text) {
                return text;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the expected log lines did not appear")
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
        .strip_prefix(&format!("{WEB_ORIGIN}/reset-password#token="))
        .unwrap();
    let reset = json!({"token": token, "password": NEW_PASSWORD});
    assert_ok(&post_json(&app, RESET, reset).await);
}

#[tokio::test]
async fn a_failed_send_leaves_the_answer_alone_and_logs_no_secret() {
    let (logs, _default) = capture_logs();
    let (broken, mut requests) = stand_in(StatusCode::INTERNAL_SERVER_ERROR, Duration::ZERO).await;
    // Port 1 refuses connections. A port bound and freed here could be taken by another test.
    let closed = "http://127.0.0.1:1/emails";
    let db = TestDb::start().await;
    let broken_app = app_with_transport(db.database(), resend_to(&broken));
    let closed_app = app_with_transport(db.database(), resend_to(closed));

    let reply = post_json(&broken_app, START, json!({"email": EMAIL})).await;
    assert_ok(&reply);
    let code = code_in(next(&mut requests).await.body["text"].as_str().unwrap());
    let refused = post_json(&closed_app, START, json!({"email": OTHER_EMAIL})).await;
    assert_ok(&refused);
    assert_eq!(refused.body, reply.body);

    // Both sends have failed once their warnings are logged.
    let text = logs_until(&logs, |text| text.matches("email not sent").count() == 2).await;
    assert!(text.contains("Resend answered 500"), "{text}");
    assert!(text.contains("connection to Resend failed"), "{text}");
    assert!(!holds_token(&text, &code), "a log line holds the code");
    for secret in [EMAIL, OTHER_EMAIL, API_KEY, PASSWORD] {
        assert!(!text.contains(secret), "a log line holds {secret}");
    }
}

#[tokio::test]
async fn a_refused_key_or_sender_is_logged_as_an_error() {
    let (logs, _default) = capture_logs();
    let db = TestDb::start().await;
    // The stand-in answers only while its receiver lives.
    let mut inboxes = Vec::new();
    for (status, email) in [
        (StatusCode::UNAUTHORIZED, EMAIL),
        (StatusCode::FORBIDDEN, OTHER_EMAIL),
    ] {
        let (endpoint, requests) = stand_in(status, Duration::ZERO).await;
        inboxes.push(requests);
        let app = app_with_transport(db.database(), resend_to(&endpoint));
        assert_ok(&post_json(&app, START, json!({"email": email})).await);
    }

    let text = logs_until(&logs, |text| text.matches("email not sent").count() == 2).await;
    let errors: Vec<_> = text.lines().filter(|line| line.contains("ERROR")).collect();
    assert_eq!(errors.len(), 2, "{text}");
    for error in errors {
        assert!(error.contains("check the API key"), "{error}");
    }
    for secret in [EMAIL, OTHER_EMAIL, API_KEY] {
        assert!(!text.contains(secret), "a log line holds {secret}");
    }
}

#[tokio::test]
async fn a_slow_resend_does_not_slow_the_answer_and_the_send_times_out() {
    let (logs, _default) = capture_logs();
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

    // The send timeout ends the request, which is what keeps tasks from piling up.
    let text = logs_until(&logs, |text| {
        text.contains("the request to Resend timed out")
    })
    .await;
    for secret in [EMAIL, API_KEY] {
        assert!(!text.contains(secret), "a log line holds {secret}");
    }
}

#[tokio::test]
async fn a_ninth_concurrent_send_waits_for_a_slot_and_is_sent_without_slowing_any_answer() {
    let (endpoint, mut requests) = stand_in(StatusCode::OK, Duration::from_secs(300)).await;
    let db = TestDb::start().await;
    let app = app_with_transport(db.database(), resend_to(&endpoint));

    for n in 1..=9 {
        let email = format!("user{n}@warungsiti.example");
        let answer = tokio::time::timeout(
            Duration::from_secs(5),
            post_json(&app, START, json!({"email": email})),
        )
        .await
        .expect("the answer waited for a mail slot");
        assert_ok(&answer);
    }
    for _ in 0..8 {
        next(&mut requests).await;
    }
    assert!(requests.try_recv().is_err(), "a ninth send did not wait");

    // The send timeout ends the first eight, and the ninth takes a slot.
    tokio::time::timeout(Duration::from_secs(30), requests.recv())
        .await
        .expect("the ninth mail was dropped")
        .unwrap();
}

#[tokio::test]
async fn a_stop_waits_for_the_email_that_is_under_way() {
    // Unlike `stand_in`, it records an email only once it has accepted it, which takes a while.
    let (accepted, mut emails) = mpsc::unbounded_channel();
    let slow_resend = Router::new().fallback(move || async move {
        tokio::time::sleep(Duration::from_secs(1)).await;
        accepted.send(()).unwrap();
    });
    let resend = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}/emails", resend.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(resend, slow_resend).await });
    let db = TestDb::start().await;
    let mail = resend_to(&endpoint);
    let app = app_with_transport(db.database(), mail.clone());

    assert_ok(&post_json(&app, START, json!({"email": EMAIL})).await);
    mail.wait_for_sends(Duration::from_secs(8)).await;

    emails.try_recv().expect("the stop did not wait");
}

#[tokio::test]
async fn a_resend_that_never_answers_holds_a_stop_for_the_limit_only() {
    let (logs, _default) = capture_logs();
    let (endpoint, _requests) = stand_in(StatusCode::OK, Duration::from_secs(300)).await;
    let db = TestDb::start().await;
    let mail = resend_to(&endpoint);
    let app = app_with_transport(db.database(), mail.clone());

    assert_ok(&post_json(&app, START, json!({"email": EMAIL})).await);
    let started = Instant::now();
    mail.wait_for_sends(Duration::from_millis(200)).await;
    let elapsed = started.elapsed();

    // Well under the 10 s the send itself may take.
    assert!(elapsed < Duration::from_secs(5), "{elapsed:?}");
    let text = logs.text();
    let given_up = text
        .lines()
        .find(|line| line.contains("emails given up"))
        .expect("no warning");
    assert!(given_up.contains("WARN"), "{given_up}");
    assert!(given_up.contains(r#""count":1"#), "{given_up}");
    assert!(!text.contains(EMAIL), "a log line holds the address");
}
