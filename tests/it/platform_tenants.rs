// The shops on the console (`docs/contract/platform.md`): finding one, the state it is in, and how
// little of it Lumio staff see. The role of the caller holds no permission unless a test says
// otherwise, because both reads ask for none.

use std::{collections::BTreeSet, iter::once};

use axum::http::{Method, StatusCode};
use lumio_api::sync_invoices;
use serde_json::{Value, json};

use crate::common::{
    BUSINESS, EMAIL, Reply, SUBSCRIPTION_STATUS, SignedIn, assert_error, billing,
    fixture::{Fixture, ITEMS, archive_path, column, created, id, item, ok},
    platform::{Platform, Staff},
    request, run, scalar, send, sign_up,
    sync::{COFFEE, bill, cash_and_qris, statuses, till_shop},
    until_waiting,
};

const TENANTS: &str = "/platform/tenants";
const OTHER_EMAIL: &str = "budi@kopibudi.example";
const OTHER_BUSINESS: &str = "Kopi Budi";

// The console, with the member of the staff who reads it.
struct Desk {
    p: Platform,
    staff: Staff,
}

impl Desk {
    async fn open(f: Fixture) -> Self {
        let mut p = Platform::on(f.db).await;
        let staff = p.staff(&[]).await;
        Self { p, staff }
    }

    async fn get(&self, path: &str) -> Reply {
        send(&self.p.app, self.staff.get(path)).await
    }

    // The names of the shops that the list holds, in its order.
    async fn list(&self, query: &str) -> Vec<String> {
        let reply = self.get(&format!("{TENANTS}?{query}")).await;
        let names = column(ok(&reply), "name");
        names.into_iter().map(str::to_owned).collect()
    }

    // The shop as the list of all shops shows it.
    async fn row(&self, tenant: &str) -> Value {
        let reply = self.get(TENANTS).await;
        let rows = ok(&reply).as_array().unwrap();
        rows.iter().find(|row| row["id"] == tenant).unwrap().clone()
    }

    async fn detail(&self, tenant: &str) -> Value {
        ok(&self.get(&format!("{TENANTS}/{tenant}")).await).clone()
    }

    // Sends the request while a transaction holds the table of the shops, which deletes the shop
    // and commits once the request waits.
    async fn get_during_deletion(&mut self, path: &str, tenant: &str) -> Reply {
        let mut held = self.p.db.connect("postgres").await;
        run(&mut held, "begin; lock table tenant").await;
        let superuser = &mut self.p.superuser;
        let delete = async {
            until_waiting(superuser, 1).await;
            let sql = format!("select identity_delete_tenant('{tenant}')");
            assert!(scalar::<bool>(&mut held, &sql).await);
            run(&mut held, "commit").await;
        };
        let (reply, ()) = tokio::join!(send(&self.p.app, self.staff.get(path)), delete);
        reply
    }
}

// Two shops with one outlet each, and the owner of the first.
async fn two_shops() -> (Fixture, SignedIn) {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 1, "Pusat").await;
    add_shop(&mut f, OTHER_EMAIL, OTHER_BUSINESS).await;
    let other = f.sign_in(OTHER_EMAIL).await;
    f.add_outlet(&other, 11, "Pusat").await;
    (f, owner)
}

// Signs another shop up and gives it the name, because each sign-up here takes the same one.
async fn add_shop(f: &mut Fixture, email: &str, name: &str) {
    sign_up(&f.app, &mut f.inbox, email).await;
    f.run(&format!(
        "update tenant set name = '{name}'
         where id = (select tenant_id from account where email = '{email}')"
    ))
    .await;
}

// Lets the job issue the invoice of every shop, which it does from 14 days before a trial ends.
async fn issue_invoices(f: &mut Fixture) {
    f.run(
        "update subscription set trial_ends_at = date_trunc('second', now()) + interval '10 days'",
    )
    .await;
    let now = f.scalar("select now()").await;
    sync_invoices(&f.db.database(), billing().prices, now)
        .await
        .unwrap();
}

#[tokio::test]
async fn a_shop_is_found_by_a_part_of_its_name_or_of_an_invoice_number() {
    let (mut f, _) = two_shops().await;
    issue_invoices(&mut f).await;
    let number: String = f
        .scalar(&format!(
            "select i.number from invoice i join account a on a.tenant_id = i.tenant_id
             where a.email = '{OTHER_EMAIL}'"
        ))
        .await;
    let desk = Desk::open(f).await;

    for (search, found) in [
        ("BU%20SITI", vec![BUSINESS]),
        (&number[1..].to_lowercase(), vec![OTHER_BUSINESS]),
        // The characters, and not a pattern that every shop matches.
        ("%25", vec![]),
        ("_", vec![]),
        ("", vec![OTHER_BUSINESS, BUSINESS]),
    ] {
        let query = format!("search={search}");
        assert_eq!(desk.list(&query).await, found, "{query}");
    }
}

#[tokio::test]
async fn each_sort_and_each_page_holds_every_shop_once() {
    let mut f = Fixture::signed_up().await;
    // The name of the first shop in other letters, so the `id` decides between the two. The row of
    // the first one is written again, because the table would hold the two in that order anyway.
    let twin = &BUSINESS.to_lowercase();
    add_shop(&mut f, OTHER_EMAIL, OTHER_BUSINESS).await;
    add_shop(&mut f, "dewi@warungdewi.example", twin).await;
    f.run(&format!(
        "update tenant set name = name where name = '{BUSINESS}'"
    ))
    .await;
    let desk = Desk::open(f).await;

    for (query, shops) in [
        ("", [OTHER_BUSINESS, BUSINESS, twin]),
        ("sort=-name", [BUSINESS, twin, OTHER_BUSINESS]),
        ("sort=createdAt", [BUSINESS, OTHER_BUSINESS, twin]),
        ("sort=-createdAt", [twin, OTHER_BUSINESS, BUSINESS]),
    ] {
        assert_eq!(desk.list(query).await, shops, "{query}");
    }
    assert_eq!(desk.list("pageSize=2").await, [OTHER_BUSINESS, BUSINESS]);
    let last = desk.get(&format!("{TENANTS}?pageSize=2&page=2")).await;
    assert_eq!(column(ok(&last), "name"), [twin]);
    assert_eq!(last.body["meta"]["total"], 3);
}

#[tokio::test]
async fn the_console_shows_the_state_that_the_shop_reads_itself_at_that_moment() {
    let (mut f, owner) = two_shops().await;
    let tenant = f.tenant().await;
    let mut desk = Desk::open(f).await;

    for (state, dates) in [
        (
            "trial",
            "created_at = now() - interval '20 days', trial_ends_at = now() + interval '10 days'",
        ),
        (
            "active",
            "created_at = now() - interval '80 days', trial_ends_at = now() - interval '50 days',
             current_period_start = now() - interval '20 days',
             current_period_end = now() + interval '11 days', billing_interval = 'monthly'",
        ),
        (
            "grace",
            "current_period_start = now() - interval '33 days',
             current_period_end = now() - interval '2 days'",
        ),
        (
            "read_only",
            "current_period_start = now() - interval '40 days',
             current_period_end = now() - interval '9 days'",
        ),
    ] {
        let sql = format!("update subscription set {dates} where tenant_id = '{tenant}'");
        run(&mut desk.p.superuser, &sql).await;
        let as_shop = |path| request(Method::GET, path, Some(&owner.cookie), None);
        let status = send(&desk.p.app, as_shop(SUBSCRIPTION_STATUS)).await;
        let subscription = send(&desk.p.app, as_shop("/subscription")).await;
        assert_eq!(ok(&status)["state"], state);

        let row = desk.row(&tenant).await;
        let detail = desk.detail(&tenant).await;

        assert_eq!(&row["subscriptionStatus"], ok(&status), "{state}");
        assert_eq!(&detail["subscription"], ok(&subscription), "{state}");
    }
}

#[tokio::test]
async fn an_archived_outlet_is_in_the_detail_and_not_in_the_count() {
    let (mut f, owner) = two_shops().await;
    f.add_outlet(&owner, 2, "Cabang").await;
    f.add_outlet(&owner, 3, "Bazar").await;
    ok(&f.post(&archive_path(3), &owner, &json!({})).await);
    let tenant = f.tenant().await;
    let desk = Desk::open(f).await;

    let detail = desk.detail(&tenant).await;

    assert_eq!(
        detail["outlets"],
        json!([
            {"id": id(2), "name": "Cabang", "isActive": true},
            {"id": id(1), "name": "Pusat", "isActive": true},
            {"id": id(3), "name": "Bazar", "isActive": false},
        ])
    );
    assert_eq!(detail["subscription"]["billableOutlets"], 2);
    assert_eq!(desk.row(&tenant).await["activeOutletCount"], 2);
}

#[tokio::test]
async fn the_only_staff_on_the_console_are_the_active_owners_with_an_account() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    // The helper names each profile as its email.
    let second = "rina@warungsiti.example";
    f.add_staff(second, "Owner", &[]).await;
    f.add_staff("dewi@warungsiti.example", "Manager", &[]).await;
    f.add_staff("agus@warungsiti.example", "Owner", &[]).await;
    let left: String = f
        .scalar("select id::text from staff where name = 'agus@warungsiti.example'")
        .await;
    let deactivate = format!("/staff/{left}/deactivate");
    ok(&f.post(&deactivate, &owner, &json!({})).await);
    let role = f.role_id("Owner").await;
    f.create_profile(&owner, 21, &role, &[]).await;
    add_shop(&mut f, OTHER_EMAIL, OTHER_BUSINESS).await;
    let tenant = f.tenant().await;
    let desk = Desk::open(f).await;

    assert_eq!(
        desk.detail(&tenant).await["owners"],
        json!([
            {"name": second, "email": second},
            {"name": BUSINESS, "email": EMAIL},
        ])
    );
}

#[tokio::test]
async fn a_deleted_shop_is_not_on_the_console() {
    let (mut f, _) = two_shops().await;
    issue_invoices(&mut f).await;
    let tenant = f.tenant().await;
    let mut desk = Desk::open(f).await;
    desk.detail(&tenant).await;

    // Due for deletion 12 months and 168 hours after the end of its trial.
    desk.p.db.lift_subscription_date_floor().await;
    let superuser = &mut desk.p.superuser;
    let lapse = format!(
        "update subscription set trial_ends_at = now() - interval '13 months'
         where tenant_id = '{tenant}'"
    );
    run(superuser, &lapse).await;
    let delete = format!("select identity_delete_tenant('{tenant}')");
    assert!(scalar::<bool>(superuser, &delete).await);
    let kept = format!("select number from invoice where tenant_id = '{tenant}'");
    let number: String = scalar(superuser, &kept).await;

    assert_eq!(desk.list("").await, [OTHER_BUSINESS]);
    assert!(desk.list(&format!("search={number}")).await.is_empty());
    let reply = desk.get(&format!("{TENANTS}/{tenant}")).await;
    assert_error(&reply, StatusCode::NOT_FOUND, "E-700011", "_root");
}

// The first statement of each read waits for the table, and the deletion commits before the next.
#[tokio::test]
async fn a_shop_deleted_during_a_read_is_in_the_whole_answer() {
    let (mut f, _) = two_shops().await;
    let tenant = f.tenant().await;
    let mut desk = Desk::open(f).await;
    desk.p.db.lift_subscription_date_floor().await;
    let lapse = "update subscription set trial_ends_at = now() - interval '13 months'";
    run(&mut desk.p.superuser, lapse).await;
    let other: String = scalar(
        &mut desk.p.superuser,
        &format!("select id::text from tenant where id <> '{tenant}'"),
    )
    .await;

    let detail = desk
        .get_during_deletion(&format!("{TENANTS}/{tenant}"), &tenant)
        .await;
    assert_eq!(column(&ok(&detail)["outlets"], "name"), ["Pusat"]);
    assert_eq!(column(&ok(&detail)["owners"], "email"), [EMAIL]);

    let list = desk.get_during_deletion(TENANTS, &other).await;
    assert_eq!(column(ok(&list), "name"), [OTHER_BUSINESS]);
    assert_eq!(list.body["meta"]["total"], 1);
}

// Every field of the value. One inside another is written as `status.state`.
fn fields(value: &Value) -> BTreeSet<String> {
    match value {
        Value::Object(object) => object
            .iter()
            .flat_map(|(name, inner)| {
                let inside = fields(inner).into_iter();
                once(name.clone()).chain(inside.map(move |field| format!("{name}.{field}")))
            })
            .collect(),
        Value::Array(items) => items.iter().flat_map(fields).collect(),
        _ => BTreeSet::new(),
    }
}

// The shop has a sale and an invoice, because an answer that leaks one of them looks right in a shop
// that has none.
#[tokio::test]
async fn no_role_sees_a_sale_or_an_amount_of_a_shop() {
    let (mut f, owner, till, ctx) = till_shop(&["Pusat"]).await;
    created(&f.post(ITEMS, &owner, &item(COFFEE, "Es kopi susu")).await);
    let (cash, _) = cash_and_qris(&mut f).await;
    let operations = [ctx.open(1, 1, 0), ctx.sale(2, bill(&ctx, &cash, 1, 1))];
    let pushed = f.push(&till, &operations, 0).await;
    assert_eq!(statuses(&pushed), ["applied", "applied"]);
    issue_invoices(&mut f).await;
    assert_eq!(f.count("invoice").await, 1);
    let tenant = f.tenant().await;
    let mut desk = Desk::open(f).await;

    let row = desk.row(&tenant).await;
    let detail = desk.detail(&tenant).await;

    assert_eq!(
        Vec::from_iter(fields(&row)),
        [
            "activeOutletCount",
            "createdAt",
            "id",
            "name",
            "subscriptionStatus",
            "subscriptionStatus.changedAt",
            "subscriptionStatus.sellingAllowed",
            "subscriptionStatus.state",
            "subscriptionStatus.stateEndsAt",
            "subscriptionStatus.suspendedAt",
        ]
    );
    assert_eq!(
        Vec::from_iter(fields(&detail)),
        [
            "createdAt",
            "graceEndsBefore",
            "id",
            "lastExtension",
            "name",
            "outlets",
            "outlets.id",
            "outlets.isActive",
            "outlets.name",
            "owners",
            "owners.email",
            "owners.name",
            "subscription",
            "subscription.billableOutlets",
            "subscription.billingInterval",
            "subscription.currentPeriodEnd",
            "subscription.currentPeriodStart",
            "subscription.deletionScheduledAt",
            "subscription.graceEndsAt",
            "subscription.status",
            "subscription.status.changedAt",
            "subscription.status.sellingAllowed",
            "subscription.status.state",
            "subscription.status.stateEndsAt",
            "subscription.status.suspendedAt",
            "subscription.trialEndsAt",
            "suspension",
        ]
    );
    // An Owner of the console holds every permission and gets the same answers.
    desk.staff = desk.p.owner().await;
    assert_eq!(desk.row(&tenant).await, row);
    assert_eq!(desk.detail(&tenant).await, detail);
}
