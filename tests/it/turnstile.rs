use std::time::Duration;

use axum::{Router, http::StatusCode};
use lumio_api::{AppParts, Turnstile};
use serde_json::{Value, json};

use crate::common::{
    EMAIL, Inbox, Logs, Reply, START, TestDb, app_of, app_parts, assert_error, assert_ok,
    capture_logs, post_json, resend_to, stand_in,
    turnstile::{SECRET, TOKEN, siteverify_stand_in, turnstile_at},
};

const PASSED: &str = r#"{"success":true,"error-codes":[]}"#;

async fn app_with_check(db: &TestDb, turnstile: Option<Turnstile>) -> (Router, Inbox) {
    let (endpoint, requests) = stand_in(StatusCode::OK, Duration::ZERO).await;
    let app = app_of(AppParts {
        mail: resend_to(&endpoint),
        turnstile,
        ..app_parts(db.database())
    });
    (app, Inbox::from(requests))
}

async fn start(app: &Router, token: Value) -> Reply {
    post_json(app, START, json!({"email": EMAIL, "turnstileToken": token})).await
}

fn assert_challenge_failed(reply: &Reply) {
    assert_error(reply, StatusCode::BAD_REQUEST, "E-110017", "turnstileToken");
}

fn assert_no_secret(logs: &Logs) {
    let text = logs.text();
    assert!(!text.is_empty(), "nothing was captured");
    for secret in [SECRET, TOKEN, EMAIL] {
        assert!(!text.contains(secret), "a log line holds {secret}");
    }
}

fn error_lines(logs: &Logs) -> Vec<String> {
    logs.text()
        .lines()
        .filter(|line| line.contains(r#""level":"ERROR""#))
        .map(str::to_owned)
        .collect()
}

#[tokio::test]
async fn a_good_token_is_checked_with_the_secret_and_the_code_is_mailed() {
    let (logs, _default) = capture_logs();
    let db = TestDb::start().await;
    let (turnstile, mut checks) = siteverify_stand_in(StatusCode::OK, PASSED, Duration::ZERO).await;
    let (app, mut inbox) = app_with_check(&db, Some(turnstile)).await;

    assert_ok(&start(&app, json!(TOKEN)).await);
    assert_eq!(
        checks.try_recv().unwrap(),
        json!({"secret": SECRET, "response": TOKEN})
    );
    inbox.code().await;
    assert!(error_lines(&logs).is_empty(), "{}", logs.text());
    assert_no_secret(&logs);
}

#[tokio::test]
async fn a_token_cloudflare_refuses_answers_e_110017_and_spends_nothing_of_the_address() {
    let (logs, _default) = capture_logs();
    let db = TestDb::start().await;
    let mut mails = Vec::new();
    for (status, code) in [
        (StatusCode::OK, "invalid-input-response"),
        (StatusCode::OK, "timeout-or-duplicate"),
        (StatusCode::BAD_REQUEST, "missing-input-response"),
    ] {
        let body = json!({"success": false, "error-codes": [code]}).to_string();
        let (turnstile, _checks) = siteverify_stand_in(status, body, Duration::ZERO).await;
        let (app, inbox) = app_with_check(&db, Some(turnstile)).await;
        // More than the 3 mails an hour of one address.
        for _ in 0..4 {
            assert_challenge_failed(&start(&app, json!(TOKEN)).await);
        }
        mails.push(inbox);
    }
    for mut inbox in mails {
        inbox.assert_empty().await;
    }
    assert!(error_lines(&logs).is_empty(), "{}", logs.text());
    assert_no_secret(&logs);
}

#[tokio::test]
async fn a_missing_empty_or_too_long_token_is_refused_without_a_check() {
    let db = TestDb::start().await;
    let (turnstile, mut checks) = siteverify_stand_in(StatusCode::OK, PASSED, Duration::ZERO).await;
    let (app, mut inbox) = app_with_check(&db, Some(turnstile)).await;

    assert_challenge_failed(&post_json(&app, START, json!({"email": EMAIL})).await);
    for token in [json!(null), json!(""), json!("a".repeat(2049))] {
        assert_challenge_failed(&start(&app, token).await);
    }
    assert!(checks.try_recv().is_err(), "Cloudflare was asked");
    inbox.assert_empty().await;

    // The longest token is checked, and the address still has its budget.
    assert_ok(&start(&app, json!("a".repeat(2048))).await);
    inbox.code().await;
}

#[tokio::test]
async fn an_address_that_is_not_valid_is_refused_before_the_token_is_spent() {
    let db = TestDb::start().await;
    let (turnstile, mut checks) = siteverify_stand_in(StatusCode::OK, PASSED, Duration::ZERO).await;
    let (app, _inbox) = app_with_check(&db, Some(turnstile)).await;

    let body = json!({"email": "not-an-address", "turnstileToken": TOKEN});
    let reply = post_json(&app, START, body).await;
    assert_error(&reply, StatusCode::BAD_REQUEST, "E-110001", "email");
    assert!(checks.try_recv().is_err(), "Cloudflare was asked");
}

// Sends one sign-up through a check that cannot judge the token, and returns the one `ERROR` line.
async fn goes_on_unchecked(turnstile: Turnstile) -> String {
    let (logs, _default) = capture_logs();
    let db = TestDb::start().await;
    let (app, mut inbox) = app_with_check(&db, Some(turnstile)).await;

    assert_ok(&start(&app, json!(TOKEN)).await);
    inbox.code().await;
    assert_no_secret(&logs);
    let mut errors = error_lines(&logs);
    assert_eq!(errors.len(), 1, "{}", logs.text());
    errors.remove(0)
}

#[tokio::test]
async fn a_fault_that_is_not_the_visitors_lets_the_sign_up_through_and_logs_its_kind() {
    let failed = |codes: Value| json!({"success": false, "error-codes": codes}).to_string();
    let ok = StatusCode::OK;
    for (status, body, kind) in [
        (ok, failed(json!(["invalid-input-secret"])), "secret key"),
        (ok, failed(json!(["missing-input-secret"])), "secret key"),
        (ok, failed(json!(["bad-request"])), "malformed"),
        (ok, failed(json!(["internal-error"])), "internal error"),
        (
            ok,
            failed(json!(["a-new-code"])),
            "unknown or no error code",
        ),
        (ok, failed(json!([])), "unknown or no error code"),
        (
            ok,
            failed(json!(["invalid-input-response", "internal-error"])),
            "internal error",
        ),
        (
            StatusCode::BAD_REQUEST,
            failed(json!(["invalid-input-secret"])),
            "secret key",
        ),
        (StatusCode::INTERNAL_SERVER_ERROR, String::new(), "500"),
        (ok, "<html>".to_owned(), "could not be read"),
        (ok, " ".repeat(9000) + PASSED, "could not be read"),
    ] {
        let (turnstile, _checks) = siteverify_stand_in(status, body, Duration::ZERO).await;
        let error = goes_on_unchecked(turnstile).await;
        assert!(error.contains(kind), "{kind}: {error}");
    }
}

#[tokio::test]
async fn no_answer_from_cloudflare_lets_the_sign_up_through() {
    let (slow, _checks) =
        siteverify_stand_in(StatusCode::OK, PASSED, Duration::from_secs(300)).await;
    let error = goes_on_unchecked(slow).await;
    assert!(error.contains("timed out"), "{error}");

    // Port 1 refuses connections.
    let error = goes_on_unchecked(turnstile_at("http://127.0.0.1:1/siteverify")).await;
    assert!(error.contains("connection failed"), "{error}");
}

#[tokio::test]
async fn with_the_challenge_off_a_request_is_accepted_with_and_without_a_token() {
    let db = TestDb::start().await;
    let (app, mut inbox) = app_with_check(&db, None).await;

    assert_ok(&post_json(&app, START, json!({"email": EMAIL})).await);
    inbox.code().await;
    for token in [json!(TOKEN), json!(""), json!("a".repeat(2049))] {
        assert_ok(&start(&app, token).await);
    }
}
