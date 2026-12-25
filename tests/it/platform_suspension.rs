// Suspending a shop on the console and ending it (`docs/contract/platform.md`), and what the shop
// notices of it (`docs/contract/billing.md`, "Extension and suspension"). The deletion job is in
// `deletion.rs`, and the state at each boundary instant in `database.rs`.

use axum::http::{Method, StatusCode};
use lumio_api::sync_invoices;
use serde_json::{Value, json};

use crate::common::{
    self, BUSINESS, EMAIL, Reply, SUBSCRIPTION_STATUS, SignedIn, assert_error, billing,
    device::Till,
    fixture::{Fixture, ITEMS, column, created, id, item, ok},
    platform::{AUDIT_ENTRIES, Platform, Staff},
    run, scalar, send,
    sync::{COFFEE, Ctx, bill, cash_and_qris, statuses, till_shop},
    until_waiting,
};

const TENANTS: &str = "/platform/tenants";
const SUBSCRIPTION: &str = "/subscription";
const REASON: &str = "Transfer was reversed";
const UNKNOWN: &str = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8c9e";
// The state that the dates give, and the dates.
const STATES: [(&str, &str); 4] = [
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
];

// A shop with an outlet and a till, and an Owner of the console, all on one app.
struct Shop {
    f: Fixture,
    owner: SignedIn,
    till: Till,
    ctx: Ctx,
    tenant: String,
    console: Staff,
}

impl Shop {
    async fn open() -> Self {
        let (mut f, owner, till, ctx) = till_shop(&["Pusat"]).await;
        let tenant = f.tenant().await;
        let mut p = Platform::on(f.db).await;
        let console = p.owner().await;
        let f = Fixture {
            db: p.db,
            app: p.app,
            inbox: f.inbox,
            superuser: p.superuser,
        };
        Self {
            f,
            owner,
            till,
            ctx,
            tenant,
            console,
        }
    }

    async fn suspend(&self) -> Reply {
        let path = format!("{TENANTS}/{}/suspend", self.tenant);
        let body = json!({"reason": REASON});
        send(&self.f.app, self.console.send(Method::POST, &path, body)).await
    }

    async fn unsuspend(&self, suspended_at: &Value) -> Reply {
        let path = format!("{TENANTS}/{}/unsuspend", self.tenant);
        let body = json!({"suspendedAt": suspended_at, "reason": "Paid in full"});
        send(&self.f.app, self.console.send(Method::POST, &path, body)).await
    }

    async fn on_console(&self, path: &str) -> Value {
        ok(&send(&self.f.app, self.console.get(path)).await).clone()
    }

    async fn detail(&self) -> Value {
        self.on_console(&format!("{TENANTS}/{}", self.tenant)).await
    }

    async fn as_shop(&self, path: &str) -> Value {
        ok(&self.f.get(path, &self.owner).await).clone()
    }

    async fn set_dates(&mut self, dates: &str) {
        self.f
            .run(&format!("update subscription set {dates}"))
            .await;
    }

    // The state filters of the list that hold the shop.
    async fn filters(&self) -> Vec<&'static str> {
        let mut found = Vec::new();
        for state in ["trial", "active", "grace", "read_only", "suspended"] {
            let list = self.on_console(&format!("{TENANTS}?state={state}")).await;
            if !list.as_array().unwrap().is_empty() {
                found.push(state);
            }
        }
        found
    }
}

#[tokio::test]
async fn a_shop_is_suspended_in_every_state_and_returns_to_what_its_dates_give() {
    let mut shop = Shop::open().await;
    for (state, dates) in STATES {
        shop.set_dates(dates).await;
        let before = shop.as_shop(SUBSCRIPTION).await;
        let detail_before = shop.detail().await;
        assert_eq!(before["status"]["state"], state);
        assert_eq!(shop.filters().await, [state]);

        let reply = shop.suspend().await;

        let detail = ok(&reply).clone();
        let suspended_at = &detail["suspension"]["at"];
        assert_eq!(
            detail["suspension"],
            json!({"at": suspended_at, "actorName": shop.console.name, "reason": REASON})
        );
        // Lumio staff see what the dates give, and that the shop cannot sell.
        let mut expected = detail_before.clone();
        expected["suspension"] = detail["suspension"].clone();
        expected["subscription"]["status"]["sellingAllowed"] = json!(false);
        expected["subscription"]["status"]["suspendedAt"] = suspended_at.clone();
        expected["subscription"]["deletionScheduledAt"] = Value::Null;
        assert_eq!(detail, expected, "{state}");
        assert_eq!(shop.detail().await, detail);
        let row = &shop.on_console(TENANTS).await[0];
        assert_eq!(row["subscriptionStatus"], detail["subscription"]["status"]);
        assert_eq!(shop.filters().await, ["suspended"]);

        // The shop is in read_only. Its grace ended before the suspension in the last case alone.
        let changed_at = match state {
            "read_only" => &before["status"]["changedAt"],
            _ => suspended_at,
        };
        let status = json!({
            "state": "read_only",
            "sellingAllowed": false,
            "stateEndsAt": null,
            "changedAt": changed_at,
            "suspendedAt": suspended_at,
        });
        let mut expected = before.clone();
        expected["status"] = status.clone();
        expected["graceEndsAt"] = Value::Null;
        expected["deletionScheduledAt"] = Value::Null;
        assert_eq!(shop.as_shop(SUBSCRIPTION).await, expected, "{state}");
        assert_eq!(shop.as_shop(SUBSCRIPTION_STATUS).await, status);

        let after = shop.unsuspend(suspended_at).await;

        assert_eq!(ok(&after), &detail_before, "{state}");
        assert_eq!(shop.as_shop(SUBSCRIPTION).await, before);
        assert_eq!(shop.filters().await, [state]);
    }
    // The deletion waits 30 days after the end, also when the 12 months are over long before.
    shop.f.db.lift_subscription_date_floor().await;
    shop.set_dates(
        "trial_ends_at = now() - interval '3 years', current_period_start = null,
         current_period_end = null, billing_interval = null",
    )
    .await;
    let in_30_days: String = shop
        .f
        .scalar(
            "select identity_utc_text(suspension_ended_at + interval '720 hours') from subscription",
        )
        .await;
    let subscription = shop.as_shop(SUBSCRIPTION).await;
    assert_eq!(subscription["deletionScheduledAt"], in_30_days);
}

#[tokio::test]
async fn a_suspended_shop_sells_nothing_new_and_keeps_what_its_till_sends_later() {
    let mut shop = Shop::open().await;
    created(
        &shop
            .f
            .post(ITEMS, &shop.owner, &item(COFFEE, "Es kopi susu"))
            .await,
    );
    let (cash, _) = cash_and_qris(&mut shop.f).await;
    let opened = shop
        .f
        .push(&shop.till, &[shop.ctx.open(1, 1, 100_000)], 0)
        .await;
    assert_eq!(statuses(&opened), ["applied"]);
    ok(&shop.suspend().await);

    let pulled = shop.f.pull(&shop.till, None, 200).await;
    let state = &ok(&pulled)["deviceState"];
    assert_eq!(state["deviceSellingAllowed"], false);
    assert_eq!(state["status"], "active");
    assert_eq!(
        state["subscription"],
        shop.as_shop(SUBSCRIPTION_STATUS).await
    );
    let outlet = json!({"id": id(2), "name": "Cabang", "timeZone": "Asia/Jakarta"});
    let refused = shop.f.post("/outlets", &shop.owner, &outlet).await;
    assert_error(&refused, StatusCode::FORBIDDEN, "E-100010", "_root");

    // The till was offline, so it sold until it heard of the suspension.
    let late = [
        shop.ctx.sale(2, bill(&shop.ctx, &cash, 1, 1)),
        shop.ctx.close(3, 1, 144_000),
    ];
    let pushed = shop.f.push(&shop.till, &late, 0).await;
    assert_eq!(statuses(&pushed), ["applied", "applied"]);
    let day: String = shop.f.scalar("select business_date::text from sale").await;
    let report = shop
        .as_shop(&format!(
            "/reports/sales-summary?businessDateFrom={day}&businessDateTo={day}"
        ))
        .await;
    assert!(report.to_string().contains("44000"), "{report}");

    // Nothing that the shop reads says why, or who did it.
    let signed_in = shop.f.sign_in(EMAIL).await;
    let session = shop.f.get("/auth/get-session", &signed_in).await;
    let subscription = shop.f.get(SUBSCRIPTION, &shop.owner).await;
    let status = shop.f.get(SUBSCRIPTION_STATUS, &shop.owner).await;
    let log = shop.f.get("/audit-events", &shop.owner).await;
    for reply in [&pulled, &pushed, &session, &subscription, &status, &log] {
        let text = ok(reply).to_string();
        assert!(!text.contains(REASON), "{text}");
        assert!(!text.contains(&shop.console.name), "{text}");
    }
}

#[tokio::test]
async fn invoices_ignore_a_suspension_and_a_payment_does_not_end_it() {
    let mut shop = Shop::open().await;
    shop.set_dates("trial_ends_at = date_trunc('second', now()) + interval '10 days'")
        .await;
    let suspended = ok(&shop.suspend().await).clone();
    let now = shop.f.scalar("select now()").await;
    let issued = sync_invoices(&shop.f.db.database(), billing().prices, now)
        .await
        .unwrap();
    assert_eq!(issued, 1);

    let yearly = json!({"billingInterval": "yearly"});
    ok(&shop.f.patch(SUBSCRIPTION, &shop.owner, &yearly).await);
    let invoice = shop.as_shop("/invoices").await[0].clone();
    assert_eq!(invoice["billingInterval"], "yearly");

    let today: String = shop
        .f
        .scalar("select to_char((now() at time zone 'Asia/Jakarta')::date, 'YYYY-MM-DD')")
        .await;
    let path = format!(
        "/platform/invoices/{}/mark-paid",
        invoice["id"].as_str().unwrap()
    );
    let body = json!({"total": invoice["total"], "paidOn": today});
    let paid = send(&shop.f.app, shop.console.send(Method::POST, &path, body)).await;

    let paid = ok(&paid);
    assert_eq!(paid["status"], "paid");
    assert_eq!(paid["periodStart"], invoice["periodStart"]);
    let status = &paid["tenant"]["subscriptionStatus"];
    assert_eq!(status["state"], "trial");
    assert_eq!(status["sellingAllowed"], false);
    assert_eq!(status["suspendedAt"], suspended["suspension"]["at"]);
    let as_shop = shop.as_shop(SUBSCRIPTION).await;
    assert_eq!(as_shop["status"]["state"], "read_only");
    assert_eq!(as_shop["currentPeriodEnd"], paid["periodEnd"]);

    let ended = shop.unsuspend(&suspended["suspension"]["at"]).await;
    let status = &ok(&ended)["subscription"]["status"];
    assert_eq!(status["state"], "trial");
    assert_eq!(status["sellingAllowed"], true);
}

#[tokio::test]
async fn each_change_leaves_one_entry_and_a_refused_one_leaves_none() {
    let mut shop = Shop::open().await;
    let never = shop.unsuspend(&json!("2027-01-10T09:00:00.000Z")).await;
    assert_error(&never, StatusCode::CONFLICT, "E-700024", "_root");
    let first = ok(&shop.suspend().await)["suspension"]["at"].clone();
    let again = shop.suspend().await;
    assert_error(&again, StatusCode::CONFLICT, "E-700023", "_root");
    ok(&shop.unsuspend(&first).await);
    let repeat = shop.unsuspend(&first).await;
    assert_error(&repeat, StatusCode::CONFLICT, "E-700024", "_root");
    // A dialog that still shows the first suspension does not end the second.
    let second = ok(&shop.suspend().await)["suspension"]["at"].clone();
    assert_ne!(first, second);
    let old = shop.unsuspend(&first).await;
    assert_error(&old, StatusCode::CONFLICT, "E-700024", "_root");
    assert_eq!(shop.detail().await["suspension"]["at"], second);

    let entries = shop.on_console(AUDIT_ENTRIES).await;
    assert_eq!(
        column(&entries, "action"),
        ["tenant.suspend", "tenant.unsuspend", "tenant.suspend"]
    );
    for entry in entries.as_array().unwrap() {
        assert_eq!(entry["tenantId"], shop.tenant);
        assert_eq!(entry["tenantName"], BUSINESS);
        assert_eq!(entry["actorStaffId"], shop.console.id.to_string());
        assert_eq!(entry["actorName"], shop.console.name);
    }
    assert_eq!(entries[0]["details"], json!({"reason": REASON}));
    assert_eq!(entries[1]["details"], json!({"reason": "Paid in full"}));
    let stored: i64 = shop.f.count("tenant_suspension").await;
    assert_eq!(stored, 1);
}

#[tokio::test]
async fn a_request_with_a_wrong_value_changes_nothing() {
    let mut shop = Shop::open().await;
    let at = "2027-01-10T09:00:00.000Z";
    let long = "x".repeat(201);
    for (operation, body, field) in [
        ("suspend", json!({"reason": ""}), "reason"),
        ("suspend", json!({"reason": " late"}), "reason"),
        ("suspend", json!({"reason": long}), "reason"),
        ("suspend", json!({"reason": "a\nb"}), "reason"),
        (
            "unsuspend",
            json!({"suspendedAt": at, "reason": ""}),
            "reason",
        ),
        (
            "unsuspend",
            json!({"suspendedAt": "now", "reason": "x"}),
            "suspendedAt",
        ),
        (
            "unsuspend",
            json!({"suspendedAt": "2027-02-30T09:00:00Z", "reason": "x"}),
            "suspendedAt",
        ),
    ] {
        let path = format!("{TENANTS}/{}/{operation}", shop.tenant);
        let reply = send(
            &shop.f.app,
            shop.console.send(Method::POST, &path, body.clone()),
        )
        .await;
        assert_error(&reply, StatusCode::BAD_REQUEST, "E-100005", field);
    }
    for (tenant, status, code, field) in [
        ("x", StatusCode::BAD_REQUEST, "E-100008", "tenantId"),
        (UNKNOWN, StatusCode::NOT_FOUND, "E-700011", "_root"),
    ] {
        for operation in ["suspend", "unsuspend"] {
            let path = format!("{TENANTS}/{tenant}/{operation}");
            let body = json!({"suspendedAt": at, "reason": "x"});
            let reply = send(&shop.f.app, shop.console.send(Method::POST, &path, body)).await;
            assert_error(&reply, status, code, field);
        }
    }
    let path = format!("{TENANTS}?state=lapsed");
    let reply = send(&shop.f.app, shop.console.get(&path)).await;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{}", reply.body);
    assert_eq!(shop.f.count("platform_audit").await, 0);
    assert_eq!(shop.filters().await, ["trial"]);

    // 200 characters are the most, counted as characters.
    let path = format!("{TENANTS}/{}/suspend", shop.tenant);
    let body = json!({"reason": "é".repeat(200)});
    ok(&send(&shop.f.app, shop.console.send(Method::POST, &path, body)).await);
}

#[tokio::test]
async fn only_an_owner_suspends_a_shop_or_ends_it_and_everybody_reads_why() {
    let (mut f, ..) = till_shop(&["Pusat"]).await;
    let tenant = f.tenant().await;
    let mut p = Platform::on(f.db).await;
    let owner = p.owner().await;
    let all = p
        .staff(&["invoices.view", "invoices.mark-paid", "audit.view"])
        .await;
    let nothing = p.staff(&[]).await;
    let body = json!({"suspendedAt": "2027-01-10T09:00:00.000Z", "reason": REASON});
    for staff in [&all, &nothing] {
        for operation in ["suspend", "unsuspend"] {
            let path = format!("{TENANTS}/{tenant}/{operation}");
            let reply = send(&p.app, staff.send(Method::POST, &path, body.clone())).await;
            assert_error(&reply, StatusCode::FORBIDDEN, "E-110011", "_root");
        }
    }
    let path = format!("{TENANTS}/{tenant}/suspend");
    let suspended = send(&p.app, owner.send(Method::POST, &path, body)).await;
    let read = send(&p.app, nothing.get(&format!("{TENANTS}/{tenant}"))).await;
    assert_eq!(ok(&read), ok(&suspended));
    assert_eq!(ok(&read)["suspension"]["reason"], REASON);
}

#[tokio::test]
async fn of_two_owners_who_suspend_a_shop_at_once_one_is_told_that_it_is() {
    let (mut f, ..) = till_shop(&["Pusat"]).await;
    let tenant = f.tenant().await;
    let mut p = Platform::on(f.db).await;
    let (one, two) = (p.owner().await, p.owner().await);
    let path = format!("{TENANTS}/{tenant}/suspend");
    let requests = [&one, &two]
        .map(|staff| staff.send(Method::POST, &path, json!({"reason": REASON})))
        .into();

    let mut replies = p.send_at_once(requests, "select 1").await;

    replies.sort_by_key(|reply| reply.status);
    ok(&replies[0]);
    assert_error(&replies[1], StatusCode::CONFLICT, "E-700023", "_root");
    assert_eq!(p.log().await.len(), 1);
}

// The deletion and the suspension take the same lock first, so the one that comes second sees what
// the other did.
#[tokio::test]
async fn a_suspension_and_a_deletion_at_the_same_time_leave_the_shop_whole_or_gone() {
    let mut shop = Shop::open().await;
    shop.f.db.lift_subscription_date_floor().await;
    shop.set_dates("trial_ends_at = now() - interval '13 months'")
        .await;
    let tenant = shop.tenant.clone();
    let delete = format!("select identity_delete_tenant('{tenant}')");
    let mut watch = shop.f.db.connect("postgres").await;

    let suspend = format!(
        "select operator_suspend_tenant('{tenant}', '{REASON}', 'Rina', '{}')",
        shop.console.id
    );
    let mut held = shop.f.hold(&suspend).await;
    let (deleted, ()) = tokio::join!(shop.f.scalar::<bool>(&delete), async {
        until_waiting(&mut watch, 1).await;
        run(&mut held, "commit").await;
    });
    assert!(!deleted);
    let at = shop.detail().await["suspension"]["at"].clone();
    ok(&shop.unsuspend(&at).await);

    // The 30 days after the end are over.
    shop.set_dates("suspension_ended_at = now() - interval '31 days'")
        .await;
    let mut held = shop.f.db.connect("postgres").await;
    run(&mut held, "begin").await;
    assert!(scalar::<bool>(&mut held, &delete).await);
    let (reply, ()) = tokio::join!(shop.suspend(), async {
        until_waiting(&mut watch, 1).await;
        run(&mut held, "commit").await;
    });
    assert_error(&reply, StatusCode::NOT_FOUND, "E-700011", "_root");
    let left: i64 = common::scalar(&mut watch, "select count(*) from tenant_suspension").await;
    assert_eq!(left, 0);
}
