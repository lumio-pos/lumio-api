use axum::{
    Router,
    http::{Method, StatusCode, header},
};
use serde_json::{Value, json};
use sqlx::PgConnection;

use crate::common::{
    APP_SIGN_IN, CHANGE, COOKIE_NAME, EMAIL, GET_SESSION, Inbox, NEW_PASSWORD, PASSWORD, REFRESH,
    REQUEST_RESET, RESET, Reply, SIGN_IN, SIGN_OUT, SignedIn, TestDb, WEB_ORIGIN, WRONG_PASSWORD,
    app_with_inbox, assert_error, assert_not_signed_in, assert_ok, assert_sign_in_refused,
    authorization, bearer, is_token, post_json, post_json_with, request, run, scalar, send,
    sign_up,
};

const OTHER_EMAIL: &str = "budi@kopibudi.example";
const UNKNOWN_TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

// What the owner app keeps after a sign-in or a refresh.
struct Tokens {
    access: String,
    refresh: String,
    result: Value,
}

impl Tokens {
    fn of(reply: &Reply) -> Self {
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        assert_eq!(reply.body["success"], true);
        let result = &reply.body["result"];
        Self {
            access: result["accessToken"].as_str().unwrap().to_owned(),
            refresh: result["refreshToken"].as_str().unwrap().to_owned(),
            result: result.clone(),
        }
    }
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

    async fn app_sign_in_as(&self, email: &str, password: &str) -> Reply {
        post_json(
            &self.app,
            APP_SIGN_IN,
            json!({"email": email, "password": password}),
        )
        .await
    }

    async fn app_sign_in(&self, password: &str) -> Reply {
        self.app_sign_in_as(EMAIL, password).await
    }

    async fn tokens(&self) -> Tokens {
        Tokens::of(&self.app_sign_in(PASSWORD).await)
    }

    async fn web_sign_in(&self, password: &str) -> Reply {
        post_json(
            &self.app,
            SIGN_IN,
            json!({"email": EMAIL, "password": password}),
        )
        .await
    }

    async fn web_session(&self) -> SignedIn {
        let reply = self.web_sign_in(PASSWORD).await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        SignedIn::of(&reply)
    }

    async fn refresh(&self, refresh_token: &str) -> Reply {
        post_json(&self.app, REFRESH, json!({"refreshToken": refresh_token})).await
    }

    async fn get_session(&self, access: &str) -> Reply {
        send(&self.app, bearer(Method::GET, GET_SESSION, access)).await
    }

    async fn sign_out(&self, access: &str) -> Reply {
        send(&self.app, bearer(Method::POST, SIGN_OUT, access)).await
    }

    async fn assert_access_live(&self, access: &str) {
        let reply = self.get_session(access).await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    }

    async fn assert_web_live(&self, cookie: &str) {
        let reply = send(
            &self.app,
            request(Method::GET, GET_SESSION, Some(cookie), None),
        )
        .await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    }

    async fn assert_access_dead(&self, access: &str) {
        assert_not_signed_in(&self.get_session(access).await);
    }

    async fn rows(&mut self, filter: &str) -> i64 {
        self.scalar(&format!("select count(*) from credential where {filter}"))
            .await
    }

    // Rotated more than the grace ago, as the database owner, because no function takes a time.
    async fn let_the_grace_pass(&mut self) {
        self.run(
            "update credential set rotated_at = now() - interval '61 seconds'
             where rotated_at is not null",
        )
        .await;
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
}

fn assert_refresh_refused(reply: &Reply) {
    assert_error(reply, StatusCode::UNAUTHORIZED, "E-110012", "_root");
}

#[tokio::test]
async fn signing_in_returns_a_pair_and_stores_only_hashes_in_one_family() {
    let mut f = Fixture::signed_up().await;
    let reply = f.app_sign_in(PASSWORD).await;
    assert_eq!(reply.headers[header::CACHE_CONTROL], "no-store");
    assert!(!reply.headers.contains_key(header::SET_COOKIE));
    let tokens = Tokens::of(&reply);
    assert!(is_token(&tokens.access));
    assert!(is_token(&tokens.refresh));
    assert_ne!(tokens.access, tokens.refresh);

    let by_hash: i64 = f
        .scalar(&format!(
            "select count(*) from credential
             where (kind = 'app_access' and token_hash = sha256(convert_to('{}', 'UTF8')))
                or (kind = 'app_refresh' and token_hash = sha256(convert_to('{}', 'UTF8')))",
            tokens.access, tokens.refresh
        ))
        .await;
    assert_eq!(by_hash, 2);
    let stored: i64 = f
        .scalar(&format!(
            "select count(*) from credential
             where encode(token_hash, 'escape') like '%{}%' or encode(token_hash, 'escape') like '%{}%'",
            tokens.access, tokens.refresh
        ))
        .await;
    assert_eq!(stored, 0);
    let shape: bool = f
        .scalar(
            "select count(distinct family_id) = 1 and count(*) = 2
                    and bool_and(csrf_token is null and rotated_at is null)
                    and bool_and(idle_expires_at = expires_at)
                    and bool_and(expires_at - created_at between
                        case kind when 'app_access' then interval '14 minutes 59 seconds'
                                  else interval '29 days 23 hours' end
                        and case kind when 'app_access' then interval '15 minutes'
                                      else interval '30 days' end)
             from credential",
        )
        .await;
    assert!(shape);

    // The times of the answer are the stored ones.
    let expiries: Vec<String> = sqlx::query_scalar(
        "select to_char(expires_at at time zone 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"')
         from credential order by kind",
    )
    .fetch_all(&mut f.superuser)
    .await
    .unwrap();
    assert_eq!(tokens.result["accessExpiresAt"], expiries[0]);
    assert_eq!(tokens.result["refreshExpiresAt"], expiries[1]);

    // Every sign-in starts a family of its own.
    f.tokens().await;
    assert_eq!(
        f.scalar::<i64>("select count(distinct family_id) from credential")
            .await,
        2
    );
}

#[tokio::test]
async fn the_bearer_session_is_the_cookie_session_without_a_csrf_token() {
    let f = Fixture::signed_up().await;
    let web = f.web_session().await;
    let tokens = f.tokens().await;

    let reply = f.get_session(&tokens.access).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    let app = &reply.body["result"];
    let cookie = &web.result;
    for field in [
        "accountId",
        "tenantId",
        "staffId",
        "email",
        "role",
        "permissions",
        "outletIds",
        "subscriptionStatus",
    ] {
        assert_eq!(app[field], cookie[field], "{field}");
    }
    assert_eq!(app["csrfToken"], Value::Null);
    assert!(app.as_object().unwrap().contains_key("csrfToken"));
    assert_eq!(app["idleExpiresAt"], app["expiresAt"]);
    assert_eq!(app["expiresAt"], tokens.result["accessExpiresAt"]);
}

#[tokio::test]
async fn every_refusal_of_the_app_sign_in_is_the_refusal_of_the_web_sign_in() {
    let mut f = Fixture::signed_up().await;
    let web = f.web_sign_in(WRONG_PASSWORD).await;
    assert_sign_in_refused(&web);

    let mut refusals = vec![
        f.app_sign_in(WRONG_PASSWORD).await,
        f.app_sign_in_as("nobody@warungsiti.example", PASSWORD)
            .await,
        // Cannot be an address or a password, so they cost no check.
        f.app_sign_in_as("not an email", PASSWORD).await,
        f.app_sign_in("short").await,
    ];
    f.run("update staff set account_id = null").await;
    refusals.push(f.app_sign_in(PASSWORD).await);
    f.run("update account set locked_until = now() + interval '1 minute'")
        .await;
    refusals.push(f.app_sign_in(PASSWORD).await);

    for refusal in &refusals {
        assert_eq!(refusal.status, web.status);
        assert_eq!(refusal.body, web.body);
        assert!(!refusal.headers.contains_key(header::SET_COOKIE));
    }
    assert_eq!(f.rows("true").await, 0);
}

#[tokio::test]
async fn a_body_that_is_not_json_is_e_100005_on_both_routes() {
    let f = Fixture::signed_up().await;
    for (path, body) in [(APP_SIGN_IN, json!({"email": EMAIL})), (REFRESH, json!({}))] {
        let reply = post_json(&f.app, path, body).await;
        assert_error(&reply, StatusCode::BAD_REQUEST, "E-100005", "_root");
    }
}

#[tokio::test]
async fn wrong_passwords_of_the_app_and_the_web_count_toward_one_lock() {
    let mut f = Fixture::signed_up().await;
    for _ in 0..3 {
        assert_sign_in_refused(&f.app_sign_in(WRONG_PASSWORD).await);
    }
    for _ in 0..2 {
        assert_sign_in_refused(&f.web_sign_in(WRONG_PASSWORD).await);
    }
    let locked: bool = f
        .scalar("select locked_until between now() + interval '14 minutes' and now() + interval '15 minutes' from account")
        .await;
    assert!(locked);
    // Even the right password fails on both, and nothing is stored.
    assert_sign_in_refused(&f.app_sign_in(PASSWORD).await);
    assert_sign_in_refused(&f.web_sign_in(PASSWORD).await);
    assert_eq!(f.rows("true").await, 0);

    // A right password of either clears the count of the other.
    f.run("update account set locked_until = null, failed_sign_ins = 0")
        .await;
    for _ in 0..4 {
        assert_sign_in_refused(&f.web_sign_in(WRONG_PASSWORD).await);
    }
    f.tokens().await;
    for _ in 0..4 {
        assert_sign_in_refused(&f.app_sign_in(WRONG_PASSWORD).await);
    }
    assert_eq!(f.web_sign_in(PASSWORD).await.status, StatusCode::OK);
}

#[tokio::test]
async fn a_credential_is_never_accepted_as_another_kind() {
    let f = Fixture::signed_up().await;
    let web = f.web_session().await;
    let tokens = f.tokens().await;
    let cookie_of = |token: &str| format!("{COOKIE_NAME}={token}");

    // A web session token as a bearer token, an app token as a cookie, and the refresh token as
    // either.
    assert_not_signed_in(&f.get_session(&web.token).await);
    assert_not_signed_in(&f.get_session(&tokens.refresh).await);
    for token in [&tokens.access, &tokens.refresh] {
        let reply = send(
            &f.app,
            request(Method::GET, GET_SESSION, Some(&cookie_of(token)), None),
        )
        .await;
        assert_not_signed_in(&reply);
    }
    // An access token or a web session token as a refresh token.
    assert_refresh_refused(&f.refresh(&tokens.access).await);
    assert_refresh_refused(&f.refresh(&web.token).await);
    // Neither bad try revoked anything, and a refresh token as a sign-out credential ends nothing.
    assert_not_signed_in(&f.sign_out(&tokens.refresh).await);
    assert_not_signed_in(&f.sign_out(&web.token).await);

    f.assert_access_live(&tokens.access).await;
    f.assert_web_live(&web.cookie).await;
    assert_eq!(f.refresh(&tokens.refresh).await.status, StatusCode::OK);
}

#[tokio::test]
async fn a_bearer_token_is_not_found_by_a_malformed_header() {
    let f = Fixture::signed_up().await;
    let tokens = f.tokens().await;
    for (value, signed_in) in [
        ("Bearer".to_owned(), false),
        ("Bearer ".to_owned(), false),
        ("Bearer short".to_owned(), false),
        (format!("Bearer {}", tokens.access.to_uppercase()), false),
        (format!("Basic {}", tokens.access), false),
        (tokens.access.clone(), false),
        // The scheme is case-insensitive.
        (format!("bearer {}", tokens.access), true),
    ] {
        let reply = send(&f.app, authorization(Method::GET, GET_SESSION, &value)).await;
        if signed_in {
            assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        } else {
            assert_not_signed_in(&reply);
        }
    }
}

#[tokio::test]
async fn a_request_with_a_cookie_and_a_bearer_token_is_refused() {
    let mut f = Fixture::signed_up().await;
    let web = f.web_session().await;
    let tokens = f.tokens().await;
    for (method, path) in [(Method::GET, GET_SESSION), (Method::POST, SIGN_OUT)] {
        let request = axum::http::Request::builder()
            .method(method)
            .uri(path)
            .header(header::COOKIE, &web.cookie)
            .header("x-csrf-token", &web.csrf)
            .header(header::AUTHORIZATION, format!("Bearer {}", tokens.access))
            .body(axum::body::Body::empty())
            .unwrap();
        assert_not_signed_in(&send(&f.app, request).await);
    }
    // Nothing was ended.
    assert_eq!(f.rows("true").await, 3);
    f.assert_access_live(&tokens.access).await;
}

#[tokio::test]
async fn a_refresh_returns_a_new_pair_and_ends_the_old_access_token() {
    let mut f = Fixture::signed_up().await;
    let first = f.tokens().await;

    let reply = f.refresh(&first.refresh).await;
    let second = Tokens::of(&reply);
    assert_eq!(reply.headers[header::CACHE_CONTROL], "no-store");
    assert!(is_token(&second.access) && is_token(&second.refresh));
    assert_ne!(second.access, first.access);
    assert_ne!(second.refresh, first.refresh);

    f.assert_access_dead(&first.access).await;
    f.assert_access_live(&second.access).await;
    // One family, one live access token, the old refresh token rotated and the new one fresh.
    assert_eq!(
        f.scalar::<i64>("select count(distinct family_id) from credential")
            .await,
        1
    );
    assert_eq!(
        f.rows("kind = 'app_access' and expires_at > now()").await,
        1
    );
    assert_eq!(
        f.rows("kind = 'app_refresh' and rotated_at is not null and not grace_used")
            .await,
        1
    );
    assert_eq!(
        f.rows("kind = 'app_refresh' and rotated_at is null").await,
        1
    );

    // The new pair rotates in turn.
    let third = Tokens::of(&f.refresh(&second.refresh).await);
    f.assert_access_dead(&second.access).await;
    f.assert_access_live(&third.access).await;
}

#[tokio::test]
async fn the_rotated_token_works_once_more_inside_the_grace_and_a_third_time_never() {
    let mut f = Fixture::signed_up().await;
    let first = f.tokens().await;
    let second = Tokens::of(&f.refresh(&first.refresh).await);

    // The response of the first refresh was lost, so the app tries the same token again.
    let graced = Tokens::of(&f.refresh(&first.refresh).await);
    assert_ne!(graced.refresh, second.refresh);
    assert_ne!(graced.access, second.access);
    // One live access token and one live refresh token: the newest pair.
    f.assert_access_dead(&second.access).await;
    f.assert_access_live(&graced.access).await;
    assert_eq!(
        f.rows("kind = 'app_refresh' and rotated_at is null").await,
        1
    );

    // The pair made in the grace starts no grace of its own on the old token: a third use is a
    // reuse, though the 60 seconds have not passed. It ends the family.
    assert_refresh_refused(&f.refresh(&first.refresh).await);
    assert_eq!(f.rows("true").await, 0);
    f.assert_access_dead(&graced.access).await;
    assert_refresh_refused(&f.refresh(&second.refresh).await);
    assert_refresh_refused(&f.refresh(&graced.refresh).await);
}

#[tokio::test]
async fn a_reuse_after_the_grace_revokes_the_whole_family_and_keeps_it_revoked() {
    let mut f = Fixture::signed_up().await;
    let other_family = f.tokens().await;
    let first = f.tokens().await;
    let second = Tokens::of(&f.refresh(&first.refresh).await);
    let third = Tokens::of(&f.refresh(&second.refresh).await);
    f.let_the_grace_pass().await;
    f.assert_access_live(&third.access).await;

    // The error is the answer, and the revocation is committed with it.
    assert_refresh_refused(&f.refresh(&first.refresh).await);
    assert_eq!(
        f.scalar::<i64>("select count(distinct family_id) from credential")
            .await,
        1
    );
    f.assert_access_dead(&third.access).await;
    f.assert_access_dead(&second.access).await;
    assert_refresh_refused(&f.refresh(&third.refresh).await);
    assert_refresh_refused(&f.refresh(&second.refresh).await);
    // A reuse in one family changes no other family of the account.
    f.assert_access_live(&other_family.access).await;
    assert_eq!(
        f.refresh(&other_family.refresh).await.status,
        StatusCode::OK
    );
}

#[tokio::test]
async fn the_grace_is_sixty_seconds_after_the_rotation() {
    let mut f = Fixture::signed_up().await;
    let first = f.tokens().await;
    Tokens::of(&f.refresh(&first.refresh).await);

    f.run("update credential set rotated_at = now() - interval '55 seconds' where rotated_at is not null")
        .await;
    assert_eq!(f.refresh(&first.refresh).await.status, StatusCode::OK);

    let mut g = Fixture::signed_up().await;
    let first = g.tokens().await;
    Tokens::of(&g.refresh(&first.refresh).await);
    g.let_the_grace_pass().await;
    assert_refresh_refused(&g.refresh(&first.refresh).await);
}

#[tokio::test]
async fn two_refreshes_with_one_token_at_once_make_one_new_pair_and_at_most_one_more() {
    let mut f = Fixture::signed_up().await;
    let first = f.tokens().await;
    let attempt = |app: Router, token: String| {
        tokio::spawn(async move { post_json(&app, REFRESH, json!({"refreshToken": token})).await })
    };

    let tasks: Vec<_> = (0..2)
        .map(|_| attempt(f.app.clone(), first.refresh.clone()))
        .collect();
    let mut pairs = Vec::new();
    for task in tasks {
        pairs.push(Tokens::of(&task.await.unwrap()));
    }
    assert_ne!(pairs[0].refresh, pairs[1].refresh);
    assert_eq!(
        f.scalar::<i64>("select count(distinct family_id) from credential")
            .await,
        1
    );
    assert_eq!(
        f.rows("kind = 'app_access' and expires_at > now()").await,
        1
    );
    assert_eq!(
        f.rows("kind = 'app_refresh' and rotated_at is null").await,
        1
    );

    // With more at once the extra ones are reuses: two get a pair, and the third ends the family.
    let mut g = Fixture::signed_up().await;
    let first = g.tokens().await;
    let tasks: Vec<_> = (0..5)
        .map(|_| attempt(g.app.clone(), first.refresh.clone()))
        .collect();
    let mut granted = 0;
    for task in tasks {
        let reply = task.await.unwrap();
        if reply.status == StatusCode::OK {
            granted += 1;
        } else {
            assert_refresh_refused(&reply);
        }
    }
    assert_eq!(granted, 2);
    assert_eq!(g.rows("true").await, 0);
}

#[tokio::test]
async fn an_expired_token_is_refused_and_a_revoked_one_is_gone() {
    let mut f = Fixture::signed_up().await;
    let tokens = f.tokens().await;
    f.run("update credential set expires_at = now() - interval '1 second', idle_expires_at = now() - interval '1 second' where kind = 'app_access'")
        .await;
    f.assert_access_dead(&tokens.access).await;
    // The refresh token still lives, and a refresh gives a working pair.
    let next = Tokens::of(&f.refresh(&tokens.refresh).await);
    f.assert_access_live(&next.access).await;

    f.run("update credential set expires_at = now() - interval '1 second', idle_expires_at = now() - interval '1 second' where kind = 'app_refresh'")
        .await;
    assert_refresh_refused(&f.refresh(&next.refresh).await);
    // An expired refresh token is only refused: the family and its live access token stay.
    f.assert_access_live(&next.access).await;
    assert_refresh_refused(&f.refresh(UNKNOWN_TOKEN).await);
    assert_refresh_refused(&f.refresh("short").await);
}

#[tokio::test]
async fn signing_out_with_a_bearer_token_revokes_the_whole_family_only() {
    let mut f = Fixture::signed_up().await;
    let web = f.web_session().await;
    let other = f.tokens().await;
    let first = f.tokens().await;
    let second = Tokens::of(&f.refresh(&first.refresh).await);

    // Without a CSRF token, and with no cookie set or cleared.
    let reply = f.sign_out(&second.access).await;
    assert_ok(&reply);
    assert!(!reply.headers.contains_key(header::SET_COOKIE));
    f.assert_access_dead(&second.access).await;
    assert_refresh_refused(&f.refresh(&second.refresh).await);
    assert_refresh_refused(&f.refresh(&first.refresh).await);
    assert_not_signed_in(&f.sign_out(&second.access).await);

    // The other family and the web session of the account stay.
    f.assert_access_live(&other.access).await;
    assert_eq!(f.rows("kind = 'web_session'").await, 1);
    assert_eq!(f.rows("true").await, 3);
    f.assert_web_live(&web.cookie).await;
}

#[tokio::test]
async fn signing_out_of_the_web_leaves_the_app_tokens() {
    let f = Fixture::signed_up().await;
    let web = f.web_session().await;
    let tokens = f.tokens().await;
    let reply = send(
        &f.app,
        request(Method::POST, SIGN_OUT, Some(&web.cookie), Some(&web.csrf)),
    )
    .await;
    assert_ok(&reply);
    assert!(reply.headers.contains_key(header::SET_COOKIE));
    f.assert_access_live(&tokens.access).await;
    assert_eq!(f.refresh(&tokens.refresh).await.status, StatusCode::OK);
}

#[tokio::test]
async fn only_a_cookie_needs_the_csrf_token_and_the_origin_check_holds_for_both() {
    let f = Fixture::signed_up().await;
    let web = f.web_session().await;
    let tokens = f.tokens().await;

    let with_origin = |origin: &str| {
        axum::http::Request::post(SIGN_OUT)
            .header(header::AUTHORIZATION, format!("Bearer {}", tokens.access))
            .header(header::ORIGIN, origin)
            .body(axum::body::Body::empty())
            .unwrap()
    };
    // A foreign origin is refused before the token is read, so nothing is ended.
    let cross_site = send(&f.app, with_origin("https://evil.example")).await;
    assert_error(&cross_site, StatusCode::FORBIDDEN, "E-110007", "_root");
    f.assert_access_live(&tokens.access).await;

    // A cookie POST without the CSRF token is refused, a bearer POST without one passes.
    let no_csrf = send(
        &f.app,
        request(Method::POST, SIGN_OUT, Some(&web.cookie), None),
    )
    .await;
    assert_error(&no_csrf, StatusCode::FORBIDDEN, "E-110007", "_root");
    // The web origin passes, as does no origin at all.
    assert_ok(&send(&f.app, with_origin(WEB_ORIGIN)).await);
    let again = f.app_sign_in(PASSWORD).await;
    let again = Tokens::of(&again);
    assert_ok(&f.sign_out(&again.access).await);

    // The two public routes are checked the same.
    for (path, body) in [
        (APP_SIGN_IN, json!({"email": EMAIL, "password": PASSWORD})),
        (REFRESH, json!({"refreshToken": tokens.refresh})),
    ] {
        let request = axum::http::Request::post(path)
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::ORIGIN, "https://evil.example")
            .body(axum::body::Body::from(body.to_string()))
            .unwrap();
        assert_error(
            &send(&f.app, request).await,
            StatusCode::FORBIDDEN,
            "E-110007",
            "_root",
        );
    }
}

#[tokio::test]
async fn a_password_reset_ends_every_app_token_of_the_account() {
    let mut f = Fixture::signed_up().await;
    let tokens = f.tokens().await;
    let rotated = f.tokens().await;
    let rotated_next = Tokens::of(&f.refresh(&rotated.refresh).await);

    assert_ok(&post_json(&f.app, REQUEST_RESET, json!({"email": EMAIL})).await);
    let reset_token = f.inbox.token().await;
    let reset = post_json(
        &f.app,
        RESET,
        json!({"token": reset_token, "password": NEW_PASSWORD}),
    )
    .await;
    assert_ok(&reset);

    for access in [&tokens.access, &rotated_next.access] {
        f.assert_access_dead(access).await;
    }
    for refresh in [&tokens.refresh, &rotated.refresh, &rotated_next.refresh] {
        assert_refresh_refused(&f.refresh(refresh).await);
    }
    assert_eq!(f.rows("true").await, 0);
}

#[tokio::test]
async fn a_password_change_ends_every_app_token_but_keeps_the_calling_session() {
    let mut f = Fixture::signed_up().await;
    let web = f.web_session().await;
    let tokens = f.tokens().await;
    let rotated = f.tokens().await;
    let rotated_next = Tokens::of(&f.refresh(&rotated.refresh).await);

    // A bearer token cannot change the password, and the failed try changes nothing.
    let change = |access: &str| {
        axum::http::Request::post(CHANGE)
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::AUTHORIZATION, format!("Bearer {access}"))
            .body(axum::body::Body::from(
                json!({"currentPassword": PASSWORD, "newPassword": NEW_PASSWORD}).to_string(),
            ))
            .unwrap()
    };
    assert_not_signed_in(&send(&f.app, change(&tokens.access)).await);
    assert_eq!(f.web_sign_in(PASSWORD).await.status, StatusCode::OK);
    assert_eq!(
        f.scalar::<i64>("select failed_sign_ins::bigint from account")
            .await,
        0
    );

    let changed = send(
        &f.app,
        post_json_with(
            CHANGE,
            Some(&web.cookie),
            Some(&web.csrf),
            &json!({"currentPassword": PASSWORD, "newPassword": NEW_PASSWORD}),
        ),
    )
    .await;
    assert_ok(&changed);

    for access in [&tokens.access, &rotated_next.access] {
        f.assert_access_dead(access).await;
    }
    for refresh in [&tokens.refresh, &rotated.refresh, &rotated_next.refresh] {
        assert_refresh_refused(&f.refresh(refresh).await);
    }
    assert_eq!(f.rows("kind <> 'web_session'").await, 0);
    f.assert_web_live(&web.cookie).await;
}

#[tokio::test]
async fn a_profile_that_is_gone_ends_the_app_session_and_cannot_refresh() {
    let mut f = Fixture::signed_up().await;
    let tokens = f.tokens().await;
    f.run("update staff set account_id = null").await;
    f.assert_access_dead(&tokens.access).await;
    assert_refresh_refused(&f.refresh(&tokens.refresh).await);
    assert_sign_in_refused(&f.app_sign_in(PASSWORD).await);
}

#[tokio::test]
async fn a_token_reads_only_its_own_tenant() {
    let mut f = Fixture::signed_up().await;
    sign_up(&f.app, &mut f.inbox, OTHER_EMAIL).await;
    let siti = f.tokens().await;
    let budi = Tokens::of(&f.app_sign_in_as(OTHER_EMAIL, PASSWORD).await);

    let siti_now = f.get_session(&siti.access).await.body["result"].clone();
    let budi_now = f.get_session(&budi.access).await.body["result"].clone();
    assert_eq!(siti_now["email"], EMAIL);
    assert_eq!(budi_now["email"], OTHER_EMAIL);
    assert_ne!(siti_now["tenantId"], budi_now["tenantId"]);
    assert_ne!(siti_now["role"]["id"], budi_now["role"]["id"]);

    // A refresh keeps the tenant of the family, and one tenant's sign-out leaves the other's.
    let siti_next = Tokens::of(&f.refresh(&siti.refresh).await);
    assert_eq!(
        f.get_session(&siti_next.access).await.body["result"]["tenantId"],
        siti_now["tenantId"]
    );
    assert_ok(&f.sign_out(&siti_next.access).await);
    f.assert_access_live(&budi.access).await;
    assert_eq!(f.refresh(&budi.refresh).await.status, StatusCode::OK);
}

#[tokio::test]
async fn a_pair_made_in_the_grace_spends_the_pair_made_before_it() {
    let mut f = Fixture::signed_up().await;
    let first = f.tokens().await;
    let stolen = Tokens::of(&f.refresh(&first.refresh).await);
    let owner = Tokens::of(&f.refresh(&first.refresh).await);

    // The pair of the first use is spent, so using it is a reuse that ends the whole family.
    assert_refresh_refused(&f.refresh(&stolen.refresh).await);
    assert_eq!(f.rows("true").await, 0);
    f.assert_access_dead(&owner.access).await;

    // An older ancestor cannot be graced after a later rotation.
    let mut g = Fixture::signed_up().await;
    let first = g.tokens().await;
    let second = Tokens::of(&g.refresh(&first.refresh).await);
    Tokens::of(&g.refresh(&second.refresh).await);
    assert_refresh_refused(&g.refresh(&first.refresh).await);
    assert_eq!(g.rows("true").await, 0);
}

#[tokio::test]
async fn a_refresh_leaves_the_spent_tokens_of_the_family_as_they_are() {
    let mut f = Fixture::signed_up().await;
    let first = f.tokens().await;
    let second = Tokens::of(&f.refresh(&first.refresh).await);
    let third = Tokens::of(&f.refresh(&second.refresh).await);
    // The refresh that gave `third` spent `first`, so only `second` and `third` are not spent.
    let version = format!(
        "select xmin::text from credential
         where token_hash = sha256(convert_to('{}', 'UTF8'))",
        first.refresh
    );
    let before: String = f.scalar(&version).await;

    Tokens::of(&f.refresh(&third.refresh).await);
    assert_eq!(f.scalar::<String>(&version).await, before);

    // A spent token that is used again is still a reuse.
    f.let_the_grace_pass().await;
    assert_refresh_refused(&f.refresh(&first.refresh).await);
    assert_eq!(f.rows("true").await, 0);
}

#[tokio::test]
async fn a_refresh_waits_for_a_password_change_and_then_finds_nothing() {
    let mut f = Fixture::signed_up().await;
    let tokens = f.tokens().await;

    // Holds the account row as a password change does, and deletes the credentials after the
    // refresh has started.
    let mut change = f.db.connect("postgres").await;
    run(&mut change, "begin").await;
    run(&mut change, "select from account for update").await;
    let app = f.app.clone();
    let refresh = tokio::spawn(async move {
        post_json(&app, REFRESH, json!({"refreshToken": tokens.refresh})).await
    });
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert!(!refresh.is_finished());
    run(&mut change, "delete from credential").await;
    run(&mut change, "commit").await;

    assert_refresh_refused(&refresh.await.unwrap());
    assert_eq!(f.rows("true").await, 0);
}

#[tokio::test]
async fn a_family_ends_ninety_days_after_its_sign_in() {
    let mut f = Fixture::signed_up().await;
    let first = f.tokens().await;
    f.run("update credential set family_id = (select uuidv7(interval '-89 days -23 hours'))")
        .await;

    let second = Tokens::of(&f.refresh(&first.refresh).await);
    for field in ["accessExpiresAt", "refreshExpiresAt"] {
        let within_the_hour: bool = f
            .scalar(&format!(
                "select '{}'::timestamptz <= now() + interval '1 hour'",
                second.result[field].as_str().unwrap()
            ))
            .await;
        assert!(within_the_hour, "{field}");
    }
}

#[tokio::test]
async fn a_rotated_token_used_after_its_expiry_revokes_the_family() {
    let mut f = Fixture::signed_up().await;
    let first = f.tokens().await;
    let second = Tokens::of(&f.refresh(&first.refresh).await);
    f.run(
        "update credential set rotated_at = now() - interval '2 minutes',
             expires_at = now() - interval '1 second', idle_expires_at = now() - interval '1 second'
         where rotated_at is not null",
    )
    .await;

    assert_refresh_refused(&f.refresh(&first.refresh).await);
    assert_eq!(f.rows("true").await, 0);
    f.assert_access_dead(&second.access).await;
}

#[tokio::test]
async fn a_sign_out_that_runs_with_a_refresh_leaves_no_token_of_the_family() {
    let mut f = Fixture::signed_up().await;
    let first = f.tokens().await;
    let second = Tokens::of(&f.refresh(&first.refresh).await);
    assert_ok(&f.sign_out(&second.access).await);
    assert_eq!(f.rows("true").await, 0);

    // The access token a refresh ended is still found by the family, so a sign-out that read it
    // before the refresh committed ends the new pair too.
    let first = f.tokens().await;
    Tokens::of(&f.refresh(&first.refresh).await);
    let revoked: bool = f
        .scalar(&format!(
            "select identity_revoke_family(sha256(convert_to('{}', 'UTF8')))",
            first.access
        ))
        .await;
    assert!(revoked);
    assert_eq!(f.rows("true").await, 0);
}

#[tokio::test]
async fn the_web_sign_out_cannot_delete_a_credential_of_another_kind() {
    let mut f = Fixture::signed_up().await;
    let tokens = f.tokens().await;
    let deleted: bool = f
        .scalar(&format!(
            "select identity_delete_session(sha256(convert_to('{}', 'UTF8')))",
            tokens.refresh
        ))
        .await;
    assert!(!deleted);
    assert_eq!(f.refresh(&tokens.refresh).await.status, StatusCode::OK);
}
