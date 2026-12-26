use std::{
    sync::{
        Arc,
        atomic::{AtomicU32, Ordering},
    },
    time::Duration,
};

use lumio_api::{Job, JobError, JobOutcome, JobReport, Runner};
use sea_orm::DbErr;
use sqlx::{PgConnection, Row};
use tokio::{
    sync::{Semaphore, mpsc, watch},
    time::{Instant, sleep, sleep_until},
};

use crate::common::{TestDb, run, scalar};

const HOUR: Duration = Duration::from_secs(3600);
const WAIT: Duration = Duration::from_secs(10);

struct Tenant {
    id: String,
    outlet: String,
    owner: String,
}

// As the superuser, which bypasses row-level security: seeding is not the code under test.
async fn tenant(superuser: &mut PgConnection, name: &str) -> Tenant {
    let row = sqlx::query(
        "with t as (insert into tenant (name) values ($1) returning id),
              l as (insert into legal_entity (tenant_id, name)
                    select id, 'PT ' || $1 from t returning tenant_id, id),
              o as (insert into outlet (tenant_id, legal_entity_id, name, time_zone)
                    select tenant_id, id, $1 || ' Pusat', 'Asia/Jakarta' from l
                    returning tenant_id, id),
              r as (insert into role (tenant_id, name, is_owner, permissions)
                    select id, 'Owner', true, '{sales.sell}' from t returning tenant_id, id),
              s as (insert into staff (tenant_id, name, role_id, has_all_outlets)
                    select tenant_id, 'Pemilik ' || $1, id, true from r returning tenant_id, id)
         select t.id::text as tenant, o.id::text as outlet, s.id::text as staff
         from t, o, s",
    )
    .bind(name)
    .fetch_one(superuser)
    .await
    .unwrap();
    Tenant {
        id: row.get("tenant"),
        outlet: row.get("outlet"),
        owner: row.get("staff"),
    }
}

impl Tenant {
    // Expires `expires` from now, which is negative for a code that has expired.
    async fn code(&self, superuser: &mut PgConnection, handle: &str, expires: &str) {
        run(
            superuser,
            &format!(
                "insert into device_enrolment_code
                     (tenant_id, outlet_id, handle, secret_hash, expires_at, created_by)
                 values ('{}', '{}', '{handle}', sha256('secret'), now() + interval '{expires}', '{}')",
                self.id, self.outlet, self.owner
            ),
        )
        .await;
    }

    // A change of the tenant at `version`, `age` from now, which is negative for one in the past.
    // The counter ends at the highest version, as a writer leaves it.
    async fn change(&self, superuser: &mut PgConnection, version: i64, action: &str, age: &str) {
        run(
            superuser,
            &format!(
                "insert into tenant_change_seq (tenant_id, v) values ('{0}', {version})
                 on conflict (tenant_id) do update set v = greatest(tenant_change_seq.v, {version});
                 insert into sync_change
                     (tenant_id, entity, record_id, scope_outlet_id, action, version, changed_at)
                 values ('{0}', 'role', gen_random_uuid(), '{0}', '{action}', {version},
                         now() + interval '{age}')",
                self.id
            ),
        )
        .await;
    }

    // `ended_by` is the column that ends the invitation, or none for a pending one.
    async fn invitation(
        &self,
        superuser: &mut PgConnection,
        token: &str,
        expires: &str,
        ended_by: Option<&str>,
    ) {
        run(
            superuser,
            &format!(
                "insert into invitation
                     (id, tenant_id, staff_id, email, token_hash, expires_at, created_by, create_hash)
                 values (gen_random_uuid(), '{0}', '{1}', 'dewi@example.test', sha256('{token}'),
                         now() + interval '{expires}', '{1}', sha256('create'))",
                self.id, self.owner
            ),
        )
        .await;
        if let Some(column) = ended_by {
            run(
                superuser,
                &format!(
                    "update invitation set {column} = now()
                     where tenant_id = '{}' and token_hash = sha256('{token}')",
                    self.id
                ),
            )
            .await;
        }
    }
}

fn rows(report: &JobReport) -> i64 {
    match report.outcome {
        JobOutcome::Done { rows, .. } => rows,
        _ => panic!("job {} did not finish", report.name),
    }
}

async fn texts(superuser: &mut PgConnection, sql: &str) -> Vec<String> {
    sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_owned()))
        .fetch_all(superuser)
        .await
        .unwrap()
}

#[tokio::test]
async fn the_purge_removes_only_what_is_expired() {
    let test_db = TestDb::start().await;
    let mut superuser = test_db.connect("postgres").await;
    let a = tenant(&mut superuser, "Warung A").await;

    run(
        &mut superuser,
        &format!(
            "with a as (insert into account (tenant_id, email, password_hash)
                        values ('{}', 'siti@example.test', 'hash') returning id, tenant_id)
             insert into credential (tenant_id, account_id, kind, token_hash, csrf_token, family_id,
                                     rotated_at, last_used_at, idle_expires_at, expires_at)
             select a.tenant_id, a.id, c.kind, sha256(convert_to(c.name, 'UTF8')),
                    case when c.kind = 'web_session' then repeat('a', 64) end,
                    case when c.kind <> 'web_session' then gen_random_uuid() end,
                    c.rotated_at, now(), now() + c.idle, now() + c.expires
             from a, (values
                 ('expired', 'web_session', null::timestamptz, interval '-2 hours', interval '-1 hour'),
                 ('live', 'web_session', null, interval '1 hour', interval '2 hours'),
                 -- Kept until its own expiry, because a replay of it must still be seen.
                 ('rotated', 'app_refresh', now(), interval '1 hour', interval '2 hours'),
                 ('rotated and expired', 'app_refresh', now(), interval '-2 hours', interval '-1 hour')
             ) as c (name, kind, rotated_at, idle, expires)",
            a.id
        ),
    )
    .await;
    run(
        &mut superuser,
        "insert into pending_registration (email, code_hash, expires_at) values
             ('expired@example.test', sha256('code'), now() - interval '1 minute'),
             ('live@example.test', sha256('code'), now() + interval '10 minutes');
         insert into registration_failure (email, wrong_code_count, window_started_at) values
             ('outside@example.test', 5, now() - interval '25 hours'),
             ('inside@example.test', 5, now() - interval '23 hours')",
    )
    .await;
    a.code(&mut superuser, "0001", "-2 days").await;
    a.code(&mut superuser, "0002", "-1 hour").await;
    a.code(&mut superuser, "0003", "10 minutes").await;
    a.invitation(&mut superuser, "old", "-31 days", Some("replaced_at"))
        .await;
    a.invitation(
        &mut superuser,
        "cancelled",
        "-31 days",
        Some("cancelled_at"),
    )
    .await;
    a.invitation(&mut superuser, "recent", "-29 days", Some("replaced_at"))
        .await;
    a.invitation(&mut superuser, "accepted", "-40 days", Some("accepted_at"))
        .await;
    // A deletion goes 30 days after its change. An upsert stays however old it is.
    a.change(&mut superuser, 1, "delete", "-31 days").await;
    a.change(&mut superuser, 2, "delete", "-29 days").await;
    a.change(&mut superuser, 3, "upsert", "-90 days").await;

    let mut runner = Runner::purge(test_db.database());
    let reports = runner.run_once().await;

    let by_name: Vec<(&str, i64)> = reports.iter().map(|r| (r.name, rows(r))).collect();
    assert_eq!(
        by_name,
        [
            ("purge_credentials", 2),
            ("purge_registrations", 2),
            ("purge_enrolment_codes", 1),
            ("purge_invitations", 2),
            ("purge_sync_tombstones", 1),
            ("purge_push", 0),
            ("purge_platform_audit", 0),
            ("purge_platform_sign_ins", 0),
        ]
    );
    assert_eq!(
        scalar::<i64>(
            &mut superuser,
            "select version from sync_change order by version limit 1"
        )
        .await,
        2
    );
    assert_eq!(
        scalar::<i64>(
            &mut superuser,
            "select purged_through from tenant_change_seq"
        )
        .await,
        1
    );
    assert_eq!(
        texts(
            &mut superuser,
            "select kind from credential order by kind, expires_at"
        )
        .await,
        ["app_refresh", "web_session"]
    );
    assert_eq!(
        texts(
            &mut superuser,
            "select email from pending_registration union all
             select email from registration_failure order by 1"
        )
        .await,
        ["inside@example.test", "live@example.test"]
    );
    assert_eq!(
        texts(
            &mut superuser,
            "select handle from device_enrolment_code order by 1"
        )
        .await,
        ["0002", "0003"]
    );
    // Every invitation has the same email, so the token hash tells them apart.
    assert_eq!(
        texts(
            &mut superuser,
            "select t from unnest(array['old', 'cancelled', 'recent', 'accepted']) t, invitation
             where sha256(convert_to(t, 'UTF8')) = token_hash order by 1"
        )
        .await,
        ["accepted", "recent"]
    );
}

#[tokio::test]
async fn a_purge_of_one_tenant_leaves_the_others_alone() {
    let test_db = TestDb::start().await;
    let mut superuser = test_db.connect("postgres").await;
    let a = tenant(&mut superuser, "Warung A").await;
    let b = tenant(&mut superuser, "Warung B").await;
    let c = tenant(&mut superuser, "Warung C").await;
    a.code(&mut superuser, "0001", "-2 days").await;
    a.code(&mut superuser, "0002", "10 minutes").await;
    b.code(&mut superuser, "0003", "10 minutes").await;
    c.code(&mut superuser, "0004", "-2 days").await;
    a.invitation(&mut superuser, "a-old", "-31 days", Some("replaced_at"))
        .await;
    a.invitation(&mut superuser, "a-live", "7 days", None).await;
    b.invitation(&mut superuser, "b-live", "7 days", None).await;
    c.invitation(&mut superuser, "c-old", "-31 days", Some("replaced_at"))
        .await;

    Runner::purge(test_db.database()).run_once().await;

    let left = async |superuser: &mut PgConnection, table: &str| -> Vec<(String, i64)> {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "select t.name, count(x.*) as n from tenant t
             left join {table} x on x.tenant_id = t.id group by t.name order by t.name"
        )))
        .fetch_all(superuser)
        .await
        .unwrap()
        .iter()
        .map(|row| (row.get("name"), row.get("n")))
        .collect()
    };
    let expected = [
        ("Warung A".to_owned(), 1),
        ("Warung B".to_owned(), 1),
        ("Warung C".to_owned(), 0),
    ];
    assert_eq!(
        left(&mut superuser, "device_enrolment_code").await,
        expected
    );
    assert_eq!(left(&mut superuser, "invitation").await, expected);
}

#[tokio::test]
async fn a_purge_repeats_until_no_expired_row_is_left() {
    let test_db = TestDb::start().await;
    let mut superuser = test_db.connect("postgres").await;
    let a = tenant(&mut superuser, "Warung A").await;
    run(
        &mut superuser,
        &format!(
            "insert into device_enrolment_code
                 (tenant_id, outlet_id, handle, secret_hash, expires_at, created_by)
             select '{}', '{}', '0001', sha256('secret'), now() - interval '2 days', '{}'
             from generate_series(1, 2500)",
            a.id, a.outlet, a.owner
        ),
    )
    .await;

    let reports = Runner::purge(test_db.database()).run_once().await;

    let codes = reports
        .iter()
        .find(|report| report.name == "purge_enrolment_codes")
        .unwrap();
    assert_eq!(rows(codes), 2500);
    assert_eq!(
        scalar::<i64>(&mut superuser, "select count(*) from device_enrolment_code").await,
        0
    );
}

#[tokio::test]
async fn one_tombstone_purge_deletes_at_most_its_batch_across_tenants() {
    let test_db = TestDb::start().await;
    let mut superuser = test_db.connect("postgres").await;
    let mut app = test_db.connect("lumio_app").await;
    let a = tenant(&mut superuser, "Warung A").await;
    let b = tenant(&mut superuser, "Warung B").await;
    for version in 1..=5 {
        a.change(&mut superuser, version, "delete", "-40 days")
            .await;
    }
    for version in 1..=4 {
        b.change(&mut superuser, version, "delete", "-40 days")
            .await;
    }

    let first: i32 = scalar(&mut app, "select identity_purge_sync_change(6)").await;
    let left_after_first: i64 = scalar(&mut superuser, "select count(*) from sync_change").await;
    let second: i32 = scalar(&mut app, "select identity_purge_sync_change(6)").await;

    assert_eq!((first, left_after_first, second), (6, 3, 3));
    assert_eq!(
        scalar::<i64>(&mut superuser, "select count(*) from sync_change").await,
        0
    );
    assert_eq!(
        texts(
            &mut superuser,
            "select purged_through::text from tenant_change_seq order by purged_through"
        )
        .await,
        ["4", "5"]
    );
}

#[tokio::test]
async fn the_app_role_cannot_delete_a_tenant_row_itself() {
    let test_db = TestDb::start().await;
    let mut app = test_db.connect("lumio_app").await;
    for table in ["invitation", "device_enrolment_code", "sync_change"] {
        let error = sqlx::raw_sql(sqlx::AssertSqlSafe(format!("delete from {table}")))
            .execute(&mut app)
            .await
            .unwrap_err();
        assert_eq!(
            error.as_database_error().unwrap().code().as_deref(),
            Some("42501"),
            "{table}"
        );
    }
}

fn counting(name: &'static str, interval: Duration, count: &Arc<AtomicU32>) -> Job {
    let count = Arc::clone(count);
    Job::new(name, interval, move |_| {
        let count = Arc::clone(&count);
        Box::pin(async move {
            count.fetch_add(1, Ordering::SeqCst);
            Ok(7)
        })
    })
}

#[tokio::test]
async fn a_failed_job_is_reported_and_the_others_still_run() {
    let test_db = TestDb::start().await;
    let count = Arc::new(AtomicU32::new(0));
    let failing = Job::new("failing", Duration::ZERO, |_| {
        Box::pin(async { Err(JobError::Database(DbErr::Custom("boom".to_owned()))) })
    });
    let mut runner = Runner::new(
        test_db.database(),
        vec![failing, counting("counting", Duration::ZERO, &count)],
    );

    for n in 1..=2 {
        let reports = runner.run_once().await;
        assert!(
            matches!(
                reports[0].outcome,
                JobOutcome::Failed(JobError::Database(_))
            ),
            "run {n}"
        );
        assert_eq!(rows(&reports[1]), 7, "run {n}");
        assert_eq!(count.load(Ordering::SeqCst), n);
    }
}

#[tokio::test]
async fn a_panicking_job_does_not_stop_the_runner() {
    let test_db = TestDb::start().await;
    let count = Arc::new(AtomicU32::new(0));
    let panicking = Job::new("panicking", Duration::ZERO, |_| {
        Box::pin(async { panic!("boom") })
    });
    let mut runner = Runner::new(
        test_db.database(),
        vec![panicking, counting("counting", Duration::ZERO, &count)],
    );

    for n in 1..=2 {
        let reports = runner.run_once().await;
        assert!(
            matches!(reports[0].outcome, JobOutcome::Failed(JobError::Task(_))),
            "run {n}"
        );
        assert_eq!(rows(&reports[1]), 7, "run {n}");
        assert_eq!(count.load(Ordering::SeqCst), n);
    }
}

#[tokio::test]
async fn a_job_runs_again_only_after_its_interval() {
    let test_db = TestDb::start().await;
    let count = Arc::new(AtomicU32::new(0));
    let mut runner = Runner::new(test_db.database(), vec![counting("hourly", HOUR, &count)]);

    assert_eq!(runner.run_once().await.len(), 1);
    assert!(runner.run_once().await.is_empty());
    assert_eq!(count.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_job_that_starts_late_runs_again_on_time() {
    const INTERVAL: Duration = Duration::from_millis(400);
    let test_db = TestDb::start().await;
    let count = Arc::new(AtomicU32::new(0));
    let slow = Job::new("slow", HOUR, |_| {
        Box::pin(async {
            sleep(INTERVAL / 2).await;
            Ok(0)
        })
    });
    let mut runner = Runner::new(
        test_db.database(),
        vec![slow, counting("short", INTERVAL, &count)],
    );

    let tick = Instant::now();
    runner.run_once().await;
    sleep_until(tick + INTERVAL).await;
    runner.run_once().await;

    assert_eq!(count.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn two_runners_never_run_one_job_at_once() {
    let test_db = TestDb::start().await;
    let proceed = Arc::new(Semaphore::new(0));
    let (started, mut starts) = mpsc::unbounded_channel();
    let waiting = || {
        let proceed = Arc::clone(&proceed);
        let started = started.clone();
        Job::new("waiting", Duration::ZERO, move |_| {
            let proceed = Arc::clone(&proceed);
            let started = started.clone();
            Box::pin(async move {
                started.send(()).unwrap();
                proceed.acquire().await.unwrap().forget();
                Ok(1)
            })
        })
    };
    let mut first = Runner::new(test_db.database(), vec![waiting()]);
    let mut second = Runner::new(test_db.database(), vec![waiting()]);

    let running = tokio::spawn(async move { first.run_once().await });
    tokio::time::timeout(WAIT, starts.recv()).await.unwrap();
    let skipped = second.run_once().await;
    assert!(matches!(skipped[0].outcome, JobOutcome::Skipped));

    proceed.add_permits(1);
    let finished = running.await.unwrap();
    assert_eq!(rows(&finished[0]), 1);

    // The first runner's connection unlocks as the pool takes it back, a moment after the run.
    proceed.add_permits(1);
    let again = tokio::time::timeout(WAIT, async {
        loop {
            let reports = second.run_once().await;
            if !matches!(reports[0].outcome, JobOutcome::Skipped) {
                return reports;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(rows(&again[0]), 1);
}

#[tokio::test]
async fn the_runner_stops_on_the_signal_and_drops_a_run_in_flight() {
    let test_db = TestDb::start().await;
    let (started, mut starts) = mpsc::unbounded_channel();
    let hanging = Job::new("hanging", Duration::ZERO, move |_| {
        let started = started.clone();
        Box::pin(async move {
            started.send(()).unwrap();
            std::future::pending().await
        })
    });
    let (stop, stopped) = watch::channel(());
    let runner = Runner::new(test_db.database(), vec![hanging]);
    let handle = runner.spawn(Duration::from_millis(10), stopped);

    tokio::time::timeout(WAIT, starts.recv()).await.unwrap();
    stop.send(()).unwrap();

    tokio::time::timeout(WAIT, handle).await.unwrap().unwrap();
}
