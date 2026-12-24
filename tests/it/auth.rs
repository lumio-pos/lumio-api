use std::time::Duration;

use argon2::{Argon2, PasswordVerifier};
use axum::{Router, http::StatusCode};
use sea_orm::prelude::Uuid;
use serde_json::{Value, json};
use sqlx::{PgConnection, Row};

use crate::common::{
    BUSINESS, CONFIRM, EMAIL, Inbox, PASSWORD, Reply, START, TestDb, app_with_inbox, assert_error,
    assert_ok, confirm_all, confirm_body, post_json,
};

const CODE: &str = "482913";

// The start of a sign-up stores a row for an address that has an account too, and mails no code for
// it. A test that tries to use that row plants a code it knows.
async fn know_the_code(superuser: &mut PgConnection, email: &str, code: &str) {
    let changed = sqlx::query(
        "update pending_registration
         set code_hash = identity_code_hash($1, $2) where email = $1",
    )
    .bind(email)
    .bind(code)
    .execute(superuser)
    .await
    .unwrap()
    .rows_affected();
    assert_eq!(changed, 1, "no pending sign-up for {email}");
}

// A code that differs from `code`, for a confirm that must be refused.
fn wrong_code(code: &str) -> &'static str {
    if code == "000000" { "000001" } else { "000000" }
}

// The names of `docs/contract/roles.md`, "Permission list", in the order of its table.
const ALL_PERMISSIONS: [&str; 37] = [
    "sales.sell",
    "sales.manual-discount",
    "sales.manual-price",
    "sales.view",
    "sales.refund",
    "shifts.open",
    "shifts.close",
    "shifts.cash-movement",
    "shifts.view",
    "shifts.force-close",
    "day-close-reports.view",
    "catalogue.view",
    "catalogue.manage",
    "recipes.manage",
    "stock.view",
    "stock.manage",
    "costs.view",
    "selling-settings.view",
    "tenders.manage",
    "bill-settings.manage",
    "discounts.manage",
    "receipt-settings.manage",
    "printers.manage",
    "reports.view",
    "reports.export",
    "expenses.manage",
    "staff.view",
    "staff.manage",
    "devices.view",
    "devices.manage",
    "outlets.view",
    "outlets.manage",
    "roles.view",
    "roles.manage",
    "billing.view",
    "billing.manage",
    "audit.view",
];

struct Fixture {
    db: TestDb,
    app: Router,
    inbox: Inbox,
    superuser: PgConnection,
}

impl Fixture {
    async fn new() -> Self {
        let db = TestDb::start().await;
        let (app, inbox) = app_with_inbox(db.database()).await;
        let superuser = db.connect("postgres").await;
        Self {
            db,
            app,
            inbox,
            superuser,
        }
    }

    async fn start(&self, email: &str) -> Reply {
        post_json(&self.app, START, json!({"email": email})).await
    }

    async fn confirm(&self, email: &str, code: &str) -> Reply {
        post_json(&self.app, CONFIRM, confirm_body(email, code)).await
    }

    // Starts a sign-up and returns the code from the email.
    async fn start_and_read_code(&mut self, email: &str) -> String {
        assert_eq!(self.start(email).await.status, StatusCode::OK);
        self.inbox.code().await
    }

    async fn count(&mut self, table: &str, filter: &str) -> i64 {
        sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "select count(*) from {table} where {filter}"
        )))
        .fetch_one(&mut self.superuser)
        .await
        .unwrap()
    }

    // Makes the code of the pending sign-up look as if it was issued 3 minutes ago.
    async fn age_the_code(&mut self) {
        sqlx::query(
            "update pending_registration set created_at = created_at - interval '3 minutes'",
        )
        .execute(&mut self.superuser)
        .await
        .unwrap();
    }

    async fn pending(&mut self, email: &str) -> i64 {
        sqlx::query_scalar("select count(*) from pending_registration where email = $1")
            .bind(email)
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

#[tokio::test]
async fn signing_up_creates_the_tenant_its_roles_the_owner_and_one_audit_event() {
    let mut f = Fixture::new().await;
    let code = f.start_and_read_code(EMAIL).await;
    assert_eq!(f.count("account", "true").await, 0);

    assert_ok(&f.confirm(EMAIL, &code).await);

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
            "sales.refund",
            "shifts.open",
            "shifts.close",
            "shifts.cash-movement",
            "stock.view",
            "stock.manage"
        ]
    );
    assert_eq!(permissions(2), ALL_PERMISSIONS);
    let manager_lacks = [
        "outlets.manage",
        "roles.manage",
        "billing.view",
        "billing.manage",
    ];
    let manager_holds: Vec<&str> = ALL_PERMISSIONS
        .into_iter()
        .filter(|name| !manager_lacks.contains(name))
        .collect();
    assert_eq!(permissions(1), manager_holds);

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
    let code = f.start_and_read_code(EMAIL).await;

    for tried in 1..=3 {
        let reply = f.confirm(EMAIL, wrong_code(&code)).await;
        assert_error(&reply, StatusCode::BAD_REQUEST, "E-110004", "code");
        assert_eq!(f.wrong_codes(EMAIL).await, Some(tried));
    }

    // A restarted sign-up has a new code and the old count. The first code is 3 minutes old, so
    // the restart is not throttled.
    f.age_the_code().await;
    let code = f.start_and_read_code(EMAIL).await;
    assert_eq!(f.wrong_codes(EMAIL).await, Some(3));
    assert_eq!(f.count("pending_registration", "true").await, 1);

    for _ in 0..2 {
        let reply = f.confirm(EMAIL, wrong_code(&code)).await;
        assert_error(&reply, StatusCode::BAD_REQUEST, "E-110004", "code");
    }
    assert_eq!(f.wrong_codes(EMAIL).await, Some(5));
    assert_eq!(f.count("pending_registration", "true").await, 0);

    // The right code no longer works: the user has to start again, and then it does.
    let reply = f.confirm(EMAIL, &code).await;
    assert_error(&reply, StatusCode::BAD_REQUEST, "E-110004", "code");
    assert_eq!(f.count("account", "true").await, 0);
    let code = f.start_and_read_code(EMAIL).await;
    assert_ok(&f.confirm(EMAIL, &code).await);
    assert_eq!(f.count("account", "true").await, 1);
}

#[tokio::test]
async fn an_unknown_email_and_an_expired_code_get_e_110004() {
    let mut f = Fixture::new().await;
    let reply = f.confirm("nobody@example.test", CODE).await;
    assert_error(&reply, StatusCode::BAD_REQUEST, "E-110004", "code");
    assert_eq!(f.wrong_codes("nobody@example.test").await, None);

    let code = f.start_and_read_code(EMAIL).await;
    sqlx::query("update pending_registration set expires_at = now() - interval '1 second'")
        .execute(&mut f.superuser)
        .await
        .unwrap();
    let reply = f.confirm(EMAIL, &code).await;
    assert_error(&reply, StatusCode::BAD_REQUEST, "E-110004", "code");
    assert_eq!(f.count("pending_registration", "true").await, 0);
    assert_eq!(f.count("account", "true").await, 0);
}

#[tokio::test]
async fn a_known_email_gets_the_same_answer_and_cannot_register_again() {
    let mut f = Fixture::new().await;
    let fresh = f.start(EMAIL).await;
    let code = f.inbox.code().await;
    assert_ok(&f.confirm(EMAIL, &code).await);

    let known = f.start(EMAIL).await;
    assert_ok(&known);
    assert_eq!(known.status, fresh.status);
    assert_eq!(known.body, fresh.body);
    // The notice goes out instead of a code.
    assert_eq!(
        f.inbox.mail().await.subject,
        "You already have a Lumio account"
    );

    // The row of that start has a code that no email carries, so the test plants one. Even the
    // right code of that pending row cannot make a second tenant for the address.
    know_the_code(&mut f.superuser, EMAIL, CODE).await;
    let reply = f.confirm(EMAIL, CODE).await;
    assert_error(&reply, StatusCode::BAD_REQUEST, "E-110004", "code");
    assert_eq!(f.count("tenant", "true").await, 1);
    assert_eq!(f.count("account", "true").await, 1);
    assert_eq!(f.count("pending_registration", "true").await, 0);
}

#[tokio::test]
async fn a_second_start_within_2_minutes_sends_nothing_and_the_first_code_still_works() {
    let mut f = Fixture::new().await;
    let first = f.start(EMAIL).await;
    let code = f.inbox.code().await;

    let second = f.start(EMAIL).await;
    assert_ok(&second);
    assert_eq!(second.body, first.body);
    f.inbox.assert_empty().await;
    assert_eq!(f.pending(EMAIL).await, 1);

    assert_ok(&f.confirm(EMAIL, &code).await);
    assert_eq!(f.count("account", "true").await, 1);
}

#[tokio::test]
async fn a_start_after_2_minutes_sends_a_new_code_and_the_old_one_stops_working() {
    let mut f = Fixture::new().await;
    let old = f.start_and_read_code(EMAIL).await;
    f.age_the_code().await;

    let new = f.start_and_read_code(EMAIL).await;
    assert_ne!(new, old);
    let reply = f.confirm(EMAIL, &old).await;
    assert_error(&reply, StatusCode::BAD_REQUEST, "E-110004", "code");
    assert_ok(&f.confirm(EMAIL, &new).await);
}

#[tokio::test]
async fn the_notice_for_an_address_with_an_account_is_throttled_the_same_way() {
    let mut f = Fixture::new().await;
    let code = f.start_and_read_code(EMAIL).await;
    assert_ok(&f.confirm(EMAIL, &code).await);

    assert_ok(&f.start(EMAIL).await);
    assert_eq!(
        f.inbox.mail().await.subject,
        "You already have a Lumio account"
    );
    assert_ok(&f.start(EMAIL).await);
    f.inbox.assert_empty().await;

    // A new app has a fresh per-address budget, as after the hour of the first three starts.
    let (app, inbox) = app_with_inbox(f.db.database()).await;
    f.app = app;
    f.inbox = inbox;
    f.age_the_code().await;
    assert_ok(&f.start(EMAIL).await);
    assert_eq!(
        f.inbox.mail().await.subject,
        "You already have a Lumio account"
    );
}

// The function answers the status itself, so the test calls it on a connection of the app role.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_start_that_waits_for_a_confirm_sees_the_account_it_created() {
    let mut f = Fixture::new().await;
    f.start_and_read_code(EMAIL).await;
    // A start within 2 minutes of a code would be throttled, whatever the account.
    f.age_the_code().await;
    let mut app = f.db.connect("lumio_app").await;

    // The open transaction stands for a confirm that holds the pending row and is about to commit.
    let mut confirm = f.db.connect("postgres").await;
    sqlx::query("begin").execute(&mut confirm).await.unwrap();
    sqlx::query("select from pending_registration where email = $1 for update")
        .bind(EMAIL)
        .execute(&mut confirm)
        .await
        .unwrap();
    let start = tokio::spawn(async move {
        let status: String = sqlx::query_scalar("select identity_start_registration($1, '111111')")
            .bind(EMAIL)
            .fetch_one(&mut app)
            .await
            .unwrap();
        status
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!start.is_finished(), "the start did not wait for the row");

    sqlx::query(
        "with t as (insert into tenant (name) values ('Warung') returning id)
         insert into account (tenant_id, email, password_hash)
         select id, $1, 'hash' from t",
    )
    .bind(EMAIL)
    .execute(&mut confirm)
    .await
    .unwrap();
    sqlx::query("commit").execute(&mut confirm).await.unwrap();
    assert_eq!(start.await.unwrap(), "account_exists");
}

#[tokio::test]
async fn after_100_wrong_codes_in_24_hours_a_start_stores_nothing_and_answers_the_same() {
    let mut f = Fixture::new().await;
    let normal = f.start("other@example.test").await;
    f.inbox.code().await;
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
    assert_eq!(f.pending(EMAIL).await, 0);
    f.inbox.assert_empty().await;

    // The window is 24 hours long.
    sqlx::query("update registration_failure set window_started_at = now() - interval '25 hours'")
        .execute(&mut f.superuser)
        .await
        .unwrap();
    assert_ok(&f.start(EMAIL).await);
    assert_eq!(f.pending(EMAIL).await, 1);
    f.inbox.code().await;
}

// The address reaches a mail service, so only the plain `local@domain` shape gets through.
#[tokio::test]
async fn only_a_plain_address_is_accepted() {
    let mut f = Fixture::new().await;
    let accepted = [
        "a@b.co".to_owned(),
        "first.last+tag@sub.example.co.id".to_owned(),
        "!#$%&'*+/=?^_`{|}~-@x-y.example".to_owned(),
        "Z@B.CO".to_owned(),
        format!("{}@x.co", "a".repeat(64)),
        format!("a@{}.co", "b".repeat(63)),
    ];
    for email in accepted {
        assert_ok(&f.start(&email).await);
        assert_eq!(f.pending(&email.to_ascii_lowercase()).await, 1, "{email}");
    }
    let refused = [
        "a@b".to_owned(),
        "\"a b\"@x.co".to_owned(),
        "a@x.co,b@y.co".to_owned(),
        "<a@x.co>".to_owned(),
        "a@-x.co".to_owned(),
        "a@x-.co".to_owned(),
        "a..b@x.co".to_owned(),
        ".a@x.co".to_owned(),
        "a.@x.co".to_owned(),
        "a@x..co".to_owned(),
        "a@.co".to_owned(),
        "a@x.co.".to_owned(),
        "a@x_y.co".to_owned(),
        "a@[127.0.0.1]".to_owned(),
        "a;b@x.co".to_owned(),
        "a(b)@x.co".to_owned(),
        "a[b]@x.co".to_owned(),
        "a\\b@x.co".to_owned(),
        "a:b@x.co".to_owned(),
        "a\u{0}b@x.co".to_owned(),
        "a\tb@x.co".to_owned(),
        "a@b@x.co".to_owned(),
        format!("{}@x.co", "a".repeat(65)),
        format!("a@{}.co", "b".repeat(64)),
    ];
    for email in refused {
        let reply = f.start(&email).await;
        assert_error(&reply, StatusCode::BAD_REQUEST, "E-110001", "email");
    }
    // Only the accepted ones stored a pending sign-up.
    assert_eq!(f.count("pending_registration", "true").await, 6);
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
    assert_eq!(f.pending(EMAIL).await, 1);

    let confirm = |change: &dyn Fn(&mut Value)| {
        let mut body = confirm_body(EMAIL, CODE);
        change(&mut body);
        post_json(&f.app, CONFIRM, body)
    };
    let reply = confirm(&|body| body["email"] = json!("nope")).await;
    assert_error(&reply, StatusCode::BAD_REQUEST, "E-110001", "email");
    let bad_values = [
        (
            "password",
            "E-110002",
            vec!["short".to_owned(), "p".repeat(129)],
        ),
        (
            "businessName",
            "E-110003",
            vec![
                String::new(),
                " Warung".to_owned(),
                "Warung ".to_owned(),
                "War\nung".to_owned(),
                "\u{a0}Warung".to_owned(),
                "w".repeat(101),
            ],
        ),
        (
            "code",
            "E-110004",
            ["", "12345", "1234567", "12345a", "١٢٣٤٥٦"]
                .map(str::to_owned)
                .to_vec(),
        ),
    ];
    for (field, code, values) in bad_values {
        for value in values {
            let reply = confirm(&|body| body[field] = json!(value)).await;
            assert_error(&reply, StatusCode::BAD_REQUEST, code, field);
        }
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
    let code = f.start_and_read_code(EMAIL).await;

    let replies = confirm_all(&f.app, vec![confirm_body(EMAIL, wrong_code(&code)); 4]).await;
    for reply in &replies {
        // More than the 2 hashes that may run at once, and none is refused with 429.
        assert_error(reply, StatusCode::BAD_REQUEST, "E-110004", "code");
    }
    assert_eq!(f.wrong_codes(EMAIL).await, Some(4));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn of_two_concurrent_confirms_with_the_right_code_one_creates_the_account() {
    let mut f = Fixture::new().await;
    let code = f.start_and_read_code(EMAIL).await;

    let replies = confirm_all(&f.app, vec![confirm_body(EMAIL, &code); 2]).await;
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
    let mut codes = Vec::new();
    for email in &emails {
        codes.push(f.start_and_read_code(email).await);
    }

    let bodies = emails
        .iter()
        .zip(&codes)
        .map(|(email, code)| confirm_body(email, code))
        .collect();
    let replies = confirm_all(&f.app, bodies).await;
    let mut busy = Vec::new();
    let mut created = 0;
    for (email, reply) in emails.iter().zip(replies) {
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
        let code = &codes[emails.iter().position(|other| other == *email).unwrap()];
        assert_eq!(f.wrong_codes(email).await, None);
        assert_ok(&f.confirm(email, code).await);
    }
    assert_eq!(f.count("account", "true").await, emails.len() as i64);
    assert_eq!(f.count("tenant", "true").await, emails.len() as i64);
}
