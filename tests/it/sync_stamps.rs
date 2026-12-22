// What a write of an outlet, a role, a staff profile or a discount leaves in the change log that a
// till pulls.

use std::time::Duration;

use axum::http::StatusCode;
use serde_json::json;
use sqlx::PgConnection;

use crate::common::{
    self, EMAIL, assert_error,
    fixture::{Fixture, created, id, ok},
    sign_up,
};

const OTHER_EMAIL: &str = "budi@kopibudi.example";
const OUTLETS: &str = "/api/outlets";
const ROLES: &str = "/api/roles";
const STAFF: &str = "/api/staff";
const NIL: &str = "00000000-0000-0000-0000-000000000000";

// What `stamp` in `src/api/sync/change.rs` runs, for one change of a role. Copied here because an
// integration test cannot reach the function, and this test is about what the statement does
// between two transactions of one tenant.
const STAMP: &str = "with c as (
         select * from unnest(
             array['role'], array[$2::uuid], array['00000000-0000-0000-0000-000000000000'::uuid],
             array['upsert'])
             with ordinality as c (entity, record_id, scope_outlet_id, action, n)
     ),
     next as (
         insert into tenant_change_seq (tenant_id, v) values ($1::uuid, 1::bigint)
         on conflict (tenant_id) do update set v = tenant_change_seq.v + 1::bigint
         returning v
     )
     insert into sync_change (tenant_id, entity, record_id, scope_outlet_id, action, version)
     select $1::uuid, c.entity, c.record_id, c.scope_outlet_id, c.action, next.v - 1::bigint + c.n
     from c, next
     on conflict (tenant_id, entity, record_id, scope_outlet_id)
     do update set action = excluded.action, version = excluded.version, changed_at = now()";

fn outlet_path(number: u32) -> String {
    format!("{OUTLETS}/{}", id(number))
}

fn role_path(number: u32) -> String {
    format!("{ROLES}/{}", id(number))
}

fn staff_path(number: u32) -> String {
    format!("{STAFF}/{}", id(number))
}

// The number of a test id, `nil` for the tenant-wide scope.
fn label(uuid: &str) -> String {
    if uuid == NIL {
        "nil".to_owned()
    } else {
        u64::from_str_radix(&uuid[24..], 16).unwrap().to_string()
    }
}

// The change log of one tenant as the tests read it: the lines that its writes added since the last
// read. Each line is `entity record scope action`, with the test numbers of the ids.
struct Log {
    tenant: String,
    seen: i64,
}

impl Log {
    async fn of(f: &mut Fixture, tenant: &str) -> Self {
        let mut log = Self {
            tenant: tenant.to_owned(),
            seen: 0,
        };
        log.seen = log.counter(f).await;
        log
    }

    async fn counter(&self, f: &mut Fixture) -> i64 {
        f.scalar(&format!(
            "select coalesce(max(v), 0) from tenant_change_seq where tenant_id = '{}'",
            self.tenant
        ))
        .await
    }

    // The new lines in a stable order. The new versions are exactly the next ones, one for each
    // line, so a write takes one version for each record and scope it stamps and no other.
    async fn next(&mut self, f: &mut Fixture) -> Vec<String> {
        let rows: Vec<(String, String, String, String, i64)> = sqlx::query_as(
            "select entity, record_id::text, scope_outlet_id::text, action, version
             from sync_change where tenant_id = $1::uuid and version > $2 order by version",
        )
        .bind(&self.tenant)
        .bind(self.seen)
        .fetch_all(&mut f.superuser)
        .await
        .unwrap();
        let versions: Vec<i64> = rows.iter().map(|row| row.4).collect();
        let expected: Vec<i64> = (self.seen + 1..).take(rows.len()).collect();
        assert_eq!(versions, expected, "{rows:?}");
        let counter = self.counter(f).await;
        assert_eq!(counter, self.seen + rows.len() as i64);
        self.seen = counter;
        let mut lines: Vec<String> = rows
            .iter()
            .map(|(entity, record, scope, action, _)| {
                format!("{entity} {} {} {action}", label(record), label(scope))
            })
            .collect();
        lines.sort();
        lines
    }
}

fn lines(expected: &[&str]) -> Vec<String> {
    let mut lines: Vec<String> = expected.iter().map(|line| (*line).to_owned()).collect();
    lines.sort();
    lines
}

async fn tenant_of(f: &mut Fixture, email: &str) -> String {
    f.scalar(&format!(
        "select tenant_id::text from account where email = '{email}'"
    ))
    .await
}

#[tokio::test]
async fn an_outlet_is_stamped_in_its_own_scope_by_create_update_and_archive() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    let tenant = tenant_of(&mut f, EMAIL).await;
    let mut log = Log::of(&mut f, &tenant).await;

    f.add_outlet(&owner, 1, "Kedai 1").await;
    assert_eq!(log.next(&mut f).await, lines(&["outlet 1 1 upsert"]));
    // A repeat of the create answers 200 and changes nothing.
    let body = json!({"id": id(1), "name": "Kedai 1", "timeZone": "Asia/Jakarta"});
    assert_eq!(f.post(OUTLETS, &owner, &body).await.status, StatusCode::OK);
    assert!(log.next(&mut f).await.is_empty());

    // A change replaces the row of the outlet: one row, the next version.
    ok(&f
        .patch(&outlet_path(1), &owner, &json!({"name": "Kedai Satu"}))
        .await);
    assert_eq!(log.next(&mut f).await, lines(&["outlet 1 1 upsert"]));
    // A schedule change is a change of the outlet at the instant of the write.
    ok(&f
        .patch(
            &outlet_path(1),
            &owner,
            &json!({"businessDayCutoff": "05:00"}),
        )
        .await);
    assert_eq!(log.next(&mut f).await, lines(&["outlet 1 1 upsert"]));
    // A body that changes nothing writes nothing.
    ok(&f.patch(&outlet_path(1), &owner, &json!({})).await);
    ok(&f
        .patch(&outlet_path(1), &owner, &json!({"name": "Kedai Satu"}))
        .await);
    assert!(log.next(&mut f).await.is_empty());
    assert_eq!(f.count("sync_change").await, 1);

    ok(&f
        .post(&format!("{}/archive", outlet_path(1)), &owner, &json!({}))
        .await);
    assert_eq!(log.next(&mut f).await, lines(&["outlet 1 1 delete"]));
    ok(&f
        .post(&format!("{}/archive", outlet_path(1)), &owner, &json!({}))
        .await);
    assert!(log.next(&mut f).await.is_empty());
}

#[tokio::test]
async fn a_role_is_stamped_for_every_device_of_the_tenant() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    let tenant = tenant_of(&mut f, EMAIL).await;
    let cashier = f.role_id("Cashier").await;
    let mut log = Log::of(&mut f, &tenant).await;

    let body = json!({"id": id(50), "name": "Senior cashier", "sourceRoleId": cashier});
    created(&f.post(ROLES, &owner, &body).await);
    assert_eq!(log.next(&mut f).await, lines(&["role 50 nil upsert"]));
    assert_eq!(f.post(ROLES, &owner, &body).await.status, StatusCode::OK);
    assert!(log.next(&mut f).await.is_empty());

    ok(&f
        .patch(&role_path(50), &owner, &json!({"name": "Head cashier"}))
        .await);
    assert_eq!(log.next(&mut f).await, lines(&["role 50 nil upsert"]));
    ok(&f.patch(&role_path(50), &owner, &json!({})).await);
    assert!(log.next(&mut f).await.is_empty());

    // A role that a profile holds is not deleted, and the refusal leaves no version behind.
    f.create_profile(&owner, 10, &id(50), &[]).await;
    log.next(&mut f).await;
    assert_error(
        &f.delete(&role_path(50), &owner).await,
        StatusCode::CONFLICT,
        "E-130004",
        "_root",
    );
    assert!(log.next(&mut f).await.is_empty());
    ok(&f.delete(&staff_path(10), &owner).await);
    log.next(&mut f).await;

    ok(&f.delete(&role_path(50), &owner).await);
    assert_eq!(log.next(&mut f).await, lines(&["role 50 nil delete"]));
}

// The scopes of a profile are the outlets it works in and the nil scope when it works in all of
// them. A scope that no longer reaches it gets a `delete`.
#[tokio::test]
async fn a_profile_is_stamped_in_every_scope_it_reached_or_reaches() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    let tenant = tenant_of(&mut f, EMAIL).await;
    let cashier = f.role_id("Cashier").await;
    let manager = f.role_id("Manager").await;
    for number in 1..=3 {
        f.add_outlet(&owner, number, &format!("Kedai {number}"))
            .await;
    }
    let mut log = Log::of(&mut f, &tenant).await;

    f.create_profile(&owner, 10, &cashier, &[1, 2]).await;
    assert_eq!(
        log.next(&mut f).await,
        lines(&["staff_profile 10 1 upsert", "staff_profile 10 2 upsert"])
    );
    let repeat = json!({
        "id": id(10), "name": "Profile 10", "roleId": cashier,
        "hasAllOutlets": false, "outletIds": [id(1), id(2)],
    });
    assert_eq!(f.post(STAFF, &owner, &repeat).await.status, StatusCode::OK);
    assert!(log.next(&mut f).await.is_empty());

    // Outlet 1 is left and outlet 3 is joined.
    let moved = json!({"outletIds": [id(2), id(3)]});
    ok(&f.patch(&staff_path(10), &owner, &moved).await);
    assert_eq!(
        log.next(&mut f).await,
        lines(&[
            "staff_profile 10 1 delete",
            "staff_profile 10 2 upsert",
            "staff_profile 10 3 upsert",
        ])
    );

    // All outlets: the nil scope carries it, and the outlets it had stay reached.
    let all = json!({"hasAllOutlets": true, "outletIds": []});
    ok(&f.patch(&staff_path(10), &owner, &all).await);
    assert_eq!(
        log.next(&mut f).await,
        lines(&[
            "staff_profile 10 nil upsert",
            "staff_profile 10 2 upsert",
            "staff_profile 10 3 upsert",
        ])
    );

    // Back to one outlet: the nil scope no longer reaches it. The profile had no outlet of its own
    // while it worked in all of them, so no other scope needs a row.
    let one = json!({"hasAllOutlets": false, "outletIds": [id(1)]});
    ok(&f.patch(&staff_path(10), &owner, &one).await);
    assert_eq!(
        log.next(&mut f).await,
        lines(&["staff_profile 10 nil delete", "staff_profile 10 1 upsert"])
    );

    // A name or a role changes what the till shows of the profile, in the one scope.
    ok(&f
        .patch(&staff_path(10), &owner, &json!({"name": "Agus"}))
        .await);
    assert_eq!(
        log.next(&mut f).await,
        lines(&["staff_profile 10 1 upsert"])
    );
    ok(&f
        .patch(&staff_path(10), &owner, &json!({"roleId": manager}))
        .await);
    assert_eq!(
        log.next(&mut f).await,
        lines(&["staff_profile 10 1 upsert"])
    );
    ok(&f.patch(&staff_path(10), &owner, &json!({})).await);
    assert!(log.next(&mut f).await.is_empty());

    // One row for each scope, whatever the number of changes.
    let rows: i64 = f
        .scalar(&format!(
            "select count(*) from sync_change where record_id = '{}'",
            id(10)
        ))
        .await;
    assert_eq!(rows, 4);
}

#[tokio::test]
async fn a_pin_a_deactivation_and_a_delete_stamp_the_profile_and_a_deactivated_one_nowhere() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    let tenant = tenant_of(&mut f, EMAIL).await;
    let cashier = f.role_id("Cashier").await;
    for number in 1..=2 {
        f.add_outlet(&owner, number, &format!("Kedai {number}"))
            .await;
    }
    f.create_profile(&owner, 10, &cashier, &[1]).await;
    f.create_profile(&owner, 11, &cashier, &[1, 2]).await;
    f.create_profile(&owner, 12, &cashier, &[]).await;
    let mut log = Log::of(&mut f, &tenant).await;

    let pin = json!({"pin": "482916"});
    ok(&f
        .put(&format!("{}/pin", staff_path(10)), &owner, &pin)
        .await);
    assert_eq!(
        log.next(&mut f).await,
        lines(&["staff_profile 10 1 upsert"])
    );

    ok(&f
        .post(
            &format!("{}/deactivate", staff_path(10)),
            &owner,
            &json!({}),
        )
        .await);
    assert_eq!(
        log.next(&mut f).await,
        lines(&["staff_profile 10 1 delete"])
    );
    ok(&f
        .post(
            &format!("{}/deactivate", staff_path(10)),
            &owner,
            &json!({}),
        )
        .await);
    assert!(log.next(&mut f).await.is_empty());

    // A deactivated profile is pulled nowhere, so a PIN or an edit of it is no change for a till.
    ok(&f
        .put(&format!("{}/pin", staff_path(10)), &owner, &pin)
        .await);
    ok(&f
        .patch(&staff_path(10), &owner, &json!({"name": "Agus S."}))
        .await);
    assert!(log.next(&mut f).await.is_empty());

    ok(&f
        .post(
            &format!("{}/reactivate", staff_path(10)),
            &owner,
            &json!({}),
        )
        .await);
    assert_eq!(
        log.next(&mut f).await,
        lines(&["staff_profile 10 1 upsert"])
    );
    ok(&f
        .post(
            &format!("{}/reactivate", staff_path(10)),
            &owner,
            &json!({}),
        )
        .await);
    assert!(log.next(&mut f).await.is_empty());

    ok(&f.delete(&staff_path(11), &owner).await);
    assert_eq!(
        log.next(&mut f).await,
        lines(&["staff_profile 11 1 delete", "staff_profile 11 2 delete"])
    );

    // A profile of all outlets is one row in the nil scope, not one for each outlet.
    ok(&f
        .post(
            &format!("{}/deactivate", staff_path(12)),
            &owner,
            &json!({}),
        )
        .await);
    assert_eq!(
        log.next(&mut f).await,
        lines(&["staff_profile 12 nil delete"])
    );
    ok(&f
        .post(
            &format!("{}/reactivate", staff_path(12)),
            &owner,
            &json!({}),
        )
        .await);
    assert_eq!(
        log.next(&mut f).await,
        lines(&["staff_profile 12 nil upsert"])
    );
}

#[tokio::test]
async fn a_refused_write_takes_no_version() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    let tenant = tenant_of(&mut f, EMAIL).await;
    let cashier = f.role_id("Cashier").await;
    f.add_outlet(&owner, 1, "Kedai 1").await;
    let mut log = Log::of(&mut f, &tenant).await;

    // An outlet that is not one of the tenant, and a role that is not either.
    let body = json!({
        "id": id(10), "name": "Agus", "roleId": cashier,
        "hasAllOutlets": false, "outletIds": [id(9)],
    });
    assert_eq!(
        f.post(STAFF, &owner, &body).await.status,
        StatusCode::BAD_REQUEST
    );
    let body = json!({
        "id": id(10), "name": "Agus", "roleId": id(9),
        "hasAllOutlets": false, "outletIds": [id(1)],
    });
    assert_eq!(
        f.post(STAFF, &owner, &body).await.status,
        StatusCode::BAD_REQUEST
    );
    assert!(log.next(&mut f).await.is_empty());

    // A tenant in read-only cannot write, and a refused write leaves the log as it was.
    f.run("update subscription set trial_ends_at = now() - interval '8 days'")
        .await;
    assert_eq!(
        f.patch(&outlet_path(1), &owner, &json!({"name": "Baru"}))
            .await
            .status,
        StatusCode::FORBIDDEN
    );
    assert!(log.next(&mut f).await.is_empty());
}

// Each tenant counts its own versions, and a write never leaves a row in another tenant's log.
#[tokio::test]
async fn each_tenant_has_its_own_versions_and_rows() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    sign_up(&f.app, &mut f.inbox, OTHER_EMAIL).await;
    let other = f.sign_in(OTHER_EMAIL).await;
    let tenant = tenant_of(&mut f, EMAIL).await;
    let other_tenant = tenant_of(&mut f, OTHER_EMAIL).await;
    assert_ne!(tenant, other_tenant);
    let mut log = Log::of(&mut f, &tenant).await;
    let mut other_log = Log::of(&mut f, &other_tenant).await;

    for number in 1..=3 {
        f.add_outlet(&owner, number, &format!("Kedai {number}"))
            .await;
    }
    f.add_outlet(&other, 7, "Warung").await;
    assert_eq!(log.next(&mut f).await.len(), 3);
    assert_eq!(log.seen, 3);
    // The other tenant starts at 1, whatever the first one has written.
    assert_eq!(other_log.next(&mut f).await, lines(&["outlet 7 7 upsert"]));
    assert_eq!(other_log.seen, 1);

    let foreign: i64 = f
        .scalar(&format!(
            "select count(*) from sync_change
             where tenant_id = '{other_tenant}' and record_id <> '{}'",
            id(7)
        ))
        .await;
    assert_eq!(foreign, 0);
}

// A transaction of the app role that has set its tenant, as `TenantTx` does.
async fn begin(f: &Fixture, tenant: &str) -> PgConnection {
    let mut conn = f.db.connect("lumio_app").await;
    common::run(&mut conn, "begin").await;
    sqlx::query("select set_config('app.tenant_id', $1, true)")
        .bind(tenant)
        .execute(&mut conn)
        .await
        .unwrap();
    conn
}

async fn stamp(conn: &mut PgConnection, tenant: &str, record: u32) {
    sqlx::query(STAMP)
        .bind(tenant)
        .bind(id(record))
        .execute(conn)
        .await
        .unwrap();
}

// The proof that the committed versions are a prefix: a writer that waits on the counter takes
// the version the rolled back one gave up, and no version is skipped.
#[tokio::test]
async fn a_rollback_leaves_no_hole_in_the_versions_of_a_tenant() {
    let mut f = Fixture::signed_up().await;
    let tenant = tenant_of(&mut f, EMAIL).await;

    // The second writer waits for the first, which then rolls back.
    let mut first = begin(&f, &tenant).await;
    stamp(&mut first, &tenant, 1).await;
    let mut second = begin(&f, &tenant).await;
    let waiting = {
        let tenant = tenant.clone();
        tokio::spawn(async move {
            stamp(&mut second, &tenant, 2).await;
            second
        })
    };
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!waiting.is_finished(), "the second writer did not wait");
    common::run(&mut first, "rollback").await;
    let mut second = waiting.await.unwrap();
    common::run(&mut second, "commit").await;

    // Then three more, the middle one rolled back.
    for (record, commit) in [(3, true), (4, false), (5, true)] {
        let mut writer = begin(&f, &tenant).await;
        stamp(&mut writer, &tenant, record).await;
        common::run(&mut writer, if commit { "commit" } else { "rollback" }).await;
    }

    let versions: Vec<i64> = sqlx::query_scalar(
        "select version from sync_change where tenant_id = $1::uuid order by version",
    )
    .bind(&tenant)
    .fetch_all(&mut f.superuser)
    .await
    .unwrap();
    assert_eq!(versions, [1, 2, 3]);
    assert_eq!(Log::of(&mut f, &tenant).await.seen, 3);
}

// A deactivation works when the tenant is read-only, so it must reach the tills too.
#[tokio::test]
async fn a_deactivation_in_a_read_only_tenant_is_stamped() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    let tenant = tenant_of(&mut f, EMAIL).await;
    let cashier = f.role_id("Cashier").await;
    f.add_outlet(&owner, 1, "Kedai 1").await;
    f.create_profile(&owner, 10, &cashier, &[1]).await;
    let mut log = Log::of(&mut f, &tenant).await;

    f.run("update subscription set trial_ends_at = now() - interval '8 days'")
        .await;
    ok(&f
        .post(
            &format!("{}/deactivate", staff_path(10)),
            &owner,
            &json!({}),
        )
        .await);
    assert_eq!(
        log.next(&mut f).await,
        lines(&["staff_profile 10 1 delete"])
    );
}

// The refusal of a delete comes after the checks and before the write, so it takes no version.
#[tokio::test]
async fn a_refused_delete_of_a_profile_with_a_pin_takes_no_version() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    let tenant = tenant_of(&mut f, EMAIL).await;
    let cashier = f.role_id("Cashier").await;
    f.add_outlet(&owner, 1, "Kedai 1").await;
    f.create_profile(&owner, 10, &cashier, &[1]).await;
    ok(&f
        .put(
            &format!("{}/pin", staff_path(10)),
            &owner,
            &json!({"pin": "482916"}),
        )
        .await);
    let mut log = Log::of(&mut f, &tenant).await;

    assert_error(
        &f.delete(&staff_path(10), &owner).await,
        StatusCode::CONFLICT,
        "E-160004",
        "_root",
    );
    assert!(log.next(&mut f).await.is_empty());
}

// The tenant values are in the body of every outlet, so a change of them stamps each outlet that
// still exists, in one run of consecutive versions. An override stamps its outlet only.
#[tokio::test]
async fn bill_settings_stamp_the_outlets_they_reach_and_only_when_a_value_changes() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    let tenant = tenant_of(&mut f, EMAIL).await;
    for number in 1..=4 {
        f.add_outlet(&owner, number, &format!("Kedai {number}"))
            .await;
    }
    ok(&f
        .post(&format!("{}/archive", outlet_path(4)), &owner, &json!({}))
        .await);
    let mut log = Log::of(&mut f, &tenant).await;
    let bill = "/api/bill-settings";
    let override_of = |number: u32| format!("{}/bill-settings", outlet_path(number));
    let all = lines(&[
        "outlet 1 1 upsert",
        "outlet 2 2 upsert",
        "outlet 3 3 upsert",
    ]);

    ok(&f.patch(bill, &owner, &json!({"pbjtRate": "5"})).await);
    assert_eq!(log.next(&mut f).await, all);
    ok(&f
        .patch(bill, &owner, &json!({"isTaxInclusive": true}))
        .await);
    assert_eq!(log.next(&mut f).await, all);
    ok(&f
        .patch(
            bill,
            &owner,
            &json!({"pbjtRate": "5.0", "isTaxInclusive": true}),
        )
        .await);
    ok(&f.patch(bill, &owner, &json!({})).await);
    assert!(log.next(&mut f).await.is_empty());

    ok(&f
        .patch(&override_of(2), &owner, &json!({"pbjtRate": "8"}))
        .await);
    assert_eq!(log.next(&mut f).await, lines(&["outlet 2 2 upsert"]));
    ok(&f
        .patch(&override_of(2), &owner, &json!({"pbjtRate": "8.00"}))
        .await);
    assert!(log.next(&mut f).await.is_empty());
    ok(&f
        .patch(&override_of(2), &owner, &json!({"pbjtRate": null}))
        .await);
    assert_eq!(log.next(&mut f).await, lines(&["outlet 2 2 upsert"]));
    ok(&f
        .patch(&override_of(2), &owner, &json!({"pbjtRate": null}))
        .await);
    assert!(log.next(&mut f).await.is_empty());

    // A refusal takes no version. `selling_settings.rs` has the other refusals.
    assert_error(
        &f.patch(&override_of(4), &owner, &json!({"pbjtRate": "8"}))
            .await,
        StatusCode::CONFLICT,
        "E-180004",
        "_root",
    );
    assert!(log.next(&mut f).await.is_empty());
}

// A tenant with no outlet has nobody to tell, and the change takes no version.
#[tokio::test]
async fn a_tenant_rate_change_with_no_outlet_takes_no_version() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    let tenant = tenant_of(&mut f, EMAIL).await;
    let mut log = Log::of(&mut f, &tenant).await;

    ok(&f
        .patch("/api/bill-settings", &owner, &json!({"pbjtRate": "5"}))
        .await);
    assert!(log.next(&mut f).await.is_empty());
    assert_eq!(log.seen, 0);
}

// A tender is in the body of each outlet that accepts it, so a new name or a turn-off stamps those
// outlets that still exist, in one run of consecutive versions, and nothing else does.
#[tokio::test]
async fn a_tender_stamps_the_outlets_that_hold_it_and_only_when_it_matters() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    let tenant = tenant_of(&mut f, EMAIL).await;
    for number in 1..=4 {
        f.add_outlet(&owner, number, &format!("Kedai {number}"))
            .await;
    }
    let tenders = "/api/tenders";
    let tender = format!("{tenders}/{}", id(101));
    let selection = |number: u32| format!("{}/tenders", outlet_path(number));
    created(
        &f.post(
            tenders,
            &owner,
            &json!({"id": id(101), "kind": "edc_card", "name": "BCA EDC"}),
        )
        .await,
    );
    let cash: String = f
        .scalar("select id::text from tender where kind = 'cash'")
        .await;
    // Outlets 1, 2 and 3 accept it. Outlet 3 is archived afterwards, and outlet 4 never has it.
    for number in 1..=3 {
        ok(&f
            .put(
                &selection(number),
                &owner,
                &json!({"tenderIds": [cash, id(101)]}),
            )
            .await);
    }
    ok(&f
        .post(&format!("{}/archive", outlet_path(3)), &owner, &json!({}))
        .await);
    let mut log = Log::of(&mut f, &tenant).await;
    let both = lines(&["outlet 1 1 upsert", "outlet 2 2 upsert"]);

    // A new tender and a new place in the list of the tenant are in no outlet body.
    created(
        &f.post(
            tenders,
            &owner,
            &json!({"id": id(102), "kind": "bank_transfer", "name": "Mandiri"}),
        )
        .await,
    );
    ok(&f.patch(&tender, &owner, &json!({"sortOrder": 4})).await);
    assert!(log.next(&mut f).await.is_empty());

    ok(&f.patch(&tender, &owner, &json!({"name": "BCA"})).await);
    assert_eq!(log.next(&mut f).await, both);
    ok(&f.patch(&tender, &owner, &json!({"name": "BCA"})).await);
    assert!(log.next(&mut f).await.is_empty());

    // The list of one outlet stamps that outlet, and the same list stamps nothing.
    ok(&f
        .put(
            &selection(1),
            &owner,
            &json!({"tenderIds": [id(101), cash]}),
        )
        .await);
    assert_eq!(log.next(&mut f).await, lines(&["outlet 1 1 upsert"]));
    ok(&f
        .put(
            &selection(1),
            &owner,
            &json!({"tenderIds": [id(101), cash]}),
        )
        .await);
    assert!(log.next(&mut f).await.is_empty());

    // Refusals leave nothing: a name in use, the cash tender off, a scoped user, a read-only tenant.
    assert_error(
        &f.patch(&tender, &owner, &json!({"name": "Mandiri"})).await,
        StatusCode::CONFLICT,
        "E-140001",
        "name",
    );
    assert_error(
        &f.patch(
            &format!("{tenders}/{cash}"),
            &owner,
            &json!({"isActive": false}),
        )
        .await,
        StatusCode::CONFLICT,
        "E-140004",
        "isActive",
    );
    let manager = f
        .add_staff("dewi@warungsiti.example", "Manager", &[id(1).as_str()])
        .await;
    assert_error(
        &f.patch(&tender, &manager, &json!({"name": "BCA 2"})).await,
        StatusCode::FORBIDDEN,
        "E-180002",
        "_root",
    );
    assert!(log.next(&mut f).await.is_empty());

    // A tender that is turned off leaves the outlets that held it, and turning it on stamps nothing.
    ok(&f.patch(&tender, &owner, &json!({"isActive": false})).await);
    assert_eq!(log.next(&mut f).await, both);
    assert_eq!(f.count("outlet_tender").await, 4);
    ok(&f.patch(&tender, &owner, &json!({"isActive": true})).await);
    assert!(log.next(&mut f).await.is_empty());

    f.run("update subscription set trial_ends_at = now() - interval '8 days'")
        .await;
    assert_error(
        &f.patch(&tender, &owner, &json!({"isActive": false})).await,
        StatusCode::FORBIDDEN,
        "E-100010",
        "_root",
    );
    assert!(log.next(&mut f).await.is_empty());
}

// A discount is in the copy of every device while it is on, so a write that cannot change a copy
// takes no version.
#[tokio::test]
async fn a_discount_is_stamped_for_every_device_and_only_when_a_copy_can_change() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    let tenant = tenant_of(&mut f, EMAIL).await;
    f.add_outlet(&owner, 1, "Kedai 1").await;
    let discounts = "/api/discounts";
    let path = |number: u32| format!("{discounts}/{}", id(number));
    let mut log = Log::of(&mut f, &tenant).await;

    // A discount that is on is stamped in the nil scope, and a repeat of the create stamps nothing.
    let member = json!({
        "id": id(101), "name": "Member", "kind": "percent", "percent": "10", "scope": "order",
    });
    created(&f.post(discounts, &owner, &member).await);
    assert_eq!(log.next(&mut f).await, lines(&["discount 101 nil upsert"]));
    assert_eq!(
        f.post(discounts, &owner, &member).await.status,
        StatusCode::OK
    );
    assert!(log.next(&mut f).await.is_empty());

    // A discount that is made off, and changes while it stays off, is in no copy.
    let staff = json!({
        "id": id(102), "name": "Staff", "kind": "amount", "amount": 5000, "scope": "line",
        "isActive": false,
    });
    created(&f.post(discounts, &owner, &staff).await);
    ok(&f
        .patch(
            &path(102),
            &owner,
            &json!({"name": "Employee", "amount": 6000}),
        )
        .await);
    ok(&f
        .patch(&path(102), &owner, &json!({"isActive": false}))
        .await);
    assert!(log.next(&mut f).await.is_empty());
    assert_eq!(f.count("sync_change").await, 2);

    // Turning it on is an upsert, a change while it is on is one, and one that changes nothing is none.
    ok(&f
        .patch(&path(102), &owner, &json!({"isActive": true}))
        .await);
    assert_eq!(log.next(&mut f).await, lines(&["discount 102 nil upsert"]));
    ok(&f.patch(&path(102), &owner, &json!({"amount": 7000})).await);
    assert_eq!(log.next(&mut f).await, lines(&["discount 102 nil upsert"]));
    ok(&f.patch(&path(102), &owner, &json!({"amount": 7000})).await);
    ok(&f.patch(&path(102), &owner, &json!({})).await);
    assert!(log.next(&mut f).await.is_empty());

    // Turning it off is a delete, and it is the same row as the upsert: one row for the record.
    ok(&f
        .patch(&path(102), &owner, &json!({"isActive": false}))
        .await);
    assert_eq!(log.next(&mut f).await, lines(&["discount 102 nil delete"]));
    let rows: i64 = f
        .scalar(&format!(
            "select count(*) from sync_change where record_id = '{}'",
            id(102)
        ))
        .await;
    assert_eq!(rows, 1);
    ok(&f
        .patch(&path(102), &owner, &json!({"isActive": true}))
        .await);
    assert_eq!(log.next(&mut f).await, lines(&["discount 102 nil upsert"]));

    // A refused write leaves the log as it was: a name in use, a value of the other kind, a
    // discount that is not there, a user of one outlet, and a tenant in read-only.
    assert_error(
        &f.patch(&path(102), &owner, &json!({"name": "member"}))
            .await,
        StatusCode::CONFLICT,
        "E-140007",
        "name",
    );
    assert_error(
        &f.patch(&path(102), &owner, &json!({"percent": "10"})).await,
        StatusCode::BAD_REQUEST,
        "E-140008",
        "percent",
    );
    assert_error(
        &f.patch(&path(103), &owner, &json!({"isActive": false}))
            .await,
        StatusCode::NOT_FOUND,
        "E-140009",
        "_root",
    );
    let manager = f
        .add_staff("dewi@warungsiti.example", "Manager", &[id(1).as_str()])
        .await;
    log.next(&mut f).await;
    assert_error(
        &f.patch(&path(102), &manager, &json!({"isActive": false}))
            .await,
        StatusCode::FORBIDDEN,
        "E-180002",
        "_root",
    );
    f.run("update subscription set trial_ends_at = now() - interval '8 days'")
        .await;
    assert_error(
        &f.patch(&path(102), &owner, &json!({"isActive": false}))
            .await,
        StatusCode::FORBIDDEN,
        "E-100010",
        "_root",
    );
    assert!(log.next(&mut f).await.is_empty());
}
