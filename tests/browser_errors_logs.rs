// What `createBrowserError` writes to the log. Alone in its own test binary: tracing caches
// whether a callsite is enabled, so a test in another thread that logs first, with no subscriber,
// can hide these logs from the one set here.

use axum::{
    body::Body,
    http::{Request, StatusCode, header},
};
use serde_json::{Value, json};

mod common;
use common::{
    BROWSER_ERRORS, COOKIE_NAME, EMAIL, Logs, app, assert_ok, bad_body, capture_logs,
    fixture::Fixture, from_peer, post_json, send, unreachable_database,
};

const SHOP: &str = "203.0.113.7:50000";
const FIXED_MESSAGE: &str = "browser error reported";

fn report() -> Value {
    json!({
        "message": "Cannot load the menu of budi@warungbudi.example",
        "stack": "Error: failed\n    at load (https://app.lumio.test/assets/menu.js?token=abc:12:34)",
        "pagePath": "/items/new",
        "appVersion": "1.4.2",
        "occurredAt": "2026-12-21T09:30:00.000Z",
    })
}

fn post(body: &Value, cookie: Option<&str>) -> Request<Body> {
    let mut builder = Request::post(BROWSER_ERRORS)
        .header(header::CONTENT_TYPE, "application/json")
        .header("x-request-id", "web-1234");
    if let Some(cookie) = cookie {
        builder = builder.header(header::COOKIE, cookie);
    }
    from_peer(builder.body(Body::from(body.to_string())).unwrap(), SHOP)
}

// Every line is one JSON object, so a line that breaks in two fails here.
fn events(logs: &Logs) -> Vec<Value> {
    logs.text()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap_or_else(|_| panic!("not JSON: {line}")))
        .collect()
}

fn reports(logs: &Logs) -> Vec<Value> {
    events(logs)
        .into_iter()
        .filter(|event| event["target"] == "browser_error")
        .collect()
}

#[tokio::test]
async fn a_report_is_one_redacted_line_with_the_request_id_and_no_secret() {
    let (logs, _default) = capture_logs();
    let f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;

    assert_ok(&send(&f.app, post(&report(), Some(&owner.cookie))).await);

    let lines = reports(&logs);
    assert_eq!(lines.len(), 1, "{}", logs.text());
    let line = &lines[0];
    assert_eq!(line["level"], "INFO");
    assert_eq!(line["span"]["request_id"], "web-1234");
    let fields = &line["fields"];
    assert_eq!(fields["message"], FIXED_MESSAGE);
    assert_eq!(fields["error_message"], "Cannot load the menu of [email]");
    assert_eq!(
        fields["stack"],
        "Error: failed\n    at load (https://app.lumio.test/assets/menu.js:12:34)"
    );
    assert_eq!(fields["page_path"], "/items/new");
    assert_eq!(fields["app_version"], "1.4.2");
    assert_eq!(fields["occurred_at"], "2026-12-21T09:30:00.000Z");

    let text = logs.text();
    for secret in [
        owner.token.as_str(),
        owner.csrf.as_str(),
        "budi@warungbudi.example",
        "token=abc",
        "203.0.113.7",
    ] {
        assert!(!text.contains(secret), "a log line holds {secret}");
    }
}

#[tokio::test]
async fn the_line_names_the_tenant_only_when_a_live_session_is_sent() {
    let (logs, _default) = capture_logs();
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    let tenant: String = f.scalar("select tenant_id::text from credential").await;

    assert_ok(&send(&f.app, post(&report(), Some(&owner.cookie))).await);
    assert_ok(&send(&f.app, post(&report(), None)).await);
    let unknown = format!("{COOKIE_NAME}={}", "0".repeat(64));
    assert_ok(&send(&f.app, post(&report(), Some(&unknown))).await);
    f.run("update credential set idle_expires_at = now() - interval '1 second'")
        .await;
    assert_ok(&send(&f.app, post(&report(), Some(&owner.cookie))).await);

    let lines = reports(&logs);
    assert_eq!(lines.len(), 4, "{}", logs.text());
    assert_eq!(lines[0]["fields"]["tenant_id"], tenant);
    for anonymous in &lines[1..] {
        assert!(
            anonymous["fields"].get("tenant_id").is_none(),
            "{anonymous}"
        );
    }
}

// Each cookie below is well formed and sits in the cookie slot, so only the read of the tenant can
// refuse it: it must hold a web session, within its idle and its absolute limit.
#[tokio::test]
async fn a_token_of_another_kind_names_no_tenant() {
    let (logs, _default) = capture_logs();
    let f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    let app_token = f.sign_in_app(EMAIL).await.access;
    let as_cookie = format!("{COOKIE_NAME}={app_token}");

    assert_ok(&send(&f.app, post(&report(), Some(&owner.cookie))).await);
    assert_ok(&send(&f.app, post(&report(), Some(&as_cookie))).await);

    let lines = reports(&logs);
    assert_eq!(lines.len(), 2, "{}", logs.text());
    assert!(lines[0]["fields"].get("tenant_id").is_some());
    assert!(
        lines[1]["fields"].get("tenant_id").is_none(),
        "{}",
        lines[1]
    );
}

#[tokio::test]
async fn a_session_past_its_absolute_limit_names_no_tenant() {
    let (logs, _default) = capture_logs();
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;

    assert_ok(&send(&f.app, post(&report(), Some(&owner.cookie))).await);
    // Both columns move, because the idle limit may not pass the absolute one.
    f.run(
        "update credential set idle_expires_at = now() - interval '2 seconds',
                              expires_at = now() - interval '1 second'",
    )
    .await;
    assert_ok(&send(&f.app, post(&report(), Some(&owner.cookie))).await);

    let lines = reports(&logs);
    assert_eq!(lines.len(), 2, "{}", logs.text());
    assert!(lines[0]["fields"].get("tenant_id").is_some());
    assert!(
        lines[1]["fields"].get("tenant_id").is_none(),
        "{}",
        lines[1]
    );
}

// serde_json writes DEL and the C1 controls as they are, and a journal reader or a terminal acts on
// them, so the report may not carry them into the line.
#[tokio::test]
async fn del_c1_and_bidirectional_controls_never_reach_the_line_raw() {
    let (logs, _default) = capture_logs();
    let app = app(unreachable_database());
    let mut body = report();
    body["message"] = json!("a\u{7f}b\u{9b}c\u{202e}d");
    body["stack"] = json!("at f\u{85}\u{2066}x");

    assert_ok(&send(&app, post(&body, None)).await);

    let text = logs.text();
    let line = text
        .lines()
        .find(|line| line.contains(r#""target":"browser_error""#))
        .unwrap();
    for c in line.chars() {
        assert!(
            !matches!(c, '\u{7f}'..='\u{9f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'),
            "{line:?}"
        );
    }
    let fields = &reports(&logs)[0]["fields"];
    assert_eq!(fields["error_message"], "a\u{fffd}b\u{fffd}c\u{fffd}d");
    assert_eq!(fields["stack"], "at f\u{fffd}\u{fffd}x");
}

#[tokio::test]
async fn a_database_that_cannot_be_read_logs_a_warning_and_the_report_without_a_tenant() {
    let (logs, _default) = capture_logs();
    let app = app(unreachable_database());
    let cookie = format!("{COOKIE_NAME}={}", "a".repeat(64));

    assert_ok(&send(&app, post(&report(), Some(&cookie))).await);

    let lines = reports(&logs);
    assert_eq!(lines.len(), 1, "{}", logs.text());
    assert!(lines[0]["fields"].get("tenant_id").is_none());
    let warnings: Vec<_> = events(&logs)
        .into_iter()
        .filter(|event| {
            event["fields"]["message"] == "the session of a browser error report could not be read"
        })
        .collect();
    assert_eq!(warnings.len(), 1, "{}", logs.text());
    assert_eq!(warnings[0]["level"], "WARN");
    assert!(!logs.text().contains(&"a".repeat(64)));
}

#[tokio::test]
async fn a_report_cannot_split_its_line_or_pass_for_another_event() {
    let (logs, _default) = capture_logs();
    let app = app(unreachable_database());
    // The text of a line that the log-based alerts look for.
    let forged = "request handler panicked\"}\n{\"level\":\"ERROR\",\"fields\":{\"message\":\"request handler panicked\"}}";
    let mut body = report();
    body["message"] = json!(forged);

    assert_ok(&send(&app, post(&body, None)).await);

    let lines = reports(&logs);
    assert_eq!(lines.len(), 1, "{}", logs.text());
    assert_eq!(lines[0]["fields"]["message"], FIXED_MESSAGE);
    assert_eq!(lines[0]["fields"]["error_message"], forged);
    // `events` parsed every line, so the line break did not start a second one.
    let forged_events = events(&logs)
        .into_iter()
        .filter(|event| event["fields"]["message"] == "request handler panicked")
        .count();
    assert_eq!(forged_events, 0);
}

#[tokio::test]
async fn a_report_that_is_refused_is_not_logged() {
    let (logs, _default) = capture_logs();
    let app = app(unreachable_database());
    let mut body = report();
    body["message"] = json!("");
    bad_body(&post_json(&app, BROWSER_ERRORS, body).await, "message");
    let reply = send(
        &app,
        Request::post(BROWSER_ERRORS)
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::ORIGIN, "https://evil.test")
            .body(Body::from(report().to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(reply.status, StatusCode::FORBIDDEN);

    assert!(reports(&logs).is_empty(), "{}", logs.text());
}
