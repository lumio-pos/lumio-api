// Alone in its own test binary: tracing caches whether a callsite is enabled, so a test in
// another thread that logs first, with no subscriber, can hide these logs from the one set here.

use std::time::Duration;

use axum::http::Method;
use serde_json::json;

mod common;
use common::{
    APP_SIGN_IN, BUSINESS, CHANGE, CONFIRM, EMAIL, GET_SESSION, NEW_PASSWORD, PASSWORD, REFRESH,
    REQUEST_RESET, RESET, SIGN_IN, START, SignedIn, TestDb, WRONG_PASSWORD, app, app_with_inbox,
    assert_ok, bearer, capture_logs, confirm_body, holds_token, post_json, post_json_with, request,
    run, send, sign_up,
};

// The mail runs in a task spawned after the answer.
async fn let_the_mail_task_run() {
    tokio::time::sleep(Duration::from_millis(50)).await;
}

// The log transport shows which mail goes out and nothing else.
#[tokio::test]
async fn the_log_transport_names_the_kind_of_mail_and_nothing_else() {
    let (logs, _default) = capture_logs();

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
    let (logs, _default) = capture_logs();

    let db = TestDb::start().await;
    let (app, mut inbox) = app_with_inbox(db.database()).await;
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
    assert!(!holds_token(&text, &code), "a log line holds the code");
    for secret in [PASSWORD, EMAIL, BUSINESS] {
        assert!(!text.contains(secret), "a log line holds {secret}");
    }
}

// The cookie and the CSRF token are bearer secrets, so no log line of a request that carries or
// makes one may print either, a failed sign-in included.
#[tokio::test]
async fn a_session_token_and_a_csrf_token_are_never_logged() {
    let (logs, _default) = capture_logs();

    let db = TestDb::start().await;
    let (app, mut inbox) = app_with_inbox(db.database()).await;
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
    let (logs, _default) = capture_logs();

    let db = TestDb::start().await;
    let (app, mut inbox) = app_with_inbox(db.database()).await;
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

// The access token and the refresh token are bearer secrets: no log line of a request that makes,
// carries, swaps or revokes one may print either, a refused refresh and a reuse included.
#[tokio::test]
async fn an_app_access_token_and_a_refresh_token_are_never_logged() {
    let (logs, _default) = capture_logs();

    let db = TestDb::start().await;
    let (app, mut inbox) = app_with_inbox(db.database()).await;
    sign_up(&app, &mut inbox, EMAIL).await;

    let tokens_of = |reply: &common::Reply| {
        let result = &reply.body["result"];
        (
            result["accessToken"].as_str().unwrap().to_owned(),
            result["refreshToken"].as_str().unwrap().to_owned(),
        )
    };
    let first = tokens_of(
        &post_json(
            &app,
            APP_SIGN_IN,
            json!({"email": EMAIL, "password": PASSWORD}),
        )
        .await,
    );
    let refresh = |token: &str| post_json(&app, REFRESH, json!({"refreshToken": token}));
    let second = tokens_of(&refresh(&first.1).await);
    // The same token again is the grace, and a third use is a reuse that ends the family.
    let graced = tokens_of(&refresh(&first.1).await);
    assert_eq!(refresh(&first.1).await.status, 401);
    let signed_in = tokens_of(
        &post_json(
            &app,
            APP_SIGN_IN,
            json!({"email": EMAIL, "password": PASSWORD}),
        )
        .await,
    );
    for (method, path) in [
        (Method::GET, GET_SESSION),
        (Method::POST, "/api/auth/sign-out"),
    ] {
        assert_eq!(
            send(&app, bearer(method, path, &signed_in.0)).await.status,
            200
        );
    }
    // A dead access token and a wrong password are refused and logged too.
    assert_eq!(
        send(&app, bearer(Method::GET, GET_SESSION, &second.0))
            .await
            .status,
        401
    );
    post_json(
        &app,
        APP_SIGN_IN,
        json!({"email": EMAIL, "password": WRONG_PASSWORD}),
    )
    .await;

    let text = logs.text();
    assert!(text.contains("refresh-token"), "{text}");
    for secret in [
        first.0.as_str(),
        first.1.as_str(),
        second.0.as_str(),
        second.1.as_str(),
        graced.0.as_str(),
        graced.1.as_str(),
        signed_in.0.as_str(),
        signed_in.1.as_str(),
        EMAIL,
        PASSWORD,
        WRONG_PASSWORD,
    ] {
        assert!(!text.contains(secret), "a log line holds {secret}");
    }
}
