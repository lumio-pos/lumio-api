use std::collections::HashSet;

use argon2::{Argon2, PasswordVerifier};
use axum::{Router, http::StatusCode};
use sea_orm::prelude::Uuid;
use serde_json::{Value, json};
use sqlx::{PgConnection, Row};
use tokio::task::JoinSet;

mod common;
use common::{Reply, TestDb, app, post_json};

const START: &str = "/api/auth/sign-up/email";
const CONFIRM: &str = "/api/auth/verify-email";
const EMAIL: &str = "siti@warungsiti.example";
const CODE: &str = "482913";
const PASSWORD: &str = "kopi-tubruk-pagi";
const BUSINESS: &str = "Warung Bu Siti";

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

    async fn start(&self, email: &str) -> Reply {
        post_json(&self.app, START, json!({"email": email})).await
    }

    async fn confirm(&self, email: &str, code: &str) -> Reply {
        post_json(&self.app, CONFIRM, confirm_body(email, code)).await
    }

    // The code is random and only its hash is stored, so a test replaces the hash with the hash of
    // a code it knows.
    async fn know_the_code(&mut self, email: &str, code: &str) {
        let changed = sqlx::query(
            "update pending_registration
             set code_hash = sha256(convert_to($1 || ':' || $2, 'UTF8')) where email = $1",
        )
        .bind(email)
        .bind(code)
        .execute(&mut self.superuser)
        .await
        .unwrap()
        .rows_affected();
        assert_eq!(changed, 1, "no pending sign-up for {email}");
    }

    async fn start_and_know_the_code(&mut self, email: &str) {
        assert_eq!(self.start(email).await.status, StatusCode::OK);
        self.know_the_code(email, CODE).await;
    }

    async fn count(&mut self, table: &str, filter: &str) -> i64 {
        sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "select count(*) from {table} where {filter}"
        )))
        .fetch_one(&mut self.superuser)
        .await
        .unwrap()
    }

    async fn wrong_codes(&mut self, email: &str) -> Option<i32> {
        sqlx::query_scalar("select wrong_code_count from registration_failure where email = $1")
            .bind(email)
            .fetch_optional(&mut self.superuser)
            .await
            .unwrap()
    }
}

fn confirm_body(email: &str, code: &str) -> Value {
    json!({"email": email, "code": code, "password": PASSWORD, "businessName": BUSINESS})
}

fn assert_error(reply: &Reply, status: StatusCode, code: &str, field: &str) {
    assert_eq!(reply.status, status, "{}", reply.body);
    assert_eq!(reply.body["success"], false);
    assert_eq!(reply.body["errors"][0]["code"], code, "{}", reply.body);
    assert_eq!(reply.body["errors"][0]["field"], field, "{}", reply.body);
}

fn assert_ok(reply: &Reply) {
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert_eq!(reply.body["success"], true);
    assert_eq!(reply.body["result"], Value::Null);
}

#[tokio::test]
async fn signing_up_creates_the_tenant_its_roles_the_owner_and_one_audit_event() {
    let mut f = Fixture::new().await;
    f.start_and_know_the_code(EMAIL).await;
    assert_eq!(f.count("account", "true").await, 0);

    assert_ok(&f.confirm(EMAIL, CODE).await);

    let tenant = sqlx::query("select id, name::text as name from tenant")
        .fetch_one(&mut f.superuser)
        .await
        .unwrap();
    assert_eq!(tenant.get::<String, _>("name"), BUSINESS);
    let tenant_id: Uuid = tenant.get("id");

    let roles = sqlx::query(
        "select name::text as name, is_owner, permissions, version from role order by name",
    )
    .fetch_all(&mut f.superuser)
    .await
    .unwrap();
    let names: Vec<String> = roles.iter().map(|role| role.get("name")).collect();
    assert_eq!(names, ["Cashier", "Manager", "Owner"]);
    let flags: Vec<(bool, i32)> = roles
        .iter()
        .map(|role| (role.get("is_owner"), role.get("version")))
        .collect();
    assert_eq!(flags, [(false, 1), (false, 1), (true, 1)]);
    let permissions = |index: usize| -> Vec<String> { roles[index].get("permissions") };
    assert_eq!(
        permissions(0),
        [
            "sales.sell",
            "shifts.open",
            "shifts.close",
            "shifts.cash-movement"
        ]
    );
    let owner = permissions(2);
    assert_eq!(owner.iter().collect::<HashSet<_>>().len(), 35);
    let manager = permissions(1);
    assert_eq!(manager.len(), 31);
    assert!(manager.iter().all(|name| owner.contains(name)));
    for lacked in [
        "outlets.manage",
        "roles.manage",
        "billing.view",
        "billing.manage",
    ] {
        assert!(owner.iter().any(|name| name == lacked), "{lacked}");
        assert!(!manager.iter().any(|name| name == lacked), "{lacked}");
    }

    let profile = sqlx::query(
        "select s.id, s.name::text as name, s.has_all_outlets, r.is_owner, a.email,
                a.password_hash, a.tenant_id
         from staff s
         join role r on r.tenant_id = s.tenant_id and r.id = s.role_id
         join account a on a.id = s.account_id",
    )
    .fetch_one(&mut f.superuser)
    .await
    .unwrap();
    assert_eq!(profile.get::<String, _>("name"), BUSINESS);
    assert!(profile.get::<bool, _>("has_all_outlets"));
    assert!(profile.get::<bool, _>("is_owner"));
    assert_eq!(profile.get::<String, _>("email"), EMAIL);
    assert_eq!(profile.get::<Uuid, _>("tenant_id"), tenant_id);

    // The password and the business name are the ones sent with the code.
    let hash: String = profile.get("password_hash");
    assert!(
        hash.starts_with("$argon2id$v=19$m=19456,t=2,p=1$"),
        "{hash}"
    );
    Argon2::default()
        .verify_password(PASSWORD.as_bytes(), hash.as_str())
        .unwrap();

    let audit = sqlx::query(
        "select actor_staff_id, actor_device_id, action, entity_type, entity_id, before, after
         from audit_event",
    )
    .fetch_all(&mut f.superuser)
    .await
    .unwrap();
    assert_eq!(audit.len(), 1);
    let event = &audit[0];
    assert_eq!(
        event.get::<Option<Uuid>, _>("actor_staff_id"),
        Some(profile.get::<Uuid, _>("id"))
    );
    assert_eq!(event.get::<Option<Uuid>, _>("actor_device_id"), None);
    assert_eq!(event.get::<String, _>("action"), "tenant.create");
    assert_eq!(event.get::<String, _>("entity_type"), "tenant");
    assert_eq!(event.get::<Uuid, _>("entity_id"), tenant_id);
    assert_eq!(event.get::<Option<Value>, _>("before"), None);
    assert_eq!(
        event.get::<Option<Value>, _>("after"),
        Some(json!({"name": BUSINESS}))
    );

    assert_eq!(f.count("pending_registration", "true").await, 0);
    assert_eq!(f.wrong_codes(EMAIL).await, None);
}

#[tokio::test]
async fn five_wrong_codes_in_all_end_the_sign_up_and_a_new_start_keeps_the_count() {
    let mut f = Fixture::new().await;
    f.start_and_know_the_code(EMAIL).await;

    for tried in 1..=3 {
        let reply = f.confirm(EMAIL, "000000").await;
        assert_error(&reply, StatusCode::BAD_REQUEST, "E-110004", "code");
        assert_eq!(f.wrong_codes(EMAIL).await, Some(tried));
    }

    // A restarted sign-up has a new code and the old count.
    f.start_and_know_the_code(EMAIL).await;
    assert_eq!(f.wrong_codes(EMAIL).await, Some(3));
    assert_eq!(f.count("pending_registration", "true").await, 1);

    for _ in 0..2 {
        let reply = f.confirm(EMAIL, "000000").await;
        assert_error(&reply, StatusCode::BAD_REQUEST, "E-110004", "code");
    }
    assert_eq!(f.wrong_codes(EMAIL).await, Some(5));
    assert_eq!(f.count("pending_registration", "true").await, 0);

    // The right code no longer works: the user has to start again, and then it does.
    let reply = f.confirm(EMAIL, CODE).await;
    assert_error(&reply, StatusCode::BAD_REQUEST, "E-110004", "code");
    assert_eq!(f.count("account", "true").await, 0);
    f.start_and_know_the_code(EMAIL).await;
    assert_ok(&f.confirm(EMAIL, CODE).await);
    assert_eq!(f.count("account", "true").await, 1);
}

#[tokio::test]
async fn an_unknown_email_and_an_expired_code_get_e_110004() {
    let mut f = Fixture::new().await;
    let reply = f.confirm("nobody@example.test", CODE).await;
    assert_error(&reply, StatusCode::BAD_REQUEST, "E-110004", "code");
    assert_eq!(f.wrong_codes("nobody@example.test").await, None);

    f.start_and_know_the_code(EMAIL).await;
    sqlx::query("update pending_registration set expires_at = now() - interval '1 second'")
        .execute(&mut f.superuser)
        .await
        .unwrap();
    let reply = f.confirm(EMAIL, CODE).await;
    assert_error(&reply, StatusCode::BAD_REQUEST, "E-110004", "code");
    assert_eq!(f.count("pending_registration", "true").await, 0);
    assert_eq!(f.count("account", "true").await, 0);
}

#[tokio::test]
async fn a_known_email_gets_the_same_answer_and_cannot_register_again() {
    let mut f = Fixture::new().await;
    let fresh = f.start(EMAIL).await;
    f.know_the_code(EMAIL, CODE).await;
    assert_ok(&f.confirm(EMAIL, CODE).await);

    let known = f.start(EMAIL).await;
    assert_ok(&known);
    assert_eq!(known.status, fresh.status);
    assert_eq!(known.body, fresh.body);

    // Even the right code of that pending row cannot make a second tenant for the address.
    f.know_the_code(EMAIL, CODE).await;
    let reply = f.confirm(EMAIL, CODE).await;
    assert_error(&reply, StatusCode::BAD_REQUEST, "E-110004", "code");
    assert_eq!(f.count("tenant", "true").await, 1);
    assert_eq!(f.count("account", "true").await, 1);
    assert_eq!(f.count("pending_registration", "true").await, 0);
}

#[tokio::test]
async fn after_100_wrong_codes_in_24_hours_a_start_stores_nothing_and_answers_the_same() {
    let mut f = Fixture::new().await;
    let normal = f.start("other@example.test").await;
    sqlx::query(
        "insert into registration_failure (email, wrong_code_count, window_started_at)
         values ($1, 100, now() - interval '1 hour')",
    )
    .bind(EMAIL)
    .execute(&mut f.superuser)
    .await
    .unwrap();

    let dropped = f.start(EMAIL).await;
    assert_ok(&dropped);
    assert_eq!(dropped.body, normal.body);
    assert_eq!(
        f.count("pending_registration", "email = 'siti@warungsiti.example'")
            .await,
        0
    );

    // The window is 24 hours long.
    sqlx::query("update registration_failure set window_started_at = now() - interval '25 hours'")
        .execute(&mut f.superuser)
        .await
        .unwrap();
    assert_ok(&f.start(EMAIL).await);
    assert_eq!(
        f.count("pending_registration", "email = 'siti@warungsiti.example'")
            .await,
        1
    );
}

#[tokio::test]
async fn bad_fields_are_refused_with_their_codes_and_store_nothing() {
    let mut f = Fixture::new().await;
    for email in [
        "",
        "no-at-sign",
        "@example.test",
        "siti@",
        "a@b@c",
        "si ti@example.test",
        "siti@exämple.test",
        &format!("{}@example.test", "a".repeat(250)),
    ] {
        let reply = f.start(email).await;
        assert_error(&reply, StatusCode::BAD_REQUEST, "E-110001", "email");
    }
    // The server trims and lowercases the address.
    assert_ok(&f.start("  Siti@WarungSiti.Example ").await);
    assert_eq!(
        f.count("pending_registration", "email = 'siti@warungsiti.example'")
            .await,
        1
    );

    let confirm = |change: &dyn Fn(&mut Value)| {
        let mut body = confirm_body(EMAIL, CODE);
        change(&mut body);
        post_json(&f.app, CONFIRM, body)
    };
    let reply = confirm(&|body| body["email"] = json!("nope")).await;
    assert_error(&reply, StatusCode::BAD_REQUEST, "E-110001", "email");
    for password in ["short", &"p".repeat(129)] {
        let reply = confirm(&|body| body["password"] = json!(password)).await;
        assert_error(&reply, StatusCode::BAD_REQUEST, "E-110002", "password");
    }
    for name in [
        "",
        " Warung",
        "Warung ",
        "War\nung",
        "\u{a0}Warung",
        &"w".repeat(101),
    ] {
        let reply = confirm(&|body| body["businessName"] = json!(name)).await;
        assert_error(&reply, StatusCode::BAD_REQUEST, "E-110003", "businessName");
    }
    for code in ["", "12345", "1234567", "12345a", "١٢٣٤٥٦"] {
        let reply = confirm(&|body| body["code"] = json!(code)).await;
        assert_error(&reply, StatusCode::BAD_REQUEST, "E-110004", "code");
    }
    for body in [json!({}), json!({"email": EMAIL}), json!({"email": 1})] {
        let reply = post_json(&f.app, CONFIRM, body).await;
        assert_error(&reply, StatusCode::BAD_REQUEST, "E-100005", "_root");
    }
    let reply = post_json(&f.app, START, json!({"mail": EMAIL})).await;
    assert_error(&reply, StatusCode::BAD_REQUEST, "E-100005", "_root");

    // None of the refusals counted as a wrong code or made an account.
    assert_eq!(f.wrong_codes(EMAIL).await, None);
    assert_eq!(f.count("account", "true").await, 0);
}

// Hashing takes a second or more in a test build, so the requests below overlap.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn wrong_codes_cost_no_hash_and_every_one_is_counted() {
    let mut f = Fixture::new().await;
    f.start_and_know_the_code(EMAIL).await;

    let mut set = JoinSet::new();
    for _ in 0..4 {
        let app = f.app.clone();
        set.spawn(async move { post_json(&app, CONFIRM, confirm_body(EMAIL, "000000")).await });
    }
    while let Some(reply) = set.join_next().await {
        // More than the 2 hashes that may run at once, and none is refused with 429.
        assert_error(&reply.unwrap(), StatusCode::BAD_REQUEST, "E-110004", "code");
    }
    assert_eq!(f.wrong_codes(EMAIL).await, Some(4));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn of_two_concurrent_confirms_with_the_right_code_one_creates_the_account() {
    let mut f = Fixture::new().await;
    f.start_and_know_the_code(EMAIL).await;

    let mut set = JoinSet::new();
    for _ in 0..2 {
        let app = f.app.clone();
        set.spawn(async move { post_json(&app, CONFIRM, confirm_body(EMAIL, CODE)).await });
    }
    let mut replies = Vec::new();
    while let Some(reply) = set.join_next().await {
        replies.push(reply.unwrap());
    }
    let created = replies
        .iter()
        .filter(|reply| reply.status == StatusCode::OK)
        .count();
    assert_eq!(created, 1);
    let refused = replies
        .iter()
        .find(|reply| reply.status != StatusCode::OK)
        .unwrap();
    assert_error(refused, StatusCode::BAD_REQUEST, "E-110004", "code");
    assert_eq!(f.count("tenant", "true").await, 1);
    assert_eq!(f.count("account", "true").await, 1);
    assert_eq!(f.count("audit_event", "true").await, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_confirm_over_the_hash_cap_gets_e_110009_and_keeps_its_code() {
    let mut f = Fixture::new().await;
    let emails: Vec<String> = (0..4).map(|n| format!("owner{n}@example.test")).collect();
    for email in &emails {
        f.start_and_know_the_code(email).await;
    }

    let mut set = JoinSet::new();
    for email in emails.clone() {
        let app = f.app.clone();
        set.spawn(async move {
            let reply = post_json(&app, CONFIRM, confirm_body(&email, CODE)).await;
            (email, reply)
        });
    }
    let mut busy = Vec::new();
    let mut created = 0;
    while let Some(result) = set.join_next().await {
        let (email, reply) = result.unwrap();
        match reply.status {
            StatusCode::OK => created += 1,
            _ => {
                assert_error(&reply, StatusCode::TOO_MANY_REQUESTS, "E-110009", "_root");
                busy.push(email);
            }
        }
    }
    assert!(!busy.is_empty(), "no confirm was refused");
    assert_eq!(f.count("account", "true").await, created);

    // The refused code was not used up and was not counted as wrong, so a retry succeeds.
    for email in &busy {
        assert_eq!(f.wrong_codes(email).await, None);
        assert_ok(&f.confirm(email, CODE).await);
    }
    assert_eq!(f.count("account", "true").await, emails.len() as i64);
    assert_eq!(f.count("tenant", "true").await, emails.len() as i64);
}
