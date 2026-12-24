// The invoices of the shops on the console (`docs/contract/platform.md`): who may see them, and
// marking one paid. The period that a payment gives is tested in `tests/it/operator.rs`, because
// the command and the console run the same function. Dates are shifted from the database's own
// `now()`, as there.

use std::time::Duration;

use axum::{
    Router,
    http::{Method, StatusCode},
};
use lumio_api::{
    db::operator::{MarkInvoicePaid, MarkPaidError, mark_invoice_paid},
    sync_invoices,
};
use serde_json::{Value, json};
use sqlx::PgConnection;

use crate::common::{
    BUSINESS, EMAIL, PLAN_MONTHLY_PER_OUTLET, Reply, SignedIn, TestDb, assert_error, bad_body,
    billing, denied,
    fixture::{Fixture, column, created, id, ok},
    platform::{Platform, Staff, app_with_console},
    post_json_with, request, run, scalar, send, sign_up,
};

const INVOICES: &str = "/platform/invoices";
const OTHER_EMAIL: &str = "budi@kopibudi.example";
const OTHER_BUSINESS: &str = "Kopi Budi";
const REFERENCE: &str = "TRF-0001";
const UNKNOWN_ID: &str = "0196a3f0-0000-7000-8000-000000000001";
const COMMAND_STAFF: &str = "Rina Operator";

// When the trial of a shop ends, for `Desk::open`.
const IN_10_DAYS: &str = "date_trunc('second', now()) + interval '10 days'";
// Past the 7 days of grace, so the shop is read-only.
const FORTY_DAYS_AGO: &str = "date_trunc('second', now()) - interval '40 days'";
// The invoice of "Kopi Budi" was due 2 days ago, so that shop is in grace.
const KOPI_BUDI_FIRST: &str = "date_trunc('second', now()) + case
    when tenant_id = (select id from tenant where name = 'Kopi Budi') then interval '-2 days'
    else interval '10 days' end";

// The console, with a member of the staff who may see invoices and mark them paid, and nothing
// else.
struct Desk {
    p: Platform,
    staff: Staff,
}

impl Desk {
    // Lets the job issue the invoice of every shop of `f`, whose trial ends at `trial_ends_at`, and
    // makes the invoices 3 days old, so a payment date from 3 days ago on is not before the issue.
    async fn open(mut f: Fixture, trial_ends_at: &str) -> Self {
        f.run(&format!(
            "update subscription set trial_ends_at = {trial_ends_at}"
        ))
        .await;
        sync(&f.db).await;
        f.run("update invoice set issued_at = now() - interval '3 days'")
            .await;
        let mut p = Platform::on(f.db).await;
        let staff = p.staff(&["invoices.view", "invoices.mark-paid"]).await;
        Self { p, staff }
    }

    async fn get(&self, path: &str) -> Reply {
        send(&self.p.app, self.staff.get(path)).await
    }

    // The names of the shops whose invoices the list holds, in its order.
    async fn list(&self, query: &str) -> Vec<String> {
        let reply = self.get(&format!("{INVOICES}?{query}")).await;
        let rows = ok(&reply).as_array().unwrap();
        rows.iter()
            .map(|row| row["tenant"]["name"].as_str().unwrap().to_owned())
            .collect()
    }

    async fn pay(&self, invoice: &str, total: i64, paid_on: &str) -> Reply {
        self.pay_with(invoice, payment(total, paid_on)).await
    }

    async fn pay_with(&self, invoice: &str, body: Value) -> Reply {
        pay_on(&self.p.app, &self.staff, invoice, body).await
    }

    async fn scalar(&mut self, sql: &str) -> String {
        scalar(&mut self.p.superuser, sql).await
    }

    // The id of the invoice of the shop that signed up with the email.
    async fn invoice_of(&mut self, email: &str) -> String {
        self.scalar(&format!(
            "select i.id::text from invoice i join account a on a.tenant_id = i.tenant_id
             where a.email = '{email}'"
        ))
        .await
    }

    async fn number_of(&mut self, email: &str) -> String {
        self.scalar(&format!(
            "select i.number from invoice i join account a on a.tenant_id = i.tenant_id
             where a.email = '{email}'"
        ))
        .await
    }

    async fn tenant_of(&mut self, email: &str) -> String {
        self.scalar(&format!(
            "select tenant_id::text from account where email = '{email}'"
        ))
        .await
    }

    // A date in WIB, `days` from today, as `YYYY-MM-DD`.
    async fn wib_date(&mut self, days: i32) -> String {
        self.scalar(&format!(
            "select to_char((now() at time zone 'Asia/Jakarta')::date + {days}, 'YYYY-MM-DD')"
        ))
        .await
    }

    // Everything a payment writes, as text, so a refusal can show that it wrote nothing.
    async fn written(&mut self) -> String {
        self.scalar(
            "select jsonb_build_object(
                 'subscriptions', (select jsonb_agg(to_jsonb(s) order by s.tenant_id) from subscription s),
                 'invoices', (select jsonb_agg(to_jsonb(i) order by i.id) from invoice i),
                 'log', (select jsonb_agg(to_jsonb(a) order by a.id) from platform_audit a)
             )::text",
        )
        .await
    }

    // A transaction that holds the lock that the job and every payment take first.
    async fn hold_subscription(&self) -> PgConnection {
        let mut held = self.p.db.connect("postgres").await;
        run(&mut held, "begin; select from subscription for update").await;
        held
    }
}

// Returns once `count` sessions of the role wait for a lock.
async fn until_waiting(superuser: &mut PgConnection, role: &str, count: i64) {
    let waiting = format!(
        "select count(*) from pg_stat_activity
         where usename = '{role}' and wait_event_type = 'Lock' and datname = current_database()"
    );
    for _ in 0..200 {
        if scalar::<i64>(superuser, &waiting).await == count {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("{count} sessions of {role} do not wait for a lock");
}

fn payment(total: i64, paid_on: &str) -> Value {
    json!({"total": total, "paidOn": paid_on, "reference": REFERENCE})
}

async fn pay_on(app: &Router, staff: &Staff, invoice: &str, body: Value) -> Reply {
    let path = format!("{INVOICES}/{invoice}/mark-paid");
    send(app, staff.send(Method::POST, &path, body)).await
}

// Runs the job that issues and amends invoices.
async fn sync(db: &TestDb) {
    let now = scalar(&mut db.connect("postgres").await, "select now()").await;
    sync_invoices(&db.database(), billing().prices, now)
        .await
        .unwrap();
}

// A shop with one outlet, and its owner.
async fn one_shop() -> (Fixture, SignedIn) {
    let f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 1, "Pusat").await;
    (f, owner)
}

// The shop of `one_shop` with a second outlet, and "Kopi Budi" with one.
async fn two_shops() -> Fixture {
    let (mut f, owner) = one_shop().await;
    f.add_outlet(&owner, 2, "Cabang").await;
    sign_up(&f.app, &mut f.inbox, OTHER_EMAIL).await;
    let other = f.sign_in(OTHER_EMAIL).await;
    f.add_outlet(&other, 11, "Pusat").await;
    f.run(&format!(
        "update tenant set name = '{OTHER_BUSINESS}'
         where id = (select tenant_id from account where email = '{OTHER_EMAIL}')"
    ))
    .await;
    f
}

#[tokio::test]
async fn the_list_shows_each_invoice_with_its_shop_and_total_the_earliest_due_first() {
    let desk = Desk::open(two_shops().await, KOPI_BUDI_FIRST).await;

    let reply = desk.get(INVOICES).await;

    let rows: Vec<Value> = ok(&reply)
        .as_array()
        .unwrap()
        .iter()
        .map(|row| {
            let shop = &row["tenant"];
            json!([
                shop["name"],
                shop["subscriptionStatus"]["state"],
                row["total"]
            ])
        })
        .collect();
    assert_eq!(
        rows,
        [
            json!([OTHER_BUSINESS, "grace", PLAN_MONTHLY_PER_OUTLET]),
            json!([BUSINESS, "trial", 2 * PLAN_MONTHLY_PER_OUTLET]),
        ]
    );
    assert_eq!(desk.list("sort=-dueAt").await, [BUSINESS, OTHER_BUSINESS]);
    let second = desk.get(&format!("{INVOICES}?page=2&pageSize=1")).await;
    assert_eq!(ok(&second)[0]["tenant"]["name"], BUSINESS);
    assert_eq!(second.body["meta"]["total"], 2);
}

#[tokio::test]
async fn the_filters_find_the_invoice_that_a_transfer_is_for() {
    let mut desk = Desk::open(two_shops().await, KOPI_BUDI_FIRST).await;
    let invoice = desk.invoice_of(OTHER_EMAIL).await;
    let today = desk.wib_date(0).await;
    let paid = desk.pay(&invoice, PLAN_MONTHLY_PER_OUTLET, &today).await;
    let number = ok(&paid)["number"].as_str().unwrap().to_lowercase();
    let tenant = desk.tenant_of(OTHER_EMAIL).await;
    // The other shop has a new name since its invoice was issued.
    let rename = format!("update tenant set name = 'Dapur Siti' where name = '{BUSINESS}'");
    run(&mut desk.p.superuser, &rename).await;

    for (query, found) in [
        ("status=open".to_owned(), vec!["Dapur Siti"]),
        ("status=paid".to_owned(), vec![OTHER_BUSINESS]),
        (format!("tenantId={tenant}"), vec![OTHER_BUSINESS]),
        (format!("tenantId={tenant}&status=open"), vec![]),
        (format!("tenantId={UNKNOWN_ID}"), vec![]),
        (format!("search={number}"), vec![OTHER_BUSINESS]),
        ("search=dapur".to_owned(), vec!["Dapur Siti"]),
        ("search=BU%20SITI".to_owned(), vec!["Dapur Siti"]),
        // The character, and not a pattern that every invoice matches.
        ("search=%25".to_owned(), vec![]),
        ("search=".to_owned(), vec![OTHER_BUSINESS, "Dapur Siti"]),
    ] {
        assert_eq!(desk.list(&query).await, found, "{query}");
    }
}

#[tokio::test]
async fn by_payment_date_the_open_invoices_are_last_and_the_id_decides_a_tie() {
    let mut desk = Desk::open(two_shops().await, KOPI_BUDI_FIRST).await;
    // The invoice that is due last is paid first.
    let last_due = desk.invoice_of(EMAIL).await;
    let first_due = desk.invoice_of(OTHER_EMAIL).await;
    let yesterday = desk.wib_date(-1).await;
    let today = desk.wib_date(0).await;

    ok(&desk
        .pay(&last_due, 2 * PLAN_MONTHLY_PER_OUTLET, &yesterday)
        .await);
    for query in ["sort=paidAt", "sort=-paidAt"] {
        assert_eq!(
            desk.list(query).await,
            [BUSINESS, OTHER_BUSINESS],
            "{query}"
        );
    }

    ok(&desk.pay(&first_due, PLAN_MONTHLY_PER_OUTLET, &today).await);
    assert_eq!(desk.list("sort=paidAt").await, [BUSINESS, OTHER_BUSINESS]);
    assert_eq!(desk.list("sort=-paidAt").await, [OTHER_BUSINESS, BUSINESS]);

    // Two transfers of one day. The row with the lower id is written last, because the table would
    // hold the two in the order of the ids anyway.
    let mut ids = [last_due, first_due];
    ids.sort();
    for id in [&ids[1], &ids[0]] {
        let same_day =
            format!("update invoice set paid_at = date_trunc('day', now()) where id = '{id}'");
        run(&mut desk.p.superuser, &same_day).await;
    }
    for query in ["sort=paidAt", "sort=-paidAt"] {
        let reply = desk.get(&format!("{INVOICES}?{query}")).await;
        assert_eq!(column(ok(&reply), "id"), ids, "{query}");
    }
}

#[tokio::test]
async fn a_payment_while_the_list_is_read_does_not_part_the_total_from_the_rows() {
    let desk = Desk::open(one_shop().await.0, IN_10_DAYS).await;
    // The count starts before the payment and waits for the table. The page is read after it.
    let mut held = desk.p.db.connect("postgres").await;
    run(&mut held, "begin; lock table invoice").await;
    let mut superuser = desk.p.db.connect("postgres").await;
    let open = format!("{INVOICES}?status=open");

    let (reply, ()) = tokio::join!(desk.get(&open), async {
        until_waiting(&mut superuser, "lumio_operator", 1).await;
        run(
            &mut held,
            "update invoice set status = 'paid', paid_at = now(); commit",
        )
        .await;
    });

    assert_eq!(ok(&reply).as_array().unwrap().len(), 1);
    assert_eq!(reply.body["meta"]["total"], 1);
}

#[tokio::test]
async fn the_invoice_of_a_deleted_shop_is_not_on_the_console() {
    let mut desk = Desk::open(two_shops().await, KOPI_BUDI_FIRST).await;
    let invoice = desk.invoice_of(OTHER_EMAIL).await;
    let path = format!("{INVOICES}/{invoice}");
    ok(&desk.get(&path).await);
    let tenant = desk.tenant_of(OTHER_EMAIL).await;
    let today = desk.wib_date(0).await;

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
    let kept: i64 = scalar(superuser, "select count(*) from invoice").await;
    assert_eq!(kept, 2);

    assert_eq!(desk.list("").await, [BUSINESS]);
    for reply in [
        desk.get(&path).await,
        desk.pay(&invoice, PLAN_MONTHLY_PER_OUTLET, &today).await,
    ] {
        assert_error(&reply, StatusCode::NOT_FOUND, "E-700012", "_root");
    }
}

#[tokio::test]
async fn a_role_without_the_permission_sees_no_invoice_and_pays_none() {
    let mut desk = Desk::open(one_shop().await.0, IN_10_DAYS).await;
    let invoice = desk.invoice_of(EMAIL).await;
    let path = format!("{INVOICES}/{invoice}");
    let today = desk.wib_date(0).await;
    let before = desk.written().await;

    // To confirm a payment shows the invoice, so it needs both permissions.
    desk.staff = desk.p.staff(&["invoices.mark-paid"]).await;
    denied(&desk.get(INVOICES).await);
    denied(&desk.get(&path).await);
    denied(&desk.pay(&invoice, PLAN_MONTHLY_PER_OUTLET, &today).await);

    desk.staff = desk.p.staff(&["invoices.view"]).await;
    ok(&desk.get(INVOICES).await);
    ok(&desk.get(&path).await);
    denied(&desk.pay(&invoice, PLAN_MONTHLY_PER_OUTLET, &today).await);

    assert_eq!(desk.written().await, before);
}

#[tokio::test]
async fn the_console_pays_as_the_command_does_and_the_log_says_who_paid_what() {
    // Two shops that lapsed at the same instant. A payment of a read-only shop moves the period.
    let mut desk = Desk::open(two_shops().await, FORTY_DAYS_AGO).await;
    let invoice = desk.invoice_of(EMAIL).await;
    let tenant = desk.tenant_of(EMAIL).await;
    let yesterday = desk.wib_date(-1).await;
    let total = 2 * PLAN_MONTHLY_PER_OUTLET;

    let reply = desk.pay(&invoice, total, &yesterday).await;

    // The answer is the invoice as the payment left it.
    let paid = ok(&reply);
    assert_eq!(paid["status"], "paid");
    assert_eq!(paid["paymentReference"], REFERENCE);
    assert_eq!(paid["tenant"]["subscriptionStatus"]["state"], "active");
    let midnight_in_wib = desk
        .scalar(&format!(
            "select (date '{yesterday}' - 1) || 'T17:00:00.000Z'"
        ))
        .await;
    assert_eq!(paid["paidAt"], midnight_in_wib);
    assert_eq!(paid["periodStart"], midnight_in_wib);
    let read_again = desk.get(&format!("{INVOICES}/{invoice}")).await;
    assert_eq!(paid, ok(&read_again));

    let entry = desk
        .scalar(&format!(
            "select (to_jsonb(a) - array['id', 'at'])::text from platform_audit a
             where a.tenant_id = '{tenant}'"
        ))
        .await;
    assert_eq!(
        serde_json::from_str::<Value>(&entry).unwrap(),
        json!({
            "actor": desk.staff.name,
            "staff_id": desk.staff.id.to_string(),
            "action": "invoice.mark_paid",
            "tenant_id": tenant,
            "tenant_name": BUSINESS,
            "invoice_number": paid["number"],
            "details": {"total": total, "paidOn": yesterday, "reference": REFERENCE},
        })
    );

    // The other shop pays by the command, and then the two differ only in who they are.
    let other = desk.number_of(OTHER_EMAIL).await;
    let command = MarkInvoicePaid::new(&other, &yesterday, COMMAND_STAFF, Some(REFERENCE)).unwrap();
    mark_invoice_paid(&desk.p.db.url("lumio_operator"), &command)
        .await
        .unwrap();
    let rows: Vec<String> = sqlx::query_scalar(
        "select jsonb_build_object(
             'invoice', to_jsonb(i) - array['tenant_id', 'id', 'number', 'buyer_name',
                                            'created_at', 'updated_at'],
             'subscription', to_jsonb(s) - array['tenant_id', 'created_at', 'updated_at']
         )::text
         from invoice i join subscription s using (tenant_id)",
    )
    .fetch_all(&mut desk.p.superuser)
    .await
    .unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0], rows[1]);

    // A repeat, as after an answer that got lost.
    let before = desk.written().await;
    let repeat = desk.pay(&invoice, total, &yesterday).await;
    assert_error(&repeat, StatusCode::CONFLICT, "E-700013", "_root");
    assert_eq!(desk.written().await, before);
}

#[tokio::test]
async fn a_total_that_changed_after_it_was_shown_is_not_paid() {
    let (f, owner) = one_shop().await;
    let mut desk = Desk::open(f, IN_10_DAYS).await;
    let invoice = desk.invoice_of(EMAIL).await;
    let path = format!("{INVOICES}/{invoice}");
    let shown = ok(&desk.get(&path).await)["total"].as_i64().unwrap();
    let today = desk.wib_date(0).await;
    // The next run of the job adds the new outlet to the invoice.
    let outlet = json!({"id": id(2), "name": "Cabang", "timeZone": "Asia/Jakarta"});
    let add = post_json_with("/outlets", Some(&owner.cookie), Some(&owner.csrf), &outlet);
    created(&send(&desk.p.app, add).await);

    // The job and then the payment wait for the same lock, and get it in that order. So the
    // invoice still has the old total when the request comes in.
    let mut held = desk.hold_subscription().await;
    let superuser = &mut desk.p.superuser;
    let ((), reply) = tokio::join!(sync(&desk.p.db), async {
        until_waiting(superuser, "lumio_app", 1).await;
        let (reply, ()) = tokio::join!(
            pay_on(&desk.p.app, &desk.staff, &invoice, payment(shown, &today)),
            async {
                until_waiting(superuser, "lumio_operator", 1).await;
                run(&mut held, "commit").await;
            }
        );
        reply
    });

    assert_error(&reply, StatusCode::CONFLICT, "E-700014", "total");
    let written = "select (select count(*) from platform_audit)
        + (select count(current_period_end) from subscription)";
    assert_eq!(scalar::<i64>(&mut desk.p.superuser, written).await, 0);
    let now = desk.get(&path).await;
    assert_eq!(ok(&now)["status"], "open");
    assert_eq!(ok(&now)["total"], 2 * shown);
    // What the shop is asked to transfer.
    let own = request(Method::GET, "/invoices", Some(&owner.cookie), None);
    let own = send(&desk.p.app, own).await;
    assert_eq!(ok(&own)[0]["total"], ok(&now)["total"]);

    ok(&desk.pay(&invoice, 2 * shown, &today).await);
}

#[tokio::test]
async fn two_consoles_and_the_command_at_once_pay_an_invoice_once() {
    let mut desk = Desk::open(one_shop().await.0, IN_10_DAYS).await;
    let invoice = desk.invoice_of(EMAIL).await;
    let number = desk.number_of(EMAIL).await;
    let today = desk.wib_date(0).await;
    // One app has one connection to pay with, so a second payment at once needs a second app.
    let other_app = app_with_console(&desk.p.db);
    let other_staff = desk.p.staff(&["invoices.view", "invoices.mark-paid"]).await;
    let command = MarkInvoicePaid::new(&number, &today, COMMAND_STAFF, None).unwrap();
    let url = desk.p.db.url("lumio_operator");
    let body = payment(PLAN_MONTHLY_PER_OUTLET, &today);

    let mut held = desk.hold_subscription().await;
    let (one, other, command, ()) = tokio::join!(
        pay_on(&desk.p.app, &desk.staff, &invoice, body.clone()),
        pay_on(&other_app, &other_staff, &invoice, body.clone()),
        mark_invoice_paid(&url, &command),
        async {
            until_waiting(&mut desk.p.superuser, "lumio_operator", 3).await;
            run(&mut held, "commit").await;
        }
    );

    let mut paid = 0;
    for reply in [one, other] {
        if reply.status == StatusCode::OK {
            paid += 1;
        } else {
            assert_error(&reply, StatusCode::CONFLICT, "E-700013", "_root");
        }
    }
    match command {
        Ok(_) => paid += 1,
        Err(MarkPaidError::NotOpen) => {}
        Err(error) => panic!("{error}"),
    }
    assert_eq!(paid, 1);
    let entries: i64 = scalar(&mut desk.p.superuser, "select count(*) from platform_audit").await;
    assert_eq!(entries, 1);
}

#[tokio::test]
async fn a_payment_that_breaks_a_rule_writes_nothing() {
    let mut desk = Desk::open(one_shop().await.0, IN_10_DAYS).await;
    let invoice = desk.invoice_of(EMAIL).await;
    let total = PLAN_MONTHLY_PER_OUTLET;
    let today = desk.wib_date(0).await;
    // A day further than the rule needs, for a run in which midnight in WIB passes.
    let after_today = desk.wib_date(2).await;
    let before_the_issue = desk.wib_date(-5).await;
    let before = desk.written().await;

    let reply = desk.pay(&invoice, total, &after_today).await;
    assert_error(&reply, StatusCode::BAD_REQUEST, "E-700015", "paidOn");
    let reply = desk.pay(&invoice, total, &before_the_issue).await;
    assert_error(&reply, StatusCode::BAD_REQUEST, "E-700016", "paidOn");
    bad_body(&desk.pay(&invoice, total, "2026-02-30").await, "paidOn");
    // Without the total nothing would be compared.
    for body in [
        json!({"paidOn": today}),
        json!({"total": null, "paidOn": today}),
    ] {
        bad_body(&desk.pay_with(&invoice, body).await, "_root");
    }
    let mut long = payment(total, &today);
    long["reference"] = json!("R".repeat(65));
    bad_body(&desk.pay_with(&invoice, long).await, "reference");
    let reply = desk.pay(UNKNOWN_ID, total, &today).await;
    assert_error(&reply, StatusCode::NOT_FOUND, "E-700012", "_root");
    assert_eq!(desk.written().await, before);

    // A shop that lapsed 45 days ago. A transfer from before that pays the month that followed.
    run(
        &mut desk.p.superuser,
        "update subscription set trial_ends_at = now() - interval '45 days';
         update invoice set issued_at = s.trial_ends_at - interval '14 days',
             due_at = s.trial_ends_at, period_start = s.trial_ends_at,
             period_end = s.trial_ends_at + interval '1 month'
         from subscription s",
    )
    .await;
    let before_the_lapse = desk.wib_date(-50).await;
    let before = desk.written().await;
    let reply = desk.pay(&invoice, total, &before_the_lapse).await;
    assert_error(&reply, StatusCode::CONFLICT, "E-700017", "_root");
    assert_eq!(desk.written().await, before);
}
