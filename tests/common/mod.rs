// Each test binary uses a part of this module.
#![allow(dead_code)]

use std::num::NonZeroU32;

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{HeaderMap, Method, Request, StatusCode, header},
};
use lumio_api::{
    WebOrigin,
    db::{self, Database, DatabaseUrl},
};
use serde_json::{Value, json};
use sqlx::{Connection, PgConnection, PgPool};
use testcontainers::{
    ContainerAsync, GenericImage, ImageExt,
    core::{IntoContainerPort, WaitFor, wait::LogWaitStrategy},
    runners::AsyncRunner,
};
use tower::ServiceExt;

pub const WEB_ORIGIN: &str = "https://app.lumio.test";
pub const START: &str = "/api/auth/sign-up/email";
pub const CONFIRM: &str = "/api/auth/verify-email";
pub const SIGN_IN: &str = "/api/auth/sign-in/email";
pub const GET_SESSION: &str = "/api/auth/get-session";
pub const REQUEST_RESET: &str = "/api/auth/request-password-reset";
pub const RESET: &str = "/api/auth/reset-password";
pub const CHANGE: &str = "/api/auth/change-password";
pub const EMAIL: &str = "siti@warungsiti.example";
pub const CODE: &str = "482913";
pub const PASSWORD: &str = "kopi-tubruk-pagi";
pub const WRONG_PASSWORD: &str = "not-the-password";
pub const NEW_PASSWORD: &str = "teh-manis-sore";
// A token the test knows, put in place of the random one, whose hash is all the database keeps.
pub const TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
pub const COOKIE_NAME: &str = "__Host-lumio_session";
pub const BUSINESS: &str = "Warung Bu Siti";
const POSTGRES_TAG: &str = "18.7";

// The pool is lazy, so only a readiness request tries to connect, and port 1 refuses it.
pub fn unreachable_database() -> Database {
    let url = "postgres://lumio_app@127.0.0.1:1/lumio".parse().unwrap();
    Database::new(db::pool(&url, NonZeroU32::MIN))
}

pub fn app(database: Database) -> Router {
    lumio_api::app(database, WebOrigin::parse(WEB_ORIGIN).unwrap())
}

pub struct Reply {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: Value,
}

pub async fn send(app: &Router, request: Request<Body>) -> Reply {
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    Reply {
        status,
        headers,
        body: serde_json::from_slice(&bytes).unwrap(),
    }
}

pub async fn post_json(app: &Router, path: &str, body: Value) -> Reply {
    let request = Request::post(path)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    send(app, request).await
}

// A signed-in POST: the cookie and the CSRF token are sent when given.
pub fn post_json_with(
    path: &str,
    cookie: Option<&str>,
    csrf: Option<&str>,
    body: &Value,
) -> Request<Body> {
    let mut builder = Request::post(path).header(header::CONTENT_TYPE, "application/json");
    if let Some(cookie) = cookie {
        builder = builder.header(header::COOKIE, cookie);
    }
    if let Some(csrf) = csrf {
        builder = builder.header("x-csrf-token", csrf);
    }
    builder.body(Body::from(body.to_string())).unwrap()
}

// Signs a business up through the API, as the owner of `email` with `PASSWORD`.
pub async fn sign_up(app: &Router, superuser: &mut PgConnection, email: &str) {
    assert_eq!(
        post_json(app, START, json!({"email": email})).await.status,
        StatusCode::OK
    );
    know_the_code(superuser, email, CODE).await;
    assert_ok(&post_json(app, CONFIRM, confirm_body(email, CODE)).await);
}

pub fn confirm_body(email: &str, code: &str) -> Value {
    json!({"email": email, "code": code, "password": PASSWORD, "businessName": BUSINESS})
}

// Sends the bodies to `CONFIRM` at the same time and returns the replies in the order of the bodies.
pub async fn confirm_all(app: &Router, bodies: Vec<Value>) -> Vec<Reply> {
    let tasks: Vec<_> = bodies
        .into_iter()
        .map(|body| {
            let app = app.clone();
            tokio::spawn(async move { post_json(&app, CONFIRM, body).await })
        })
        .collect();
    let mut replies = Vec::new();
    for task in tasks {
        replies.push(task.await.unwrap());
    }
    replies
}

pub fn assert_error(reply: &Reply, status: StatusCode, code: &str, field: &str) {
    assert_eq!(reply.status, status, "{}", reply.body);
    assert_eq!(reply.body["success"], false);
    assert_eq!(reply.body["errors"][0]["code"], code, "{}", reply.body);
    assert_eq!(reply.body["errors"][0]["field"], field, "{}", reply.body);
}

pub fn assert_ok(reply: &Reply) {
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert_eq!(reply.body["success"], true);
    assert_eq!(reply.body["result"], Value::Null);
}

// The code is random and only its hash is stored, so a test replaces the hash with the hash of a
// code it knows.
pub async fn know_the_code(superuser: &mut PgConnection, email: &str, code: &str) {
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

// Like `know_the_code`: only the hash of a reset token is stored, so a test replaces the hash of
// the tokens that match `filter`, a literal of the test, with the hash of a token it knows.
pub async fn know_the_token(superuser: &mut PgConnection, token: &str, filter: &str) -> u64 {
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "update reset_token set token_hash = sha256(convert_to($1, 'UTF8')) where {filter}"
    )))
    .bind(token)
    .execute(superuser)
    .await
    .unwrap()
    .rows_affected()
}

pub async fn scalar<T>(superuser: &mut PgConnection, sql: &str) -> T
where
    T: for<'r> sqlx::Decode<'r, sqlx::Postgres> + sqlx::Type<sqlx::Postgres> + Send + Unpin,
{
    sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_owned()))
        .fetch_one(superuser)
        .await
        .unwrap()
}

pub async fn run(superuser: &mut PgConnection, sql: &str) {
    sqlx::raw_sql(sqlx::AssertSqlSafe(sql.to_owned()))
        .execute(superuser)
        .await
        .unwrap();
}

// One container per test: each test gets a fresh schema, and the container is removed when its
// TestDb drops, which a static container shared by all tests never is.
pub struct TestDb {
    _container: ContainerAsync<GenericImage>,
    host: String,
    port: u16,
}

impl TestDb {
    pub async fn start() -> Self {
        let container = GenericImage::new("postgres", POSTGRES_TAG)
            .with_exposed_port(5432.tcp())
            // Once and on stderr: the image's temporary init server logs the same line on stdout.
            .with_wait_for(WaitFor::log(LogWaitStrategy::stderr(
                "database system is ready to accept connections",
            )))
            .with_env_var("POSTGRES_HOST_AUTH_METHOD", "trust")
            .with_env_var("POSTGRES_DB", "lumio")
            .start()
            .await
            .unwrap();
        let test_db = Self {
            host: container.get_host().await.unwrap().to_string(),
            port: container.get_host_port_ipv4(5432.tcp()).await.unwrap(),
            _container: container,
        };
        let mut superuser = test_db.connect("postgres").await;
        sqlx::raw_sql(include_str!("../../db/bootstrap.sql"))
            .execute(&mut superuser)
            .await
            .unwrap();
        db::migrate(&test_db.url("lumio_owner")).await.unwrap();
        test_db
    }

    fn connection_string(&self, role: &str) -> String {
        format!("postgres://{role}@{}:{}/lumio", self.host, self.port)
    }

    pub fn url(&self, role: &str) -> DatabaseUrl {
        self.connection_string(role).parse().unwrap()
    }

    pub async fn connect(&self, role: &str) -> PgConnection {
        PgConnection::connect(&self.connection_string(role))
            .await
            .unwrap()
    }

    pub fn app_pool(&self, max_connections: u32) -> PgPool {
        db::pool(
            &self.url("lumio_app"),
            NonZeroU32::new(max_connections).unwrap(),
        )
    }

    // Roomy enough that a test may hold several transactions at once.
    pub fn database(&self) -> Database {
        Database::new(self.app_pool(6))
    }
}

// What a client keeps after a sign-in: the cookie to send back and the CSRF token to repeat.
pub struct SignedIn {
    pub token: String,
    pub cookie: String,
    pub csrf: String,
    pub result: Value,
}

impl SignedIn {
    pub fn of(reply: &Reply) -> Self {
        let set_cookie = reply.headers[header::SET_COOKIE].to_str().unwrap();
        let (pair, _) = set_cookie.split_once(';').unwrap();
        let (_, token) = pair.split_once('=').unwrap();
        Self {
            token: token.to_owned(),
            cookie: pair.to_owned(),
            csrf: reply.body["result"]["csrfToken"]
                .as_str()
                .unwrap()
                .to_owned(),
            result: reply.body["result"].clone(),
        }
    }
}

pub fn request(
    method: Method,
    path: &str,
    cookie: Option<&str>,
    csrf: Option<&str>,
) -> Request<Body> {
    let mut builder = Request::builder().method(method).uri(path);
    if let Some(cookie) = cookie {
        builder = builder.header(header::COOKIE, cookie);
    }
    if let Some(csrf) = csrf {
        builder = builder.header("x-csrf-token", csrf);
    }
    builder.body(Body::empty()).unwrap()
}
