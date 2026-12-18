use axum::{
    Router,
    body::Body,
    http::{Method, Request, StatusCode, header},
};
use serde_json::json;
use sqlx::PgConnection;

mod common;
use common::{
    EMAIL, PASSWORD, Reply, SignedIn, TestDb, WRONG_PASSWORD, app, assert_error, assert_ok,
    post_json, request, send, sign_up,
};

const SIGN_IN: &str = "/api/auth/sign-in/email";
const GET_SESSION: &str = "/api/auth/get-session";
const REQUEST_RESET: &str = "/api/auth/request-password-reset";
const RESET: &str = "/api/auth/reset-password";
const CHANGE: &str = "/api/auth/change-password";
const NEW_PASSWORD: &str = "teh-manis-sore";
// A token the test knows, put in place of the random one, whose hash is all the database keeps.
const TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

struct Fixture {
    // Held so the container lives as long as the test.
    _db: TestDb,
    app: Router,
    superuser: PgConnection,
}

impl Fixture {
    async fn signed_up() -> Self {
        let db = TestDb::start().await;
        let app = app(db.database());
        let mut superuser = db.connect("postgres").await;
        sign_up(&app, &mut superuser, EMAIL).await;
        Self {
            _db: db,
            app,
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

    async fn request_reset(&self, email: &str) -> Reply {
        post_json(&self.app, REQUEST_RESET, json!({"email": email})).await
    }

    // Asks for a link and swaps the stored token for `TOKEN`.
    async fn request_reset_and_know_the_token(&mut self) {
        assert_ok(&self.request_reset(EMAIL).await);
        let changed = sqlx::query(
            "update reset_token set token_hash = sha256(convert_to($1, 'UTF8'))
             where account_id is not null and used_at is null",
        )
        .bind(TOKEN)
        .execute(&mut self.superuser)
        .await
        .unwrap()
        .rows_affected();
        assert_eq!(changed, 1, "no live token to know");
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
        let request = Request::post(CHANGE)
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::COOKIE, &signed_in.cookie)
            .header("x-csrf-token", &signed_in.csrf)
            .body(Body::from(
                json!({"currentPassword": current, "newPassword": new}).to_string(),
            ))
            .unwrap();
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
        sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_owned()))
            .fetch_one(&mut self.superuser)
            .await
            .unwrap()
    }

    async fn run(&mut self, sql: &str) {
        sqlx::raw_sql(sqlx::AssertSqlSafe(sql.to_owned()))
            .execute(&mut self.superuser)
            .await
            .unwrap();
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
    let tokens: i64 = f.scalar("select count(*) from reset_token").await;
    assert_eq!(tokens, 1);

    let unknown = f.request_reset("nobody@example.test").await;
    assert_ok(&unknown);
    let tokens: i64 = f.scalar("select count(*) from reset_token").await;
    assert_eq!(tokens, 2, "an unknown email stores a token too");

    // An account without a staff profile cannot sign in, and answers like the others.
    f.run("update staff set account_id = null").await;
    let cannot_sign_in = f.request_reset(EMAIL).await;
    assert_ok(&cannot_sign_in);
    let tokens: i64 = f.scalar("select count(*) from reset_token").await;
    assert_eq!(tokens, 2, "one token replaced one, one was added");

    // A locked account is a known one.
    f.run("update account set locked_until = now() + interval '10 minutes'")
        .await;
    let locked = f.request_reset(EMAIL).await;
    assert_ok(&locked);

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
    f.request_reset_and_know_the_token().await;
    assert_ok(&f.request_reset(EMAIL).await);

    assert_bad_link(&f.reset(TOKEN, NEW_PASSWORD).await);
    let live: i64 = f
        .scalar("select count(*) from reset_token where account_id is not null and used_at is null")
        .await;
    assert_eq!(live, 1);
}

#[tokio::test]
async fn a_reset_sets_the_password_lifts_the_lock_and_ends_every_session() {
    let mut f = Fixture::signed_up().await;
    let first = f.signed_in().await;
    let second = f.signed_in().await;
    for _ in 0..5 {
        f.sign_in(WRONG_PASSWORD).await;
    }
    assert_error(
        &f.sign_in(PASSWORD).await,
        StatusCode::UNAUTHORIZED,
        "E-110005",
        "_root",
    );

    f.request_reset_and_know_the_token().await;
    assert_ok(&f.reset(TOKEN, NEW_PASSWORD).await);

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
    assert_error(
        &f.sign_in(PASSWORD).await,
        StatusCode::UNAUTHORIZED,
        "E-110005",
        "_root",
    );
    assert_eq!(f.sign_in(NEW_PASSWORD).await.status, StatusCode::OK);
    assert_eq!(f.audit_count("account.password_reset").await, 1);
}

#[tokio::test]
async fn a_link_works_once() {
    let mut f = Fixture::signed_up().await;
    f.request_reset_and_know_the_token().await;
    assert_ok(&f.reset(TOKEN, NEW_PASSWORD).await);
    assert_bad_link(&f.reset(TOKEN, "another-password").await);
    assert_eq!(f.sign_in(NEW_PASSWORD).await.status, StatusCode::OK);
}

#[tokio::test]
async fn an_expired_malformed_or_unknown_link_is_refused() {
    let mut f = Fixture::signed_up().await;
    f.request_reset_and_know_the_token().await;
    f.run("update reset_token set expires_at = now() - interval '1 second'")
        .await;
    assert_bad_link(&f.reset(TOKEN, NEW_PASSWORD).await);

    assert_bad_link(&f.reset(&TOKEN.to_uppercase(), NEW_PASSWORD).await);
    assert_bad_link(&f.reset("abc", NEW_PASSWORD).await);
    assert_bad_link(&f.reset(&"f".repeat(64), NEW_PASSWORD).await);
    assert_eq!(f.sign_in(PASSWORD).await.status, StatusCode::OK);
}

#[tokio::test]
async fn a_token_for_an_email_without_an_account_resets_nothing() {
    let mut f = Fixture::signed_up().await;
    assert_ok(&f.request_reset("nobody@example.test").await);
    sqlx::query("update reset_token set token_hash = sha256(convert_to($1, 'UTF8'))")
        .bind(TOKEN)
        .execute(&mut f.superuser)
        .await
        .unwrap();
    assert_bad_link(&f.reset(TOKEN, NEW_PASSWORD).await);
}

#[tokio::test]
async fn a_bad_password_is_refused_and_leaves_the_link_working() {
    let mut f = Fixture::signed_up().await;
    f.request_reset_and_know_the_token().await;
    for password in ["short", &"x".repeat(129)] {
        assert_error(
            &f.reset(TOKEN, password).await,
            StatusCode::BAD_REQUEST,
            "E-110002",
            "password",
        );
    }
    assert_ok(&f.reset(TOKEN, NEW_PASSWORD).await);
}

#[tokio::test]
async fn two_resets_with_one_link_give_one_success() {
    let mut f = Fixture::signed_up().await;
    f.request_reset_and_know_the_token().await;
    let tasks: Vec<_> = ["first-new-password", "second-new-password"]
        .into_iter()
        .map(|password| {
            let app = f.app.clone();
            tokio::spawn(async move {
                post_json(&app, RESET, json!({"token": TOKEN, "password": password})).await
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
    assert_error(
        &f.sign_in(PASSWORD).await,
        StatusCode::UNAUTHORIZED,
        "E-110005",
        "_root",
    );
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
    assert_error(
        &f.sign_in(PASSWORD).await,
        StatusCode::UNAUTHORIZED,
        "E-110005",
        "_root",
    );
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
    let post = |cookie: Option<&str>, csrf: Option<&str>| {
        let mut builder = Request::post(CHANGE).header(header::CONTENT_TYPE, "application/json");
        if let Some(cookie) = cookie {
            builder = builder.header(header::COOKIE, cookie);
        }
        if let Some(csrf) = csrf {
            builder = builder.header("x-csrf-token", csrf);
        }
        builder.body(Body::from(body.to_string())).unwrap()
    };
    assert_error(
        &send(&f.app, post(None, None)).await,
        StatusCode::UNAUTHORIZED,
        "E-110006",
        "_root",
    );
    assert_error(
        &send(&f.app, post(Some(&this.cookie), None)).await,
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
    f.request_reset_and_know_the_token().await;
    assert_ok(&f.change(&this, PASSWORD, NEW_PASSWORD).await);
    assert_bad_link(&f.reset(TOKEN, "reset-after-change").await);
    assert_eq!(f.session_status(&this).await, StatusCode::OK);
}
