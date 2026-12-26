use std::collections::BTreeSet;

use axum::http::StatusCode;
use serde_json::{Value, json};

use crate::common::{
    PASSWORD, SignedIn, assert_error,
    fixture::ok,
    from_peer, is_token,
    platform::{
        Authenticator, CLEARED_SIGN_IN_COOKIE, COMPLETE_SETUP, Invited, PLATFORM_SIGN_IN, Platform,
        START_SETUP, console_cookie, cookies_set, get_with_cookie, post_on_console, read_session,
    },
    run, scalar, send,
};

const FINISHED: &str = "select count(*) from platform_staff where totp_seed is not null";

// Neither call takes the link, and nobody got access by trying.
async fn assert_link_refused(p: &mut Platform, token: &str) {
    let finished: i64 = scalar(&mut p.superuser, FINISHED).await;
    let finish = json!({"token": token, "password": PASSWORD, "code": "123456"});
    for (path, body) in [
        (START_SETUP, json!({"token": token})),
        (COMPLETE_SETUP, finish),
    ] {
        let reply = p.post(path, body).await;
        assert_error(&reply, StatusCode::BAD_REQUEST, "E-700002", "token");
    }
    assert_eq!(
        scalar::<i64>(&mut p.superuser, FINISHED).await,
        finished,
        "{token}"
    );
}

#[tokio::test]
async fn a_link_leads_over_the_set_up_to_a_session() {
    let mut p = Platform::start().await;
    let role = p.owner_role().await;
    let invited = p.invite(role).await;

    let reply = p.post(START_SETUP, json!({"token": invited.token})).await;
    assert_eq!(ok(&reply)["name"], invited.name);
    assert_eq!(ok(&reply)["email"], invited.email);
    let phone = Authenticator::with_secret(ok(&reply)["secret"].as_str().unwrap());

    let used = phone.code(0);
    let reply = p
        .post(COMPLETE_SETUP, invited.finish(PASSWORD, &used))
        .await;
    let codes: BTreeSet<String> =
        serde_json::from_value(ok(&reply)["recoveryCodes"].clone()).unwrap();
    assert_eq!(codes.len(), 10);
    // It is a sign-in too, and the console reads the session that it started.
    let [session, cleared] = cookies_set(&reply)[..] else {
        panic!("{:?}", cookies_set(&reply));
    };
    assert_eq!(cleared, CLEARED_SIGN_IN_COOKIE);
    let (cookie, _) = session.split_once(';').unwrap();
    let (_, token) = cookie.split_once('=').unwrap();
    assert!(is_token(token));
    assert_eq!(session, console_cookie(token));
    let read = send(&p.app, read_session(cookie)).await;
    assert_eq!(ok(&read)["staffId"], invited.id.to_string());
    run(&mut p.superuser, "delete from platform_session").await;

    let sign_in = |code: &str| {
        let body = json!({"email": invited.email, "password": PASSWORD, "code": code});
        from_peer(
            post_on_console(PLATFORM_SIGN_IN, &body),
            "[2001:db8:1:2:3::4]:50000",
        )
    };
    let refused = send(&p.app, sign_in(&used)).await;
    assert_error(&refused, StatusCode::UNAUTHORIZED, "E-700001", "_root");

    // An app shows the digits in two groups, and a copy can take the gap along.
    let next = phone.code(1);
    let pasted = format!("{}\u{a0}{}", &next[..3], &next[3..]);
    let reply = send(&p.app, sign_in(&pasted)).await;
    let session = ok(&reply);
    assert_eq!(session["staffId"], invited.id.to_string());
    assert_eq!(session["role"]["isOwner"], true);
    let signed_in = SignedIn::of(&reply);
    assert!(is_token(&signed_in.token));
    assert_eq!(
        cookies_set(&reply),
        [&console_cookie(&signed_in.token), CLEARED_SIGN_IN_COOKIE]
    );
    let read = send(&p.app, read_session(&signed_in.cookie)).await;
    assert_eq!(ok(&read)["csrfToken"], signed_in.csrf);
    let limits: bool = scalar(
        &mut p.superuser,
        "select idle_expires_at <= now() + interval '30 minutes'
             and expires_at - idle_expires_at = interval '7 hours 30 minutes'
         from platform_session",
    )
    .await;
    assert!(limits);

    // The set-up came from another address, and an IPv6 address is kept as its /48.
    let entries = p.log().await;
    let done: Vec<(&str, &Value)> = entries
        .iter()
        .map(|(action, actor, staff_id, details)| {
            assert_eq!((actor, *staff_id), (&invited.name, invited.id));
            (action.as_str(), details)
        })
        .collect();
    let set_up = &entries[0].3;
    assert!(set_up["clientAddress"].as_str().unwrap().starts_with("10."));
    assert_eq!(set_up["factor"], "totp");
    assert_eq!(
        done,
        [
            ("staff.set_up", set_up),
            (
                "staff.sign_in_failed",
                &json!({"clientAddress": "2001:db8:1::", "factor": "code", "firstStep": "password"})
            ),
            (
                "staff.sign_in",
                &json!({"clientAddress": "2001:db8:1::", "factor": "totp", "firstStep": "password"})
            ),
        ]
    );
}

// Somebody who opened the link before the person keeps nothing that works.
#[tokio::test]
async fn only_the_secret_of_the_latest_opening_finishes_and_a_failure_leaves_the_link() {
    let mut p = Platform::start().await;
    let role = p.owner_role().await;
    let invited = p.invite(role).await;

    let earlier = p.open(&invited).await;
    let latest = p.open(&invited).await;
    for (password, code, error, field) in [
        (PASSWORD, earlier.code(0), "E-700003", "code"),
        (PASSWORD, latest.wrong_code(), "E-700003", "code"),
        (PASSWORD, String::new(), "E-700003", "code"),
        ("7 chars", latest.code(0), "E-110002", "password"),
    ] {
        let body = invited.finish(password, &code);
        let reply = p.post(COMPLETE_SETUP, body).await;
        assert_error(&reply, StatusCode::BAD_REQUEST, error, field);
    }

    let body = invited.finish(PASSWORD, &latest.code(0));
    ok(&p.post(COMPLETE_SETUP, body).await);
}

#[tokio::test]
async fn a_link_that_is_unknown_replaced_ended_or_used_is_refused_by_both_calls() {
    let mut p = Platform::start().await;
    let role = p.owner_role().await;
    let Invited { token, .. } = p.invite(role).await;

    for other in ["", "nonsense", &token.to_uppercase(), &"0a".repeat(32)] {
        assert_link_refused(&mut p, other).await;
    }

    run(
        &mut p.superuser,
        "update platform_setup_link set expires_at = now()",
    )
    .await;
    assert_link_refused(&mut p, &token).await;

    // The person gets a new link while the set-up of the old one waits for the staff row.
    let replaced = p.invite(role).await;
    let body = replaced.finish(PASSWORD, &p.open(&replaced).await.code(0));
    let replies = p
        .send_at_once(
            vec![post_on_console(COMPLETE_SETUP, &body)],
            "update platform_setup_link set token_hash = sha256('a new link')
             where expires_at > now()",
        )
        .await;
    assert_error(&replies[0], StatusCode::BAD_REQUEST, "E-700002", "token");
    assert_link_refused(&mut p, &replaced.token).await;

    let used = p.invite(role).await;
    let body = used.finish(PASSWORD, &p.open(&used).await.code(0));
    ok(&p.post(COMPLETE_SETUP, body).await);
    assert_link_refused(&mut p, &used.token).await;
}

#[tokio::test]
async fn of_two_finishes_at_once_one_passes_and_an_opening_between_them_takes_nothing_away() {
    let mut p = Platform::start().await;
    let role = p.owner_role().await;
    let invited = p.invite(role).await;
    let phone = p.open(&invited).await;

    let finish = || {
        let body = invited.finish(PASSWORD, &phone.code(0));
        post_on_console(COMPLETE_SETUP, &body)
    };
    let replies = p
        .send_at_once(
            vec![finish(), finish()],
            "update platform_setup_link set totp_seed = sha256('another opening')",
        )
        .await;
    let (passed, refused): (Vec<_>, Vec<_>) = replies
        .iter()
        .partition(|reply| reply.status == StatusCode::OK);
    let [refused] = refused[..] else {
        panic!("{} of 2 finishes were refused", refused.len());
    };
    assert_error(refused, StatusCode::BAD_REQUEST, "E-700002", "token");

    // What the person was shown is what works.
    let recovery_code = ok(passed[0])["recoveryCodes"][0].as_str().unwrap();
    for code in [recovery_code, &phone.code(1)] {
        let body = json!({"email": invited.email, "password": PASSWORD, "code": code});
        ok(&p.post(PLATFORM_SIGN_IN, body).await);
    }
}

// The person signs in with a code by email from then on, and counts as somebody with access.
#[tokio::test]
async fn a_set_up_without_a_password_gives_access_and_no_way_in_with_one() {
    let mut p = Platform::start().await;
    let role = p.owner_role().await;
    let invited = p.invite(role).await;
    let phone = p.open(&invited).await;

    let body = json!({"token": invited.token, "code": phone.code(0)});
    let reply = p.post(COMPLETE_SETUP, body).await;
    ok(&reply);
    let (cookie, _) = cookies_set(&reply)[0].split_once(';').unwrap();
    let staff = send(&p.app, get_with_cookie("/platform/staff", cookie)).await;
    assert_eq!(ok(&staff)[0]["hasAccess"], true);
    assert_eq!(ok(&staff)[0]["setupLinkExpiresAt"], Value::Null);

    let recovery_code = ok(&reply)["recoveryCodes"][0].as_str().unwrap();
    for (password, code) in [(PASSWORD, phone.code(1)), ("", recovery_code.to_owned())] {
        let body = json!({"email": invited.email, "password": password, "code": code});
        let refused = p.post(PLATFORM_SIGN_IN, body).await;
        assert_error(&refused, StatusCode::UNAUTHORIZED, "E-700001", "_root");
    }
    assert_eq!(p.log().await.len(), 1);
}
