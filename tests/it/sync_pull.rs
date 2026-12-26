// `pullChanges`: what a cashier device downloads and the cursor that keeps it in step.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

use axum::{
    body::Body,
    http::{Request, StatusCode, header},
};
use lumio_api::{MinVersions, Runner};
use serde_json::{Value, json};

use crate::common::{
    self, EMAIL, Reply, SUBSCRIPTION_STATUS, SignedIn, app_with_min_versions, assert_error, bearer,
    device::{KEY_A, KEY_B, Till, revoke_path},
    fixture::{Fixture, created, id, ok},
    send, sign_up,
    sync::{APP_HEADER, PULL},
};

const OTHER_EMAIL: &str = "budi@kopibudi.example";

// What a till holds after it applied pages: the latest version and body of each record.
#[derive(Default)]
struct Local {
    records: BTreeMap<(String, String), (i64, Value)>,
    cursor: Option<String>,
    resets: usize,
}

impl Local {
    fn apply(&mut self, result: &Value) {
        if result["reset"] == true {
            self.records.clear();
            self.resets += 1;
        }
        for change in result["changes"].as_array().unwrap() {
            let key = (
                change["entity"].as_str().unwrap().to_owned(),
                change["id"].as_str().unwrap().to_owned(),
            );
            if change["action"] == "delete" {
                self.records.remove(&key);
            } else {
                let body = match change["entity"].as_str().unwrap() {
                    "outlet" => &change["outlet"],
                    "role" => &change["role"],
                    "discount" => &change["discount"],
                    "category" => &change["category"],
                    "item" => &change["item"],
                    _ => &change["staffProfile"],
                };
                self.records
                    .insert(key, (change["version"].as_i64().unwrap(), body.clone()));
            }
        }
        self.cursor = Some(result["nextCursor"].as_str().unwrap().to_owned());
    }

    // Pulls until the server has no more, and returns how many pages that took.
    async fn sync(&mut self, f: &Fixture, till: &Till, limit: i64) -> usize {
        let mut pages = 0;
        loop {
            let reply = f.pull(till, self.cursor.as_deref(), limit).await;
            let result = ok(&reply);
            self.apply(result);
            pages += 1;
            if result["hasMore"] == false {
                return pages;
            }
        }
    }

    fn ids(&self, entity: &str) -> BTreeSet<String> {
        self.records
            .keys()
            .filter(|(kind, _)| kind == entity)
            .map(|(_, id)| id.clone())
            .collect()
    }

    fn body(&self, entity: &str, id: &str) -> &Value {
        &self.records[&(entity.to_owned(), id.to_owned())].1
    }
}

fn set(ids: &[String]) -> BTreeSet<String> {
    ids.iter().cloned().collect()
}

// Two outlets, a till in the first, and profiles around it.
struct Shop {
    f: Fixture,
    owner: SignedIn,
    till: Till,
    cashier: String,
}

async fn shop() -> Shop {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 1, "Kedai 1").await;
    f.add_outlet(&owner, 2, "Kedai 2").await;
    let cashier = f.role_id("Cashier").await;
    f.create_profile(&owner, 10, &cashier, &[1]).await;
    f.create_profile(&owner, 11, &cashier, &[2]).await;
    f.create_profile(&owner, 12, &cashier, &[]).await;
    f.create_profile(&owner, 13, &cashier, &[1]).await;
    ok(&f
        .post(&format!("/staff/{}/deactivate", id(13)), &owner, &json!({}))
        .await);
    ok(&f
        .put(
            &format!("/staff/{}/pin", id(10)),
            &owner,
            &json!({"pin": "482916"}),
        )
        .await);
    let till = f.till(&owner, 1, &KEY_A).await;
    Shop {
        f,
        owner,
        till,
        cashier,
    }
}

#[tokio::test]
async fn the_first_pull_is_a_full_download_of_what_the_device_may_see() {
    let mut s = shop().await;
    let reply = s.f.pull(&s.till, None, 500).await;
    let result = ok(&reply);

    assert_eq!(result["reset"], true);
    assert_eq!(result["hasMore"], false);
    assert!(
        result["nextCursor"].as_str().unwrap().starts_with("v8."),
        "{result}"
    );
    let mut local = Local::default();
    local.apply(result);
    assert_eq!(local.ids("outlet"), set(&[id(1)]));
    // Every role of the tenant, whichever outlet it is used in.
    let roles: i64 = s.f.scalar("select count(*) from role").await;
    assert_eq!(local.ids("role").len() as i64, roles);
    assert!(local.ids("role").contains(&s.cashier));
    // The profiles of outlet 1 and of all outlets: not the one of outlet 2, not the deactivated one.
    let profiles = local.ids("staff_profile");
    assert!(profiles.contains(&id(10)) && profiles.contains(&id(12)));
    assert!(!profiles.contains(&id(11)) && !profiles.contains(&id(13)));

    let outlet = local.body("outlet", &id(1));
    assert_eq!(outlet["name"], "Kedai 1");
    assert_eq!(outlet["address"], Value::Null);
    assert_eq!(outlet["phone"], Value::Null);
    assert_eq!(outlet["receiptPrefix"], Value::Null);
    assert_eq!(outlet["timeZone"], "Asia/Jakarta");
    assert_eq!(outlet["businessDayCutoff"], "00:00");
    assert_eq!(outlet["businessDayEffectiveFrom"], Value::Null);
    assert_eq!(outlet["deviceLetter"], s.till.device.letter);

    // A new outlet bills with the tenant defaults and accepts the cash tender only.
    let cash: String =
        s.f.scalar("select id::text from tender where kind = 'cash'")
            .await;
    assert_eq!(outlet["pbjtRate"], "0");
    assert_eq!(outlet["isTaxInclusive"], false);
    assert_eq!(
        outlet["tenders"],
        json!([{"id": cash, "kind": "cash", "name": "Tunai"}])
    );

    let with_pin = local.body("staff_profile", &id(10));
    assert_eq!(with_pin["name"], "Profile 10");
    assert_eq!(with_pin["roleId"], s.cashier);
    assert_eq!(with_pin["lockState"], "none");
    assert_eq!(with_pin["hasAllOutlets"], false);
    assert_eq!(local.body("staff_profile", &id(12))["hasAllOutlets"], true);
    assert!(
        with_pin["pinVerifier"].as_str().unwrap().len() > 20,
        "{with_pin}"
    );
    assert_eq!(
        local.body("staff_profile", &id(12))["pinVerifier"],
        Value::Null
    );
    let role = local.body("role", &s.cashier);
    assert_eq!(role["name"], "Cashier");
    assert!(role["permissions"].as_array().unwrap().len() > 1);
    // A body field of another entity is null.
    let first = &result["changes"][0];
    assert_eq!(first["entity"], "outlet");
    assert_eq!(first["role"], Value::Null);
    assert_eq!(first["staffProfile"], Value::Null);
    assert_eq!(first["discount"], Value::Null);
    assert_eq!(first["category"], Value::Null);
    assert_eq!(first["item"], Value::Null);
}

#[tokio::test]
async fn a_download_in_pages_has_every_record_once_and_resets_on_the_first_page_only() {
    let s = shop().await;
    // Two discounts that are on and one that is off, then a category and an item, so a download
    // ends with the catalogue.
    for (number, active) in [(101, true), (102, true), (103, false)] {
        let body = json!({
            "id": id(number), "name": format!("Discount {number}"), "kind": "percent",
            "percent": "10", "scope": "order", "isActive": active,
        });
        created(&s.f.post("/discounts", &s.owner, &body).await);
    }
    let category = json!({"id": id(111), "name": "Drinks", "sortOrder": 1, "isActive": true});
    created(&s.f.post("/categories", &s.owner, &category).await);
    let item = json!({
        "id": id(211), "name": "Tea", "categoryId": id(111), "price": 8000, "unit": "glass",
        "isStocked": false, "isActive": true, "unavailableOutletIds": [],
    });
    created(&s.f.post("/items", &s.owner, &item).await);
    let whole = ok(&s.f.pull(&s.till, None, 500).await).clone();
    let total = whole["changes"].as_array().unwrap().len();
    assert!(total >= 7, "{total}");

    let mut seen = Vec::new();
    let mut cursor: Option<String> = None;
    let mut pages = 0;
    loop {
        let reply = s.f.pull(&s.till, cursor.as_deref(), 3).await;
        let result = ok(&reply);
        assert_eq!(result["reset"], cursor.is_none(), "page {pages}");
        let changes = result["changes"].as_array().unwrap();
        assert!(changes.len() <= 3);
        seen.extend(changes.iter().map(|change| {
            format!(
                "{} {}",
                change["entity"].as_str().unwrap(),
                change["id"].as_str().unwrap()
            )
        }));
        cursor = Some(result["nextCursor"].as_str().unwrap().to_owned());
        pages += 1;
        if result["hasMore"] == false {
            break;
        }
        // Mid-download the cursor names the last record sent.
        assert!(cursor.as_ref().unwrap().contains(".s."), "{cursor:?}");
    }
    assert_eq!(pages, total.div_ceil(3));
    let unique: BTreeSet<_> = seen.iter().collect();
    assert_eq!(unique.len(), total);
    assert_eq!(seen.len(), total);
    // The discounts that are on come one body each, and the one that is off is not there.
    let discounts: Vec<&String> = seen
        .iter()
        .filter(|line| line.starts_with("discount "))
        .collect();
    assert_eq!(
        discounts,
        [
            &format!("discount {}", id(101)),
            &format!("discount {}", id(102))
        ]
    );
    // The entities come in a fixed order, so a cursor can name where it stopped.
    let order: Vec<&str> = seen
        .iter()
        .map(|line| line.split(' ').next().unwrap())
        .collect();
    let mut sorted = order.clone();
    sorted.sort_by_key(|kind| {
        [
            "outlet",
            "role",
            "staff_profile",
            "discount",
            "category",
            "item",
        ]
        .iter()
        .position(|k| k == kind)
    });
    assert_eq!(order, sorted);
    // After the download the cursor continues with changes, and there are none.
    assert!(cursor.as_ref().unwrap().contains(".c."));
    let again = s.f.pull(&s.till, cursor.as_deref(), 3).await;
    let again = ok(&again);
    assert_eq!(again["reset"], false);
    assert_eq!(again["changes"], json!([]));
    assert_eq!(again["hasMore"], false);
}

#[tokio::test]
async fn a_pull_after_a_cursor_sends_the_latest_state_of_each_changed_record() {
    let mut s = shop().await;
    let mut local = Local::default();
    local.sync(&s.f, &s.till, 500).await;
    let tenant = s.f.tenant().await;
    let before = s.f.version(&tenant).await;

    // A change twice in the window is one change, and a record made and deleted inside it is one
    // delete.
    for name in ["Kasir", "Kasir senior"] {
        ok(&s
            .f
            .patch(
                &format!("/roles/{}", s.cashier),
                &s.owner,
                &json!({"name": name}),
            )
            .await);
    }
    s.f.create_profile(&s.owner, 20, &s.cashier, &[1]).await;
    ok(&s.f.delete(&format!("/staff/{}", id(20)), &s.owner).await);
    // The profile and the outlet of the other outlet are no business of this till.
    ok(&s
        .f
        .patch(
            &format!("/staff/{}", id(11)),
            &s.owner,
            &json!({"name": "Agus"}),
        )
        .await);
    ok(&s
        .f
        .patch(
            &format!("/outlets/{}", id(2)),
            &s.owner,
            &json!({"name": "Kedai Dua"}),
        )
        .await);

    let reply = s.f.pull(&s.till, local.cursor.as_deref(), 500).await;
    let result = ok(&reply);
    assert_eq!(result["reset"], false);
    let changes: Vec<(String, String, String)> = result["changes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|change| {
            (
                change["entity"].as_str().unwrap().to_owned(),
                change["id"].as_str().unwrap().to_owned(),
                change["action"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    let mut expected = vec![
        ("role".to_owned(), s.cashier.clone(), "upsert".to_owned()),
        ("staff_profile".to_owned(), id(20), "delete".to_owned()),
    ];
    expected.sort();
    let mut got = changes.clone();
    got.sort();
    assert_eq!(got, expected);
    let role = &result["changes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|change| change["entity"] == "role")
        .unwrap();
    assert_eq!(role["role"]["name"], "Kasir senior");
    assert_eq!(role["staffProfile"], Value::Null);
    assert!(role["version"].as_i64().unwrap() > before);
    // The versions of the page rise, and the cursor ends at the newest.
    let versions: Vec<i64> = result["changes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|change| change["version"].as_i64().unwrap())
        .collect();
    assert!(versions.windows(2).all(|pair| pair[0] < pair[1]));
    local.apply(result);
    assert_eq!(local.body("role", &s.cashier)["name"], "Kasir senior");

    // Lost access is a delete and new access is an upsert: profile 10 moves to outlet 2, and
    // profile 11 comes to outlet 1.
    ok(&s
        .f
        .patch(
            &format!("/staff/{}", id(10)),
            &s.owner,
            &json!({"outletIds": [id(2)]}),
        )
        .await);
    ok(&s
        .f
        .patch(
            &format!("/staff/{}", id(11)),
            &s.owner,
            &json!({"outletIds": [id(1), id(2)]}),
        )
        .await);
    local.sync(&s.f, &s.till, 500).await;
    let profiles = local.ids("staff_profile");
    assert!(!profiles.contains(&id(10)) && profiles.contains(&id(11)));

    // A profile of all outlets that is limited to outlet 2 is gone for this till, and one that
    // gets all outlets arrives.
    ok(&s
        .f
        .patch(
            &format!("/staff/{}", id(12)),
            &s.owner,
            &json!({"hasAllOutlets": false, "outletIds": [id(2)]}),
        )
        .await);
    ok(&s
        .f
        .patch(
            &format!("/staff/{}", id(10)),
            &s.owner,
            &json!({"hasAllOutlets": true, "outletIds": []}),
        )
        .await);
    local.sync(&s.f, &s.till, 500).await;
    let profiles = local.ids("staff_profile");
    assert!(!profiles.contains(&id(12)) && profiles.contains(&id(10)));
    // The result is what a full download gives.
    let mut fresh = Local::default();
    fresh.sync(&s.f, &s.till, 500).await;
    assert_eq!(local.ids("staff_profile"), fresh.ids("staff_profile"));
    assert_eq!(local.ids("role"), fresh.ids("role"));
    for (key, (_, body)) in &fresh.records {
        assert_eq!(&local.records[key].1, body, "{key:?}");
    }

    // A new PIN, a deactivation and a reactivation reach the till.
    ok(&s
        .f
        .put(
            &format!("/staff/{}/pin", id(11)),
            &s.owner,
            &json!({"pin": "739162"}),
        )
        .await);
    local.sync(&s.f, &s.till, 500).await;
    assert!(local.body("staff_profile", &id(11))["pinVerifier"].is_string());
    ok(&s
        .f
        .post(
            &format!("/staff/{}/deactivate", id(11)),
            &s.owner,
            &json!({}),
        )
        .await);
    local.sync(&s.f, &s.till, 500).await;
    assert!(!local.ids("staff_profile").contains(&id(11)));
}

#[tokio::test]
async fn a_schedule_change_reaches_the_till_with_its_start() {
    let s = shop().await;
    let mut local = Local::default();
    local.sync(&s.f, &s.till, 500).await;
    ok(&s
        .f
        .patch(
            &format!("/outlets/{}", id(1)),
            &s.owner,
            &json!({"name": "Kedai Satu", "businessDayCutoff": "05:00"}),
        )
        .await);
    local.sync(&s.f, &s.till, 500).await;
    let outlet = local.body("outlet", &id(1));
    assert_eq!(outlet["name"], "Kedai Satu");
    assert_eq!(outlet["businessDayCutoff"], "05:00");
    assert!(outlet["businessDayEffectiveFrom"].is_string(), "{outlet}");
}

// A deletion that the purge removed cannot be told to a device that is behind it, so that device
// downloads everything again, and one that is ahead of it does not.
#[tokio::test]
async fn a_cursor_behind_the_purge_gets_a_full_download() {
    let mut s = shop().await;
    s.f.create_profile(&s.owner, 20, &s.cashier, &[1]).await;
    let mut behind = Local::default();
    behind.sync(&s.f, &s.till, 500).await;
    let old_cursor = behind.cursor.clone().unwrap();
    assert!(behind.ids("staff_profile").contains(&id(20)));
    // A download that stopped after its first page, before the deletion below.
    let mid_download = ok(&s.f.pull(&s.till, None, 3).await)["nextCursor"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(mid_download.contains(".s."), "{mid_download:?}");

    ok(&s.f.delete(&format!("/staff/{}", id(20)), &s.owner).await);
    // The device that pulls now is ahead of the deletion.
    let mut ahead = Local::default();
    ahead.sync(&s.f, &s.till, 500).await;
    assert!(!ahead.ids("staff_profile").contains(&id(20)));
    ok(&s
        .f
        .patch(
            &format!("/roles/{}", s.cashier),
            &s.owner,
            &json!({"name": "Kasir"}),
        )
        .await);
    ahead.sync(&s.f, &s.till, 500).await;
    let ahead_cursor = ahead.cursor.clone().unwrap();

    // Nothing is purged before the tombstone is 30 days old.
    Runner::purge(s.f.db.database()).run_once().await;
    assert_eq!(
        s.f.count("sync_change where action = 'delete'").await,
        // The deactivated profile of the shop and the deleted one.
        2,
        "a new tombstone was purged"
    );
    assert_eq!(
        ok(&s.f.pull(&s.till, Some(&old_cursor), 500).await)["reset"],
        false
    );
    assert_eq!(
        ok(&s.f.pull(&s.till, Some(&mid_download), 3).await)["reset"],
        false
    );

    s.f.run(
        "update sync_change set changed_at = now() - interval '31 days' where action = 'delete'",
    )
    .await;
    let reports = Runner::purge(s.f.db.database()).run_once().await;
    assert!(
        reports
            .iter()
            .any(|report| report.name == "purge_sync_tombstones"),
        "the job did not run"
    );
    assert_eq!(s.f.count("sync_change where action = 'delete'").await, 0);

    let reply = s.f.pull(&s.till, Some(&old_cursor), 500).await;
    let result = ok(&reply);
    assert_eq!(result["reset"], true);
    let mut redone = Local::default();
    redone.apply(result);
    // A download that began before the purge starts again as well.
    assert_eq!(
        ok(&s.f.pull(&s.till, Some(&mid_download), 3).await)["reset"],
        true
    );
    assert!(redone.ids("staff_profile").contains(&id(12)));
    assert!(!redone.ids("staff_profile").contains(&id(20)));
    assert_eq!(
        ok(&s.f.pull(&s.till, Some(&ahead_cursor), 500).await)["reset"],
        false
    );
}

// A restore sets the counter of the tenant back, so a till that pulled before it holds a cursor that
// later changes pass. `db/after_restore.sql` puts the counter far ahead, so that cursor resets.
#[tokio::test]
async fn a_cursor_from_before_a_restore_gets_a_full_download_once_the_counter_passes_it() {
    let mut s = shop().await;
    let restored: i64 = s.f.scalar("select v from tenant_change_seq").await;
    for number in 20..23 {
        s.f.create_profile(&s.owner, number, &s.cashier, &[1]).await;
    }
    let mut till = Local::default();
    till.sync(&s.f, &s.till, 500).await;
    let cursor = till.cursor.clone().unwrap();

    s.f.run(&format!(
        "update tenant_change_seq set v = {restored};
         delete from sync_change where version > {restored}"
    ))
    .await;
    s.f.run(include_str!("../../db/after_restore.sql")).await;
    for number in 30..34 {
        s.f.create_profile(&s.owner, number, &s.cashier, &[1]).await;
    }

    let result = ok(&s.f.pull(&s.till, Some(&cursor), 500).await).clone();
    assert_eq!(result["reset"], true);
    till.apply(&result);
    assert!(till.ids("staff_profile").contains(&id(33)));
    assert_eq!(
        ok(&s.f.pull(&s.till, till.cursor.as_deref(), 500).await)["reset"],
        false
    );
}

// The file also reaches a tenant that has no counter row, and a second restore moves the counter
// ahead again.
#[tokio::test]
async fn the_file_for_after_a_restore_moves_every_tenant_ahead_each_time_it_runs() {
    let mut s = shop().await;
    s.f.run("delete from tenant_change_seq").await;
    let counters = "select string_agg(v || '/' || purged_through, ',') from tenant_change_seq";
    for expected in ["1000000/1000000", "2000000/2000000"] {
        s.f.run(include_str!("../../db/after_restore.sql")).await;
        assert_eq!(s.f.scalar::<String>(counters).await, expected);
    }
    // The counter still counts on from there.
    s.f.create_profile(&s.owner, 20, &s.cashier, &[1]).await;
    assert_eq!(s.f.scalar::<String>(counters).await, "2000001/2000000");
}

// A tenant writes the invoice number in its bank transfer, and `lumio-admin` finds the invoice by
// that number alone.
#[tokio::test]
async fn the_file_for_after_a_restore_moves_the_invoice_numbers_ahead() {
    let mut s = shop().await;
    let next = "select nextval('invoice_number_seq')";
    let seen: i64 = s.f.scalar(next).await;
    s.f.run(include_str!("../../db/after_restore.sql")).await;
    assert!(s.f.scalar::<i64>(next).await >= seen + 10_000);
}

// Writers that run while a till pulls, one of them rolled back, and a profile write and a role
// write at the same moment: every record the till holds ends at its last version, and nothing
// waits for ever.
#[tokio::test]
async fn a_till_that_pulls_while_writers_run_misses_no_change() {
    let mut s = shop().await;
    let tenant = s.f.tenant().await;
    let mut local = Local::default();
    local.sync(&s.f, &s.till, 7).await;
    let start = s.f.version(&tenant).await;

    let (f, owner, till, cashier) = (&s.f, &s.owner, &s.till, &s.cashier);
    let done = AtomicBool::new(false);
    let rolled_back = async {
        let mut conn = f.db.connect("lumio_app").await;
        common::run(&mut conn, "begin").await;
        sqlx::query("select set_config('app.tenant_id', $1, true)")
            .bind(&tenant)
            .execute(&mut conn)
            .await
            .unwrap();
        // The counter row is locked until the rollback, so the writers below queue behind it.
        sqlx::query("update tenant_change_seq set v = v + 1")
            .execute(&mut conn)
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(400)).await;
        common::run(&mut conn, "rollback").await;
    };
    let role_writer = async {
        for round in 0..6 {
            ok(&f
                .patch(
                    &format!("/roles/{cashier}"),
                    owner,
                    &json!({"name": format!("Kasir {round}")}),
                )
                .await);
        }
    };
    let staff_writer = async {
        for round in 0..6 {
            ok(&f
                .patch(
                    &format!("/staff/{}", id(10)),
                    owner,
                    &json!({"name": format!("Agus {round}")}),
                )
                .await);
        }
    };
    let mover = async {
        for round in 0..6 {
            let outlets = if round % 2 == 0 {
                json!([id(1), id(2)])
            } else {
                json!([id(2)])
            };
            ok(&f
                .patch(
                    &format!("/staff/{}", id(11)),
                    owner,
                    &json!({"outletIds": outlets}),
                )
                .await);
        }
    };
    let writers = async {
        tokio::join!(rolled_back, role_writer, staff_writer, mover);
        done.store(true, Ordering::SeqCst);
    };
    let puller = async {
        while !done.load(Ordering::SeqCst) {
            let reply = f.pull(till, local.cursor.as_deref(), 2).await;
            local.apply(ok(&reply));
        }
    };
    tokio::time::timeout(Duration::from_secs(120), async {
        tokio::join!(writers, puller);
    })
    .await
    .expect("a writer or the puller waited for ever");
    local.sync(&s.f, &s.till, 2).await;

    // The rolled back version was given to the next writer, so the counter moved by one for each
    // stamp that was committed: 6 for the role, 6 for profile 10, and 2 scopes for each of the 6
    // moves of profile 11.
    assert_eq!(s.f.version(&tenant).await - start, 24);

    // Every record changed during the run ends in the till at the version of its last change.
    let rows: Vec<(String, String, i64)> = sqlx::query_as(
        "select entity, record_id::text, max(version) from sync_change
         where tenant_id = $1::uuid and version > $2 and scope_outlet_id in
               ('00000000-0000-0000-0000-000000000000', $3::uuid)
         group by entity, record_id",
    )
    .bind(&tenant)
    .bind(start)
    .bind(id(1))
    .fetch_all(&mut s.f.superuser)
    .await
    .unwrap();
    assert!(rows.len() >= 3, "{rows:?}");
    for (entity, record, newest) in rows {
        match local.records.get(&(entity.clone(), record.clone())) {
            Some((held, _)) => assert_eq!(*held, newest, "{entity} {record}"),
            // Profile 11 is in outlet 1 only half of the time.
            None => assert_eq!((entity.as_str(), record), ("staff_profile", id(11))),
        }
    }
    assert_eq!(local.body("role", cashier)["name"], "Kasir 5");
    assert_eq!(local.body("staff_profile", &id(10))["name"], "Agus 5");
}

#[tokio::test]
async fn a_pull_is_contact_and_unlocks_a_locked_device() {
    let mut s = shop().await;
    let device = s.till.device.device.clone();
    s.f.run(&format!(
        "update device set last_contact_at = now() - interval '8 days' where id = '{device}'"
    ))
    .await;
    let silent = s.f.last_contact(&device).await;
    let locked = ok(&s.f.get(&format!("/devices/{device}"), &s.owner).await)["state"].clone();
    assert_eq!(locked, "locked");

    let reply = s.f.pull(&s.till, None, 500).await;
    let state = &ok(&reply)["deviceState"];
    let after = s.f.last_contact(&device).await;
    assert_ne!(after, silent);
    let seconds: f64 = s.f
        .scalar(&format!(
            "select extract(epoch from now() - last_contact_at)::float8 from device where id = '{device}'"
        ))
        .await;
    assert!((0.0..60.0).contains(&seconds), "{seconds}");
    let lock_gap: f64 =
        s.f.scalar(&format!(
            "select extract(epoch from '{}'::timestamptz - last_contact_at)::float8
             from device where id = '{device}'",
            state["offlineLockAt"].as_str().unwrap()
        ))
        .await;
    assert!((lock_gap - 7.0 * 86_400.0).abs() < 1.0, "{lock_gap}");
    let now = ok(&s.f.get(&format!("/devices/{device}"), &s.owner).await)["state"].clone();
    assert_eq!(now, "active");

    // A second pull inside the minute writes nothing.
    ok(&s.f.pull(&s.till, None, 500).await);
    assert_eq!(s.f.last_contact(&device).await, after);
    // A contact older than a minute is written again.
    s.f.run(&format!(
        "update device set last_contact_at = now() - interval '2 minutes' where id = '{device}'"
    ))
    .await;
    let old = s.f.last_contact(&device).await;
    ok(&s.f.pull(&s.till, None, 500).await);
    assert_ne!(s.f.last_contact(&device).await, old);
}

#[tokio::test]
async fn the_device_state_is_the_subscription_and_the_versions() {
    let mut s = shop().await;
    s.f.app = app_with_min_versions(
        s.f.db.database(),
        MinVersions {
            cashier_android: lumio_api::ClientVersion::parse("1.5").unwrap(),
            cashier_desktop: lumio_api::ClientVersion::parse("2.0.0").unwrap(),
        },
    );
    let status = ok(&send(
        &s.f.app,
        bearer(axum::http::Method::GET, SUBSCRIPTION_STATUS, &s.till.access),
    )
    .await)
    .clone();

    let state = |reply: &Reply| ok(reply)["deviceState"].clone();
    let reply = s.f.pull(&s.till, None, 5).await;
    let active = state(&reply);
    assert_eq!(active["status"], "active");
    assert_eq!(active["subscription"], status);
    assert_eq!(active["deviceSellingAllowed"], true);
    // 1.4.2 is below 1.5, and the answer says so without refusing anything.
    assert_eq!(active["minClientVersion"], "1.5");
    assert_eq!(active["updateRequired"], true);
    assert_eq!(ok(&reply)["changes"].as_array().unwrap().len(), 5);

    for (app, version, minimum, update) in [
        ("cashier-android", "1.5", "1.5", false),
        ("cashier-android", "1.5.0.0", "1.5", false),
        ("cashier-android", "1.10", "1.5", false),
        ("cashier-android", "1.4.99", "1.5", true),
        ("cashier-desktop", "1.99", "2.0.0", true),
        ("cashier-desktop", "2", "2.0.0", false),
    ] {
        let mut body = s.till.body(None, 5);
        body["clientVersion"] = json!(version);
        let reply = s.f.pull_with(&s.till.access, Some(app), &body).await;
        let state = state(&reply);
        assert_eq!(state["minClientVersion"], minimum, "{app} {version}");
        assert_eq!(state["updateRequired"], update, "{app} {version}");
    }

    // A lapsed tenant still pulls and learns it cannot sell.
    s.f.run("update subscription set trial_ends_at = now() - interval '8 days'")
        .await;
    let reply = s.f.pull(&s.till, None, 5).await;
    let lapsed = state(&reply);
    assert_eq!(lapsed["subscription"]["state"], "read_only");
    assert_eq!(lapsed["deviceSellingAllowed"], false);
    assert_eq!(lapsed["status"], "active");
    assert_eq!(
        lapsed["subscription"],
        *ok(&send(
            &s.f.app,
            bearer(axum::http::Method::GET, SUBSCRIPTION_STATUS, &s.till.access)
        )
        .await)
    );
    assert_eq!(ok(&reply)["changes"].as_array().unwrap().len(), 5);
}

#[tokio::test]
async fn no_minimum_means_no_update_is_asked() {
    let s = shop().await;
    let mut body = s.till.body(None, 5);
    body["clientVersion"] = json!("0");
    let reply =
        s.f.pull_with(&s.till.access, Some("cashier-android"), &body)
            .await;
    let state = &ok(&reply)["deviceState"];
    assert_eq!(state["minClientVersion"], "0");
    assert_eq!(state["updateRequired"], false);
}

#[tokio::test]
async fn a_revoked_device_gets_403_and_a_stale_epoch_gets_409_with_nothing_written() {
    let mut s = shop().await;
    let device = s.till.device.device.clone();
    s.f.run(&format!(
        "update device set last_contact_at = now() - interval '2 hours' where id = '{device}'"
    ))
    .await;
    let contact = s.f.last_contact(&device).await;

    for epoch in [
        id(99),
        "0196A3F0-7B3C-7D2E-9C1A-000000000001".to_owned(),
        "not a uuid".to_owned(),
        s.till.device.epoch.to_uppercase(),
        "x".repeat(64),
    ] {
        let mut body = s.till.body(None, 5);
        body["deviceEpoch"] = json!(epoch);
        let reply =
            s.f.pull_with(&s.till.access, Some("cashier-android"), &body)
                .await;
        assert_error(&reply, StatusCode::CONFLICT, "E-200001", "_root");
    }
    assert_eq!(s.f.last_contact(&device).await, contact);

    ok(&s.f.post(&revoke_path(&device), &s.owner, &json!({})).await);
    let reply = s.f.pull(&s.till, None, 5).await;
    assert_error(&reply, StatusCode::FORBIDDEN, "E-170005", "_root");
    assert_eq!(s.f.last_contact(&device).await, contact);
}

#[tokio::test]
async fn a_pull_without_a_device_credential_gets_401() {
    let s = shop().await;
    let body = s.till.body(None, 5);
    for access in ["0".repeat(64), "abc".to_owned()] {
        let reply = s.f.pull_with(&access, Some("cashier-android"), &body).await;
        common::assert_not_signed_in(&reply);
    }
    let request = Request::post(PULL)
        .header(header::CONTENT_TYPE, "application/json")
        .header(APP_HEADER, "cashier-android")
        .body(Body::from(body.to_string()))
        .unwrap();
    common::assert_not_signed_in(&send(&s.f.app, request).await);
    // The owner's session is no device credential.
    let request = Request::post(PULL)
        .header(header::COOKIE, &s.owner.cookie)
        .header("x-csrf-token", &s.owner.csrf)
        .header(header::CONTENT_TYPE, "application/json")
        .header(APP_HEADER, "cashier-android")
        .body(Body::from(body.to_string()))
        .unwrap();
    common::assert_not_signed_in(&send(&s.f.app, request).await);
}

#[tokio::test]
async fn a_request_that_breaks_a_rule_is_refused_with_the_field() {
    let s = shop().await;
    let refuse = async |change: &dyn Fn(&mut Value), app: Option<&str>, field: &str| {
        let mut body = s.till.body(None, 5);
        change(&mut body);
        let reply = s.f.pull_with(&s.till.access, app, &body).await;
        let code = if field == "x-lumio-app" {
            "E-100008"
        } else {
            "E-100005"
        };
        assert_error(&reply, StatusCode::BAD_REQUEST, code, field);
    };
    let android = Some("cashier-android");
    refuse(&|body| body["limit"] = json!(0), android, "limit").await;
    refuse(&|body| body["limit"] = json!(501), android, "limit").await;
    refuse(&|body| body["limit"] = json!(-5), android, "limit").await;
    refuse(
        &|body| body["clientVersion"] = json!(""),
        android,
        "clientVersion",
    )
    .await;
    refuse(
        &|body| body["clientVersion"] = json!("1.2.3-beta"),
        android,
        "clientVersion",
    )
    .await;
    refuse(
        &|body| body["clientVersion"] = json!("1.2.3.4.5"),
        android,
        "clientVersion",
    )
    .await;
    refuse(
        &|body| body["clientVersion"] = json!("1".repeat(33)),
        android,
        "clientVersion",
    )
    .await;
    refuse(
        &|body| body["deviceEpoch"] = json!(""),
        android,
        "deviceEpoch",
    )
    .await;
    refuse(
        &|body| body["deviceEpoch"] = json!("a".repeat(65)),
        android,
        "deviceEpoch",
    )
    .await;
    refuse(
        &|body| body["cursor"] = json!("a".repeat(513)),
        android,
        "cursor",
    )
    .await;
    refuse(&|_| {}, None, "x-lumio-app").await;
    refuse(&|_| {}, Some("owner-android"), "x-lumio-app").await;
    refuse(&|_| {}, Some("Cashier-Android"), "x-lumio-app").await;
    refuse(&|_| {}, Some(""), "x-lumio-app").await;

    // A body of the wrong shape.
    for body in [
        json!({}),
        json!({"deviceEpoch": 1, "clientVersion": "1.0"}),
        json!({"deviceEpoch": s.till.device.epoch, "clientVersion": "1.0", "limit": "5"}),
    ] {
        let reply = s.f.pull_with(&s.till.access, android, &body).await;
        assert_error(&reply, StatusCode::BAD_REQUEST, "E-100005", "_root");
    }
    // The limit is optional, the cursor is optional and an epoch of the right length is checked
    // after the shape, so an unknown one is a 409 and not a 400.
    let body = json!({"deviceEpoch": s.till.device.epoch, "clientVersion": "1.0"});
    ok(&s.f.pull_with(&s.till.access, android, &body).await);
}

#[tokio::test]
async fn a_cursor_the_server_does_not_accept_starts_a_full_download() {
    let mut s = shop().await;
    let mut local = Local::default();
    local.sync(&s.f, &s.till, 500).await;
    let good = local.cursor.clone().unwrap();
    assert_eq!(
        ok(&s.f.pull(&s.till, Some(&good), 500).await)["reset"],
        false
    );

    let tenant = s.f.tenant().await;
    let ahead = s.f.version(&tenant).await + 100;
    let fingerprint = good.split('.').nth(1).unwrap().to_owned();
    let epoch = &s.till.device.epoch;
    let other_print = good.replacen(&fingerprint, "00000000", 1);
    let other_epoch = good.replacen(epoch, &id(77), 1);
    let beyond = format!("v8.{fingerprint}.{epoch}.c.{ahead}");
    for cursor in [
        "garbage".to_owned(),
        String::new(),
        "v8".to_owned(),
        // The prefix before the refunds of the sales of a till, the one before the item body gained
        // its sale kind, the one before the cash refunds, the one before the item body gained its
        // thumbnails, the one before it its groups and its recipe, the one before it the receipt
        // settings and the printers, and the one before it the rate and the tenders.
        good.replacen("v8", "v7", 1),
        good.replacen("v8", "v6", 1),
        good.replacen("v8", "v5", 1),
        good.replacen("v8", "v4", 1),
        good.replacen("v8", "v3", 1),
        good.replacen("v8", "v2", 1),
        good.replacen("v8", "v1", 1),
        other_print,
        other_epoch,
        beyond,
        format!("v8.{fingerprint}.{epoch}.c.-1"),
        format!("v8.{fingerprint}.{epoch}.s.1.role.not-a-uuid"),
        format!("v8.{fingerprint}.{epoch}.s.{ahead}.role.{}", id(1)),
    ] {
        let reply = s.f.pull(&s.till, Some(&cursor), 500).await;
        let result = ok(&reply);
        assert_eq!(result["reset"], true, "{cursor:?}");
        let mut fresh = Local::default();
        fresh.apply(result);
        assert_eq!(fresh.ids("role"), local.ids("role"), "{cursor:?}");
    }
    // The cursor of one till is no cursor of another.
    s.f.add_outlet(&s.owner, 3, "Kedai 3").await;
    let other = s.f.till(&s.owner, 3, &KEY_B).await;
    let reply = s.f.pull(&other, Some(&good), 500).await;
    assert_eq!(ok(&reply)["reset"], true);
}

#[tokio::test]
async fn a_device_pulls_its_own_outlet_and_tenant_only() {
    let mut s = shop().await;
    sign_up(&s.f.app, &mut s.f.inbox, OTHER_EMAIL).await;
    let other = s.f.sign_in(OTHER_EMAIL).await;
    s.f.add_outlet(&other, 1, "Warung").await;
    let warung = s.f.till(&other, 1, &KEY_B).await;
    let second = s.f.till(&s.owner, 2, &KEY_B).await;

    let mut local = Local::default();
    local.sync(&s.f, &s.till, 500).await;
    let mut foreign = Local::default();
    foreign.sync(&s.f, &warung, 500).await;
    let mut two = Local::default();
    two.sync(&s.f, &second, 500).await;

    // The same id in two tenants is two outlets, and each till reads its own.
    assert_eq!(foreign.body("outlet", &id(1))["name"], "Warung");
    assert_eq!(local.body("outlet", &id(1))["name"], "Kedai 1");
    assert_eq!(foreign.ids("staff_profile").len(), 1);
    assert!(foreign.ids("role").is_disjoint(&local.ids("role")));
    // Outlet 2 sees its own profile and the profile of all outlets, and no profile of outlet 1.
    assert_eq!(two.ids("outlet"), set(&[id(2)]));
    let profiles = two.ids("staff_profile");
    assert!(profiles.contains(&id(11)) && profiles.contains(&id(12)));
    assert!(!profiles.contains(&id(10)));

    // A change of the first tenant is not in the log of the second.
    ok(&s
        .f
        .patch(
            &format!("/roles/{}", s.cashier),
            &s.owner,
            &json!({"name": "Kasir"}),
        )
        .await);
    let reply = s.f.pull(&warung, foreign.cursor.as_deref(), 500).await;
    assert_eq!(ok(&reply)["changes"], json!([]));
}

// A tenant that has never written has no counter row, and its first pull still works.
#[tokio::test]
async fn a_tenant_without_a_change_log_pulls() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 1, "Kedai 1").await;
    let till = f.till(&owner, 1, &KEY_A).await;
    f.run("delete from sync_change").await;
    f.run("delete from tenant_change_seq").await;

    let reply = f.pull(&till, None, 500).await;
    let result = ok(&reply);
    assert_eq!(result["reset"], true);
    assert!(result["nextCursor"].as_str().unwrap().ends_with(".c.0"));
    let mut local = Local::default();
    local.apply(result);
    assert_eq!(local.ids("outlet"), set(&[id(1)]));
    let reply = f.pull(&till, local.cursor.as_deref(), 500).await;
    assert_eq!(ok(&reply)["changes"], json!([]));
}
