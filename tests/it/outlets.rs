use axum::{
    body::Body,
    http::{Method, Request, StatusCode},
};
use serde_json::{Value, json};

use crate::common::{
    APP_SIGN_IN, EMAIL, PASSWORD, Reply, SignedIn, assert_error, assert_not_signed_in, bearer,
    denied,
    device::revoke_path,
    fixture::{Fixture, archive_path, column, commit_later, created, id, ok},
    out_of_scope, post_json, query_refused, run, send, sign_up, until_waiting,
};

const OTHER_EMAIL: &str = "budi@kopibudi.example";
const MANAGER_EMAIL: &str = "dewi@warungsiti.example";
const CASHIER_EMAIL: &str = "agus@warungsiti.example";
const TENANT: &str = "/tenant";
const OUTLETS: &str = "/outlets";
const LEGAL_ENTITIES: &str = "/legal-entities";

fn outlet_path(number: u32) -> String {
    format!("{OUTLETS}/{}", id(number))
}

fn outlet_body(number: u32, name: &str) -> Value {
    json!({"id": id(number), "name": name, "timeZone": "Asia/Jakarta"})
}

impl Fixture {
    async fn add_legal_entity(&self, who: &SignedIn, number: u32, name: &str) {
        let body = json!({"id": id(number), "name": name});
        created(&self.post(LEGAL_ENTITIES, who, &body).await);
    }
}

fn names(reply: &Reply) -> Vec<&str> {
    column(ok(reply), "name")
}

#[tokio::test]
async fn a_connection_ended_under_a_statement_gives_503_and_the_next_request_works() {
    let f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    let mut held = f.hold("lock table outlet").await;
    let mut other = f.db.connect("postgres").await;

    let terminate = async {
        until_waiting(&mut other, 1).await;
        run(
            &mut other,
            "select pg_terminate_backend(pid) from pg_stat_activity
             where wait_event_type = 'Lock' and datname = current_database()",
        )
        .await;
    };
    let (reply, ()) = tokio::join!(f.get(OUTLETS, &owner), terminate);
    assert_error(&reply, StatusCode::SERVICE_UNAVAILABLE, "E-100004", "_root");

    run(&mut held, "rollback").await;
    ok(&f.get(OUTLETS, &owner).await);
}

#[tokio::test]
async fn a_first_create_gives_201_a_repeat_200_and_another_body_409() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_legal_entity(&owner, 900, "PT Kopi Nusantara").await;

    let body = json!({
        "id": id(1),
        "name": "Kedai Pusat",
        "timeZone": "Asia/Makassar",
        "address": "Jl. Pahlawan No. 12, Samarinda",
        "legalEntityId": id(900),
        "businessDayCutoff": "04:00",
    });
    let first = f.post(OUTLETS, &owner, &body).await;
    let outlet = created(&first);
    assert_eq!(
        outlet,
        &json!({
            "id": id(1),
            "name": "Kedai Pusat",
            "address": "Jl. Pahlawan No. 12, Samarinda",
            "phone": null,
            "receiptPrefix": null,
            "legalEntityId": id(900),
            "timeZone": "Asia/Makassar",
            "businessDayCutoff": "04:00",
            "businessDayEffectiveFrom": null,
            "currentBusinessDate": outlet["currentBusinessDate"],
            "isActive": true,
            "createdAt": outlet["createdAt"],
            "updatedAt": outlet["updatedAt"],
        })
    );
    assert_eq!(f.audit_entries("outlet.create").await, 1);
    let rows: i64 = f
        .scalar("select count(*) from outlet_business_day where not isfinite(effective_from)")
        .await;
    assert_eq!(rows, 1);

    // The key order, an unknown field and an explicit null for an absent one change nothing.
    let repeat = f
        .post(
            OUTLETS,
            &owner,
            &json!({
                "businessDayCutoff": "04:00",
                "extra": true,
                "legalEntityId": id(900),
                "phone": null,
                "address": "Jl. Pahlawan No. 12, Samarinda",
                "timeZone": "Asia/Makassar",
                "name": "Kedai Pusat",
                "id": id(1),
            }),
        )
        .await;
    assert_eq!(ok(&repeat), outlet);
    assert_eq!(f.audit_entries("outlet.create").await, 1);

    let other = f
        .post(
            OUTLETS,
            &owner,
            &json!({"id": id(1), "name": "Kedai Lain", "timeZone": "Asia/Makassar"}),
        )
        .await;
    assert_error(&other, StatusCode::CONFLICT, "E-100009", "_root");
    let other_cutoff = f
        .post(OUTLETS, &owner, &{
            let mut body = body.clone();
            body["businessDayCutoff"] = json!("05:00");
            body
        })
        .await;
    assert_error(&other_cutoff, StatusCode::CONFLICT, "E-100009", "_root");
    let outlets = f.count("outlet").await;
    assert_eq!(outlets, 1);

    // An absent cut-off is 00:00, and saying so repeats the create.
    let plain = f.post(OUTLETS, &owner, &outlet_body(2, "Kedai Dua")).await;
    assert_eq!(created(&plain)["businessDayCutoff"], "00:00");
    let mut explicit = outlet_body(2, "Kedai Dua");
    explicit["businessDayCutoff"] = json!("00:00");
    assert_eq!(
        f.post(OUTLETS, &owner, &explicit).await.status,
        StatusCode::OK
    );
}

#[tokio::test]
async fn a_manager_sees_only_the_outlets_they_hold() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    for number in 1..=3 {
        f.add_outlet(&owner, number, &format!("Kedai {number}"))
            .await;
    }
    // The outlet that the manager holds is archived later: archiving keeps the assignment.
    let manager = f
        .add_staff(MANAGER_EMAIL, "Manager", &[id(1).as_str(), id(2).as_str()])
        .await;
    assert_eq!(
        f.get("/auth/get-session", &manager).await.body["result"]["outletIds"],
        json!([id(1), id(2)])
    );

    let list = f.get(OUTLETS, &manager).await;
    assert_eq!(names(&list), ["Kedai 1", "Kedai 2"]);
    assert_eq!(
        list.body["meta"],
        json!({"page": 1, "pageSize": 50, "total": 2})
    );
    assert_eq!(
        ok(&f.get(&outlet_path(1), &manager).await)["name"],
        "Kedai 1"
    );

    let outside = f.get(&outlet_path(3), &manager).await;
    assert_error(&outside, StatusCode::FORBIDDEN, "E-180002", "_root");
    let unknown = f.get(&outlet_path(77), &manager).await;
    assert_error(&unknown, StatusCode::NOT_FOUND, "E-180001", "_root");

    let owner_list = f.get(OUTLETS, &owner).await;
    assert_eq!(owner_list.body["meta"]["total"], 3);

    // Another tenant's outlet is unknown, not outside the scope.
    sign_up(&f.app, &mut f.inbox, OTHER_EMAIL).await;
    let other = f.sign_in(OTHER_EMAIL).await;
    f.add_outlet(&other, 50, "Kopi Budi").await;
    for who in [&owner, &manager] {
        let reply = f.get(&outlet_path(50), who).await;
        assert_error(&reply, StatusCode::NOT_FOUND, "E-180001", "_root");
    }
    assert_eq!(names(&f.get(OUTLETS, &other).await), ["Kopi Budi"]);

    let archived = f.post(&archive_path(1), &owner, &json!({})).await;
    assert_eq!(ok(&archived)["isActive"], false);
    assert_eq!(
        names(&f.get(OUTLETS, &manager).await),
        ["Kedai 1", "Kedai 2"]
    );
    assert_eq!(
        names(&f.get(&format!("{OUTLETS}?isActive=false"), &manager).await),
        ["Kedai 1"]
    );
}

#[tokio::test]
async fn an_owner_profile_that_works_in_some_outlets_cannot_create_one() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 1, "Kedai 1").await;
    let partial = f.add_staff(MANAGER_EMAIL, "Owner", &[id(1).as_str()]).await;

    let reply = f.post(OUTLETS, &partial, &outlet_body(2, "Kedai 2")).await;
    assert_error(&reply, StatusCode::FORBIDDEN, "E-180002", "_root");
    let own = f
        .patch(&outlet_path(1), &partial, &json!({"phone": "0541 123456"}))
        .await;
    assert_eq!(ok(&own)["phone"], "0541 123456");
    f.add_outlet(&owner, 2, "Kedai 2").await;
    let outside = f
        .patch(&outlet_path(2), &partial, &json!({"phone": "0541 123456"}))
        .await;
    assert_error(&outside, StatusCode::FORBIDDEN, "E-180002", "_root");
}

#[tokio::test]
async fn only_a_user_of_every_outlet_renames_the_business_and_writes_its_legal_entities() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 1, "Kedai 1").await;
    f.add_legal_entity(&owner, 900, "PT A").await;
    let partial = f.add_staff(MANAGER_EMAIL, "Owner", &[id(1).as_str()]).await;
    let audit_before = f.count("audit_event").await;
    let legal_entity = format!("{LEGAL_ENTITIES}/{}", id(900));

    out_of_scope(&f.patch(TENANT, &partial, &json!({"name": "Baru"})).await);
    out_of_scope(
        &f.post(
            LEGAL_ENTITIES,
            &partial,
            &json!({"id": id(901), "name": "PT B"}),
        )
        .await,
    );
    out_of_scope(
        &f.patch(&legal_entity, &partial, &json!({"name": "Baru"}))
            .await,
    );
    assert_eq!(ok(&f.get(TENANT, &partial).await)["name"], "Warung Bu Siti");
    assert_eq!(names(&f.get(LEGAL_ENTITIES, &partial).await), ["PT A"]);
    assert_eq!(f.count("audit_event").await, audit_before);

    ok(&f.patch(TENANT, &owner, &json!({"name": "Baru"})).await);
    f.add_legal_entity(&owner, 901, "PT B").await;
    ok(&f
        .patch(&legal_entity, &owner, &json!({"name": "PT C"}))
        .await);
}

#[tokio::test]
async fn a_user_without_the_permission_gets_e_110011_before_anything_else_is_checked() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 1, "Kedai 1").await;
    f.add_legal_entity(&owner, 900, "PT A").await;
    let manager = f.add_staff(MANAGER_EMAIL, "Manager", &[]).await;
    let cashier = f.add_staff(CASHIER_EMAIL, "Cashier", &[]).await;
    let audit_before = f.count("audit_event").await;

    // A manager reads but does not manage. The ids need not exist, and the body need not make
    // sense to the service, so no answer says which ones do.
    let unknown = outlet_path(77);
    let archive = format!("{unknown}/archive");
    let legal_entity = format!("{LEGAL_ENTITIES}/{}", id(901));
    denied(&f.patch(TENANT, &manager, &json!({"name": "X"})).await);
    denied(&f.post(OUTLETS, &manager, &outlet_body(5, "Kedai 5")).await);
    denied(&f.patch(&unknown, &manager, &json!({"name": "X"})).await);
    denied(&f.post(&archive, &manager, &json!({})).await);
    denied(
        &f.post(
            LEGAL_ENTITIES,
            &manager,
            &json!({"id": id(902), "name": "PT B"}),
        )
        .await,
    );
    denied(
        &f.patch(&legal_entity, &manager, &json!({"name": "X"}))
            .await,
    );
    // A cashier does not even read.
    denied(&f.get(OUTLETS, &cashier).await);
    denied(&f.get(&unknown, &cashier).await);
    denied(&f.get(LEGAL_ENTITIES, &cashier).await);
    denied(&f.post(OUTLETS, &cashier, &outlet_body(6, "Kedai 6")).await);
    // The tenant needs a sign-in only.
    assert_eq!(ok(&f.get(TENANT, &cashier).await)["name"], "Warung Bu Siti");
    assert_eq!(ok(&f.get(TENANT, &manager).await)["name"], "Warung Bu Siti");

    let audit_after = f.count("audit_event").await;
    assert_eq!(audit_after, audit_before);
}

#[tokio::test]
async fn a_read_only_tenant_lists_but_cannot_write() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 1, "Kedai 1").await;
    f.add_legal_entity(&owner, 900, "PT A").await;
    let audit_before = f.count("audit_event").await;
    // The trial ended 8 days ago and the grace lasts 7.
    f.run("update subscription set trial_ends_at = now() - interval '8 days'")
        .await;

    assert_eq!(names(&f.get(OUTLETS, &owner).await), ["Kedai 1"]);
    assert_eq!(ok(&f.get(&outlet_path(1), &owner).await)["name"], "Kedai 1");
    assert_eq!(names(&f.get(LEGAL_ENTITIES, &owner).await), ["PT A"]);
    assert_eq!(ok(&f.get(TENANT, &owner).await)["name"], "Warung Bu Siti");

    let refused = |reply: &Reply| assert_error(reply, StatusCode::FORBIDDEN, "E-100010", "_root");
    refused(&f.post(OUTLETS, &owner, &outlet_body(2, "Kedai 2")).await);
    refused(
        &f.patch(&outlet_path(1), &owner, &json!({"name": "Baru"}))
            .await,
    );
    refused(&f.post(&archive_path(1), &owner, &json!({})).await);
    refused(&f.patch(TENANT, &owner, &json!({"name": "Baru"})).await);
    refused(
        &f.post(
            LEGAL_ENTITIES,
            &owner,
            &json!({"id": id(901), "name": "PT B"}),
        )
        .await,
    );
    refused(
        &f.patch(
            &format!("{LEGAL_ENTITIES}/{}", id(900)),
            &owner,
            &json!({"name": "Baru"}),
        )
        .await,
    );
    let outlets = f.count("outlet").await;
    assert_eq!(outlets, 1);
    assert_eq!(f.audit_entries("outlet.update").await, 0);
    let audit_after = f.count("audit_event").await;
    assert_eq!(audit_after, audit_before);

    // Paying lifts the block at the next write.
    f.run("update subscription set trial_ends_at = now() + interval '1 day'")
        .await;
    f.add_outlet(&owner, 2, "Kedai 2").await;
}

#[tokio::test]
async fn archiving_needs_no_device_and_a_repeat_is_safe() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 1, "Kedai 1").await;
    f.add_outlet(&owner, 2, "Kedai 2").await;
    let archive = archive_path(1);
    f.add_devices(1, &["A"]).await;

    let blocked = f.post(&archive, &owner, &json!({})).await;
    assert_error(&blocked, StatusCode::CONFLICT, "E-180003", "_root");
    assert_eq!(f.audit_entries("outlet.archive").await, 0);

    f.run("delete from device").await;
    let archived = f.post(&archive, &owner, &json!({})).await;
    assert_eq!(ok(&archived)["isActive"], false);
    let again = f.post(&archive, &owner, &json!({})).await;
    assert_eq!(ok(&again), ok(&archived));
    assert_eq!(f.audit_entries("outlet.archive").await, 1);
    let (before, after) = f.audit_values("outlet.archive").await;
    assert_eq!(
        (before, after),
        (
            Some(json!({"isActive": true})),
            Some(json!({"isActive": false}))
        )
    );

    let changed = f
        .patch(&outlet_path(1), &owner, &json!({"name": "Baru"}))
        .await;
    assert_error(&changed, StatusCode::CONFLICT, "E-180004", "_root");
    assert_eq!(names(&f.get(OUTLETS, &owner).await), ["Kedai 1", "Kedai 2"]);
    assert_eq!(
        names(&f.get(&format!("{OUTLETS}?isActive=true"), &owner).await),
        ["Kedai 2"]
    );
    assert_eq!(
        names(&f.get(&format!("{OUTLETS}?isActive=false"), &owner).await),
        ["Kedai 1"]
    );
    let missing = f.post(&archive_path(77), &owner, &json!({})).await;
    assert_error(&missing, StatusCode::NOT_FOUND, "E-180001", "_root");
}

#[tokio::test]
async fn only_a_device_that_is_not_revoked_blocks_the_archive() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 1, "Kedai 1").await;
    f.add_devices(1, &["A", "B", "C"]).await;
    let archive = archive_path(1);
    let (first, second, third) = (
        f.device_id(1, "A").await,
        f.device_id(1, "B").await,
        f.device_id(1, "C").await,
    );

    // An active device blocks it, and so does a locked one.
    f.run(&format!(
        "update device set last_contact_at = now() - interval '8 days' where id = '{second}'"
    ))
    .await;
    let blocked = f.post(&archive, &owner, &json!({})).await;
    assert_error(&blocked, StatusCode::CONFLICT, "E-180003", "_root");
    for device in [&first, &third] {
        ok(&f.post(&revoke_path(device), &owner, &json!({})).await);
        let blocked = f.post(&archive, &owner, &json!({})).await;
        assert_error(&blocked, StatusCode::CONFLICT, "E-180003", "_root");
    }
    assert_eq!(f.audit_entries("outlet.archive").await, 0);

    // Once every device is revoked the outlet is archived, and the devices stay.
    ok(&f.post(&revoke_path(&second), &owner, &json!({})).await);
    let archived = f.post(&archive, &owner, &json!({})).await;
    assert_eq!(ok(&archived)["isActive"], false);
    assert_eq!(f.audit_entries("outlet.archive").await, 1);
    assert_eq!(f.count("device").await, 3);
}

#[tokio::test]
async fn a_body_that_breaks_a_rule_is_invalid_body_and_names_the_field() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    let invalid = |reply: Reply, field: &str| {
        assert_error(&reply, StatusCode::BAD_REQUEST, "E-100005", field);
    };
    let with = |key: &str, value: Value| {
        let mut body = outlet_body(1, "Kedai 1");
        body[key] = value;
        body
    };

    let cases = [
        ("timeZone", json!("Asia/Tokyo"), "_root"),
        ("name", json!(" Kedai"), "name"),
        ("name", json!(""), "name"),
        ("name", json!("K".repeat(101)), "name"),
        ("name", json!("Ke\u{7}dai"), "name"),
        ("address", json!("A".repeat(301)), "address"),
        ("phone", json!("1".repeat(33)), "phone"),
        ("id", json!("not-a-uuid"), "id"),
        ("legalEntityId", json!("nope"), "legalEntityId"),
        // A legal entity that does not exist, or that another tenant owns.
        ("legalEntityId", json!(id(999)), "legalEntityId"),
    ];
    for (key, value, field) in cases {
        invalid(f.post(OUTLETS, &owner, &with(key, value)).await, field);
    }
    for cutoff in ["24:00", "4:00", "04:60", "04:00:00", "0400", ""] {
        invalid(
            f.post(OUTLETS, &owner, &with("businessDayCutoff", json!(cutoff)))
                .await,
            "businessDayCutoff",
        );
    }
    invalid(
        f.post(OUTLETS, &owner, &json!({"id": id(1), "name": "X"}))
            .await,
        "_root",
    );
    invalid(
        f.patch(&outlet_path(1), &owner, &json!({"timeZone": "UTC"}))
            .await,
        "_root",
    );
    invalid(
        f.post(LEGAL_ENTITIES, &owner, &json!({"id": id(900), "name": ""}))
            .await,
        "name",
    );
    invalid(
        f.patch(TENANT, &owner, &json!({"name": "  "})).await,
        "name",
    );

    // A path or query parameter is E-100008 on its name. A query that cannot be read as a whole,
    // such as a number that is not a number, is on `_root`.
    let query = |reply: Reply, field: &str| query_refused(&reply, field);
    query(
        f.get(&format!("{OUTLETS}/not-a-uuid"), &owner).await,
        "outletId",
    );
    query(f.get(&format!("{OUTLETS}?page=0"), &owner).await, "page");
    query(f.get(&format!("{OUTLETS}?page=x"), &owner).await, "_root");
    query(
        f.get(&format!("{OUTLETS}?pageSize=201"), &owner).await,
        "pageSize",
    );
    query(
        f.get(&format!("{OUTLETS}?pageSize=0"), &owner).await,
        "pageSize",
    );
    query(
        f.get(&format!("{OUTLETS}?sort=address"), &owner).await,
        "sort",
    );
    query(
        f.get(&format!("{OUTLETS}?isActive=maybe"), &owner).await,
        "_root",
    );
    query(
        f.get(&format!("{OUTLETS}?legalEntityId=x"), &owner).await,
        "legalEntityId",
    );
    query(
        f.get(&format!("{LEGAL_ENTITIES}?page=-1"), &owner).await,
        "_root",
    );
    query(
        f.patch(&format!("{OUTLETS}/x"), &owner, &json!({})).await,
        "outletId",
    );

    let outlets = f.count("outlet").await;
    assert_eq!(outlets, 0);
}

#[tokio::test]
async fn the_current_business_date_follows_the_values_in_force() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    // A cut-off of 23:59 has not been reached today, except in the last minute of the day, and one
    // of 00:00 always has.
    for (number, name, cutoff) in [(1, "Kedai 1", "23:59"), (2, "Kedai 2", "00:00")] {
        let mut body = outlet_body(number, name);
        body["businessDayCutoff"] = json!(cutoff);
        created(&f.post("/outlets", &owner, &body).await);
    }
    let today: String = f
        .scalar("select (now() at time zone 'Asia/Jakarta')::date::text")
        .await;
    let yesterday: String = f
        .scalar("select ((now() at time zone 'Asia/Jakarta')::date - 1)::text")
        .await;

    let list = f.get("/outlets", &owner).await;
    assert_eq!(ok(&list)[0]["currentBusinessDate"], yesterday);
    assert_eq!(ok(&list)[1]["currentBusinessDate"], today);

    // The new cut-off has started the business date of today already, but it waits.
    let changed = f
        .patch(
            &outlet_path(1),
            &owner,
            &json!({"businessDayCutoff": "00:00"}),
        )
        .await;
    assert!(ok(&changed)["businessDayEffectiveFrom"].is_string());
    assert_eq!(ok(&changed)["businessDayCutoff"], "00:00");
    assert_eq!(ok(&changed)["currentBusinessDate"], yesterday);
    let one = f.get(&outlet_path(1), &owner).await;
    assert_eq!(ok(&one)["currentBusinessDate"], yesterday);
}

#[tokio::test]
async fn a_cutoff_change_applies_from_t2_and_a_second_change_replaces_it() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 1, "Kedai 1").await;

    let changed = f
        .patch(
            &outlet_path(1),
            &owner,
            &json!({"businessDayCutoff": "04:00"}),
        )
        .await;
    let outlet = ok(&changed);
    assert_eq!(outlet["businessDayCutoff"], "04:00");
    assert_eq!(outlet["timeZone"], "Asia/Jakarta");
    let effective_from = outlet["businessDayEffectiveFrom"]
        .as_str()
        .unwrap()
        .to_owned();
    let rows = f.count("outlet_business_day").await;
    assert_eq!(rows, 2);
    let (before, after) = f.audit_values("outlet.update").await;
    assert_eq!(
        (before, after),
        (
            Some(json!({"businessDayCutoff": "00:00"})),
            Some(json!({"businessDayCutoff": "04:00"}))
        )
    );

    // T2 is 04:00 in Jakarta, less than a day and four hours away.
    let t2 = "(select effective_from from outlet_business_day where isfinite(effective_from))";
    let local_time: String = f
        .scalar(&format!(
            "select to_char({t2} at time zone 'Asia/Jakarta', 'HH24:MI')"
        ))
        .await;
    assert_eq!(local_time, "04:00");
    let in_future: bool = f
        .scalar(&format!(
            "select {t2} > now() and {t2} <= now() + interval '28 hours'"
        ))
        .await;
    assert!(in_future);
    let published: String = f
        .scalar(&format!(
            "select to_char({t2} at time zone 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"')"
        ))
        .await;
    assert_eq!(published, effective_from);

    // The business date of every instant from T1 to a day after T2, worked out from the stored
    // schedule: one date throughout, and the date before T1 is the one before it. T1 is T2 less
    // the four hours the cut-off moved.
    let dates = |from: &str, to: &str| {
        format!(
            "select count(distinct d)::bigint from (
                 select ((i at time zone r.time_zone) - r.business_day_cutoff::interval)::date d
                 from generate_series({t2} - interval '{from}', {t2} + interval '{to}', interval '5 minutes') i
                 cross join lateral (
                     select * from outlet_business_day
                     where effective_from <= i order by effective_from desc limit 1) r) dated"
        )
    };
    let from_t1: i64 = f.scalar(&dates("4 hours", "19 hours 55 minutes")).await;
    assert_eq!(from_t1, 1);
    let with_the_day_before: i64 = f
        .scalar(&dates("4 hours 5 minutes", "19 hours 55 minutes"))
        .await;
    assert_eq!(with_the_day_before, 2);

    // A second change before T2 replaces the first.
    let second = f
        .patch(
            &outlet_path(1),
            &owner,
            &json!({"businessDayCutoff": "06:00"}),
        )
        .await;
    assert_eq!(ok(&second)["businessDayCutoff"], "06:00");
    assert_ne!(
        ok(&second)["businessDayEffectiveFrom"],
        json!(effective_from)
    );
    let rows = f.count("outlet_business_day").await;
    assert_eq!(rows, 2);
    let local_time: String = f
        .scalar(&format!(
            "select to_char({t2} at time zone 'Asia/Jakarta', 'HH24:MI')"
        ))
        .await;
    assert_eq!(local_time, "06:00");

    // Going back to the values in force drops the waiting change.
    let back = f
        .patch(
            &outlet_path(1),
            &owner,
            &json!({"businessDayCutoff": "00:00"}),
        )
        .await;
    assert_eq!(ok(&back)["businessDayCutoff"], "00:00");
    assert_eq!(ok(&back)["businessDayEffectiveFrom"], Value::Null);
    let rows = f.count("outlet_business_day").await;
    assert_eq!(rows, 1);

    // A new zone is a change of the schedule too.
    let moved = f
        .patch(
            &outlet_path(1),
            &owner,
            &json!({"timeZone": "Asia/Jayapura"}),
        )
        .await;
    assert_eq!(ok(&moved)["timeZone"], "Asia/Jayapura");
    assert!(ok(&moved)["businessDayEffectiveFrom"].is_string());
    let rows = f.count("outlet_business_day").await;
    assert_eq!(rows, 2);
    assert_eq!(f.audit_entries("outlet.update").await, 4);
}

#[tokio::test]
async fn an_update_changes_only_what_it_names_and_records_changed_fields_only() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_legal_entity(&owner, 900, "PT A").await;
    let mut body = outlet_body(1, "Kedai 1");
    body["address"] = json!("Jl. Lama");
    body["phone"] = json!("0541 1");
    body["legalEntityId"] = json!(id(900));
    created(&f.post(OUTLETS, &owner, &body).await);

    // The same values change nothing, and an empty body changes nothing.
    for same in [
        json!({}),
        json!({"name": "Kedai 1", "address": "Jl. Lama", "timeZone": "Asia/Jakarta"}),
    ] {
        let reply = f.patch(&outlet_path(1), &owner, &same).await;
        assert_eq!(ok(&reply)["name"], "Kedai 1");
    }
    assert_eq!(f.audit_entries("outlet.update").await, 0);

    let reply = f
        .patch(
            &outlet_path(1),
            &owner,
            &json!({"name": "Kedai Baru", "address": null, "legalEntityId": null}),
        )
        .await;
    let outlet = ok(&reply);
    assert_eq!(outlet["name"], "Kedai Baru");
    assert_eq!(outlet["address"], Value::Null);
    assert_eq!(outlet["legalEntityId"], Value::Null);
    assert_eq!(outlet["phone"], "0541 1");
    let (before, after) = f.audit_values("outlet.update").await;
    assert_eq!(
        before,
        Some(json!({"name": "Kedai 1", "address": "Jl. Lama", "legalEntityId": id(900)}))
    );
    assert_eq!(
        after,
        Some(json!({"name": "Kedai Baru", "address": null, "legalEntityId": null}))
    );
    let updated: bool = f.scalar("select updated_at > created_at from outlet").await;
    assert!(updated);
}

#[tokio::test]
async fn a_receipt_prefix_is_set_in_capitals_kept_and_cleared() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    let new = created(&f.post(OUTLETS, &owner, &outlet_body(1, "Kedai 1")).await).clone();
    assert_eq!(new["receiptPrefix"], Value::Null);

    for (sent, stored) in [
        ("futura", "FUTURA"),
        ("7", "7"),
        ("KOPI-1/A.2", "KOPI-1/A.2"),
        ("ABCDEFGHIJ12", "ABCDEFGHIJ12"),
    ] {
        let body = json!({"receiptPrefix": sent});
        let reply = f.patch(&outlet_path(1), &owner, &body).await;
        assert_eq!(ok(&reply)["receiptPrefix"], stored);
    }
    assert_eq!(f.audit_entries("outlet.update").await, 4);

    for refused in [
        "",
        " ",
        "ABCDEFGHIJ123",
        "-A",
        "A-",
        "A--B",
        "A-/B",
        "A B",
        "A_B",
        "KEDAI\u{c9}",
        "A\n",
    ] {
        let body = json!({"receiptPrefix": refused});
        let reply = f.patch(&outlet_path(1), &owner, &body).await;
        assert_error(&reply, StatusCode::BAD_REQUEST, "E-100005", "receiptPrefix");
    }

    // The same value in small letters and a body that does not name it change nothing.
    for same in [
        json!({"receiptPrefix": "abcdefghij12"}),
        json!({"name": "Kedai 1"}),
    ] {
        let reply = f.patch(&outlet_path(1), &owner, &same).await;
        assert_eq!(ok(&reply)["receiptPrefix"], "ABCDEFGHIJ12");
    }
    assert_eq!(f.audit_entries("outlet.update").await, 4);

    // Two outlets may have the same one.
    created(&f.post(OUTLETS, &owner, &outlet_body(2, "Kedai 2")).await);
    let body = json!({"receiptPrefix": "ABCDEFGHIJ12"});
    ok(&f.patch(&outlet_path(2), &owner, &body).await);

    let cleared = json!({"receiptPrefix": null});
    let reply = f.patch(&outlet_path(1), &owner, &cleared).await;
    assert_eq!(ok(&reply)["receiptPrefix"], Value::Null);
    let (before, after) = f.audit_values("outlet.update").await;
    assert_eq!(before, Some(json!({"receiptPrefix": "ABCDEFGHIJ12"})));
    assert_eq!(after, Some(cleared));
}

#[tokio::test]
async fn the_tenant_is_renamed_and_a_same_name_records_nothing() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;

    let same = f
        .patch(TENANT, &owner, &json!({"name": "Warung Bu Siti"}))
        .await;
    assert_eq!(ok(&same)["name"], "Warung Bu Siti");
    assert_eq!(f.audit_entries("tenant.update").await, 0);

    let renamed = f
        .patch(TENANT, &owner, &json!({"name": "Warung Siti Jaya"}))
        .await;
    let tenant = ok(&renamed);
    assert_eq!(tenant["name"], "Warung Siti Jaya");
    assert_eq!(ok(&f.get(TENANT, &owner).await), tenant);
    let (before, after) = f.audit_values("tenant.update").await;
    assert_eq!(
        (before, after),
        (
            Some(json!({"name": "Warung Bu Siti"})),
            Some(json!({"name": "Warung Siti Jaya"}))
        )
    );
    let entity: String = f
        .scalar("select entity_id::text from audit_event where action = 'tenant.update'")
        .await;
    assert_eq!(entity, tenant["id"].as_str().unwrap());
}

#[tokio::test]
async fn legal_entities_are_created_once_renamed_and_listed_by_page() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    let create = |number: u32, name: &str| json!({"id": id(number), "name": name});

    let first = f
        .post(LEGAL_ENTITIES, &owner, &create(900, "PT Kopi"))
        .await;
    let entity = created(&first).clone();
    let repeat = f
        .post(LEGAL_ENTITIES, &owner, &create(900, "PT Kopi"))
        .await;
    assert_eq!(ok(&repeat), &entity);
    let conflict = f
        .post(LEGAL_ENTITIES, &owner, &create(900, "PT Lain"))
        .await;
    assert_error(&conflict, StatusCode::CONFLICT, "E-100009", "_root");
    created(
        &f.post(LEGAL_ENTITIES, &owner, &create(901, "PT Abadi"))
            .await,
    );
    created(
        &f.post(LEGAL_ENTITIES, &owner, &create(902, "PT Zaman"))
            .await,
    );
    assert_eq!(f.audit_entries("legal_entity.create").await, 3);

    let page = |query: &str| format!("{LEGAL_ENTITIES}?{query}");
    let all = f.get(LEGAL_ENTITIES, &owner).await;
    assert_eq!(names(&all), ["PT Abadi", "PT Kopi", "PT Zaman"]);
    assert_eq!(
        all.body["meta"],
        json!({"page": 1, "pageSize": 50, "total": 3})
    );
    let second = f.get(&page("pageSize=2&page=2"), &owner).await;
    assert_eq!(names(&second), ["PT Zaman"]);
    assert_eq!(
        second.body["meta"],
        json!({"page": 2, "pageSize": 2, "total": 3})
    );
    assert_eq!(
        names(&f.get(&page("sort=-name"), &owner).await),
        ["PT Zaman", "PT Kopi", "PT Abadi"]
    );
    assert_eq!(
        names(&f.get(&page("sort=createdAt"), &owner).await),
        ["PT Kopi", "PT Abadi", "PT Zaman"]
    );
    assert_eq!(
        names(&f.get(&page("page=9"), &owner).await),
        Vec::<&str>::new()
    );

    let path = format!("{LEGAL_ENTITIES}/{}", id(900));
    let renamed = f
        .patch(&path, &owner, &json!({"name": "PT Kopi Raya"}))
        .await;
    assert_eq!(ok(&renamed)["name"], "PT Kopi Raya");
    assert_eq!(ok(&renamed)["id"], entity["id"]);
    let (before, after) = f.audit_values("legal_entity.update").await;
    assert_eq!(
        (before, after),
        (
            Some(json!({"name": "PT Kopi"})),
            Some(json!({"name": "PT Kopi Raya"}))
        )
    );
    f.patch(&path, &owner, &json!({"name": "PT Kopi Raya"}))
        .await;
    assert_eq!(f.audit_entries("legal_entity.update").await, 1);

    // Another tenant's legal entity is not found, and its list does not show ours.
    sign_up(&f.app, &mut f.inbox, OTHER_EMAIL).await;
    let other = f.sign_in(OTHER_EMAIL).await;
    created(
        &f.post(LEGAL_ENTITIES, &other, &create(950, "PT Budi"))
            .await,
    );
    let theirs = format!("{LEGAL_ENTITIES}/{}", id(950));
    for (who, path) in [(&owner, &theirs), (&other, &path)] {
        let reply = f.patch(path, who, &json!({"name": "X"})).await;
        assert_error(&reply, StatusCode::NOT_FOUND, "E-180005", "_root");
    }
    assert_eq!(names(&f.get(LEGAL_ENTITIES, &other).await), ["PT Budi"]);

    // An outlet may use an entity of its own tenant only.
    let mut body = outlet_body(1, "Kedai 1");
    body["legalEntityId"] = json!(id(950));
    let reply = f.post(OUTLETS, &owner, &body).await;
    assert_error(&reply, StatusCode::BAD_REQUEST, "E-100005", "legalEntityId");
    body["legalEntityId"] = json!(id(901));
    created(&f.post(OUTLETS, &owner, &body).await);
    let filtered = f
        .get(&format!("{OUTLETS}?legalEntityId={}", id(901)), &owner)
        .await;
    assert_eq!(names(&filtered), ["Kedai 1"]);
    let filtered = f
        .get(&format!("{OUTLETS}?legalEntityId={}", id(902)), &owner)
        .await;
    assert_eq!(names(&filtered), Vec::<&str>::new());
}

#[tokio::test]
async fn a_rename_of_a_legal_entity_waits_for_a_write_in_flight_and_records_the_name_it_replaced() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_legal_entity(&owner, 900, "PT Kopi").await;
    // Another transaction renames the entity and has not committed yet.
    let mut other = f.hold("update legal_entity set name = 'PT Baru'").await;

    let path = format!("{LEGAL_ENTITIES}/{}", id(900));
    let patch = async { f.patch(&path, &owner, &json!({"name": "PT Akhir"})).await };
    let (reply, ()) = tokio::join!(patch, commit_later(&mut other));
    assert_eq!(ok(&reply)["name"], "PT Akhir");
    // The rename read the name only after the other write was done.
    assert_eq!(
        f.audit_values("legal_entity.update").await,
        (
            Some(json!({"name": "PT Baru"})),
            Some(json!({"name": "PT Akhir"}))
        )
    );
}

#[tokio::test]
async fn outlets_are_listed_by_page_and_sort_with_ties_broken_by_id() {
    let f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    for (number, name) in [
        (3, "Kedai B"),
        (1, "Kedai B"),
        (2, "Kedai A"),
        (4, "Kedai C"),
    ] {
        f.add_outlet(&owner, number, name).await;
    }
    let ids = |reply: &Reply| -> Vec<String> {
        ok(reply)
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["id"].as_str().unwrap().to_owned())
            .collect()
    };

    let by_name = f.get(OUTLETS, &owner).await;
    assert_eq!(ids(&by_name), [id(2), id(1), id(3), id(4)]);
    let page = f.get(&format!("{OUTLETS}?pageSize=3&page=2"), &owner).await;
    assert_eq!(ids(&page), [id(4)]);
    assert_eq!(
        page.body["meta"],
        json!({"page": 2, "pageSize": 3, "total": 4})
    );
    let descending = f.get(&format!("{OUTLETS}?sort=-name"), &owner).await;
    assert_eq!(ids(&descending), [id(4), id(1), id(3), id(2)]);
    let by_age = f.get(&format!("{OUTLETS}?sort=createdAt"), &owner).await;
    assert_eq!(ids(&by_age), [id(3), id(1), id(2), id(4)]);
}

#[tokio::test]
async fn the_owner_app_reads_with_a_bearer_token_and_writes_nothing() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 1, "Kedai 1").await;
    f.add_legal_entity(&owner, 900, "PT A").await;
    let tokens = post_json(
        &f.app,
        APP_SIGN_IN,
        json!({"email": EMAIL, "password": PASSWORD}),
    )
    .await;
    let access = tokens.body["result"]["accessToken"]
        .as_str()
        .unwrap()
        .to_owned();

    let read = |path: &str| send(&f.app, bearer(Method::GET, path, &access));
    assert_eq!(names(&read(OUTLETS).await), ["Kedai 1"]);
    assert_eq!(ok(&read(&outlet_path(1)).await)["name"], "Kedai 1");
    assert_eq!(names(&read(LEGAL_ENTITIES).await), ["PT A"]);
    assert_eq!(ok(&read(TENANT).await)["name"], "Warung Bu Siti");

    // A write takes the cookie only.
    for (method, path) in [
        (Method::POST, OUTLETS.to_owned()),
        (Method::PATCH, outlet_path(1)),
        (Method::POST, archive_path(1)),
        (Method::PATCH, TENANT.to_owned()),
        (Method::POST, LEGAL_ENTITIES.to_owned()),
        (Method::PATCH, format!("{LEGAL_ENTITIES}/{}", id(900))),
    ] {
        assert_not_signed_in(&send(&f.app, bearer(method, &path, &access)).await);
    }
    assert_eq!(f.audit_entries("outlet.update").await, 0);
}

#[tokio::test]
async fn a_request_without_a_session_gets_e_110006() {
    let f = Fixture::signed_up().await;
    for (method, path) in [
        (Method::GET, TENANT.to_owned()),
        (Method::PATCH, TENANT.to_owned()),
        (Method::GET, OUTLETS.to_owned()),
        (Method::POST, OUTLETS.to_owned()),
        (Method::GET, outlet_path(1)),
        (Method::PATCH, outlet_path(1)),
        (Method::POST, archive_path(1)),
        (Method::GET, LEGAL_ENTITIES.to_owned()),
        (Method::POST, LEGAL_ENTITIES.to_owned()),
        (Method::PATCH, format!("{LEGAL_ENTITIES}/{}", id(1))),
    ] {
        let request = Request::builder()
            .method(method)
            .uri(path)
            .body(Body::empty())
            .unwrap();
        assert_not_signed_in(&send(&f.app, request).await);
    }
}

#[tokio::test]
async fn an_update_waits_for_an_archive_in_flight_and_then_answers_e_180004() {
    let f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 1, "Kedai 1").await;
    // Another transaction archives the outlet and has not committed yet.
    let mut other = f.hold("update outlet set archived_at = now()").await;

    let patch = async {
        f.patch(&outlet_path(1), &owner, &json!({"name": "Kedai Baru"}))
            .await
    };
    let (reply, ()) = tokio::join!(patch, commit_later(&mut other));
    assert_error(&reply, StatusCode::CONFLICT, "E-180004", "_root");
}

#[tokio::test]
async fn a_cutoff_change_repeated_while_the_first_is_in_flight_changes_nothing_twice() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 1, "Kedai 1").await;
    // Another transaction has made the same change to 04:00 and has not committed yet.
    let mut other = f
        .hold(
            "insert into outlet_business_day
             (tenant_id, outlet_id, effective_from, time_zone, business_day_cutoff)
         select tenant_id, id,
                (date_trunc('day', now() at time zone 'Asia/Jakarta') + interval '28 hours')
                    at time zone 'Asia/Jakarta',
                'Asia/Jakarta', '04:00'
         from outlet",
        )
        .await;
    run(
        &mut other,
        "update outlet set business_day_cutoff = '04:00'",
    )
    .await;

    let patch = async {
        f.patch(
            &outlet_path(1),
            &owner,
            &json!({"businessDayCutoff": "04:00"}),
        )
        .await
    };
    let (reply, ()) = tokio::join!(patch, commit_later(&mut other));
    assert_eq!(ok(&reply)["businessDayCutoff"], "04:00");
    assert_eq!(f.audit_entries("outlet.update").await, 0);
}

#[tokio::test]
async fn a_zone_move_west_with_a_late_cutoff_would_repeat_a_business_date_and_is_refused() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    let mut body = outlet_body(1, "Kedai 1");
    body["timeZone"] = json!("Asia/Jayapura");
    created(&f.post(OUTLETS, &owner, &body).await);

    let refused = f
        .patch(
            &outlet_path(1),
            &owner,
            &json!({"timeZone": "Asia/Jakarta", "businessDayCutoff": "23:00"}),
        )
        .await;
    assert_error(
        &refused,
        StatusCode::BAD_REQUEST,
        "E-100005",
        "businessDayCutoff",
    );
    let rows = f.count("outlet_business_day").await;
    assert_eq!(rows, 1);
    assert_eq!(f.audit_entries("outlet.update").await, 0);

    // In two steps it works: the zone first, and the cut-off once the zone applies.
    let zone = f
        .patch(
            &outlet_path(1),
            &owner,
            &json!({"timeZone": "Asia/Jakarta"}),
        )
        .await;
    assert_eq!(ok(&zone)["timeZone"], "Asia/Jakarta");
}

#[tokio::test]
async fn a_bad_body_or_query_is_checked_after_the_permission() {
    let mut f = Fixture::signed_up().await;
    let manager = f.add_staff(MANAGER_EMAIL, "Manager", &[]).await;
    let cashier = f.add_staff(CASHIER_EMAIL, "Cashier", &[]).await;
    let denied = |reply: &Reply| assert_error(reply, StatusCode::FORBIDDEN, "E-110011", "_root");

    denied(&f.post(OUTLETS, &manager, &json!({"name": "X"})).await);
    denied(&f.patch(TENANT, &manager, &json!({})).await);
    denied(&f.get(&format!("{OUTLETS}?pageSize=0"), &cashier).await);
    denied(&f.get(&format!("{LEGAL_ENTITIES}?page=0"), &cashier).await);
}

#[tokio::test]
async fn an_update_refuses_null_for_a_field_that_cannot_be_cleared() {
    let f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 1, "Kedai 1").await;

    for field in ["name", "timeZone", "businessDayCutoff"] {
        let reply = f
            .patch(&outlet_path(1), &owner, &json!({ field: null }))
            .await;
        assert_error(&reply, StatusCode::BAD_REQUEST, "E-100005", field);
    }
}

#[tokio::test]
async fn outlets_sort_by_name_without_regard_to_case() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.run("alter table outlet alter column name type display_name collate pg_c_utf8")
        .await;
    for (number, name) in [(1, "Zuppa"), (2, "ayam geprek"), (3, "Air mineral")] {
        f.add_outlet(&owner, number, name).await;
    }
    assert_eq!(
        names(&f.get(OUTLETS, &owner).await),
        ["Air mineral", "ayam geprek", "Zuppa"]
    );
}

#[tokio::test]
async fn a_rename_of_the_tenant_waits_for_a_write_in_flight_and_records_the_name_it_replaced() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    let mut other = f.hold("update tenant set name = 'Warung Baru'").await;

    let patch = async {
        f.patch(TENANT, &owner, &json!({"name": "Warung Akhir"}))
            .await
    };
    let (reply, ()) = tokio::join!(patch, commit_later(&mut other));
    assert_eq!(ok(&reply)["name"], "Warung Akhir");
    assert_eq!(
        f.audit_values("tenant.update").await,
        (
            Some(json!({"name": "Warung Baru"})),
            Some(json!({"name": "Warung Akhir"}))
        )
    );
}
