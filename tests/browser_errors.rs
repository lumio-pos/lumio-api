// `createBrowserError`. What reaches the log is in `browser_errors_logs.rs`, because log capture
// needs a test binary of its own.

use axum::{
    Router,
    body::{Body, Bytes},
    http::{Request, StatusCode, header},
};
use serde_json::{Value, json};

mod common;
use common::{
    COOKIE_NAME, EMAIL, Reply, WEB_ORIGIN, app, assert_error, assert_ok, bad_body,
    fixture::Fixture, from_peer, post_json, send, unreachable_database,
};

const PATH: &str = "/api/browser-errors";

fn report() -> Value {
    json!({
        "message": "TypeError: Cannot read properties of undefined (reading 'name')",
        "stack": null,
        "pagePath": "/items/new",
        "appVersion": "1.4.2",
        "occurredAt": "2026-12-21T09:30:00.000Z",
    })
}

fn with(field: &str, value: Value) -> Value {
    let mut body = report();
    body[field] = value;
    body
}

fn post_report(body: &Value, extra: &[(&str, &str)]) -> Request<Body> {
    let mut builder = Request::post(PATH).header(header::CONTENT_TYPE, "application/json");
    for (name, value) in extra {
        builder = builder.header(*name, *value);
    }
    builder.body(Body::from(body.to_string())).unwrap()
}

fn assert_rate_limited(reply: &Reply) {
    assert_error(reply, StatusCode::TOO_MANY_REQUESTS, "E-100007", "_root");
    assert!(reply.headers.contains_key(header::RETRY_AFTER));
}

fn assert_too_large(reply: &Reply) {
    assert_error(reply, StatusCode::PAYLOAD_TOO_LARGE, "E-100006", "_root");
}

#[tokio::test]
async fn a_report_with_no_cookie_answers_200_without_a_database() {
    let app = app(unreachable_database());
    assert_ok(&post_json(&app, PATH, report()).await);
    assert_ok(
        &post_json(
            &app,
            PATH,
            with("stack", json!("at f (https://x.test/a.js:1:2)")),
        )
        .await,
    );
}

#[tokio::test]
async fn a_post_from_another_site_is_refused_and_the_web_origin_passes() {
    let app = app(unreachable_database());
    let refuse = |reply: &Reply| assert_error(reply, StatusCode::FORBIDDEN, "E-110007", "_root");
    refuse(
        &send(
            &app,
            post_report(&report(), &[("origin", "https://evil.test")]),
        )
        .await,
    );
    refuse(
        &send(
            &app,
            post_report(&report(), &[("sec-fetch-site", "cross-site")]),
        )
        .await,
    );
    let own = [("origin", WEB_ORIGIN), ("sec-fetch-site", "same-origin")];
    assert_ok(&send(&app, post_report(&report(), &own)).await);
}

#[tokio::test]
async fn a_field_that_breaks_its_rule_is_refused_with_its_name() {
    let app = app(unreachable_database());
    let long_path = format!("/{}", "a".repeat(1000));
    for (field, value) in [
        ("message", json!("")),
        ("message", json!("a".repeat(1001))),
        ("message", json!("é".repeat(1001))),
        ("stack", json!("a".repeat(8001))),
        ("pagePath", json!("")),
        ("pagePath", json!("/items?search=teh")),
        ("pagePath", json!("/items#top")),
        ("pagePath", json!("items/new")),
        ("pagePath", json!("/items\nnew")),
        ("pagePath", json!(long_path)),
        ("appVersion", json!("")),
        ("appVersion", json!("v".repeat(65))),
        ("appVersion", json!("1.4.2\n")),
        ("occurredAt", json!("2026-12-21T16:30:00+07:00")),
        ("occurredAt", json!("2026-12-21")),
        ("occurredAt", json!("")),
    ] {
        let reply = post_json(&app, PATH, with(field, value.clone())).await;
        assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{field} {value}");
        bad_body(&reply, field);
    }
}

#[tokio::test]
async fn a_missing_field_a_wrong_type_and_a_wrong_content_type_are_refused() {
    let app = app(unreachable_database());
    for field in ["message", "pagePath", "appVersion", "occurredAt"] {
        let mut body = report();
        body.as_object_mut().unwrap().remove(field);
        let reply = post_json(&app, PATH, body).await;
        assert_error(&reply, StatusCode::BAD_REQUEST, "E-100005", "_root");
    }
    let reply = post_json(&app, PATH, with("message", json!(7))).await;
    assert_error(&reply, StatusCode::BAD_REQUEST, "E-100005", "_root");

    // `navigator.sendBeacon` with a string sends `text/plain`.
    let beacon = Request::post(PATH)
        .header(header::CONTENT_TYPE, "text/plain;charset=UTF-8")
        .body(Body::from(report().to_string()))
        .unwrap();
    assert_error(
        &send(&app, beacon).await,
        StatusCode::BAD_REQUEST,
        "E-100005",
        "_root",
    );
}

#[tokio::test]
async fn the_longest_report_in_characters_passes_whatever_its_bytes() {
    let app = app(unreachable_database());
    for letter in ["a", "é", "😀"] {
        let body = json!({
            "message": letter.repeat(1000),
            "stack": letter.repeat(8000),
            "pagePath": format!("/{}", letter.repeat(999)),
            "appVersion": letter.repeat(64),
            "occurredAt": "2026-12-21T09:30:00.123456789Z",
        });
        assert_ok(&post_json(&app, PATH, body).await);
    }
}

#[tokio::test]
async fn a_body_over_64_kib_answers_413_with_and_without_a_length() {
    let app = app(unreachable_database());
    let big = with("stack", json!("a".repeat(70 * 1024))).to_string();

    let sized = Request::post(PATH)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(big.clone()))
        .unwrap();
    assert_too_large(&send(&app, sized).await);

    // No `Content-Length`: the server learns the size only as it reads.
    let chunks = big
        .into_bytes()
        .chunks(8192)
        .map(|chunk| Ok::<_, std::io::Error>(Bytes::copy_from_slice(chunk)))
        .collect::<Vec<_>>();
    let streamed = Request::post(PATH)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from_stream(tokio_stream::iter(chunks)))
        .unwrap();
    assert!(streamed.headers().get(header::CONTENT_LENGTH).is_none());
    assert_too_large(&send(&app, streamed).await);

    // A body just under the limit is read: here it is too long for its field, not for the route.
    let under = with("stack", json!("a".repeat(60 * 1024)));
    bad_body(&post_json(&app, PATH, under).await, "stack");
}

#[tokio::test]
async fn the_31st_report_of_an_address_in_a_minute_is_refused_and_another_address_passes() {
    let app = app(unreachable_database());
    let shop = "203.0.113.7:50000";
    for n in 1..=30 {
        let reply = send(&app, from_peer(post_report(&report(), &[]), shop)).await;
        assert_eq!(reply.status, StatusCode::OK, "report {n}: {}", reply.body);
    }
    assert_rate_limited(&send(&app, from_peer(post_report(&report(), &[]), shop)).await);
    let other = send(
        &app,
        from_peer(post_report(&report(), &[]), "203.0.113.8:50000"),
    )
    .await;
    assert_ok(&other);
}

#[tokio::test]
async fn the_61st_valid_report_of_the_service_in_a_minute_is_refused() {
    let app = app(unreachable_database());
    // A report that is refused for its fields takes nothing from the budget of the service.
    for _ in 0..5 {
        bad_body(
            &post_json(&app, PATH, with("message", json!(""))).await,
            "message",
        );
    }
    // Each request comes from a new address, so only the budget of the service can refuse one.
    for n in 1..=60 {
        let reply = post_json(&app, PATH, report()).await;
        assert_eq!(reply.status, StatusCode::OK, "report {n}: {}", reply.body);
    }
    assert_rate_limited(&post_json(&app, PATH, report()).await);
}

#[tokio::test]
async fn a_cookie_that_is_malformed_unknown_or_expired_is_an_anonymous_report() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    let with_cookie = |cookie: &str| post_report(&report(), &[("cookie", cookie)]);

    let unknown = format!("{COOKIE_NAME}={}", "0".repeat(64));
    let malformed = [
        format!("{COOKIE_NAME}=not-a-token"),
        format!("{COOKIE_NAME}="),
        "other=1".to_owned(),
        // A token is lowercase hex.
        format!("{COOKIE_NAME}={}", "F".repeat(64)),
    ];
    for cookie in malformed.iter().chain([&unknown]) {
        assert_ok(&send(&f.app, with_cookie(cookie)).await);
    }

    f.run("update credential set idle_expires_at = now() - interval '1 second'")
        .await;
    assert_ok(&send(&f.app, with_cookie(&owner.cookie)).await);
}

#[tokio::test]
async fn a_valid_cookie_with_an_unreachable_database_still_answers_200() {
    let app: Router = app(unreachable_database());
    let cookie = format!("{COOKIE_NAME}={}", "a".repeat(64));
    assert_ok(&send(&app, post_report(&report(), &[("cookie", &cookie)])).await);
}

#[tokio::test]
async fn a_report_in_a_read_only_tenant_writes_nothing_and_keeps_the_session_as_it_was() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.run("update subscription set trial_ends_at = now() - interval '8 days'")
        .await;
    // Old enough that any request with the session would move both limits.
    f.run(
        "update credential set last_used_at = now() - interval '5 minutes',
                              idle_expires_at = now() + interval '10 minutes'",
    )
    .await;
    let credential = "select last_used_at::text || ' ' || idle_expires_at::text from credential";
    let rows = "select (select count(*) from credential) + (select count(*) from account)
                    + (select count(*) from staff) + (select count(*) from subscription)
                    + (select count(*) from audit_event)";
    let before: String = f.scalar(credential).await;
    let rows_before: i64 = f.scalar(rows).await;

    let reply = send(&f.app, post_report(&report(), &[("cookie", &owner.cookie)])).await;
    assert_ok(&reply);

    assert_eq!(f.scalar::<String>(credential).await, before);
    assert_eq!(f.scalar::<i64>(rows).await, rows_before);
}
