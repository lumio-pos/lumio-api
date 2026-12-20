// The selling settings of a tenant: its tenders and the PBJT settings of a bill, and what a till
// pulls of them.

use std::time::{Duration, Instant};

use axum::http::StatusCode;
use serde_json::{Value, json};

mod common;
use common::{
    EMAIL, Reply, assert_error,
    device::{KEY_A, KEY_B, Till},
    fixture::{Fixture, column, commit_later, created, id, ok},
    sign_up,
};

const OTHER_EMAIL: &str = "budi@kopibudi.example";
const MANAGER_EMAIL: &str = "dewi@warungsiti.example";
const CASHIER_EMAIL: &str = "agus@warungsiti.example";
const OUTLETS: &str = "/api/outlets";
const BILL: &str = "/api/bill-settings";
const TENDERS: &str = "/api/tenders";

fn outlet_bill(number: u32) -> String {
    format!("{OUTLETS}/{}/bill-settings", id(number))
}

fn tender_path(number: u32) -> String {
    format!("{TENDERS}/{}", id(number))
}

fn outlet_tenders(number: u32) -> String {
    format!("{OUTLETS}/{}/tenders", id(number))
}

fn archive(number: u32) -> String {
    format!("{OUTLETS}/{}/archive", id(number))
}

fn denied(reply: &Reply) {
    assert_error(reply, StatusCode::FORBIDDEN, "E-110011", "_root");
}

fn out_of_scope(reply: &Reply) {
    assert_error(reply, StatusCode::FORBIDDEN, "E-180002", "_root");
}

// What the outlet body of a full pull holds, for the till.
async fn outlet_body(f: &Fixture, till: &Till) -> Value {
    let reply = f.pull(till, None, 500).await;
    ok(&reply)["changes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|change| change["entity"] == "outlet")
        .unwrap()["outlet"]
        .clone()
}

// The outlet changes after a cursor, and the cursor after them.
async fn outlet_changes(f: &Fixture, till: &Till, cursor: &str) -> (Vec<Value>, String) {
    let reply = f.pull(till, Some(cursor), 500).await;
    let result = ok(&reply);
    let changes = result["changes"].as_array().unwrap().clone();
    (changes, result["nextCursor"].as_str().unwrap().to_owned())
}

async fn first_cursor(f: &Fixture, till: &Till) -> String {
    let reply = f.pull(till, None, 500).await;
    ok(&reply)["nextCursor"].as_str().unwrap().to_owned()
}

#[tokio::test]
async fn sign_up_makes_the_cash_tender_and_the_bill_settings() {
    let mut f = Fixture::signed_up().await;

    let tenders: String = f
        .scalar("select string_agg(kind || '/' || name || '/' || is_active::text, ',') from tender")
        .await;
    assert_eq!(tenders, "cash/Cash/true");
    let hash_is_null: bool = f.scalar("select create_hash is null from tender").await;
    assert!(hash_is_null);
    let settings: String = f
        .scalar("select pbjt_rate_bp || '/' || is_tax_inclusive::text from bill_settings")
        .await;
    assert_eq!(settings, "0/false");
    assert_eq!(f.count("bill_settings").await, 1);

    // Each tenant has its own.
    sign_up(&f.app, &mut f.inbox, OTHER_EMAIL).await;
    assert_eq!(f.count("tender").await, 2);
    assert_eq!(f.count("bill_settings").await, 2);
}

#[tokio::test]
async fn a_new_outlet_has_the_cash_tender_and_no_override_and_a_repeat_adds_nothing() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 1, "Kedai 1").await;

    let selected: String = f
        .scalar(
            "select string_agg(t.kind || '/' || o.position, ',')
             from outlet_tender o join tender t on t.id = o.tender_id",
        )
        .await;
    assert_eq!(selected, "cash/0");
    let overrides: String = f
        .scalar("select coalesce(pbjt_rate_bp::text, 'none') from outlet_bill_settings")
        .await;
    assert_eq!(overrides, "none");

    let body = json!({"id": id(1), "name": "Kedai 1", "timeZone": "Asia/Jakarta"});
    assert_eq!(f.post(OUTLETS, &owner, &body).await.status, StatusCode::OK);
    assert_eq!(f.count("outlet_tender").await, 1);
    assert_eq!(f.count("outlet_bill_settings").await, 1);
}

#[tokio::test]
async fn the_bill_settings_start_at_zero_and_change_field_by_field() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    let tenant = f.tenant().await;

    let first = ok(&f.get(BILL, &owner).await).clone();
    assert_eq!(
        first,
        json!({"pbjtRate": "0", "isTaxInclusive": false, "updatedAt": first["updatedAt"]})
    );

    let rate = ok(&f.patch(BILL, &owner, &json!({"pbjtRate": "8.5"})).await).clone();
    assert_eq!(
        (&rate["pbjtRate"], &rate["isTaxInclusive"]),
        (&json!("8.5"), &json!(false))
    );
    assert_eq!(f.audit_entries("bill_settings.update").await, 1);
    assert_eq!(
        f.audit_values("bill_settings.update").await,
        (
            Some(json!({"pbjtRate": "0"})),
            Some(json!({"pbjtRate": "8.5"}))
        )
    );
    let entity: String = f
        .scalar("select entity_type || '/' || entity_id from audit_event where action = 'bill_settings.update'")
        .await;
    assert_eq!(entity, format!("bill_settings/{tenant}"));

    // The other field stays as it is.
    let switch = ok(&f
        .patch(BILL, &owner, &json!({"isTaxInclusive": true}))
        .await)
    .clone();
    assert_eq!(
        (&switch["pbjtRate"], &switch["isTaxInclusive"]),
        (&json!("8.5"), &json!(true))
    );
    assert_eq!(
        f.audit_values("bill_settings.update").await,
        (
            Some(json!({"isTaxInclusive": false})),
            Some(json!({"isTaxInclusive": true}))
        )
    );

    // Another way to write the same value, an empty body and nulls change nothing and are not audited.
    for body in [
        json!({"pbjtRate": "8.50"}),
        json!({"pbjtRate": "8.5", "isTaxInclusive": true}),
        json!({}),
        json!({"pbjtRate": null, "isTaxInclusive": null}),
    ] {
        let same = ok(&f.patch(BILL, &owner, &body).await).clone();
        assert_eq!(same, switch, "{body}");
    }
    assert_eq!(f.audit_entries("bill_settings.update").await, 2);

    // The rate is shown without trailing zeros, at both ends of its range.
    for (sent, shown) in [
        ("10", "10"),
        ("10.00", "10"),
        ("10.0", "10"),
        ("0", "0"),
        ("0.05", "0.05"),
        ("0.5", "0.5"),
        ("9.99", "9.99"),
    ] {
        let reply = f.patch(BILL, &owner, &json!({"pbjtRate": sent})).await;
        assert_eq!(ok(&reply)["pbjtRate"], shown, "{sent}");
        assert_eq!(ok(&f.get(BILL, &owner).await)["pbjtRate"], shown, "{sent}");
    }
}

#[tokio::test]
async fn a_rate_above_10_is_e_140006_and_a_rate_that_is_not_written_right_is_e_100005() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 1, "Kedai 1").await;

    for sent in ["10.01", "10.1", "11", "99", "99.99"] {
        let body = json!({"pbjtRate": sent});
        let tenant = f.patch(BILL, &owner, &body).await;
        assert_error(&tenant, StatusCode::BAD_REQUEST, "E-140006", "pbjtRate");
        let outlet = f.patch(&outlet_bill(1), &owner, &body).await;
        assert_error(&outlet, StatusCode::BAD_REQUEST, "E-140006", "pbjtRate");
    }
    for sent in [
        "", "1.234", "-1", "01", "5.", ".5", "+1", "1e1", " 5", "5 ", "abc", "100", "1,5",
    ] {
        let body = json!({"pbjtRate": sent});
        let tenant = f.patch(BILL, &owner, &body).await;
        assert_error(&tenant, StatusCode::BAD_REQUEST, "E-100005", "pbjtRate");
        let outlet = f.patch(&outlet_bill(1), &owner, &body).await;
        assert_error(&outlet, StatusCode::BAD_REQUEST, "E-100005", "pbjtRate");
    }
    // A JSON number is a schema mismatch, and so is a switch that is not a boolean.
    for body in [
        json!({"pbjtRate": 8.5}),
        json!({"pbjtRate": 5}),
        json!({"isTaxInclusive": "yes"}),
    ] {
        let reply = f.patch(BILL, &owner, &body).await;
        assert_error(&reply, StatusCode::BAD_REQUEST, "E-100005", "_root");
    }
    let reply = f
        .patch(&outlet_bill(1), &owner, &json!({"pbjtRate": 8.5}))
        .await;
    assert_error(&reply, StatusCode::BAD_REQUEST, "E-100005", "_root");

    assert_eq!(ok(&f.get(BILL, &owner).await)["pbjtRate"], "0");
    assert_eq!(f.audit_entries("bill_settings.update").await, 0);
    assert_eq!(f.audit_entries("outlet_bill_settings.update").await, 0);
}

#[tokio::test]
async fn an_outlet_rate_is_set_cleared_and_must_be_named_in_the_body() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 1, "Kedai 1").await;
    f.add_outlet(&owner, 2, "Kedai 2").await;

    let first = ok(&f.get(&outlet_bill(1), &owner).await).clone();
    assert_eq!(
        first,
        json!({"outletId": id(1), "pbjtRate": null, "updatedAt": first["updatedAt"]})
    );

    let set = ok(&f
        .patch(&outlet_bill(1), &owner, &json!({"pbjtRate": "8.5"}))
        .await)
    .clone();
    assert_eq!(set["pbjtRate"], "8.5");
    assert_eq!(ok(&f.get(&outlet_bill(1), &owner).await), &set);
    assert_eq!(
        ok(&f.get(&outlet_bill(2), &owner).await)["pbjtRate"],
        Value::Null
    );
    assert_eq!(
        f.audit_values("outlet_bill_settings.update").await,
        (
            Some(json!({"pbjtRate": null})),
            Some(json!({"pbjtRate": "8.5"}))
        )
    );
    let entity: String = f
        .scalar("select entity_type || '/' || entity_id from audit_event where action = 'outlet_bill_settings.update'")
        .await;
    assert_eq!(entity, format!("outlet_bill_settings/{}", id(1)));

    // The same value again changes nothing, and so does an override of 0, which is a rate.
    assert_eq!(
        ok(&f
            .patch(&outlet_bill(1), &owner, &json!({"pbjtRate": "8.50"}))
            .await),
        &set
    );
    assert_eq!(f.audit_entries("outlet_bill_settings.update").await, 1);
    let zero = f
        .patch(&outlet_bill(1), &owner, &json!({"pbjtRate": "0"}))
        .await;
    assert_eq!(ok(&zero)["pbjtRate"], "0");

    let cleared = f
        .patch(&outlet_bill(1), &owner, &json!({"pbjtRate": null}))
        .await;
    assert_eq!(ok(&cleared)["pbjtRate"], Value::Null);
    assert_eq!(
        f.audit_values("outlet_bill_settings.update").await,
        (
            Some(json!({"pbjtRate": "0"})),
            Some(json!({"pbjtRate": null}))
        )
    );
    let again = f
        .patch(&outlet_bill(1), &owner, &json!({"pbjtRate": null}))
        .await;
    assert_eq!(ok(&again)["pbjtRate"], Value::Null);
    assert_eq!(f.audit_entries("outlet_bill_settings.update").await, 3);

    // A body without the key is not a clear.
    for body in [json!({}), json!({"isTaxInclusive": true})] {
        let reply = f.patch(&outlet_bill(1), &owner, &body).await;
        assert_error(&reply, StatusCode::BAD_REQUEST, "E-100005", "_root");
    }
}

#[tokio::test]
async fn the_permissions_decide_before_the_body_is_read() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 1, "Kedai 1").await;
    let manager = f.add_staff(MANAGER_EMAIL, "Manager", &[]).await;
    let cashier = f.add_staff(CASHIER_EMAIL, "Cashier", &[]).await;

    // A manager reads and writes both.
    assert_eq!(ok(&f.get(BILL, &manager).await)["pbjtRate"], "0");
    assert_eq!(
        ok(&f.patch(BILL, &manager, &json!({"pbjtRate": "5"})).await)["pbjtRate"],
        "5"
    );
    assert_eq!(
        ok(&f.get(&outlet_bill(1), &manager).await)["pbjtRate"],
        Value::Null
    );
    assert_eq!(
        ok(&f
            .patch(&outlet_bill(1), &manager, &json!({"pbjtRate": "6"}))
            .await)["pbjtRate"],
        "6"
    );

    // A cashier reads and writes neither, whatever the body and the id say.
    let before = f.count("audit_event").await;
    denied(&f.get(BILL, &cashier).await);
    denied(&f.get(&outlet_bill(1), &cashier).await);
    denied(&f.get(&outlet_bill(9), &cashier).await);
    denied(&f.patch(BILL, &cashier, &json!({"pbjtRate": "5"})).await);
    denied(&f.patch(BILL, &cashier, &json!({"pbjtRate": "50"})).await);
    denied(&f.patch(BILL, &cashier, &json!({"pbjtRate": 5})).await);
    denied(
        &f.patch(&outlet_bill(1), &cashier, &json!({"pbjtRate": "5"}))
            .await,
    );
    denied(&f.patch(&outlet_bill(9), &cashier, &json!({})).await);
    let after = f.count("audit_event").await;
    assert_eq!(after, before);
    assert_eq!(ok(&f.get(BILL, &owner).await)["pbjtRate"], "5");
}

#[tokio::test]
async fn a_user_of_some_outlets_reads_the_tenant_but_changes_only_their_own() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 1, "Kedai 1").await;
    f.add_outlet(&owner, 2, "Kedai 2").await;
    sign_up(&f.app, &mut f.inbox, OTHER_EMAIL).await;
    let other = f.sign_in(OTHER_EMAIL).await;
    f.add_outlet(&other, 7, "Warung").await;
    let manager = f
        .add_staff(MANAGER_EMAIL, "Manager", &[id(1).as_str()])
        .await;

    // A rate that reaches every outlet is not for someone who works in one of them.
    assert_eq!(ok(&f.get(BILL, &manager).await)["pbjtRate"], "0");
    out_of_scope(&f.patch(BILL, &manager, &json!({"pbjtRate": "5"})).await);
    assert_eq!(f.audit_entries("bill_settings.update").await, 0);

    assert_eq!(
        ok(&f
            .patch(&outlet_bill(1), &manager, &json!({"pbjtRate": "5"}))
            .await)["pbjtRate"],
        "5"
    );
    out_of_scope(&f.get(&outlet_bill(2), &manager).await);
    out_of_scope(
        &f.patch(&outlet_bill(2), &manager, &json!({"pbjtRate": "5"}))
            .await,
    );
    // An outlet that does not exist, and one of another tenant, are the same to the caller.
    for number in [9, 7] {
        let get = f.get(&outlet_bill(number), &owner).await;
        assert_error(&get, StatusCode::NOT_FOUND, "E-180001", "_root");
        let patch = f
            .patch(&outlet_bill(number), &owner, &json!({"pbjtRate": "5"}))
            .await;
        assert_error(&patch, StatusCode::NOT_FOUND, "E-180001", "_root");
    }
    let malformed = f
        .get(&format!("{OUTLETS}/not-a-uuid/bill-settings"), &owner)
        .await;
    assert_error(&malformed, StatusCode::BAD_REQUEST, "E-100008", "_root");
    assert_eq!(ok(&f.get(&outlet_bill(7), &other).await)["outletId"], id(7));
}

#[tokio::test]
async fn an_archived_outlet_is_read_and_not_changed() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 1, "Kedai 1").await;
    ok(&f
        .patch(&outlet_bill(1), &owner, &json!({"pbjtRate": "5"}))
        .await);
    ok(&f.post(&archive(1), &owner, &json!({})).await);
    let audit = f.count("audit_event").await;

    assert_eq!(ok(&f.get(&outlet_bill(1), &owner).await)["pbjtRate"], "5");
    let refused = f
        .patch(&outlet_bill(1), &owner, &json!({"pbjtRate": "6"}))
        .await;
    assert_error(&refused, StatusCode::CONFLICT, "E-180004", "_root");
    // The same value is refused as well: the outlet is archived, whatever the body says.
    let same = f
        .patch(&outlet_bill(1), &owner, &json!({"pbjtRate": "5"}))
        .await;
    assert_error(&same, StatusCode::CONFLICT, "E-180004", "_root");
    let after = f.count("audit_event").await;
    assert_eq!(after, audit);
}

#[tokio::test]
async fn a_read_only_tenant_reads_the_bill_settings_and_cannot_change_them() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 1, "Kedai 1").await;
    let audit = f.count("audit_event").await;
    f.run("update subscription set trial_ends_at = now() - interval '8 days'")
        .await;

    assert_eq!(ok(&f.get(BILL, &owner).await)["pbjtRate"], "0");
    assert_eq!(
        ok(&f.get(&outlet_bill(1), &owner).await)["pbjtRate"],
        Value::Null
    );
    let refused = |reply: &Reply| assert_error(reply, StatusCode::FORBIDDEN, "E-100010", "_root");
    refused(&f.patch(BILL, &owner, &json!({"pbjtRate": "5"})).await);
    refused(&f.patch(BILL, &owner, &json!({})).await);
    refused(
        &f.patch(&outlet_bill(1), &owner, &json!({"pbjtRate": "5"}))
            .await,
    );
    let after = f.count("audit_event").await;
    assert_eq!(after, audit);

    f.run("update subscription set trial_ends_at = now() + interval '1 day'")
        .await;
    assert_eq!(
        ok(&f.patch(BILL, &owner, &json!({"pbjtRate": "5"})).await)["pbjtRate"],
        "5"
    );
}

// Two outlets, a till in each.
struct Shop {
    f: Fixture,
    owner: common::SignedIn,
    first: Till,
    second: Till,
}

async fn shop() -> Shop {
    let f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 1, "Kedai 1").await;
    f.add_outlet(&owner, 2, "Kedai 2").await;
    let first = f.till(&owner, 1, &KEY_A).await;
    let second = f.till(&owner, 2, &KEY_B).await;
    Shop {
        f,
        owner,
        first,
        second,
    }
}

#[tokio::test]
async fn an_outlet_rate_wins_over_the_tenant_rate_in_its_own_pull_only() {
    let s = shop().await;
    let (f, owner) = (&s.f, &s.owner);
    let mut one = first_cursor(f, &s.first).await;
    let mut two = first_cursor(f, &s.second).await;

    // The override of outlet 2 reaches its till and not the other.
    ok(&f
        .patch(&outlet_bill(2), owner, &json!({"pbjtRate": "8.5"}))
        .await);
    let (changes, next) = outlet_changes(f, &s.first, &one).await;
    assert!(changes.is_empty());
    one = next;
    let (changes, next) = outlet_changes(f, &s.second, &two).await;
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0]["id"], id(2));
    assert_eq!(changes[0]["outlet"]["pbjtRate"], "8.5");
    assert_eq!(changes[0]["outlet"]["isTaxInclusive"], false);
    two = next;

    // The tenant values reach both. The tenant rate is the rate of the first outlet, and the
    // second keeps its own. The switch is the tenant's for both.
    ok(&f
        .patch(
            BILL,
            owner,
            &json!({"pbjtRate": "5", "isTaxInclusive": true}),
        )
        .await);
    let (changes, next) = outlet_changes(f, &s.first, &one).await;
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0]["outlet"]["pbjtRate"], "5");
    assert_eq!(changes[0]["outlet"]["isTaxInclusive"], true);
    one = next;
    let (changes, next) = outlet_changes(f, &s.second, &two).await;
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0]["outlet"]["pbjtRate"], "8.5");
    assert_eq!(changes[0]["outlet"]["isTaxInclusive"], true);
    two = next;

    // A full download says the same as the changes did.
    assert_eq!(outlet_body(f, &s.first).await["pbjtRate"], "5");
    assert_eq!(outlet_body(f, &s.second).await["pbjtRate"], "8.5");

    // A cleared override falls back to the tenant rate, and only its till hears of it.
    ok(&f
        .patch(&outlet_bill(2), owner, &json!({"pbjtRate": null}))
        .await);
    let (changes, _) = outlet_changes(f, &s.first, &one).await;
    assert!(changes.is_empty());
    let (changes, _) = outlet_changes(f, &s.second, &two).await;
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0]["outlet"]["pbjtRate"], "5");
}

#[tokio::test]
async fn a_change_that_changes_nothing_sends_nothing_to_the_tills() {
    let s = shop().await;
    let (f, owner) = (&s.f, &s.owner);
    ok(&f.patch(BILL, owner, &json!({"pbjtRate": "5"})).await);
    ok(&f
        .patch(&outlet_bill(2), owner, &json!({"pbjtRate": "8"}))
        .await);
    let one = first_cursor(f, &s.first).await;
    let two = first_cursor(f, &s.second).await;

    ok(&f.patch(BILL, owner, &json!({"pbjtRate": "5.00"})).await);
    ok(&f.patch(BILL, owner, &json!({})).await);
    ok(&f
        .patch(&outlet_bill(2), owner, &json!({"pbjtRate": "8.0"}))
        .await);
    assert!(outlet_changes(f, &s.first, &one).await.0.is_empty());
    assert!(outlet_changes(f, &s.second, &two).await.0.is_empty());
}

#[tokio::test]
async fn an_outlet_made_while_the_tenant_rate_changes_pulls_the_new_rate() {
    let f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 1, "Kedai 1").await;
    // Another transaction has changed the tenant rate and has not committed yet, as `updateBillSettings`
    // does between taking the row and stamping the outlets that it finds.
    let mut other = f.hold("update bill_settings set pbjt_rate_bp = 850").await;

    let started = Instant::now();
    let create = async {
        let body = json!({"id": id(2), "name": "Kedai 2", "timeZone": "Asia/Jakarta"});
        created(&f.post(OUTLETS, &owner, &body).await);
        started.elapsed()
    };
    let (waited, ()) = tokio::join!(create, commit_later(&mut other));
    // The new outlet waited for the other transaction, so a change like it cannot miss the outlet.
    assert!(waited >= Duration::from_millis(250), "{waited:?}");

    let till = f.till(&owner, 2, &KEY_B).await;
    assert_eq!(outlet_body(&f, &till).await["pbjtRate"], "8.5");
}

// Makes a tender with the id of `number` and checks that it answered 201.
async fn add_tender(f: &Fixture, who: &common::SignedIn, number: u32, kind: &str, name: &str) {
    let body = json!({"id": id(number), "kind": kind, "name": name});
    created(&f.post(TENDERS, who, &body).await);
}

async fn cash_id(f: &mut Fixture) -> String {
    f.scalar("select id::text from tender where kind = 'cash'")
        .await
}

// The tender ids of the outlet in cashier order, as the list of the outlet gives them.
async fn selected(f: &Fixture, who: &common::SignedIn, outlet: u32) -> Vec<String> {
    let reply = f.get(&outlet_tenders(outlet), who).await;
    column(ok(&reply), "id")
        .into_iter()
        .map(str::to_owned)
        .collect()
}

// The tenders of the tenant in the default order, by name.
async fn tender_names(f: &Fixture, who: &common::SignedIn, query: &str) -> Vec<String> {
    let reply = f.get(&format!("{TENDERS}{query}"), who).await;
    column(ok(&reply), "name")
        .into_iter()
        .map(str::to_owned)
        .collect()
}

#[tokio::test]
async fn a_tender_is_made_after_the_others_and_at_no_outlet() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 1, "Kedai 1").await;

    let card = created(
        &f.post(
            TENDERS,
            &owner,
            &json!({"id": id(101), "kind": "edc_card", "name": "BCA EDC"}),
        )
        .await,
    )
    .clone();
    assert_eq!(card["id"], id(101));
    assert_eq!(card["kind"], "edc_card");
    assert_eq!(card["name"], "BCA EDC");
    assert_eq!(card["isActive"], true);
    // The cash tender is at 0, so the first one after it is at 1.
    assert_eq!(card["sortOrder"], 1);
    assert_eq!(
        f.audit_values("tender.create").await,
        (
            None,
            Some(json!({"kind": "edc_card", "name": "BCA EDC", "isActive": true, "sortOrder": 1}))
        )
    );
    let entity: String = f
        .scalar("select entity_type || '/' || entity_id from audit_event where action = 'tender.create'")
        .await;
    assert_eq!(entity, format!("tender/{}", id(101)));

    let transfer = created(
        &f.post(
            TENDERS,
            &owner,
            &json!({"id": id(102), "kind": "bank_transfer", "name": "Mandiri", "isActive": false, "sortOrder": 7}),
        )
        .await,
    )
    .clone();
    assert_eq!(
        (&transfer["isActive"], &transfer["sortOrder"]),
        (&json!(false), &json!(7))
    );
    let qris = created(
        &f.post(
            TENDERS,
            &owner,
            &json!({"id": id(103), "kind": "static_qris", "name": "QRIS Toko", "sortOrder": null}),
        )
        .await,
    )
    .clone();
    assert_eq!(qris["sortOrder"], 8);
    assert_eq!(f.audit_entries("tender.create").await, 3);

    // No outlet accepts a new tender, and a till does not hear of it.
    assert_eq!(f.count("outlet_tender").await, 1);
    assert_eq!(
        tender_names(&f, &owner, "").await,
        ["Cash", "BCA EDC", "Mandiri", "QRIS Toko"]
    );
    assert_eq!(selected(&f, &owner, 1).await.len(), 1);
}

#[tokio::test]
async fn createtender_refuses_cash_a_name_in_use_and_what_the_schema_does_not_allow() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    add_tender(&f, &owner, 101, "edc_card", "BCA EDC").await;
    sign_up(&f.app, &mut f.inbox, OTHER_EMAIL).await;
    let other = f.sign_in(OTHER_EMAIL).await;

    // Cash is refused before the name is read.
    for body in [
        json!({"id": id(110), "kind": "cash", "name": "Tunai"}),
        json!({"id": id(110), "kind": "cash", "name": ""}),
    ] {
        let reply = f.post(TENDERS, &owner, &body).await;
        assert_error(&reply, StatusCode::BAD_REQUEST, "E-140002", "kind");
    }
    // A name is compared ignoring letter case, also against the cash tender.
    for name in ["bca edc", "BCA EDC", "cash", "CASH"] {
        let body = json!({"id": id(110), "kind": "edc_qris", "name": name});
        let reply = f.post(TENDERS, &owner, &body).await;
        assert_error(&reply, StatusCode::CONFLICT, "E-140001", "name");
    }
    // Another tenant may use the same name.
    let body = json!({"id": id(111), "kind": "edc_card", "name": "BCA EDC"});
    created(&f.post(TENDERS, &other, &body).await);

    let long_name = "a".repeat(41);
    for (body, field) in [
        (
            json!({"id": id(110), "kind": "edc_qris", "name": ""}),
            "name",
        ),
        (
            json!({"id": id(110), "kind": "edc_qris", "name": " QRIS"}),
            "name",
        ),
        (
            json!({"id": id(110), "kind": "edc_qris", "name": long_name}),
            "name",
        ),
        (
            json!({"id": id(110), "kind": "edc_qris", "name": "QR\nIS"}),
            "name",
        ),
        (
            json!({"id": "not-a-uuid", "kind": "edc_qris", "name": "QRIS"}),
            "id",
        ),
        (
            json!({"id": id(110), "kind": "edc_qris", "name": "QRIS", "sortOrder": -1}),
            "sortOrder",
        ),
        (
            json!({"id": id(110), "kind": "gateway", "name": "QRIS"}),
            "_root",
        ),
        (
            json!({"id": id(110), "kind": "edc_qris", "name": 5}),
            "_root",
        ),
        (
            json!({"id": id(110), "kind": "edc_qris", "name": "QRIS", "sortOrder": 2147483648_i64}),
            "_root",
        ),
        (json!({"id": id(110), "name": "QRIS"}), "_root"),
    ] {
        let reply = f.post(TENDERS, &owner, &body).await;
        assert_error(&reply, StatusCode::BAD_REQUEST, "E-100005", field);
    }
    assert_eq!(f.audit_entries("tender.create").await, 2);
    assert_eq!(f.count("tender").await, 4);
}

#[tokio::test]
async fn a_repeat_of_createtender_answers_the_stored_tender_and_a_clash_of_ids_is_refused() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    let body = json!({"id": id(101), "kind": "edc_card", "name": "BCA EDC"});
    let first = created(&f.post(TENDERS, &owner, &body).await).clone();

    // Another create comes between, so "last" has moved on.
    add_tender(&f, &owner, 102, "bank_transfer", "Mandiri").await;
    let repeat = f.post(TENDERS, &owner, &body).await;
    assert_eq!(ok(&repeat), &first);
    // `isActive` left out and `true` are the same request.
    let explicit = json!({"id": id(101), "kind": "edc_card", "name": "BCA EDC", "isActive": true});
    assert_eq!(ok(&f.post(TENDERS, &owner, &explicit).await), &first);
    assert_eq!(f.count("tender").await, 3);
    assert_eq!(f.audit_entries("tender.create").await, 2);

    for other in [
        json!({"id": id(101), "kind": "edc_card", "name": "BCA EDC 2"}),
        json!({"id": id(101), "kind": "edc_qris", "name": "BCA EDC"}),
        json!({"id": id(101), "kind": "edc_card", "name": "BCA EDC", "isActive": false}),
        // A place that was worked out earlier is not the same as one that was sent.
        json!({"id": id(101), "kind": "edc_card", "name": "BCA EDC", "sortOrder": 1}),
    ] {
        let reply = f.post(TENDERS, &owner, &other).await;
        assert_error(&reply, StatusCode::CONFLICT, "E-100009", "_root");
    }
    // The cash tender has no create hash, so its id is never a repeat.
    let cash = cash_id(&mut f).await;
    let reply = f
        .post(
            TENDERS,
            &owner,
            &json!({"id": cash, "kind": "edc_card", "name": "BCA EDC"}),
        )
        .await;
    assert_error(&reply, StatusCode::CONFLICT, "E-100009", "_root");

    // Another id with the name of a tender is a name clash, not a repeat.
    let taken = json!({"id": id(103), "kind": "edc_card", "name": "BCA EDC"});
    assert_error(
        &f.post(TENDERS, &owner, &taken).await,
        StatusCode::CONFLICT,
        "E-140001",
        "name",
    );
}

#[tokio::test]
async fn the_tender_operations_check_permission_scope_and_the_subscription() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 1, "Kedai 1").await;
    f.add_outlet(&owner, 2, "Kedai 2").await;
    add_tender(&f, &owner, 101, "edc_card", "BCA EDC").await;
    let manager = f
        .add_staff(MANAGER_EMAIL, "Manager", &[id(1).as_str()])
        .await;
    let cashier = f.add_staff(CASHIER_EMAIL, "Cashier", &[]).await;
    let new_tender = json!({"id": id(102), "kind": "edc_qris", "name": "QRIS"});
    let rename = json!({"name": "BCA"});
    let selection = json!({"tenderIds": [cash_id(&mut f).await]});

    // A cashier can do none of it, and the body is not read first.
    denied(&f.get(TENDERS, &cashier).await);
    denied(&f.get(&outlet_tenders(1), &cashier).await);
    denied(&f.post(TENDERS, &cashier, &new_tender).await);
    denied(&f.post(TENDERS, &cashier, &json!({"kind": "cash"})).await);
    denied(&f.patch(&tender_path(101), &cashier, &rename).await);
    denied(
        &f.patch(&tender_path(101), &cashier, &json!({"name": ""}))
            .await,
    );
    denied(&f.put(&outlet_tenders(1), &cashier, &selection).await);
    denied(
        &f.put(&outlet_tenders(1), &cashier, &json!({"tenderIds": []}))
            .await,
    );

    // A user of one outlet reads the tenders, and changes the list of their own outlet only.
    assert_eq!(tender_names(&f, &manager, "").await.len(), 2);
    assert_eq!(selected(&f, &manager, 1).await.len(), 1);
    out_of_scope(&f.get(&outlet_tenders(2), &manager).await);
    out_of_scope(&f.post(TENDERS, &manager, &new_tender).await);
    out_of_scope(&f.patch(&tender_path(101), &manager, &rename).await);
    out_of_scope(&f.put(&outlet_tenders(2), &manager, &selection).await);
    ok(&f.put(&outlet_tenders(1), &manager, &selection).await);
    assert_eq!(f.count("tender").await, 2);

    // A tenant in `read_only` reads and writes nothing.
    f.run("update subscription set trial_ends_at = now() - interval '8 days'")
        .await;
    let audit = f.count("audit_event").await;
    assert_eq!(tender_names(&f, &owner, "").await.len(), 2);
    assert_eq!(selected(&f, &owner, 1).await.len(), 1);
    let refused = |reply: &Reply| assert_error(reply, StatusCode::FORBIDDEN, "E-100010", "_root");
    refused(&f.post(TENDERS, &owner, &new_tender).await);
    refused(&f.patch(&tender_path(101), &owner, &rename).await);
    refused(&f.patch(&tender_path(101), &owner, &json!({})).await);
    refused(&f.put(&outlet_tenders(1), &owner, &selection).await);
    let after = f.count("audit_event").await;
    assert_eq!(after, audit);
}

#[tokio::test]
async fn a_tender_is_renamed_moved_and_turned_off_and_a_change_that_changes_nothing_is_not_audited()
{
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    add_tender(&f, &owner, 101, "edc_card", "BCA EDC").await;
    add_tender(&f, &owner, 102, "edc_qris", "QRIS").await;
    sign_up(&f.app, &mut f.inbox, OTHER_EMAIL).await;
    let other = f.sign_in(OTHER_EMAIL).await;
    add_tender(&f, &other, 103, "edc_card", "Mandiri").await;

    let renamed = ok(&f
        .patch(&tender_path(101), &owner, &json!({"name": "BCA EDC 2"}))
        .await)
    .clone();
    assert_eq!(renamed["name"], "BCA EDC 2");
    assert_eq!(
        f.audit_values("tender.update").await,
        (
            Some(json!({"name": "BCA EDC"})),
            Some(json!({"name": "BCA EDC 2"}))
        )
    );
    let entity: String = f
        .scalar("select entity_type || '/' || entity_id from audit_event where action = 'tender.update'")
        .await;
    assert_eq!(entity, format!("tender/{}", id(101)));

    let moved = ok(&f
        .patch(
            &tender_path(101),
            &owner,
            &json!({"sortOrder": 9, "isActive": false}),
        )
        .await)
    .clone();
    assert_eq!(
        (&moved["sortOrder"], &moved["isActive"]),
        (&json!(9), &json!(false))
    );
    assert_eq!(
        f.audit_values("tender.update").await,
        (
            Some(json!({"sortOrder": 1, "isActive": true})),
            Some(json!({"sortOrder": 9, "isActive": false}))
        )
    );
    assert_eq!(moved["kind"], "edc_card");

    // The same values, an empty body and nulls change nothing.
    for body in [
        json!({"name": "BCA EDC 2", "sortOrder": 9, "isActive": false}),
        json!({}),
        json!({"name": null, "isActive": null, "sortOrder": null}),
    ] {
        assert_eq!(ok(&f.patch(&tender_path(101), &owner, &body).await), &moved);
    }
    assert_eq!(f.audit_entries("tender.update").await, 2);

    // The name is unique ignoring letter case, in the tenant only.
    for name in ["qris", "Cash", "QRIS"] {
        let reply = f
            .patch(&tender_path(101), &owner, &json!({"name": name}))
            .await;
        assert_error(&reply, StatusCode::CONFLICT, "E-140001", "name");
    }
    ok(&f
        .patch(&tender_path(101), &owner, &json!({"name": "Mandiri"}))
        .await);

    let missing = f
        .patch(&tender_path(199), &owner, &json!({"name": "X"}))
        .await;
    assert_error(&missing, StatusCode::NOT_FOUND, "E-140003", "_root");
    // The tender of another tenant is not found either.
    let foreign = f
        .patch(&tender_path(103), &owner, &json!({"name": "X"}))
        .await;
    assert_error(&foreign, StatusCode::NOT_FOUND, "E-140003", "_root");
    let malformed = f
        .patch(
            &format!("{TENDERS}/not-a-uuid"),
            &owner,
            &json!({"name": "X"}),
        )
        .await;
    assert_error(&malformed, StatusCode::BAD_REQUEST, "E-100008", "_root");
    for (body, field) in [
        (json!({"name": ""}), "name"),
        (json!({"name": " X"}), "name"),
        (json!({"sortOrder": -1}), "sortOrder"),
        (json!({"name": 5}), "_root"),
        (json!({"isActive": "no"}), "_root"),
    ] {
        let reply = f.patch(&tender_path(101), &owner, &body).await;
        assert_error(&reply, StatusCode::BAD_REQUEST, "E-100005", field);
    }
    assert_eq!(f.audit_entries("tender.update").await, 3);
}

#[tokio::test]
async fn the_cash_tender_can_be_renamed_and_moved_and_never_turned_off() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 1, "Kedai 1").await;
    let cash = cash_id(&mut f).await;
    let path = format!("{TENDERS}/{cash}");

    let renamed = ok(&f
        .patch(&path, &owner, &json!({"name": "Tunai", "sortOrder": 3}))
        .await)
    .clone();
    assert_eq!(
        (&renamed["name"], &renamed["kind"], &renamed["sortOrder"]),
        (&json!("Tunai"), &json!("cash"), &json!(3))
    );
    // Turning it on is no change, and turning it off is refused whatever else the body holds.
    assert_eq!(
        ok(&f.patch(&path, &owner, &json!({"isActive": true})).await),
        &renamed
    );
    for body in [
        json!({"isActive": false}),
        json!({"isActive": false, "name": "Kas"}),
    ] {
        let reply = f.patch(&path, &owner, &body).await;
        assert_error(&reply, StatusCode::CONFLICT, "E-140004", "isActive");
    }
    let cash_row: String = f
        .scalar("select name || '/' || is_active::text from tender where kind = 'cash'")
        .await;
    assert_eq!(cash_row, "Tunai/true");
    assert_eq!(selected(&f, &owner, 1).await, [cash]);
}

#[tokio::test]
async fn the_list_of_tenders_is_sorted_filtered_and_paged() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    add_tender(&f, &owner, 101, "edc_card", "BCA EDC").await;
    add_tender(&f, &owner, 102, "bank_transfer", "Mandiri").await;
    add_tender(&f, &owner, 103, "static_qris", "QRIS Toko").await;
    ok(&f
        .patch(
            &tender_path(102),
            &owner,
            &json!({"isActive": false, "sortOrder": 0}),
        )
        .await);

    // The default is `sortOrder`, and ties come in the order of the ids.
    let cash = cash_id(&mut f).await;
    let reply = f.get(TENDERS, &owner).await;
    let ids = column(ok(&reply), "id");
    let mut first_two = [cash.clone(), id(102)];
    first_two.sort_unstable();
    assert_eq!(ids[..2], first_two[..]);
    assert_eq!(ids[2..], [id(101), id(103)]);
    assert_eq!(reply.body["meta"]["total"], 4);

    assert_eq!(
        tender_names(&f, &owner, "?sort=name").await,
        ["BCA EDC", "Cash", "Mandiri", "QRIS Toko"]
    );
    assert_eq!(
        tender_names(&f, &owner, "?sort=-name").await,
        ["QRIS Toko", "Mandiri", "Cash", "BCA EDC"]
    );
    assert_eq!(
        tender_names(&f, &owner, "?sort=-sortOrder").await[..2],
        ["QRIS Toko", "BCA EDC"]
    );
    assert_eq!(tender_names(&f, &owner, "?sort=createdAt").await[0], "Cash");
    assert_eq!(
        tender_names(&f, &owner, "?isActive=false").await,
        ["Mandiri"]
    );
    assert_eq!(
        tender_names(&f, &owner, "?isActive=true&sort=name").await,
        ["BCA EDC", "Cash", "QRIS Toko"]
    );
    assert_eq!(
        tender_names(&f, &owner, "?kind=edc_card").await,
        ["BCA EDC"]
    );
    assert_eq!(
        tender_names(&f, &owner, "?kind=cash&isActive=false")
            .await
            .len(),
        0
    );

    let page = f
        .get(&format!("{TENDERS}?sort=name&page=2&pageSize=2"), &owner)
        .await;
    assert_eq!(column(ok(&page), "name"), ["Mandiri", "QRIS Toko"]);
    assert_eq!(page.body["meta"]["page"], 2);
    assert_eq!(page.body["meta"]["pageSize"], 2);
    assert_eq!(page.body["meta"]["total"], 4);

    for query in [
        "?sort=kind",
        "?sort=",
        "?kind=gateway",
        "?page=0",
        "?pageSize=201",
        "?isActive=maybe",
    ] {
        let reply = f.get(&format!("{TENDERS}{query}"), &owner).await;
        assert_eq!(
            reply.status,
            StatusCode::BAD_REQUEST,
            "{query}: {}",
            reply.body
        );
        assert_eq!(reply.body["errors"][0]["code"], "E-100008", "{query}");
    }
}

#[tokio::test]
async fn an_outlet_accepts_the_tenders_of_its_list_in_the_order_given() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 1, "Kedai 1").await;
    f.add_outlet(&owner, 2, "Kedai 2").await;
    add_tender(&f, &owner, 101, "edc_card", "BCA EDC").await;
    add_tender(&f, &owner, 102, "bank_transfer", "Mandiri").await;
    add_tender(&f, &owner, 103, "static_qris", "QRIS Toko").await;
    let cash = cash_id(&mut f).await;

    let wanted = json!({"tenderIds": [id(102), cash, id(101)]});
    let reply = f.put(&outlet_tenders(1), &owner, &wanted).await;
    assert_eq!(column(ok(&reply), "name"), ["Mandiri", "Cash", "BCA EDC"]);
    assert_eq!(reply.body["meta"], json!({}));
    assert_eq!(
        f.audit_values("outlet_tenders.replace").await,
        (
            Some(json!({"tenderIds": [cash]})),
            Some(json!({"tenderIds": [id(102), cash, id(101)]}))
        )
    );
    let entity: String = f
        .scalar("select entity_type || '/' || entity_id from audit_event where action = 'outlet_tenders.replace'")
        .await;
    assert_eq!(entity, format!("outlet_tenders/{}", id(1)));

    let list = f.get(&outlet_tenders(1), &owner).await;
    assert_eq!(column(ok(&list), "name"), ["Mandiri", "Cash", "BCA EDC"]);
    assert_eq!(list.body["meta"]["total"], 3);
    let page = f
        .get(&format!("{}?page=2&pageSize=2", outlet_tenders(1)), &owner)
        .await;
    assert_eq!(column(ok(&page), "name"), ["BCA EDC"]);
    assert_eq!(page.body["meta"]["total"], 3);
    // The other outlet keeps its own list.
    assert_eq!(selected(&f, &owner, 2).await, std::slice::from_ref(&cash));

    // The same list again changes nothing and is not audited.
    ok(&f.put(&outlet_tenders(1), &owner, &wanted).await);
    assert_eq!(f.audit_entries("outlet_tenders.replace").await, 1);
    // Another order is a change.
    let reversed = json!({"tenderIds": [id(101), cash, id(102)]});
    ok(&f.put(&outlet_tenders(1), &owner, &reversed).await);
    assert_eq!(f.audit_entries("outlet_tenders.replace").await, 2);
    assert_eq!(
        selected(&f, &owner, 1).await,
        [id(101), cash.clone(), id(102)]
    );
    // A list of the cash tender alone is allowed.
    ok(&f
        .put(&outlet_tenders(1), &owner, &json!({"tenderIds": [cash]}))
        .await);
    assert_eq!(selected(&f, &owner, 1).await, std::slice::from_ref(&cash));
    assert_eq!(f.count("outlet_tender").await, 2);
}

#[tokio::test]
async fn a_list_of_an_outlet_that_is_not_valid_is_refused_and_leaves_the_old_one() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 1, "Kedai 1").await;
    add_tender(&f, &owner, 101, "edc_card", "BCA EDC").await;
    add_tender(&f, &owner, 102, "bank_transfer", "Mandiri").await;
    sign_up(&f.app, &mut f.inbox, OTHER_EMAIL).await;
    let other = f.sign_in(OTHER_EMAIL).await;
    add_tender(&f, &other, 150, "edc_card", "Mandiri").await;
    ok(&f
        .patch(&tender_path(102), &owner, &json!({"isActive": false}))
        .await);
    let cash: String = f
        .scalar(&format!(
            "select t.id::text from tender t join outlet_tender o on o.tender_id = t.id
             where o.outlet_id = '{}' and t.kind = 'cash'",
            id(1)
        ))
        .await;

    // The list has the cash tender and only active tenders of the tenant.
    for tender_ids in [
        json!([id(101)]),
        json!([cash, id(102)]),
        json!([cash, id(199)]),
        json!([cash, id(150)]),
    ] {
        let reply = f
            .put(
                &outlet_tenders(1),
                &owner,
                &json!({"tenderIds": tender_ids}),
            )
            .await;
        assert_error(&reply, StatusCode::BAD_REQUEST, "E-140005", "tenderIds");
    }
    let twenty_one: Vec<String> = (0..21).map(|n| id(300 + n)).collect();
    let twenty: Vec<String> = std::iter::once(cash.clone())
        .chain((1..20).map(|n| id(300 + n)))
        .collect();
    for (tender_ids, field) in [
        (json!([]), "tenderIds"),
        (json!(twenty_one), "tenderIds"),
        (json!([cash, cash]), "tenderIds.1"),
        (json!([cash, id(101), id(101)]), "tenderIds.2"),
        (json!(["not-a-uuid", cash]), "tenderIds.0"),
        (json!([cash, 5]), "_root"),
    ] {
        let reply = f
            .put(
                &outlet_tenders(1),
                &owner,
                &json!({"tenderIds": tender_ids}),
            )
            .await;
        assert_error(&reply, StatusCode::BAD_REQUEST, "E-100005", field);
    }
    // Twenty ids pass the shape rules and then fail on the tenders that are not there.
    let reply = f
        .put(&outlet_tenders(1), &owner, &json!({"tenderIds": twenty}))
        .await;
    assert_error(&reply, StatusCode::BAD_REQUEST, "E-140005", "tenderIds");
    for body in [
        json!({}),
        json!({"tenderIds": null}),
        json!({"tenderIds": cash}),
    ] {
        let reply = f.put(&outlet_tenders(1), &owner, &body).await;
        assert_error(&reply, StatusCode::BAD_REQUEST, "E-100005", "_root");
    }

    let unknown = f
        .put(&outlet_tenders(9), &owner, &json!({"tenderIds": [cash]}))
        .await;
    assert_error(&unknown, StatusCode::NOT_FOUND, "E-180001", "_root");
    let malformed = f
        .put(
            &format!("{OUTLETS}/not-a-uuid/tenders"),
            &owner,
            &json!({"tenderIds": [cash]}),
        )
        .await;
    assert_error(&malformed, StatusCode::BAD_REQUEST, "E-100008", "_root");
    assert_eq!(selected(&f, &owner, 1).await, [cash]);
    assert_eq!(f.audit_entries("outlet_tenders.replace").await, 0);
}

#[tokio::test]
async fn an_archived_outlet_keeps_its_tenders_and_refuses_a_new_list() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 1, "Kedai 1").await;
    let cash = selected(&f, &owner, 1).await;
    add_tender(&f, &owner, 101, "edc_card", "BCA EDC").await;
    ok(&f.post(&archive(1), &owner, &json!({})).await);

    assert_eq!(selected(&f, &owner, 1).await, cash);
    let body = json!({"tenderIds": [cash[0], id(101)]});
    assert_error(
        &f.put(&outlet_tenders(1), &owner, &body).await,
        StatusCode::CONFLICT,
        "E-180004",
        "_root",
    );
    // The same list is refused as well: the outlet is archived whatever the body says.
    assert_error(
        &f.put(&outlet_tenders(1), &owner, &json!({"tenderIds": cash}))
            .await,
        StatusCode::CONFLICT,
        "E-180004",
        "_root",
    );
    assert_eq!(f.audit_entries("outlet_tenders.replace").await, 0);
}

#[tokio::test]
async fn a_tender_that_is_turned_off_leaves_every_outlet_and_is_not_put_back_by_turning_it_on() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 1, "Kedai 1").await;
    f.add_outlet(&owner, 2, "Kedai 2").await;
    f.add_outlet(&owner, 3, "Kedai 3").await;
    add_tender(&f, &owner, 101, "edc_card", "BCA EDC").await;
    let cash = cash_id(&mut f).await;
    for outlet in [1, 2, 3] {
        ok(&f
            .put(
                &outlet_tenders(outlet),
                &owner,
                &json!({"tenderIds": [cash, id(101)]}),
            )
            .await);
    }
    ok(&f.post(&archive(3), &owner, &json!({})).await);

    ok(&f
        .patch(&tender_path(101), &owner, &json!({"isActive": false}))
        .await);
    // It is gone from the list of every outlet, the archived one included.
    for outlet in [1, 2, 3] {
        assert_eq!(
            selected(&f, &owner, outlet).await,
            std::slice::from_ref(&cash)
        );
    }
    assert_eq!(f.count("outlet_tender").await, 3);

    // Turning it on again puts it back at no outlet, and nothing is stamped for it.
    ok(&f
        .patch(&tender_path(101), &owner, &json!({"isActive": true}))
        .await);
    for outlet in [1, 2, 3] {
        assert_eq!(
            selected(&f, &owner, outlet).await,
            std::slice::from_ref(&cash)
        );
    }
    // A tender that is off cannot be put in a list, and one that is on can.
    ok(&f
        .patch(&tender_path(101), &owner, &json!({"isActive": false}))
        .await);
    let body = json!({"tenderIds": [cash, id(101)]});
    assert_error(
        &f.put(&outlet_tenders(1), &owner, &body).await,
        StatusCode::BAD_REQUEST,
        "E-140005",
        "tenderIds",
    );
    ok(&f
        .patch(&tender_path(101), &owner, &json!({"isActive": true}))
        .await);
    ok(&f.put(&outlet_tenders(1), &owner, &body).await);
    assert_eq!(selected(&f, &owner, 1).await, [cash, id(101)]);
}

#[tokio::test]
async fn the_tills_hear_of_the_tenders_of_their_outlet_only() {
    let s = shop().await;
    let (f, owner) = (&s.f, &s.owner);
    add_tender(f, owner, 101, "edc_card", "BCA EDC").await;
    add_tender(f, owner, 102, "bank_transfer", "Mandiri").await;
    let cash = outlet_body(f, &s.first).await["tenders"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let one = first_cursor(f, &s.first).await;
    let two = first_cursor(f, &s.second).await;

    // A new tender is at no outlet, so no till hears of it. Nor does a change of its position.
    ok(&f
        .patch(&tender_path(101), owner, &json!({"sortOrder": 5}))
        .await);
    assert!(outlet_changes(f, &s.first, &one).await.0.is_empty());
    assert!(outlet_changes(f, &s.second, &two).await.0.is_empty());

    // The list of one outlet reaches its till, in its order, and no other.
    ok(&f
        .put(
            &outlet_tenders(1),
            owner,
            &json!({"tenderIds": [id(101), cash, id(102)]}),
        )
        .await);
    let (changes, one) = outlet_changes(f, &s.first, &one).await;
    assert_eq!(changes.len(), 1);
    assert_eq!(
        changes[0]["outlet"]["tenders"],
        json!([
            {"id": id(101), "kind": "edc_card", "name": "BCA EDC"},
            {"id": cash, "kind": "cash", "name": "Cash"},
            {"id": id(102), "kind": "bank_transfer", "name": "Mandiri"},
        ])
    );
    assert!(outlet_changes(f, &s.second, &two).await.0.is_empty());
    // The same list again sends nothing.
    ok(&f
        .put(
            &outlet_tenders(1),
            owner,
            &json!({"tenderIds": [id(101), cash, id(102)]}),
        )
        .await);
    assert!(outlet_changes(f, &s.first, &one).await.0.is_empty());

    // A rename reaches the outlets that accept the tender, and the cash rename reaches both.
    ok(&f
        .put(
            &outlet_tenders(2),
            owner,
            &json!({"tenderIds": [cash, id(101)]}),
        )
        .await);
    let two = outlet_changes(f, &s.second, &two).await.1;
    ok(&f
        .patch(&tender_path(102), owner, &json!({"name": "Mandiri VA"}))
        .await);
    let (changes, one) = outlet_changes(f, &s.first, &one).await;
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0]["outlet"]["tenders"][2]["name"], "Mandiri VA");
    assert!(outlet_changes(f, &s.second, &two).await.0.is_empty());
    ok(&f
        .patch(
            &format!("{TENDERS}/{cash}"),
            owner,
            &json!({"name": "Tunai"}),
        )
        .await);
    let (changes, one) = outlet_changes(f, &s.first, &one).await;
    assert_eq!(changes[0]["outlet"]["tenders"][1]["name"], "Tunai");
    let (changes, two) = outlet_changes(f, &s.second, &two).await;
    assert_eq!(changes[0]["outlet"]["tenders"][0]["name"], "Tunai");

    // A tender that is turned off leaves the tills of the outlets that held it.
    ok(&f
        .patch(&tender_path(101), owner, &json!({"isActive": false}))
        .await);
    let (changes, _) = outlet_changes(f, &s.first, &one).await;
    let names: Vec<&str> = changes[0]["outlet"]["tenders"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tender| tender["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["Tunai", "Mandiri VA"]);
    let (changes, _) = outlet_changes(f, &s.second, &two).await;
    assert_eq!(changes[0]["outlet"]["tenders"].as_array().unwrap().len(), 1);
}

// The deactivation of a tender and the list of an outlet that names it meet on the tender row.
#[tokio::test]
async fn a_list_cannot_take_a_tender_that_is_being_turned_off() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 1, "Kedai 1").await;
    add_tender(&f, &owner, 101, "edc_card", "BCA EDC").await;
    let cash = cash_id(&mut f).await;
    // Another transaction has turned the tender off and has not committed yet.
    let mut other = f
        .hold(&format!(
            "update tender set is_active = false where id = '{}'",
            id(101)
        ))
        .await;

    let started = Instant::now();
    let replace = async {
        let body = json!({"tenderIds": [cash, id(101)]});
        let reply = f.put(&outlet_tenders(1), &owner, &body).await;
        (reply, started.elapsed())
    };
    let ((reply, waited), ()) = tokio::join!(replace, commit_later(&mut other));
    // The list waited for the other transaction and then saw the tender off.
    assert!(waited >= Duration::from_millis(250), "{waited:?}");
    assert_error(&reply, StatusCode::BAD_REQUEST, "E-140005", "tenderIds");
    assert_eq!(f.count("outlet_tender").await, 1);
}

// The other order: a list holds the tender, so the turning off waits and then finds the outlet.
#[tokio::test]
async fn a_tender_that_is_turned_off_leaves_an_outlet_that_took_it_at_the_same_time() {
    let f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 1, "Kedai 1").await;
    add_tender(&f, &owner, 101, "edc_card", "BCA EDC").await;
    let till = f.till(&owner, 1, &KEY_A).await;
    let cursor = first_cursor(&f, &till).await;
    // A list in flight has taken the tender `FOR SHARE` and added it to the outlet.
    let mut other = f
        .hold(&format!(
            "with t as (select tenant_id, id from tender where id = '{1}' for share)
             insert into outlet_tender (tenant_id, outlet_id, tender_id, position)
             select tenant_id, '{0}', id, 1 from t",
            id(1),
            id(101)
        ))
        .await;

    let started = Instant::now();
    let turn_off = async {
        let body = json!({"isActive": false});
        let reply = f.patch(&tender_path(101), &owner, &body).await;
        (reply, started.elapsed())
    };
    let ((reply, waited), ()) = tokio::join!(turn_off, commit_later(&mut other));
    assert!(waited >= Duration::from_millis(250), "{waited:?}");
    assert_eq!(ok(&reply)["isActive"], false);
    // The turning off found the outlet that took the tender, removed it and told its till.
    assert_eq!(selected(&f, &owner, 1).await.len(), 1);
    let (changes, _) = outlet_changes(&f, &till, &cursor).await;
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0]["outlet"]["tenders"].as_array().unwrap().len(), 1);
}

// The other order of `an_outlet_made_while_the_tenant_rate_changes_pulls_the_new_rate`: the outlet is
// being made and holds the tenant row `FOR SHARE`, so the rate change waits and then stamps it.
#[tokio::test]
async fn a_rate_change_waits_for_an_outlet_that_is_being_made_and_stamps_it() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 1, "Kedai 1").await;
    let mut other = f
        .hold(&format!(
            "with o as (
                 insert into outlet (tenant_id, id, name, time_zone)
                 select tenant_id, '{}', 'Kedai 2', 'Asia/Jakarta' from bill_settings
                 returning tenant_id, id
             ), s as (
                 insert into outlet_bill_settings (tenant_id, outlet_id)
                 select tenant_id, id from o returning tenant_id
             )
             select 1 from bill_settings where tenant_id in (select tenant_id from s) for share",
            id(2)
        ))
        .await;

    let started = Instant::now();
    let change = async {
        let reply = f.patch(BILL, &owner, &json!({"pbjtRate": "5"})).await;
        (reply, started.elapsed())
    };
    let ((reply, waited), ()) = tokio::join!(change, commit_later(&mut other));
    assert_eq!(ok(&reply)["pbjtRate"], "5");
    assert!(waited >= Duration::from_millis(250), "{waited:?}");
    let stamped: i64 = f
        .scalar(&format!(
            "select count(*) from sync_change where entity = 'outlet' and record_id = '{}'",
            id(2)
        ))
        .await;
    assert_eq!(stamped, 1);
}
