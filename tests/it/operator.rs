// The command of Lumio staff that marks an invoice paid (`docs/contract/billing.md`, "Mark invoice
// paid"), through the library and through the built binary. Dates are shifted from the database's
// own `now()`, as `tests/it/billing.rs` does, and an exact instant is named inside one transaction.

use std::{
    process::{Command, Output},
    time::Duration,
};

use lumio_api::{
    db::{
        TenantTx,
        entity::subscription,
        operator::{InvalidInput, MarkInvoicePaid, MarkPaidError, MarkedPaid, mark_invoice_paid},
    },
    sync_invoices,
};
use sea_orm::{
    EntityTrait,
    prelude::{TimeDateTimeWithTimeZone, Uuid},
};
use serde_json::{Value, json};

use crate::common::{
    BUSINESS, EMAIL, PLAN_MONTHLY_PER_OUTLET, SignedIn, billing,
    fixture::{Fixture, id, ok},
    in_wib, run, sign_up, until_waiting,
};

const STAFF: &str = "Rina Operator";
const REFERENCE: &str = "TRF-0001";
const OTHER_EMAIL: &str = "budi@kopibudi.example";
const OPERATOR_URL: &str = "LUMIO_OPERATOR_DATABASE_URL";
const WINDOW: Duration = Duration::from_secs(14 * 86_400);
// A trial that ends in 10 days, inside the 14 days before which the job issues the invoice.
const TRIAL_IN_10_DAYS: &str = "trial_ends_at = date_trunc('second', now()) + interval '10 days'";
// Every function that lumio_operator may execute, with the columns it returns.
const OPERATOR_FUNCTIONS: [&str; 14] = [
    "operator_extend_tenant: text",
    "operator_invoice_total: bigint",
    "operator_invoices: \
     TABLE(id uuid, number text, status text, billing_interval text, \
     period_start timestamp with time zone, period_end timestamp with time zone, \
     issued_at timestamp with time zone, due_at timestamp with time zone, \
     paid_at timestamp with time zone, payment_reference text, buyer_name text, \
     tenant_name text, subscription_tenant_id uuid, \
     subscription_trial_ends_at timestamp with time zone, \
     subscription_current_period_start timestamp with time zone, \
     subscription_current_period_end timestamp with time zone, subscription_billing_interval text, \
     subscription_created_at timestamp with time zone, \
     subscription_updated_at timestamp with time zone, \
     subscription_suspended_at timestamp with time zone, \
     subscription_suspension_ended_at timestamp with time zone, \
     subscription_grace_extended_to timestamp with time zone)",
    "operator_mark_invoice_paid: \
     TABLE(outcome text, tenant uuid, period_from text, period_to text)",
    "operator_suspend_tenant: text",
    "operator_tenant_extension: TABLE(days integer, at text, actor_name text)",
    "operator_tenant_has_till: boolean",
    "operator_tenant_outlets: TABLE(id uuid, name text, is_active boolean)",
    "operator_tenant_owners: TABLE(name text, email text)",
    "operator_tenant_suspension: TABLE(at text, actor_name text, reason text)",
    "operator_tenant_tills: \
     TABLE(id uuid, name text, outlet_id uuid, outlet_name text, \
     last_contact_at timestamp with time zone, failed_operations integer)",
    "operator_tenants: \
     TABLE(name text, created_at timestamp with time zone, subscription_tenant_id uuid, \
     subscription_trial_ends_at timestamp with time zone, \
     subscription_current_period_start timestamp with time zone, \
     subscription_current_period_end timestamp with time zone, subscription_billing_interval text, \
     subscription_created_at timestamp with time zone, \
     subscription_updated_at timestamp with time zone, \
     subscription_suspended_at timestamp with time zone, \
     subscription_suspension_ended_at timestamp with time zone, \
     subscription_grace_extended_to timestamp with time zone, \
     grace_ends_before timestamp with time zone)",
    "operator_till_failed_operations: \
     TABLE(id uuid, device_id uuid, device_name text, outlet_id uuid, outlet_name text, \
     failed_at timestamp with time zone, code text)",
    "operator_unsuspend_tenant: text",
];
// Every right of lumio_operator on a table, with the columns where it does not have the whole table.
// It cannot change or delete an entry of the log, make a second Owner role or change an email.
const OPERATOR_TABLE_RIGHTS: [&str; 6] = [
    "platform_audit: insert(actor action staff_id details), select",
    "platform_recovery_code: delete, insert, select",
    "platform_role: delete, insert(id name permissions create_hash), select, \
     update(name permissions)",
    "platform_session: delete, insert, select, update(idle_expires_at)",
    "platform_setup_link: delete, insert, select, update(token_hash totp_seed expires_at)",
    "platform_staff: delete, insert(id email name role_id create_hash), select, \
     update(name role_id password_hash totp_seed totp_last_step failed_sign_ins locked_until)",
];

// A time as the API writes it: in UTC, with milliseconds.
fn time_sql(expression: &str) -> String {
    format!(r#"to_char(({expression}) at time zone 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.MS"Z"')"#)
}

// Midnight in WIB (UTC+7, no daylight saving) of a date, worked out in UTC.
fn wib_midnight_sql(date: &str) -> String {
    format!("(timestamp '{date}' - interval '7 hours') at time zone 'UTC'")
}

fn request(number: &str, paid_on: &str) -> MarkInvoicePaid {
    MarkInvoicePaid::new(number, paid_on, STAFF, Some(REFERENCE)).unwrap()
}

fn sqlstate(error: &sqlx::Error) -> Option<String> {
    error
        .as_database_error()
        .and_then(|error| error.code())
        .map(|code| code.to_string())
}

struct Shop {
    f: Fixture,
    owner: SignedIn,
}

impl Shop {
    // A business with `outlets` outlets, signed in as its owner.
    async fn start(outlets: u32) -> Self {
        let mut f = Fixture::signed_up().await;
        // Whole seconds, so an expected time is exact to the millisecond.
        f.run("update subscription set trial_ends_at = date_trunc('second', trial_ends_at)")
            .await;
        let owner = f.sign_in(EMAIL).await;
        for number in 1..=outlets {
            f.add_outlet(&owner, number, &format!("Outlet {number}"))
                .await;
        }
        Self { f, owner }
    }

    // A business whose trial ends in 10 days and whose invoice is issued, and its number.
    async fn with_invoice(outlets: u32) -> (Self, String) {
        let mut shop = Self::start(outlets).await;
        let number = shop.issue(TRIAL_IN_10_DAYS).await;
        (shop, number)
    }

    async fn now(&mut self) -> TimeDateTimeWithTimeZone {
        self.f.scalar("select now()").await
    }

    // Runs the job at `now` and returns how many tenants it wrote for.
    async fn sync(&self, now: TimeDateTimeWithTimeZone) -> i64 {
        sync_invoices(&self.f.db.database(), billing().prices, now)
            .await
            .unwrap()
    }

    // The start of the open invoice, as the API writes it.
    async fn open_start(&mut self) -> String {
        self.f
            .scalar(&format!(
                "select {} from invoice where status = 'open'",
                time_sql("period_start")
            ))
            .await
    }

    // Sets the subscription, lets the job issue the invoice at the database clock, and makes the
    // invoice 3 days old, so a payment date from 3 days ago on is not before it. Returns its
    // number.
    async fn issue(&mut self, set: &str) -> String {
        self.f.run(&format!("update subscription set {set}")).await;
        let now = self.now().await;
        assert_eq!(self.sync(now).await, 1);
        self.f
            .run("update invoice set issued_at = now() - interval '3 days'")
            .await;
        self.f
            .scalar("select number from invoice where status = 'open'")
            .await
    }

    // A date in WIB, `days` from today, as `YYYY-MM-DD`.
    async fn wib_date(&mut self, days: i32) -> String {
        self.f
            .scalar(&format!(
                "select to_char((now() at time zone 'Asia/Jakarta')::date + {days}, 'YYYY-MM-DD')"
            ))
            .await
    }

    async fn pay(&self, number: &str, paid_on: &str) -> Result<MarkedPaid, MarkPaidError> {
        mark_invoice_paid(&self.f.db.url("lumio_operator"), &request(number, paid_on)).await
    }

    // A time column of the one row of the table, as the API writes it.
    async fn time_of(&mut self, table: &str, column: &str) -> String {
        self.f
            .scalar(&format!("select {} from {table}", time_sql(column)))
            .await
    }

    // An expression that is one time, as the API writes it.
    async fn time_text(&mut self, expression: &str) -> String {
        self.f
            .scalar(&format!("select {}", time_sql(expression)))
            .await
    }

    async fn status(&self) -> Value {
        ok(&self.f.get("/subscription/status", &self.owner).await).clone()
    }

    // The next start, as the job reads it.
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

    // Everything a payment writes for the tenant, as text, so a refusal can show it left nothing
    // behind and a payment of another tenant can show it touched nothing here.
    async fn rows(&mut self, tenant: &str) -> String {
        self.f
            .scalar(&format!(
                "select jsonb_build_object(
                     'subscription',
                     (select jsonb_agg(to_jsonb(s)) from subscription s where s.tenant_id = '{tenant}'),
                     'invoices',
                     (select jsonb_agg(to_jsonb(i)) from invoice i where i.tenant_id = '{tenant}'),
                     'lines',
                     (select jsonb_agg(to_jsonb(l)) from invoice_line l where l.tenant_id = '{tenant}'),
                     'audit',
                     (select jsonb_agg(to_jsonb(a)) from platform_audit a where a.tenant_id = '{tenant}')
                 )::text"
            ))
            .await
    }

    // Calls the function inside one transaction that stays open, with the subscription and the
    // start of the open invoice moved first. The function reads `now()` of that transaction, so
    // the instants in `subscription` and `start` are named relative to it, to the microsecond.
    // The caller checks what was left and then rolls back.
    async fn pay_in_transaction(
        &mut self,
        number: &str,
        subscription: &str,
        start: &str,
    ) -> (String, Option<String>, Option<String>) {
        self.f.run("begin").await;
        self.f
            .run(&format!("update subscription set {subscription}"))
            .await;
        self.f
            .run(&format!(
                "update invoice set period_start = {start}, due_at = {start},
                     period_end = {}",
                in_wib(start, "1 month")
            ))
            .await;
        let paid_on: String = self
            .f
            .scalar("select to_char(now() at time zone 'Asia/Jakarta', 'YYYY-MM-DD')")
            .await;
        self.f.run("set local role lumio_operator").await;
        let row = sqlx::query_as(
            "select outcome, period_from, period_to
             from operator_mark_invoice_paid($1, $2::date, null, $3)",
        )
        .bind(number)
        .bind(paid_on)
        .bind(STAFF)
        .fetch_one(&mut self.f.superuser)
        .await
        .unwrap();
        self.f.run("reset role").await;
        row
    }
}

#[tokio::test]
async fn paying_in_the_trial_gives_the_period_that_starts_where_the_trial_ends() {
    let (mut shop, number) = Shop::with_invoice(2).await;
    let paid_on = shop.wib_date(-1).await;

    let marked = shop.pay(&number, &paid_on).await.unwrap();

    let trial_end = shop.time_of("subscription", "trial_ends_at").await;
    let invoice_end = shop.time_of("invoice", "period_end").await;
    assert_eq!(marked.tenant_id.to_string(), shop.f.tenant().await);
    assert_eq!(marked.period_start, trial_end);
    assert_eq!(marked.period_end, invoice_end);
    assert_eq!(
        shop.time_of("subscription", "current_period_start").await,
        trial_end
    );
    assert_eq!(
        shop.time_of("subscription", "current_period_end").await,
        invoice_end
    );
    // The invoice keeps its period, and its paid_at is midnight in WIB of the date.
    assert_eq!(shop.time_of("invoice", "period_start").await, trial_end);
    assert_eq!(shop.time_of("invoice", "period_end").await, invoice_end);
    assert_eq!(
        shop.time_of("invoice", "paid_at").await,
        shop.time_text(&wib_midnight_sql(&paid_on)).await
    );
    assert_eq!(
        shop.f
            .scalar::<String>("select status || ' ' || payment_reference from invoice")
            .await,
        format!("paid {REFERENCE}")
    );
    // The tenant never chose an interval, and now holds the one it paid for.
    assert_eq!(
        shop.f
            .scalar::<String>("select billing_interval from subscription")
            .await,
        "monthly"
    );
    // Paying does not end the trial. It ends in active, when the paid period starts.
    let status = shop.status().await;
    assert_eq!(status["state"], "trial");
    assert_eq!(status["stateEndsAt"], trial_end);
}

#[tokio::test]
async fn paying_in_grace_makes_the_tenant_active_from_the_end_of_the_trial() {
    let mut shop = Shop::start(1).await;
    let number = shop
        .issue("trial_ends_at = date_trunc('second', now()) - interval '2 days'")
        .await;
    assert_eq!(shop.status().await["state"], "grace");
    let paid_on = shop.wib_date(0).await;

    let marked = shop.pay(&number, &paid_on).await.unwrap();

    let trial_end = shop.time_of("subscription", "trial_ends_at").await;
    assert_eq!(marked.period_start, trial_end);
    assert_eq!(
        shop.time_of("subscription", "current_period_start").await,
        trial_end
    );
    let status = shop.status().await;
    assert_eq!(status["state"], "active");
    assert_eq!(status["changedAt"], trial_end);
    assert_eq!(
        status["stateEndsAt"],
        shop.time_of("invoice", "period_end").await
    );
}

#[tokio::test]
async fn paying_while_active_keeps_the_start_and_moves_the_end_by_one_interval() {
    let mut shop = Shop::start(1).await;
    let number = shop
        .issue(
            "trial_ends_at = date_trunc('second', now()) - interval '60 days',
             current_period_start = date_trunc('second', now()) - interval '20 days',
             current_period_end = date_trunc('second', now()) + interval '10 days'",
        )
        .await;
    let start = shop.time_of("subscription", "current_period_start").await;
    let old_end = shop.time_of("subscription", "current_period_end").await;
    let new_end: String = shop
        .f
        .scalar(&format!(
            "select {} from subscription",
            time_sql(&in_wib("current_period_end", "1 month"))
        ))
        .await;
    let paid_on = shop.wib_date(-1).await;

    shop.pay(&number, &paid_on).await.unwrap();

    assert_eq!(shop.time_of("invoice", "period_start").await, old_end);
    assert_eq!(shop.time_of("invoice", "period_end").await, new_end);
    assert_eq!(
        shop.time_of("subscription", "current_period_start").await,
        start
    );
    assert_eq!(
        shop.time_of("subscription", "current_period_end").await,
        new_end
    );
    let status = shop.status().await;
    assert_eq!(status["state"], "active");
    assert_eq!(status["changedAt"], start);
    assert_eq!(status["stateEndsAt"], new_end);

    // The next invoice comes 14 days before the new end, and not a second sooner.
    let next = shop.start_of_next().await;
    assert_eq!(shop.sync(next - WINDOW - Duration::from_secs(1)).await, 0);
    assert_eq!(shop.sync(next - WINDOW).await, 1);
    assert_eq!(shop.open_start().await, new_end);
}

#[tokio::test]
async fn paying_in_read_only_moves_the_period_to_the_payment_date() {
    for (interval, added) in [("monthly", "1 month"), ("yearly", "1 year")] {
        let mut shop = Shop::start(1).await;
        let number = shop
            .issue(&format!(
                "billing_interval = '{interval}',
                 trial_ends_at = date_trunc('second', now()) - interval '40 days'"
            ))
            .await;
        assert_eq!(shop.status().await["state"], "read_only");
        let paid_on = shop.wib_date(-1).await;

        let marked = shop.pay(&number, &paid_on).await.unwrap();

        let start = shop.time_text(&wib_midnight_sql(&paid_on)).await;
        let end = shop
            .time_text(&format!(
                "(({}) at time zone 'Asia/Jakarta' + interval '{added}') at time zone 'Asia/Jakarta'",
                wib_midnight_sql(&paid_on)
            ))
            .await;
        assert_eq!(
            (marked.period_start.as_str(), marked.period_end.as_str()),
            (start.as_str(), end.as_str())
        );
        // The invoice moves with the subscription, and its paid_at is the same midnight.
        assert_eq!(shop.time_of("invoice", "period_start").await, start);
        for (table, column) in [
            ("invoice", "period_end"),
            ("subscription", "current_period_end"),
        ] {
            assert_eq!(shop.time_of(table, column).await, end, "{table}");
        }
        assert_eq!(
            shop.time_of("subscription", "current_period_start").await,
            start
        );
        assert_eq!(shop.time_of("invoice", "paid_at").await, start);
        let status = shop.status().await;
        assert_eq!(status["state"], "active", "{interval}");
        assert_eq!(status["changedAt"], start);
        assert_eq!(status["stateEndsAt"], end);

        // The next invoice comes 14 days before the new end, and none is ever issued for the old
        // start.
        let next = shop.start_of_next().await;
        assert_eq!(shop.sync(next - WINDOW - Duration::from_secs(1)).await, 0);
        assert_eq!(shop.sync(next - WINDOW).await, 1);
        assert_eq!(shop.open_start().await, end);
        assert_eq!(shop.f.count("invoice").await, 2);
    }
}

#[tokio::test]
async fn a_second_payment_of_an_invoice_or_a_payment_of_no_invoice_is_refused_and_writes_nothing() {
    let (mut shop, number) = Shop::with_invoice(1).await;
    let tenant = shop.f.tenant().await;
    let paid_on = shop.wib_date(0).await;
    shop.pay(&number, &paid_on).await.unwrap();
    let after = shop.rows(&tenant).await;

    assert!(matches!(
        shop.pay(&number, &paid_on).await,
        Err(MarkPaidError::NotOpen)
    ));
    assert!(matches!(
        shop.pay("INV-999999", &paid_on).await,
        Err(MarkPaidError::NotFound)
    ));
    // The number is matched as it is written.
    assert!(matches!(
        shop.pay(&number.to_lowercase(), &paid_on).await,
        Err(MarkPaidError::NotFound)
    ));
    assert_eq!(shop.rows(&tenant).await, after);
}

#[tokio::test]
async fn two_payments_at_once_pay_the_invoice_once() {
    let (mut shop, number) = Shop::with_invoice(1).await;
    let paid_on = shop.wib_date(0).await;

    let (first, second) = tokio::join!(shop.pay(&number, &paid_on), shop.pay(&number, &paid_on));

    let results = [first, second];
    assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
    assert_eq!(
        results
            .iter()
            .filter(|result| matches!(result, Err(MarkPaidError::NotOpen)))
            .count(),
        1
    );
    assert_eq!(shop.f.count("platform_audit").await, 1);
}

// The boundaries of the state rule, one instant each. The SQL has its own copy of the rule and of
// the 7 days of grace (`GRACE` in `src/api/subscription.rs`).

#[tokio::test]
async fn one_microsecond_before_the_grace_ends_the_period_starts_where_the_last_one_ended() {
    let (mut shop, number) = Shop::with_invoice(1).await;
    let end = "now() - interval '168 hours' + interval '1 microsecond'";

    let (outcome, from, to) = shop
        .pay_in_transaction(
            &number,
            &format!(
                "trial_ends_at = now() - interval '90 days',
                 current_period_start = ({end}) - interval '30 days',
                 current_period_end = {end}"
            ),
            end,
        )
        .await;

    let expected = shop.time_text(end).await;
    assert_eq!(outcome, "paid");
    assert_eq!(from, Some(expected.clone()));
    assert_eq!(
        shop.time_of("subscription", "current_period_start").await,
        expected
    );
    assert_eq!(shop.time_of("invoice", "period_start").await, expected);
    assert_eq!(
        Some(shop.time_of("subscription", "current_period_end").await),
        to
    );
    shop.f.run("rollback").await;
}

#[tokio::test]
async fn when_the_grace_ends_to_the_instant_the_period_starts_at_the_payment_date() {
    let (mut shop, number) = Shop::with_invoice(1).await;
    let end = "now() - interval '168 hours'";

    let (outcome, from, to) = shop
        .pay_in_transaction(
            &number,
            &format!(
                "trial_ends_at = now() - interval '90 days',
                 current_period_start = ({end}) - interval '30 days',
                 current_period_end = {end}"
            ),
            end,
        )
        .await;

    // Today in WIB, which is later than the end 7 days ago.
    let today = "(date_trunc('day', now() at time zone 'UTC' + interval '7 hours')
                  - interval '7 hours') at time zone 'UTC'";
    let start = shop.time_text(today).await;
    assert_eq!(outcome, "paid");
    assert_eq!(from, Some(start.clone()));
    assert_eq!(
        shop.time_of("subscription", "current_period_start").await,
        start
    );
    assert_eq!(shop.time_of("invoice", "period_start").await, start);
    assert_eq!(shop.time_text(&in_wib(today, "1 month")).await, to.unwrap());
    shop.f.run("rollback").await;
}

#[tokio::test]
async fn one_microsecond_before_the_period_ends_the_tenant_is_active_and_keeps_its_start() {
    let (mut shop, number) = Shop::with_invoice(1).await;
    let end = "now() + interval '1 microsecond'";
    let start = format!("({end}) - interval '30 days'");

    let (outcome, from, to) = shop
        .pay_in_transaction(
            &number,
            &format!(
                "trial_ends_at = now() - interval '90 days',
                 current_period_start = {start}, current_period_end = {end}"
            ),
            end,
        )
        .await;

    assert_eq!(outcome, "paid");
    assert_eq!(from, Some(shop.time_text(end).await));
    assert_eq!(
        shop.time_of("subscription", "current_period_start").await,
        shop.time_text(&start).await
    );
    assert_eq!(
        Some(shop.time_of("subscription", "current_period_end").await),
        to
    );
    shop.f.run("rollback").await;
}

#[tokio::test]
async fn one_microsecond_before_the_trial_ends_the_period_starts_in_the_future() {
    let (mut shop, number) = Shop::with_invoice(1).await;
    let end = "now() + interval '1 microsecond'";

    let (outcome, from, to) = shop
        .pay_in_transaction(
            &number,
            &format!(
                "trial_ends_at = {end},
                 current_period_start = null, current_period_end = null"
            ),
            end,
        )
        .await;

    assert_eq!(outcome, "paid");
    assert_eq!(from, Some(shop.time_text(end).await));
    assert!(
        shop.f
            .scalar::<bool>("select current_period_start > now() from subscription")
            .await
    );
    assert_eq!(
        Some(shop.time_of("subscription", "current_period_end").await),
        to
    );
    shop.f.run("rollback").await;
}

#[tokio::test]
async fn a_transfer_date_after_today_or_before_the_invoice_was_issued_is_refused() {
    let (mut shop, number) = Shop::with_invoice(1).await;
    let tenant = shop.f.tenant().await;
    let before = shop.rows(&tenant).await;

    let tomorrow = shop.wib_date(1).await;
    assert!(matches!(
        shop.pay(&number, &tomorrow).await,
        Err(MarkPaidError::PaidOnInFuture)
    ));
    // The invoice was issued 3 days ago.
    let before_issue = shop.wib_date(-4).await;
    assert!(matches!(
        shop.pay(&number, &before_issue).await,
        Err(MarkPaidError::PaidOnBeforeIssue)
    ));
    assert_eq!(shop.rows(&tenant).await, before);

    // The day it was issued is the first one allowed.
    let issue_day = shop.wib_date(-3).await;
    shop.pay(&number, &issue_day).await.unwrap();
}

#[test]
fn the_input_is_checked_without_a_database() {
    let new = |number: &str, paid_on: &str, staff: &str, reference: Option<&str>| {
        MarkInvoicePaid::new(number, paid_on, staff, reference)
    };
    let staff_of = |staff: &str| new("INV-100001", "2026-12-21", staff, None);
    assert!(staff_of("Rina").is_ok());
    assert!(staff_of(&"a".repeat(100)).is_ok());
    for staff in [
        "",
        " ",
        " Rina",
        "Rina ",
        "Rina\nOperator",
        "Rina\u{7}",
        &"a".repeat(101),
    ] {
        assert_eq!(staff_of(staff), Err(InvalidInput::Staff), "{staff:?}");
    }

    let reference_of = |reference: &str| new("INV-100001", "2026-12-21", STAFF, Some(reference));
    assert!(reference_of(&"r".repeat(64)).is_ok());
    for reference in ["", " ", "a\tb", &"r".repeat(65)] {
        assert_eq!(
            reference_of(reference),
            Err(InvalidInput::Reference),
            "{reference:?}"
        );
    }

    let number_of = |number: &str| new(number, "2026-12-21", STAFF, None);
    assert!(number_of(&"N".repeat(32)).is_ok());
    for number in ["", " INV-1", "INV-1\n", &"N".repeat(33)] {
        assert_eq!(number_of(number), Err(InvalidInput::Number), "{number:?}");
    }

    let date_of = |paid_on: &str| new("INV-100001", paid_on, STAFF, None);
    // Only the shape is checked here. A day that does not exist is for the database.
    for paid_on in ["2026-12-21", "2026-02-30", "0000-12-21"] {
        assert!(date_of(paid_on).is_ok(), "{paid_on}");
    }
    for paid_on in [
        "2026-2-3",
        "20261221",
        "2026/12/21",
        " 2026-12-21",
        "2026-12-21 ",
        "today",
        "",
    ] {
        assert_eq!(date_of(paid_on), Err(InvalidInput::PaidOn), "{paid_on:?}");
    }
}

#[tokio::test]
async fn a_payment_changes_nothing_of_another_tenant() {
    let (mut shop, number) = Shop::with_invoice(1).await;
    let mine = shop.f.tenant().await;
    sign_up(&shop.f.app, &mut shop.f.inbox, OTHER_EMAIL).await;
    let other = shop.f.sign_in(OTHER_EMAIL).await;
    shop.f.add_outlet(&other, 11, "Cabang").await;
    let theirs: String = shop
        .f
        .scalar(&format!(
            "select id::text from tenant where id::text <> '{mine}'"
        ))
        .await;
    shop.f
        .run(&format!(
            "update subscription set trial_ends_at = date_trunc('second', now()) + interval '10 days'
             where tenant_id = '{theirs}'"
        ))
        .await;
    let now = shop.now().await;
    assert_eq!(shop.sync(now).await, 1);
    let theirs_before = shop.rows(&theirs).await;
    assert!(theirs_before.contains("INV-"), "{theirs_before}");
    let mine_before = shop.rows(&mine).await;
    let paid_on = shop.wib_date(0).await;

    shop.pay(&number, &paid_on).await.unwrap();

    assert_eq!(shop.rows(&theirs).await, theirs_before);
    assert_ne!(shop.rows(&mine).await, mine_before);
}

#[tokio::test]
async fn the_log_says_who_paid_what_and_no_tenant_can_read_it() {
    let (mut shop, number) = Shop::with_invoice(2).await;
    let paid_on = shop.wib_date(-1).await;

    shop.pay(&number, &paid_on).await.unwrap();

    let entries: String = shop
        .f
        .scalar("select jsonb_agg(to_jsonb(a) - array['id', 'at'])::text from platform_audit a")
        .await;
    assert_eq!(
        serde_json::from_str::<Value>(&entries).unwrap(),
        json!([{
            "actor": STAFF,
            // The command names a person and has no account of the console.
            "staff_id": null,
            "action": "invoice.mark_paid",
            "tenant_id": shop.f.tenant().await,
            "tenant_name": BUSINESS,
            "invoice_number": number,
            "details": {
                "total": 2 * PLAN_MONTHLY_PER_OUTLET,
                "paidOn": paid_on,
                "reference": REFERENCE,
            },
        }])
    );
    assert!(
        shop.f
            .scalar::<bool>(
                "select at between now() - interval '1 minute' and now() from platform_audit"
            )
            .await
    );
    let mut app = shop.f.db.connect("lumio_app").await;
    let error = sqlx::query("select * from platform_audit")
        .fetch_all(&mut app)
        .await
        .unwrap_err();
    assert_eq!(sqlstate(&error).as_deref(), Some("42501"));
}

#[tokio::test]
async fn the_operator_role_reaches_its_functions_and_the_tables_of_lumio_staff_only() {
    let (mut shop, number) = Shop::with_invoice(1).await;

    // Nothing else in the public schema is open to it: no table or column of a tenant, no sequence,
    // no other function, and no temporary table. The rights that every role has count as well.
    let table_rights: Vec<String> = sqlx::query_scalar(
        "select c.relname::text || ': ' || string_agg(x.what, ', ' order by x.what collate \"C\")
         from pg_class c
         cross join lateral (
             select p.name as what
             from unnest(array['select', 'insert', 'update', 'delete', 'truncate', 'references',
                               'trigger', 'maintain']) as p (name)
             where has_table_privilege('lumio_operator', c.oid, p.name)
             union all
             select p.name || '(' || string_agg(a.attname, ' ' order by a.attnum) || ')'
             from unnest(array['select', 'insert', 'update', 'references']) as p (name)
             join pg_attribute a on a.attrelid = c.oid and not a.attisdropped
             where has_column_privilege('lumio_operator', c.oid, a.attnum, p.name)
               and not has_table_privilege('lumio_operator', c.oid, p.name)
             group by p.name
         ) x
         where c.relnamespace = 'public'::regnamespace and c.relkind in ('r', 'p', 'v', 'm', 'f')
         group by c.relname
         order by c.relname",
    )
    .fetch_all(&mut shop.f.superuser)
    .await
    .unwrap();
    assert_eq!(table_rights, OPERATOR_TABLE_RIGHTS);
    let sequences: Vec<String> = sqlx::query_scalar(
        "select c.relname::text from pg_class c
         where c.relnamespace = 'public'::regnamespace
           -- The planner may check the privilege before the kind, which fails on a table.
           and case when c.relkind = 'S'
                    then has_sequence_privilege('lumio_operator', c.oid, 'usage, select, update')
                    else false end
         order by 1",
    )
    .fetch_all(&mut shop.f.superuser)
    .await
    .unwrap();
    assert_eq!(sequences, Vec::<String>::new());
    let functions: Vec<String> = sqlx::query_scalar(
        "select p.proname::text || ': ' || pg_get_function_result(p.oid) from pg_proc p
         where p.pronamespace = 'public'::regnamespace
           and has_function_privilege('lumio_operator', p.oid, 'execute')
         order by 1",
    )
    .fetch_all(&mut shop.f.superuser)
    .await
    .unwrap();
    assert_eq!(functions, OPERATOR_FUNCTIONS);
    assert!(
        !shop
            .f
            .scalar::<bool>(
                "select has_database_privilege('lumio_operator', current_database(), 'temp')"
            )
            .await
    );

    let mut operator = shop.f.db.connect("lumio_operator").await;
    for sql in [
        "update invoice set status = 'paid'",
        "select * from invoice",
        "select * from subscription",
        "delete from platform_audit",
    ] {
        let error = sqlx::raw_sql(sql).execute(&mut operator).await.unwrap_err();
        assert_eq!(sqlstate(&error).as_deref(), Some("42501"), "{sql}");
    }

    // The app role cannot run the function either.
    let mut app = shop.f.db.connect("lumio_app").await;
    let error = sqlx::query("select * from operator_mark_invoice_paid($1, current_date, null, $2)")
        .bind(&number)
        .bind(STAFF)
        .fetch_all(&mut app)
        .await
        .unwrap_err();
    assert_eq!(sqlstate(&error).as_deref(), Some("42501"));
}

#[tokio::test]
async fn a_url_for_a_role_that_bypasses_row_level_security_is_refused() {
    let (mut shop, number) = Shop::with_invoice(1).await;
    let tenant = shop.f.tenant().await;
    let before = shop.rows(&tenant).await;
    let paid_on = shop.wib_date(0).await;

    for role in ["postgres", "lumio_owner"] {
        let result = mark_invoice_paid(&shop.f.db.url(role), &request(&number, &paid_on)).await;
        let Err(MarkPaidError::Database(error)) = result else {
            panic!("{role}: {result:?}");
        };
        let message = error.to_string();
        assert!(
            message.contains("bypass row-level security"),
            "{role}: {message}"
        );
        assert!(
            message.ends_with("connect as lumio_operator"),
            "{role}: {message}"
        );
    }
    assert_eq!(shop.rows(&tenant).await, before);
}

fn admin(url: Option<&str>, arguments: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_lumio-admin"));
    command.args(arguments).env_remove(OPERATOR_URL);
    if let Some(url) = url {
        command.env(OPERATOR_URL, url);
    }
    command.output().unwrap()
}

fn stdout_of(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr_of(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn the_command_refuses_a_wrong_call_with_the_usage() {
    const VALID: [&str; 7] = [
        "mark-invoice-paid",
        "--invoice",
        "INV-1",
        "--paid-on",
        "2026-12-21",
        "--staff",
        "Rina",
    ];
    const OWNER_LINK: [&str; 7] = [
        "owner-link",
        "--email",
        "budi@lumio.test",
        "--name",
        "Budi",
        "--staff",
        "Rina",
    ];
    let wrong: [Vec<&str>; 12] = [
        vec![],
        vec!["pay-invoice"],
        VALID[..1].to_vec(),
        // No --staff.
        VALID[..5].to_vec(),
        // A flag and its value in one argument.
        [&VALID[..1], &["--invoice=INV-1"], &VALID[3..]].concat(),
        // A flag without its value.
        VALID[..6].to_vec(),
        [&VALID[..], &["--invoice", "INV-2"]].concat(),
        [&VALID[..], &["--when", "now"]].concat(),
        [&VALID[..], &["extra"]].concat(),
        vec!["--invoice", "INV-1", "mark-invoice-paid"],
        // No --staff, and a flag of the other command.
        OWNER_LINK[..5].to_vec(),
        [&OWNER_LINK[..], &["--invoice", "INV-1"]].concat(),
    ];
    for arguments in wrong {
        let output = admin(None, &arguments);
        assert_eq!(output.status.code(), Some(1), "{arguments:?}");
        assert!(
            stderr_of(&output).starts_with("usage: lumio-admin mark-invoice-paid --invoice"),
            "{arguments:?}"
        );
        assert_eq!(stdout_of(&output), "", "{arguments:?}");
    }

    // A value that is wrong names the field before any connection is made.
    let mut arguments = VALID.to_vec();
    arguments[4] = "2026-12-2";
    let output = admin(None, &arguments);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        stderr_of(&output),
        "the transfer date must be written YYYY-MM-DD\n"
    );
}

#[tokio::test]
async fn the_command_marks_an_invoice_paid_and_says_what_it_did() {
    let (mut shop, number) = Shop::with_invoice(1).await;
    let url = shop.f.db.url_text("lumio_operator");
    let paid_on = shop.wib_date(-1).await;
    let call = |invoice: &str| {
        [
            "mark-invoice-paid",
            "--invoice",
            invoice,
            "--paid-on",
            &paid_on,
            "--staff",
            STAFF,
            "--reference",
            REFERENCE,
        ]
        .map(str::to_owned)
    };
    let run = |url: Option<&str>, invoice: &str| {
        let arguments = call(invoice);
        admin(url, &arguments.each_ref().map(String::as_str))
    };

    let output = run(Some(&url), "INV-999999");
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(stderr_of(&output), "invoice not found\n");
    assert_eq!(stdout_of(&output), "");

    let output = run(None, &number);
    assert_eq!(output.status.code(), Some(1));
    assert!(
        stderr_of(&output).contains(OPERATOR_URL),
        "{}",
        stderr_of(&output)
    );

    let output = run(Some(&url), &number);
    assert_eq!(output.status.code(), Some(0), "{}", stderr_of(&output));
    let tenant = shop.f.tenant().await;
    let start = shop.time_of("subscription", "current_period_start").await;
    let end = shop.time_of("subscription", "current_period_end").await;
    assert_eq!(
        stdout_of(&output),
        format!("{number} paid: tenant {tenant}, period {start} to {end}\n")
    );
    assert_eq!(stderr_of(&output), "");

    let output = run(Some(&url), &number);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(stderr_of(&output), "invoice is already paid\n");
}

#[tokio::test]
async fn an_outlet_added_after_the_payment_changes_neither_the_paid_invoice_nor_its_lines() {
    let (mut shop, number) = Shop::with_invoice(2).await;
    let tenant = shop.f.tenant().await;
    let paid_on = shop.wib_date(0).await;
    shop.pay(&number, &paid_on).await.unwrap();
    let before = shop.rows(&tenant).await;

    shop.f.add_outlet(&shop.owner, 3, "Tiga").await;
    let now = shop.now().await;

    assert_eq!(shop.sync(now).await, 0);
    assert_eq!(shop.rows(&tenant).await, before);
    assert_eq!(
        shop.f
            .scalar::<i32>("select quantity from invoice_line")
            .await,
        2
    );
}

#[tokio::test]
async fn a_date_that_does_not_exist_is_refused_by_the_database() {
    let (mut shop, number) = Shop::with_invoice(1).await;
    for paid_on in ["2026-02-30", "2027-02-29", "2100-02-29", "0000-12-21"] {
        assert!(
            matches!(
                shop.pay(&number, paid_on).await,
                Err(MarkPaidError::PaidOnNotADay)
            ),
            "{paid_on}"
        );
    }
    // A leap day that exists is a day, though it is after today.
    assert!(matches!(
        shop.pay(&number, "2096-02-29").await,
        Err(MarkPaidError::PaidOnInFuture)
    ));
    assert_eq!(shop.f.count("platform_audit").await, 0);
}

#[tokio::test]
async fn a_read_only_payment_that_would_start_a_period_already_over_is_refused() {
    let mut shop = Shop::start(1).await;
    let number = shop
        .issue("trial_ends_at = date_trunc('second', now()) - interval '45 days'")
        .await;
    // The invoice was issued 14 days before the lapse, and the transfer is dated then: the period
    // that starts at the lapse ends 15 days ago.
    shop.f
        .run("update invoice set issued_at = now() - interval '59 days'")
        .await;
    let tenant = shop.f.tenant().await;
    let before = shop.rows(&tenant).await;
    let paid_on = shop.wib_date(-59).await;

    assert!(matches!(
        shop.pay(&number, &paid_on).await,
        Err(MarkPaidError::PeriodOver)
    ));
    let output = admin(
        Some(&shop.f.db.url_text("lumio_operator")),
        &[
            "mark-invoice-paid",
            "--invoice",
            &number,
            "--paid-on",
            &paid_on,
            "--staff",
            STAFF,
        ],
    );
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        stderr_of(&output),
        "the transfer date gives a period that has already ended\n"
    );
    assert_eq!(shop.rows(&tenant).await, before);
    assert_eq!(shop.status().await["state"], "read_only");

    // Dated today, the same invoice is paid.
    let today = shop.wib_date(0).await;
    shop.pay(&number, &today).await.unwrap();
    assert_eq!(shop.status().await["state"], "active");
}

#[tokio::test]
async fn a_read_only_payment_dated_before_the_lapse_keeps_the_start_of_the_invoice() {
    let mut shop = Shop::start(1).await;
    let number = shop
        .issue("trial_ends_at = date_trunc('second', now()) - interval '10 days'")
        .await;
    shop.f
        .run("update invoice set issued_at = now() - interval '20 days'")
        .await;
    assert_eq!(shop.status().await["state"], "read_only");
    let paid_on = shop.wib_date(-12).await;

    let marked = shop.pay(&number, &paid_on).await.unwrap();

    let start = shop.time_of("subscription", "trial_ends_at").await;
    let end: String = shop
        .f
        .scalar(&format!(
            "select {} from subscription",
            time_sql(&in_wib("trial_ends_at", "1 month"))
        ))
        .await;
    assert_eq!(marked.period_start, start);
    assert_eq!(marked.period_end, end);
    assert_eq!(shop.time_of("invoice", "period_start").await, start);
    assert_eq!(
        shop.time_of("subscription", "current_period_start").await,
        start
    );
    assert_eq!(
        shop.time_of("subscription", "current_period_end").await,
        end
    );
    // The date of the transfer is kept as it was entered, though it is before the period.
    assert_eq!(
        shop.time_of("invoice", "paid_at").await,
        shop.time_text(&wib_midnight_sql(&paid_on)).await
    );
    let status = shop.status().await;
    assert_eq!(status["state"], "active");
    assert_eq!(status["changedAt"], start);
}

#[tokio::test]
async fn an_amendment_that_commits_while_the_payment_waits_is_paid_as_amended() {
    let (mut shop, number) = Shop::with_invoice(1).await;
    let paid_on = shop.wib_date(0).await;
    let yearly_end: String = shop
        .f
        .scalar(&format!(
            "select {} from invoice",
            time_sql(
                "((period_start at time zone 'Asia/Jakarta') + interval '1 year')
                     at time zone 'Asia/Jakarta'"
            )
        ))
        .await;
    // The lock the job and the change of the interval take first.
    let mut held = shop.f.hold("select from subscription for update").await;
    let url = shop.f.db.url("lumio_operator");
    let request = request(&number, &paid_on);
    let payment = tokio::spawn(async move { mark_invoice_paid(&url, &request).await });
    until_waiting(&mut shop.f.superuser, 1).await;
    let waiting: String = shop
        .f
        .scalar(
            "select application_name from pg_stat_activity
             where wait_event_type = 'Lock' and datname = current_database()",
        )
        .await;
    assert_eq!(waiting, "lumio-admin");

    // What `amend` writes when the interval changes, committed under the payment's nose.
    run(
        &mut held,
        "update invoice set billing_interval = 'yearly',
                 period_end = (((period_start at time zone 'Asia/Jakarta') + interval '1 year')
                     at time zone 'Asia/Jakarta');
             update subscription set billing_interval = 'yearly';
             commit",
    )
    .await;
    let marked = payment.await.unwrap().unwrap();

    assert_eq!(marked.period_end, yearly_end);
    assert_eq!(shop.time_of("invoice", "period_end").await, yearly_end);
    assert_eq!(
        shop.time_of("subscription", "current_period_end").await,
        yearly_end
    );
}

#[tokio::test]
async fn a_grace_payment_just_after_the_start_keeps_the_lines_the_invoice_was_issued_with() {
    let (mut shop, number) = Shop::with_invoice(1).await;
    // A second outlet opened before the start, and the job has not run since the invoice was
    // issued, so the invoice counts one.
    shop.f.add_outlet(&shop.owner, 2, "Dua").await;
    shop.f
        .run(&format!(
            "update outlet set created_at = now() - interval '6 hours' where id = '{}'",
            id(2)
        ))
        .await;
    let start = "now() - interval '5 hours'";
    // One batch, so `now()` is the same in both statements.
    shop.f
        .run(&format!(
            "update subscription set trial_ends_at = {start};
             update invoice set period_start = {start}, due_at = {start}, period_end = {}",
            in_wib(start, "1 month")
        ))
        .await;
    assert_eq!(shop.status().await["state"], "grace");
    let paid_on = shop.wib_date(0).await;

    shop.pay(&number, &paid_on).await.unwrap();

    let quantity = "select quantity from invoice_line";
    assert_eq!(shop.f.scalar::<i32>(quantity).await, 1);
    let now = shop.now().await;
    assert_eq!(shop.sync(now).await, 0);
    assert_eq!(shop.f.scalar::<i32>(quantity).await, 1);
}
