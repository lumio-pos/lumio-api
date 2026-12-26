// The tables of Lumio staff (`docs/contract/platform.md`): the command that makes the first Owner,
// through the built binary, the purge of the log and the end of all access after a restore. The
// rights on the tables are checked in `operator.rs` and `database.rs`.

use std::{
    process::{Command, Output, Stdio},
    time::Duration,
};

use lumio_api::Runner;
use serde_json::{Value, json};
use sqlx::PgConnection;

use crate::common::{TestDb, is_token, platform::CONSOLE_ORIGIN, run, scalar};

const EMAIL: &str = "budi@lumio.test";
const STAFF: &str = "Rina Operator";
const OPERATOR_URL: &str = "LUMIO_OPERATOR_DATABASE_URL";
const ORIGIN: &str = "LUMIO_CONSOLE_ORIGIN";

// Everybody has a code in the mailbox and a sign-in that waits for its second step.
const SIGN_IN_UNDER_WAY: &str = "insert into platform_email_code (staff_id, code_hash, expires_at)
         select id, sha256('email code'), now() + interval '10 minutes' from platform_staff;
     insert into platform_pending_sign_in (token_hash, staff_id, first_step, expires_at)
         select sha256(uuid_send(id)), id, 'email', now() + interval '10 minutes'
         from platform_staff";

// The command as it runs on the server, where `operator.env` holds both settings.
fn owner_link(test_db: &TestDb, email: &str, name: &str) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_lumio-admin"));
    command
        .args(["owner-link", "--email", email, "--name", name])
        .args(["--staff", STAFF])
        .env(OPERATOR_URL, test_db.url_text("lumio_operator"))
        .env(ORIGIN, CONSOLE_ORIGIN)
        .env_remove("LUMIO_ENV");
    command
}

// The token of the link, which is the only thing on standard output and nowhere else.
fn token_of(output: &Output) -> String {
    let errors = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{errors}");
    let printed = String::from_utf8_lossy(&output.stdout);
    let token = printed
        .strip_prefix(&format!("{CONSOLE_ORIGIN}/setup#token="))
        .and_then(|rest| rest.strip_suffix('\n'))
        .expect("one line with the link");
    assert!(is_token(token), "{printed}");
    assert!(!errors.contains(token), "{errors}");
    token.to_owned()
}

// What a person signs in to the console with, or is kept out by.
pub async fn access(superuser: &mut PgConnection, email: &str) -> Vec<String> {
    sqlx::query_scalar(
        "select kind
         from platform_staff s, lateral (
             select 'session' as kind from platform_session where staff_id = s.id
             union all select 'link' from platform_setup_link where staff_id = s.id
             union all select 'recovery code' from platform_recovery_code where staff_id = s.id
             union all select 'email code' from platform_email_code where staff_id = s.id
             union all select 'pending sign-in' from platform_pending_sign_in where staff_id = s.id
             union all select 'password' where s.password_hash is not null
             union all select 'second factor' where num_nonnulls(s.totp_seed, s.totp_last_step) > 0
             union all select 'lock' where s.failed_sign_ins > 0 or s.locked_until is not null
         ) as access
         where s.email = $1
         order by kind",
    )
    .bind(email)
    .fetch_all(superuser)
    .await
    .unwrap()
}

#[tokio::test]
async fn the_command_makes_the_first_owner_and_logs_who_ran_it() {
    let test_db = TestDb::start().await;
    let output = owner_link(&test_db, "Budi@Lumio.test", "Budi")
        .output()
        .unwrap();
    let token = token_of(&output);

    let mut superuser = test_db.connect("postgres").await;
    let (id, email, name, is_owner, link_works): (String, String, String, bool, bool) =
        sqlx::query_as(
            "select s.id::text, s.email, s.name, r.is_owner,
                    l.token_hash = sha256(convert_to($1, 'UTF8'))
                    and l.expires_at = s.created_at + interval '24 hours'
             from platform_staff s
             join platform_role r on r.id = s.role_id
             join platform_setup_link l on l.staff_id = s.id",
        )
        .bind(&token)
        .fetch_one(&mut superuser)
        .await
        .unwrap();
    assert_eq!((email.as_str(), name.as_str()), (EMAIL, "Budi"));
    assert!(is_owner);
    assert!(link_works);

    let entries: Vec<(String, String, bool, Value)> = sqlx::query_as(
        "select actor, action, num_nonnulls(staff_id, tenant_id) = 0, details from platform_audit",
    )
    .fetch_all(&mut superuser)
    .await
    .unwrap();
    let details = json!({"staffId": id, "name": "Budi", "email": EMAIL});
    let action = "staff.owner_link".to_owned();
    assert_eq!(entries, [(STAFF.to_owned(), action, true, details)]);
}

#[tokio::test]
async fn a_new_link_ends_every_access_of_that_person_and_of_nobody_else() {
    let test_db = TestDb::start().await;
    let mut superuser = test_db.connect("postgres").await;
    // Two people of the support team who have finished the set-up. Both are signed in, and wrong
    // sign-ins locked both accounts since.
    run(
        &mut superuser,
        "insert into platform_role (name, permissions) values ('Support', '{}');
         insert into platform_staff (email, name, role_id, password_hash, totp_seed, totp_last_step,
                                     failed_sign_ins, locked_until)
             select email, 'Support', r.id, 'hash', sha256('seed'), 1, 5, now() + interval '1 hour'
             from platform_role r, unnest(array['budi@lumio.test', 'siti@lumio.test']) email
             where r.name = 'Support';
         insert into platform_session (token_hash, staff_id, csrf_token, idle_expires_at, expires_at)
             select sha256(convert_to(email, 'UTF8')), id, repeat('a', 64), now() + interval '1 hour',
                    now() + interval '1 hour'
             from platform_staff;
         insert into platform_recovery_code (staff_id, code_hash)
             select id, sha256('code') from platform_staff",
    )
    .await;
    run(&mut superuser, SIGN_IN_UNDER_WAY).await;
    let id = "select id::text from platform_staff where email = 'budi@lumio.test'";
    let id_before: String = scalar(&mut superuser, id).await;

    owner_link(&test_db, EMAIL, "Budi").output().unwrap();
    let output = owner_link(&test_db, EMAIL, "Budi Baru").output().unwrap();
    let token = token_of(&output);

    let (id_after, name, is_owner, is_second_link): (String, String, bool, bool) = sqlx::query_as(
        "select s.id::text, s.name, r.is_owner, l.token_hash = sha256(convert_to($1, 'UTF8'))
         from platform_staff s
         join platform_role r on r.id = s.role_id
         join platform_setup_link l on l.staff_id = s.id",
    )
    .bind(&token)
    .fetch_one(&mut superuser)
    .await
    .unwrap();
    assert_eq!((id_after, name.as_str()), (id_before, "Budi Baru"));
    assert!(is_owner);
    assert!(is_second_link);
    assert_eq!(access(&mut superuser, EMAIL).await, ["link"]);
    assert_eq!(
        access(&mut superuser, "siti@lumio.test").await,
        [
            "email code",
            "lock",
            "password",
            "pending sign-in",
            "recovery code",
            "second factor",
            "session"
        ]
    );
}

#[tokio::test]
async fn a_wrong_value_or_setting_says_why_and_changes_nothing() {
    let test_db = TestDb::start().await;
    let command = || owner_link(&test_db, EMAIL, "Budi");
    let with = |name: &str, value: &str| {
        let mut command = command();
        command.env(name, value);
        command
    };
    let mut without_origin = command();
    without_origin.env_remove(ORIGIN);
    let refused = [
        (
            owner_link(&test_db, "budi@lumio", "Budi"),
            "the email must be",
        ),
        (owner_link(&test_db, EMAIL, " "), "the name must be"),
        (without_origin, "LUMIO_CONSOLE_ORIGIN is not set"),
        // The link would lead to a page of its own, or carry the token over plain http.
        (
            with(ORIGIN, "https://console.lumio.test/page"),
            "LUMIO_CONSOLE_ORIGIN must be an origin",
        ),
        (
            with(ORIGIN, "http://console.lumio.test"),
            "LUMIO_CONSOLE_ORIGIN must use https in production",
        ),
        // This role could write every table. The pool tries for 5 s before it gives up.
        (
            with(OPERATOR_URL, &test_db.url_text("lumio_owner")),
            "no connection to the database as lumio_operator",
        ),
    ];
    for (mut command, reason) in refused {
        let output = command.output().unwrap();
        let errors = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{reason}");
        assert!(errors.starts_with(reason), "{errors}");
        assert!(!errors.contains("budi"), "{errors}");
        assert!(output.stdout.is_empty(), "{reason}");
    }
    let mut superuser = test_db.connect("postgres").await;
    let rows =
        "select (select count(*) from platform_staff) + (select count(*) from platform_audit)";
    assert_eq!(scalar::<i64>(&mut superuser, rows).await, 0);

    let output = with(ORIGIN, "http://localhost:5173")
        .env("LUMIO_ENV", "development")
        .output()
        .unwrap();
    assert!(
        output
            .stdout
            .starts_with(b"http://localhost:5173/setup#token="),
        "{output:?}"
    );
}

#[tokio::test]
async fn a_change_of_an_owner_waits_for_the_lock_of_the_owner_role() {
    let test_db = TestDb::start().await;
    let mut superuser = test_db.connect("postgres").await;
    let mut held = test_db.connect("postgres").await;
    run(
        &mut held,
        "begin; select from platform_role where is_owner for no key update",
    )
    .await;
    let mut command = owner_link(&test_db, EMAIL, "Budi")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let waiting = "select exists (select from pg_stat_activity
         where application_name = 'lumio-admin' and wait_event_type = 'Lock'
               and datname = current_database())";
    // Not `until_waiting`: its 4 s are too short for a program that has to start and may take 5 s
    // to connect. No deadline is needed, because the command gives up by itself.
    while !scalar::<bool>(&mut superuser, waiting).await {
        if command.try_wait().unwrap().is_some() {
            let output = command.wait_with_output().unwrap();
            panic!("the command ended and was not seen to wait for the lock: {output:?}");
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    run(&mut held, "commit").await;
    token_of(&command.wait_with_output().unwrap());
}

#[tokio::test]
async fn the_hourly_purge_deletes_a_log_entry_after_3_years_and_not_before() {
    let test_db = TestDb::start().await;
    let mut superuser = test_db.connect("postgres").await;
    run(
        &mut superuser,
        "insert into platform_audit (actor, action, at)
         select actor, 'staff.sign_out', now() - interval '3 years' + due_in
         from (values ('an hour over', interval '-1 hour'), ('an hour left', interval '1 hour'))
              as entry (actor, due_in)",
    )
    .await;

    Runner::purge(test_db.database()).run_once().await;

    let left: Vec<String> = sqlx::query_scalar("select actor from platform_audit")
        .fetch_all(&mut superuser)
        .await
        .unwrap();
    assert_eq!(left, ["an hour left"]);
}

#[tokio::test]
async fn the_hourly_purge_deletes_a_code_after_a_day_and_a_pending_sign_in_at_its_end() {
    let test_db = TestDb::start().await;
    let mut superuser = test_db.connect("postgres").await;
    run(
        &mut superuser,
        "insert into platform_staff (email, name, role_id)
             select 'budi@lumio.test', 'Budi', id from platform_role;
         insert into platform_email_code (staff_id, code_hash, created_at, expires_at)
             select id, sha256('code'), at, at + interval '10 minutes'
             from platform_staff, unnest(array[now() - interval '24 hours',
                                               now() - interval '23 hours']) at;
         insert into platform_pending_sign_in (token_hash, staff_id, first_step, expires_at)
             select sha256(convert_to(at::text, 'UTF8')), id, 'email', at
             from platform_staff, unnest(array[now(), now() + interval '1 minute']) at",
    )
    .await;

    Runner::purge(test_db.database()).run_once().await;

    let left = "select (select count(*) from platform_email_code
                        where created_at > now() - interval '24 hours') * 10
                    + (select count(*) from platform_pending_sign_in where expires_at > now())";
    assert_eq!(scalar::<i64>(&mut superuser, left).await, 11);
    let all = "select (select count(*) from platform_email_code) * 10
                   + (select count(*) from platform_pending_sign_in)";
    assert_eq!(scalar::<i64>(&mut superuser, all).await, 11);
}

// After a rollback the release before makes the links, and it does not know the two tables.
#[tokio::test]
async fn the_database_ends_codes_and_pending_sign_ins_when_a_link_is_made_or_replaced() {
    let test_db = TestDb::start().await;
    let mut superuser = test_db.connect("postgres").await;
    run(
        &mut superuser,
        "insert into platform_staff (email, name, role_id)
             select email, 'Support', r.id from platform_role r,
                 unnest(array['budi@lumio.test', 'siti@lumio.test']) email",
    )
    .await;
    let mut operator = test_db.connect("lumio_operator").await;
    let link = "insert into platform_setup_link (staff_id, token_hash, totp_seed, expires_at)
        select id, sha256(uuid_send(gen_random_uuid())), sha256('seed'), now() + interval '1 day'
        from platform_staff where email = 'budi@lumio.test'
        on conflict (staff_id) do update
            set token_hash = excluded.token_hash, totp_seed = excluded.totp_seed,
                expires_at = excluded.expires_at";

    for _ in ["made", "replaced"] {
        run(&mut superuser, "delete from platform_email_code").await;
        run(&mut superuser, "delete from platform_pending_sign_in").await;
        run(&mut superuser, SIGN_IN_UNDER_WAY).await;
        run(&mut operator, link).await;
        assert_eq!(access(&mut superuser, EMAIL).await, ["link"]);
        assert_eq!(
            access(&mut superuser, "siti@lumio.test").await,
            ["email code", "pending sign-in"]
        );
    }

    // An opening of the link writes the seed only.
    run(&mut superuser, "delete from platform_email_code").await;
    run(&mut superuser, "delete from platform_pending_sign_in").await;
    run(&mut superuser, SIGN_IN_UNDER_WAY).await;
    let opening = "update platform_setup_link set totp_seed = sha256('another opening')";
    run(&mut operator, opening).await;
    assert_eq!(
        access(&mut superuser, EMAIL).await,
        ["email code", "link", "pending sign-in"]
    );
}

// The release before reads the password and the app together, so a rollback needs this.
#[tokio::test]
async fn nobody_has_a_password_without_the_authenticator_app() {
    let test_db = TestDb::start().await;
    let mut superuser = test_db.connect("postgres").await;
    let add = |password: &str, seed: &str, step: &str| {
        format!(
            "insert into platform_staff
                 (email, name, role_id, password_hash, totp_seed, totp_last_step)
             select 'budi@lumio.test', 'Budi', id, {password}, {seed}, {step} from platform_role"
        )
    };
    for (password, seed, step) in [
        ("'hash'", "null", "null"),
        ("null", "sha256('seed')", "null"),
        ("null", "null", "1"),
    ] {
        let error = sqlx::raw_sql(sqlx::AssertSqlSafe(add(password, seed, step)))
            .execute(&mut superuser)
            .await
            .unwrap_err();
        let error = error.into_database_error().unwrap();
        assert_eq!(error.constraint(), Some("platform_staff_set_up_check"));
    }
    run(&mut superuser, &add("null", "sha256('seed')", "1")).await;
}

// A restore brings back people who were removed since, so nobody keeps access.
#[tokio::test]
async fn after_a_restore_nobody_has_access_until_the_command_makes_a_link() {
    let test_db = TestDb::start().await;
    let mut superuser = test_db.connect("postgres").await;
    token_of(&owner_link(&test_db, EMAIL, "Budi").output().unwrap());
    run(
        &mut superuser,
        "update platform_staff
         set password_hash = 'hash', totp_seed = sha256('seed'), totp_last_step = 1,
             failed_sign_ins = 5, locked_until = now() + interval '1 hour';
         insert into platform_session (token_hash, staff_id, csrf_token, idle_expires_at, expires_at)
             select sha256('token'), id, repeat('a', 64), now() + interval '1 hour',
                    now() + interval '1 hour'
             from platform_staff;
         insert into platform_recovery_code (staff_id, code_hash)
             select id, sha256('code') from platform_staff",
    )
    .await;
    run(&mut superuser, SIGN_IN_UNDER_WAY).await;
    let everything = [
        "email code",
        "link",
        "lock",
        "password",
        "pending sign-in",
        "recovery code",
        "second factor",
        "session",
    ];
    assert_eq!(access(&mut superuser, EMAIL).await, everything);

    run(&mut superuser, include_str!("../../db/after_restore.sql")).await;
    assert_eq!(access(&mut superuser, EMAIL).await, Vec::<String>::new());

    token_of(&owner_link(&test_db, EMAIL, "Budi").output().unwrap());
    assert_eq!(access(&mut superuser, EMAIL).await, ["link"]);
}

// A restore can go back to a point before a migration that makes some of these tables.
#[tokio::test]
async fn the_file_for_after_a_restore_works_on_a_database_without_these_tables() {
    for version in [20261223000100, 20261226000001] {
        let test_db = TestDb::migrated_to(version).await;
        let mut superuser = test_db.connect("postgres").await;
        run(&mut superuser, "insert into tenant (name) values ('A')").await;

        run(&mut superuser, include_str!("../../db/after_restore.sql")).await;

        let counter: i64 = scalar(&mut superuser, "select v from tenant_change_seq").await;
        assert_eq!(counter, 1_000_000);
    }
}
