// The subscription, the plan and the invoices of `docs/contract/billing.md`, and the job that
// issues them. The job runs with a clock the test gives it, so a test says which instant it is.
// The prices and the bank account are made up (`tests/common/mod.rs`).

use std::time::Duration;

use axum::http::{Method, StatusCode};
use lumio_api::db::{TenantTx, entity::subscription};
use lumio_api::{JobOutcome, PlanPrices, Runner, sync_invoices};
use sea_orm::{
    EntityTrait,
    prelude::{TimeDateTimeWithTimeZone, Uuid},
};
use serde_json::{Value, json};

mod common;
use common::{
    BANK_ACCOUNT_HOLDER, BANK_ACCOUNT_NUMBER, BANK_NAME, EMAIL, PLAN_MONTHLY_PER_OUTLET,
    PLAN_YEARLY_PER_OUTLET, SignedIn, assert_error, assert_not_signed_in, bearer, billing, denied,
    device::{KEY_A, Till},
    fixture::{Fixture, column, id, ok},
    invalid_query, request, send, sign_up,
};

const SUBSCRIPTION: &str = "/api/subscription";
const PLAN: &str = "/api/billing/plan";
const INVOICES: &str = "/api/invoices";
const MANAGER_EMAIL: &str = "dewi@warungsiti.example";
const OTHER_EMAIL: &str = "budi@kopibudi.example";
const DAY: Duration = Duration::from_secs(86_400);
const WINDOW: Duration = Duration::from_secs(14 * 86_400);

// A time as the API writes it: in UTC, with milliseconds.
fn time_sql(expression: &str) -> String {
    format!(r#"to_char(({expression}) at time zone 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.MS"Z"')"#)
}

fn prices() -> PlanPrices {
    billing().prices
}

fn invoice_path(invoice: &str) -> String {
    format!("{INVOICES}/{invoice}")
}

struct Shop {
    f: Fixture,
    owner: SignedIn,
}

impl Shop {
    // A business with `outlets` outlets, signed in as its owner.
    async fn start(outlets: u32) -> Self {
        let mut f = Fixture::signed_up().await;
        // Whole seconds, so a clock of a test can name the instant to the millisecond.
        f.run("update subscription set trial_ends_at = date_trunc('second', trial_ends_at)")
            .await;
        let owner = f.sign_in(EMAIL).await;
        for number in 1..=outlets {
            f.add_outlet(&owner, number, &format!("Outlet {number}"))
                .await;
        }
        Self { f, owner }
    }

    // The start of the next period: the end of the trial, while nothing is paid.
    async fn start_of_next(&mut self) -> TimeDateTimeWithTimeZone {
        let tenant: Uuid = self.f.tenant().await.parse().unwrap();
        let tx = TenantTx::begin(&self.f.db.database(), tenant)
            .await
            .unwrap();
        let row = subscription::Entity::find()
            .one(&tx)
            .await
            .unwrap()
            .unwrap();
        row.current_period_end
            .map_or(row.trial_ends_at, |end| row.trial_ends_at.max(end))
    }

    // A time of the one row of `table`, as the API writes it.
    async fn time_of(&mut self, expression: &str, table: &str) -> String {
        self.f
            .scalar(&format!("select {} from {table}", time_sql(expression)))
            .await
    }

    async fn sync(&self, now: TimeDateTimeWithTimeZone) -> i64 {
        self.sync_with(prices(), now).await
    }

    async fn sync_with(&self, prices: PlanPrices, now: TimeDateTimeWithTimeZone) -> i64 {
        sync_invoices(&self.f.db.database(), prices, now)
            .await
            .unwrap()
    }

    async fn get(&self, path: &str) -> Value {
        ok(&self.f.get(path, &self.owner).await).clone()
    }

    async fn invoices(&self) -> Value {
        self.get(INVOICES).await
    }

    async fn patch_interval(&self, interval: &str) -> common::Reply {
        self.f
            .patch(
                SUBSCRIPTION,
                &self.owner,
                &json!({"billingInterval": interval}),
            )
            .await
    }

    // Fields of the one invoice of the tenant, as the database holds them.
    async fn invoice_row(&mut self, column: &str) -> String {
        self.f
            .scalar(&format!("select {column}::text from invoice"))
            .await
    }
}

#[tokio::test]
async fn the_invoice_is_issued_14_days_before_the_period_starts_and_not_a_second_sooner() {
    let mut shop = Shop::start(3).await;
    let start = shop.start_of_next().await;

    assert_eq!(shop.sync(start - WINDOW - Duration::from_secs(1)).await, 0);
    assert_eq!(shop.f.count("invoice").await, 0);

    assert_eq!(shop.sync(start - WINDOW).await, 1);
    let invoices = shop.invoices().await;
    let invoice = &invoices[0];
    assert_eq!(invoices.as_array().unwrap().len(), 1);
    assert_eq!(invoice["number"], "INV-100001");
    assert_eq!(invoice["status"], "open");
    assert_eq!(invoice["billingInterval"], "monthly");
    assert_eq!(
        invoice["periodStart"],
        shop.time_of("trial_ends_at", "subscription").await
    );
    assert_eq!(
        invoice["periodEnd"],
        shop.time_of(
            "trial_ends_at at time zone 'UTC' + interval '1 month'",
            "subscription",
        )
        .await
    );
    assert_eq!(invoice["dueAt"], invoice["periodStart"]);
    assert_eq!(invoice["paidAt"], Value::Null);
    assert_eq!(invoice["paymentReference"], Value::Null);
    assert_eq!(
        invoice["buyerName"],
        shop.f.scalar::<String>("select name from tenant").await
    );
    assert_eq!(
        invoice["lines"],
        json!([{
            "kind": "outlet_period",
            "description": "3 outlets, monthly",
            "quantity": 3,
            "unitAmount": PLAN_MONTHLY_PER_OUTLET,
            "amount": 3 * PLAN_MONTHLY_PER_OUTLET,
            "coveredFrom": null,
            "coveredTo": null,
        }])
    );
    assert_eq!(invoice["subtotal"], 3 * PLAN_MONTHLY_PER_OUTLET);
    assert_eq!(invoice["total"], 3 * PLAN_MONTHLY_PER_OUTLET);
    assert_eq!(invoice["taxMode"], "none");
    assert_eq!(invoice["taxRatePercent"], Value::Null);
    assert_eq!(invoice["taxBase"], Value::Null);
    assert_eq!(invoice["taxAmount"], 0);
    assert_eq!(invoice["buyerTaxId"], Value::Null);
    // The audit log records what people do. The job is not a person.
    assert_eq!(shop.f.audit_entries("subscription.update").await, 0);
}

#[tokio::test]
async fn a_second_run_changes_nothing() {
    let mut shop = Shop::start(2).await;
    let start = shop.start_of_next().await;
    assert_eq!(shop.sync(start - WINDOW).await, 1);
    let before: (String, String, String) = (
        shop.invoice_row("number").await,
        shop.invoice_row("updated_at").await,
        shop.f
            .scalar("select string_agg(xmin::text || quantity, ',') from invoice_line")
            .await,
    );

    for now in [start - WINDOW, start - DAY, start + DAY] {
        assert_eq!(shop.sync(now).await, 0, "{now}");
    }

    let after: (String, String, String) = (
        shop.invoice_row("number").await,
        shop.invoice_row("updated_at").await,
        shop.f
            .scalar("select string_agg(xmin::text || quantity, ',') from invoice_line")
            .await,
    );
    assert_eq!(before, after);
    assert_eq!(shop.f.count("invoice").await, 1);
}

#[tokio::test]
async fn a_tenant_with_no_active_outlet_gets_no_invoice() {
    let mut shop = Shop::start(0).await;
    let start = shop.start_of_next().await;
    assert_eq!(shop.sync(start - WINDOW).await, 0);
    assert_eq!(shop.f.count("invoice").await, 0);

    shop.f.add_outlet(&shop.owner, 1, "Satu").await;
    shop.f
        .post(&common::fixture::archive_path(1), &shop.owner, &json!({}))
        .await;
    assert_eq!(shop.sync(start - WINDOW).await, 0);
    assert_eq!(shop.f.count("invoice").await, 0);
}

#[tokio::test]
async fn an_open_invoice_follows_the_outlets_until_the_period_starts() {
    let mut shop = Shop::start(2).await;
    let start = shop.start_of_next().await;
    assert_eq!(shop.sync(start - WINDOW).await, 1);
    let first = shop.invoices().await[0].clone();

    shop.f.add_outlet(&shop.owner, 3, "Tiga").await;
    assert_eq!(shop.sync(start - DAY * 7).await, 1);
    let after_add = shop.invoices().await[0].clone();
    assert_eq!(after_add["lines"][0]["quantity"], 3);
    assert_eq!(after_add["number"], first["number"]);
    assert_eq!(after_add["issuedAt"], first["issuedAt"]);
    assert_eq!(after_add["total"], 3 * PLAN_MONTHLY_PER_OUTLET);

    // An outlet archived before the period starts is not charged for it.
    let reply = shop
        .f
        .post(&common::fixture::archive_path(3), &shop.owner, &json!({}))
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert_eq!(shop.sync(start - DAY).await, 1);
    assert_eq!(shop.invoices().await[0]["lines"][0]["quantity"], 2);

    // One archived after the period started is still charged for it. The job no longer looks at
    // a tenant whose invoice is for a period that has begun.
    shop.f.add_outlet(&shop.owner, 4, "Empat").await;
    assert_eq!(shop.sync(start - DAY).await, 1);
    assert_eq!(shop.invoices().await[0]["lines"][0]["quantity"], 3);
    shop.f
        .run(&format!(
            "update outlet set archived_at = (select trial_ends_at + interval '1 day' from subscription)
             where id = '{}'",
            id(4)
        ))
        .await;
    assert_eq!(shop.sync(start + DAY * 2).await, 0);
    assert_eq!(shop.invoices().await[0]["lines"][0]["quantity"], 3);
}

#[tokio::test]
async fn choosing_yearly_amends_the_open_invoice_and_a_repeat_records_nothing() {
    let mut shop = Shop::start(2).await;
    let start = shop.start_of_next().await;
    shop.sync(start - WINDOW).await;
    let first = shop.invoices().await[0].clone();

    let reply = shop.patch_interval("yearly").await;
    let subscription = ok(&reply).clone();
    assert_eq!(subscription["billingInterval"], "yearly");
    assert_eq!(subscription["billableOutlets"], 2);

    let invoices = shop.invoices().await;
    let invoice = &invoices[0];
    assert_eq!(invoice["number"], first["number"]);
    assert_eq!(invoice["issuedAt"], first["issuedAt"]);
    assert_eq!(invoice["billingInterval"], "yearly");
    assert_eq!(invoice["lines"][0]["unitAmount"], PLAN_YEARLY_PER_OUTLET);
    assert_eq!(invoice["lines"][0]["description"], "2 outlets, yearly");
    assert_eq!(invoice["total"], 2 * PLAN_YEARLY_PER_OUTLET);
    let year = shop
        .time_of(
            "period_start at time zone 'UTC' + interval '1 year'",
            "invoice",
        )
        .await;
    assert_eq!(invoice["periodEnd"], year);

    assert_eq!(shop.f.audit_entries("subscription.update").await, 1);
    let (before, after) = shop.f.audit_values("subscription.update").await;
    assert_eq!(before, Some(json!({"billingInterval": null})));
    assert_eq!(after, Some(json!({"billingInterval": "yearly"})));
    let actor: String = shop
        .f
        .scalar("select actor_staff_id::text from audit_event where action = 'subscription.update'")
        .await;
    let owner: String = shop.f.scalar("select id::text from staff limit 1").await;
    assert_eq!(actor, owner);

    let again = shop.patch_interval("yearly").await;
    assert_eq!(ok(&again), &subscription);
    assert_eq!(shop.f.audit_entries("subscription.update").await, 1);
    assert_eq!(shop.invoices().await[0], *invoice);

    // Back to monthly: the unit price of that interval, and the same number.
    shop.patch_interval("monthly").await;
    let back = shop.invoices().await[0].clone();
    assert_eq!(back["number"], first["number"]);
    assert_eq!(back["lines"][0]["unitAmount"], PLAN_MONTHLY_PER_OUTLET);
    assert_eq!(back["periodEnd"], first["periodEnd"]);
}

#[tokio::test]
async fn choosing_the_interval_outside_the_window_issues_nothing_until_the_job_runs() {
    let mut shop = Shop::start(1).await;
    let reply = shop.patch_interval("yearly").await;
    assert_eq!(ok(&reply)["billingInterval"], "yearly");
    assert_eq!(shop.f.count("invoice").await, 0);

    let start = shop.start_of_next().await;
    assert_eq!(shop.sync(start - WINDOW).await, 1);
    let invoice = shop.invoices().await[0].clone();
    assert_eq!(invoice["billingInterval"], "yearly");
    assert_eq!(invoice["lines"][0]["unitAmount"], PLAN_YEARLY_PER_OUTLET);
}

#[tokio::test]
async fn choosing_the_interval_inside_the_window_issues_the_invoice_with_the_call() {
    let mut shop = Shop::start(1).await;
    // The trial ends in 10 days, which is inside the 14.
    shop.f
        .run("update subscription set trial_ends_at = now() + interval '10 days'")
        .await;
    assert_eq!(
        ok(&shop.patch_interval("yearly").await)["billingInterval"],
        "yearly"
    );
    let invoices = shop.invoices().await;
    assert_eq!(invoices.as_array().unwrap().len(), 1);
    assert_eq!(invoices[0]["billingInterval"], "yearly");
}

#[tokio::test]
async fn a_new_price_does_not_re_price_an_open_invoice_unless_the_interval_changes() {
    let mut shop = Shop::start(2).await;
    let start = shop.start_of_next().await;
    shop.sync(start - WINDOW).await;
    let dearer = PlanPrices::new(30_000, 300_000).unwrap();

    // Another outlet changes the quantity and keeps the unit price the invoice was issued with.
    shop.f.add_outlet(&shop.owner, 3, "Tiga").await;
    assert_eq!(shop.sync_with(dearer, start - DAY * 7).await, 1);
    let invoice = shop.invoices().await[0].clone();
    assert_eq!(invoice["lines"][0]["quantity"], 3);
    assert_eq!(invoice["lines"][0]["unitAmount"], PLAN_MONTHLY_PER_OUTLET);
    assert_eq!(shop.sync_with(dearer, start - DAY * 6).await, 0);
}

#[tokio::test]
async fn a_tenant_in_read_only_reads_and_chooses_its_interval() {
    let mut shop = Shop::start(1).await;
    shop.f
        .run("update subscription set trial_ends_at = now() - interval '40 days'")
        .await;
    let status = ok(&shop.f.get("/api/subscription/status", &shop.owner).await).clone();
    assert_eq!(status["state"], "read_only");

    let subscription = shop.get(SUBSCRIPTION).await;
    assert_eq!(subscription["status"], status);
    assert_eq!(subscription["graceEndsAt"], Value::Null);
    shop.get(PLAN).await;
    shop.get(INVOICES).await;
    let reply = shop.patch_interval("yearly").await;
    assert_eq!(ok(&reply)["billingInterval"], "yearly");
    // A write that is not billing is still refused.
    let refused = shop
        .f
        .post(
            "/api/outlets",
            &shop.owner,
            &json!({"id": id(9), "name": "Sembilan", "timeZone": "Asia/Jakarta"}),
        )
        .await;
    assert_error(&refused, StatusCode::FORBIDDEN, "E-100010", "_root");
}

#[tokio::test]
async fn getsubscription_agrees_with_the_status_at_every_state() {
    let mut shop = Shop::start(2).await;
    for (set, state, grace) in [
        ("trial_ends_at = now() + interval '5 days'", "trial", false),
        (
            "trial_ends_at = now() - interval '60 days',
             current_period_start = now() - interval '20 days',
             current_period_end = now() + interval '10 days'",
            "active",
            false,
        ),
        (
            "current_period_start = now() - interval '33 days',
             current_period_end = now() - interval '3 days'",
            "grace",
            true,
        ),
        (
            "current_period_start = now() - interval '60 days',
             current_period_end = now() - interval '30 days'",
            "read_only",
            false,
        ),
    ] {
        // The period columns go together, so a statement sets both or neither.
        shop.f
            .run("update subscription set current_period_start = null, current_period_end = null")
            .await;
        shop.f.run(&format!("update subscription set {set}")).await;
        let status = ok(&shop.f.get("/api/subscription/status", &shop.owner).await).clone();
        let subscription = shop.get(SUBSCRIPTION).await;
        assert_eq!(status["state"], state);
        assert_eq!(subscription["status"], status);
        assert_eq!(subscription["graceEndsAt"].is_string(), grace, "{state}");
        if grace {
            assert_eq!(subscription["graceEndsAt"], status["stateEndsAt"]);
        }
        assert_eq!(subscription["billableOutlets"], 2);
    }
}

#[tokio::test]
async fn billing_is_for_the_web_back_office_and_for_roles_that_hold_the_permission() {
    let mut shop = Shop::start(1).await;
    let start = shop.start_of_next().await;
    shop.sync(start - WINDOW).await;
    let invoice = shop.invoices().await[0]["id"].as_str().unwrap().to_owned();
    let invoice_url = invoice_path(&invoice);
    let paths = [
        (Method::GET, SUBSCRIPTION.to_owned()),
        (Method::PATCH, SUBSCRIPTION.to_owned()),
        (Method::GET, PLAN.to_owned()),
        (Method::GET, INVOICES.to_owned()),
        (Method::GET, invoice_url),
    ];

    // An owner-app token is signed in, and still told that billing is for the web.
    let app = shop.f.sign_in_app(EMAIL).await;
    for (method, path) in &paths {
        let reply = send(&shop.f.app, bearer(method.clone(), path, &app.access)).await;
        assert_error(&reply, StatusCode::FORBIDDEN, "E-120001", "_root");
    }

    // So is the access token of a till.
    let till: Till = shop.f.till(&shop.owner, 1, &KEY_A).await;
    for (method, path) in &paths {
        let reply = send(&shop.f.app, bearer(method.clone(), path, &till.access)).await;
        assert_error(&reply, StatusCode::FORBIDDEN, "E-120001", "_root");
    }

    // A manager works in the back office and holds neither billing permission.
    let manager = shop.f.add_staff(MANAGER_EMAIL, "Manager", &[]).await;
    for (method, path) in &paths {
        let reply = shop
            .f
            .call(
                method.clone(),
                path,
                &manager,
                (*method == Method::PATCH)
                    .then(|| json!({"billingInterval": "yearly"}))
                    .as_ref(),
            )
            .await;
        denied(&reply);
    }
    let cashier = shop
        .f
        .add_staff("agus@warungsiti.example", "Cashier", &[])
        .await;
    denied(&shop.f.get(SUBSCRIPTION, &cashier).await);

    // The owner without the CSRF token, or without a session.
    let reply = send(
        &shop.f.app,
        request(Method::PATCH, SUBSCRIPTION, Some(&shop.owner.cookie), None),
    )
    .await;
    assert_error(&reply, StatusCode::FORBIDDEN, "E-110007", "_root");
    for (method, path) in &paths {
        let reply = send(&shop.f.app, request(method.clone(), path, None, None)).await;
        assert_not_signed_in(&reply);
    }
    assert_eq!(shop.f.audit_entries("subscription.update").await, 0);
}

#[tokio::test]
async fn a_tenant_sees_only_its_own_invoices() {
    let mut shop = Shop::start(1).await;
    let start = shop.start_of_next().await;
    shop.sync(start - WINDOW).await;
    let mine = shop.invoices().await[0]["id"].as_str().unwrap().to_owned();

    sign_up(&shop.f.app, &mut shop.f.inbox, OTHER_EMAIL).await;
    let other = shop.f.sign_in(OTHER_EMAIL).await;
    let theirs = ok(&shop.f.get(INVOICES, &other).await).clone();
    assert_eq!(theirs, json!([]));
    let reply = shop.f.get(&invoice_path(&mine), &other).await;
    assert_error(&reply, StatusCode::NOT_FOUND, "E-120002", "_root");
    let unknown = shop
        .f
        .get(
            &invoice_path("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b9d99"),
            &shop.owner,
        )
        .await;
    assert_error(&unknown, StatusCode::NOT_FOUND, "E-120002", "_root");
    let malformed = shop.f.get(&invoice_path("not-an-id"), &shop.owner).await;
    assert_eq!(
        malformed.status,
        StatusCode::BAD_REQUEST,
        "{}",
        malformed.body
    );
}

#[tokio::test]
async fn invoices_list_by_status_sort_and_page() {
    let mut shop = Shop::start(1).await;
    let start = shop.start_of_next().await;
    shop.sync(start - WINDOW).await;
    // Two more periods, as a later issue would leave them: the first two are paid.
    shop.f
        .run(
            "update invoice set status = 'paid', paid_at = now(), payment_reference = 'TRF-1';
             insert into invoice (tenant_id, billing_interval, period_start, period_end, issued_at,
                                  due_at, buyer_name)
             select tenant_id, 'monthly', period_end, period_end + interval '1 month',
                    issued_at + interval '1 day', period_end, buyer_name from invoice;
             insert into invoice_line (tenant_id, invoice_id, position, kind, description, quantity, unit_amount)
             select tenant_id, id, 1, 'outlet_period', '1 outlet, monthly', 1, 10000
             from invoice where status = 'open'",
        )
        .await;

    let newest = shop
        .f
        .get(&format!("{INVOICES}?sort=-issuedAt"), &shop.owner)
        .await;
    let oldest = shop
        .f
        .get(&format!("{INVOICES}?sort=issuedAt"), &shop.owner)
        .await;
    let numbers = |reply: &common::Reply| {
        column(&reply.body["result"], "number")
            .into_iter()
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    assert_eq!(numbers(&newest), ["INV-100002", "INV-100001"]);
    assert_eq!(numbers(&oldest), ["INV-100001", "INV-100002"]);
    assert_eq!(
        numbers(&shop.f.get(INVOICES, &shop.owner).await),
        numbers(&newest)
    );
    assert_eq!(
        newest.body["meta"],
        json!({"page": 1, "pageSize": 50, "total": 2})
    );

    let paid = shop
        .f
        .get(&format!("{INVOICES}?status=paid"), &shop.owner)
        .await;
    assert_eq!(numbers(&paid), ["INV-100001"]);
    assert_eq!(paid.body["meta"]["total"], 1);
    let open = shop
        .f
        .get(&format!("{INVOICES}?status=open"), &shop.owner)
        .await;
    assert_eq!(numbers(&open), ["INV-100002"]);
    let second = shop
        .f
        .get(&format!("{INVOICES}?pageSize=1&page=2"), &shop.owner)
        .await;
    assert_eq!(numbers(&second), ["INV-100001"]);
    assert_eq!(
        second.body["meta"],
        json!({"page": 2, "pageSize": 1, "total": 2})
    );

    for query in [
        "sort=number",
        "sort=-",
        "status=late",
        "pageSize=0",
        "page=0",
        "sort=issuedAt,issuedAt",
    ] {
        invalid_query(
            &shop
                .f
                .get(&format!("{INVOICES}?{query}"), &shop.owner)
                .await,
        );
    }
}

#[tokio::test]
async fn an_open_invoice_carries_the_bank_details_and_a_paid_one_does_not() {
    let mut shop = Shop::start(1).await;
    let start = shop.start_of_next().await;
    shop.sync(start - WINDOW).await;
    let id = shop.invoices().await[0]["id"].as_str().unwrap().to_owned();

    let open = shop.get(&invoice_path(&id)).await;
    assert_eq!(
        open["transfer"],
        json!({
            "bankName": BANK_NAME,
            "accountNumber": BANK_ACCOUNT_NUMBER,
            "accountHolder": BANK_ACCOUNT_HOLDER,
            "reference": "INV-100001",
        })
    );
    assert_eq!(shop.invoices().await[0]["transfer"], open["transfer"]);

    shop.f
        .run("update invoice set status = 'paid', paid_at = now(), payment_reference = 'TRF-0001'")
        .await;
    let paid = shop.get(&invoice_path(&id)).await;
    assert_eq!(paid["status"], "paid");
    assert_eq!(paid["transfer"], Value::Null);
    assert_eq!(paid["paymentReference"], "TRF-0001");
    assert!(paid["paidAt"].is_string());
}

#[tokio::test]
async fn the_plan_shows_the_configured_prices() {
    let shop = Shop::start(0).await;
    assert_eq!(
        shop.get(PLAN).await,
        json!({
            "monthlyPerOutlet": PLAN_MONTHLY_PER_OUTLET,
            "yearlyPerOutlet": PLAN_YEARLY_PER_OUTLET,
            "taxMode": "none",
            "taxRatePercent": null,
        })
    );
}

#[tokio::test]
async fn a_bad_interval_is_refused_and_changes_nothing() {
    let mut shop = Shop::start(1).await;
    for body in [
        json!({"billingInterval": "weekly"}),
        json!({"billingInterval": null}),
        json!({}),
        json!({"billingInterval": 1}),
    ] {
        let reply = shop.f.patch(SUBSCRIPTION, &shop.owner, &body).await;
        assert_eq!(
            reply.status,
            StatusCode::BAD_REQUEST,
            "{body}: {}",
            reply.body
        );
        assert_eq!(reply.body["errors"][0]["code"], "E-100005");
    }
    let stored: Option<String> = shop
        .f
        .scalar("select billing_interval from subscription")
        .await;
    assert_eq!(stored, None);
    assert_eq!(shop.f.audit_entries("subscription.update").await, 0);
}

#[tokio::test]
async fn the_runner_issues_invoices_with_the_process_clock() {
    let mut shop = Shop::start(1).await;
    // The trial ends in 10 days, so the invoice is due now.
    shop.f
        .run("update subscription set trial_ends_at = now() + interval '10 days'")
        .await;
    let mut runner = Runner::new(shop.f.db.database(), Vec::new()).with_billing(prices());
    let reports = runner.run_once().await;
    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0].name, "sync_invoices");
    assert!(matches!(reports[0].outcome, JobOutcome::Done { rows: 1 }));
    assert_eq!(shop.f.count("invoice").await, 1);
    let line_total: i64 = shop
        .f
        .scalar("select sum(quantity * unit_amount)::bigint from invoice_line")
        .await;
    assert_eq!(line_total, PLAN_MONTHLY_PER_OUTLET);
}

// A run just after the start still counts the outlets, as they were at the start, because the last
// run before it can be up to an hour old, or the job can have been down.
#[tokio::test]
async fn an_outlet_changed_between_the_last_run_and_the_start_is_counted_by_the_next_run() {
    let mut shop = Shop::start(2).await;
    let start = shop.start_of_next().await;
    assert_eq!(shop.sync(start - WINDOW).await, 1);

    shop.f
        .run(&format!(
            "update outlet set archived_at = (select trial_ends_at - interval '30 minutes' from subscription)
             where id = '{}'",
            id(2)
        ))
        .await;
    assert_eq!(shop.sync(start + Duration::from_secs(3600)).await, 1);
    assert_eq!(shop.invoices().await[0]["lines"][0]["quantity"], 1);

    shop.f.add_outlet(&shop.owner, 3, "Tiga").await;
    assert_eq!(shop.sync(start + Duration::from_secs(7200)).await, 1);
    assert_eq!(shop.invoices().await[0]["lines"][0]["quantity"], 2);

    // A day after the start the invoice is left alone.
    shop.f.add_outlet(&shop.owner, 4, "Empat").await;
    assert_eq!(shop.sync(start + DAY * 2).await, 0);
    assert_eq!(shop.invoices().await[0]["lines"][0]["quantity"], 2);
}

// Sign-up creates no outlet, so a tenant can add its first one after the trial has ended.
#[tokio::test]
async fn a_tenant_that_adds_its_first_outlet_after_the_start_is_still_invoiced() {
    let mut shop = Shop::start(0).await;
    let start = shop.start_of_next().await;
    assert_eq!(shop.sync(start + DAY).await, 0);
    assert_eq!(shop.f.count("invoice").await, 0);

    shop.f.add_outlet(&shop.owner, 1, "Satu").await;
    assert_eq!(shop.sync(start + DAY * 2).await, 1);
    let invoice = shop.invoices().await[0].clone();
    assert_eq!(invoice["lines"][0]["quantity"], 1);
    assert_eq!(
        invoice["periodStart"],
        shop.time_of("trial_ends_at", "subscription").await
    );

    // The count is of the outlets at the moment of the issue, so an outlet that comes later is not
    // on it. The interval change reads the invoice again after its period started.
    shop.f.add_outlet(&shop.owner, 2, "Dua").await;
    shop.f
        .run(&format!(
            "update outlet set created_at = (select trial_ends_at + interval '10 days' from subscription)
             where id = '{}'",
            id(2)
        ))
        .await;
    let reply = shop.patch_interval("yearly").await;
    assert_eq!(ok(&reply)["billingInterval"], "yearly");
    let amended = shop.invoices().await[0].clone();
    assert_eq!(amended["number"], invoice["number"]);
    assert_eq!(amended["periodStart"], invoice["periodStart"]);
    assert_eq!(
        amended["periodEnd"],
        shop.time_of(
            "trial_ends_at at time zone 'UTC' + interval '1 year'",
            "subscription"
        )
        .await
    );
    assert_eq!(amended["lines"][0]["quantity"], 1);
    assert_eq!(amended["lines"][0]["description"], "1 outlet, yearly");
}

#[tokio::test]
async fn a_late_run_issues_the_invoice_with_a_start_in_the_past() {
    let mut shop = Shop::start(2).await;
    let start = shop.start_of_next().await;
    assert_eq!(shop.sync(start + DAY * 3).await, 1);
    let invoice = shop.invoices().await[0].clone();
    assert_eq!(
        invoice["periodStart"],
        shop.time_of("trial_ends_at", "subscription").await
    );
    assert_eq!(invoice["dueAt"], invoice["periodStart"]);
    assert_eq!(invoice["lines"][0]["quantity"], 2);
    assert_eq!(shop.sync(start + DAY * 4).await, 0);
    assert_eq!(shop.f.count("invoice").await, 1);
}

#[tokio::test]
async fn an_interval_change_applies_to_the_open_invoice_of_a_tenant_with_no_outlet_left() {
    let mut shop = Shop::start(2).await;
    let start = shop.start_of_next().await;
    shop.sync(start - WINDOW).await;
    for number in [1, 2] {
        shop.f
            .post(
                &common::fixture::archive_path(number),
                &shop.owner,
                &json!({}),
            )
            .await;
    }
    // The job leaves the invoice as it is, which is what D11 settles.
    assert_eq!(shop.sync(start - DAY).await, 0);

    assert_eq!(
        ok(&shop.patch_interval("yearly").await)["billableOutlets"],
        0
    );
    let invoice = shop.invoices().await[0].clone();
    assert_eq!(invoice["billingInterval"], "yearly");
    assert_eq!(invoice["lines"][0]["quantity"], 2);
    assert_eq!(invoice["lines"][0]["unitAmount"], PLAN_YEARLY_PER_OUTLET);
}
