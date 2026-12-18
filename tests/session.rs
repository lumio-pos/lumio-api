use axum::{
    Router,
    body::Body,
    http::{Method, Request, StatusCode, header},
};
use serde_json::{Value, json};
use sqlx::{PgConnection, Row};

mod common;
use common::{
    EMAIL, PASSWORD, Reply, TestDb, app, assert_error, assert_ok, post_json, send, sign_up,
};

const SIGN_IN: &str = "/api/auth/sign-in/email";
const GET_SESSION: &str = "/api/auth/get-session";
const SIGN_OUT: &str = "/api/auth/sign-out";
const COOKIE_NAME: &str = "__Host-lumio_session";
const OTHER_EMAIL: &str = "budi@kopibudi.example";

struct Fixture {
    // Held so the container lives as long as the test.
    _db: TestDb,
    app: Router,
    superuser: PgConnection,
}

impl Fixture {
    async fn new() -> Self {
        let db = TestDb::start().await;
        let app = app(db.database());
        let superuser = db.connect("postgres").await;
        Self {
            _db: db,
            app,
            superuser,
        }
    }

    async fn signed_up() -> Self {
        let mut f = Self::new().await;
        sign_up(&f.app, &mut f.superuser, EMAIL).await;
        f
    }

    async fn sign_in(&self, email: &str, password: &str) -> Reply {
        post_json(
            &self.app,
            SIGN_IN,
            json!({"email": email, "password": password}),
        )
        .await
    }

    async fn signed_in(&self) -> SignedIn {
        let reply = self.sign_in(EMAIL, PASSWORD).await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        SignedIn::of(&reply)
    }

    async fn get_session(&self, cookie: Option<&str>) -> Reply {
        send(&self.app, request(Method::GET, GET_SESSION, cookie, None)).await
    }

    async fn sign_out(&self, cookie: &str, csrf: Option<&str>) -> Reply {
        send(
            &self.app,
            request(Method::POST, SIGN_OUT, Some(cookie), csrf),
        )
        .await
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
}

struct SignedIn {
    token: String,
    cookie: String,
    csrf: String,
    result: Value,
}

impl SignedIn {
    fn of(reply: &Reply) -> Self {
        let set_cookie = reply.headers[header::SET_COOKIE].to_str().unwrap();
        let (pair, _) = set_cookie.split_once(';').unwrap();
        Self {
            token: pair
                .strip_prefix("__Host-lumio_session=")
                .unwrap()
                .to_owned(),
            cookie: pair.to_owned(),
            csrf: reply.body["result"]["csrfToken"]
                .as_str()
                .unwrap()
                .to_owned(),
            result: reply.body["result"].clone(),
        }
    }
}

fn request(method: Method, path: &str, cookie: Option<&str>, csrf: Option<&str>) -> Request<Body> {
    let mut builder = Request::builder().method(method).uri(path);
    if let Some(cookie) = cookie {
        builder = builder.header(header::COOKIE, cookie);
    }
    if let Some(csrf) = csrf {
        builder = builder.header("x-csrf-token", csrf);
    }
    builder.body(Body::empty()).unwrap()
}

fn is_token(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn assert_not_signed_in(reply: &Reply) {
    assert_error(reply, StatusCode::UNAUTHORIZED, "E-110006", "_root");
}

fn assert_refused(reply: &Reply) {
    assert_error(reply, StatusCode::UNAUTHORIZED, "E-110005", "_root");
}

#[tokio::test]
async fn signing_in_sets_the_cookie_and_returns_the_session() {
    let mut f = Fixture::signed_up().await;
    f.run("insert into outlet (tenant_id, name) select id, 'Main' from tenant")
        .await;

    let reply = f.sign_in(EMAIL, PASSWORD).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert_eq!(reply.headers[header::CACHE_CONTROL], "no-store");

    let set_cookie = reply.headers[header::SET_COOKIE].to_str().unwrap();
    let attributes: Vec<&str> = set_cookie.split("; ").collect();
    let signed_in = SignedIn::of(&reply);
    assert!(is_token(&signed_in.token), "{set_cookie}");
    assert_eq!(
        attributes[1..],
        [
            "Path=/",
            "Max-Age=43200",
            "Secure",
            "HttpOnly",
            "SameSite=Strict"
        ]
    );
    assert_eq!(attributes[0], format!("{COOKIE_NAME}={}", signed_in.token));

    let session = &signed_in.result;
    assert!(is_token(&signed_in.csrf));
    assert_eq!(session["email"], EMAIL);
    assert_eq!(session["role"]["name"], "Owner");
    assert_eq!(session["permissions"].as_array().unwrap().len(), 35);
    let ids: Vec<String> = sqlx::query(
        "select a.id::text as account, a.tenant_id::text as tenant, s.id::text as staff,
                r.id::text as role, (select id::text from outlet) as outlet
         from account a
         join staff s on s.account_id = a.id
         join role r on r.tenant_id = s.tenant_id and r.id = s.role_id",
    )
    .fetch_one(&mut f.superuser)
    .await
    .map(|row| {
        ["account", "tenant", "staff", "role", "outlet"]
            .map(|column| row.get::<String, _>(column))
            .to_vec()
    })
    .unwrap();
    assert_eq!(session["accountId"], ids[0]);
    assert_eq!(session["tenantId"], ids[1]);
    assert_eq!(session["staffId"], ids[2]);
    assert_eq!(session["role"]["id"], ids[3]);
    assert_eq!(session["outletIds"], json!([ids[4]]));
    assert!(session["idleExpiresAt"].as_str().unwrap() < session["expiresAt"].as_str().unwrap());

    // The database holds the hash of the token and the limits of `auth.md`.
    let by_hash: i64 = f
        .scalar(&format!(
            "select count(*) from credential
             where token_hash = sha256(convert_to('{}', 'UTF8'))",
            signed_in.token
        ))
        .await;
    assert_eq!(by_hash, 1);
    let token_stored: i64 = f
        .scalar(&format!(
            "select count(*) from credential
             where encode(token_hash, 'escape') like '%{}%'",
            signed_in.token
        ))
        .await;
    assert_eq!(token_stored, 0);
    let limits: bool = f
        .scalar(
            "select idle_expires_at - last_used_at = interval '30 minutes'
                    and expires_at - last_used_at = interval '12 hours'
                    and kind = 'web_session'
             from credential",
        )
        .await;
    assert!(limits);
}

#[tokio::test]
async fn every_sign_in_makes_a_new_token_and_each_one_works() {
    let mut f = Fixture::signed_up().await;
    let first = f.signed_in().await;
    let second = f.signed_in().await;
    assert_ne!(first.token, second.token);
    assert_ne!(first.csrf, second.csrf);
    assert_eq!(f.scalar::<i64>("select count(*) from credential").await, 2);
    for signed_in in [&first, &second] {
        assert_eq!(
            f.get_session(Some(&signed_in.cookie)).await.status,
            StatusCode::OK
        );
    }
}

#[tokio::test]
async fn the_current_session_needs_a_live_cookie() {
    let f = Fixture::signed_up().await;
    let signed_in = f.signed_in().await;

    let reply = f.get_session(Some(&signed_in.cookie)).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert_eq!(reply.body["result"], signed_in.result);

    assert_not_signed_in(&f.get_session(None).await);
    let unknown = format!("{COOKIE_NAME}={}", "0".repeat(64));
    assert_not_signed_in(&f.get_session(Some(&unknown)).await);
    for malformed in [
        format!("{COOKIE_NAME}=short"),
        format!("{COOKIE_NAME}={}", "A".repeat(64)),
        format!("other={}", signed_in.token),
    ] {
        assert_not_signed_in(&f.get_session(Some(&malformed)).await);
    }
    // Among other cookies the right one is found.
    let among_others = format!("theme=dark; {}; lang=id", signed_in.cookie);
    assert_eq!(
        f.get_session(Some(&among_others)).await.status,
        StatusCode::OK
    );
}

#[tokio::test]
async fn an_idle_or_an_old_session_gets_e_110006() {
    let mut f = Fixture::signed_up().await;
    let idle = f.signed_in().await;
    f.run("update credential set idle_expires_at = now() - interval '1 second'")
        .await;
    assert_not_signed_in(&f.get_session(Some(&idle.cookie)).await);

    f.run("delete from credential").await;
    let old = f.signed_in().await;
    f.run(
        "update credential set expires_at = now() - interval '1 second',
                              idle_expires_at = now() - interval '1 second'",
    )
    .await;
    assert_not_signed_in(&f.get_session(Some(&old.cookie)).await);
}

#[tokio::test]
async fn the_idle_limit_moves_at_most_once_a_minute_and_never_past_the_absolute_limit() {
    let mut f = Fixture::signed_up().await;
    let signed_in = f.signed_in().await;
    let snapshot = "select last_used_at::text || ' ' || idle_expires_at::text from credential";

    let before: String = f.scalar(snapshot).await;
    assert_eq!(
        f.get_session(Some(&signed_in.cookie)).await.status,
        StatusCode::OK
    );
    assert_eq!(f.scalar::<String>(snapshot).await, before);

    f.run(
        "update credential set last_used_at = now() - interval '2 minutes',
                              idle_expires_at = now() + interval '10 minutes'",
    )
    .await;
    assert_eq!(
        f.get_session(Some(&signed_in.cookie)).await.status,
        StatusCode::OK
    );
    let moved: bool = f
        .scalar("select idle_expires_at > now() + interval '29 minutes' from credential")
        .await;
    assert!(moved);

    f.run(
        "update credential set last_used_at = now() - interval '2 minutes',
                              expires_at = now() + interval '5 minutes',
                              idle_expires_at = now() + interval '1 minute'",
    )
    .await;
    let reply = f.get_session(Some(&signed_in.cookie)).await;
    assert_eq!(reply.status, StatusCode::OK);
    let capped: bool = f
        .scalar("select idle_expires_at = expires_at from credential")
        .await;
    assert!(capped);
    assert_eq!(
        reply.body["result"]["idleExpiresAt"],
        reply.body["result"]["expiresAt"]
    );
}

#[tokio::test]
async fn a_post_needs_the_csrf_token_of_its_session() {
    let mut f = Fixture::signed_up().await;
    let signed_in = f.signed_in().await;
    let other = f.signed_in().await;

    let wrong = "0".repeat(64);
    for csrf in [
        None,
        Some(wrong.as_str()),
        Some("short"),
        Some(other.csrf.as_str()),
    ] {
        let reply = f.sign_out(&signed_in.cookie, csrf).await;
        assert_error(&reply, StatusCode::FORBIDDEN, "E-110007", "_root");
    }
    assert_eq!(f.scalar::<i64>("select count(*) from credential").await, 2);
    assert_eq!(
        f.get_session(Some(&signed_in.cookie)).await.status,
        StatusCode::OK
    );

    // Without a session it is a 401 whatever the header says.
    assert_not_signed_in(
        &f.sign_out(&format!("{COOKIE_NAME}={wrong}"), Some(&other.csrf))
            .await,
    );
}

#[tokio::test]
async fn signing_out_ends_the_session_and_clears_the_cookie() {
    let mut f = Fixture::signed_up().await;
    let signed_in = f.signed_in().await;
    let other = f.signed_in().await;

    let reply = f.sign_out(&signed_in.cookie, Some(&signed_in.csrf)).await;
    assert_ok(&reply);
    assert_eq!(
        reply.headers[header::SET_COOKIE],
        format!("{COOKIE_NAME}=; Path=/; Max-Age=0; Secure; HttpOnly; SameSite=Strict")
    );
    assert_eq!(f.scalar::<i64>("select count(*) from credential").await, 1);
    assert_not_signed_in(&f.get_session(Some(&signed_in.cookie)).await);
    assert_not_signed_in(&f.sign_out(&signed_in.cookie, Some(&signed_in.csrf)).await);
    // Another session of the account stays.
    assert_eq!(
        f.get_session(Some(&other.cookie)).await.status,
        StatusCode::OK
    );
}

#[tokio::test]
async fn five_wrong_passwords_lock_the_account_for_15_minutes() {
    let mut f = Fixture::signed_up().await;
    for _ in 0..5 {
        assert_refused(&f.sign_in(EMAIL, "not-the-password").await);
    }
    let locked = "select locked_until::text from account";
    let until: String = f.scalar(locked).await;
    let in_15_minutes: bool = f
        .scalar("select locked_until between now() + interval '14 minutes' and now() + interval '15 minutes' from account")
        .await;
    assert!(in_15_minutes);

    // Even the right password fails, and the lock is not extended.
    assert_refused(&f.sign_in(EMAIL, PASSWORD).await);
    assert_refused(&f.sign_in(EMAIL, "not-the-password").await);
    assert_eq!(f.scalar::<String>(locked).await, until);
    assert_eq!(f.scalar::<i64>("select count(*) from credential").await, 0);

    f.run("update account set locked_until = now() - interval '1 second'")
        .await;
    assert_eq!(f.sign_in(EMAIL, PASSWORD).await.status, StatusCode::OK);
    let cleared: bool = f
        .scalar("select failed_sign_ins = 0 and locked_until is null from account")
        .await;
    assert!(cleared);
}

#[tokio::test]
async fn a_right_password_clears_the_count_of_wrong_ones() {
    let mut f = Fixture::signed_up().await;
    for _ in 0..4 {
        assert_refused(&f.sign_in(EMAIL, "not-the-password").await);
    }
    assert_eq!(f.sign_in(EMAIL, PASSWORD).await.status, StatusCode::OK);
    assert_eq!(
        f.scalar::<i32>("select failed_sign_ins from account").await,
        0
    );
    for _ in 0..4 {
        assert_refused(&f.sign_in(EMAIL, "not-the-password").await);
    }
    assert_eq!(f.sign_in(EMAIL, PASSWORD).await.status, StatusCode::OK);
}

#[tokio::test]
async fn every_refusal_gives_the_same_answer() {
    let mut f = Fixture::signed_up().await;
    let wrong_password = f.sign_in(EMAIL, "not-the-password").await;
    assert_refused(&wrong_password);

    let mut refusals = vec![
        f.sign_in("nobody@warungsiti.example", PASSWORD).await,
        // Cannot be an address or a password, so they cost no check.
        f.sign_in("not an email", PASSWORD).await,
        f.sign_in(EMAIL, "short").await,
    ];

    // A right password for a profile that is gone.
    f.run("update staff set account_id = null").await;
    refusals.push(f.sign_in(EMAIL, PASSWORD).await);
    f.run("update account set locked_until = now() + interval '1 minute'")
        .await;
    refusals.push(f.sign_in(EMAIL, PASSWORD).await);

    for refusal in &refusals {
        assert_eq!(refusal.status, wrong_password.status);
        assert_eq!(refusal.body, wrong_password.body);
        assert!(!refusal.headers.contains_key(header::SET_COOKIE));
    }
    assert_eq!(f.scalar::<i64>("select count(*) from credential").await, 0);
}

#[tokio::test]
async fn a_body_that_is_not_json_is_e_100005() {
    let f = Fixture::new().await;
    let reply = post_json(&f.app, SIGN_IN, json!({"email": EMAIL})).await;
    assert_error(&reply, StatusCode::BAD_REQUEST, "E-100005", "_root");
}

#[tokio::test]
async fn two_tenants_see_only_their_own_session() {
    let mut f = Fixture::signed_up().await;
    sign_up(&f.app, &mut f.superuser, OTHER_EMAIL).await;
    f.run(
        "insert into outlet (tenant_id, name)
         select t.id, o.name from tenant t
         join account a on a.tenant_id = t.id
         join (values ('siti@warungsiti.example', 'Siti 1'),
                      ('budi@kopibudi.example', 'Budi 1'),
                      ('budi@kopibudi.example', 'Budi 2')) o (email, name) on o.email = a.email",
    )
    .await;

    let siti = f.signed_in().await;
    let budi = {
        let reply = f.sign_in(OTHER_EMAIL, PASSWORD).await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        SignedIn::of(&reply)
    };

    let siti_now = f.get_session(Some(&siti.cookie)).await.body["result"].clone();
    let budi_now = f.get_session(Some(&budi.cookie)).await.body["result"].clone();
    assert_eq!(siti_now["email"], EMAIL);
    assert_eq!(budi_now["email"], OTHER_EMAIL);
    assert_ne!(siti_now["tenantId"], budi_now["tenantId"]);
    assert_ne!(siti_now["role"]["id"], budi_now["role"]["id"]);
    assert_eq!(siti_now["outletIds"].as_array().unwrap().len(), 1);
    assert_eq!(budi_now["outletIds"].as_array().unwrap().len(), 2);
    let own_outlets: Vec<String> =
        sqlx::query_scalar("select id::text from outlet where tenant_id = $1::uuid order by id")
            .bind(budi_now["tenantId"].as_str().unwrap())
            .fetch_all(&mut f.superuser)
            .await
            .unwrap();
    assert_eq!(budi_now["outletIds"], json!(own_outlets));
}
