use serde_json::{Value, json};

use crate::common::{
    PASSWORD, SignedIn, WRONG_PASSWORD, capture_logs,
    fixture::ok,
    holds_token,
    platform::{Authenticator, COMPLETE_SETUP, PLATFORM_SIGN_IN, Platform, START_SETUP},
    run, scalar, until_waiting,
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
