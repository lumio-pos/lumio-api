// Alone in its own test binary: tracing caches whether a callsite is enabled, so a test in
// another thread that logs first, with no subscriber, can hide these logs from the one set here.

use std::{
    io,
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::http::Method;
use serde_json::json;

mod common;
use common::{
    BUSINESS, CHANGE, CONFIRM, EMAIL, GET_SESSION, NEW_PASSWORD, PASSWORD, REQUEST_RESET, RESET,
    SIGN_IN, START, SignedIn, TestDb, WRONG_PASSWORD, app, app_with_inbox, assert_ok, confirm_body,
    post_json, post_json_with, request, run, send, sign_up,
};

#[derive(Clone, Default)]
struct Logs(Arc<Mutex<Vec<u8>>>);

impl Logs {
    fn text(&self) -> String {
        String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
    }

    fn mails(&self, kind: &str) -> usize {
        self.text().matches(&format!(r#""kind":"{kind}""#)).count()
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

// The mail runs in a task spawned after the answer.
async fn let_the_mail_task_run() {
    tokio::time::sleep(Duration::from_millis(50)).await;
}

// The log transport shows which mail goes out and nothing else.
#[tokio::test]
async fn the_log_transport_names_the_kind_of_mail_and_nothing_else() {
    let logs = Logs::default();
    let writer = logs.clone();
    let subscriber = tracing_subscriber::fmt()
        .json()
        .with_max_level(tracing::Level::TRACE)
        .with_writer(move || writer.clone())
        .finish();
    let _default = tracing::subscriber::set_default(subscriber);

    let db = TestDb::start().await;
    let app = app(db.database());

    post_json(&app, START, json!({"email": EMAIL})).await;
    let_the_mail_task_run().await;

    let text = logs.text();
    assert_eq!(logs.mails("registration_code"), 1, "{text}");
    assert!(text.contains("email not sent"), "{text}");
    assert!(!text.contains(EMAIL), "{text}");
}

// Which mail goes out follows the case, and no secret of it or of the sign-up reaches a log line.
#[tokio::test]
async fn a_code_and_a_notice_are_mailed_after_the_answer_and_no_secret_is_logged() {
    let logs = Logs::default();
    let writer = logs.clone();
    let subscriber = tracing_subscriber::fmt()
        .json()
        .with_max_level(tracing::Level::TRACE)
        .with_writer(move || writer.clone())
        .finish();
    let _default = tracing::subscriber::set_default(subscriber);

    let db = TestDb::start().await;
    let (app, mut inbox) = app_with_inbox(db.database());
    let mut superuser = db.connect("postgres").await;

    post_json(&app, START, json!({"email": EMAIL})).await;
    let code = inbox.code().await;
    inbox.assert_empty().await;

    assert_ok(&post_json(&app, CONFIRM, confirm_body(EMAIL, &code)).await);

    post_json(&app, START, json!({"email": EMAIL})).await;
    assert_eq!(
        inbox.mail().await.subject,
        "You already have a Lumio account"
    );
    inbox.assert_empty().await;

    sqlx::query(
        "insert into registration_failure (email, wrong_code_count, window_started_at)
         values ('dropped@example.test', 100, now())",
    )
    .execute(&mut superuser)
    .await
    .unwrap();
    post_json(&app, START, json!({"email": "dropped@example.test"})).await;
    inbox.assert_empty().await;

    let text = logs.text();
    for secret in [code.as_str(), PASSWORD, EMAIL, BUSINESS] {
        assert!(!text.contains(secret), "a log line holds {secret}");
    }
}

// The cookie and the CSRF token are bearer secrets, so no log line of a request that carries or
// makes one may print either, a failed sign-in included.
#[tokio::test]
async fn a_session_token_and_a_csrf_token_are_never_logged() {
    let logs = Logs::default();
    let writer = logs.clone();
    let subscriber = tracing_subscriber::fmt()
        .json()
        .with_max_level(tracing::Level::TRACE)
        .with_writer(move || writer.clone())
        .finish();
    let _default = tracing::subscriber::set_default(subscriber);

    let db = TestDb::start().await;
    let (app, mut inbox) = app_with_inbox(db.database());
    sign_up(&app, &mut inbox, EMAIL).await;

    let reply = post_json(&app, SIGN_IN, json!({"email": EMAIL, "password": PASSWORD})).await;
    let signed_in = SignedIn::of(&reply);
    for (method, path) in [
        (Method::GET, GET_SESSION),
        (Method::POST, "/api/auth/sign-out"),
    ] {
        let request = request(method, path, Some(&signed_in.cookie), Some(&signed_in.csrf));
        assert_eq!(send(&app, request).await.status, 200);
    }
    post_json(
        &app,
        SIGN_IN,
        json!({"email": EMAIL, "password": WRONG_PASSWORD}),
    )
    .await;

    let text = logs.text();
    assert!(text.contains("sign-in"), "{text}");
    for secret in [
        signed_in.token.as_str(),
        signed_in.csrf.as_str(),
        PASSWORD,
        WRONG_PASSWORD,
    ] {
        assert!(!text.contains(secret), "a log line holds {secret}");
    }
}

// A link is mailed only for an address with an account, and neither the link, the token, the
// address nor a password reaches a log line, whether the reset works or the token is refused.
#[tokio::test]
async fn a_reset_link_a_token_and_the_passwords_are_never_logged() {
    let logs = Logs::default();
    let writer = logs.clone();
    let subscriber = tracing_subscriber::fmt()
        .json()
        .with_max_level(tracing::Level::TRACE)
        .with_writer(move || writer.clone())
        .finish();
    let _default = tracing::subscriber::set_default(subscriber);

    let db = TestDb::start().await;
    let (app, mut inbox) = app_with_inbox(db.database());
    let mut superuser = db.connect("postgres").await;
    sign_up(&app, &mut inbox, EMAIL).await;

    post_json(&app, REQUEST_RESET, json!({"email": "nobody@example.test"})).await;
    inbox.assert_empty().await;

    post_json(&app, REQUEST_RESET, json!({"email": EMAIL})).await;
    let (first_link, first_token) = inbox.reset_link().await;

    // Asking again within 2 minutes sends nothing, and a request after that sends a new link.
    post_json(&app, REQUEST_RESET, json!({"email": EMAIL})).await;
    inbox.assert_empty().await;
    run(
        &mut superuser,
        "update reset_token set created_at = now() - interval '3 minutes'",
    )
    .await;
    post_json(&app, REQUEST_RESET, json!({"email": EMAIL})).await;
    let (link, token) = inbox.reset_link().await;

    let reset = |token: &str| {
        post_json(
            &app,
            RESET,
            json!({"token": token, "password": NEW_PASSWORD}),
        )
    };
    assert_ok(&reset(&token).await);
    assert_eq!(reset(&token).await.status, 400);

    let signed_in = SignedIn::of(
        &post_json(
            &app,
            SIGN_IN,
            json!({"email": EMAIL, "password": NEW_PASSWORD}),
        )
        .await,
    );
    let change = post_json_with(
        CHANGE,
        Some(&signed_in.cookie),
        Some(&signed_in.csrf),
        &json!({"currentPassword": WRONG_PASSWORD, "newPassword": PASSWORD}),
    );
    assert_eq!(send(&app, change).await.status, 400);

    let text = logs.text();
    for secret in [
        first_link.as_str(),
        first_token.as_str(),
        link.as_str(),
        token.as_str(),
        EMAIL,
        PASSWORD,
        NEW_PASSWORD,
        WRONG_PASSWORD,
        signed_in.token.as_str(),
        signed_in.csrf.as_str(),
    ] {
        assert!(!text.contains(secret), "a log line holds {secret}");
    }
}
