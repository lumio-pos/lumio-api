use axum::http::{Method, StatusCode};
use serde_json::{Value, json};

use crate::common::{
    EMAIL, Reply, SignedIn, assert_error, assert_not_signed_in, bearer, denied,
    fixture::{Fixture, archive_path, column, created, id, ok},
    out_of_scope, send,
};

const MANAGER_EMAIL: &str = "dewi@warungsiti.example";
const CASHIER_EMAIL: &str = "agus@warungsiti.example";
const EXPENSES: &str = "/expenses";

fn expense_path(number: u32) -> String {
    format!("{EXPENSES}/{}", id(number))
}

// Rent of 2,000,000 on the date, for the outlet with the `id` number, or the whole business.
fn rent(number: u32, outlet: Option<u32>, date: &str) -> Value {
    json!({
        "id": id(number),
        "outletId": outlet.map(id),
        "businessDate": date,
        "kind": "rent",
        "amount": 2_000_000,
    })
}

// A tenant with outlets 1 and 2 and its owner.
async fn shop() -> (Fixture, SignedIn) {
    let f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 1, "Pusat").await;
    f.add_outlet(&owner, 2, "Cabang").await;
    (f, owner)
}

async fn listed(f: &Fixture, who: &SignedIn, query: &str) -> Vec<String> {
    let reply = f.get(&format!("{EXPENSES}{query}"), who).await;
    column(ok(&reply), "id")
        .into_iter()
        .map(str::to_owned)
        .collect()
}

fn not_found(reply: &Reply) {
    assert_error(reply, StatusCode::NOT_FOUND, "E-600005", "_root");
}

#[tokio::test]
async fn a_cost_is_entered_listed_and_deleted_with_its_audit() {
    let (mut f, owner) = shop().await;

    let reply = f
        .post(EXPENSES, &owner, &rent(101, Some(1), "2026-12-01"))
        .await;
    let stored = created(&reply);
    assert_eq!(stored["outletId"], id(1));
    assert_eq!(stored["businessDate"], "2026-12-01");
    assert_eq!(stored["kind"], "rent");
    assert_eq!(stored["amount"], 2_000_000);
    assert_eq!(stored["note"], Value::Null);
    let values = json!({
        "outletId": id(1),
        "businessDate": "2026-12-01",
        "kind": "rent",
        "amount": 2_000_000,
        "note": null,
    });
    assert_eq!(
        f.audit_values("expense.create").await,
        (None, Some(values.clone()))
    );
    assert_eq!(ok(&f.get(EXPENSES, &owner).await), &json!([stored]));

    ok(&f.delete(&expense_path(101), &owner).await);
    assert_eq!(f.audit_values("expense.delete").await, (Some(values), None));
    assert_eq!(listed(&f, &owner, "").await, [""; 0]);
    not_found(&f.delete(&expense_path(101), &owner).await);
    assert_error(
        &f.delete(&format!("{EXPENSES}/101"), &owner).await,
        StatusCode::BAD_REQUEST,
        "E-100008",
        "expenseId",
    );
}

#[tokio::test]
async fn a_repeat_answers_the_stored_cost_and_other_values_are_refused() {
    let (mut f, owner) = shop().await;
    let body = rent(101, Some(1), "2026-12-01");
    let first = f.post(EXPENSES, &owner, &body).await;
    let stored = created(&first);

    assert_eq!(ok(&f.post(EXPENSES, &owner, &body).await), stored);
    let mut other = body.clone();
    other["amount"] = json!(2_500_000);
    assert_error(
        &f.post(EXPENSES, &owner, &other).await,
        StatusCode::CONFLICT,
        "E-100009",
        "_root",
    );
    assert_eq!(f.count("expense").await, 1);
    assert_eq!(f.audit_entries("expense.create").await, 1);
}

#[tokio::test]
async fn a_cost_of_the_whole_business_needs_a_user_of_all_outlets() {
    let (mut f, owner) = shop().await;
    let manager = f.add_staff(MANAGER_EMAIL, "Manager", &[&id(1)]).await;
    created(
        &f.post(EXPENSES, &owner, &rent(101, None, "2026-12-01"))
            .await,
    );

    for outlet in [None, Some(2)] {
        out_of_scope(
            &f.post(EXPENSES, &manager, &rent(102, outlet, "2026-12-01"))
                .await,
        );
    }
    created(
        &f.post(EXPENSES, &manager, &rent(103, Some(1), "2026-12-02"))
            .await,
    );
    assert_eq!(listed(&f, &manager, "").await, [id(103)]);
    assert_eq!(listed(&f, &owner, "").await, [id(103), id(101)]);
    out_of_scope(
        &f.get(&format!("{EXPENSES}?outletId={}", id(2)), &manager)
            .await,
    );
    not_found(&f.delete(&expense_path(101), &manager).await);
    assert_eq!(f.count("expense").await, 2);
}

#[tokio::test]
async fn a_bad_cost_is_refused_and_names_the_field() {
    let (mut f, owner) = shop().await;
    let good = rent(101, Some(1), "2026-12-01");
    let with = |key: &str, value: Value| {
        let mut body = good.clone();
        body[key] = value;
        body
    };
    let mut no_outlet = good.clone();
    no_outlet.as_object_mut().unwrap().remove("outletId");

    for (body, field) in [
        (no_outlet, "_root"),
        (with("businessDate", json!("2026-02-30")), "businessDate"),
        (with("amount", json!(0)), "amount"),
        (with("amount", json!(10_000_000_000_001_i64)), "amount"),
        (with("kind", json!("other")), "note"),
        (with("note", json!("a".repeat(201))), "note"),
    ] {
        assert_error(
            &f.post(EXPENSES, &owner, &body).await,
            StatusCode::BAD_REQUEST,
            "E-100005",
            field,
        );
    }
    assert_eq!(f.count("expense").await, 0);

    // The ends of what a cost may be.
    let mut largest = with("amount", json!(10_000_000_000_000_i64));
    largest["kind"] = json!("other");
    largest["note"] = json!("a".repeat(200));
    largest["businessDate"] = json!("2028-02-29");
    assert_eq!(
        created(&f.post(EXPENSES, &owner, &largest).await)["businessDate"],
        "2028-02-29"
    );
}

#[tokio::test]
async fn an_archived_outlet_still_takes_a_cost() {
    let (f, owner) = shop().await;
    ok(&f.post(&archive_path(2), &owner, &json!({})).await);
    created(
        &f.post(EXPENSES, &owner, &rent(101, Some(2), "2026-12-01"))
            .await,
    );
}

#[tokio::test]
async fn a_role_without_the_permission_and_a_bearer_token_are_refused() {
    let (mut f, _owner) = shop().await;
    let cashier = f.add_staff(CASHIER_EMAIL, "Cashier", &[]).await;
    denied(&f.get(EXPENSES, &cashier).await);
    denied(
        &f.post(EXPENSES, &cashier, &rent(101, Some(1), "2026-12-01"))
            .await,
    );
    denied(&f.delete(&expense_path(101), &cashier).await);

    let app = f.sign_in_app(EMAIL).await;
    for (method, path) in [
        (Method::GET, EXPENSES.to_owned()),
        (Method::POST, EXPENSES.to_owned()),
        (Method::DELETE, expense_path(101)),
    ] {
        assert_not_signed_in(&send(&f.app, bearer(method, &path, &app.access)).await);
    }
}

#[tokio::test]
async fn a_read_only_tenant_lists_its_costs_and_changes_none() {
    let (mut f, owner) = shop().await;
    created(
        &f.post(EXPENSES, &owner, &rent(101, None, "2026-12-01"))
            .await,
    );
    f.run("update subscription set trial_ends_at = now() - interval '8 days'")
        .await;

    assert_eq!(listed(&f, &owner, "").await, [id(101)]);
    for reply in [
        f.post(EXPENSES, &owner, &rent(102, None, "2026-12-01"))
            .await,
        f.delete(&expense_path(101), &owner).await,
    ] {
        assert_error(&reply, StatusCode::FORBIDDEN, "E-100010", "_root");
    }
    assert_eq!(f.count("expense").await, 1);
}

#[tokio::test]
async fn the_list_filters_by_date_and_outlet_and_pages() {
    let (f, owner) = shop().await;
    for (number, outlet, date) in [
        (101, Some(1), "2026-11-30"),
        (102, Some(2), "2026-12-01"),
        (103, None, "2026-12-31"),
        (104, Some(1), "2026-12-31"),
    ] {
        created(&f.post(EXPENSES, &owner, &rent(number, outlet, date)).await);
    }

    // The newest date first, and `id` within one date.
    assert_eq!(
        listed(&f, &owner, "").await,
        [id(103), id(104), id(102), id(101)]
    );
    assert_eq!(
        listed(&f, &owner, "?sort=businessDate").await,
        [id(101), id(102), id(103), id(104)]
    );
    assert_eq!(
        listed(
            &f,
            &owner,
            "?businessDateFrom=2026-12-01&businessDateTo=2026-12-01"
        )
        .await,
        [id(102)]
    );
    assert_eq!(
        listed(&f, &owner, &format!("?outletId={}", id(1))).await,
        [id(104), id(101)]
    );
    let second = f
        .get(&format!("{EXPENSES}?page=2&pageSize=3"), &owner)
        .await;
    assert_eq!(column(ok(&second), "id"), [id(101)]);
    assert_eq!(
        second.body["meta"],
        json!({"page": 2, "pageSize": 3, "total": 4})
    );

    for (query, field) in [
        ("businessDateFrom=2026-02-30", "businessDateFrom"),
        ("businessDateTo=today", "businessDateTo"),
        (
            "businessDateFrom=2026-12-02&businessDateTo=2026-12-01",
            "businessDateFrom",
        ),
        ("sort=amount", "sort"),
    ] {
        assert_error(
            &f.get(&format!("{EXPENSES}?{query}"), &owner).await,
            StatusCode::BAD_REQUEST,
            "E-100008",
            field,
        );
    }
    out_of_scope(
        &f.get(&format!("{EXPENSES}?outletId={}", id(9)), &owner)
            .await,
    );
}
