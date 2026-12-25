// Each test binary uses a part of this module.
#![allow(dead_code)]

pub mod blob;
pub mod device;
pub mod fcm;
pub mod fixture;
pub mod platform;
pub mod platform_shop;
pub mod stock;
pub mod sync;
pub mod till;
pub mod turnstile;

use std::{
    cell::RefCell,
    io::{self, Write as _},
    net::{Ipv4Addr, SocketAddr},
    num::NonZeroU32,
    sync::{
        Arc, Mutex, Once,
        atomic::{AtomicU32, Ordering},
    },
    time::{Duration, Instant},
};

use axum::{
    Json, Router,
    body::{Body, to_bytes},
    extract::{ConnectInfo, State},
    http::{HeaderMap, Method, Request, StatusCode, header},
    middleware,
};
use lumio_api::{
    AppParts, BankAccount, BillingConfig, JobOutcome, JobReport, MailFrom, MailTransport,
    MinVersions, PhotoStorage, PinIterations, PlanPrices, ResendApiKey, WebOrigin,
    db::{self, Database, DatabaseUrl},
};
use serde_json::{Value, json};
use sqlx::{Connection, PgConnection, PgPool};
use testcontainers::{
    ContainerAsync, GenericImage, ImageExt,
    core::{IntoContainerPort, WaitFor, wait::LogWaitStrategy},
    runners::AsyncRunner,
};
use tokio::{
    net::TcpListener,
    sync::{OnceCell, mpsc, oneshot},
};
use tower::ServiceExt;
use tracing_subscriber::{Layer, filter::dynamic_filter_fn, layer::SubscriberExt};

// Test keys only: `tests/fixtures/device_keys/README.md`. The public keys are SPKI DER in base64.
pub const DEVICE_KEY_A: &str = include_str!("../fixtures/device_keys/device_a.spki.b64");
pub const DEVICE_KEY_B: &str = include_str!("../fixtures/device_keys/device_b.spki.b64");
pub fn key_der(spki_base64: &str) -> Vec<u8> {
    use base64::{Engine, engine::general_purpose::STANDARD};
    STANDARD.decode(spki_base64.trim()).unwrap()
}
// What the deletion of a lapsed tenant leaves alone: Lumio's own records of what it sold and did.
pub const KEPT_TABLES: [&str; 3] = ["invoice", "invoice_line", "platform_audit"];
pub const WEB_ORIGIN: &str = "https://app.lumio.test";
pub const START: &str = "/auth/sign-up/email";
pub const CONFIRM: &str = "/auth/verify-email";
pub const SIGN_IN: &str = "/auth/sign-in/email";
pub const GET_SESSION: &str = "/auth/get-session";
pub const SIGN_OUT: &str = "/auth/sign-out";
pub const APP_SIGN_IN: &str = "/auth/app/sign-in";
pub const REFRESH: &str = "/auth/refresh-token";
pub const ENROL_DEVICE: &str = "/devices/enrol";
pub const REFRESH_DEVICE: &str = "/devices/refresh";
pub const REQUEST_RESET: &str = "/auth/request-password-reset";
pub const RESET: &str = "/auth/reset-password";
pub const ACCEPT_INVITATION: &str = "/invitations/accept";
pub const CHANGE: &str = "/auth/change-password";
pub const BROWSER_ERRORS: &str = "/browser-errors";
pub const SUBSCRIPTION_STATUS: &str = "/subscription/status";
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
// Made-up plan prices and bank details: no test holds a real price or a real account.
pub const PLAN_MONTHLY_PER_OUTLET: i64 = 10_000;
pub const PLAN_YEARLY_PER_OUTLET: i64 = 100_000;
pub const BANK_NAME: &str = "Bank Uji";
pub const BANK_ACCOUNT_NUMBER: &str = "000-000-0000";
pub const BANK_ACCOUNT_HOLDER: &str = "PT Uji Lumio";

// The SQL of `instant` plus `interval`, on the calendar of WIB.
pub fn in_wib(instant: &str, interval: &str) -> String {
    format!(
        "(({instant}) at time zone 'Asia/Jakarta' + interval '{interval}') at time zone 'Asia/Jakarta'"
    )
}

pub fn billing() -> BillingConfig {
    BillingConfig {
        prices: PlanPrices::new(PLAN_MONTHLY_PER_OUTLET, PLAN_YEARLY_PER_OUTLET).unwrap(),
        bank: BankAccount::new(BANK_NAME, BANK_ACCOUNT_NUMBER, BANK_ACCOUNT_HOLDER).unwrap(),
    }
}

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

// What a test does not name itself: the log transport, no photo storage, and a console whose
// database refuses every connection.
pub fn app_parts(database: Database) -> AppParts {
    let operator = "postgres://lumio_operator@127.0.0.1:1/lumio"
        .parse()
        .unwrap();
    AppParts {
        database,
        web_origin: WebOrigin::parse(WEB_ORIGIN).unwrap(),
        mail: MailTransport::log(),
        turnstile: None,
        pin_iterations: PinIterations::new(PIN_ITERATIONS).unwrap(),
        min_versions: MinVersions::default(),
        photos: None,
        billing: billing(),
        console: Some(platform::console(platform::operator_database(&operator))),
    }
}

pub fn app_of(parts: AppParts) -> Router {
    lumio_api::app(parts).layer(middleware::map_request(assign_peer))
}

pub fn app_with_transport(database: Database, mail: MailTransport) -> Router {
    app_of(AppParts {
        mail,
        ..app_parts(database)
    })
}

// For a test of the item photos: the app stores them in `photos`, which a test points at a
// stand-in of the blob container.
pub fn app_with_photos(database: Database, photos: PhotoStorage) -> Router {
    app_of(AppParts {
        photos: Some(photos),
        ..app_parts(database)
    })
}

// For a test that needs a PIN set to take long: `pin_iterations` is the PBKDF2 count.
pub fn app_with_slow_pins(database: Database, pin_iterations: u32) -> Router {
    app_of(AppParts {
        pin_iterations: PinIterations::new(pin_iterations).unwrap(),
        ..app_parts(database)
    })
}

// For a test of `updateRequired`.
pub fn app_with_min_versions(database: Database, min_versions: MinVersions) -> Router {
    app_of(AppParts {
        min_versions,
        ..app_parts(database)
    })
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
    // As Resend does (https://resend.com/docs/api-reference/introduction).
    if !headers.contains_key(header::USER_AGENT) {
        return StatusCode::FORBIDDEN;
    }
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
    app_with_inbox_of(app_parts(database)).await
}

// As `app_with_inbox`, for a test that sets other parts of the app too.
pub async fn app_with_inbox_of(parts: AppParts) -> (Router, Inbox) {
    let (endpoint, requests) = stand_in(StatusCode::OK, Duration::ZERO).await;
    let app = app_of(AppParts {
        mail: resend_to(&endpoint),
        ..parts
    });
    (app, Inbox(requests))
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
    pub to: String,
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
            to: received.body["to"][0].as_str().unwrap().to_owned(),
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

thread_local! {
    // The capture of the test running on this thread, if any.
    static CAPTURE: RefCell<Option<Logs>> = const { RefCell::new(None) };
}

// Only `capture_logs` can make one, so a test cannot end another capture by mistake.
pub struct CaptureGuard(());

impl Drop for CaptureGuard {
    fn drop(&mut self) {
        // `try_with`: a log line at thread exit must not abort the whole test binary.
        let _ = CAPTURE.try_with(|capture| capture.borrow_mut().take());
    }
}

struct ThreadWriter;

impl io::Write for ThreadWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        CAPTURE
            .try_with(|capture| match capture.borrow_mut().as_mut() {
                Some(logs) => io::Write::write(logs, bytes),
                None => Ok(bytes.len()),
            })
            .unwrap_or(Ok(bytes.len()))
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

// Every log line of the test, at every level, until the guard drops.
//
// One global subscriber serves the whole test binary and routes each event to the capture of the
// thread that emitted it. A subscriber per test (`set_default`) is not enough: tracing caches per
// callsite whether it is enabled, and a callsite first reached on a thread with no subscriber is
// cached as never, which hides its events from every later capture. The dynamic filter keeps the
// callsite interest at "sometimes", so it is asked again for each event, and it leaves threads
// with no capture unformatted.
pub fn capture_logs() -> (Logs, CaptureGuard) {
    static INSTALL: Once = Once::new();
    INSTALL.call_once(|| {
        let layer = tracing_subscriber::fmt::layer()
            .json()
            .with_writer(|| ThreadWriter)
            .with_filter(dynamic_filter_fn(|_, _| {
                CAPTURE
                    .try_with(|capture| capture.borrow().is_some())
                    .unwrap_or(false)
            }));
        tracing::subscriber::set_global_default(tracing_subscriber::registry().with(layer))
            .unwrap();
        // A callsite reached on another thread between building the dispatcher and storing it as
        // the global default was cached as never. Rebuilding clears that.
        tracing::callsite::rebuild_interest_cache();
    });
    let logs = Logs::default();
    CAPTURE.with(|capture| {
        let earlier = capture.borrow_mut().replace(logs.clone());
        assert!(earlier.is_none(), "one log capture per test");
    });
    (logs, CaptureGuard(()))
}

// A digit secret counts only as a whole token, so digits inside a timing or a timestamp do not
// match.
pub fn holds_token(text: &str, secret: &str) -> bool {
    let edge = |c: Option<char>| c.is_none_or(|c| !c.is_ascii_alphanumeric() && c != '.');
    text.match_indices(secret).any(|(at, _)| {
        edge(text[..at].chars().next_back()) && edge(text[at + secret.len()..].chars().next())
    })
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

// 403 `E-110011`: the role of the caller lacks the permission.
pub fn denied(reply: &Reply) {
    assert_error(reply, StatusCode::FORBIDDEN, "E-110011", "_root");
}

// 403 `E-180002`: the outlet is outside the outlets the caller works in.
pub fn out_of_scope(reply: &Reply) {
    assert_error(reply, StatusCode::FORBIDDEN, "E-180002", "_root");
}

// 400 `E-100005`: the body breaks a rule of the field.
pub fn bad_body(reply: &Reply, field: &str) {
    assert_error(reply, StatusCode::BAD_REQUEST, "E-100005", field);
}

// 400 `E-100008` on the parameter: a query or path parameter is refused.
pub fn query_refused(reply: &Reply, field: &str) {
    assert_error(reply, StatusCode::BAD_REQUEST, "E-100008", field);
}

// 400 `E-100008`: a query parameter is refused.
pub fn invalid_query(reply: &Reply) {
    assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{}", reply.body);
    assert_eq!(
        reply.body["errors"][0]["code"], "E-100008",
        "{}",
        reply.body
    );
}

// 409 `E-100009`: the id is taken by another request.
pub fn id_conflict(reply: &Reply) {
    assert_error(reply, StatusCode::CONFLICT, "E-100009", "_root");
}

pub fn assert_ok(reply: &Reply) {
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert_eq!(reply.body["success"], true);
    assert_eq!(reply.body["result"], Value::Null);
}

// How a job run ended: the rows it changed, or why it did not.
pub fn outcome(report: JobReport) -> Result<i64, String> {
    match report.outcome {
        JobOutcome::Done { rows } => Ok(rows),
        JobOutcome::Skipped => Err("skipped".to_owned()),
        JobOutcome::Failed(error) => Err(error.to_string()),
    }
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

// Returns once `count` statements on this database wait for a lock. The API ends a statement after
// 5 seconds, so it gives up before that.
pub async fn until_waiting(superuser: &mut PgConnection, count: i64) {
    let waiting = "select count(*) from pg_stat_activity
         where wait_event_type = 'Lock' and datname = current_database()";
    let deadline = Instant::now() + Duration::from_secs(4);
    while scalar::<i64>(superuser, waiting).await < count {
        assert!(
            Instant::now() < deadline,
            "{count} statements do not wait for a lock"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

// One PostgreSQL server for the whole run of the `it` binary, started by the first test that needs
// it. Each test copies the migrated template into a database of its own, so it sees a fresh schema
// and no other test's rows, and drops it when it ends.
//
// A static is never dropped, so the container has to end another way, also when the test process
// is killed. The process keeps one session named `LEASE` open for its whole life. A loop in the
// container checks for it every second and stops PostgreSQL after two checks without it, so one
// missed check does not stop it. A check that cannot connect, for example when every slot is
// taken, counts as neither held nor gone. A longer interval could miss the lease of a binary that
// ends within it, and the container would then wait the 120 s meant for a process that never
// connects. Docker removes the stopped container with its volume. `timeout` stops the server
// after `SERVER_LIFETIME_SECONDS` if the process hangs with its session open. That is as long as
// the CI job may run, because the one server serves every test.
const LEASE: &str = "lumio_test_lease";
const SERVER_LIFETIME_SECONDS: &str = "1800";
const WATCH_LEASE: &str = r#"
docker-entrypoint.sh postgres "$@" &
server=$!
limit=120 idle=0
while kill -0 $server 2>/dev/null; do
    sleep 1
    if held=$(psql -U postgres -Atc "select exists (select from pg_stat_activity where application_name = '$LEASE')" 2>/dev/null); then
        if [ "$held" = t ]; then limit=2 idle=0; else idle=$((idle + 1)); fi
    elif [ $limit = 120 ]; then
        idle=$((idle + 1))
    fi
    if [ $idle -ge $limit ]; then break; fi
done
kill -INT $server 2>/dev/null
wait $server
"#;
// Docker's default 64 MiB of `/dev/shm` is too small for the dynamic shared memory of many sessions.
const SHM_BYTES: u64 = 256 * 1024 * 1024;
const TEMPLATE: &str = "lumio_template";

struct Server {
    host: String,
    port: u16,
    // Takes the name of each database whose test has ended, for the lease thread to drop.
    ended: mpsc::UnboundedSender<String>,
    // Held so the handle is never dropped, which would remove the container.
    _container: ContainerAsync<GenericImage>,
}

static SERVER: OnceCell<Server> = OnceCell::const_new();
static NEXT_DATABASE: AtomicU32 = AtomicU32::new(1);

impl Server {
    async fn start() -> Self {
        let container = GenericImage::new("postgres", POSTGRES_TAG)
            .with_entrypoint("timeout")
            .with_exposed_port(5432.tcp())
            // Once and on stderr: the image's temporary init server logs the same line on stdout.
            .with_wait_for(WaitFor::log(LogWaitStrategy::stderr(
                "database system is ready to accept connections",
            )))
            // The server is a throwaway: `fsync` is off because nothing in it must survive a crash,
            // and `shared_buffers` is below the default 128 MB to keep memory low. 200 connections
            // cover the tests of the run at once: each opens a pool of up to 6 and up to 3 single
            // connections. INT is PostgreSQL's fast shutdown: the default TERM waits for every
            // client to leave.
            .with_cmd(
                [
                    "--signal=INT",
                    "--kill-after=10",
                    SERVER_LIFETIME_SECONDS,
                    "bash",
                    "-c",
                    WATCH_LEASE,
                    "lumio-postgres",
                    "-c",
                    "fsync=off",
                    "-c",
                    "max_connections=200",
                    "-c",
                    "shared_buffers=64MB",
                ]
                .map(str::to_owned),
            )
            .with_env_var("POSTGRES_HOST_AUTH_METHOD", "trust")
            .with_env_var("LEASE", LEASE)
            .with_shm_size(SHM_BYTES)
            .with_host_config_modifier(|host_config| host_config.auto_remove = Some(true))
            .start()
            .await
            .unwrap();
        let (ended, names) = mpsc::unbounded_channel();
        let server = Self {
            host: container.get_host().await.unwrap().to_string(),
            port: container.get_host_port_ipv4(5432.tcp()).await.unwrap(),
            ended,
            _container: container,
        };
        server.take_lease(names).await;
        server.prepare_template().await;
        server
    }

    // The session lives on a thread and runtime of its own: one made on a test's runtime would die
    // with that test. The same session drops each database whose test has ended, so a drop never
    // waits on a test's thread and cannot fail a test.
    async fn take_lease(&self, mut ended: mpsc::UnboundedReceiver<String>) {
        let url = format!(
            "{}?application_name={LEASE}",
            self.connection_string("postgres", "postgres")
        );
        let (taken, wait) = oneshot::channel();
        std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async {
                let mut lease = PgConnection::connect(&url).await.unwrap();
                taken.send(()).unwrap();
                // The sender sits in a static, so the loop ends only with the process.
                while let Some(name) = ended.recv().await {
                    // `force` ends the sessions that the pools of the test have not closed yet.
                    let sql = format!("drop database {name} with (force)");
                    let dropped = sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
                        .execute(&mut lease)
                        .await;
                    // A failed drop is reported and the loop goes on, because a panic would end the
                    // lease and stop the server under every other test. Not `eprintln!`: this thread
                    // inherits the output capture of the test that started it.
                    if let Err(error) = dropped {
                        writeln!(io::stderr(), "{name} was not dropped: {error}").unwrap();
                    }
                }
            });
        });
        wait.await.unwrap();
    }

    fn connection_string(&self, role: &str, database: &str) -> String {
        format!("postgres://{role}@{}:{}/{database}", self.host, self.port)
    }

    async fn connect(&self, role: &str, database: &str) -> PgConnection {
        PgConnection::connect(&self.connection_string(role, database))
            .await
            .unwrap()
    }

    // `create database ... template` fails while any session is connected to the template, so
    // every connection to it is closed.
    async fn prepare_template(&self) {
        let mut maintenance = self.connect("postgres", "postgres").await;
        run(&mut maintenance, &format!("create database {TEMPLATE}")).await;
        let mut superuser = self.connect("postgres", TEMPLATE).await;
        bootstrap(&mut superuser).await;
        superuser.close().await.unwrap();
        let owner = self.connection_string("lumio_owner", TEMPLATE);
        db::migrate(&owner.parse().unwrap()).await.unwrap();
        maintenance.close().await.unwrap();
    }
}

// The roles and grants of `db/bootstrap.sql`. A database copied from the template keeps the
// grants inside it but not those on the database itself, so each copy runs the file again.
async fn bootstrap(superuser: &mut PgConnection) {
    sqlx::raw_sql(include_str!("../../db/bootstrap.sql"))
        .execute(superuser)
        .await
        .unwrap();
}

pub struct TestDb {
    server: &'static Server,
    name: String,
}

// The database is dropped when its test ends, so a whole run does not keep hundreds of them.
impl Drop for TestDb {
    fn drop(&mut self) {
        if self.server.ended.send(self.name.clone()).is_err() {
            eprintln!("{} was not dropped: the lease is gone", self.name);
        }
    }
}

impl TestDb {
    pub async fn start() -> Self {
        Self::create(&format!(" template {TEMPLATE}")).await
    }

    // A database that stops at the migration `version`, for a test of what a later one does to
    // the rows that exist.
    pub async fn migrated_to(version: i64) -> Self {
        let test_db = Self::create("").await;
        let mut owner = test_db.connect("lumio_owner").await;
        sqlx::migrate!().run_to(version, &mut owner).await.unwrap();
        owner.close().await.unwrap();
        test_db
    }

    async fn create(options: &str) -> Self {
        let server = SERVER.get_or_init(Server::start).await;
        let name = format!(
            "lumio_test_{}",
            NEXT_DATABASE.fetch_add(1, Ordering::Relaxed)
        );
        let mut maintenance = server.connect("postgres", "postgres").await;
        run(
            &mut maintenance,
            &format!("create database {name}{options}"),
        )
        .await;
        maintenance.close().await.unwrap();
        let test_db = Self { server, name };
        let mut superuser = test_db.connect("postgres").await;
        bootstrap(&mut superuser).await;
        superuser.close().await.unwrap();
        test_db
    }

    // The deletion of a lapsed tenant is due 12 months and 168 hours after the end of a trial, and
    // the dates of a subscription cannot be before 2026-01-01, so no row can be due before
    // 2027-01-08. A test that needs a tenant that is due now lifts that floor, in its own database.
    pub async fn lift_subscription_date_floor(&self) {
        let mut superuser = self.connect("postgres").await;
        run(
            &mut superuser,
            "alter table subscription drop constraint subscription_time_range_check",
        )
        .await;
    }

    pub fn url(&self, role: &str) -> DatabaseUrl {
        self.url_text(role).parse().unwrap()
    }

    // The same URL as text, for a program that reads it from its environment.
    pub fn url_text(&self, role: &str) -> String {
        self.server.connection_string(role, &self.name)
    }

    pub async fn connect(&self, role: &str) -> PgConnection {
        self.server.connect(role, &self.name).await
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
