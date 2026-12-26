// The sign-in of Lumio staff with a code by email and then the authenticator app
// (`docs/contract/platform.md`, "Email code"). `platform_logs.rs` has the tests that read the
// journal, and `platform_tables.rs` those of the tables alone.

use std::time::Duration;

use axum::http::{Method, StatusCode, header};
use serde_json::{Value, json};
use tokio::{io::AsyncReadExt, net::TcpListener};

use crate::{
    common::{
        Inbox, PASSWORD, Reply, SignedIn, assert_error, assert_ok,
        fixture::ok,
        is_token,
        platform::{
            CLEARED_SIGN_IN_COOKIE, COMPLETE_SIGN_IN, CONFIRM_EMAIL_SIGN_IN, CONSOLE_COOKIE,
            PLATFORM_SIGN_IN, Person, Platform, SIGN_IN_COOKIE, START_EMAIL_SIGN_IN,
            console_cookie, cookie_pair, cookies_set, emailed_code, post_on_console,
            post_with_cookie, read_session,
        },
        run, scalar, send, stand_in, until_waiting,
    },
    platform_tables::access,
};

const COUNT: &str = "select failed_sign_ins from platform_staff";
const CODES: &str = "select count(*) from platform_email_code";
const PENDING: &str = "select count(*) from platform_pending_sign_in";
// The codes so far are old enough for another email, and all of them still work.
const FIVE_MINUTES_LATER: &str =
    "update platform_email_code set created_at = created_at - interval '5 minutes'";

async fn ask(p: &Platform, email: &str) -> Reply {
    p.post(START_EMAIL_SIGN_IN, json!({"email": email})).await
}

// The code of the next email, which must be a sign-in code for this person.
async fn code_for(inbox: &mut Inbox, person: &Person) -> String {
    let mail = inbox.mail().await;
    assert_eq!(mail.to, person.email);
    assert_eq!(mail.subject, "Your code for the Lumio console");
    assert!(mail.text.contains("10 minutes"), "{}", mail.text);
    assert!(!mail.text.contains("http"), "{}", mail.text);
    emailed_code(&mail.text).to_owned()
}

async fn new_code(p: &Platform, inbox: &mut Inbox, person: &Person) -> String {
    assert_ok(&ask(p, &person.email).await);
    code_for(inbox, person).await
}

async fn confirm(p: &Platform, email: &str, code: &str) -> Reply {
    let body = json!({"email": email, "code": code});
    p.post(CONFIRM_EMAIL_SIGN_IN, body).await
}

// The cookie of a sign-in whose first step was right, as the browser sends it back.
fn sign_in_cookie(reply: &Reply) -> String {
    ok(reply);
    let [cookie] = cookies_set(reply)[..] else {
        panic!("{:?}", cookies_set(reply));
    };
    cookie_pair(cookie).to_owned()
}

async fn first_step(p: &Platform, inbox: &mut Inbox, person: &Person) -> String {
    let code = new_code(p, inbox, person).await;
    sign_in_cookie(&confirm(p, &person.email, &code).await)
}

async fn second_step(p: &Platform, cookie: &str, code: &str) -> Reply {
    let request = post_with_cookie(COMPLETE_SIGN_IN, cookie, &json!({"code": code}));
    send(&p.app, request).await
}

fn assert_refused(reply: &Reply) {
    assert_error(reply, StatusCode::UNAUTHORIZED, "E-700001", "_root");
    assert!(!reply.headers.contains_key(header::SET_COOKIE));
}

fn assert_not_under_way(reply: &Reply) {
    assert_error(reply, StatusCode::UNAUTHORIZED, "E-700026", "_root");
    assert!(!reply.headers.contains_key(header::SET_COOKIE));
}

// The log without the client address: action, factor and first step, oldest first.
async fn sign_ins(p: &mut Platform) -> Vec<Value> {
    p.log()
        .await
        .into_iter()
        .filter(|entry| entry.0 != "staff.set_up")
        .map(|(action, _, _, details)| {
            assert!(details["clientAddress"].is_string());
            json!([action, details["factor"], details["firstStep"]])
        })
        .collect()
}

#[tokio::test]
async fn a_code_by_email_and_a_code_of_the_app_lead_to_a_session() {
    let mut p = Platform::start().await;
    let role = p.owner_role().await;
    let person = p.person(role).await;
    let mut inbox = p.inbox().await;

    assert_ok(&ask(&p, &format!(" {} ", person.email.to_uppercase())).await);
    let code = code_for(&mut inbox, &person).await;
    assert_eq!((&code[3..4], &code[8..9]), ("-", "-"), "{code}");

    let typed = code.to_lowercase().replace('-', " ");
    let reply = confirm(&p, &person.email.to_uppercase(), &typed).await;
    let step = ok(&reply);
    assert_eq!(step["hasAuthenticator"], true);
    assert_eq!(step["hasPasskey"], false);
    let ends: String = scalar(
        &mut p.superuser,
        r#"select to_char(expires_at at time zone 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.MS"Z"')
           from platform_pending_sign_in
           where expires_at between now() + interval '9 minutes' and now() + interval '10 minutes'"#,
    )
    .await;
    assert_eq!(step["expiresAt"], ends);
    let cookie = sign_in_cookie(&reply);
    let (_, token) = cookie.split_once('=').unwrap();
    assert!(is_token(token));
    assert_eq!(
        cookies_set(&reply),
        [format!(
            "{SIGN_IN_COOKIE}={token}; Path=/; Max-Age=600; Secure; HttpOnly; SameSite=Strict"
        )]
    );
    // It is no session, under its own name or under the other one.
    for cookie in [cookie.clone(), format!("__Host-lumio_console={token}")] {
        let read = send(&p.app, read_session(&cookie)).await;
        assert_error(&read, StatusCode::UNAUTHORIZED, "E-110006", "_root");
    }

    let right = person.phone.code(0);
    let reply = second_step(&p, &cookie, &right).await;
    assert_eq!(ok(&reply)["staffId"], person.id.to_string());
    let session = SignedIn::of(&reply);
    assert_ne!(session.token, token);
    assert_eq!(
        cookies_set(&reply),
        [&console_cookie(&session.token), CLEARED_SIGN_IN_COOKIE]
    );
    let read = send(&p.app, read_session(&session.cookie)).await;
    assert_eq!(ok(&read)["csrfToken"], reply.body["result"]["csrfToken"]);

    assert_not_under_way(&second_step(&p, &cookie, &person.phone.code(1)).await);
    assert_refused(&confirm(&p, &person.email, &code).await);
    // The code of the app is used for every way in.
    let body = person.credentials(PASSWORD, &right);
    assert_refused(&p.post(PLATFORM_SIGN_IN, body).await);
    assert_eq!(
        sign_ins(&mut p).await,
        [
            json!(["staff.sign_in", "totp", "email"]),
            json!(["staff.sign_in_failed", "code", "password"]),
        ]
    );
}

#[tokio::test]
async fn a_newer_code_leaves_the_older_one_and_a_used_one_ends_them_all() {
    let mut p = Platform::start().await;
    let role = p.owner_role().await;
    let person = p.person(role).await;
    let colleague = p.person(role).await;
    let mut inbox = p.inbox().await;

    let first = new_code(&p, &mut inbox, &person).await;
    // The one in the mailbox still works, so there is no email.
    assert_ok(&ask(&p, &person.email).await);
    inbox.assert_empty().await;
    run(&mut p.superuser, FIVE_MINUTES_LATER).await;
    let second = new_code(&p, &mut inbox, &person).await;
    let of_colleague = new_code(&p, &mut inbox, &colleague).await;
    assert_refused(&confirm(&p, &person.email, &of_colleague).await);

    sign_in_cookie(&confirm(&p, &person.email, &first).await);
    for code in [&first, &second] {
        assert_refused(&confirm(&p, &person.email, code).await);
    }
    sign_in_cookie(&confirm(&p, &colleague.email, &of_colleague).await);

    // After a used code the next email does not wait.
    let expired = new_code(&p, &mut inbox, &person).await;
    run(
        &mut p.superuser,
        "update platform_email_code
         set created_at = now() - interval '10 minutes', expires_at = now()
         where ended_at is null",
    )
    .await;
    assert_refused(&confirm(&p, &person.email, &expired).await);
}

#[tokio::test]
async fn a_person_gets_30_codes_a_day_and_codes_that_were_not_sent_do_not_count() {
    let mut p = Platform::start().await;
    let role = p.owner_role().await;
    let person = p.person(role).await;
    let mut inbox = p.inbox().await;
    run(
        &mut p.superuser,
        "insert into platform_email_code
             (staff_id, code_hash, created_at, expires_at, ended_at, is_unsent)
         select id, sha256('code'), at, at + interval '10 minutes', at, is_unsent
         from platform_staff,
             (select now() - n * interval '30 minutes' as at, false as is_unsent
              from generate_series(1, 28) n
              union all select now() - interval '24 hours', false
              union all select now() - interval '1 hour', true) earlier",
    )
    .await;

    for _ in ["29th", "30th"] {
        new_code(&p, &mut inbox, &person).await;
        run(&mut p.superuser, FIVE_MINUTES_LATER).await;
    }
    assert_ok(&ask(&p, &person.email).await);
    inbox.assert_empty().await;

    run(
        &mut p.superuser,
        "update platform_email_code set created_at = now() - interval '24 hours'
         where id = (select id from platform_email_code where not is_unsent
                     order by created_at desc limit 1)",
    )
    .await;
    new_code(&p, &mut inbox, &person).await;
}

#[tokio::test]
async fn nobody_learns_who_has_access_and_only_they_get_an_email() {
    let mut p = Platform::start().await;
    let role = p.owner_role().await;
    let invited = p.invite(role).await;
    let person = p.person(role).await;
    let mut inbox = p.inbox().await;

    let mut taken = vec![];
    let mut refused = vec![];
    for email in ["nobody@lumio.test", &invited.email, "not an email", ""] {
        taken.push(ask(&p, email).await);
        refused.push(confirm(&p, email, "7K2-M9QX-B4T").await);
    }
    inbox.assert_empty().await;
    assert_eq!(scalar::<i64>(&mut p.superuser, CODES).await, 0);

    taken.push(ask(&p, &person.email).await);
    code_for(&mut inbox, &person).await;
    for code in ["7K2-M9QX-B4T", "123456", ""] {
        refused.push(confirm(&p, &person.email, code).await);
    }
    let comparable = |reply: &Reply| {
        let mut headers = reply.headers.clone();
        headers.remove("x-request-id");
        (reply.status, headers, reply.body.clone())
    };
    for reply in &taken {
        assert_ok(reply);
        assert_eq!(comparable(reply), comparable(&taken[0]));
    }
    for reply in &refused {
        assert_refused(reply);
        assert_eq!(comparable(reply), comparable(&refused[0]));
    }
    assert_eq!(
        scalar::<i32>(
            &mut p.superuser,
            "select max(failed_sign_ins) from platform_staff"
        )
        .await,
        0
    );
    assert_eq!(sign_ins(&mut p).await, Vec::<Value>::new());
}

const UNSENT: &str = "select count(*) from platform_email_code where is_unsent";

#[tokio::test]
async fn a_code_whose_email_was_refused_or_met_no_server_ends_and_a_minute_later_comes_the_next() {
    let mut p = Platform::start().await;
    let role = p.owner_role().await;
    let person = p.person(role).await;
    let (refusing, mut refused) = stand_in(StatusCode::TOO_MANY_REQUESTS, Duration::ZERO).await;
    // It takes the connection and never answers in TLS, so the connection is not made in time.
    let silent = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let silent_url = format!("https://{}/emails", silent.local_addr().unwrap());

    // Port 1 refuses connections.
    for (n, endpoint) in [&refusing, "http://127.0.0.1:1/emails", &silent_url]
        .into_iter()
        .enumerate()
    {
        p.mail_to(endpoint);
        assert_ok(&ask(&p, &person.email).await);
        while scalar::<i64>(&mut p.superuser, UNSENT).await <= n as i64 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_ok(&ask(&p, &person.email).await);
        assert_eq!(scalar::<i64>(&mut p.superuser, CODES).await, n as i64 + 1);
        run(
            &mut p.superuser,
            "update platform_email_code set created_at = created_at - interval '1 minute'",
        )
        .await;
    }

    let request = refused.recv().await.unwrap();
    let code = emailed_code(request.body["text"].as_str().unwrap());
    assert_refused(&confirm(&p, &person.email, code).await);

    let mut inbox = p.inbox().await;
    new_code(&p, &mut inbox, &person).await;
}

// The email may have gone out, so its code works and counts.
#[tokio::test]
async fn a_code_whose_email_got_no_answer_or_a_5xx_stays() {
    let mut p = Platform::start().await;
    let role = p.owner_role().await;
    let late = p.person(role).await;
    let cut_off = p.person(role).await;
    let failed = p.person(role).await;
    let (failing, mut failures) = stand_in(StatusCode::BAD_GATEWAY, Duration::ZERO).await;
    let (slow, mut requests) = stand_in(StatusCode::OK, Duration::from_secs(300)).await;
    let breaking = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let breaking_url = format!("http://{}/emails", breaking.local_addr().unwrap());

    p.mail_to(&slow);
    assert_ok(&ask(&p, &late.email).await);
    let request = requests.recv().await.unwrap();
    p.mail_to(&breaking_url);
    assert_ok(&ask(&p, &cut_off.email).await);
    let (mut connection, _) = breaking.accept().await.unwrap();
    connection.read_u8().await.unwrap();
    drop(connection);
    p.mail_to(&failing);
    assert_ok(&ask(&p, &failed.email).await);
    let answered = failures.recv().await.unwrap();

    // The whole timeout of a send is 10 s.
    tokio::time::sleep(Duration::from_secs(11)).await;
    assert_eq!(scalar::<i64>(&mut p.superuser, CODES).await, 3);
    assert_eq!(scalar::<i64>(&mut p.superuser, UNSENT).await, 0);
    for (person, request) in [(late, request), (failed, answered)] {
        let code = emailed_code(request.body["text"].as_str().unwrap());
        sign_in_cookie(&confirm(&p, &person.email, code).await);
    }
}

// A code that no email holds would keep the next email away for 5 minutes.
#[tokio::test]
async fn a_client_that_hangs_up_does_not_keep_the_email_of_its_code_away() {
    let mut p = Platform::start().await;
    let role = p.owner_role().await;
    let person = p.person(role).await;
    let mut inbox = p.inbox().await;
    run(
        &mut p.superuser,
        "create function wait_at_commit() returns trigger language plpgsql as
             'begin perform pg_advisory_xact_lock(1); return null; end';
         create constraint trigger wait_at_commit after insert on platform_email_code
             deferrable initially deferred for each row execute function wait_at_commit();
         select pg_advisory_lock(1)",
    )
    .await;

    let mut other = p.db.connect("postgres").await;
    tokio::select! {
        _ = ask(&p, &person.email) => panic!("the commit did not wait"),
        () = until_waiting(&mut other, 1) => {}
    }
    run(&mut p.superuser, "select pg_advisory_unlock(1)").await;

    code_for(&mut inbox, &person).await;
}

#[tokio::test]
async fn a_new_first_step_replaces_the_sign_in_of_the_browser_and_of_no_other() {
    let mut p = Platform::start().await;
    let role = p.owner_role().await;
    let person = p.person(role).await;
    let colleague = p.person(role).await;
    let mut inbox = p.inbox().await;
    let other_browser = first_step(&p, &mut inbox, &person).await;
    let old = first_step(&p, &mut inbox, &person).await;

    let code = new_code(&p, &mut inbox, &colleague).await;
    let body = json!({"email": colleague.email, "code": code});
    let request = post_with_cookie(CONFIRM_EMAIL_SIGN_IN, &old, &body);
    let new = sign_in_cookie(&send(&p.app, request).await);
    assert_ne!(old, new);
    assert_eq!(scalar::<i64>(&mut p.superuser, PENDING).await, 2);

    assert_not_under_way(&second_step(&p, &old, &person.phone.code(0)).await);
    // The code belongs to the person of the first step.
    assert_refused(&second_step(&p, &new, &person.phone.code(0)).await);
    let reply = second_step(&p, &new, &colleague.phone.code(0)).await;
    assert_eq!(ok(&reply)["staffId"], colleague.id.to_string());
    let reply = second_step(&p, &other_browser, &person.phone.code(0)).await;
    assert_eq!(ok(&reply)["staffId"], person.id.to_string());
}

#[tokio::test]
async fn a_second_step_needs_a_live_sign_in_and_uses_it_up() {
    let mut p = Platform::start().await;
    let role = p.owner_role().await;
    let person = p.person(role).await;
    let mut inbox = p.inbox().await;
    let right = person.phone.code(0);

    let without_cookie = p.post(COMPLETE_SIGN_IN, json!({"code": right})).await;
    assert_not_under_way(&without_cookie);
    let made_up = format!("{SIGN_IN_COOKIE}={}", "0a".repeat(32));
    assert_not_under_way(&second_step(&p, &made_up, &right).await);
    let session = p.owner().await;
    for name in [CONSOLE_COOKIE, SIGN_IN_COOKIE] {
        let cookie = format!("{name}={}", session.token);
        assert_not_under_way(&second_step(&p, &cookie, &right).await);
    }
    let ended = first_step(&p, &mut inbox, &person).await;
    run(
        &mut p.superuser,
        "update platform_pending_sign_in set expires_at = now()",
    )
    .await;
    assert_not_under_way(&second_step(&p, &ended, &right).await);

    // The two codes are different ones, so only the sign-in stops the later request.
    let cookie = first_step(&p, &mut inbox, &person).await;
    let requests = [&right, &person.recovery_codes[0]]
        .map(|code| post_with_cookie(COMPLETE_SIGN_IN, &cookie, &json!({"code": code})));
    let replies = p.send_at_once(requests.into(), "").await;
    let (passed, refused): (Vec<_>, Vec<_>) = replies
        .iter()
        .partition(|reply| reply.status == StatusCode::OK);
    assert_eq!((passed.len(), refused.len()), (1, 1));
    assert_not_under_way(refused[0]);
    let sessions = format!(
        "select count(*) from platform_session where staff_id = '{}'",
        person.id
    );
    assert_eq!(scalar::<i64>(&mut p.superuser, &sessions).await, 1);
}

#[tokio::test]
async fn wrong_codes_lock_the_account_and_the_first_step_still_works() {
    let mut p = Platform::start().await;
    let role = p.owner_role().await;
    let person = p.person(role).await;
    let mut inbox = p.inbox().await;
    let (right, wrong) = (person.phone.code(0), person.phone.wrong_code());
    let cookie = first_step(&p, &mut inbox, &person).await;

    // One count for both ways in.
    for _ in 0..2 {
        let body = person.credentials(PASSWORD, &wrong);
        assert_refused(&p.post(PLATFORM_SIGN_IN, body).await);
    }
    for code in [&wrong, "00000-00000", ""] {
        assert_refused(&second_step(&p, &cookie, code).await);
    }
    assert_eq!(scalar::<i32>(&mut p.superuser, COUNT).await, 5);
    let lock = "select locked_until::text from platform_staff
        where locked_until between now() + interval '14 minutes' and now() + interval '15 minutes'";
    let until: String = scalar(&mut p.superuser, lock).await;
    let written = sign_ins(&mut p).await;
    assert_eq!(written.len(), 5);
    assert_eq!(written[4], json!(["staff.sign_in_failed", "code", "email"]));

    let during_the_lock = first_step(&p, &mut inbox, &person).await;
    for code in [&right, &person.recovery_codes[0], &wrong] {
        assert_refused(&second_step(&p, &during_the_lock, code).await);
    }
    assert_eq!(scalar::<i32>(&mut p.superuser, COUNT).await, 5);
    assert_eq!(scalar::<String>(&mut p.superuser, lock).await, until);
    assert_eq!(sign_ins(&mut p).await, written);

    run(
        &mut p.superuser,
        "update platform_staff set locked_until = now() - interval '1 second'",
    )
    .await;
    ok(&second_step(&p, &during_the_lock, &right).await);
    assert_eq!(scalar::<i32>(&mut p.superuser, COUNT).await, 0);
}

#[tokio::test]
async fn a_recovery_code_is_a_second_step_once() {
    let mut p = Platform::start().await;
    let role = p.owner_role().await;
    let person = p.person(role).await;
    let mut inbox = p.inbox().await;
    let code = &person.recovery_codes[0];

    let cookie = first_step(&p, &mut inbox, &person).await;
    ok(&second_step(&p, &cookie, &code.to_lowercase()).await);
    let cookie = first_step(&p, &mut inbox, &person).await;
    assert_refused(&second_step(&p, &cookie, code).await);
    assert_eq!(
        sign_ins(&mut p).await,
        [
            json!(["staff.sign_in", "recovery_code", "email"]),
            json!(["staff.sign_in_failed", "code", "email"]),
        ]
    );
}

#[tokio::test]
async fn a_new_link_and_a_removal_end_the_codes_and_the_sign_in_under_way() {
    let mut p = Platform::start().await;
    let owner = p.owner().await;
    let role = p.role(&[]).await;
    for remove in [false, true] {
        let person = p.person(role).await;
        let mut inbox = p.inbox().await;
        let cookie = first_step(&p, &mut inbox, &person).await;
        let code = new_code(&p, &mut inbox, &person).await;

        let path = format!("/platform/staff/{}", person.id);
        let request = if remove {
            owner.send(Method::DELETE, &path, json!({}))
        } else {
            owner.send(Method::POST, &format!("{path}/setup-link"), json!({}))
        };
        assert_eq!(send(&p.app, request).await.status, StatusCode::OK);

        assert_refused(&confirm(&p, &person.email, &code).await);
        assert_not_under_way(&second_step(&p, &cookie, &person.phone.code(0)).await);
        let left: &[&str] = if remove { &[] } else { &["link"] };
        assert_eq!(access(&mut p.superuser, &person.email).await, left);
    }
}

// What a new link does, while a step of the sign-in waits for the staff row.
#[tokio::test]
async fn a_new_link_stops_each_step_that_is_under_way() {
    let mut p = Platform::start().await;
    let role = p.owner_role().await;
    let person = p.person(role).await;
    let mut inbox = p.inbox().await;
    let cookie = first_step(&p, &mut inbox, &person).await;
    let code = new_code(&p, &mut inbox, &person).await;
    run(&mut p.superuser, FIVE_MINUTES_LATER).await;

    let link =
        "update platform_staff set password_hash = null, totp_seed = null, totp_last_step = null;
        delete from platform_recovery_code;
        insert into platform_setup_link (staff_id, token_hash, totp_seed, expires_at)
        select id, sha256('token'), sha256('seed'), now() + interval '1 day' from platform_staff";
    let requests = vec![
        post_on_console(START_EMAIL_SIGN_IN, &json!({"email": person.email})),
        post_on_console(
            CONFIRM_EMAIL_SIGN_IN,
            &json!({"email": person.email, "code": code}),
        ),
        post_with_cookie(
            COMPLETE_SIGN_IN,
            &cookie,
            &json!({"code": person.phone.code(0)}),
        ),
    ];
    let replies = p.send_at_once(requests, link).await;

    assert_ok(&replies[0]);
    assert_refused(&replies[1]);
    assert_not_under_way(&replies[2]);
    assert_eq!(access(&mut p.superuser, &person.email).await, ["link"]);
}
