// Extending the trial or the grace period of a shop on the console (`docs/contract/platform.md`), and
// what moves with it (`docs/contract/billing.md`, "Extension and suspension"). The state at each
// boundary instant is in `database.rs`.

use axum::http::{Method, StatusCode};
use lumio_api::sync_invoices;
use serde_json::{Value, json};

use crate::common::{
    Reply, assert_error, billing,
    fixture::{commit_once_waiting, ok},
    platform::{AUDIT_ENTRIES, Platform, Staff},
    platform_shop::{SUBSCRIPTION, Shop, TENANTS},
    run, send,
    sync::till_shop,
    until_waiting,
};

const WHY: &str = "Transfer is on its way";
const TRIAL: &str = "trial_ends_at = date_trunc('second', now()) + interval '10 days'";
// The trial ended 2 days ago, so 5 days of the grace are left.
const GRACE: &str = "trial_ends_at = date_trunc('second', now()) - interval '2 days'";

async fn extend(shop: &Shop, staff: &Staff, days: i64, state_ends_at: &Value) -> Reply {
    let path = format!("{TENANTS}/{}/extend", shop.tenant);
    let body = json!({"days": days, "stateEndsAt": state_ends_at, "reason": WHY});
    send(&shop.f.app, staff.send(Method::POST, &path, body)).await
}

// Extends the end that the shop has now, as the Owner of the console.
async fn extend_now(shop: &Shop, days: i64) -> Reply {
    let end = ends_at(shop).await;
    extend(shop, &shop.console, days, &end).await
}

async fn ends_at(shop: &Shop) -> Value {
    shop.detail().await["subscription"]["status"]["stateEndsAt"].clone()
}

async fn issue(shop: &mut Shop) -> u64 {
    let now = shop.f.scalar("select now()").await;
    sync_invoices(&shop.f.db.database(), billing().prices, now)
        .await
        .unwrap()
        .try_into()
        .unwrap()
}

async fn invoice(shop: &Shop) -> Value {
    shop.as_shop("/invoices").await[0].clone()
}

async fn pay(shop: &mut Shop) -> Value {
    let invoice = invoice(shop).await;
    let today: String = shop
        .f
        .scalar("select to_char((now() at time zone 'Asia/Jakarta')::date, 'YYYY-MM-DD')")
        .await;
    let id = invoice["id"].as_str().unwrap();
    let path = format!("/platform/invoices/{id}/mark-paid");
    let body = json!({"total": invoice["total"], "paidOn": today});
    ok(&send(&shop.f.app, shop.console.send(Method::POST, &path, body)).await).clone()
}

async fn text(shop: &mut Shop, instant: &str) -> String {
    shop.f
        .scalar(&format!(
            "select identity_utc_text({instant}) from subscription"
        ))
        .await
}

fn in_wib(instant: &str, interval: &str) -> String {
    format!(
        "(({instant}) at time zone 'Asia/Jakarta' + interval '{interval}') at time zone 'Asia/Jakarta'"
    )
}

#[tokio::test]
async fn an_extended_trial_moves_its_open_invoice_and_a_paid_one_is_not_extended() {
    for (interval, length) in [("monthly", "1 month"), ("yearly", "1 year")] {
        let mut shop = Shop::open().await;
        shop.set_dates(&format!("{TRIAL}, billing_interval = '{interval}'"))
            .await;
        assert_eq!(issue(&mut shop).await, 1);
        let invoice_before = invoice(&shop).await;
        let before = shop.detail().await;
        assert_eq!(before["lastExtension"], Value::Null);
        assert_eq!(before["graceEndsBefore"], Value::Null);
        let new_end = text(&mut shop, "trial_ends_at + interval '40 days'").await;

        let reply = extend_now(&shop, 40).await;

        let detail = ok(&reply).clone();
        let mut expected = before.clone();
        expected["subscription"]["trialEndsAt"] = json!(new_end);
        expected["subscription"]["status"]["stateEndsAt"] = json!(new_end);
        expected["lastExtension"] = json!({
            "days": 40,
            "at": detail["lastExtension"]["at"],
            "actorName": shop.console.name,
        });
        assert_eq!(detail, expected);
        assert_eq!(shop.detail().await, detail);

        // The number, the lines and the total stay, and the job finds nothing to issue or to amend.
        let mut expected = invoice_before.clone();
        expected["periodStart"] = json!(new_end);
        expected["dueAt"] = json!(new_end);
        expected["periodEnd"] = json!(text(&mut shop, &in_wib("trial_ends_at", length)).await);
        assert_eq!(invoice(&shop).await, expected);
        assert_eq!(issue(&mut shop).await, 0);
        assert_eq!(invoice(&shop).await, expected);

        let paid = pay(&mut shop).await;
        assert_eq!(paid["periodStart"], expected["periodStart"]);
        assert_eq!(paid["periodEnd"], expected["periodEnd"]);
        assert_eq!(
            shop.detail().await["subscription"]["status"]["state"],
            "trial"
        );
        let refused = extend_now(&shop, 1).await;
        assert_error(&refused, StatusCode::CONFLICT, "E-700019", "_root");
    }
}

// 31 January in WIB is 30 January in UTC, so the two calendars give another end of the month.
#[tokio::test]
async fn the_moved_period_is_a_month_on_the_calendar_of_wib() {
    let mut shop = Shop::open().await;
    shop.set_dates("trial_ends_at = '2050-01-29T18:00:00Z'")
        .await;
    let now = shop
        .f
        .scalar("select '2050-01-20T00:00:00Z'::timestamptz")
        .await;
    sync_invoices(&shop.f.db.database(), billing().prices, now)
        .await
        .unwrap();
    ok(&extend_now(&shop, 1).await);
    let invoice = invoice(&shop).await;
    assert_eq!(invoice["periodStart"], "2050-01-30T18:00:00.000Z");
    assert_eq!(invoice["periodEnd"], "2050-02-27T18:00:00.000Z");
}

// Both lock the subscription first, so the second one sees what the first one did.
#[tokio::test]
async fn a_payment_and_an_extension_at_the_same_time_run_one_after_the_other() {
    for payment_first in [false, true] {
        let mut shop = Shop::open().await;
        shop.set_dates(TRIAL).await;
        issue(&mut shop).await;
        let invoice = invoice(&shop).await;
        let end = ends_at(&shop).await;
        let new_end = text(&mut shop, "trial_ends_at + interval '7 days'").await;
        let today: String = shop
            .f
            .scalar("select to_char((now() at time zone 'Asia/Jakarta')::date, 'YYYY-MM-DD')")
            .await;
        if payment_first {
            let number = invoice["number"].as_str().unwrap();
            let pay = format!(
                "select operator_mark_invoice_paid('{number}', '{today}', 'TRF-0001', 'Rina')"
            );
            let mut held = shop.f.hold(&pay).await;
            let (reply, ()) = tokio::join!(
                extend(&shop, &shop.console, 7, &end),
                commit_once_waiting(&shop.f, &mut held, 1)
            );
            assert_error(&reply, StatusCode::CONFLICT, "E-700019", "_root");
        } else {
            let extend = format!(
                "select operator_extend_tenant('{}', 7, '{}', true, '{WHY}', 'Rina', '{}')",
                shop.tenant,
                end.as_str().unwrap(),
                shop.console.id
            );
            let mut held = shop.f.hold(&extend).await;
            let path = format!(
                "/platform/invoices/{}/mark-paid",
                invoice["id"].as_str().unwrap()
            );
            let body = json!({"total": invoice["total"], "paidOn": today});
            let (reply, ()) = tokio::join!(
                send(&shop.f.app, shop.console.send(Method::POST, &path, body)),
                commit_once_waiting(&shop.f, &mut held, 1)
            );
            assert_eq!(ok(&reply)["periodStart"], new_end);
        }
    }
}

#[tokio::test]
async fn a_shop_sells_through_an_extended_grace_and_pays_from_its_start() {
    let mut shop = Shop::open().await;
    shop.set_dates(TRIAL).await;
    issue(&mut shop).await;
    // Moves the shop and its invoice in time.
    let later = async |shop: &mut Shop, days: i64| {
        let by = format!("interval '{days} days'");
        shop.set_dates(&format!(
            "trial_ends_at = trial_ends_at - {by}, grace_extended_to = grace_extended_to - {by}"
        ))
        .await;
        shop.f
            .run(&format!(
                "update invoice set issued_at = issued_at - {by}, due_at = due_at - {by},
                     period_start = period_start - {by}, period_end = period_end - {by}"
            ))
            .await;
    };
    later(&mut shop, 12).await;
    let invoice_before = invoice(&shop).await;
    let before = shop.detail().await;
    assert_eq!(before["subscription"]["status"]["state"], "grace");
    let month_later = text(&mut shop, &in_wib("trial_ends_at", "1 month")).await;
    assert_eq!(before["graceEndsBefore"], month_later);
    let new_end = text(&mut shop, "trial_ends_at + interval '17 days'").await;

    let reply = extend_now(&shop, 10).await;

    let mut expected = before.clone();
    expected["subscription"]["graceEndsAt"] = json!(new_end);
    expected["subscription"]["status"]["stateEndsAt"] = json!(new_end);
    expected["lastExtension"] = ok(&reply)["lastExtension"].clone();
    assert_eq!(ok(&reply), &expected);
    assert_eq!(invoice(&shop).await, invoice_before);

    // 7 days of grace are over now, and the extension is not.
    later(&mut shop, 8).await;
    let status = shop.as_shop(SUBSCRIPTION).await["status"].clone();
    assert_eq!(status["state"], "grace");
    assert_eq!(status["sellingAllowed"], true);
    let lapse = text(&mut shop, "trial_ends_at").await;
    let paid = pay(&mut shop).await;
    assert_eq!(paid["periodStart"], lapse);
    let after = shop.detail().await;
    assert_eq!(after["subscription"]["status"]["state"], "active");
    assert_eq!(after["subscription"]["status"]["changedAt"], lapse);
    assert_eq!(after["graceEndsBefore"], Value::Null);
    assert_eq!(after["lastExtension"]["days"], 10);

    // The next grace lasts 7 days, whatever the extension before it gave.
    shop.set_dates(
        "trial_ends_at = trial_ends_at - interval '1 month',
         grace_extended_to = grace_extended_to - interval '1 month',
         current_period_start = current_period_start - interval '1 month',
         current_period_end = current_period_end - interval '1 month'",
    )
    .await;
    let subscription = shop.as_shop(SUBSCRIPTION).await;
    assert_eq!(subscription["status"]["state"], "read_only");
    let end = text(&mut shop, "current_period_end + interval '7 days'").await;
    assert_eq!(subscription["status"]["changedAt"], end);
}

#[tokio::test]
async fn a_payment_after_an_extended_grace_starts_at_its_date() {
    let mut shop = Shop::open().await;
    shop.set_dates(TRIAL).await;
    issue(&mut shop).await;
    shop.set_dates(
        "trial_ends_at = trial_ends_at - interval '25 days',
         grace_extended_to = now() - interval '1 second'",
    )
    .await;
    shop.f
        .run(
            "update invoice set issued_at = issued_at - interval '25 days',
                 due_at = due_at - interval '25 days',
                 period_start = period_start - interval '25 days',
                 period_end = period_end - interval '25 days'",
        )
        .await;
    let today = text(
        &mut shop,
        "date_trunc('day', now() at time zone 'Asia/Jakarta') at time zone 'Asia/Jakarta'",
    )
    .await;
    assert_eq!(pay(&mut shop).await["periodStart"], today);
}

#[tokio::test]
async fn nobody_extends_a_grace_so_far_that_the_shop_cannot_pay() {
    let mut shop = Shop::open().await;
    shop.set_dates(GRACE).await;
    let month: i32 = shop
        .f
        .scalar(&format!(
            "select extract(day from {} - trial_ends_at)::int from subscription",
            in_wib("trial_ends_at", "1 month")
        ))
        .await;
    let most = i64::from(month) - 8;

    let refused = extend_now(&shop, most + 1).await;
    assert_error(&refused, StatusCode::CONFLICT, "E-700025", "days");
    assert_eq!(shop.detail().await["lastExtension"], Value::Null);

    let detail = ok(&extend_now(&shop, most).await).clone();
    assert!(detail["subscription"]["graceEndsAt"].as_str() < detail["graceEndsBefore"].as_str());
    // What was given before counts, so the limit does not move.
    let refused = extend_now(&shop, 1).await;
    assert_error(&refused, StatusCode::CONFLICT, "E-700025", "days");
}

#[tokio::test]
async fn a_role_extends_a_shop_once_and_an_owner_extends_it_again() {
    for (dates, most) in [(TRIAL, 30), (GRACE, 14)] {
        let mut shop = Shop::open().await;
        shop.set_dates(dates).await;
        let mut p = Platform::on(shop.f.db).await;
        let role = p.staff(&["invoices.view", "tenants.extend"]).await;
        shop.f.db = p.db;
        let end = ends_at(&shop).await;

        let refused = extend(&shop, &role, most + 1, &end).await;
        assert_error(&refused, StatusCode::FORBIDDEN, "E-700022", "days");
        ok(&extend(&shop, &role, most, &end).await);
        let end = ends_at(&shop).await;
        let refused = extend(&shop, &role, 1, &end).await;
        assert_error(&refused, StatusCode::FORBIDDEN, "E-700021", "_root");
        let detail = ok(&extend(&shop, &shop.console, 1, &end).await).clone();
        assert_eq!(detail["lastExtension"]["days"], 1);
        assert_eq!(detail["lastExtension"]["actorName"], shop.console.name);

        let state = &detail["subscription"]["status"]["state"];
        let entries = shop.on_console(AUDIT_ENTRIES).await;
        assert_eq!(entries.as_array().unwrap().len(), 2);
        for (entry, days, staff, ends_at) in [
            (
                &entries[0],
                1,
                &shop.console,
                &detail["subscription"]["status"]["stateEndsAt"],
            ),
            (&entries[1], most, &role, &end),
        ] {
            assert_eq!(entry["action"], "tenant.extend");
            assert_eq!(entry["tenantId"], shop.tenant);
            assert_eq!(entry["actorStaffId"], staff.id.to_string());
            assert_eq!(
                entry["details"],
                json!({"state": state, "days": days, "endsAt": ends_at, "reason": WHY})
            );
        }
    }
}

#[tokio::test]
async fn a_role_does_not_extend_the_grace_of_a_shop_whose_trial_an_owner_extended() {
    let mut shop = Shop::open().await;
    ok(&extend_now(&shop, 1).await);
    shop.set_dates(GRACE).await;
    let mut p = Platform::on(shop.f.db).await;
    let role = p.staff(&["invoices.view", "tenants.extend"]).await;
    shop.f.db = p.db;
    let end = ends_at(&shop).await;
    let refused = extend(&shop, &role, 1, &end).await;
    assert_error(&refused, StatusCode::FORBIDDEN, "E-700021", "_root");
}

#[tokio::test]
async fn a_shop_with_nothing_to_extend_and_an_old_end_are_refused() {
    let mut shop = Shop::open().await;
    let end = ends_at(&shop).await;
    let old = extend(&shop, &shop.console, 1, &json!("2027-01-25T09:00:00.000Z")).await;
    assert_error(&old, StatusCode::CONFLICT, "E-700020", "stateEndsAt");
    ok(&extend(&shop, &shop.console, 1, &end).await);
    // The answer was lost, so the console sends it again.
    let repeat = extend(&shop, &shop.console, 1, &end).await;
    assert_error(&repeat, StatusCode::CONFLICT, "E-700020", "stateEndsAt");

    // A suspension comes before every other reason.
    let at = ok(&shop.suspend().await)["suspension"]["at"].clone();
    let refused = extend(&shop, &shop.console, 1, &end).await;
    assert_error(&refused, StatusCode::CONFLICT, "E-700023", "_root");
    ok(&shop.unsuspend(&at).await);

    for dates in [
        "trial_ends_at = now() - interval '50 days',
         current_period_start = now() - interval '20 days',
         current_period_end = now() + interval '11 days'",
        "current_period_start = now() - interval '40 days',
         current_period_end = now() - interval '9 days'",
    ] {
        shop.set_dates(dates).await;
        let refused = extend(&shop, &shop.console, 1, &end).await;
        assert_error(&refused, StatusCode::CONFLICT, "E-700019", "_root");
    }
    assert_eq!(shop.f.count("tenant_extension").await, 1);
    let extended = "platform_audit where action = 'tenant.extend'";
    assert_eq!(shop.f.count(extended).await, 1);
}

#[tokio::test]
async fn a_request_with_a_wrong_value_changes_nothing() {
    let mut shop = Shop::open().await;
    let end = ends_at(&shop).await;
    for (days, state_ends_at, reason, field) in [
        (0, &end, "x", "days"),
        (-1, &end, "x", "days"),
        (366, &end, "x", "days"),
        (1, &json!("soon"), "x", "stateEndsAt"),
        (1, &json!("2027-02-30T09:00:00Z"), "x", "stateEndsAt"),
        (1, &end, " x", "reason"),
        (1, &end, "", "reason"),
    ] {
        let path = format!("{TENANTS}/{}/extend", shop.tenant);
        let body = json!({"days": days, "stateEndsAt": state_ends_at, "reason": reason});
        let reply = send(&shop.f.app, shop.console.send(Method::POST, &path, body)).await;
        assert_error(&reply, StatusCode::BAD_REQUEST, "E-100005", field);
    }
    for (tenant, status, code, field) in [
        ("x", StatusCode::BAD_REQUEST, "E-100008", "tenantId"),
        (
            "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8c9e",
            StatusCode::NOT_FOUND,
            "E-700011",
            "_root",
        ),
    ] {
        let path = format!("{TENANTS}/{tenant}/extend");
        let body = json!({"days": 1, "stateEndsAt": end, "reason": "x"});
        let reply = send(&shop.f.app, shop.console.send(Method::POST, &path, body)).await;
        assert_error(&reply, status, code, field);
    }
    assert_eq!(ends_at(&shop).await, end);
    assert_eq!(shop.f.count("platform_audit").await, 0);
    ok(&extend(&shop, &shop.console, 365, &end).await);
}

#[tokio::test]
async fn an_extension_needs_both_permissions_until_it_is_written() {
    let (mut f, ..) = till_shop(&["Pusat"]).await;
    let tenant = f.tenant().await;
    let end: String = f
        .scalar("select identity_utc_text(trial_ends_at) from subscription")
        .await;
    let mut p = Platform::on(f.db).await;
    let path = format!("{TENANTS}/{tenant}/extend");
    let body = json!({"days": 1, "stateEndsAt": end, "reason": WHY});
    for permissions in [
        &["invoices.view", "invoices.mark-paid", "audit.view"][..],
        &["tenants.extend"],
    ] {
        let staff = p.staff(permissions).await;
        let reply = send(&p.app, staff.send(Method::POST, &path, body.clone())).await;
        assert_error(&reply, StatusCode::FORBIDDEN, "E-110011", "_root");
    }

    // The person gets a smaller role while the request waits for the lock of the change.
    let staff = p.staff(&["invoices.view", "tenants.extend"]).await;
    let smaller = p.role(&["invoices.view"]).await;
    let mut watch = p.db.connect("postgres").await;
    let change = format!(
        "begin; select from platform_role where is_owner for no key update;
         update platform_staff set role_id = '{smaller}' where id = '{}'",
        staff.id
    );
    run(&mut p.superuser, &change).await;
    let (reply, ()) = tokio::join!(send(&p.app, staff.send(Method::POST, &path, body)), async {
        until_waiting(&mut watch, 1).await;
        run(&mut p.superuser, "commit").await;
    });
    assert_error(&reply, StatusCode::FORBIDDEN, "E-110011", "_root");
    assert!(p.log().await.is_empty());
}

#[tokio::test]
async fn of_two_people_who_extend_a_shop_at_once_one_is_told_that_the_end_changed() {
    let (mut f, ..) = till_shop(&["Pusat"]).await;
    let tenant = f.tenant().await;
    let end: String = f
        .scalar("select identity_utc_text(trial_ends_at) from subscription")
        .await;
    let mut p = Platform::on(f.db).await;
    let (one, two) = (p.owner().await, p.owner().await);
    let path = format!("{TENANTS}/{tenant}/extend");
    let body = json!({"days": 7, "stateEndsAt": end, "reason": WHY});
    let requests = [&one, &two]
        .map(|staff| staff.send(Method::POST, &path, body.clone()))
        .into();

    let mut replies = p.send_at_once(requests, "select 1").await;

    replies.sort_by_key(|reply| reply.status);
    ok(&replies[0]);
    assert_error(&replies[1], StatusCode::CONFLICT, "E-700020", "stateEndsAt");
    assert_eq!(p.log().await.len(), 1);
}
