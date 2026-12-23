// The subscription, the plan and the invoices of `docs/contract/billing.md`, and the job that
// issues them. The job runs with a clock the test gives it, so a test says which instant it is.
// The prices and the bank account are made up (`tests/common/mod.rs`).

use std::time::Duration;

use axum::http::{Method, StatusCode};
use lumio_api::db::{
    TenantTx,
    entity::subscription,
    operator::{MarkInvoicePaid, mark_invoice_paid},
};
use lumio_api::{JobOutcome, PlanPrices, Runner, sync_invoices};
use sea_orm::{
    EntityTrait,
    prelude::{TimeDateTimeWithTimeZone, Uuid},
};
use serde_json::{Value, json};

use crate::common::{
    self, BANK_ACCOUNT_HOLDER, BANK_ACCOUNT_NUMBER, BANK_NAME, EMAIL, PLAN_MONTHLY_PER_OUTLET,
    PLAN_YEARLY_PER_OUTLET, SignedIn, assert_error, assert_not_signed_in, bearer, billing, denied,
    device::{KEY_A, Till},
    fixture::{Fixture, column, created, id, ok},
    invalid_query, request, send, sign_up,
};

const SUBSCRIPTION: &str = "/subscription";
const PLAN: &str = "/billing/plan";
const INVOICES: &str = "/invoices";
const MANAGER_EMAIL: &str = "dewi@warungsiti.example";
const OTHER_EMAIL: &str = "budi@kopibudi.example";
const DAY: Duration = Duration::from_secs(86_400);
const WINDOW: Duration = Duration::from_secs(14 * 86_400);
// The pro rata tests pin the trial to a fixed instant, so the first invoice covers 18 January to
// 18 February 2027, which is 31 local dates in every zone of Indonesia and makes each amount exact.
const TRIAL_END: &str = "2027-01-18T09:00:00Z";
const BEFORE_TRIAL_END: &str = "2026-12-01T00:00:00Z";
// Where an outlet is placed while it does not exist yet, so that no invoice counts it. A test moves
// it to the moment it is added after the invoice was counted, as the job running before it was.
const NOT_YET: &str = "2099-01-01T00:00:00Z";
const PERIOD_DAYS: u32 = 31;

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

    async fn sync_now(&mut self) -> i64 {
        let now = self.f.scalar("select now()").await;
        self.sync(now).await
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

    // Pins the trial of every tenant to `TRIAL_END` and every outlet to a time before it.
    async fn pin_trial(&mut self) {
        self.f
            .run(&format!(
                "update subscription set trial_ends_at = '{TRIAL_END}';
                 update outlet set created_at = '{BEFORE_TRIAL_END}'"
            ))
            .await;
    }

    // Moves an outlet to the moments it was added and archived.
    async fn place(&mut self, number: u32, created: &str, archived: Option<&str>) {
        let archived = archived.map_or("null".to_owned(), |at| format!("'{at}'"));
        self.f
            .run(&format!(
                "update outlet set created_at = '{created}', archived_at = {archived}
                 where id = '{}'",
                id(number)
            ))
            .await;
    }

    // Marks the open invoice of every tenant paid, as the operator command does outside read_only:
    // the invoice is paid and the subscription holds its period. The command reads the real clock,
    // which a test with instants in 2027 cannot follow. The last test here runs the command
    // itself, so it also shows that this copy still matches it.
    async fn pay(&mut self) {
        self.f
            .run(
                "update invoice set status = 'paid', paid_at = now(), payment_reference = 'TRF-1'
                 where status = 'open';
                 update subscription set
                     current_period_start = coalesce(current_period_start,
                         (select min(period_start) from invoice i where i.tenant_id = subscription.tenant_id)),
                     current_period_end =
                         (select max(period_end) from invoice i where i.tenant_id = subscription.tenant_id)",
            )
            .await;
    }

    async fn state(&self) -> Value {
        self.get("/subscription/status").await
    }

    async fn create_outlet(&self, number: u32) -> common::Reply {
        let body = json!({"id": id(number), "name": format!("Outlet {number}"), "timeZone": "Asia/Jakarta"});
        self.f.post("/outlets", &self.owner, &body).await
    }

    // Marks the open invoice paid with the operator command, dated today.
    async fn pay_today(&mut self) {
        let number: String = self
            .f
            .scalar("select number from invoice where status = 'open'")
            .await;
        let today: String = self
            .f
            .scalar("select to_char((now() at time zone 'Asia/Jakarta')::date, 'YYYY-MM-DD')")
            .await;
        let request = MarkInvoicePaid::new(&number, &today, "Rina Operator", None).unwrap();
        mark_invoice_paid(&self.f.db.url("lumio_operator"), &request)
            .await
            .unwrap();
    }

    // The invoices of the tenant, the oldest first.
    async fn all_invoices(&self) -> Vec<Value> {
        self.get(&format!("{INVOICES}?sort=issuedAt"))
            .await
            .as_array()
            .unwrap()
            .clone()
    }

    // The invoice at `index` of the tenant, the oldest first.
    async fn invoice(&self, index: usize) -> Value {
        self.all_invoices().await[index].clone()
    }

    // The first invoice issued and paid. The outlets of `placed` are put in time before it is
    // counted. Returns the shop and the end of the period, the 31st day.
    async fn paid_first_period(
        outlets: u32,
        placed: &[(u32, &str, Option<&str>)],
    ) -> (Self, TimeDateTimeWithTimeZone) {
        let mut shop = Self::start(outlets).await;
        shop.pin_trial().await;
        for (number, created, archived) in placed {
            shop.place(*number, created, *archived).await;
        }
        let start = shop.start_of_next().await;
        assert_eq!(shop.sync(start - WINDOW).await, 1);
        shop.pay().await;
        (shop, start + DAY * PERIOD_DAYS)
    }

    // As `paid_first_period`, and the second invoice issued 14 days before the first period ends.
    async fn two_periods(
        outlets: u32,
        placed: &[(u32, &str, Option<&str>)],
    ) -> (Self, TimeDateTimeWithTimeZone) {
        let (shop, end) = Self::paid_first_period(outlets, placed).await;
        assert_eq!(shop.sync(end - WINDOW).await, 1);
        (shop, end)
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
            "(trial_ends_at at time zone 'Asia/Jakarta' + interval '1 month') at time zone 'Asia/Jakarta'",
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
async fn a_period_that_starts_on_the_first_in_wib_ends_on_the_first_in_wib() {
    let mut shop = Shop::start(1).await;
    shop.pin_trial().await;
    // 00:00 WIB on 1 March 2027.
    shop.f
        .run("update subscription set trial_ends_at = '2027-02-28T17:00:00Z'")
        .await;
    let start = shop.start_of_next().await;
    assert_eq!(shop.sync(start - WINDOW).await, 1);
    assert_eq!(
        shop.invoice(0).await["periodEnd"],
        "2027-03-31T17:00:00.000Z"
    );

    // The year from there holds 29 February 2028.
    ok(&shop.patch_interval("yearly").await);
    assert_eq!(
        shop.invoice(0).await["periodEnd"],
        "2028-02-29T17:00:00.000Z"
    );
    ok(&shop.patch_interval("monthly").await);
    assert_eq!(
        shop.invoice(0).await["periodEnd"],
        "2027-03-31T17:00:00.000Z"
    );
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
            "(period_start at time zone 'Asia/Jakarta' + interval '1 year') at time zone 'Asia/Jakarta'",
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
    let status = shop.state().await;
    assert_eq!(status["state"], "read_only");

    let subscription = shop.get(SUBSCRIPTION).await;
    assert_eq!(subscription["status"], status);
    assert_eq!(subscription["graceEndsAt"], Value::Null);
    shop.get(PLAN).await;
    shop.get(INVOICES).await;
    let reply = shop.patch_interval("yearly").await;
    assert_eq!(ok(&reply)["billingInterval"], "yearly");
    // A write that is not billing is still refused.
    let refused = shop.create_outlet(9).await;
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
        let status = shop.state().await;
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
            "(trial_ends_at at time zone 'Asia/Jakarta' + interval '1 year') at time zone 'Asia/Jakarta'",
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

// The lines of an invoice after the first: the kind, the description, the price and the days.
fn pro_rata_lines(invoice: &Value) -> Vec<Value> {
    invoice["lines"].as_array().unwrap()[1..].to_vec()
}

#[tokio::test]
async fn an_outlet_added_in_the_middle_of_a_paid_period_is_billed_for_its_days_on_the_next_invoice()
{
    // Outlet 2 is added at 03:00 on 6 February in WIB, 12 days before the period ends.
    let (mut shop, end) = Shop::two_periods(2, &[(2, "2027-02-05T20:00:00Z", None)]).await;

    let invoices = shop.all_invoices().await;
    assert_eq!(invoices.len(), 2);
    assert_eq!(invoices[0]["lines"].as_array().unwrap().len(), 1);
    let second = &invoices[1];
    assert_eq!(
        second["lines"],
        json!([
            {
                "kind": "outlet_period",
                "description": "2 outlets, monthly",
                "quantity": 2,
                "unitAmount": PLAN_MONTHLY_PER_OUTLET,
                "amount": 2 * PLAN_MONTHLY_PER_OUTLET,
                "coveredFrom": null,
                "coveredTo": null,
            },
            {
                "kind": "outlet_pro_rata",
                "description": "Outlet 2, 12 of 31 days",
                "quantity": 1,
                "unitAmount": 3_871,
                "amount": 3_871,
                "coveredFrom": "2027-02-05T17:00:00.000Z",
                "coveredTo": "2027-02-17T17:00:00.000Z",
            }
        ])
    );
    assert_eq!(second["subtotal"], 2 * PLAN_MONTHLY_PER_OUTLET + 3_871);
    assert_eq!(second["total"], 2 * PLAN_MONTHLY_PER_OUTLET + 3_871);
    let id = second["id"].as_str().unwrap();
    assert_eq!(shop.get(&invoice_path(id)).await["lines"], second["lines"]);

    // A second run, at the same moment and later, writes nothing: the lines keep their rows.
    let rows = "select string_agg(xmin::text, ',' order by position) from invoice_line";
    let before: String = shop.f.scalar(rows).await;
    let updated: String = shop
        .f
        .scalar("select updated_at::text from invoice where status = 'open'")
        .await;
    for now in [end - WINDOW, end - WINDOW + DAY * 3, end - DAY] {
        assert_eq!(shop.sync(now).await, 0, "{now}");
    }
    assert_eq!(shop.f.scalar::<String>(rows).await, before);
    assert_eq!(
        shop.f
            .scalar::<String>("select updated_at::text from invoice where status = 'open'")
            .await,
        updated
    );
}

#[tokio::test]
async fn days_are_local_dates_in_the_zone_of_the_outlet_and_the_amount_rounds_half_up() {
    let (mut shop, end) = Shop::paid_first_period(
        4,
        &[
            // 10:00 on 16 February in WIB: 2 days, 645.16 rupiah.
            (2, "2027-02-16T03:00:00Z", None),
            // 01:00 on 6 February in WIT, which is still 5 February in WIB: 12 days, not 13.
            (3, "2027-02-05T16:00:00Z", None),
            // 01:00 on 6 February in WITA, which is still 5 February in WIB: 12 days.
            (4, "2027-02-05T17:00:00Z", None),
        ],
    )
    .await;
    shop.f
        .run(&format!(
            "update outlet set time_zone = 'Asia/Jayapura' where id = '{}';
             update outlet set time_zone = 'Asia/Makassar' where id = '{}'",
            id(3),
            id(4)
        ))
        .await;
    shop.sync(end - WINDOW).await;

    let invoice = shop.invoice(1).await;
    let lines = pro_rata_lines(&invoice);
    assert_eq!(lines.len(), 3);
    // In the order the outlets were added.
    assert_eq!(lines[0]["description"], "Outlet 3, 12 of 31 days");
    assert_eq!(lines[0]["unitAmount"], 3_871);
    assert_eq!(lines[0]["coveredFrom"], "2027-02-05T15:00:00.000Z");
    assert_eq!(lines[0]["coveredTo"], "2027-02-17T15:00:00.000Z");
    assert_eq!(lines[1]["description"], "Outlet 4, 12 of 31 days");
    assert_eq!(lines[1]["unitAmount"], 3_871);
    assert_eq!(lines[1]["coveredFrom"], "2027-02-05T16:00:00.000Z");
    assert_eq!(lines[1]["coveredTo"], "2027-02-17T16:00:00.000Z");
    assert_eq!(lines[2]["description"], "Outlet 2, 2 of 31 days");
    assert_eq!(lines[2]["unitAmount"], 645);
    assert_eq!(lines[2]["coveredFrom"], "2027-02-15T17:00:00.000Z");
    assert_eq!(lines[2]["coveredTo"], "2027-02-17T17:00:00.000Z");
}

#[tokio::test]
async fn an_archived_outlet_is_billed_to_the_day_before_its_archive_day() {
    // Outlet 2 is open from 6 to 9 February and archived on the 10th in WIB. Outlet 3 is added and
    // archived on one local day, so it has no day.
    let (shop, _) = Shop::two_periods(
        3,
        &[
            (2, "2027-02-05T20:00:00Z", Some("2027-02-10T05:00:00Z")),
            (3, "2027-02-12T03:00:00Z", Some("2027-02-12T09:00:00Z")),
        ],
    )
    .await;

    let invoice = shop.invoice(1).await;
    assert_eq!(invoice["lines"][0]["quantity"], 1);
    assert_eq!(
        pro_rata_lines(&invoice),
        [json!({
            "kind": "outlet_pro_rata",
            "description": "Outlet 2, 4 of 31 days",
            "quantity": 1,
            "unitAmount": 1_290,
            "amount": 1_290,
            "coveredFrom": "2027-02-05T17:00:00.000Z",
            "coveredTo": "2027-02-09T17:00:00.000Z",
        })]
    );
}

#[tokio::test]
async fn an_outlet_added_in_the_trial_before_the_first_invoice_is_not_billed_pro_rata() {
    let (mut shop, _) = Shop::two_periods(2, &[]).await;
    let invoices = shop.all_invoices().await;
    assert_eq!(invoices[0]["lines"][0]["quantity"], 2);
    assert_eq!(invoices[1]["lines"][0]["quantity"], 2);
    assert!(pro_rata_lines(&invoices[1]).is_empty());
    assert_eq!(shop.f.count("invoice_line").await, 2);
}

// The first invoice is paid at one outlet, and an outlet that existed all through its period
// comes after it: the quantity of a paid invoice never moves, so the outlet is billed by count.
#[tokio::test]
async fn an_outlet_added_in_the_trial_after_the_first_invoice_was_paid_is_billed_for_all_of_it() {
    let (mut shop, end) = Shop::paid_first_period(2, &[(2, NOT_YET, None)]).await;
    shop.place(2, "2027-01-10T00:00:00Z", None).await;
    assert_eq!(shop.sync(end - WINDOW).await, 1);

    let invoices = shop.all_invoices().await;
    assert_eq!(invoices[0]["lines"][0]["quantity"], 1);
    assert_eq!(invoices[1]["lines"][0]["quantity"], 2);
    let lines = pro_rata_lines(&invoices[1]);
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["description"], "Outlet 2, 31 of 31 days");
    assert_eq!(lines[0]["unitAmount"], PLAN_MONTHLY_PER_OUTLET);
    assert_eq!(lines[0]["coveredFrom"], "2027-01-17T17:00:00.000Z");
    assert_eq!(lines[0]["coveredTo"], "2027-02-17T17:00:00.000Z");
}

// The second invoice is paid early, and an outlet comes after that payment: the third invoice
// bills it for what is left of the first period and for the whole of the second.
#[tokio::test]
async fn one_invoice_carries_the_lines_of_every_paid_period_that_it_follows() {
    let (mut shop, end) = Shop::two_periods(3, &[(3, NOT_YET, None)]).await;
    let next_end = end + DAY * 28;
    shop.pay().await;
    // 16:00 on 11 February in WIB, 7 days before the first period ends.
    shop.place(3, "2027-02-11T09:00:00Z", None).await;
    assert_eq!(shop.sync(end - DAY * 5).await, 0);
    assert_eq!(shop.sync(next_end - WINDOW).await, 1);

    let invoices = shop.all_invoices().await;
    assert_eq!(invoices.len(), 3);
    // The second invoice was paid and is left as it was.
    assert_eq!(invoices[1]["lines"].as_array().unwrap().len(), 1);
    assert_eq!(invoices[1]["lines"][0]["quantity"], 2);
    let third = &invoices[2];
    assert_eq!(third["lines"][0]["quantity"], 3);
    let lines = pro_rata_lines(third);
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0]["description"], "Outlet 3, 7 of 31 days");
    assert_eq!(lines[0]["unitAmount"], 2_258);
    assert_eq!(lines[0]["coveredFrom"], "2027-02-10T17:00:00.000Z");
    assert_eq!(lines[0]["coveredTo"], "2027-02-17T17:00:00.000Z");
    assert_eq!(lines[1]["description"], "Outlet 3, 28 of 28 days");
    assert_eq!(lines[1]["unitAmount"], PLAN_MONTHLY_PER_OUTLET);
    assert_eq!(lines[1]["coveredFrom"], "2027-02-17T17:00:00.000Z");
    assert_eq!(lines[1]["coveredTo"], "2027-03-17T17:00:00.000Z");
    assert_eq!(third["total"], 3 * PLAN_MONTHLY_PER_OUTLET + 2_258 + 10_000);
}

// An outlet added between the issue of the second invoice and the end of the first period is in
// the quantity of the second and is also owed for the days left of the first.
#[tokio::test]
async fn an_outlet_added_after_the_issue_and_before_the_period_ends_is_counted_and_pro_rated_in_one_run()
 {
    let (mut shop, end) = Shop::two_periods(2, &[(2, NOT_YET, None)]).await;
    assert_eq!(shop.invoice(1).await["lines"][0]["quantity"], 1);

    // 16:00 on 13 February in WIB.
    shop.place(2, "2027-02-13T09:00:00Z", None).await;
    assert_eq!(shop.sync(end - DAY * 4).await, 1);
    let invoice = shop.invoice(1).await;
    assert_eq!(invoice["lines"][0]["quantity"], 2);
    let lines = pro_rata_lines(&invoice);
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["description"], "Outlet 2, 5 of 31 days");
    assert_eq!(lines[0]["unitAmount"], 1_613);
}

// An outlet added once the second period has begun belongs to that period. The invoice of the
// period does not hold it, and once the invoice is paid the next one bills its days.
#[tokio::test]
async fn an_outlet_added_during_the_open_invoice_is_billed_on_the_invoice_after_it() {
    let (mut shop, end) = Shop::two_periods(2, &[(2, NOT_YET, None)]).await;

    // 16:00 on 21 February in WIB, 3 days into the second period.
    shop.place(2, "2027-02-21T09:00:00Z", None).await;
    assert_eq!(shop.sync(end - DAY).await, 0);
    let second = shop.invoice(1).await;
    assert_eq!(second["lines"].as_array().unwrap().len(), 1);
    assert_eq!(second["lines"][0]["quantity"], 1);

    shop.pay().await;
    assert_eq!(shop.sync(end + DAY * 28 - WINDOW).await, 1);
    let third = shop.invoice(2).await;
    assert_eq!(third["lines"][0]["quantity"], 2);
    let lines = pro_rata_lines(&third);
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["description"], "Outlet 2, 25 of 28 days");
    assert_eq!(lines[0]["unitAmount"], 8_929);
}

// An outlet archived before a paid period starts frees its place: the tenant paid for that many
// outlets and had that many, whichever they were.
#[tokio::test]
async fn a_place_paid_for_and_freed_before_the_period_is_used_by_an_outlet_added_during_it() {
    let (mut shop, end) = Shop::two_periods(3, &[(3, NOT_YET, None)]).await;
    shop.pay().await;
    shop.place(1, BEFORE_TRIAL_END, Some("2027-02-17T00:00:00Z"))
        .await;
    shop.place(3, "2027-02-23T09:00:00Z", None).await;

    assert_eq!(shop.sync(end + DAY * 28 - WINDOW).await, 1);
    let third = shop.invoice(2).await;
    assert_eq!(third["lines"][0]["quantity"], 2);
    assert!(pro_rata_lines(&third).is_empty());
}

#[tokio::test]
async fn a_pro_rata_line_keeps_the_price_and_the_period_of_the_paid_invoice() {
    let dearer = PlanPrices::new(30_000, 300_000).unwrap();
    let (shop, end) = Shop::paid_first_period(2, &[(2, "2027-02-05T20:00:00Z", None)]).await;
    // A new price in the configuration is the price of the invoice, and not of the days it makes up
    // for.
    assert_eq!(shop.sync_with(dearer, end - WINDOW).await, 1);
    let invoice = shop.invoice(1).await;
    assert_eq!(invoice["lines"][0]["unitAmount"], 30_000);
    assert_eq!(pro_rata_lines(&invoice)[0]["unitAmount"], 3_871);
    assert_eq!(shop.sync_with(dearer, end - WINDOW + DAY).await, 0);

    // So does a change of the interval of the open invoice, which reprices only its own line.
    let reply = shop.patch_interval("yearly").await;
    assert_eq!(ok(&reply)["billingInterval"], "yearly");
    let yearly = shop.invoice(1).await;
    assert_eq!(yearly["billingInterval"], "yearly");
    assert_eq!(yearly["lines"][0]["unitAmount"], PLAN_YEARLY_PER_OUTLET);
    assert_eq!(yearly["lines"][0]["description"], "2 outlets, yearly");
    assert_eq!(pro_rata_lines(&yearly), pro_rata_lines(&invoice));
}

#[tokio::test]
async fn an_outlet_archived_before_the_period_ends_shortens_its_line_on_the_open_invoice() {
    let (mut shop, end) = Shop::two_periods(2, &[(2, "2027-02-05T20:00:00Z", None)]).await;
    assert_eq!(
        pro_rata_lines(&shop.invoice(1).await)[0]["unitAmount"],
        3_871
    );

    shop.place(2, "2027-02-05T20:00:00Z", Some("2027-02-10T05:00:00Z"))
        .await;
    assert_eq!(shop.sync(end - WINDOW + DAY).await, 1);
    let invoice = shop.invoice(1).await;
    assert_eq!(invoice["lines"][0]["quantity"], 1);
    let lines = pro_rata_lines(&invoice);
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["description"], "Outlet 2, 4 of 31 days");
    assert_eq!(lines[0]["unitAmount"], 1_290);
}

// The lines of a paid invoice are final, and an outlet that one of them already bills is not
// billed again on the invoice after it.
#[tokio::test]
async fn a_pro_rata_line_on_a_paid_invoice_is_never_billed_again() {
    let (mut shop, end) = Shop::two_periods(2, &[(2, "2027-02-05T20:00:00Z", None)]).await;
    shop.pay().await;
    assert_eq!(shop.sync(end + DAY * 28 - WINDOW).await, 1);

    let invoices = shop.all_invoices().await;
    assert_eq!(pro_rata_lines(&invoices[1]).len(), 1);
    assert_eq!(invoices[2]["lines"].as_array().unwrap().len(), 1);
    assert_eq!(invoices[2]["lines"][0]["quantity"], 2);
}

#[tokio::test]
async fn the_outlets_of_one_tenant_never_reach_the_invoice_of_another() {
    let mut shop = Shop::start(2).await;
    sign_up(&shop.f.app, &mut shop.f.inbox, OTHER_EMAIL).await;
    let other = shop.f.sign_in(OTHER_EMAIL).await;
    shop.f.add_outlet(&other, 11, "Kopi").await;
    shop.pin_trial().await;
    shop.place(2, "2027-02-05T20:00:00Z", None).await;
    let start = shop.start_of_next().await;
    let end = start + DAY * PERIOD_DAYS;
    // The job writes for both tenants.
    assert_eq!(shop.sync(start - WINDOW).await, 2);
    shop.pay().await;
    assert_eq!(shop.sync(end - WINDOW).await, 2);

    assert_eq!(pro_rata_lines(&shop.invoice(1).await).len(), 1);
    let theirs = ok(&shop
        .f
        .get(&format!("{INVOICES}?sort=issuedAt"), &other)
        .await)
    .clone();
    assert_eq!(theirs.as_array().unwrap().len(), 2);
    assert_eq!(theirs[1]["lines"].as_array().unwrap().len(), 1);
    assert_eq!(theirs[1]["lines"][0]["quantity"], 1);
}

// An outlet with no whole local day in the period takes no place in the count, so the same
// facts bill the same outlets whatever order the days come in.
#[tokio::test]
async fn an_outlet_with_no_day_in_the_period_takes_no_place_whatever_the_order() {
    // Outlet 2 is archived before the second period, so outlet 4 uses its place. Outlet 3 is added
    // and archived on one local day, and outlet 5 comes later and is the one that is owed.
    for (four, three) in [
        // 4 on 23 February, 3 on 24 February, and the other way round.
        (
            ("2027-02-23T09:00:00Z", None),
            ("2027-02-24T03:00:00Z", Some("2027-02-24T09:00:00Z")),
        ),
        (
            ("2027-02-24T09:00:00Z", None),
            ("2027-02-23T03:00:00Z", Some("2027-02-23T09:00:00Z")),
        ),
    ] {
        let (mut shop, end) = Shop::two_periods(
            5,
            &[(3, NOT_YET, None), (4, NOT_YET, None), (5, NOT_YET, None)],
        )
        .await;
        shop.pay().await;
        shop.place(2, BEFORE_TRIAL_END, Some("2027-02-17T00:00:00Z"))
            .await;
        shop.place(4, four.0, four.1).await;
        shop.place(3, three.0, three.1).await;
        // 10:00 on 2 March in WIB: 16 of the 28 days.
        shop.place(5, "2027-03-02T03:00:00Z", None).await;

        assert_eq!(shop.sync(end + DAY * 28 - WINDOW).await, 1);
        let third = shop.invoice(2).await;
        assert_eq!(third["lines"][0]["quantity"], 3);
        let lines = pro_rata_lines(&third);
        assert_eq!(lines.len(), 1, "{four:?} {three:?}");
        assert_eq!(lines[0]["description"], "Outlet 5, 16 of 28 days");
        assert_eq!(lines[0]["unitAmount"], 5_714);
    }
}

// The job lists a tenant only until 24 hours after its open invoice starts. An outlet added in the
// last days of a period is then billed by the invoice after that one.
#[tokio::test]
async fn a_line_that_the_job_missed_is_written_by_the_invoice_after_the_open_one() {
    let (mut shop, end) = Shop::two_periods(2, &[(2, NOT_YET, None)]).await;
    // 16:00 on 16 February in WIB, 2 days before the first period ends, and the job was down.
    shop.place(2, "2027-02-16T09:00:00Z", None).await;
    assert_eq!(shop.sync(end + DAY * 2).await, 0);
    let second = shop.invoice(1).await;
    assert_eq!(second["lines"].as_array().unwrap().len(), 1);
    assert_eq!(second["lines"][0]["quantity"], 1);

    shop.pay().await;
    assert_eq!(shop.sync(end + DAY * 28 - WINDOW).await, 1);
    let third = shop.invoice(2).await;
    assert_eq!(third["lines"][0]["quantity"], 2);
    let lines = pro_rata_lines(&third);
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0]["description"], "Outlet 2, 2 of 31 days");
    assert_eq!(lines[0]["unitAmount"], 645);
    assert_eq!(lines[1]["description"], "Outlet 2, 28 of 28 days");
    assert_eq!(lines[1]["unitAmount"], PLAN_MONTHLY_PER_OUTLET);
}

// The days of a yearly period are 365, or 366 when it holds 29 February.
#[tokio::test]
async fn a_yearly_period_is_pro_rated_over_its_365_or_366_days() {
    for (trial_end, added, days, amount) in [
        (
            "2027-01-18T09:00:00Z",
            "2027-04-28T09:00:00Z",
            "265 of 365",
            72_603,
        ),
        (
            "2027-06-01T09:00:00Z",
            "2027-09-09T09:00:00Z",
            "266 of 366",
            72_678,
        ),
    ] {
        let mut shop = Shop::start(2).await;
        shop.patch_interval("yearly").await;
        shop.pin_trial().await;
        shop.f
            .run(&format!(
                "update subscription set trial_ends_at = '{trial_end}'"
            ))
            .await;
        shop.place(2, added, None).await;
        let start = shop.start_of_next().await;
        assert_eq!(shop.sync(start - WINDOW).await, 1);
        shop.pay().await;
        let period_days: i32 = shop
            .f
            .scalar("select (period_end::date - period_start::date) from invoice")
            .await;
        let end = start + DAY * u32::try_from(period_days).unwrap();
        assert_eq!(shop.sync(end - WINDOW).await, 1);

        let second = shop.invoice(1).await;
        assert_eq!(second["billingInterval"], "yearly");
        let lines = pro_rata_lines(&second);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0]["description"], format!("Outlet 2, {days} days"));
        assert_eq!(lines[0]["unitAmount"], amount);
    }
}

// The command moves the period of a paid invoice to the payment date in read_only and keeps its
// quantity, so an outlet added in the grace is owed for the whole moved period. This test follows
// the real clock, because the command does.
#[tokio::test]
async fn an_outlet_added_before_a_late_payment_is_billed_for_the_moved_period() {
    let mut shop = Shop::start(2).await;
    shop.f
        .run(&format!(
            "update subscription set trial_ends_at = date_trunc('second', now()) - interval '40 days';
             update outlet set created_at = now() - interval '100 days' where id = '{}';
             update outlet set created_at = '{NOT_YET}' where id = '{}'",
            id(1),
            id(2)
        ))
        .await;
    let now: TimeDateTimeWithTimeZone = shop.f.scalar("select now()").await;
    assert_eq!(shop.sync(now).await, 1);
    // The invoice is 3 days old and outlet 2 was added 20 days ago, after the trial ended and
    // before the payment.
    shop.f
        .run(&format!(
            "update invoice set issued_at = now() - interval '3 days';
             update outlet set created_at = now() - interval '20 days' where id = '{}'",
            id(2)
        ))
        .await;
    let number: String = shop
        .f
        .scalar("select number from invoice where status = 'open'")
        .await;
    let paid_on: String = shop
        .f
        .scalar("select to_char((now() at time zone 'Asia/Jakarta')::date - 1, 'YYYY-MM-DD')")
        .await;
    let request =
        MarkInvoicePaid::new(&number, &paid_on, "Rina Operator", Some("TRF-0001")).unwrap();
    mark_invoice_paid(&shop.f.db.url("lumio_operator"), &request)
        .await
        .unwrap();
    let days: i32 = shop
        .f
        .scalar(
            "select (period_end at time zone 'Asia/Jakarta')::date
                    - (period_start at time zone 'Asia/Jakarta')::date
             from invoice",
        )
        .await;

    let next = shop.start_of_next().await;
    assert_eq!(shop.sync(next - WINDOW).await, 1);
    let invoices = shop.all_invoices().await;
    let paid = &invoices[0];
    assert_eq!(paid["status"], "paid");
    assert_eq!(paid["lines"][0]["quantity"], 1);
    let second = &invoices[1];
    assert_eq!(second["lines"][0]["quantity"], 2);
    let lines = pro_rata_lines(second);
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["unitAmount"], PLAN_MONTHLY_PER_OUTLET);
    assert_eq!(
        lines[0]["description"],
        format!("Outlet 2, {days} of {days} days")
    );
    assert_eq!(lines[0]["coveredFrom"], paid["periodStart"]);
    assert_eq!(lines[0]["coveredTo"], paid["periodEnd"]);

    // Paying the invoice that carries the line freezes its lines as they are.
    shop.f
        .run("update invoice set issued_at = now() - interval '1 day' where status = 'open'")
        .await;
    shop.pay_today().await;
    let frozen = shop.invoice(1).await;
    assert_eq!(frozen["status"], "paid");
    assert_eq!(frozen["lines"], second["lines"]);
    assert_eq!(frozen["total"], second["total"]);
}

#[tokio::test]
async fn a_lapsed_tenant_with_no_outlet_adds_one_and_pays_its_way_back() {
    let mut shop = Shop::start(0).await;
    shop.f
        .run("update subscription set trial_ends_at = date_trunc('second', now()) - interval '40 days'")
        .await;
    assert_eq!(shop.state().await["state"], "read_only");

    created(&shop.create_outlet(1).await);
    let status = shop.state().await;
    assert_eq!(status["state"], "read_only");
    assert_eq!(status["sellingAllowed"], false);

    assert_eq!(shop.sync_now().await, 1);
    assert_eq!(shop.invoices().await[0]["lines"][0]["quantity"], 1);
    assert_error(
        &shop.create_outlet(2).await,
        StatusCode::FORBIDDEN,
        "E-100010",
        "_root",
    );

    shop.pay_today().await;
    let status = shop.state().await;
    assert_eq!(status["state"], "active");
    assert_eq!(status["sellingAllowed"], true);
    created(&shop.create_outlet(2).await);
}

#[tokio::test]
async fn a_lapsed_tenant_that_archived_its_only_outlet_adds_one_and_pays_its_way_back() {
    let mut shop = Shop::start(1).await;
    shop.f
        .run(
            "update subscription set trial_ends_at = date_trunc('second', now()) - interval '100 days';
             update outlet set created_at = now() - interval '120 days'",
        )
        .await;
    let start = shop.start_of_next().await;
    assert_eq!(shop.sync(start - WINDOW).await, 1);
    shop.pay().await;
    shop.f
        .run("update outlet set archived_at = now() - interval '80 days'")
        .await;
    assert_eq!(shop.state().await["state"], "read_only");
    assert_eq!(shop.sync_now().await, 0);

    created(&shop.create_outlet(2).await);
    assert_eq!(shop.sync_now().await, 1);
    let invoices = shop.all_invoices().await;
    assert_eq!(invoices[1]["lines"][0]["quantity"], 1);
    assert_eq!(invoices[1]["lines"].as_array().unwrap().len(), 1);
    assert_error(
        &shop.create_outlet(3).await,
        StatusCode::FORBIDDEN,
        "E-100010",
        "_root",
    );

    shop.pay_today().await;
    assert_eq!(shop.state().await["state"], "active");
}

#[tokio::test]
async fn of_two_creates_at_once_a_lapsed_tenant_with_no_outlet_keeps_one() {
    let mut shop = Shop::start(0).await;
    shop.f
        .run("update subscription set trial_ends_at = date_trunc('second', now()) - interval '40 days'")
        .await;
    let (first, second) = tokio::join!(shop.create_outlet(1), shop.create_outlet(2));
    let mut statuses = [first.status, second.status];
    statuses.sort();
    assert_eq!(statuses, [StatusCode::CREATED, StatusCode::FORBIDDEN]);
    assert_eq!(shop.f.count("outlet").await, 1);
}

#[tokio::test]
async fn a_lapsed_tenant_that_repeats_its_first_outlet_gets_the_stored_one() {
    let mut shop = Shop::start(0).await;
    shop.f
        .run("update subscription set trial_ends_at = date_trunc('second', now()) - interval '40 days'")
        .await;
    let (first, second) = tokio::join!(shop.create_outlet(1), shop.create_outlet(1));
    let mut statuses = [first.status, second.status];
    statuses.sort();
    assert_eq!(statuses, [StatusCode::OK, StatusCode::CREATED]);
    assert_eq!(first.body["result"], second.body["result"]);

    let repeat = shop.create_outlet(1).await;
    assert_eq!(repeat.status, StatusCode::OK, "{}", repeat.body);
    assert_eq!(repeat.body["result"], first.body["result"]);
    assert_eq!(shop.f.count("outlet").await, 1);
}
