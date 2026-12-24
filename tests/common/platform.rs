// The console of Lumio staff in a test. The role, the person and the session are rows put in by
// SQL, so a test of one area does not go through the sign-in.

use std::sync::atomic::{AtomicU32, Ordering};

use axum::{
    Router,
    body::Body,
    http::{Method, Request, header, request},
};
use lumio_api::{
    AppParts, Console, WebOrigin,
    db::{self, DatabaseUrl, platform::PlatformDatabase},
};
use sea_orm::prelude::Uuid;
use serde_json::Value;
use sqlx::PgConnection;

use super::{TestDb, app_of, app_parts, scalar};

pub const CONSOLE_ORIGIN: &str = "https://console.lumio.test";
pub const CONSOLE_HOST: &str = "console.lumio.test";
pub const CONSOLE_COOKIE: &str = "__Host-lumio_console";
pub const GET_PLATFORM_SESSION: &str = "/platform/auth/get-session";
pub const AUDIT_ENTRIES: &str = "/platform/audit-entries";
pub const AUDIT_ACTORS: &str = "/platform/audit-actors";

pub fn console(database: PlatformDatabase) -> Console {
    Console {
        origin: WebOrigin::parse(CONSOLE_ORIGIN).unwrap(),
        database,
    }
}

// The database as the operator role, with the one connection the API gives it.
pub fn operator_database(url: &DatabaseUrl) -> PlatformDatabase {
    PlatformDatabase::new(db::operator_pool(url, "lumio-test"))
}

// The app with the tenants and the console on the same database.
pub fn app_with_console(db: &TestDb) -> Router {
    app_of(AppParts {
        console: Some(console(operator_database(&db.url("lumio_operator")))),
        ..app_parts(db.database())
    })
}

pub struct Platform {
    pub db: TestDb,
    pub app: Router,
    pub superuser: PgConnection,
}

impl Platform {
    pub async fn start() -> Self {
        Self::on(TestDb::start().await).await
    }

    // The console on a database that holds something already, such as a shop.
    pub async fn on(db: TestDb) -> Self {
        Self {
            app: app_with_console(&db),
            superuser: db.connect("postgres").await,
            db,
        }
    }

    pub async fn owner(&mut self) -> Staff {
        let role = scalar(
            &mut self.superuser,
            "select id from platform_role where is_owner",
        )
        .await;
        self.sign_in(role).await
    }

    // Each call makes a role of its own with these permissions.
    pub async fn staff(&mut self, permissions: &[&str]) -> Staff {
        let role = sqlx::query_scalar(
            "insert into platform_role (name, permissions) values ('Role ' || $1, $2) returning id",
        )
        .bind(next_number())
        .bind(permissions)
        .fetch_one(&mut self.superuser)
        .await
        .unwrap();
        self.sign_in(role).await
    }

    // A new person with the role and a finished set-up, whose password and second factor are made
    // up, and a session that starts now.
    async fn sign_in(&mut self, role: Uuid) -> Staff {
        let (id, name, token, csrf): (Uuid, String, String, String) = sqlx::query_as(
            "with person as (
                 insert into platform_staff
                     (email, name, role_id, password_hash, totp_seed, totp_last_step)
                 values ('staff-' || $1 || '@lumio.test', 'Staff ' || $1, $2, 'made up',
                     sha256('made up'), 0)
                 returning id, name
             ), secret as (
                 select encode(sha256(uuid_send(gen_random_uuid())), 'hex') as token,
                     encode(sha256(uuid_send(gen_random_uuid())), 'hex') as csrf
             ), session as (
                 insert into platform_session
                     (token_hash, staff_id, csrf_token, idle_expires_at, expires_at)
                 select sha256(convert_to(token, 'UTF8')), person.id, csrf,
                     now() + interval '30 minutes', now() + interval '8 hours'
                 from person, secret
             )
             select person.id, person.name::text, token, csrf from person, secret",
        )
        .bind(next_number())
        .bind(role)
        .fetch_one(&mut self.superuser)
        .await
        .unwrap();
        Staff {
            id,
            name,
            cookie: format!("{CONSOLE_COOKIE}={token}"),
            token,
            csrf,
        }
    }
}

// Names and emails are unique, and a test can make as many people as it likes.
fn next_number() -> String {
    static NEXT: AtomicU32 = AtomicU32::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed).to_string()
}

// A signed-in member of the Lumio staff.
pub struct Staff {
    pub id: Uuid,
    pub name: String,
    pub token: String,
    pub cookie: String,
    pub csrf: String,
}

impl Staff {
    pub fn get(&self, path: &str) -> Request<Body> {
        self.request(Method::GET, path).body(Body::empty()).unwrap()
    }

    pub fn send(&self, method: Method, path: &str, body: Value) -> Request<Body> {
        self.request(method, path)
            .header(header::CONTENT_TYPE, "application/json")
            .header("x-csrf-token", &self.csrf)
            .body(Body::from(body.to_string()))
            .unwrap()
    }

    fn request(&self, method: Method, path: &str) -> request::Builder {
        on_console(method, path).header(header::COOKIE, &self.cookie)
    }
}

// A request on the host of the console, with no credential.
pub fn on_console(method: Method, path: &str) -> request::Builder {
    Request::builder()
        .method(method)
        .uri(path)
        .header(header::HOST, CONSOLE_HOST)
}
