use axum::{
    body::Body,
    http::{HeaderValue, Method, StatusCode, header},
};
use lumio_api::AppParts;
use serde_json::{Value, json};

use crate::{
    api::{fill_path_parameters, operations},
    common::{
        COOKIE_NAME, EMAIL, GET_SESSION, SUBSCRIPTION_STATUS, app_of, app_parts, assert_error,
        assert_not_signed_in, assert_ok, bearer,
        device::KEY_A,
        fixture::{Fixture, ok},
        platform::{
            AUDIT_ENTRIES, CONSOLE_COOKIE, CONSOLE_HOST, GET_PLATFORM_SESSION, Platform, Staff,
            on_console,
        },
        request, run, scalar, send, until_waiting,
    },
};

const SIGN_OUT: &str = "/platform/auth/sign-out";

// The operations of the contract that `keep` picks by their path and definition, ready to call.
fn operations_where(keep: impl Fn(&str, &Value) -> bool) -> Vec<(Method, String)> {
    let document: Value = serde_json::from_str(&lumio_api::openapi_json()).unwrap();
    let picked: Vec<_> = operations(&document)
        .into_iter()
        .filter(|(path, _, operation)| keep(path, operation))
        .map(|(path, method, _)| {
            let method = Method::from_bytes(method.to_uppercase().as_bytes()).unwrap();
            (method, fill_path_parameters(path))
        })
        .collect();
    assert!(!picked.is_empty());
    picked
}

fn is_platform(path: &str) -> bool {
    path.starts_with("/platform/")
}

fn needs_credential(operation: &Value) -> bool {
    operation["security"]
        .as_array()
        .is_some_and(|schemes| !schemes.is_empty())
}

async fn session_of(p: &Platform, staff: &Staff) -> Value {
    ok(&send(&p.app, staff.get(GET_PLATFORM_SESSION)).await).clone()
}

// A mistake in the proxy must not open these paths on the host of the API or of the back office.
#[tokio::test]
async fn a_platform_path_is_404_on_every_host_but_that_of_the_console() {
    let mut p = Platform::start().await;
    let owner = p.owner().await;
    session_of(&p, &owner).await;
    let console_off = app_of(AppParts {
        console: None,
        ..app_parts(p.db.database())
    });

    for (method, path) in operations_where(|path, _| is_platform(path)) {
        for host in [
            None,
            Some("api.lumio.test"),
            Some("app.lumio.test"),
            Some("console.lumio.test:8443"),
            Some("console.lumio.test.evil.example"),
        ] {
            let mut request = owner.send(method.clone(), &path, json!({}));
            let headers = request.headers_mut();
            match host {
                Some(host) => headers.insert(header::HOST, HeaderValue::from_static(host)),
                None => headers.remove(header::HOST),
            };
            // A client can send this one, so it says nothing about the host.
            headers.insert("x-forwarded-host", HeaderValue::from_static(CONSOLE_HOST));
            let reply = send(&p.app, request).await;
            assert_error(&reply, StatusCode::NOT_FOUND, "E-100002", "_root");
        }
        let request = owner.send(method, &path, json!({}));
        let reply = send(&console_off, request).await;
        assert_error(&reply, StatusCode::NOT_FOUND, "E-100002", "_root");
    }
}

// Not by the name of a cookie and not by the value of a token, on any route.
#[tokio::test]
async fn no_credential_of_a_shop_opens_the_console_and_none_of_the_console_a_shop() {
    let f = Fixture::signed_up().await;
    let shop = f.sign_in(EMAIL).await;
    let phone = f.sign_in_app(EMAIL).await;
    f.add_outlet(&shop, 1, "Main").await;
    let till = f.till(&shop, 1, &KEY_A).await;
    let mut p = Platform::on(f.db).await;
    let staff = p.owner().await;

    // Each of them is live, in this same app.
    for live in [
        request(Method::GET, GET_SESSION, Some(&shop.cookie), None),
        bearer(Method::GET, GET_SESSION, &phone.access),
        bearer(Method::GET, SUBSCRIPTION_STATUS, &till.access),
        staff.get(GET_PLATFORM_SESSION),
    ] {
        ok(&send(&p.app, live).await);
    }

    let of_shop = [
        (header::COOKIE, shop.cookie),
        (header::COOKIE, format!("{CONSOLE_COOKIE}={}", shop.token)),
        (header::AUTHORIZATION, format!("Bearer {}", phone.access)),
        (header::AUTHORIZATION, format!("Bearer {}", till.access)),
    ];
    let of_console = [
        (header::COOKIE, staff.cookie),
        (header::COOKIE, format!("{COOKIE_NAME}={}", staff.token)),
        (header::AUTHORIZATION, format!("Bearer {}", staff.token)),
    ];
    // The second step of a sign-in takes a cookie that is no session (`platform_email_sign_in.rs`).
    let needs_session = |operation: &Value| {
        needs_credential(operation) && operation["security"][0].get("platformSignIn").is_none()
    };
    for (method, path) in operations_where(|_, operation| needs_session(operation)) {
        let (credentials, csrf) = if is_platform(&path) {
            (&of_shop[..], &shop.csrf)
        } else {
            (&of_console[..], &staff.csrf)
        };
        for (name, value) in credentials {
            let request = on_console(method.clone(), &path)
                .header(name, value)
                .header("x-csrf-token", csrf)
                .body(Body::empty())
                .unwrap();
            let reply = send(&p.app, request).await;
            assert_eq!(
                reply.body["errors"][0]["code"], "E-110006",
                "{method} {path} with {name}: {}",
                reply.body
            );
        }
    }
}

#[tokio::test]
async fn a_request_moves_the_idle_limit_and_never_past_the_absolute_limit() {
    let mut p = Platform::start().await;
    let staff = p.staff(&[]).await;
    let stored = "select idle_expires_at::text from platform_session";

    // Within a minute of the last write nothing is written.
    let before: String = scalar(&mut p.superuser, stored).await;
    session_of(&p, &staff).await;
    assert_eq!(
        scalar::<String>(&mut p.superuser, stored).await,
        before,
        "every request writes"
    );

    run(
        &mut p.superuser,
        "update platform_session set idle_expires_at = now() + interval '1 minute'",
    )
    .await;
    session_of(&p, &staff).await;
    let moved: bool = scalar(
        &mut p.superuser,
        "select idle_expires_at between now() + interval '29 minutes'
             and now() + interval '30 minutes' from platform_session",
    )
    .await;
    assert!(moved);

    run(
        &mut p.superuser,
        "update platform_session set idle_expires_at = now() + interval '1 minute',
             expires_at = now() + interval '5 minutes'",
    )
    .await;
    let session = session_of(&p, &staff).await;
    assert_eq!(session["idleExpiresAt"], session["expiresAt"]);

    run(
        &mut p.superuser,
        "update platform_session set idle_expires_at = now() - interval '1 second'",
    )
    .await;
    assert_not_signed_in(&send(&p.app, staff.get(GET_PLATFORM_SESSION)).await);
}

// `lumio-admin owner-link` ends the sessions of a person in a transaction of its own.
#[tokio::test]
async fn a_session_that_ends_while_a_request_waits_for_it_is_over_for_that_request() {
    let mut p = Platform::start().await;
    let staff = p.staff(&[]).await;
    run(
        &mut p.superuser,
        "update platform_session set idle_expires_at = now() + interval '1 minute'",
    )
    .await;
    let mut command = p.db.connect("postgres").await;
    run(&mut command, "begin; delete from platform_session").await;

    let commit = async {
        until_waiting(&mut p.superuser, 1).await;
        run(&mut command, "commit").await;
    };
    let (reply, ()) = tokio::join!(send(&p.app, staff.get(GET_PLATFORM_SESSION)), commit);
    assert_not_signed_in(&reply);
}

#[tokio::test]
async fn a_change_to_the_person_or_the_role_applies_at_the_next_request() {
    let mut p = Platform::start().await;
    let owner = p.owner().await;
    let staff = p.staff(&["invoices.view", "audit.view"]).await;

    // The stored list of the Owner role is empty, and it holds every permission.
    let session = session_of(&p, &owner).await;
    assert_eq!(session["staffId"], owner.id.to_string());
    assert_eq!(session["role"]["isOwner"], true);
    assert_eq!(
        session["permissions"],
        json!(["invoices.view", "invoices.mark-paid", "audit.view"])
    );

    let session = session_of(&p, &staff).await;
    assert_eq!(session["staffId"], staff.id.to_string());
    assert_eq!(session["name"], staff.name);
    assert_eq!(session["csrfToken"], staff.csrf);
    assert_eq!(session["role"]["isOwner"], false);
    assert_eq!(
        session["permissions"],
        json!(["invoices.view", "audit.view"])
    );

    run(
        &mut p.superuser,
        "update platform_role set permissions = '{invoices.view}' where not is_owner",
    )
    .await;
    let session = session_of(&p, &staff).await;
    assert_eq!(session["permissions"], json!(["invoices.view"]));

    run(
        &mut p.superuser,
        &format!("delete from platform_staff where id = '{}'", staff.id),
    )
    .await;
    assert_not_signed_in(&send(&p.app, staff.get(GET_PLATFORM_SESSION)).await);
    session_of(&p, &owner).await;
}

#[tokio::test]
async fn an_unsafe_request_needs_the_csrf_token_of_its_own_session() {
    let mut p = Platform::start().await;
    let staff = p.staff(&[]).await;
    let other = p.staff(&[]).await;

    for csrf in [None, Some(&other.csrf)] {
        let mut request = staff.send(Method::POST, SIGN_OUT, json!({}));
        let headers = request.headers_mut();
        match csrf {
            Some(csrf) => headers.insert("x-csrf-token", csrf.parse().unwrap()),
            None => headers.remove("x-csrf-token"),
        };
        let reply = send(&p.app, request).await;
        assert_error(&reply, StatusCode::FORBIDDEN, "E-110007", "_root");
    }
    session_of(&p, &staff).await;
}

#[tokio::test]
async fn a_sign_out_ends_this_session_only_and_writes_one_entry() {
    let mut p = Platform::start().await;
    let owner = p.owner().await;
    let staff = p.staff(&[]).await;
    // The same person in a second browser.
    let second = format!("{CONSOLE_COOKIE}={}", "a".repeat(64));
    run(
        &mut p.superuser,
        &format!(
            "insert into platform_session (token_hash, staff_id, csrf_token, idle_expires_at, expires_at)
             select sha256(repeat('a', 64)::bytea), staff_id, csrf_token, idle_expires_at, expires_at
             from platform_session where staff_id = '{}'",
            staff.id
        ),
    )
    .await;

    // A double click: the one connection serves both lookups before the first of the two deletes.
    let sign_out = || send(&p.app, staff.send(Method::POST, SIGN_OUT, json!({})));
    let (first, repeated) = tokio::join!(sign_out(), sign_out());
    for reply in [first, repeated] {
        assert_ok(&reply);
        assert_eq!(
            reply.headers[header::SET_COOKIE],
            format!("{CONSOLE_COOKIE}=; Path=/; Max-Age=0; Secure; HttpOnly; SameSite=Strict")
        );
    }
    assert_not_signed_in(&send(&p.app, staff.get(GET_PLATFORM_SESSION)).await);
    assert_not_signed_in(&sign_out().await);
    let in_second = on_console(Method::GET, GET_PLATFORM_SESSION)
        .header(header::COOKIE, second)
        .body(Body::empty())
        .unwrap();
    ok(&send(&p.app, in_second).await);

    let log = send(&p.app, owner.get(AUDIT_ENTRIES)).await;
    let entries = ok(&log).as_array().unwrap();
    assert_eq!(entries.len(), 1, "{entries:?}");
    assert_eq!(entries[0]["action"], "staff.sign_out");
    assert_eq!(entries[0]["actorStaffId"], staff.id.to_string());
    assert_eq!(entries[0]["actorName"], staff.name);
    assert_eq!(entries[0]["details"], Value::Null);
}
