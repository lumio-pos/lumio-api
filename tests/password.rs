use std::time::Duration;

use axum::{
    Router,
    body::Body,
    http::{Method, Request, StatusCode, header},
};
use serde_json::json;
use sqlx::PgConnection;

mod common;
use common::{
    CHANGE, EMAIL, GET_SESSION, Inbox, NEW_PASSWORD, PASSWORD, REQUEST_RESET, RESET, Reply,
    SIGN_IN, SignedIn, TestDb, WEB_ORIGIN, WRONG_PASSWORD, app_with_inbox, assert_error, assert_ok,
    post_json, post_json_with, request, run, scalar, send, sign_up,
};

// A token the test plants in a row that no email carries a token for, to show the row is unusable.
const TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

// The unusable token that a reset request for an address without an account stores and mails
// nothing for. The test plants one it knows in every row.
async fn know_the_token(superuser: &mut PgConnection, token: &str) {
    sqlx::query("update reset_token set token_hash = sha256(convert_to($1, 'UTF8'))")
        .bind(token)
        .execute(superuser)
        .await
        .unwrap();
}

struct Fixture {
    db: TestDb,
    app: Router,
    inbox: Inbox,
    superuser: PgConnection,
}

impl Fixture {
    async fn signed_up() -> Self {
        let db = TestDb::start().await;
        let (app, mut inbox) = app_with_inbox(db.database()).await;
        let superuser = db.connect("postgres").await;
        sign_up(&app, &mut inbox, EMAIL).await;
        Self {
            db,
            app,
            inbox,
            superuser,
        }
    }

    async fn sign_in(&self, password: &str) -> Reply {
        post_json(
            &self.app,
            SIGN_IN,
            json!({"email": EMAIL, "password": password}),
        )
        .await
    }

    async fn signed_in(&self) -> SignedIn {
        let reply = self.sign_in(PASSWORD).await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        SignedIn::of(&reply)
    }

    async fn assert_sign_in_refused(&self, password: &str) {
        assert_error(
            &self.sign_in(password).await,
            StatusCode::UNAUTHORIZED,
            "E-110005",
            "_root",
        );
    }

    async fn request_reset(&self, email: &str) -> Reply {
        post_json(&self.app, REQUEST_RESET, json!({"email": email})).await
    }

    // Asks for a link and returns the token from the email.
    async fn request_reset_and_read_token(&mut self) -> String {
        assert_ok(&self.request_reset(EMAIL).await);
        self.inbox.token().await
    }

    // A new request within 2 minutes of the last one is throttled, so tests that ask again move
    // the stored tokens back in time first.
    async fn age_the_tokens(&mut self) {
        self.run("update reset_token set created_at = now() - interval '3 minutes'")
            .await;
    }

    async fn reset(&self, token: &str, password: &str) -> Reply {
        post_json(
            &self.app,
            RESET,
            json!({"token": token, "password": password}),
        )
        .await
    }

    async fn change(&self, signed_in: &SignedIn, current: &str, new: &str) -> Reply {
        let body = json!({"currentPassword": current, "newPassword": new});
        let request = post_json_with(
            CHANGE,
            Some(&signed_in.cookie),
            Some(&signed_in.csrf),
            &body,
        );
        send(&self.app, request).await
    }

    async fn session_status(&self, signed_in: &SignedIn) -> StatusCode {
        let request = request(Method::GET, GET_SESSION, Some(&signed_in.cookie), None);
        send(&self.app, request).await.status
    }

    async fn scalar<T>(&mut self, sql: &str) -> T
    where
        T: for<'r> sqlx::Decode<'r, sqlx::Postgres> + sqlx::Type<sqlx::Postgres> + Send + Unpin,
    {
        scalar(&mut self.superuser, sql).await
    }

    async fn run(&mut self, sql: &str) {
        run(&mut self.superuser, sql).await;
    }

    async fn audit_count(&mut self, action: &str) -> i64 {
        self.scalar(&format!(
            "select count(*) from audit_event where action = '{action}'
               and entity_type = 'account' and actor_staff_id is not null"
        ))
        .await
    }
}

fn assert_bad_link(reply: &Reply) {
    assert_error(reply, StatusCode::BAD_REQUEST, "E-110008", "token");
}

#[tokio::test]
async fn a_reset_request_answers_alike_and_writes_alike_for_every_kind_of_email() {
    let mut f = Fixture::signed_up().await;

    let known = f.request_reset(EMAIL).await;
    assert_ok(&known);
    f.inbox.token().await;
    let tokens: i64 = f.scalar("select count(*) from reset_token").await;
    assert_eq!(tokens, 1);

    let unknown = f.request_reset("nobody@example.test").await;
    assert_ok(&unknown);
    f.inbox.assert_empty().await;
    let tokens: i64 = f.scalar("select count(*) from reset_token").await;
    assert_eq!(tokens, 2, "an unknown email stores a token too");

    f.age_the_tokens().await;
    // An account without a staff profile cannot sign in, and answers like the others.
    f.run("update staff set account_id = null").await;
    let cannot_sign_in = f.request_reset(EMAIL).await;
    assert_ok(&cannot_sign_in);
    f.inbox.token().await;
    let tokens: i64 = f.scalar("select count(*) from reset_token").await;
    assert_eq!(tokens, 2, "one token replaced one, one was added");

    // A locked account is a known one.
    f.age_the_tokens().await;
    f.run("update account set locked_until = now() + interval '10 minutes'")
        .await;
    let locked = f.request_reset(EMAIL).await;
    assert_ok(&locked);
    f.inbox.token().await;

    for reply in [&unknown, &cannot_sign_in, &locked] {
        assert_eq!(reply.status, known.status);
        assert_eq!(reply.body["message"], known.body["message"]);
        assert_eq!(reply.body["errors"], known.body["errors"]);
        assert_eq!(reply.body["result"], known.body["result"]);
    }
}

#[tokio::test]
async fn only_the_latest_link_of_an_account_works() {
    let mut f = Fixture::signed_up().await;
    let token = f.request_reset_and_read_token().await;
    f.age_the_tokens().await;
    assert_ok(&f.request_reset(EMAIL).await);
    let latest = f.inbox.token().await;

    assert_bad_link(&f.reset(&token, NEW_PASSWORD).await);
    let live: i64 = f
        .scalar("select count(*) from reset_token where account_id is not null and used_at is null")
        .await;
    assert_eq!(live, 1);
    assert_ok(&f.reset(&latest, NEW_PASSWORD).await);
}

#[tokio::test]
async fn a_reset_sets_the_password_lifts_the_lock_and_ends_every_session() {
    let mut f = Fixture::signed_up().await;
    let first = f.signed_in().await;
    let second = f.signed_in().await;
    for _ in 0..5 {
        f.sign_in(WRONG_PASSWORD).await;
    }
    f.assert_sign_in_refused(PASSWORD).await;

    let token = f.request_reset_and_read_token().await;
    assert_ok(&f.reset(&token, NEW_PASSWORD).await);

    assert_eq!(f.session_status(&first).await, StatusCode::UNAUTHORIZED);
    assert_eq!(f.session_status(&second).await, StatusCode::UNAUTHORIZED);
    let credentials: i64 = f.scalar("select count(*) from credential").await;
    assert_eq!(credentials, 0);
    let (failures, locked): (i32, bool) =
        sqlx::query_as("select failed_sign_ins, locked_until is not null from account")
            .fetch_one(&mut f.superuser)
            .await
            .unwrap();
    assert_eq!((failures, locked), (0, false));
    f.assert_sign_in_refused(PASSWORD).await;
    assert_eq!(f.sign_in(NEW_PASSWORD).await.status, StatusCode::OK);
    assert_eq!(f.audit_count("account.password_reset").await, 1);
}

#[tokio::test]
async fn a_link_works_once() {
    let mut f = Fixture::signed_up().await;
    let token = f.request_reset_and_read_token().await;
    assert_ok(&f.reset(&token, NEW_PASSWORD).await);
    assert_bad_link(&f.reset(&token, "another-password").await);
    assert_eq!(f.sign_in(NEW_PASSWORD).await.status, StatusCode::OK);
}

#[tokio::test]
async fn an_expired_malformed_or_unknown_link_is_refused() {
    let mut f = Fixture::signed_up().await;
    let token = f.request_reset_and_read_token().await;
    f.run("update reset_token set expires_at = now() - interval '1 second'")
        .await;
    assert_bad_link(&f.reset(&token, NEW_PASSWORD).await);

    for token in [token.to_uppercase(), "abc".to_owned(), "f".repeat(64)] {
        assert_bad_link(&f.reset(&token, NEW_PASSWORD).await);
    }
    assert_eq!(f.sign_in(PASSWORD).await.status, StatusCode::OK);
}

#[tokio::test]
async fn a_token_for_an_email_without_an_account_resets_nothing() {
    let mut f = Fixture::signed_up().await;
    assert_ok(&f.request_reset("nobody@example.test").await);
    know_the_token(&mut f.superuser, TOKEN).await;
    assert_bad_link(&f.reset(TOKEN, NEW_PASSWORD).await);
}

#[tokio::test]
async fn a_bad_password_is_refused_and_leaves_the_link_working() {
    let mut f = Fixture::signed_up().await;
    let token = f.request_reset_and_read_token().await;
    for password in ["short", &"x".repeat(129)] {
        assert_error(
            &f.reset(&token, password).await,
            StatusCode::BAD_REQUEST,
            "E-110002",
            "password",
        );
    }
    assert_ok(&f.reset(&token, NEW_PASSWORD).await);
}

#[tokio::test]
async fn two_resets_with_one_link_give_one_success() {
    let mut f = Fixture::signed_up().await;
    let token = f.request_reset_and_read_token().await;
    let tasks: Vec<_> = ["first-new-password", "second-new-password"]
        .into_iter()
        .map(|password| {
            let app = f.app.clone();
            let token = token.clone();
            tokio::spawn(async move {
                post_json(&app, RESET, json!({"token": token, "password": password})).await
            })
        })
        .collect();
    let mut statuses = Vec::new();
    for task in tasks {
        statuses.push(task.await.unwrap().status);
    }
    statuses.sort();
    assert_eq!(statuses, [StatusCode::OK, StatusCode::BAD_REQUEST]);
    assert_eq!(f.audit_count("account.password_reset").await, 1);
}

// The `Host` header is the client's to forge, so a link built from it could send the token to
// another site.
#[tokio::test]
async fn the_link_is_built_from_the_configured_origin_whatever_the_host_header_says() {
    let mut f = Fixture::signed_up().await;
    let request = Request::post(REQUEST_RESET)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::HOST, "evil.example")
        .header("x-forwarded-host", "evil.example")
        .header("forwarded", "host=evil.example")
        .body(Body::from(json!({"email": EMAIL}).to_string()))
        .unwrap();
    assert_ok(&send(&f.app, request).await);

    let (link, token) = f.inbox.reset_link().await;
    assert_eq!(link, format!("{WEB_ORIGIN}/reset-password#token={token}"));
    assert_ok(&f.reset(&token, NEW_PASSWORD).await);
    assert_eq!(f.sign_in(NEW_PASSWORD).await.status, StatusCode::OK);
}

#[tokio::test]
async fn a_reset_request_from_another_site_is_refused() {
    let f = Fixture::signed_up().await;
    let request = Request::post(REQUEST_RESET)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::ORIGIN, "https://evil.example")
        .body(Body::from(json!({"email": EMAIL}).to_string()))
        .unwrap();
    assert_error(
        &send(&f.app, request).await,
        StatusCode::FORBIDDEN,
        "E-110007",
        "_root",
    );
    assert_error(
        &f.request_reset("not-an-email").await,
        StatusCode::BAD_REQUEST,
        "E-110001",
        "email",
    );
}

#[tokio::test]
async fn a_change_sets_the_password_keeps_this_session_and_ends_the_others() {
    let mut f = Fixture::signed_up().await;
    let this = f.signed_in().await;
    let other = f.signed_in().await;

    assert_ok(&f.change(&this, PASSWORD, NEW_PASSWORD).await);

    assert_eq!(f.session_status(&this).await, StatusCode::OK);
    assert_eq!(f.session_status(&other).await, StatusCode::UNAUTHORIZED);
    f.assert_sign_in_refused(PASSWORD).await;
    assert_eq!(f.sign_in(NEW_PASSWORD).await.status, StatusCode::OK);
    assert_eq!(f.audit_count("account.password_change").await, 1);
}

#[tokio::test]
async fn a_wrong_current_password_is_counted_and_five_of_them_lock_sign_in() {
    let mut f = Fixture::signed_up().await;
    let this = f.signed_in().await;

    for count in 1..=5 {
        assert_error(
            &f.change(&this, WRONG_PASSWORD, NEW_PASSWORD).await,
            StatusCode::BAD_REQUEST,
            "E-110010",
            "currentPassword",
        );
        let failures: i32 = f.scalar("select failed_sign_ins from account").await;
        assert_eq!(failures, count);
    }
    f.assert_sign_in_refused(PASSWORD).await;
    // A locked account refuses even the right password, and the session stays live.
    assert_error(
        &f.change(&this, PASSWORD, NEW_PASSWORD).await,
        StatusCode::BAD_REQUEST,
        "E-110010",
        "currentPassword",
    );
    assert_eq!(f.session_status(&this).await, StatusCode::OK);
    f.run("update account set locked_until = null, failed_sign_ins = 0")
        .await;
    assert_eq!(f.sign_in(PASSWORD).await.status, StatusCode::OK);
}

#[tokio::test]
async fn a_change_refuses_a_bad_new_password_without_counting_and_needs_a_session() {
    let mut f = Fixture::signed_up().await;
    let this = f.signed_in().await;

    assert_error(
        &f.change(&this, PASSWORD, "short").await,
        StatusCode::BAD_REQUEST,
        "E-110002",
        "newPassword",
    );
    assert_error(
        &f.change(&this, "short", NEW_PASSWORD).await,
        StatusCode::BAD_REQUEST,
        "E-110010",
        "currentPassword",
    );
    let failures: i32 = f.scalar("select failed_sign_ins from account").await;
    assert_eq!(failures, 0);

    let body = json!({"currentPassword": PASSWORD, "newPassword": NEW_PASSWORD});
    assert_error(
        &send(&f.app, post_json_with(CHANGE, None, None, &body)).await,
        StatusCode::UNAUTHORIZED,
        "E-110006",
        "_root",
    );
    assert_error(
        &send(
            &f.app,
            post_json_with(CHANGE, Some(&this.cookie), None, &body),
        )
        .await,
        StatusCode::FORBIDDEN,
        "E-110007",
        "_root",
    );
    assert_eq!(f.sign_in(PASSWORD).await.status, StatusCode::OK);
}

#[tokio::test]
async fn a_change_drops_the_links_asked_for_before_it() {
    let mut f = Fixture::signed_up().await;
    let this = f.signed_in().await;
    let token = f.request_reset_and_read_token().await;
    assert_ok(&f.change(&this, PASSWORD, NEW_PASSWORD).await);
    assert_bad_link(&f.reset(&token, "reset-after-change").await);
    assert_eq!(f.session_status(&this).await, StatusCode::OK);
}

#[tokio::test]
async fn a_second_request_within_two_minutes_keeps_the_first_link() {
    let mut f = Fixture::signed_up().await;
    let token = f.request_reset_and_read_token().await;

    assert_ok(&f.request_reset(EMAIL).await);
    f.inbox.assert_empty().await;
    let live: i64 = f
        .scalar("select count(*) from reset_token where account_id is not null and used_at is null")
        .await;
    assert_eq!(live, 1, "the first link is the one that stays");
    let tokens: i64 = f.scalar("select count(*) from reset_token").await;
    assert_eq!(
        tokens, 2,
        "the throttled request stores an unusable token like an unknown email"
    );

    assert_ok(&f.reset(&token, NEW_PASSWORD).await);
    assert_eq!(f.sign_in(NEW_PASSWORD).await.status, StatusCode::OK);

    // A used link is no reason to wait: the next request gets a new one.
    assert_ok(&f.request_reset(EMAIL).await);
    f.inbox.token().await;
    let live: i64 = f
        .scalar("select count(*) from reset_token where account_id is not null and used_at is null")
        .await;
    assert_eq!(live, 1);
}

#[tokio::test]
async fn requests_neither_wait_for_each_other_nor_fail() {
    let mut f = Fixture::signed_up().await;
    f.run(
        "insert into reset_token (account_id, token_hash, expires_at)
         select null, sha256(convert_to(n::text, 'UTF8')), now() - interval '1 hour'
         from generate_series(1, 200) as n",
    )
    .await;

    // Another call holds the expired rows, and a request must not wait for it.
    let mut holder = f.db.connect("postgres").await;
    run(&mut holder, "begin").await;
    run(
        &mut holder,
        "delete from reset_token where expires_at <= now()",
    )
    .await;
    let waiting = tokio::time::timeout(Duration::from_secs(10), f.request_reset(EMAIL)).await;
    run(&mut holder, "rollback").await;
    assert_ok(&waiting.expect("the request waited for rows held by another call"));

    let tasks: Vec<_> = (0..12)
        .map(|n| {
            let app = f.app.clone();
            let email = if n % 2 == 0 {
                EMAIL.to_owned()
            } else {
                format!("nobody{n}@example.test")
            };
            tokio::spawn(
                async move { post_json(&app, REQUEST_RESET, json!({"email": email})).await },
            )
        })
        .collect();
    for task in tasks {
        assert_ok(&task.await.unwrap());
    }
    assert_ok(&f.request_reset(EMAIL).await);
    let expired: i64 = f
        .scalar("select count(*) from reset_token where expires_at <= now()")
        .await;
    assert_eq!(expired, 0);
}

#[tokio::test]
async fn a_malformed_token_is_reported_before_the_password_and_the_password_before_the_token() {
    let f = Fixture::signed_up().await;
    let unknown = "f".repeat(64);

    assert_bad_link(&f.reset("abc", "short").await);
    assert_error(
        &f.reset(&unknown, "short").await,
        StatusCode::BAD_REQUEST,
        "E-110002",
        "password",
    );
    assert_bad_link(&f.reset(&unknown, NEW_PASSWORD).await);
}

#[tokio::test]
async fn a_change_with_no_session_to_keep_ends_every_session() {
    let mut f = Fixture::signed_up().await;
    f.signed_in().await;
    f.signed_in().await;
    let account: String = f.scalar("select id::text from account").await;
    let hash: String = f.scalar("select password_hash from account").await;

    let mut app_role = f.db.connect("lumio_app").await;
    let changed: bool = sqlx::query_scalar(
        "select identity_change_password($1::uuid, $2, true, 'another-hash', null)",
    )
    .bind(account)
    .bind(hash)
    .fetch_one(&mut app_role)
    .await
    .unwrap();

    assert!(changed);
    let credentials: i64 = f.scalar("select count(*) from credential").await;
    assert_eq!(credentials, 0);
}
