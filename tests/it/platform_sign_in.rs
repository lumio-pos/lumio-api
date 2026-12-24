use axum::http::{StatusCode, header};
use lumio_api::{AppParts, Console, ConsoleKey, PinIterations};
use serde_json::{Value, json};

use crate::common::{
    APP_SIGN_IN, EMAIL, NEW_PASSWORD, PASSWORD, Reply, SIGN_IN, SignedIn, WRONG_PASSWORD, app_of,
    app_parts, assert_error, assert_sign_in_refused,
    fixture::{Fixture, id, ok},
    platform::{
        COMPLETE_SETUP, PLATFORM_SIGN_IN, Person, Platform, console, operator_database,
        post_on_console, read_session,
    },
    post_json, run, scalar, send, until_waiting,
};

const SESSIONS: &str = "select count(*) from platform_session";
const COUNT: &str = "select failed_sign_ins from platform_staff";
const LOCK: &str = "select locked_until::text from platform_staff";

fn assert_refused(reply: &Reply) {
    assert_error(reply, StatusCode::UNAUTHORIZED, "E-700001", "_root");
    assert!(!reply.headers.contains_key(header::SET_COOKIE));
}

async fn sign_in(p: &Platform, person: &Person, password: &str, code: &str) -> Reply {
    p.post(PLATFORM_SIGN_IN, person.credentials(password, code))
        .await
}

// The factors that the log names for this action, oldest first.
async fn factors(p: &mut Platform, action: &str) -> Vec<Value> {
    p.log()
        .await
        .into_iter()
        .filter(|entry| entry.0 == action)
        .map(|entry| entry.3["factor"].clone())
        .collect()
}

#[tokio::test]
async fn every_refusal_gives_the_same_answer_and_only_the_log_says_what_was_wrong() {
    let mut p = Platform::start().await;
    let owner_role = p.owner_role().await;
    let other_role = p.role(&["invoices.view"]).await;
    let invited = p.invite(other_role).await;
    let mut refusals = vec![
        p.post(
            PLATFORM_SIGN_IN,
            json!({"email": "nobody@lumio.test", "password": PASSWORD, "code": "123456"}),
        )
        .await,
        p.post(
            PLATFORM_SIGN_IN,
            json!({"email": invited.email, "password": PASSWORD, "code": "123456"}),
        )
        .await,
    ];

    for role in [owner_role, other_role] {
        let person = p.person(role).await;
        let (right, wrong) = (person.phone.code(0), person.phone.wrong_code());
        for (password, code) in [
            (PASSWORD, ""),
            (PASSWORD, "12345"),
            (PASSWORD, &wrong),
            (WRONG_PASSWORD, &right),
            (WRONG_PASSWORD, &wrong),
            ("short", &right),
        ] {
            refusals.push(sign_in(&p, &person, password, code).await);
        }
        let not_an_email = json!({"email": "nobody", "password": PASSWORD, "code": right});
        refusals.push(p.post(PLATFORM_SIGN_IN, not_an_email).await);

        ok(&sign_in(&p, &person, PASSWORD, &right).await);
        for used_or_older in [&right, &person.phone.code(-1)] {
            refusals.push(sign_in(&p, &person, PASSWORD, used_or_older).await);
        }

        p.forget_used_codes().await;
        run(
            &mut p.superuser,
            "update platform_staff set locked_until = now() + interval '1 minute'",
        )
        .await;
        refusals.push(sign_in(&p, &person, PASSWORD, &right).await);
    }

    let comparable = |reply: &Reply| {
        let mut headers = reply.headers.clone();
        headers.remove("x-request-id");
        (reply.status, headers, reply.body.clone())
    };
    for refusal in &refusals {
        assert_refused(refusal);
        assert_eq!(comparable(refusal), comparable(&refusals[0]));
    }
    assert_eq!(scalar::<i64>(&mut p.superuser, SESSIONS).await, 2);
    // It has no entry for an email that may be anybody's, an account that nobody can use now, or a
    // value that cannot be an email or a password.
    let of_one_person = ["code", "code", "code", "password", "both", "code", "code"];
    assert_eq!(
        factors(&mut p, "staff.sign_in_failed").await,
        [of_one_person, of_one_person].concat()
    );

    let no_code = json!({"email": EMAIL, "password": PASSWORD});
    let reply = p.post(PLATFORM_SIGN_IN, no_code).await;
    assert_error(&reply, StatusCode::BAD_REQUEST, "E-100005", "_root");
}

// One email may have an account on both sides, and nothing of one works on the other.
#[tokio::test]
async fn an_account_of_a_shop_does_not_open_the_console_nor_the_other_way_round() {
    let f = Fixture::signed_up().await;
    let mut p = Platform::on(f.db).await;
    let role = p.owner_role().await;
    let invited = p.invite(role).await;
    let phone = p.open(&invited).await;
    let body = invited.finish(NEW_PASSWORD, &phone.code(0));
    ok(&p.post(COMPLETE_SETUP, body).await);
    run(
        &mut p.superuser,
        &format!("update platform_staff set email = '{EMAIL}'"),
    )
    .await;

    let of_shop = json!({"email": EMAIL, "password": PASSWORD, "code": phone.code(1)});
    assert_refused(&p.post(PLATFORM_SIGN_IN, of_shop).await);
    let of_console = json!({"email": EMAIL, "password": NEW_PASSWORD, "code": phone.code(1)});
    for path in [SIGN_IN, APP_SIGN_IN] {
        assert_sign_in_refused(&post_json(&p.app, path, of_console.clone()).await);
    }
    ok(&p.post(PLATFORM_SIGN_IN, of_console).await);
}

#[tokio::test]
async fn of_two_sign_ins_with_one_code_at_once_one_passes() {
    let mut p = Platform::start().await;
    let role = p.owner_role().await;
    let person = p.person(role).await;

    for code in [&person.phone.code(0), &person.recovery_codes[0]] {
        let request = || post_on_console(PLATFORM_SIGN_IN, &person.credentials(PASSWORD, code));
        let replies = p.send_at_once(vec![request(), request()], "").await;
        let refused: Vec<_> = replies
            .iter()
            .filter(|reply| reply.status != StatusCode::OK)
            .collect();
        assert_eq!(refused.len(), 1, "{code}");
        assert_refused(refused[0]);
    }
    assert_eq!(scalar::<i64>(&mut p.superuser, SESSIONS).await, 2);
}

#[tokio::test]
async fn a_recovery_code_works_once_and_a_wrong_password_does_not_use_it_up() {
    let mut p = Platform::start().await;
    let role = p.owner_role().await;
    let person = p.person(role).await;
    let colleague = p.person(role).await;
    let code = &person.recovery_codes[0];

    assert_refused(&sign_in(&p, &person, WRONG_PASSWORD, code).await);
    assert_refused(&sign_in(&p, &colleague, PASSWORD, code).await);
    // As a person may type it.
    let typed = format!(" {} ", code.to_lowercase().replace('-', " "));
    ok(&sign_in(&p, &person, PASSWORD, &typed).await);
    assert_refused(&sign_in(&p, &person, PASSWORD, code).await);
    ok(&sign_in(&p, &person, PASSWORD, &person.recovery_codes[1]).await);

    assert_eq!(
        factors(&mut p, "staff.sign_in").await,
        ["recovery_code", "recovery_code"]
    );
    assert_eq!(
        factors(&mut p, "staff.sign_in_failed").await,
        ["password", "code", "code"]
    );
}

// A used recovery code is gone for good, so a sign-in that fails half-way must leave it.
#[tokio::test]
async fn a_sign_in_that_the_database_breaks_off_does_not_use_the_code_up() {
    let mut p = Platform::start().await;
    let role = p.owner_role().await;
    let person = p.person(role).await;
    let code = &person.recovery_codes[0];

    // The role is read last, for the session in the answer.
    run(&mut p.superuser, "begin; lock table platform_role").await;
    let mut other = p.db.connect("postgres").await;
    let break_off = async {
        until_waiting(&mut other, 1).await;
        run(
            &mut other,
            "select pg_terminate_backend(pid) from pg_stat_activity
             where wait_event_type = 'Lock' and datname = current_database()",
        )
        .await;
    };
    let (reply, ()) = tokio::join!(sign_in(&p, &person, PASSWORD, code), break_off);
    assert_error(&reply, StatusCode::SERVICE_UNAVAILABLE, "E-100004", "_root");
    run(&mut p.superuser, "rollback").await;

    ok(&sign_in(&p, &person, PASSWORD, code).await);
}

// Or anybody who knows the email of the only Owner could keep the console closed.
#[tokio::test]
async fn whoever_knows_only_the_email_locks_nobody_out() {
    let mut p = Platform::start().await;
    let role = p.owner_role().await;
    let person = p.person(role).await;
    let wrong_code = person.phone.wrong_code();
    for _ in 0..4 {
        assert_refused(&sign_in(&p, &person, PASSWORD, &wrong_code).await);
    }

    for code in [wrong_code.as_str(), "00000-00000", "", "-", "0"]
        .into_iter()
        .cycle()
        .take(10)
    {
        assert_refused(&sign_in(&p, &person, WRONG_PASSWORD, code).await);
    }
    assert_eq!(scalar::<i32>(&mut p.superuser, COUNT).await, 4);
    let both = |factors: Vec<Value>| factors.iter().filter(|factor| *factor == "both").count();
    // Five in 15 minutes are enough to see it, and more would let anybody fill the log.
    assert_eq!(both(factors(&mut p, "staff.sign_in_failed").await), 5);
    run(
        &mut p.superuser,
        "update platform_audit set at = at - interval '15 minutes'",
    )
    .await;
    assert_refused(&sign_in(&p, &person, WRONG_PASSWORD, &wrong_code).await);
    assert_eq!(both(factors(&mut p, "staff.sign_in_failed").await), 6);

    ok(&sign_in(&p, &person, PASSWORD, &person.phone.code(0)).await);
    assert_eq!(scalar::<i32>(&mut p.superuser, COUNT).await, 0);
}

#[tokio::test]
async fn five_failures_with_one_right_factor_lock_the_account_for_15_minutes() {
    let mut p = Platform::start().await;
    let role = p.owner_role().await;
    let person = p.person(role).await;
    let before = SignedIn::of(&sign_in(&p, &person, PASSWORD, &person.recovery_codes[0]).await);
    let right = person.phone.code(0);
    let wrong_code = person.phone.wrong_code();

    for (password, code) in [
        (PASSWORD, &wrong_code),
        (WRONG_PASSWORD, &right),
        (PASSWORD, &wrong_code),
        (WRONG_PASSWORD, &person.recovery_codes[1]),
        (PASSWORD, &wrong_code),
    ] {
        assert_eq!(scalar::<Option<String>>(&mut p.superuser, LOCK).await, None);
        assert_refused(&sign_in(&p, &person, password, code).await);
    }
    let until: String = scalar(&mut p.superuser, LOCK).await;
    let in_15_minutes: bool = scalar(
        &mut p.superuser,
        "select locked_until between now() + interval '14 minutes' and now() + interval '15 minutes'
         from platform_staff",
    )
    .await;
    assert!(in_15_minutes);

    // Nothing opens it, nothing makes it longer and nothing more is written.
    for (password, code) in [(PASSWORD, &right), (PASSWORD, &wrong_code)] {
        assert_refused(&sign_in(&p, &person, password, code).await);
    }
    assert_eq!(scalar::<String>(&mut p.superuser, LOCK).await, until);
    assert_eq!(
        factors(&mut p, "staff.sign_in_failed").await,
        ["code", "password", "code", "password", "code"]
    );
    // Whoever is signed in stays so.
    ok(&send(&p.app, read_session(&before.cookie)).await);

    // A lock that has ended starts the count again.
    run(
        &mut p.superuser,
        "update platform_staff set locked_until = now() - interval '1 second'",
    )
    .await;
    assert_refused(&sign_in(&p, &person, PASSWORD, &wrong_code).await);
    assert_eq!(scalar::<i32>(&mut p.superuser, COUNT).await, 1);
    ok(&sign_in(&p, &person, PASSWORD, &right).await);
    assert_eq!(scalar::<i32>(&mut p.superuser, COUNT).await, 0);
}

// Refused without a password check, an email that nobody has would answer tens of milliseconds
// sooner. Two PIN sets of a shop hold the permits that every check needs, for about half a second
// each in a debug build.
#[tokio::test]
async fn an_email_that_nobody_has_costs_a_password_check_too() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    let cashier = f.role_id("Cashier").await;
    f.create_profile(&owner, 1, &cashier, &[]).await;
    f.app = app_of(AppParts {
        pin_iterations: PinIterations::new(50_000).unwrap(),
        console: Some(console(operator_database(&f.db.url("lumio_operator")))),
        ..app_parts(f.db.database())
    });

    let set_pins = async || {
        let mut done = 0;
        while done < 10 {
            let pin = json!({"pin": "482916"});
            let reply = f.put(&format!("/staff/{}/pin", id(1)), &owner, &pin).await;
            done += i32::from(reply.status == StatusCode::OK);
        }
    };
    let sign_in_until_busy = async {
        let nobody = json!({"email": "nobody@lumio.test", "password": PASSWORD, "code": "123456"});
        loop {
            let reply = send(&f.app, post_on_console(PLATFORM_SIGN_IN, &nobody)).await;
            if reply.status != StatusCode::UNAUTHORIZED {
                break reply;
            }
        }
    };
    let reply = tokio::select! {
        reply = sign_in_until_busy => reply,
        _ = async { tokio::join!(set_pins(), set_pins()) } => panic!("no password was checked"),
    };
    assert_error(&reply, StatusCode::TOO_MANY_REQUESTS, "E-110009", "_root");
}

// The password is checked before the row is locked, so the row can change in between.
#[tokio::test]
async fn a_sign_in_that_waits_while_the_password_changes_is_refused() {
    let mut p = Platform::start().await;
    let role = p.owner_role().await;
    let person = p.person(role).await;

    let body = person.credentials(PASSWORD, &person.phone.code(0));
    let replies = p
        .send_at_once(
            vec![post_on_console(PLATFORM_SIGN_IN, &body)],
            "update platform_staff set password_hash = 'the hash of another password'",
        )
        .await;
    assert_refused(&replies[0]);
    assert_eq!(scalar::<i64>(&mut p.superuser, SESSIONS).await, 0);
}

// The answer to a key that leaked (`docs/runbook.md`, "Rotating secrets").
#[tokio::test]
async fn a_new_server_key_ends_every_second_factor_and_recovery_code() {
    let mut p = Platform::start().await;
    let role = p.owner_role().await;
    let person = p.person(role).await;
    let with_new_key = app_of(AppParts {
        console: Some(Console {
            key: ConsoleKey::parse(&"0b5e55ed".repeat(8)).unwrap(),
            ..console(operator_database(&p.db.url("lumio_operator")))
        }),
        ..app_parts(p.db.database())
    });

    for code in [&person.phone.code(0), &person.recovery_codes[0]] {
        let request = || post_on_console(PLATFORM_SIGN_IN, &person.credentials(PASSWORD, code));
        assert_refused(&send(&with_new_key, request()).await);
        ok(&send(&p.app, request()).await);
    }
}
