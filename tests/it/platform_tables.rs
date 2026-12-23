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

use crate::common::{TestDb, run, scalar};

const ORIGIN: &str = "https://console.lumio.test";
const EMAIL: &str = "budi@lumio.test";
const STAFF: &str = "Rina Operator";
const OPERATOR_URL: &str = "LUMIO_OPERATOR_DATABASE_URL";
const CONSOLE_ORIGIN: &str = "LUMIO_CONSOLE_ORIGIN";

// The command as it runs on the server, where `operator.env` holds both settings.
fn owner_link(test_db: &TestDb, email: &str, name: &str) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_lumio-admin"));
    command
        .args(["owner-link", "--email", email, "--name", name])
        .args(["--staff", STAFF])
        .env(OPERATOR_URL, test_db.url_text("lumio_operator"))
        .env(CONSOLE_ORIGIN, ORIGIN)
        .env_remove("LUMIO_ENV");
    command
}

// The token of the link, which is the only thing on standard output and nowhere else.
fn token_of(output: &Output) -> String {
    let errors = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{errors}");
    let printed = String::from_utf8_lossy(&output.stdout);
    let token = printed
        .strip_prefix(&format!("{ORIGIN}/setup#token="))
        .and_then(|rest| rest.strip_suffix('\n'))
        .expect("one line with the link");
    assert_eq!(token.len(), 64, "{printed}");
    assert!(!errors.contains(token), "{errors}");
    token.to_owned()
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

    let entries: Vec<(String, String, Option<String>, Option<String>, Value)> = sqlx::query_as(
        "select actor, action, staff_id::text, tenant_id::text, details from platform_audit",
    )
    .fetch_all(&mut superuser)
    .await
    .unwrap();
    let details = json!({"staffId": id, "name": "Budi", "email": EMAIL});
    assert_eq!(
        entries,
        [(
            STAFF.to_owned(),
            "staff.owner_link".to_owned(),
            None,
            None,
            details
        )]
    );
}

#[tokio::test]
async fn a_new_link_ends_every_access_of_that_person_and_of_nobody_else() {
    let test_db = TestDb::start().await;
    let mut superuser = test_db.connect("postgres").await;
    // Two people of the support team who have finished the set-up. Both are signed in, and one
    // wrong password locked both accounts for new sign-ins.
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
    let id = "select id::text from platform_staff where email = 'budi@lumio.test'";
    let id_before: String = scalar(&mut superuser, id).await;

    owner_link(&test_db, EMAIL, "Budi").output().unwrap();
    let output = owner_link(&test_db, EMAIL, "Budi Baru").output().unwrap();
    let token = token_of(&output);

    let people: Vec<(String, String, bool, bool, i64, i64, Vec<bool>)> = sqlx::query_as(
        "select s.email, s.name, r.is_owner,
                num_nulls(s.password_hash, s.totp_seed, s.totp_last_step, s.locked_until) = 4
                and s.failed_sign_ins = 0,
                (select count(*) from platform_session where staff_id = s.id),
                (select count(*) from platform_recovery_code where staff_id = s.id),
                array(select token_hash = sha256(convert_to($1, 'UTF8'))
                      from platform_setup_link where staff_id = s.id)
         from platform_staff s join platform_role r on r.id = s.role_id
         order by s.email",
    )
    .bind(&token)
    .fetch_all(&mut superuser)
    .await
    .unwrap();
    assert_eq!(
        people,
        [
            // One link, and it is the second one.
            (
                EMAIL.to_owned(),
                "Budi Baru".to_owned(),
                true,
                true,
                0,
                0,
                vec![true]
            ),
            (
                "siti@lumio.test".to_owned(),
                "Support".to_owned(),
                false,
                false,
                1,
                1,
                vec![]
            ),
        ]
    );
    assert_eq!(scalar::<String>(&mut superuser, id).await, id_before);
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
    without_origin.env_remove(CONSOLE_ORIGIN);
    let refused = [
        (
            owner_link(&test_db, "budi@lumio", "Budi"),
            "the email must be",
        ),
        (owner_link(&test_db, EMAIL, " "), "the name must be"),
        (without_origin, "LUMIO_CONSOLE_ORIGIN is not set"),
        // The link would lead to a page of its own, or carry the token over plain http.
        (
            with(CONSOLE_ORIGIN, "https://console.lumio.test/page"),
            "LUMIO_CONSOLE_ORIGIN must be an origin",
        ),
        (
            with(CONSOLE_ORIGIN, "http://console.lumio.test"),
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

    let output = with(CONSOLE_ORIGIN, "http://localhost:5173")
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
async fn two_commands_at_once_leave_one_account_with_the_link_of_the_last() {
    let test_db = TestDb::start().await;
    let mut superuser = test_db.connect("postgres").await;
    // The lock that every change of an Owner takes first, held until both commands wait for it.
    let mut held = test_db.connect("postgres").await;
    run(
        &mut held,
        "begin; select from platform_role where is_owner for no key update",
    )
    .await;
    let names = ["Budi Satu", "Budi Dua"];
    let commands = names.map(|name| {
        owner_link(&test_db, EMAIL, name)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    });
    // The statement timeout of the command is 5 s, so the wait for the lock is polled up to that.
    let mut waiting = 0;
    for _ in 0..100 {
        waiting = scalar::<i64>(
            &mut superuser,
            "select count(*) from pg_stat_activity
             where application_name = 'lumio-admin' and wait_event_type = 'Lock'
               and datname = current_database()",
        )
        .await;
        if waiting == 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    run(&mut held, "commit").await;
    let tokens = commands.map(|command| token_of(&command.wait_with_output().unwrap()));
    assert_eq!(waiting, 2, "the commands did not run at the same moment");

    let accounts: Vec<(String, Option<Vec<u8>>)> = sqlx::query_as(
        "select s.name, l.token_hash
         from platform_staff s left join platform_setup_link l on l.staff_id = s.id",
    )
    .fetch_all(&mut superuser)
    .await
    .unwrap();
    let [(name, Some(stored))] = accounts.as_slice() else {
        panic!("one account with a link: {accounts:?}");
    };
    // The name and the link are of the same command, so the two did not mix.
    let last = names.iter().position(|typed| typed == name).unwrap();
    let hash: Vec<u8> = sqlx::query_scalar("select sha256(convert_to($1, 'UTF8'))")
        .bind(&tokens[last])
        .fetch_one(&mut superuser)
        .await
        .unwrap();
    assert_eq!(stored, &hash);
    assert_eq!(
        scalar::<i64>(&mut superuser, "select count(*) from platform_audit").await,
        2
    );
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

// What somebody signs in to the console with, or is kept out by.
async fn access(superuser: &mut PgConnection) -> Vec<String> {
    sqlx::query_scalar(
        "select kind from (
             select 'session' as kind from platform_session
             union all select 'link' from platform_setup_link
             union all select 'recovery code' from platform_recovery_code
             union all select 'password' from platform_staff where password_hash is not null
             union all select 'second factor' from platform_staff
                 where num_nonnulls(totp_seed, totp_last_step) > 0
             union all select 'lock' from platform_staff
                 where failed_sign_ins > 0 or locked_until is not null
         ) as access order by kind",
    )
    .fetch_all(superuser)
    .await
    .unwrap()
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
    let everything = [
        "link",
        "lock",
        "password",
        "recovery code",
        "second factor",
        "session",
    ];
    assert_eq!(access(&mut superuser).await, everything);

    run(&mut superuser, include_str!("../../db/after_restore.sql")).await;
    assert_eq!(access(&mut superuser).await, Vec::<String>::new());

    token_of(&owner_link(&test_db, EMAIL, "Budi").output().unwrap());
    assert_eq!(access(&mut superuser).await, ["link"]);
}
