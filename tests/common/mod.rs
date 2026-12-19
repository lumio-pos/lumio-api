// Each test binary uses a part of this module.
#![allow(dead_code)]

pub mod device;
pub mod fixture;

use std::{
    io,
    net::{Ipv4Addr, SocketAddr},
    num::NonZeroU32,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU32, Ordering},
    },
    time::Duration,
};

use axum::{
    Json, Router,
    body::{Body, to_bytes},
    extract::{ConnectInfo, State},
    http::{HeaderMap, Method, Request, StatusCode, header},
    middleware,
};
use lumio_api::{
    MailFrom, MailTransport, PinIterations, ResendApiKey, WebOrigin,
    db::{self, Database, DatabaseUrl},
};
use serde_json::{Value, json};
use sqlx::{Connection, PgConnection, PgPool};
use testcontainers::{
    ContainerAsync, GenericImage, ImageExt,
    core::{IntoContainerPort, WaitFor, wait::LogWaitStrategy},
    runners::AsyncRunner,
};
use tokio::{net::TcpListener, sync::mpsc};
use tower::ServiceExt;
use tracing::subscriber::DefaultGuard;

// Test keys only: `tests/fixtures/device_keys/README.md`. The public keys are SPKI DER in base64.
pub const DEVICE_KEY_A: &str = include_str!("../fixtures/device_keys/device_a.spki.b64");
pub const DEVICE_KEY_B: &str = include_str!("../fixtures/device_keys/device_b.spki.b64");
pub fn key_der(spki_base64: &str) -> Vec<u8> {
    use base64::{Engine, engine::general_purpose::STANDARD};
    STANDARD.decode(spki_base64.trim()).unwrap()
}
pub const WEB_ORIGIN: &str = "https://app.lumio.test";
pub const START: &str = "/api/auth/sign-up/email";
pub const CONFIRM: &str = "/api/auth/verify-email";
pub const SIGN_IN: &str = "/api/auth/sign-in/email";
pub const GET_SESSION: &str = "/api/auth/get-session";
pub const SIGN_OUT: &str = "/api/auth/sign-out";
pub const APP_SIGN_IN: &str = "/api/auth/app/sign-in";
pub const REFRESH: &str = "/api/auth/refresh-token";
pub const ENROL_DEVICE: &str = "/api/devices/enrol";
pub const REFRESH_DEVICE: &str = "/api/devices/refresh";
pub const REQUEST_RESET: &str = "/api/auth/request-password-reset";
pub const RESET: &str = "/api/auth/reset-password";
pub const ACCEPT_INVITATION: &str = "/api/invitations/accept";
pub const CHANGE: &str = "/api/auth/change-password";
pub const SUBSCRIPTION_STATUS: &str = "/api/subscription/status";
pub const EMAIL: &str = "siti@warungsiti.example";
pub const PASSWORD: &str = "kopi-tubruk-pagi";
pub const WRONG_PASSWORD: &str = "not-the-password";
pub const NEW_PASSWORD: &str = "teh-manis-sore";
pub const COOKIE_NAME: &str = "__Host-lumio_session";
pub const BUSINESS: &str = "Warung Bu Siti";
pub const API_KEY: &str = "re_test_key_0123456789";
pub const SENDER: &str = "Lumio <no-reply@lumio.test>";
// Far below the default of 100,000, which would slow every test that sets a PIN.
pub const PIN_ITERATIONS: u32 = 1000;
const POSTGRES_TAG: &str = "18.7";

// The pool is lazy, so only a readiness request tries to connect, and port 1 refuses it.
pub fn unreachable_database() -> Database {
    let url = "postgres://lumio_app@127.0.0.1:1/lumio".parse().unwrap();
    Database::new(db::pool(&url, NonZeroU32::MIN))
}

// A request that comes from a socket has a peer address, and the rate limiter keys on it. A test
// request has none, so unless it names one with `from_peer`, each request gets a new address in
// 10.0.0.0/8. No test is then rate limited by accident, whatever number of requests it sends, and
// the limiter itself has no switch that could turn it off.
static NEXT_PEER: AtomicU32 = AtomicU32::new(1);

async fn assign_peer(mut request: Request<Body>) -> Request<Body> {
    if request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .is_none()
    {
        let n = NEXT_PEER.fetch_add(1, Ordering::Relaxed) & 0x00ff_ffff;
        let address = Ipv4Addr::from(0x0a00_0000 | n);
        request
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::from((address, 50000))));
    }
    request
}

// Names the peer address of a request, as the server does for a request on a socket.
pub fn from_peer(mut request: Request<Body>, peer: &str) -> Request<Body> {
    let peer: SocketAddr = peer.parse().unwrap();
    request.extensions_mut().insert(ConnectInfo(peer));
    request
}

// A client of the test's own needs the crypto provider that `MailTransport::resend` installs.
pub fn http_client() -> reqwest::Client {
    lumio_api::install_crypto_provider();
    reqwest::Client::new()
}

fn app_with_pin_iterations(
    database: Database,
    transport: MailTransport,
    pin_iterations: u32,
) -> Router {
    lumio_api::app(
        database,
        WebOrigin::parse(WEB_ORIGIN).unwrap(),
        transport,
        PinIterations::new(pin_iterations).unwrap(),
    )
    .layer(middleware::map_request(assign_peer))
}

pub fn app_with_transport(database: Database, transport: MailTransport) -> Router {
    app_with_pin_iterations(database, transport, PIN_ITERATIONS)
}

// For a test that needs a PIN set to take long: `pin_iterations` is the PBKDF2 count.
pub fn app_with_slow_pins(database: Database, pin_iterations: u32) -> Router {
    app_with_pin_iterations(database, MailTransport::log(), pin_iterations)
}

// The log transport: for tests that do not read the emails.
pub fn app(database: Database) -> Router {
    app_with_transport(database, MailTransport::log())
}

// What the stand-in for Resend got: the bearer header and the JSON body.
pub struct Received {
    pub authorization: String,
    pub body: Value,
}

#[derive(Clone)]
struct StandIn {
    status: StatusCode,
    delay: Duration,
    received: mpsc::UnboundedSender<Received>,
}

async fn resend_endpoint(
    State(stand_in): State<StandIn>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> StatusCode {
    let authorization = headers[header::AUTHORIZATION].to_str().unwrap().to_owned();
    stand_in
        .received
        .send(Received {
            authorization,
            body,
        })
        .unwrap();
    tokio::time::sleep(stand_in.delay).await;
    stand_in.status
}

// A server on a loopback port that answers like Resend's `POST /emails`, so no test reaches the
// internet. Returns its URL and the requests it gets.
pub async fn stand_in(
    status: StatusCode,
    delay: Duration,
) -> (String, mpsc::UnboundedReceiver<Received>) {
    let (received, requests) = mpsc::unbounded_channel();
    let router = Router::new().fallback(resend_endpoint).with_state(StandIn {
        status,
        delay,
        received,
    });
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/emails", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await });
    (url, requests)
}

pub fn resend_to(endpoint: &str) -> MailTransport {
    MailTransport::resend(
        endpoint,
        ResendApiKey::parse(API_KEY.to_owned()).unwrap(),
        MailFrom::parse(SENDER).unwrap(),
    )
    .unwrap()
}

// For tests that read the emails: the app sends through the real Resend transport to a stand-in on
// loopback, and every email it sends arrives in the inbox, as the text Resend would get.
pub async fn app_with_inbox(database: Database) -> (Router, Inbox) {
    let (endpoint, requests) = stand_in(StatusCode::OK, Duration::ZERO).await;
    (
        app_with_transport(database, resend_to(&endpoint)),
        Inbox(requests),
    )
}

// Mail is sent in a task after the answer, so a mail may arrive a moment later and a missing one
// can only be seen by waiting.
const MAIL_WAIT: Duration = Duration::from_secs(10);
const NO_MAIL_WAIT: Duration = Duration::from_millis(300);

// The 6 digits of a sign-up code email.
pub fn code_in(text: &str) -> String {
    text.split(|c: char| !c.is_ascii_digit())
        .find(|run| run.len() == 6)
        .expect("no code in the email")
        .to_owned()
}

// The link line of a reset or an invitation email.
pub fn link_in(text: &str) -> String {
    text.lines()
        .find(|line| line.contains("token="))
        .expect("no link in the email")
        .to_owned()
}

pub struct Mail {
    pub subject: String,
    pub text: String,
}

pub struct Inbox(mpsc::UnboundedReceiver<Received>);

impl Inbox {
    pub async fn mail(&mut self) -> Mail {
        let received = tokio::time::timeout(MAIL_WAIT, self.0.recv())
            .await
            .expect("no email arrived")
            .unwrap();
        Mail {
            subject: received.body["subject"].as_str().unwrap().to_owned(),
            text: received.body["text"].as_str().unwrap().to_owned(),
        }
    }

    // The code of the next email, which must be a sign-up code.
    pub async fn code(&mut self) -> String {
        let mail = self.mail().await;
        assert_eq!(mail.subject, "Your Lumio sign-up code");
        code_in(&mail.text)
    }

    // The link and the token of the next email, which must be a reset link.
    pub async fn reset_link(&mut self) -> (String, String) {
        let mail = self.mail().await;
        assert_eq!(mail.subject, "Reset your Lumio password");
        let link = link_in(&mail.text);
        let token = link.split_once("token=").unwrap().1.to_owned();
        (link, token)
    }

    pub async fn token(&mut self) -> String {
        self.reset_link().await.1
    }

    // The link and the token of the next email, which must be an invitation.
    pub async fn invitation_link(&mut self) -> (String, String) {
        let mail = self.mail().await;
        assert_eq!(mail.subject, "You are invited to Lumio");
        let link = link_in(&mail.text);
        let token = link.split_once("#token=").unwrap().1.to_owned();
        (link, token)
    }

    pub async fn assert_empty(&mut self) {
        if let Ok(received) = tokio::time::timeout(NO_MAIL_WAIT, self.0.recv()).await {
            panic!(
                "an email arrived: {}",
                received.unwrap().body["subject"].as_str().unwrap()
            );
        }
    }
}

#[derive(Clone, Default)]
pub struct Logs(Arc<Mutex<Vec<u8>>>);

impl Logs {
    pub fn text(&self) -> String {
        String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
    }

    pub fn mails(&self, kind: &str) -> usize {
        self.text().matches(&format!(r#""kind":"{kind}""#)).count()
    }
}

impl io::Write for Logs {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

// Every log line of the test, at every level, until the guard drops.
pub fn capture_logs() -> (Logs, DefaultGuard) {
    let logs = Logs::default();
    let writer = logs.clone();
    let subscriber = tracing_subscriber::fmt()
        .json()
        .with_max_level(tracing::Level::TRACE)
        .with_writer(move || writer.clone())
        .finish();
    (logs, tracing::subscriber::set_default(subscriber))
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
pub async fn sign_up(app: &Router, inbox: &mut Inbox, email: &str) {
    assert_eq!(
        post_json(app, START, json!({"email": email})).await.status,
        StatusCode::OK
    );
    let code = inbox.code().await;
    assert_ok(&post_json(app, CONFIRM, confirm_body(email, &code)).await);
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

// A request that carries this value in the `Authorization` header and nothing else.
pub fn authorization(method: Method, path: &str, value: &str) -> Request<Body> {
    Request::builder()
        .method(method)
        .uri(path)
        .header(header::AUTHORIZATION, value)
        .body(Body::empty())
        .unwrap()
}

// A request that carries an app access token in the `Authorization` header and nothing else.
pub fn bearer(method: Method, path: &str, token: &str) -> Request<Body> {
    authorization(method, path, &format!("Bearer {token}"))
}

pub fn is_token(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub fn assert_not_signed_in(reply: &Reply) {
    assert_error(reply, StatusCode::UNAUTHORIZED, "E-110006", "_root");
}

pub fn assert_sign_in_refused(reply: &Reply) {
    assert_error(reply, StatusCode::UNAUTHORIZED, "E-110005", "_root");
}
