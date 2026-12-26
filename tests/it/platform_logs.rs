use serde_json::{Value, json};

use crate::common::{
    PASSWORD, SignedIn, WRONG_PASSWORD, capture_logs,
    fixture::ok,
    holds_token,
    platform::{
        Authenticator, COMPLETE_SETUP, COMPLETE_SIGN_IN, CONFIRM_EMAIL_SIGN_IN, PLATFORM_SIGN_IN,
        Platform, START_EMAIL_SIGN_IN, START_SETUP, cookies_set, post_with_cookie,
    },
    run, scalar, send, until_waiting,
};

const NOBODY: &str = "nobody@lumio.test";

// `deploy/bin/check-journal` raises an incident for every ERROR line. The journal is read by more
// people than the log of the console, so neither may hold a secret, and only the log of the console
// tells who tried.
#[tokio::test]
async fn a_lock_writes_the_only_line_and_no_line_or_entry_holds_a_secret() {
    let (logs, _default) = capture_logs();

    let mut p = Platform::start().await;
    let role = p.owner_role().await;
    let invited = p.invite(role).await;
    let opened = p.post(START_SETUP, json!({"token": invited.token})).await;
    let secret = ok(&opened)["secret"].as_str().unwrap();
    let phone = Authenticator::with_secret(secret);
    let (used, next, wrong) = (phone.code(0), phone.code(1), phone.wrong_code());
    p.post(COMPLETE_SETUP, invited.finish(PASSWORD, &wrong))
        .await;
    let finished = p
        .post(COMPLETE_SETUP, invited.finish(PASSWORD, &used))
        .await;
    let recovery_codes: Vec<String> =
        serde_json::from_value(ok(&finished)["recoveryCodes"].clone()).unwrap();

    let sign_in = |email: &str, password: &str, code: &str| {
        let body = json!({"email": email, "password": password, "code": code});
        p.post(PLATFORM_SIGN_IN, body)
    };
    sign_in(NOBODY, PASSWORD, &next).await;
    sign_in(&invited.email, WRONG_PASSWORD, &wrong).await;
    let by_phone = SignedIn::of(&sign_in(&invited.email, PASSWORD, &next).await);
    let by_code = SignedIn::of(&sign_in(&invited.email, PASSWORD, &recovery_codes[0]).await);
    // The fifth locks, and the sixth finds the lock.
    for _ in 0..6 {
        sign_in(&invited.email, PASSWORD, &wrong).await;
    }

    let journal = logs.text();
    let own_lines: Vec<Value> = journal
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|line| line["target"].as_str().unwrap().starts_with("lumio_api"))
        .collect();
    let [lock] = &own_lines[..] else {
        panic!("{own_lines:?}");
    };
    assert_eq!(lock["level"], "ERROR");
    assert_eq!(
        lock["fields"],
        json!({
            "message": "a staff account of the console is locked for 15 minutes after 5 sign-ins with one right factor",
            "staff_id": invited.id.to_string(),
        })
    );

    let entries: String = scalar(
        &mut p.superuser,
        "select string_agg(platform_audit::text, ' ') from platform_audit",
    )
    .await;
    assert!(entries.contains("staff.sign_in_failed"), "{entries}");
    let mut secrets = vec![
        invited.token.as_str(),
        secret,
        PASSWORD,
        WRONG_PASSWORD,
        &by_phone.token,
        &by_phone.csrf,
        &by_code.token,
        &by_code.csrf,
        &invited.email,
        NOBODY,
    ];
    secrets.extend(recovery_codes.iter().map(String::as_str));
    for text in [&journal, &entries] {
        for secret in &secrets {
            assert!(!text.contains(secret), "{secret} is in {text}");
        }
        for code in [&used, &next, &wrong] {
            assert!(!holds_token(text, code), "{code} is in {text}");
        }
    }
}

// The line is the only sign that somebody has one factor right. A client that hangs up ends its
// request wherever that waits, and the last wait is the commit.
#[tokio::test]
async fn a_client_that_hangs_up_at_the_lock_does_not_keep_the_line_away() {
    let (logs, _default) = capture_logs();

    let mut p = Platform::start().await;
    let role = p.owner_role().await;
    let person = p.person(role).await;
    let wrong = person.credentials(PASSWORD, &person.phone.wrong_code());
    for _ in 0..4 {
        p.post(PLATFORM_SIGN_IN, wrong.clone()).await;
    }
    run(
        &mut p.superuser,
        "create function wait_at_commit() returns trigger language plpgsql as
             'begin perform pg_advisory_xact_lock(1); return null; end';
         create constraint trigger wait_at_commit after update on platform_staff
             deferrable initially deferred for each row execute function wait_at_commit();
         select pg_advisory_lock(1)",
    )
    .await;

    let mut other = p.db.connect("postgres").await;
    tokio::select! {
        _ = p.post(PLATFORM_SIGN_IN, wrong) => panic!("the commit did not wait"),
        () = until_waiting(&mut other, 1) => {}
    }

    assert_eq!(logs.text().matches(r#""level":"ERROR""#).count(), 1);
}

// The statements in a part of the journal, in their order. The pool resets a connection after the
// answer has gone out, so that one is left out.
fn statements(journal: &str) -> Vec<String> {
    journal
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|line| line["target"] == "sqlx::query")
        .map(|line| {
            let fields = &line["fields"];
            format!("{}{}", fields["summary"], fields["db.statement"])
        })
        .filter(|statement| !statement.contains("close all"))
        .collect()
}

// Each statement is a round trip, so one more or one less would show in the time of the answer who
// has an account and which part was wrong.
#[tokio::test]
async fn every_refusal_runs_the_same_statements() {
    let (logs, _default) = capture_logs();

    let mut p = Platform::start().await;
    let role = p.owner_role().await;
    let unfinished = p.invite(role).await.email;
    let locked = p.person(role).await.email;
    run(
        &mut p.superuser,
        "update platform_staff set locked_until = now() + interval '1 minute'
         where password_hash is not null",
    )
    .await;
    let person = p.person(role).await;

    let refuse = async |email: &str, password: &str, code: &str| {
        let before = logs.text().len();
        let body = json!({"email": email, "password": password, "code": code});
        assert_eq!(p.post(PLATFORM_SIGN_IN, body).await.status, 401, "{email}");
        statements(&logs.text()[before..])
    };
    for (right, wrong) in [
        (person.phone.code(0), person.phone.wrong_code()),
        (person.recovery_codes[0].clone(), "00000-00000".to_owned()),
    ] {
        let of_nobody = refuse(NOBODY, PASSWORD, &wrong).await;
        assert!(of_nobody.len() > 4, "{of_nobody:?}");
        for (email, password, code) in [
            (&unfinished, PASSWORD, &wrong),
            (&locked, PASSWORD, &wrong),
            (&person.email, WRONG_PASSWORD, &wrong),
            (&person.email, WRONG_PASSWORD, &right),
            (&person.email, PASSWORD, &wrong),
        ] {
            assert_eq!(refuse(email, password, code).await, of_nobody, "{email}");
        }
    }
}

// The journal gets one line, at the 30th code of a day, and it raises an alert.
#[tokio::test]
async fn the_30th_email_code_writes_a_line_and_no_line_holds_a_code_a_token_or_an_address() {
    let (logs, _default) = capture_logs();

    let mut p = Platform::start().await;
    let role = p.owner_role().await;
    let person = p.person(role).await;
    let mut inbox = p.inbox().await;
    run(
        &mut p.superuser,
        "insert into platform_email_code (staff_id, code_hash, created_at, expires_at)
         select id, sha256('code'), now() - interval '1 hour', now() - interval '50 minutes'
         from platform_staff, generate_series(1, 28)",
    )
    .await;

    let mut secrets = vec![person.email.clone(), NOBODY.to_owned()];
    for errors in [0, 1] {
        for email in [NOBODY, &person.email] {
            p.post(START_EMAIL_SIGN_IN, json!({"email": email})).await;
        }
        let mail = inbox.mail().await;
        let (_, rest) = mail.text.split_once("console is ").unwrap();
        let code = &rest[..12];
        for (email, code) in [(NOBODY, code), (&person.email, "7K2-M9QX-B4T")] {
            let body = json!({"email": email, "code": code});
            assert_eq!(p.post(CONFIRM_EMAIL_SIGN_IN, body).await.status, 401);
        }
        let body = json!({"email": person.email, "code": code});
        let confirmed = p.post(CONFIRM_EMAIL_SIGN_IN, body).await;
        let (cookie, _) = cookies_set(&confirmed)[0].split_once(';').unwrap();
        for typed in [&person.phone.wrong_code(), &person.recovery_codes[errors]] {
            let body = json!({"code": typed});
            send(&p.app, post_with_cookie(COMPLETE_SIGN_IN, cookie, &body)).await;
        }
        secrets.extend([code.to_owned(), code.replace('-', "")]);
        secrets.push(cookie.split_once('=').unwrap().1.to_owned());
        secrets.push(person.recovery_codes[errors].clone());
        assert_eq!(
            logs.text().matches(r#""level":"ERROR""#).count(),
            errors,
            "{}",
            logs.text()
        );
    }

    let journal = logs.text();
    let line: Value = journal
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .find(|line| line["level"] == "ERROR")
        .unwrap();
    assert_eq!(
        line["fields"],
        json!({
            "message": "a staff account of the console got 30 sign-in codes by email in 24 hours and gets no more for now",
            "staff_id": person.id.to_string(),
        })
    );
    let entries: String = scalar(
        &mut p.superuser,
        "select string_agg(platform_audit::text, ' ') from platform_audit",
    )
    .await;
    for secret in &secrets {
        assert!(!journal.contains(secret), "{secret} is in {journal}");
        assert!(!entries.contains(secret), "{secret} is in {entries}");
    }
}

// As `every_refusal_runs_the_same_statements`, for the two calls that anybody can send with an
// address.
#[tokio::test]
async fn an_email_code_runs_the_same_statements_for_everybody() {
    let (logs, _default) = capture_logs();

    let mut p = Platform::start().await;
    let role = p.owner_role().await;
    let unfinished = p.invite(role).await.email;
    let person = p.person(role).await.email;

    let post = async |path: &str, body: Value| {
        let before = logs.text().len();
        p.post(path, body).await;
        statements(&logs.text()[before..])
    };
    let of_nobody = post(START_EMAIL_SIGN_IN, json!({"email": NOBODY})).await;
    assert_eq!(of_nobody.len(), 4, "{of_nobody:?}");
    // The person gets a code first, and then none because that one still works.
    for email in [&unfinished, &person, &person] {
        let sent = post(START_EMAIL_SIGN_IN, json!({"email": email})).await;
        assert_eq!(sent, of_nobody, "{email}");
    }

    let confirm = |email: &str, code: &str| {
        post(CONFIRM_EMAIL_SIGN_IN, json!({"email": email, "code": code}))
    };
    let of_nobody = confirm(NOBODY, "7K2-M9QX-B4T").await;
    assert!(of_nobody.len() >= 2, "{of_nobody:?}");
    for (email, code) in [
        (NOBODY, "no code"),
        (&unfinished, "7K2-M9QX-B4T"),
        (&person, "7K2-M9QX-B4T"),
        (&person, "no code"),
    ] {
        assert_eq!(confirm(email, code).await, of_nobody, "{email}");
    }
}
