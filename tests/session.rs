use axum::{
    Router,
    http::{Method, StatusCode, header},
};
use serde_json::json;
use sqlx::PgConnection;

mod common;
use common::{
    COOKIE_NAME, EMAIL, PASSWORD, Reply, SignedIn, TestDb, WRONG_PASSWORD, app, assert_error,
    assert_ok, post_json, request, send, sign_up,
};

const SIGN_IN: &str = "/api/auth/sign-in/email";
const GET_SESSION: &str = "/api/auth/get-session";
const SIGN_OUT: &str = "/api/auth/sign-out";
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
        self.signed_in_as(EMAIL).await
    }

    async fn signed_in_as(&self, email: &str) -> SignedIn {
        let reply = self.sign_in(email, PASSWORD).await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        SignedIn::of(&reply)
    }

    async fn assert_live(&self, cookie: &str) {
        let reply = self.get_session(Some(cookie)).await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    }

    async fn credentials(&mut self) -> i64 {
        self.scalar("select count(*) from credential").await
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
    let (account, tenant, staff, role, outlet) =
        sqlx::query_as::<_, (String, String, String, String, String)>(
            "select a.id::text, a.tenant_id::text, s.id::text, r.id::text,
                    (select id::text from outlet)
             from account a
             join staff s on s.account_id = a.id
             join role r on r.tenant_id = s.tenant_id and r.id = s.role_id",
        )
        .fetch_one(&mut f.superuser)
        .await
        .unwrap();
    assert_eq!(session["accountId"], account);
    assert_eq!(session["tenantId"], tenant);
    assert_eq!(session["staffId"], staff);
    assert_eq!(session["role"]["id"], role);
    assert_eq!(session["outletIds"], json!([outlet]));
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
    assert_eq!(f.credentials().await, 2);
    for signed_in in [&first, &second] {
        f.assert_live(&signed_in.cookie).await;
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
    f.assert_live(&among_others).await;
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
    f.assert_live(&signed_in.cookie).await;
    assert_eq!(f.scalar::<String>(snapshot).await, before);

    f.run(
        "update credential set last_used_at = now() - interval '2 minutes',
                              idle_expires_at = now() + interval '10 minutes'",
    )
    .await;
    f.assert_live(&signed_in.cookie).await;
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
    assert_eq!(f.credentials().await, 2);
    f.assert_live(&signed_in.cookie).await;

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
    assert_eq!(f.credentials().await, 1);
    assert_not_signed_in(&f.get_session(Some(&signed_in.cookie)).await);
    assert_not_signed_in(&f.sign_out(&signed_in.cookie, Some(&signed_in.csrf)).await);
    // Another session of the account stays.
    f.assert_live(&other.cookie).await;
}

#[tokio::test]
async fn five_wrong_passwords_lock_the_account_for_15_minutes() {
    let mut f = Fixture::signed_up().await;
    for _ in 0..5 {
        assert_refused(&f.sign_in(EMAIL, WRONG_PASSWORD).await);
    }
    let locked = "select locked_until::text from account";
    let until: String = f.scalar(locked).await;
    let in_15_minutes: bool = f
        .scalar("select locked_until between now() + interval '14 minutes' and now() + interval '15 minutes' from account")
        .await;
    assert!(in_15_minutes);

    // Even the right password fails, and the lock is not extended.
    assert_refused(&f.sign_in(EMAIL, PASSWORD).await);
    assert_refused(&f.sign_in(EMAIL, WRONG_PASSWORD).await);
    assert_eq!(f.scalar::<String>(locked).await, until);
    assert_eq!(f.credentials().await, 0);

    // A lock that has ended starts the count again: it takes five more wrong passwords to lock.
    f.run("update account set locked_until = now() - interval '1 second'")
        .await;
    for _ in 0..4 {
        assert_refused(&f.sign_in(EMAIL, WRONG_PASSWORD).await);
    }
    assert_eq!(f.sign_in(EMAIL, PASSWORD).await.status, StatusCode::OK);
}

#[tokio::test]
async fn a_right_password_clears_the_count_of_wrong_ones() {
    let f = Fixture::signed_up().await;
    for _ in 0..4 {
        assert_refused(&f.sign_in(EMAIL, WRONG_PASSWORD).await);
    }
    assert_eq!(f.sign_in(EMAIL, PASSWORD).await.status, StatusCode::OK);
    for _ in 0..4 {
        assert_refused(&f.sign_in(EMAIL, WRONG_PASSWORD).await);
    }
    assert_eq!(f.sign_in(EMAIL, PASSWORD).await.status, StatusCode::OK);
}

#[tokio::test]
async fn every_refusal_gives_the_same_answer() {
    let mut f = Fixture::signed_up().await;
    let wrong_password = f.sign_in(EMAIL, WRONG_PASSWORD).await;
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
    assert_eq!(f.credentials().await, 0);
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
    let budi = f.signed_in_as(OTHER_EMAIL).await;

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

#[tokio::test]
async fn a_change_to_the_profile_applies_at_the_next_request() {
    let mut f = Fixture::signed_up().await;
    let signed_in = f.signed_in().await;

    f.run(
        "update staff set role_id = (select id from role where name = 'Manager' and tenant_id = staff.tenant_id)",
    )
    .await;
    let reply = f.get_session(Some(&signed_in.cookie)).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    let manager_permissions: Vec<String> = sqlx::query_scalar(
        "select p from role, unnest(permissions) p where name = 'Manager' order by p collate \"C\"",
    )
    .fetch_all(&mut f.superuser)
    .await
    .unwrap();
    let mut permissions: Vec<String> =
        serde_json::from_value(reply.body["result"]["permissions"].clone()).unwrap();
    permissions.sort();
    assert_eq!(reply.body["result"]["role"]["name"], "Manager");
    assert_eq!(permissions, manager_permissions);

    f.run("update staff set account_id = null").await;
    assert_not_signed_in(&f.get_session(Some(&signed_in.cookie)).await);
}
