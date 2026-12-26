use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode, header},
};
use serde_json::{Value, json};

use crate::common::{
    self, ACCEPT_INVITATION, APP_SIGN_IN, BROWSER_ERRORS, CHANGE, CONFIRM, EMAIL, ENROL_DEVICE,
    Inbox, REFRESH, REFRESH_DEVICE, REQUEST_RESET, RESET, Reply, SIGN_IN, START, TestDb, app,
    app_with_inbox, assert_error, assert_ok, from_peer, http_client,
    platform::{
        COMPLETE_SETUP, COMPLETE_SIGN_IN, CONFIRM_EMAIL_SIGN_IN, CONSOLE_HOST, PLATFORM_SIGN_IN,
        START_EMAIL_SIGN_IN, START_SETUP,
    },
    post_json, send, unreachable_database,
};

const SHOP: &str = "203.0.113.7:50000";
const OTHER_SHOP: &str = "203.0.113.8:50000";
const CADDY: &str = "127.0.0.1:50000";

// A body that every route turns away before it reaches the database, so these tests need none. Only
// the routes of the console look at the host.
fn post(path: &str, peer: &str, extra: &[(&str, &str)]) -> Request<Body> {
    let mut builder = Request::post(path)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::HOST, CONSOLE_HOST);
    for (name, value) in extra {
        builder = builder.header(*name, *value);
    }
    from_peer(builder.body(Body::from("{}")).unwrap(), peer)
}

async fn hit(app: &Router, path: &str, peer: &str) -> Reply {
    send(app, post(path, peer, &[])).await
}

async fn hit_times(app: &Router, path: &str, peer: &str, times: usize) {
    for n in 1..=times {
        let reply = hit(app, path, peer).await;
        assert_ne!(reply.status, StatusCode::TOO_MANY_REQUESTS, "request {n}");
    }
}

fn assert_rate_limited(reply: &Reply) {
    assert_error(reply, StatusCode::TOO_MANY_REQUESTS, "E-100007", "_root");
    let seconds = reply.body["meta"]["retryAfterSeconds"].as_u64().unwrap();
    assert!(seconds >= 1, "{}", reply.body);
    assert_eq!(
        reply.headers[header::RETRY_AFTER].to_str().unwrap(),
        seconds.to_string()
    );
    assert_eq!(reply.headers[header::CACHE_CONTROL], "no-store");
    assert!(reply.headers.contains_key("x-request-id"));
}

#[tokio::test]
async fn the_request_after_the_limit_gets_429_on_each_route() {
    let routes = [
        (START, 20),
        (CONFIRM, 20),
        (SIGN_IN, 60),
        (APP_SIGN_IN, 60),
        (REFRESH, 300),
        (REQUEST_RESET, 20),
        (RESET, 20),
        (CHANGE, 20),
        (ACCEPT_INVITATION, 20),
        (ENROL_DEVICE, 20),
        (REFRESH_DEVICE, 300),
        (BROWSER_ERRORS, 30),
        (PLATFORM_SIGN_IN, 60),
        (START_EMAIL_SIGN_IN, 60),
        (CONFIRM_EMAIL_SIGN_IN, 60),
        (COMPLETE_SIGN_IN, 60),
        (START_SETUP, 60),
        (COMPLETE_SETUP, 60),
    ];
    for (path, limit) in routes {
        let app = app(unreachable_database());
        hit_times(&app, path, SHOP, limit).await;
        assert_rate_limited(&hit(&app, path, SHOP).await);
    }
}

#[tokio::test]
async fn the_openapi_document_is_given_30_times_to_an_address() {
    let app = app(unreachable_database());
    let ask = async |peer: &str| {
        let request = Request::get("/openapi.json").body(Body::empty()).unwrap();
        send(&app, from_peer(request, peer)).await
    };
    for n in 1..=30 {
        assert_eq!(ask(SHOP).await.status, StatusCode::OK, "request {n}");
    }
    assert_rate_limited(&ask(SHOP).await);
    assert_eq!(ask(OTHER_SHOP).await.status, StatusCode::OK);
}

#[tokio::test]
async fn the_429_body_is_the_documented_example_with_the_wait() {
    let app = app(unreachable_database());
    hit_times(&app, SIGN_IN, SHOP, 60).await;
    let reply = hit(&app, SIGN_IN, SHOP).await;
    let document: Value = serde_json::from_str(&lumio_api::openapi_json()).unwrap();
    let mut example =
        document["components"]["responses"]["RateLimited"]["content"]["application/json"]["example"]
            .clone();
    example["meta"]["retryAfterSeconds"] = reply.body["meta"]["retryAfterSeconds"].clone();
    assert_eq!(reply.body, example);
}

#[tokio::test]
async fn routes_of_one_group_share_a_budget() {
    let app = app(unreachable_database());
    hit_times(&app, START, SHOP, 10).await;
    hit_times(&app, CONFIRM, SHOP, 10).await;
    assert_rate_limited(&hit(&app, START, SHOP).await);
    assert_rate_limited(&hit(&app, CONFIRM, SHOP).await);

    let app = common::app(unreachable_database());
    hit_times(&app, REQUEST_RESET, SHOP, 7).await;
    hit_times(&app, RESET, SHOP, 7).await;
    hit_times(&app, CHANGE, SHOP, 3).await;
    hit_times(&app, ACCEPT_INVITATION, SHOP, 3).await;
    assert_rate_limited(&hit(&app, REQUEST_RESET, SHOP).await);
    assert_rate_limited(&hit(&app, CHANGE, SHOP).await);
    assert_rate_limited(&hit(&app, ACCEPT_INVITATION, SHOP).await);

    let app = common::app(unreachable_database());
    let of_console = [
        START_SETUP,
        COMPLETE_SETUP,
        PLATFORM_SIGN_IN,
        START_EMAIL_SIGN_IN,
        CONFIRM_EMAIL_SIGN_IN,
        COMPLETE_SIGN_IN,
    ];
    for path in of_console {
        hit_times(&app, path, SHOP, 10).await;
    }
    for path in of_console {
        assert_rate_limited(&hit(&app, path, SHOP).await);
    }
}

#[tokio::test]
async fn the_app_sign_in_shares_the_sign_in_budget_and_the_refresh_has_its_own() {
    let app = app(unreachable_database());
    hit_times(&app, SIGN_IN, SHOP, 30).await;
    hit_times(&app, APP_SIGN_IN, SHOP, 30).await;
    assert_rate_limited(&hit(&app, SIGN_IN, SHOP).await);
    assert_rate_limited(&hit(&app, APP_SIGN_IN, SHOP).await);
    assert_ne!(
        hit(&app, REFRESH, SHOP).await.status,
        StatusCode::TOO_MANY_REQUESTS
    );
}

#[tokio::test]
async fn the_device_routes_have_budgets_of_their_own() {
    let app = app(unreachable_database());
    hit_times(&app, ENROL_DEVICE, SHOP, 20).await;
    assert_rate_limited(&hit(&app, ENROL_DEVICE, SHOP).await);
    for path in [REFRESH_DEVICE, REFRESH, SIGN_IN, START] {
        assert_ne!(
            hit(&app, path, SHOP).await.status,
            StatusCode::TOO_MANY_REQUESTS,
            "{path}"
        );
    }
}

#[tokio::test]
async fn another_address_and_another_group_are_not_limited() {
    let app = app(unreachable_database());
    hit_times(&app, SIGN_IN, SHOP, 60).await;
    assert_rate_limited(&hit(&app, SIGN_IN, SHOP).await);

    assert_ne!(
        hit(&app, SIGN_IN, OTHER_SHOP).await.status,
        StatusCode::TOO_MANY_REQUESTS
    );
    assert_ne!(
        hit(&app, START, SHOP).await.status,
        StatusCode::TOO_MANY_REQUESTS
    );
    assert_ne!(
        hit(&app, "/auth/get-session", SHOP).await.status,
        StatusCode::TOO_MANY_REQUESTS
    );
}

#[tokio::test]
async fn a_forwarded_header_from_a_public_peer_is_ignored() {
    let app = app(unreachable_database());
    for n in 1..=20 {
        let forwarded = format!("198.51.100.{n}");
        let reply = send(&app, post(START, SHOP, &[("x-forwarded-for", &forwarded)])).await;
        assert_ne!(reply.status, StatusCode::TOO_MANY_REQUESTS, "request {n}");
    }
    let reply = send(
        &app,
        post(START, SHOP, &[("x-forwarded-for", "198.51.100.99")]),
    )
    .await;
    assert_rate_limited(&reply);
}

#[tokio::test]
async fn behind_caddy_the_rightmost_forwarded_address_is_the_client() {
    let app = app(unreachable_database());
    for n in 1..=20 {
        // Whatever the client wrote to the left of Caddy's value does not choose the key.
        let forwarded = format!("198.51.100.{n}, 198.51.100.200");
        let reply = send(&app, post(START, CADDY, &[("x-forwarded-for", &forwarded)])).await;
        assert_ne!(reply.status, StatusCode::TOO_MANY_REQUESTS, "request {n}");
    }
    let spent = send(
        &app,
        post(
            START,
            CADDY,
            &[("x-forwarded-for", "9.9.9.9, 198.51.100.200")],
        ),
    );
    assert_rate_limited(&spent.await);

    let other = send(
        &app,
        post(START, CADDY, &[("x-forwarded-for", "198.51.100.201")]),
    )
    .await;
    assert_ne!(other.status, StatusCode::TOO_MANY_REQUESTS);
}

#[tokio::test]
async fn behind_caddy_a_missing_or_broken_header_falls_back_to_the_peer() {
    let app = app(unreachable_database());
    hit_times(&app, START, CADDY, 10).await;
    for _ in 0..10 {
        let reply = send(
            &app,
            post(START, CADDY, &[("x-forwarded-for", "not an address")]),
        )
        .await;
        assert_ne!(reply.status, StatusCode::TOO_MANY_REQUESTS);
    }
    assert_rate_limited(&hit(&app, START, CADDY).await);
}

#[tokio::test]
async fn the_limit_applies_before_the_body_is_read() {
    let app = app(unreachable_database());
    hit_times(&app, SIGN_IN, SHOP, 60).await;

    let not_json = from_peer(
        Request::post(SIGN_IN)
            .body(Body::from("not json at all"))
            .unwrap(),
        SHOP,
    );
    assert_rate_limited(&send(&app, not_json).await);
}

#[tokio::test]
async fn cross_site_and_non_post_requests_do_not_spend_the_budget() {
    let app = app(unreachable_database());
    for _ in 0..70 {
        let cross_site = post(SIGN_IN, SHOP, &[("origin", "https://evil.example")]);
        let reply = send(&app, cross_site).await;
        assert_error(&reply, StatusCode::FORBIDDEN, "E-110007", "_root");
        let get = from_peer(Request::get(SIGN_IN).body(Body::empty()).unwrap(), SHOP);
        let reply = send(&app, get).await;
        assert_eq!(reply.status, StatusCode::METHOD_NOT_ALLOWED);
    }
    hit_times(&app, SIGN_IN, SHOP, 60).await;
    assert_rate_limited(&hit(&app, SIGN_IN, SHOP).await);
}

#[tokio::test]
async fn the_addresses_of_one_ipv6_48_share_a_budget() {
    let app = app(unreachable_database());
    for n in 1..=20 {
        // Each request comes from another /64 of one /48.
        let peer = format!("[2001:db8:1:{n}::1]:50000");
        let reply = hit(&app, START, &peer).await;
        assert_ne!(reply.status, StatusCode::TOO_MANY_REQUESTS, "request {n}");
    }
    assert_rate_limited(&hit(&app, START, "[2001:db8:1:99::1]:50000").await);
    // Another /48 has its own budget.
    let other = hit(&app, START, "[2001:db8:2:1::1]:50000").await;
    assert_ne!(other.status, StatusCode::TOO_MANY_REQUESTS);
}

// The one test through a real socket: `serve` must hand the peer address to the limiter. The
// socket's peer is loopback, so the key is the forwarded address, as behind Caddy.
#[tokio::test]
async fn a_request_on_a_socket_is_limited_by_the_address_caddy_forwards() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}{START}", listener.local_addr().unwrap());
    let server = tokio::spawn(lumio_api::serve(
        listener,
        app(unreachable_database()),
        std::future::pending(),
        std::time::Duration::from_secs(1),
    ));
    let client = http_client();
    let post = |forwarded: &'static str| {
        client
            .post(&url)
            .header("x-forwarded-for", forwarded)
            .header(header::CONTENT_TYPE, "application/json")
            .body("{}")
            .send()
    };
    for _ in 0..20 {
        assert_eq!(post("198.51.100.1").await.unwrap().status(), 400);
    }
    let refused = post("198.51.100.1").await.unwrap();
    assert_eq!(refused.status(), 429);
    assert!(refused.headers().contains_key(header::RETRY_AFTER));
    assert_eq!(post("198.51.100.2").await.unwrap().status(), 400);
    server.abort();
}

struct Fixture {
    app: Router,
    inbox: Inbox,
    superuser: sqlx::PgConnection,
    _db: TestDb,
}

impl Fixture {
    async fn new() -> Self {
        let db = TestDb::start().await;
        let (app, inbox) = app_with_inbox(db.database()).await;
        let superuser = db.connect("postgres").await;
        Self {
            app,
            inbox,
            superuser,
            _db: db,
        }
    }

    async fn run(&mut self, sql: &str) {
        common::run(&mut self.superuser, sql).await;
    }

    // The per-account and per-address throttles of 2 minutes would answer first, so each request
    // here follows an aging of what the earlier one stored.
    async fn age(&mut self) {
        self.run("update pending_registration set created_at = created_at - interval '3 minutes'")
            .await;
        self.run("update reset_token set created_at = created_at - interval '3 minutes'")
            .await;
    }
}

#[tokio::test]
async fn the_fourth_start_for_one_address_in_an_hour_answers_the_same_and_does_nothing() {
    let mut f = Fixture::new().await;
    // Invalid addresses are not counted.
    for _ in 0..5 {
        let reply = post_json(&f.app, START, json!({"email": "not an email"})).await;
        assert_error(&reply, StatusCode::BAD_REQUEST, "E-110001", "email");
    }
    let mut accepted = Vec::new();
    for _ in 0..3 {
        let reply = post_json(&f.app, START, json!({"email": EMAIL})).await;
        assert_ok(&reply);
        accepted.push(reply.body);
        let code = f.inbox.code().await;
        assert_eq!(code.len(), 6);
        f.age().await;
    }
    let third_code_hash: String = common::scalar(
        &mut f.superuser,
        "select encode(code_hash, 'hex') from pending_registration",
    )
    .await;

    let fourth = post_json(&f.app, START, json!({"email": EMAIL})).await;
    assert_ok(&fourth);
    assert_eq!(fourth.body, accepted[0]);
    f.inbox.assert_empty().await;
    let still: String = common::scalar(
        &mut f.superuser,
        "select encode(code_hash, 'hex') from pending_registration",
    )
    .await;
    assert_eq!(still, third_code_hash, "the fourth start changed nothing");

    // Another address is unaffected.
    assert_ok(&post_json(&f.app, START, json!({"email": "budi@warungbudi.example"})).await);
    f.inbox.code().await;
}

#[tokio::test]
async fn a_start_that_fails_or_sends_nothing_does_not_spend_the_budget_of_the_address() {
    let mut f = Fixture::new().await;
    f.run("revoke execute on function identity_start_registration(text, text) from lumio_app")
        .await;
    for _ in 0..3 {
        let reply = post_json(&f.app, START, json!({"email": EMAIL})).await;
        assert!(reply.status.is_server_error(), "{}", reply.body);
    }
    f.run("grant execute on function identity_start_registration(text, text) to lumio_app")
        .await;

    // Three taps inside 2 minutes send one code.
    for _ in 0..3 {
        assert_ok(&post_json(&f.app, START, json!({"email": EMAIL})).await);
    }
    f.inbox.code().await;
    f.inbox.assert_empty().await;
    f.age().await;
    assert_ok(&post_json(&f.app, START, json!({"email": EMAIL})).await);
    f.inbox.code().await;
}

#[tokio::test]
async fn the_fourth_reset_request_for_one_address_in_15_minutes_leaves_the_third_link_working() {
    let mut f = Fixture::new().await;
    common::sign_up(&f.app, &mut f.inbox, EMAIL).await;
    let mut links = Vec::new();
    for _ in 0..3 {
        f.age().await;
        let reply = post_json(&f.app, REQUEST_RESET, json!({"email": EMAIL})).await;
        assert_ok(&reply);
        links.push(f.inbox.token().await);
    }
    f.age().await;
    let fourth = post_json(&f.app, REQUEST_RESET, json!({"email": EMAIL})).await;
    assert_ok(&fourth);
    f.inbox.assert_empty().await;
    let unknown = post_json(
        &f.app,
        REQUEST_RESET,
        json!({"email": "nobody@warungsiti.example"}),
    )
    .await;
    assert_eq!(fourth.body, unknown.body);

    let reset = post_json(
        &f.app,
        RESET,
        json!({"token": links[2], "password": common::NEW_PASSWORD}),
    )
    .await;
    assert_ok(&reset);
}

const PIN_PATH: &str = "/staff/0196a3f0-7b3c-7d2e-9c1a-000000000001/pin";
const PIN_BUDGET: usize = 60;

// A PUT with no session: the route answers 401 before it reads the body or reaches the database.
fn put(path: &str, peer: &str) -> Request<Body> {
    let request = Request::put(path)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(r#"{"pin": "482916"}"#))
        .unwrap();
    from_peer(request, peer)
}

#[tokio::test]
async fn the_pin_route_has_its_own_budget_of_put_requests_per_address() {
    let app = app(unreachable_database());
    // Neither a GET of the path nor a PUT of another path is counted or limited.
    let other_put = || put("/staff/0196a3f0-7b3c-7d2e-9c1a-000000000001", SHOP);
    let get = || from_peer(Request::get(PIN_PATH).body(Body::empty()).unwrap(), SHOP);
    for _ in 0..PIN_BUDGET + 10 {
        assert_eq!(
            send(&app, get()).await.status,
            StatusCode::METHOD_NOT_ALLOWED
        );
        assert_eq!(
            send(&app, other_put()).await.status,
            StatusCode::METHOD_NOT_ALLOWED
        );
    }

    for n in 1..=PIN_BUDGET {
        let reply = send(&app, put(PIN_PATH, SHOP)).await;
        assert_eq!(reply.status, StatusCode::UNAUTHORIZED, "request {n}");
    }
    assert_rate_limited(&send(&app, put(PIN_PATH, SHOP)).await);

    assert_eq!(
        send(&app, get()).await.status,
        StatusCode::METHOD_NOT_ALLOWED
    );
    assert_eq!(
        send(&app, other_put()).await.status,
        StatusCode::METHOD_NOT_ALLOWED
    );
    // Another address and another group are not affected.
    assert_eq!(
        send(&app, put(PIN_PATH, OTHER_SHOP)).await.status,
        StatusCode::UNAUTHORIZED
    );
    hit_times(&app, SIGN_IN, SHOP, 60).await;
}
