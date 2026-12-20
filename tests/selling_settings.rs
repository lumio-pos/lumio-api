// The selling settings of a tenant: its tenders and the PBJT settings of a bill, and what a till
// pulls of them.

use std::time::{Duration, Instant};

use axum::http::StatusCode;
use serde_json::{Value, json};

mod common;
use common::{
    EMAIL, Reply, assert_error,
    device::{KEY_A, KEY_B, Till},
    fixture::{Fixture, commit_later, created, id, ok},
    sign_up,
};

const OTHER_EMAIL: &str = "budi@kopibudi.example";
const MANAGER_EMAIL: &str = "dewi@warungsiti.example";
const CASHIER_EMAIL: &str = "agus@warungsiti.example";
const OUTLETS: &str = "/api/outlets";
const BILL: &str = "/api/bill-settings";

fn outlet_bill(number: u32) -> String {
    format!("{OUTLETS}/{}/bill-settings", id(number))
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
