// The selling settings of a tenant: its tenders, the PBJT settings of a bill and its discounts, and
// what a till pulls of them.

use std::time::{Duration, Instant};

use axum::http::StatusCode;
use lumio_api::db::Database;
use serde_json::{Value, json};
use tokio::task::JoinSet;

use crate::common::{
    self, EMAIL, Reply, assert_error, denied,
    device::{KEY_A, KEY_B, Till},
    fixture::{
        Fixture, ITEMS, archive_path, column, commit_later, created, id, item, item_path, ok,
        replace_of,
    },
    out_of_scope, sign_up,
    sync::{first_cursor, outlet_body, outlet_changes},
};

const OTHER_EMAIL: &str = "budi@kopibudi.example";
const MANAGER_EMAIL: &str = "dewi@warungsiti.example";
const CASHIER_EMAIL: &str = "agus@warungsiti.example";
const OUTLETS: &str = "/outlets";
const BILL: &str = "/bill-settings";
const TENDERS: &str = "/tenders";
const DISCOUNTS: &str = "/discounts";

fn outlet_bill(number: u32) -> String {
    format!("{OUTLETS}/{}/bill-settings", id(number))
}

fn tender_path(number: u32) -> String {
    format!("{TENDERS}/{}", id(number))
}

fn discount_path(number: u32) -> String {
    format!("{DISCOUNTS}/{}", id(number))
}

fn outlet_tenders(number: u32) -> String {
    format!("{OUTLETS}/{}/tenders", id(number))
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
    assert_error(&malformed, StatusCode::BAD_REQUEST, "E-100008", "outletId");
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
    ok(&f.post(&archive_path(1), &owner, &json!({})).await);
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

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn identical_creates_sent_at_once_all_answer_with_the_one_stored_tender() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    // The race is inside one INSERT, so no lock held from outside can place it. It shows only
    // when many twins arrive together, and then in some rounds, not in every one.
    f.app = common::app(Database::new(f.db.app_pool(20)));
    for round in 0..20 {
        let body =
            json!({"id": id(200 + round), "kind": "edc_card", "name": format!("EDC {round}")});
        let mut twins = JoinSet::new();
        for _ in 0..20 {
            let app = f.app.clone();
            let request =
                common::post_json_with(TENDERS, Some(&owner.cookie), Some(&owner.csrf), &body);
            twins.spawn(async move { common::send(&app, request).await.status });
        }
        let mut statuses = twins.join_all().await;
        statuses.sort();
        let mut expected = vec![StatusCode::OK; 19];
        expected.push(StatusCode::CREATED);
        assert_eq!(statuses, expected, "round {round}");
    }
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
    assert_error(&malformed, StatusCode::BAD_REQUEST, "E-100008", "tenderId");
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
    assert_error(&malformed, StatusCode::BAD_REQUEST, "E-100008", "outletId");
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
    ok(&f.post(&archive_path(1), &owner, &json!({})).await);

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
    ok(&f.post(&archive_path(3), &owner, &json!({})).await);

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

// Makes a percent discount for the whole order, 10 percent, with the id of `number`, and checks
// that it answered 201.
/// `base` with every key of `extra` added or replaced.
fn with(mut base: Value, extra: Value) -> Value {
    base.as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    base
}

async fn add_discount(f: &Fixture, who: &common::SignedIn, number: u32, name: &str) -> Value {
    let body = json!({
        "id": id(number), "name": name, "kind": "percent", "percent": "10", "scope": "order",
    });
    created(&f.post(DISCOUNTS, who, &body).await).clone()
}

// The discount names in the default order, or in the order `query` asks for.
async fn discount_names(f: &Fixture, who: &common::SignedIn, query: &str) -> Vec<String> {
    let reply = f.get(&format!("{DISCOUNTS}{query}"), who).await;
    column(ok(&reply), "name")
        .into_iter()
        .map(str::to_owned)
        .collect()
}

#[tokio::test]
async fn a_discount_is_made_read_and_listed_and_each_tenant_sees_its_own() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    let made = add_discount(&f, &owner, 101, "Member 10 percent").await;
    assert_eq!(
        made,
        json!({
            "id": id(101), "name": "Member 10 percent", "kind": "percent", "percent": "10",
            "amount": null, "scope": "order", "requiresBeneficiary": false, "isActive": true,
            "startsOn": null, "endsOn": null,
            "buyQuantity": null, "getQuantity": null, "itemIds": null,
            "createdAt": made["createdAt"], "updatedAt": made["updatedAt"],
        })
    );
    assert!(made["createdAt"].as_str().unwrap().ends_with('Z'));
    assert_eq!(
        f.audit_values("discount.create").await,
        (
            None,
            Some(json!({
                "kind": "percent", "name": "Member 10 percent", "percent": "10", "amount": null,
                "scope": "order", "requiresBeneficiary": false, "isActive": true,
            }))
        )
    );
    let entity: String = f
        .scalar("select entity_type || '/' || entity_id from audit_event where action = 'discount.create'")
        .await;
    assert_eq!(entity, format!("discount/{}", id(101)));

    let employee = json!({
        "id": id(102), "name": "Employee", "kind": "amount", "amount": 5000, "scope": "line",
        "requiresBeneficiary": true, "isActive": false,
    });
    let voucher = created(&f.post(DISCOUNTS, &owner, &employee).await).clone();
    assert_eq!(
        (&voucher["kind"], &voucher["percent"], &voucher["amount"]),
        (&json!("amount"), &Value::Null, &json!(5000))
    );
    assert_eq!(
        (
            &voucher["scope"],
            &voucher["requiresBeneficiary"],
            &voucher["isActive"]
        ),
        (&json!("line"), &json!(true), &json!(false))
    );
    assert_eq!(
        f.audit_values("discount.create").await.1.unwrap()["amount"],
        5000
    );

    // The ends of what a discount may be: 100 percent, a hundredth of a percent, and the largest
    // amount a number can hold. The percent is stored in hundredths and written back as sent.
    for (number, name, value) in [
        (103, "Free", json!({"kind": "percent", "percent": "100"})),
        (104, "Tiny", json!({"kind": "percent", "percent": "0.01"})),
        (105, "Odd", json!({"kind": "percent", "percent": "7.50"})),
        (106, "Huge", json!({"kind": "amount", "amount": i64::MAX})),
    ] {
        let body = with(
            json!({"id": id(number), "name": name, "scope": "order"}),
            value,
        );
        created(&f.post(DISCOUNTS, &owner, &body).await);
    }
    let stored: String = f
        .scalar("select string_agg(coalesce(percent_bp::text, 'none'), ',' order by name) from discount")
        .await;
    assert_eq!(stored, "none,10000,none,1000,750,1");
    for (number, percent) in [(103, "100"), (104, "0.01"), (105, "7.5")] {
        let reply = f.get(&discount_path(number), &owner).await;
        assert_eq!(ok(&reply)["percent"], percent);
    }
    assert_eq!(
        ok(&f.get(&discount_path(106), &owner).await)["amount"],
        i64::MAX
    );

    // A read gives what the create gave, and a list holds both.
    assert_eq!(ok(&f.get(&discount_path(101), &owner).await), &made);
    let list = f.get(DISCOUNTS, &owner).await;
    assert_eq!(list.body["meta"]["total"], 6);
    assert_eq!(ok(&list)[0], voucher);

    // Another tenant sees none of it, and may use the same id and name.
    sign_up(&f.app, &mut f.inbox, OTHER_EMAIL).await;
    let other = f.sign_in(OTHER_EMAIL).await;
    assert_eq!(ok(&f.get(DISCOUNTS, &other).await), &json!([]));
    assert_error(
        &f.get(&discount_path(101), &other).await,
        StatusCode::NOT_FOUND,
        "E-140009",
        "_root",
    );
    let theirs = add_discount(&f, &other, 101, "Member 10 percent").await;
    assert_ne!(theirs["createdAt"], Value::Null);
    assert_eq!(discount_names(&f, &other, "").await, ["Member 10 percent"]);
    assert_eq!(discount_names(&f, &owner, "").await.len(), 6);
}

#[tokio::test]
async fn a_discount_has_a_first_and_a_last_day_that_the_tills_pull() {
    let mut s = shop().await;
    let (f, owner) = (&s.f, &s.owner);
    let cursor = first_cursor(f, &s.first).await;
    let days = |discount: &Value| (discount["startsOn"].clone(), discount["endsOn"].clone());
    let body = |starts_on: &str, ends_on: &str| {
        json!({
            "id": id(101), "name": "Year end", "kind": "percent", "percent": "10",
            "scope": "order", "startsOn": starts_on, "endsOn": ends_on,
        })
    };

    for (starts_on, ends_on, field) in [
        ("2026-12-24", "2026-12-23", "endsOn"),
        ("2026-12-24", "2026-12-32", "endsOn"),
        ("24-12-2026", "2026-12-31", "startsOn"),
    ] {
        assert_error(
            &f.post(DISCOUNTS, owner, &body(starts_on, ends_on)).await,
            StatusCode::BAD_REQUEST,
            "E-100005",
            field,
        );
    }

    // One day is a period, and both days are part of what a repeat has to match.
    let one_day = body("2026-12-24", "2026-12-24");
    let made = created(&f.post(DISCOUNTS, owner, &one_day).await).clone();
    assert_eq!(days(&made), (json!("2026-12-24"), json!("2026-12-24")));
    assert_eq!(ok(&f.post(DISCOUNTS, owner, &one_day).await), &made);
    assert_error(
        &f.post(DISCOUNTS, owner, &body("2026-12-24", "2026-12-25"))
            .await,
        StatusCode::CONFLICT,
        "E-100009",
        "_root",
    );
    let (changes, _) = outlet_changes(f, &s.first, &cursor).await;
    assert_eq!(changes[0]["discount"], made);

    // A change is checked against the day that stays, and leaves the day it does not name.
    for (change, field) in [
        (json!({"startsOn": "2026-12-25"}), "endsOn"),
        (json!({"startsOn": "tomorrow"}), "startsOn"),
    ] {
        assert_error(
            &f.patch(&discount_path(101), owner, &change).await,
            StatusCode::BAD_REQUEST,
            "E-100005",
            field,
        );
    }
    for (change, expected) in [
        (
            json!({"endsOn": "2027-01-03"}),
            (json!("2026-12-24"), json!("2027-01-03")),
        ),
        (json!({"endsOn": null}), (json!("2026-12-24"), Value::Null)),
        (
            json!({"name": "New year"}),
            (json!("2026-12-24"), Value::Null),
        ),
        (json!({"startsOn": null}), (Value::Null, Value::Null)),
    ] {
        let reply = f.patch(&discount_path(101), owner, &change).await;
        assert_eq!(days(ok(&reply)), expected, "{change}");
    }
    assert_eq!(
        s.f.audit_values("discount.update").await,
        (
            Some(json!({"startsOn": "2026-12-24"})),
            Some(json!({"startsOn": null}))
        )
    );
}

// Buy 2 get 1 on the items 201 and 202, with the id 101.
fn buy_two_get_one() -> Value {
    json!({
        "id": id(101), "name": "Buy 2 get 1", "kind": "buy_get", "scope": "line",
        "buyQuantity": 2, "getQuantity": 1, "itemIds": [id(202), id(201)],
    })
}

#[tokio::test]
async fn a_buy_get_offer_is_made_changed_and_pulled_with_its_items() {
    let mut s = shop().await;
    let (f, owner) = (&s.f, &s.owner);
    for (number, name) in [(201, "Tea"), (202, "Milk"), (203, "Bread")] {
        created(&f.post(ITEMS, owner, &item(number, name)).await);
    }
    let cursor = first_cursor(f, &s.first).await;
    add_discount(f, owner, 102, "Member").await;

    let made = created(&f.post(DISCOUNTS, owner, &buy_two_get_one()).await).clone();
    let offer = |discount: &Value| {
        json!([
            discount["buyQuantity"],
            discount["getQuantity"],
            discount["itemIds"]
        ])
    };
    assert_eq!(offer(&made), json!([2, 1, [id(201), id(202)]]));
    assert_eq!(
        (&made["percent"], &made["amount"]),
        (&Value::Null, &Value::Null)
    );
    assert_eq!(
        discount_names(f, owner, "?kind=buy_get").await,
        ["Buy 2 get 1"]
    );

    // The order of the items says nothing, so another order is the same offer.
    let reordered = with(buy_two_get_one(), json!({"itemIds": [id(201), id(202)]}));
    assert_eq!(ok(&f.post(DISCOUNTS, owner, &reordered).await), &made);
    for other in [
        json!({"itemIds": [id(201)]}),
        json!({"buyQuantity": 3}),
        json!({"getQuantity": 2}),
    ] {
        assert_error(
            &f.post(DISCOUNTS, owner, &with(buy_two_get_one(), other))
                .await,
            StatusCode::CONFLICT,
            "E-100009",
            "_root",
        );
    }

    // A change names what it changes, and the till gets the whole offer.
    ok(&f
        .patch(&discount_path(101), owner, &json!({"buyQuantity": 3}))
        .await);
    let changed = ok(&f
        .patch(
            &discount_path(101),
            owner,
            &json!({"itemIds": [id(203), id(201)]}),
        )
        .await)
    .clone();
    assert_eq!(offer(&changed), json!([3, 1, [id(201), id(203)]]));
    let (changes, _) = outlet_changes(f, &s.first, &cursor).await;
    let pulled = changes
        .iter()
        .find(|change| change["id"] == id(101))
        .unwrap();
    assert_eq!(pulled["discount"], changed);
    assert_eq!(
        s.f.audit_values("discount.update").await,
        (
            Some(json!({"itemIds": [id(201), id(202)]})),
            Some(json!({"itemIds": [id(201), id(203)]}))
        )
    );

    // A repeat of the create is answered although an item it names has a typed price now.
    let (f, owner) = (&s.f, &s.owner);
    let typed = with(
        replace_of(&item(202, "Milk")),
        json!({"saleKind": "open_price"}),
    );
    ok(&f.put(&item_path(202), owner, &typed).await);
    assert_eq!(
        ok(&f.post(DISCOUNTS, owner, &buy_two_get_one()).await),
        &changed
    );
}

#[tokio::test]
async fn a_buy_get_offer_is_refused_with_a_value_or_an_item_that_does_not_fit() {
    let s = shop().await;
    let (f, owner) = (&s.f, &s.owner);
    created(&f.post(ITEMS, owner, &item(201, "Tea")).await);
    created(&f.post(ITEMS, owner, &item(202, "Milk")).await);
    let typed = with(item(203, "Repair"), json!({"saleKind": "open_price"}));
    created(&f.post(ITEMS, owner, &typed).await);
    let flour = with(
        item(204, "Flour"),
        json!({"isIngredient": true, "isStocked": true, "price": null}),
    );
    created(&f.post(ITEMS, owner, &flour).await);

    for (change, code, field) in [
        (json!({"percent": "10"}), "E-140008", "percent"),
        (json!({"amount": 5000}), "E-140008", "amount"),
        (json!({"buyQuantity": null}), "E-140008", "buyQuantity"),
        (json!({"itemIds": null}), "E-140008", "itemIds"),
        (json!({"scope": "order"}), "E-140008", "scope"),
        (
            json!({"requiresBeneficiary": true}),
            "E-140008",
            "requiresBeneficiary",
        ),
        (json!({"getQuantity": 0}), "E-100005", "getQuantity"),
        (json!({"buyQuantity": 100}), "E-100005", "buyQuantity"),
        (json!({"itemIds": []}), "E-100005", "itemIds"),
        (
            json!({"itemIds": [id(201), id(201)]}),
            "E-100005",
            "itemIds",
        ),
        (
            json!({"itemIds": [id(201), id(299)]}),
            "E-210007",
            "itemIds.1",
        ),
        (json!({"itemIds": [id(203)]}), "E-210007", "itemIds.0"),
        (json!({"itemIds": [id(204)]}), "E-210007", "itemIds.0"),
    ] {
        let body = with(buy_two_get_one(), change);
        let reply = f.post(DISCOUNTS, owner, &body).await;
        assert_error(&reply, StatusCode::BAD_REQUEST, code, field);
    }

    // A change keeps the rules, and a discount of another kind takes no value of an offer.
    created(&f.post(DISCOUNTS, owner, &buy_two_get_one()).await);
    add_discount(f, owner, 102, "Member").await;
    for (number, change, code, field) in [
        (101, json!({"scope": "order"}), "E-140008", "scope"),
        (
            101,
            json!({"requiresBeneficiary": true}),
            "E-140008",
            "requiresBeneficiary",
        ),
        (101, json!({"amount": 5000}), "E-140008", "amount"),
        (101, json!({"itemIds": [id(299)]}), "E-210007", "itemIds.0"),
        (102, json!({"buyQuantity": 2}), "E-140008", "buyQuantity"),
    ] {
        let reply = f.patch(&discount_path(number), owner, &change).await;
        assert_error(&reply, StatusCode::BAD_REQUEST, code, field);
    }
}

#[tokio::test]
async fn creatediscount_refuses_a_value_that_does_not_fit_its_kind_and_what_the_schema_does_not_allow()
 {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    let percent = |extra: Value| {
        with(
            json!({"id": id(110), "name": "Member", "kind": "percent", "scope": "order"}),
            extra,
        )
    };
    let amount = |extra: Value| {
        with(
            json!({"id": id(110), "name": "Voucher", "kind": "amount", "scope": "line"}),
            extra,
        )
    };

    // The value of the kind is missing, or the other one is sent: E-140008, on the field that is wrong.
    for (body, field) in [
        (percent(json!({})), "percent"),
        (percent(json!({"percent": null})), "percent"),
        (percent(json!({"percent": "10", "amount": 5000})), "amount"),
        (percent(json!({"amount": 5000})), "amount"),
        (amount(json!({})), "amount"),
        (amount(json!({"amount": null})), "amount"),
        (amount(json!({"amount": 5000, "percent": "10"})), "percent"),
        (amount(json!({"percent": "10"})), "percent"),
        // 0 matches the pattern of a percent and is no discount.
        (percent(json!({"percent": "0"})), "percent"),
        (percent(json!({"percent": "0.0"})), "percent"),
        (percent(json!({"percent": "0.00"})), "percent"),
        (amount(json!({"amount": 5000, "percent": "0"})), "percent"),
    ] {
        let reply = f.post(DISCOUNTS, &owner, &body).await;
        assert_error(&reply, StatusCode::BAD_REQUEST, "E-140008", field);
    }

    // What the schema does not allow is E-100005, and a percent above 100 cannot match its pattern.
    for (body, field) in [
        (percent(json!({"percent": "101"})), "percent"),
        (percent(json!({"percent": "100.0"})), "percent"),
        (percent(json!({"percent": "100.00"})), "percent"),
        (percent(json!({"percent": "100.01"})), "percent"),
        (percent(json!({"percent": "1.234"})), "percent"),
        (percent(json!({"percent": "-5"})), "percent"),
        (percent(json!({"percent": "05"})), "percent"),
        (percent(json!({"percent": ""})), "percent"),
        (percent(json!({"percent": "1e1"})), "percent"),
        (percent(json!({"percent": " 10"})), "percent"),
        (percent(json!({"percent": 10})), "_root"),
        (amount(json!({"amount": 0})), "amount"),
        (amount(json!({"amount": -5})), "amount"),
        (amount(json!({"amount": 12.5})), "_root"),
        (amount(json!({"amount": "5000"})), "_root"),
        (
            amount(json!({"amount": 9_223_372_036_854_775_808_u64})),
            "_root",
        ),
        (percent(json!({"percent": "10", "kind": "ratio"})), "_root"),
        (
            percent(json!({"percent": "10", "scope": "outlet"})),
            "_root",
        ),
        (
            percent(json!({"percent": "10", "isActive": "yes"})),
            "_root",
        ),
        (percent(json!({"percent": "10", "name": ""})), "name"),
        (percent(json!({"percent": "10", "name": " Member"})), "name"),
        (
            percent(json!({"percent": "10", "name": "a".repeat(61)})),
            "name",
        ),
        (
            percent(json!({"percent": "10", "name": "Mem\nber"})),
            "name",
        ),
        (percent(json!({"percent": "10", "id": "not-a-uuid"})), "id"),
        (
            json!({"id": id(110), "name": "Member", "scope": "order", "percent": "10"}),
            "_root",
        ),
        (
            json!({"id": id(110), "name": "Member", "kind": "percent", "percent": "10"}),
            "_root",
        ),
    ] {
        let reply = f.post(DISCOUNTS, &owner, &body).await;
        assert_error(&reply, StatusCode::BAD_REQUEST, "E-100005", field);
    }
    // The name is read before the value, so a bad name wins over a value that does not fit.
    let reply = f
        .post(DISCOUNTS, &owner, &percent(json!({"name": ""})))
        .await;
    assert_error(&reply, StatusCode::BAD_REQUEST, "E-100005", "name");
    assert_eq!(f.count("discount").await, 0);
    assert_eq!(f.audit_entries("discount.create").await, 0);
    assert_eq!(f.count("sync_change").await, 0);

    // A name is compared ignoring letter case, a discount that is off included.
    created(
        &f.post(DISCOUNTS, &owner, &percent(json!({"percent": "10"})))
            .await,
    );
    let off = json!({"id": id(111), "name": "Staff", "kind": "percent", "percent": "50", "scope": "order", "isActive": false});
    created(&f.post(DISCOUNTS, &owner, &off).await);
    for name in ["member", "MEMBER", "staff", "Staff"] {
        let body =
            json!({"id": id(112), "name": name, "kind": "amount", "amount": 100, "scope": "line"});
        let reply = f.post(DISCOUNTS, &owner, &body).await;
        assert_error(&reply, StatusCode::CONFLICT, "E-140007", "name");
    }
    assert_eq!(f.count("discount").await, 2);
    assert_eq!(f.audit_entries("discount.create").await, 2);
}

#[tokio::test]
async fn a_repeat_of_creatediscount_answers_the_stored_discount_and_a_clash_of_ids_is_refused() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    let body = json!({
        "id": id(101), "name": "Member", "kind": "percent", "percent": "10", "scope": "order",
    });
    let first = created(&f.post(DISCOUNTS, &owner, &body).await).clone();
    add_discount(&f, &owner, 102, "Staff").await;

    // The same values in another spelling: `10.00` is `10`, and a default sent out loud is the default.
    let spelled = json!({
        "id": id(101), "name": "Member", "kind": "percent", "percent": "10.00", "scope": "order",
        "requiresBeneficiary": false, "isActive": true, "amount": null,
    });
    assert_eq!(ok(&f.post(DISCOUNTS, &owner, &body).await), &first);
    assert_eq!(ok(&f.post(DISCOUNTS, &owner, &spelled).await), &first);
    // A rename comes between, and the repeat still gets the stored discount, as a tender does.
    ok(&f
        .patch(&discount_path(101), &owner, &json!({"name": "Member 2"}))
        .await);
    let repeat = f.post(DISCOUNTS, &owner, &body).await;
    assert_eq!(ok(&repeat)["name"], "Member 2");
    assert_eq!(f.count("discount").await, 2);
    assert_eq!(f.audit_entries("discount.create").await, 2);
    assert_eq!(f.count("sync_change").await, 2);

    for other in [
        json!({"id": id(101), "name": "Member", "kind": "percent", "percent": "11", "scope": "order"}),
        json!({"id": id(101), "name": "Member", "kind": "percent", "percent": "10", "scope": "line"}),
        json!({"id": id(101), "name": "Member", "kind": "amount", "amount": 10, "scope": "order"}),
        json!({"id": id(101), "name": "Member B", "kind": "percent", "percent": "10", "scope": "order"}),
        json!({"id": id(101), "name": "Member", "kind": "percent", "percent": "10", "scope": "order", "requiresBeneficiary": true}),
        json!({"id": id(101), "name": "Member", "kind": "percent", "percent": "10", "scope": "order", "isActive": false}),
    ] {
        let reply = f.post(DISCOUNTS, &owner, &other).await;
        assert_error(&reply, StatusCode::CONFLICT, "E-100009", "_root");
    }
    // Another id with a name in use is a name clash, not a repeat.
    let taken = json!({"id": id(103), "name": "Staff", "kind": "percent", "percent": "10", "scope": "order"});
    assert_error(
        &f.post(DISCOUNTS, &owner, &taken).await,
        StatusCode::CONFLICT,
        "E-140007",
        "name",
    );

    // The id is the tenant's own: another tenant may make a discount with it.
    sign_up(&f.app, &mut f.inbox, OTHER_EMAIL).await;
    let other = f.sign_in(OTHER_EMAIL).await;
    created(&f.post(DISCOUNTS, &other, &body).await);
    assert_eq!(f.count("discount").await, 3);
}

#[tokio::test]
async fn the_discount_operations_check_permission_scope_and_the_subscription() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 1, "Kedai 1").await;
    f.add_outlet(&owner, 2, "Kedai 2").await;
    add_discount(&f, &owner, 101, "Member").await;
    let scoped = f
        .add_staff(MANAGER_EMAIL, "Manager", &[id(1).as_str()])
        .await;
    let manager = f.add_staff("rina@warungsiti.example", "Manager", &[]).await;
    let cashier = f.add_staff(CASHIER_EMAIL, "Cashier", &[]).await;
    let new_discount = json!({
        "id": id(102), "name": "Staff", "kind": "amount", "amount": 5000, "scope": "line",
    });
    let rename = json!({"name": "Regular"});

    // A cashier can do none of it, and the body is not read first.
    denied(&f.get(DISCOUNTS, &cashier).await);
    denied(&f.get(&discount_path(101), &cashier).await);
    denied(&f.get(&discount_path(9), &cashier).await);
    denied(&f.post(DISCOUNTS, &cashier, &new_discount).await);
    denied(&f.post(DISCOUNTS, &cashier, &json!({"kind": "ratio"})).await);
    denied(&f.patch(&discount_path(101), &cashier, &rename).await);
    denied(
        &f.patch(&discount_path(101), &cashier, &json!({"name": ""}))
            .await,
    );
    denied(&f.patch(&discount_path(9), &cashier, &rename).await);

    // A manager of every outlet reads and writes.
    assert_eq!(discount_names(&f, &manager, "").await, ["Member"]);
    created(&f.post(DISCOUNTS, &manager, &new_discount).await);
    assert_eq!(
        ok(&f
            .patch(&discount_path(102), &manager, &json!({"amount": 6000}))
            .await)["amount"],
        6000
    );

    // A user of one outlet reads the discounts, and changes none, because a discount applies in
    // every outlet. The body is read before the scope, and the scope before the discount.
    assert_eq!(discount_names(&f, &scoped, "").await.len(), 2);
    assert_eq!(
        ok(&f.get(&discount_path(101), &scoped).await)["name"],
        "Member"
    );
    let third =
        json!({"id": id(103), "name": "Third", "kind": "amount", "amount": 1, "scope": "line"});
    out_of_scope(&f.post(DISCOUNTS, &scoped, &third).await);
    out_of_scope(&f.patch(&discount_path(101), &scoped, &rename).await);
    out_of_scope(&f.patch(&discount_path(9), &scoped, &rename).await);
    assert_error(
        &f.post(
            DISCOUNTS,
            &scoped,
            &json!({"id": id(103), "name": "Third", "kind": "amount", "scope": "line"}),
        )
        .await,
        StatusCode::BAD_REQUEST,
        "E-140008",
        "amount",
    );
    assert_error(
        &f.patch(&discount_path(101), &scoped, &json!({"percent": "101"}))
            .await,
        StatusCode::BAD_REQUEST,
        "E-100005",
        "percent",
    );
    assert_eq!(f.count("discount").await, 2);

    // A tenant in `read_only` reads and writes nothing.
    f.run("update subscription set trial_ends_at = now() - interval '8 days'")
        .await;
    let audit = f.count("audit_event").await;
    assert_eq!(discount_names(&f, &owner, "").await.len(), 2);
    assert_eq!(
        ok(&f.get(&discount_path(101), &owner).await)["name"],
        "Member"
    );
    let refused = |reply: &Reply| assert_error(reply, StatusCode::FORBIDDEN, "E-100010", "_root");
    refused(&f.post(DISCOUNTS, &owner, &third).await);
    refused(&f.patch(&discount_path(101), &owner, &rename).await);
    refused(&f.patch(&discount_path(101), &owner, &json!({})).await);
    refused(&f.patch(&discount_path(9), &owner, &json!({})).await);
    let after = f.count("audit_event").await;
    assert_eq!(after, audit);
    assert_eq!(f.count("discount").await, 2);

    f.run("update subscription set trial_ends_at = now() + interval '1 day'")
        .await;
    created(&f.post(DISCOUNTS, &owner, &third).await);
}

#[tokio::test]
async fn a_discount_is_changed_field_by_field_and_a_change_that_changes_nothing_is_not_audited() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    add_discount(&f, &owner, 101, "Member 10 percent").await;
    let voucher = json!({"id": id(102), "name": "Voucher", "kind": "amount", "amount": 5000, "scope": "line"});
    created(&f.post(DISCOUNTS, &owner, &voucher).await);
    let path = discount_path(101);
    let entity = "select entity_type || '/' || entity_id from audit_event where action = 'discount.update' order by id desc limit 1";

    let renamed = ok(&f
        .patch(
            &path,
            &owner,
            &json!({"name": "Member 15 percent", "percent": "15"}),
        )
        .await)
    .clone();
    assert_eq!(
        (&renamed["name"], &renamed["percent"], &renamed["kind"]),
        (&json!("Member 15 percent"), &json!("15"), &json!("percent"))
    );
    assert_eq!(
        f.audit_values("discount.update").await,
        (
            Some(json!({"name": "Member 10 percent", "percent": "10"})),
            Some(json!({"name": "Member 15 percent", "percent": "15"}))
        )
    );
    let audited: String = f.scalar(entity).await;
    assert_eq!(audited, format!("discount/{}", id(101)));

    for (body, before, after) in [
        (
            json!({"scope": "line"}),
            json!({"scope": "order"}),
            json!({"scope": "line"}),
        ),
        (
            json!({"requiresBeneficiary": true}),
            json!({"requiresBeneficiary": false}),
            json!({"requiresBeneficiary": true}),
        ),
        (
            json!({"isActive": false}),
            json!({"isActive": true}),
            json!({"isActive": false}),
        ),
        (
            json!({"percent": "100"}),
            json!({"percent": "15"}),
            json!({"percent": "100"}),
        ),
        (
            json!({"percent": "0.5"}),
            json!({"percent": "100"}),
            json!({"percent": "0.5"}),
        ),
        // A case-only rename is a change, and the name is still the discount's own.
        (
            json!({"name": "member 15 percent"}),
            json!({"name": "Member 15 percent"}),
            json!({"name": "member 15 percent"}),
        ),
    ] {
        let reply = f.patch(&path, &owner, &body).await;
        let result = ok(&reply);
        for (field, value) in after.as_object().unwrap() {
            assert_eq!(&result[field], value, "{body}");
        }
        assert_eq!(
            f.audit_values("discount.update").await,
            (Some(before), Some(after))
        );
    }
    let amount = ok(&f
        .patch(&discount_path(102), &owner, &json!({"amount": 7500}))
        .await)
    .clone();
    assert_eq!(amount["amount"], 7500);
    assert_eq!(
        f.audit_values("discount.update").await,
        (Some(json!({"amount": 5000})), Some(json!({"amount": 7500})))
    );
    assert_eq!(f.audit_entries("discount.update").await, 8);

    // A body that changes nothing is answered and not audited: no field, the same values, null
    // for every field, `10.50` for `10.5`, and a `kind` that the body cannot change.
    let before = f.count("audit_event").await;
    let stored = ok(&f.get(&path, &owner).await).clone();
    for body in [
        json!({}),
        json!({"name": null, "percent": null, "amount": null, "scope": null, "requiresBeneficiary": null, "isActive": null}),
        json!({"name": "member 15 percent", "percent": "0.50", "scope": "line", "requiresBeneficiary": true, "isActive": false}),
        json!({"kind": "amount"}),
    ] {
        assert_eq!(ok(&f.patch(&path, &owner, &body).await), &stored, "{body}");
    }
    let after = f.count("audit_event").await;
    assert_eq!(after, before);
    let kind: String = f
        .scalar(&format!(
            "select kind from discount where id = '{}'",
            id(101)
        ))
        .await;
    assert_eq!(kind, "percent");
}

#[tokio::test]
async fn updatediscount_refuses_the_other_value_a_name_in_use_and_an_unknown_discount() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    add_discount(&f, &owner, 101, "Member").await;
    let voucher = json!({"id": id(102), "name": "Voucher", "kind": "amount", "amount": 5000, "scope": "line", "isActive": false});
    created(&f.post(DISCOUNTS, &owner, &voucher).await);
    sign_up(&f.app, &mut f.inbox, OTHER_EMAIL).await;
    let other = f.sign_in(OTHER_EMAIL).await;
    add_discount(&f, &other, 103, "Theirs").await;
    let audits = f.count("audit_event").await;

    // The other value of the kind is refused, and the answer names it. Nothing is applied: the
    // name in the same body is not either.
    for (number, body, field) in [
        (101, json!({"amount": 100}), "amount"),
        (
            101,
            json!({"name": "Renamed", "percent": "20", "amount": 100}),
            "amount",
        ),
        (101, json!({"percent": "0"}), "percent"),
        (101, json!({"percent": "0.00"}), "percent"),
        (102, json!({"percent": "10"}), "percent"),
        (
            102,
            json!({"name": "Renamed", "amount": 100, "percent": "10"}),
            "percent",
        ),
        (102, json!({"percent": "0"}), "percent"),
    ] {
        let reply = f.patch(&discount_path(number), &owner, &body).await;
        assert_error(&reply, StatusCode::BAD_REQUEST, "E-140008", field);
    }
    for (number, body, field) in [
        (101, json!({"percent": "101"}), "percent"),
        (101, json!({"percent": "100.0"}), "percent"),
        (101, json!({"percent": 10}), "_root"),
        (101, json!({"name": ""}), "name"),
        (101, json!({"name": "a".repeat(61)}), "name"),
        (101, json!({"scope": "outlet"}), "_root"),
        (101, json!({"isActive": "no"}), "_root"),
        (102, json!({"amount": 0}), "amount"),
        (102, json!({"amount": -1}), "amount"),
        (102, json!({"amount": 1.5}), "_root"),
        // The body is read before the discount is looked up.
        (999, json!({"percent": "101"}), "percent"),
    ] {
        let reply = f.patch(&discount_path(number), &owner, &body).await;
        assert_error(&reply, StatusCode::BAD_REQUEST, "E-100005", field);
    }
    let reply = f
        .patch(&format!("{DISCOUNTS}/not-a-uuid"), &owner, &json!({}))
        .await;
    assert_error(&reply, StatusCode::BAD_REQUEST, "E-100008", "discountId");
    let reply = f.get(&format!("{DISCOUNTS}/not-a-uuid"), &owner).await;
    assert_error(&reply, StatusCode::BAD_REQUEST, "E-100008", "discountId");

    // A name in use is refused ignoring letter case, a discount that is off included, and its own
    // name in another case is its own.
    for (number, name) in [
        (101, "Voucher"),
        (101, "voucher"),
        (102, "MEMBER"),
        (102, "member"),
    ] {
        let body = json!({"name": name, "scope": "order"});
        let reply = f.patch(&discount_path(number), &owner, &body).await;
        assert_error(&reply, StatusCode::CONFLICT, "E-140007", "name");
    }
    ok(&f
        .patch(&discount_path(101), &owner, &json!({"name": "MEMBER"}))
        .await);
    // The discount of another tenant and one that does not exist are not found, whatever the body.
    for number in [103, 999] {
        for body in [
            json!({}),
            json!({"name": "Renamed"}),
            json!({"amount": 5}),
            json!({"percent": "5"}),
        ] {
            let reply = f.patch(&discount_path(number), &owner, &body).await;
            assert_error(&reply, StatusCode::NOT_FOUND, "E-140009", "_root");
        }
        let reply = f.get(&discount_path(number), &owner).await;
        assert_error(&reply, StatusCode::NOT_FOUND, "E-140009", "_root");
    }
    assert_error(
        &f.patch(&discount_path(101), &other, &json!({"name": "Mine"}))
            .await,
        StatusCode::NOT_FOUND,
        "E-140009",
        "_root",
    );

    let after: String = f
        .scalar("select string_agg(name || coalesce(percent_bp::text, '-') || coalesce(amount::text, '-'), ',' order by name) from discount")
        .await;
    assert_eq!(after, "MEMBER1000-,Theirs1000-,Voucher-5000");
    // Only the case change of the name was audited.
    assert_eq!(f.count("audit_event").await, audits + 1);
}

#[tokio::test]
async fn the_list_of_discounts_is_sorted_filtered_and_paged() {
    let f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    for (number, name, kind, value, scope, active) in [
        (
            101,
            "Member",
            "percent",
            json!({"percent": "10"}),
            "order",
            true,
        ),
        (
            102,
            "Staff",
            "percent",
            json!({"percent": "50"}),
            "line",
            false,
        ),
        (
            103,
            "Birthday",
            "amount",
            json!({"amount": 5000}),
            "line",
            true,
        ),
        (
            104,
            "Voucher",
            "amount",
            json!({"amount": 10000}),
            "order",
            false,
        ),
    ] {
        let body = with(
            json!({
                "id": id(number), "name": name, "kind": kind, "scope": scope, "isActive": active,
            }),
            value,
        );
        created(&f.post(DISCOUNTS, &owner, &body).await);
    }

    // The default is `name`, and a discount that is off is listed.
    let reply = f.get(DISCOUNTS, &owner).await;
    assert_eq!(
        column(ok(&reply), "name"),
        ["Birthday", "Member", "Staff", "Voucher"]
    );
    assert_eq!(reply.body["meta"]["total"], 4);
    assert_eq!(
        discount_names(&f, &owner, "?sort=-name").await,
        ["Voucher", "Staff", "Member", "Birthday"]
    );
    assert_eq!(
        discount_names(&f, &owner, "?sort=createdAt").await,
        ["Member", "Staff", "Birthday", "Voucher"]
    );
    assert_eq!(
        discount_names(&f, &owner, "?sort=-createdAt").await,
        ["Voucher", "Birthday", "Staff", "Member"]
    );
    assert_eq!(
        discount_names(&f, &owner, "?isActive=false").await,
        ["Staff", "Voucher"]
    );
    assert_eq!(
        discount_names(&f, &owner, "?isActive=true").await,
        ["Birthday", "Member"]
    );
    assert_eq!(
        discount_names(&f, &owner, "?kind=amount").await,
        ["Birthday", "Voucher"]
    );
    assert_eq!(
        discount_names(&f, &owner, "?scope=line").await,
        ["Birthday", "Staff"]
    );
    assert_eq!(
        discount_names(&f, &owner, "?kind=percent&scope=order&isActive=true").await,
        ["Member"]
    );
    assert!(
        discount_names(&f, &owner, "?kind=amount&scope=line&isActive=false")
            .await
            .is_empty()
    );

    let page = f
        .get(&format!("{DISCOUNTS}?page=2&pageSize=3"), &owner)
        .await;
    assert_eq!(column(ok(&page), "name"), ["Voucher"]);
    assert_eq!(page.body["meta"]["page"], 2);
    assert_eq!(page.body["meta"]["pageSize"], 3);
    assert_eq!(page.body["meta"]["total"], 4);

    for query in [
        "?sort=kind",
        "?sort=",
        "?kind=ratio",
        "?scope=outlet",
        "?page=0",
        "?pageSize=201",
        "?isActive=maybe",
    ] {
        let reply = f.get(&format!("{DISCOUNTS}{query}"), &owner).await;
        assert_eq!(
            reply.status,
            StatusCode::BAD_REQUEST,
            "{query}: {}",
            reply.body
        );
        assert_eq!(reply.body["errors"][0]["code"], "E-100008", "{query}");
    }
}

// The change of a discount of the tenant reaches every till while the discount is on, and a till
// that held it loses it when it is turned off.
#[tokio::test]
async fn the_tills_pull_the_discounts_that_are_on_and_lose_the_ones_that_are_turned_off() {
    let mut s = shop().await;
    // Another tenant's discount reaches none of these tills.
    sign_up(&s.f.app, &mut s.f.inbox, OTHER_EMAIL).await;
    let other = s.f.sign_in(OTHER_EMAIL).await;
    let (f, owner) = (&s.f, &s.owner);
    add_discount(f, &other, 190, "Theirs").await;
    let discounts_of = |changes: &[Value]| -> Vec<(String, String)> {
        changes
            .iter()
            .filter(|change| change["entity"] == "discount")
            .map(|change| {
                (
                    change["id"].as_str().unwrap().to_owned(),
                    change["action"].as_str().unwrap().to_owned(),
                )
            })
            .collect()
    };
    let full = ok(&f.pull(&s.first, None, 500).await).clone();
    assert!(discounts_of(full["changes"].as_array().unwrap()).is_empty());
    let mut one = first_cursor(f, &s.first).await;
    let mut two = first_cursor(f, &s.second).await;

    // A discount that is on reaches the tills of every outlet, with its whole body.
    let made = add_discount(f, owner, 101, "Member").await;
    let upsert = |number: u32| vec![(id(number), "upsert".to_owned())];
    let delete = |number: u32| vec![(id(number), "delete".to_owned())];
    let (changes, next) = outlet_changes(f, &s.first, &one).await;
    one = next;
    assert_eq!(discounts_of(&changes), upsert(101));
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0]["discount"], made);
    assert_eq!(
        (
            &changes[0]["outlet"],
            &changes[0]["role"],
            &changes[0]["staffProfile"]
        ),
        (&Value::Null, &Value::Null, &Value::Null)
    );
    let (changes, next) = outlet_changes(f, &s.second, &two).await;
    two = next;
    assert_eq!(discounts_of(&changes), upsert(101));

    // A discount made off is in no till, so nothing is sent, nor for a change while it stays off.
    let off = json!({"id": id(102), "name": "Staff", "kind": "amount", "amount": 5000, "scope": "line", "isActive": false});
    created(&f.post(DISCOUNTS, owner, &off).await);
    ok(&f
        .patch(
            &discount_path(102),
            owner,
            &json!({"name": "Employee", "amount": 6000}),
        )
        .await);
    assert!(outlet_changes(f, &s.first, &one).await.0.is_empty());
    assert!(outlet_changes(f, &s.second, &two).await.0.is_empty());

    // Turned on, it arrives with the values it has now.
    ok(&f
        .patch(&discount_path(102), owner, &json!({"isActive": true}))
        .await);
    let (changes, next) = outlet_changes(f, &s.first, &one).await;
    one = next;
    assert_eq!(discounts_of(&changes), upsert(102));
    assert_eq!(changes[0]["discount"]["name"], "Employee");
    assert_eq!(changes[0]["discount"]["amount"], 6000);
    assert_eq!(changes[0]["discount"]["isActive"], true);
    two = outlet_changes(f, &s.second, &two).await.1;

    // A change of an active discount arrives as an upsert of the whole body.
    ok(&f
        .patch(
            &discount_path(101),
            owner,
            &json!({"percent": "12.5", "scope": "line"}),
        )
        .await);
    let (changes, next) = outlet_changes(f, &s.first, &one).await;
    one = next;
    assert_eq!(discounts_of(&changes), upsert(101));
    assert_eq!(changes[0]["discount"]["percent"], "12.5");
    assert_eq!(changes[0]["discount"]["scope"], "line");
    two = outlet_changes(f, &s.second, &two).await.1;
    // A body that changes nothing sends nothing.
    ok(&f
        .patch(&discount_path(101), owner, &json!({"percent": "12.50"}))
        .await);
    assert!(outlet_changes(f, &s.first, &one).await.0.is_empty());

    // Turned off, it arrives as a delete with no body, at every till.
    ok(&f
        .patch(&discount_path(101), owner, &json!({"isActive": false}))
        .await);
    for (till, cursor) in [(&s.first, &mut one), (&s.second, &mut two)] {
        let (changes, next) = outlet_changes(f, till, cursor).await;
        *cursor = next;
        assert_eq!(discounts_of(&changes), delete(101));
        assert_eq!(changes[0]["discount"], Value::Null);
    }
    // A full download has the discounts that are on only.
    let full = ok(&f.pull(&s.first, None, 500).await).clone();
    assert_eq!(
        discounts_of(full["changes"].as_array().unwrap()),
        upsert(102)
    );

    // Turned on again, it comes back as an upsert, and a download has both.
    ok(&f
        .patch(&discount_path(101), owner, &json!({"isActive": true}))
        .await);
    for (till, cursor) in [(&s.first, &one), (&s.second, &two)] {
        let (changes, _) = outlet_changes(f, till, cursor).await;
        assert_eq!(discounts_of(&changes), upsert(101));
        assert_eq!(changes[0]["discount"]["percent"], "12.5");
    }
    let full = ok(&f.pull(&s.second, None, 500).await).clone();
    let mut all = discounts_of(full["changes"].as_array().unwrap());
    all.sort();
    assert_eq!(all, [upsert(101), upsert(102)].concat());
}

// The write locks the row, so what it reads and what it audits is what the other write left.
#[tokio::test]
async fn a_change_of_a_discount_waits_for_the_write_that_holds_it_and_audits_what_it_found() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    add_discount(&f, &owner, 101, "Member").await;
    // Another transaction has set the percent to 5 and has not committed yet.
    let mut other = f
        .hold(&format!(
            "update discount set percent_bp = 500 where id = '{}'",
            id(101)
        ))
        .await;

    let started = Instant::now();
    let change = async {
        let reply = f
            .patch(&discount_path(101), &owner, &json!({"percent": "20"}))
            .await;
        (reply, started.elapsed())
    };
    let ((reply, waited), ()) = tokio::join!(change, commit_later(&mut other));
    assert!(waited >= Duration::from_millis(250), "{waited:?}");
    assert_eq!(ok(&reply)["percent"], "20");
    assert_eq!(
        f.audit_values("discount.update").await,
        (
            Some(json!({"percent": "5"})),
            Some(json!({"percent": "20"}))
        )
    );
}
