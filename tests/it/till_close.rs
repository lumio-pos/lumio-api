// `getShiftReport`, `getDayCloseReport`, `listDayCloseReports` and `listDayCloseTenderPayments`
// (`docs/contract/shifts-till-close.md`). Every sale is made by pushing it through `pushOperations`,
// as a till does, and every refund through `createRefund`, so the rows the reports read are the
// ones the server writes. A past business date has a fixed instant, so no test depends on the day
// it runs on.

use axum::http::{Method, StatusCode};
use serde_json::{Value, json};

use crate::common::{
    Reply, SignedIn, assert_error, bearer, denied,
    device::{KEY_A, Till},
    fixture::{Fixture, ITEMS, column, created, id, item, ok},
    out_of_scope, query_refused, send,
    sync::{
        COFFEE, Ctx, accept_tender, bill, cash_and_qris, changed, free_line, free_sale, statuses,
        till_shop,
    },
};

const MANAGER_EMAIL: &str = "dewi@warungsiti.example";
const CASHIER_EMAIL: &str = "agus@warungsiti.example";
// 10:00 in Jakarta on this business date, which the outlet cuts at midnight.
const DAY: &str = "2025-06-01";
const SOLD: &str = "2025-06-01T03:00:00.000Z";

fn report_path(date: &str) -> String {
    format!("/outlets/{}/day-close-reports/{date}", id(1))
}

fn payments_path(date: &str) -> String {
    format!("{}/non-cash-payments", report_path(date))
}

fn list_path(query: &str) -> String {
    format!("/outlets/{}/day-close-reports?{query}", id(1))
}

fn shift_report_path(number: u32) -> String {
    format!("/shifts/{}/report", id(1000 + number))
}

struct Shop {
    f: Fixture,
    owner: SignedIn,
    till: Till,
    ctx: Ctx,
    cash: String,
    qris: String,
}

async fn shop() -> Shop {
    let (mut f, owner, till, mut ctx) = till_shop(&["Kedai 1", "Kedai 2"]).await;
    created(&f.post(ITEMS, &owner, &item(COFFEE, "Es kopi susu")).await);
    let (cash, qris) = cash_and_qris(&mut f).await;
    accept_tender(&mut f, &qris).await;
    // The till was enrolled long before the past day that the tests read.
    f.run("update device_enrolment set enrolled_at = '2025-01-01T00:00:00Z'")
        .await;
    ctx.at = SOLD.to_owned();
    Shop {
        f,
        owner,
        till,
        ctx,
        cash,
        qris,
    }
}

impl Shop {
    // Pushes the operations and checks that every one was applied.
    async fn push(&self, operations: &[Value]) {
        let reply = self.f.push(&self.till, operations, 0).await;
        assert!(
            statuses(&reply).iter().all(|status| *status == "applied"),
            "{}",
            reply.body
        );
    }

    fn cash_bill(&self, n: u32, shift: u32) -> Value {
        bill(&self.ctx, &self.cash, n, shift)
    }

    // The clean bill paid 44000 with the QRIS tender, with the reference number.
    fn card_bill(&self, n: u32, shift: u32, reference: Option<&str>) -> Value {
        changed(
            bill(&self.ctx, &self.cash, n, shift),
            &[
                ("/tenders/0/tenderId", json!(self.qris)),
                ("/tenders/0/kind", json!("edc_qris")),
                ("/tenders/0/name", json!("QRIS")),
                ("/tenders/0/tenderedAmount", json!(null)),
                ("/tenders/0/referenceNumber", json!(reference)),
                ("/changeAmount", json!(0)),
            ],
        )
    }

    async fn get(&self, path: &str) -> Reply {
        self.f.get(path, &self.owner).await
    }

    async fn report(&self, date: &str) -> Value {
        ok(&self.get(&report_path(date)).await).clone()
    }

    async fn payments(&self, query: &str) -> Reply {
        self.get(&format!("{}?{query}", payments_path(DAY))).await
    }

    async fn today(&mut self) -> String {
        self.f
            .scalar(&format!("select business_date(now(), '{}')::text", id(1)))
            .await
    }

    // A refund of one coffee of the sale `n` in the tender, which the owner makes in the back office.
    async fn refund(&self, n: u32, refund: u32, tender: &str, shift: Option<u32>) -> Reply {
        let body = json!({
            "id": id(8000 + refund),
            "reason": "customer_returned",
            "note": null,
            "lines": [{
                "saleLineId": id(5000 + n),
                "quantity": 1,
                "stockAction": "return_to_stock",
            }],
            "tenderId": tender,
            "referenceNumber": "RF-1",
            "shiftId": shift.map(|shift| id(1000 + shift)),
        });
        self.f
            .post(
                &format!("/sales/{}/refunds", id(4000 + n)),
                &self.owner,
                &body,
            )
            .await
    }
}

fn names(totals: &Value) -> Vec<&str> {
    column(totals, "tenderName")
}

fn row<'a>(totals: &'a Value, name: &str) -> &'a Value {
    totals
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["tenderName"] == name)
        .unwrap_or_else(|| panic!("{name} in {totals}"))
}

// ---- The day close -------------------------------------------------------------------------

#[tokio::test]
async fn a_day_adds_up_the_cash_and_the_tenders_of_its_shifts() {
    let s = shop().await;
    let c = &s.ctx;
    s.push(&[
        c.open(1, 1, 100_000),
        c.sale(2, s.cash_bill(1, 1)),
        c.sale(3, s.card_bill(2, 1, Some("QR-1"))),
        c.movement(4, 1, "pay_in", 10_000, "Float"),
        c.close(5, 1, 150_000),
    ])
    .await;

    let report = s.report(DAY).await;
    assert_eq!(report["outletId"], id(1));
    assert_eq!(report["businessDate"], DAY);
    assert_eq!(report["timeZone"], "Asia/Jakarta");
    assert_eq!(report["businessDayStartsAt"], "2025-05-31T17:00:00.000Z");
    assert_eq!(report["businessDayEndsAt"], "2025-06-01T17:00:00.000Z");
    assert!(report["generatedAt"].is_string());
    assert_eq!(report["isComplete"], true);

    // The cash sale was paid 50000 for 44000: the change is not taken twice.
    let totals = &report["tenderTotals"];
    assert_eq!(names(totals), ["QRIS", "Tunai"]);
    let cash = row(totals, "Tunai");
    assert_eq!(cash["kind"], "cash");
    assert_eq!(cash["paymentCount"], 1);
    assert_eq!(cash["paidAmount"], 44_000);
    assert_eq!(cash["refundedAmount"], 0);
    assert_eq!(cash["netAmount"], 44_000);
    assert_eq!(row(totals, "QRIS")["kind"], "edc_qris");
    assert_eq!(row(totals, "QRIS")["paidAmount"], 44_000);

    let summary = &report["cash"];
    assert_eq!(summary["openingFloat"], 100_000);
    assert_eq!(summary["breakdown"]["cashSales"], 44_000);
    assert_eq!(summary["breakdown"]["payIns"], 10_000);
    assert_eq!(summary["expectedCash"], 154_000);
    assert_eq!(summary["countedCash"], 150_000);
    assert_eq!(summary["cashDifference"], -4_000);

    assert_eq!(column(&report["shifts"], "id"), [id(1001)]);
    assert_eq!(report["devices"][0]["deviceId"], s.till.device.device);
    assert_eq!(report["devices"][0]["hasOpenShift"], false);
    assert_eq!(report["devices"][0]["mayHavePendingSales"], false);
    assert_eq!(report["nonCashPaymentCount"], 1);
    assert_eq!(report["quarantinedOperationCount"], 0);
    assert_eq!(report["unknownShiftOperationCount"], 0);

    // A day with no shift adds up to nothing, and the cash is a plain 0.
    let empty = s.report("2025-06-02").await;
    assert_eq!(empty["tenderTotals"], json!([]));
    assert_eq!(empty["shifts"], json!([]));
    assert_eq!(empty["cash"]["expectedCash"], 0);
    assert_eq!(empty["cash"]["countedCash"], 0);
    assert_eq!(empty["cash"]["cashDifference"], 0);
    assert_eq!(empty["isComplete"], true);
}

#[tokio::test]
async fn a_shift_across_midnight_counts_on_its_opening_day_and_a_late_sale_counts_live() {
    let s = shop().await;
    // 23:30 in Jakarta on the day, and the sale 00:30 on the next one.
    let mut evening = s.ctx.clone();
    evening.at = "2025-06-01T16:30:00.000Z".to_owned();
    let mut after = s.ctx.clone();
    after.at = "2025-06-01T17:30:00.000Z".to_owned();
    let sale = bill(&after, &s.cash, 1, 1);
    s.push(&[
        evening.open(1, 1, 0),
        after.sale(2, sale),
        after.close(3, 1, 44_000),
    ])
    .await;

    let report = s.report(DAY).await;
    assert_eq!(report["tenderTotals"][0]["paidAmount"], 44_000);
    assert_eq!(report["cash"]["cashDifference"], 0);
    assert_eq!(s.report("2025-06-02").await["tenderTotals"], json!([]));

    // A sale that reaches the server after the close is in the closed day at once.
    let late = bill(&after, &s.cash, 2, 1);
    s.push(&[after.sale(4, late)]).await;
    let report = s.report(DAY).await;
    assert_eq!(report["tenderTotals"][0]["paidAmount"], 88_000);
    assert_eq!(report["tenderTotals"][0]["paymentCount"], 2);
    assert_eq!(report["cash"]["expectedCash"], 88_000);
    assert_eq!(report["cash"]["cashDifference"], -44_000);
}

#[tokio::test]
async fn a_refund_counts_in_the_day_of_its_shift_and_a_cash_refund_lowers_the_cash() {
    let s = shop().await;
    let c = &s.ctx;
    s.push(&[
        c.open(1, 1, 100_000),
        c.sale(2, s.cash_bill(1, 1)),
        c.sale(3, s.card_bill(2, 1, Some("QR-1"))),
    ])
    .await;

    // The refund is made today and names the shift of the past day.
    created(&s.refund(1, 1, &s.cash, Some(1)).await);
    created(&s.refund(2, 2, &s.qris, Some(1)).await);
    let report = s.report(DAY).await;
    assert_eq!(report["cash"]["breakdown"]["cashRefunds"], 22_000);
    assert_eq!(report["cash"]["expectedCash"], 122_000);
    let totals = &report["tenderTotals"];
    assert_eq!(row(totals, "Tunai")["refundedAmount"], 22_000);
    assert_eq!(row(totals, "Tunai")["netAmount"], 22_000);
    assert_eq!(row(totals, "QRIS")["refundedAmount"], 22_000);

    // The list holds the card payment and the card refund, never the cash.
    let reply = s.payments("sort=amount").await;
    let rows = ok(&reply);
    assert_eq!(reply.body["meta"]["total"], 2);
    assert_eq!(column(rows, "kind"), ["refund", "sale_payment"]);
    assert_eq!(rows[0]["amount"], 22_000);
    assert_eq!(rows[0]["shiftId"], id(1001));
    assert_eq!(rows[0]["referenceNumber"], "RF-1");
    assert_eq!(rows[1]["receiptNumber"], "A01-000002");
    assert_eq!(rows[1]["deviceId"], s.till.device.device);
}

#[tokio::test]
async fn a_refund_of_nothing_changes_no_cash() {
    let s = shop().await;
    let item = free_line(5050, 1, COFFEE, 1, None, &[]);
    let free = free_sale(&s.ctx, 3, vec![item]);
    let c = &s.ctx;
    s.push(&[c.open(1, 1, 100_000), c.sale(2, free)]).await;
    let body = json!({
        "id": id(8001),
        "reason": "customer_returned",
        "note": null,
        "lines": [{"saleLineId": id(5050), "quantity": 1, "stockAction": "return_to_stock"}],
        "tenderId": s.cash,
        "referenceNumber": null,
        "shiftId": id(1001),
    });
    let reply =
        s.f.post(&format!("/sales/{}/refunds", id(4003)), &s.owner, &body)
            .await;
    assert_eq!(created(&reply)["totalAmount"], 0);
    let report = s.report(DAY).await;
    assert_eq!(report["cash"]["expectedCash"], 100_000);
    assert_eq!(report["cash"]["breakdown"]["cashRefunds"], 0);
    assert_eq!(report["tenderTotals"], json!([]));
}

#[tokio::test]
async fn a_card_refund_with_no_shift_is_listed_on_the_day_it_was_made() {
    let mut s = shop().await;
    let c = &s.ctx;
    s.push(&[
        c.open(1, 1, 0),
        c.sale(2, s.card_bill(1, 1, Some("QR-1"))),
        c.close(3, 1, 0),
    ])
    .await;
    created(&s.refund(1, 1, &s.qris, None).await);

    // The past day keeps the payment alone.
    let past = s.report(DAY).await;
    assert_eq!(past["tenderTotals"][0]["refundedAmount"], 0);
    assert_eq!(past["nonCashPaymentCount"], 1);

    let today = s.today().await;
    let report = s.report(&today).await;
    let total = &report["tenderTotals"][0];
    assert_eq!(total["tenderName"], "QRIS");
    assert_eq!(total["paidAmount"], 0);
    assert_eq!(total["refundedAmount"], 22_000);
    assert_eq!(total["netAmount"], -22_000);
    assert_eq!(report["nonCashPaymentCount"], 1);
    assert_eq!(report["shifts"], json!([]));

    let reply = s.get(&payments_path(&today)).await;
    let rows = ok(&reply);
    assert_eq!(rows[0]["kind"], "refund");
    assert_eq!(rows[0]["shiftId"], Value::Null);
    assert_eq!(rows[0]["deviceId"], Value::Null);
    assert_eq!(rows[0]["tenderName"], "QRIS");
    assert_eq!(rows[0]["amount"], 22_000);
}

#[tokio::test]
async fn a_sale_of_a_shift_the_server_lacks_is_counted_until_the_shift_arrives() {
    let s = shop().await;
    let c = &s.ctx;
    let reply = s.f.push(&s.till, &[c.sale(1, s.cash_bill(1, 9))], 0).await;
    assert_eq!(statuses(&reply), ["applied"]);
    let report = s.report(DAY).await;
    assert_eq!(report["tenderTotals"], json!([]));
    assert_eq!(report["unknownShiftOperationCount"], 1);
    // The count never keeps a day open: there is nothing for the owner to wait for.
    assert_eq!(report["isComplete"], true);

    s.push(&[c.open(2, 9, 0)]).await;
    let report = s.report(DAY).await;
    assert_eq!(report["unknownShiftOperationCount"], 0);
    assert_eq!(report["tenderTotals"][0]["paidAmount"], 44_000);
}

#[tokio::test]
async fn an_operation_the_server_set_aside_is_counted_and_keeps_the_day_complete() {
    let s = shop().await;
    // The movement has a NUL character in its note, which no payload may hold. The till clock of
    // every operation is 20 December 2026, so the count is of that day.
    let c = &s.ctx;
    let reply =
        s.f.push(&s.till, &[c.movement(1, 1, "pay_in", 100, "a\u{0}b")], 0)
            .await;
    assert_eq!(statuses(&reply), ["quarantined"]);
    let report = s.report("2026-12-20").await;
    assert_eq!(report["quarantinedOperationCount"], 1);
    assert_eq!(s.report(DAY).await["quarantinedOperationCount"], 0);
}

#[tokio::test]
async fn an_open_shift_or_a_close_with_no_count_leaves_the_counted_cash_null() {
    let s = shop().await;
    let c = &s.ctx;
    s.push(&[c.open(1, 1, 100_000)]).await;
    let report = s.report(DAY).await;
    assert_eq!(report["isComplete"], false);
    assert_eq!(report["devices"][0]["hasOpenShift"], true);
    assert_eq!(report["cash"]["countedCash"], Value::Null);
    assert_eq!(report["cash"]["cashDifference"], Value::Null);
    assert_eq!(report["cash"]["expectedCash"], 100_000);

    // The manager closes it with no count.
    let forced =
        s.f.post(
            &format!("/shifts/{}/close", id(1001)),
            &s.owner,
            &json!({"countedCash": null, "note": "The till was lost"}),
        )
        .await;
    ok(&forced);
    let report = s.report(DAY).await;
    assert_eq!(report["isComplete"], true);
    assert_eq!(report["cash"]["countedCash"], Value::Null);
    assert_eq!(report["cash"]["cashDifference"], Value::Null);
}

// ---- The business day across a change of the schedule ---------------------------------------

impl Shop {
    // A change of the schedule of the first outlet that holds from the instant, which is a start
    // of a business date under the new values, as `updateOutlet` makes it.
    async fn schedule(&mut self, from: &str, zone: &str, cutoff: &str) {
        self.f
            .run(&format!(
                "insert into outlet_business_day
                     (tenant_id, outlet_id, effective_from, time_zone, business_day_cutoff)
                 select tenant_id, id, '{from}', '{zone}', '{cutoff}'
                 from outlet where id = '{}'",
                id(1)
            ))
            .await;
    }

    async fn first_schedule(&mut self, zone: &str, cutoff: &str) {
        self.f
            .run(&format!(
                "update outlet_business_day set time_zone = '{zone}', business_day_cutoff = '{cutoff}'
                 where outlet_id = '{}' and effective_from = '-infinity'",
                id(1)
            ))
            .await;
    }

    async fn bounds(&self, date: &str) -> (String, String, String) {
        let report = self.report(date).await;
        let text = |key: &str| report[key].as_str().unwrap().to_owned();
        (
            text("businessDayStartsAt"),
            text("businessDayEndsAt"),
            text("timeZone"),
        )
    }
}

fn bounds(start: &str, end: &str, zone: &str) -> (String, String, String) {
    (start.to_owned(), end.to_owned(), zone.to_owned())
}

#[tokio::test]
async fn an_outlet_in_wita_or_wit_has_its_business_day_in_its_own_zone() {
    let mut s = shop().await;
    s.first_schedule("Asia/Makassar", "00:00").await;
    assert_eq!(
        s.bounds(DAY).await,
        bounds(
            "2025-05-31T16:00:00.000Z",
            "2025-06-01T16:00:00.000Z",
            "Asia/Makassar"
        )
    );
    s.first_schedule("Asia/Jayapura", "03:30").await;
    assert_eq!(
        s.bounds(DAY).await,
        bounds(
            "2025-05-31T18:30:00.000Z",
            "2025-06-01T18:30:00.000Z",
            "Asia/Jayapura"
        )
    );
}

#[tokio::test]
async fn an_earlier_cut_off_makes_one_short_day_and_the_next_starts_where_it_ends() {
    let mut s = shop().await;
    s.first_schedule("Asia/Jakarta", "04:00").await;
    // The change was made while 10 June ran on 04:00, so it holds from the first start of a date
    // under 02:00 after the end of 10 June under 04:00: 02:00 on 11 June.
    s.schedule("2025-06-10T19:00:00Z", "Asia/Jakarta", "02:00")
        .await;
    let zone = "Asia/Jakarta";
    assert_eq!(
        s.bounds("2025-06-09").await,
        bounds("2025-06-08T21:00:00.000Z", "2025-06-09T21:00:00.000Z", zone)
    );
    // 22 hours.
    assert_eq!(
        s.bounds("2025-06-10").await,
        bounds("2025-06-09T21:00:00.000Z", "2025-06-10T19:00:00.000Z", zone)
    );
    assert_eq!(
        s.bounds("2025-06-11").await,
        bounds("2025-06-10T19:00:00.000Z", "2025-06-11T19:00:00.000Z", zone)
    );
}

#[tokio::test]
async fn a_later_cut_off_makes_one_long_day() {
    let mut s = shop().await;
    s.first_schedule("Asia/Jakarta", "02:00").await;
    s.schedule("2025-06-09T21:00:00Z", "Asia/Jakarta", "04:00")
        .await;
    let zone = "Asia/Jakarta";
    assert_eq!(
        s.bounds("2025-06-09").await,
        bounds("2025-06-08T19:00:00.000Z", "2025-06-09T19:00:00.000Z", zone)
    );
    // 26 hours.
    assert_eq!(
        s.bounds("2025-06-10").await,
        bounds("2025-06-09T19:00:00.000Z", "2025-06-10T21:00:00.000Z", zone)
    );
    assert_eq!(
        s.bounds("2025-06-11").await,
        bounds("2025-06-10T21:00:00.000Z", "2025-06-11T21:00:00.000Z", zone)
    );
}

#[tokio::test]
async fn a_move_to_another_zone_changes_the_zone_of_the_days_after_it() {
    let mut s = shop().await;
    s.schedule("2025-06-10T15:00:00Z", "Asia/Jayapura", "00:00")
        .await;
    assert_eq!(
        s.bounds("2025-06-10").await,
        bounds(
            "2025-06-09T17:00:00.000Z",
            "2025-06-10T15:00:00.000Z",
            "Asia/Jakarta"
        )
    );
    assert_eq!(
        s.bounds("2025-06-11").await,
        bounds(
            "2025-06-10T15:00:00.000Z",
            "2025-06-11T15:00:00.000Z",
            "Asia/Jayapura"
        )
    );
}

// ---- Devices -------------------------------------------------------------------------------

#[tokio::test]
async fn a_device_is_listed_for_the_days_it_was_enrolled_to_the_outlet() {
    let mut s = shop().await;
    // Enrolled after the day ended.
    s.f.run("update device_enrolment set enrolled_at = '2025-06-02T00:00:00Z'")
        .await;
    assert_eq!(s.report(DAY).await["devices"], json!([]));

    // Enrolled to the outlet before the day, and moved to the other outlet before it too.
    s.f.run("update device_enrolment set enrolled_at = '2025-01-01T00:00:00Z'")
        .await;
    assert_eq!(s.report(DAY).await["devices"].as_array().unwrap().len(), 1);
    let device = s.till.device.device.clone();
    let moved = s.f.till_of(&s.owner, 2, &KEY_A, Some(&device)).await;
    s.f.run(&format!(
        "update device_enrolment set enrolled_at = '2025-03-01T00:00:00Z'
         where device_id = '{device}' and epoch = '{}'",
        moved.device.epoch
    ))
    .await;
    assert_eq!(s.report(DAY).await["devices"], json!([]));
    assert_eq!(
        s.report("2025-02-01").await["devices"][0]["deviceId"],
        device
    );
}

#[tokio::test]
async fn a_revoked_device_is_listed_until_it_pushes_an_empty_outbox() {
    let s = shop().await;
    ok(&s.f.revoke(&s.till.device.device, &s.owner).await);
    assert_eq!(s.report(DAY).await["devices"].as_array().unwrap().len(), 1);

    // The first empty outbox after the revoke is only answered `revoked`, and the next confirms it.
    ok(&s.f.push(&s.till, &[], 0).await);
    assert_eq!(s.report(DAY).await["devices"].as_array().unwrap().len(), 1);
    ok(&s.f.push(&s.till, &[], 0).await);
    assert_eq!(s.report(DAY).await["devices"], json!([]));
}

#[tokio::test]
async fn the_current_day_waits_for_a_device_that_may_still_hold_sales() {
    let mut s = shop().await;
    let today = s.today().await;
    let report = s.report(&today).await;
    assert_eq!(report["devices"][0]["mayHavePendingSales"], true);
    assert_eq!(report["devices"][0]["lastSyncAt"], Value::Null);
    assert_eq!(report["isComplete"], false);

    let range = format!("businessDateFrom={today}&businessDateTo={today}");
    let days = s.get(&list_path(&range)).await;
    assert_eq!(ok(&days)[0]["pendingDeviceCount"], 1);
    assert_eq!(
        ok(&days)[0]["pendingDeviceNames"],
        json!([report["devices"][0]["deviceName"]])
    );

    let device = format!("/devices/{}", s.till.device.device);
    assert_eq!(ok(&s.get(&device).await)["pendingOperationCount"], 0);
    ok(&s.f.push(&s.till, &[], 3).await);
    assert_eq!(ok(&s.get(&device).await)["pendingOperationCount"], 3);

    let reply = s.f.push(&s.till, &[], 0).await;
    ok(&reply);
    let report = s.report(&today).await;
    assert!(report["devices"][0]["lastSyncAt"].is_string());
    assert_eq!(report["devices"][0]["mayHavePendingSales"], true);
}

// ---- The payments of a day -----------------------------------------------------------------

#[tokio::test]
async fn the_payments_are_found_by_reference_and_ordered() {
    let s = shop().await;
    let c = &s.ctx;
    s.push(&[
        c.open(1, 1, 0),
        c.sale(2, s.card_bill(1, 1, Some("QR-1"))),
        c.sale(3, s.card_bill(2, 1, None)),
        c.sale(4, s.cash_bill(3, 1)),
        c.sale(5, s.card_bill(4, 1, Some("QR-2"))),
        c.sale(6, s.card_bill(5, 1, Some(""))),
    ])
    .await;

    let reply = s.payments("referenceNumber=QR-2").await;
    assert_eq!(column(ok(&reply), "receiptNumber"), ["A01-000004"]);
    let reply = s.payments("hasReference=false").await;
    assert_eq!(
        column(ok(&reply), "receiptNumber"),
        ["A01-000002", "A01-000005"]
    );
    assert_eq!(ok(&reply)[0]["referenceNumber"], Value::Null);
    assert_eq!(ok(&reply)[1]["referenceNumber"], Value::Null);
    let reply = s.payments("hasReference=true&sort=-referenceNumber").await;
    assert_eq!(column(ok(&reply), "referenceNumber"), ["QR-2", "QR-1"]);
    // A row with no reference comes last in either direction.
    let reply = s.payments("sort=referenceNumber").await;
    assert_eq!(
        ok(&reply)
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["referenceNumber"].clone())
            .collect::<Vec<_>>(),
        [json!("QR-1"), json!("QR-2"), Value::Null, Value::Null]
    );
    let reply = s.payments("sort=-referenceNumber").await;
    assert_eq!(ok(&reply)[2]["referenceNumber"], Value::Null);

    let tender = s.qris.clone();
    let device = s.till.device.device.clone();
    let reply = s
        .payments(&format!(
            "tenderId={tender}&deviceId={device}&shiftId={}&pageSize=2&page=2",
            id(1001)
        ))
        .await;
    assert_eq!(reply.body["meta"]["total"], 4);
    assert_eq!(ok(&reply).as_array().unwrap().len(), 2);
    let reply = s.payments(&format!("tenderId={}", s.cash)).await;
    assert_eq!(reply.body["meta"]["total"], 0);
}

#[tokio::test]
async fn payments_that_tie_never_repeat_or_skip_across_pages() {
    let s = shop().await;
    let c = &s.ctx;
    // Two sales of a till that gave the payment of each the same id, which only the sale tells apart.
    let same = |n: u32| {
        changed(
            s.card_bill(n, 1, Some("QR-1")),
            &[("/tenders/0/id", json!(id(6900)))],
        )
    };
    s.push(&[c.open(1, 1, 0), c.sale(2, same(1)), c.sale(3, same(2))])
        .await;
    for sort in ["amount", "-amount", "referenceNumber"] {
        let first = s.payments(&format!("sort={sort}&pageSize=1")).await;
        let second = s.payments(&format!("sort={sort}&pageSize=1&page=2")).await;
        let mut receipts = column(ok(&first), "receiptNumber");
        receipts.extend(column(ok(&second), "receiptNumber"));
        receipts.sort_unstable();
        assert_eq!(receipts, ["A01-000001", "A01-000002"], "{sort}");
    }
}

#[tokio::test]
async fn the_payment_list_refuses_what_it_cannot_read() {
    let s = shop().await;
    for (query, field) in [
        ("sort=receiptNumber", "sort"),
        ("tenderId=nope", "tenderId"),
        ("deviceId=nope", "deviceId"),
        ("shiftId=nope", "shiftId"),
        ("page=0", "page"),
        ("pageSize=201", "pageSize"),
        ("hasReference=maybe", "_root"),
        ("referenceNumber=a%00b", "referenceNumber"),
    ] {
        query_refused(&s.payments(query).await, field);
    }
    // The bearer token of a till is no session of the back office.
    let reply = send(
        &s.f.app,
        bearer(Method::GET, &payments_path(DAY), &s.till.access),
    )
    .await;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED, "{}", reply.body);
}

// ---- The list of days ----------------------------------------------------------------------

#[tokio::test]
async fn the_list_pages_through_the_days_newest_first() {
    let s = shop().await;
    let c = &s.ctx;
    s.push(&[
        c.open(1, 1, 0),
        c.sale(2, s.card_bill(1, 1, None)),
        c.close(3, 1, 0),
    ])
    .await;

    // 40 days from 1 May to 9 June.
    let range = "businessDateFrom=2025-05-01&businessDateTo=2025-06-09";
    let first = s.get(&list_path(range)).await;
    let days = ok(&first);
    assert_eq!(first.body["meta"]["total"], 40);
    assert_eq!(days.as_array().unwrap().len(), 31);
    assert_eq!(days[0]["businessDate"], "2025-06-09");
    assert_eq!(days[8]["businessDate"], DAY);
    assert_eq!(days[8]["isComplete"], true);
    assert_eq!(days[8]["openShiftCount"], 0);
    assert_eq!(days[8]["pendingDeviceCount"], 0);
    assert_eq!(days[8]["pendingDeviceNames"], json!([]));
    assert_eq!(days[8]["cashDifference"], 0);
    assert_eq!(days[8]["tenderTotals"][0]["tenderName"], "QRIS");
    assert_eq!(days[0]["tenderTotals"], json!([]));

    let second = s.get(&list_path(&format!("{range}&page=2"))).await;
    let rest = ok(&second);
    assert_eq!(rest.as_array().unwrap().len(), 9);
    assert_eq!(rest[8]["businessDate"], "2025-05-01");

    let oldest = s
        .get(&list_path(&format!("{range}&sort=businessDate&pageSize=2")))
        .await;
    assert_eq!(
        column(ok(&oldest), "businessDate"),
        ["2025-05-01", "2025-05-02"]
    );
}

#[tokio::test]
async fn a_range_that_makes_no_sense_is_refused() {
    let mut s = shop().await;
    let today = s.today().await;
    // A missing bound cannot be read as a whole, so it is on `_root`.
    let refused = [
        // 94 days, one more than the cap.
        (
            "businessDateFrom=2025-01-01&businessDateTo=2025-04-04",
            "businessDateTo",
        ),
        (
            "businessDateFrom=2025-06-02&businessDateTo=2025-06-01",
            "businessDateFrom",
        ),
        ("businessDateFrom=2025-06-01", "_root"),
        ("businessDateTo=2025-06-01", "_root"),
        (
            "businessDateFrom=2025-06-01&businessDateTo=2999-01-01",
            "businessDateTo",
        ),
        (
            "businessDateFrom=2025-02-30&businessDateTo=2025-03-01",
            "businessDateFrom",
        ),
        (
            "businessDateFrom=2025-06-01&businessDateTo=2025-02-30",
            "businessDateTo",
        ),
        (
            "businessDateFrom=2025-6-1&businessDateTo=2025-06-02",
            "businessDateFrom",
        ),
        (
            "businessDateFrom=2025-06-01&businessDateTo=2025-06-02&sort=paidAt",
            "sort",
        ),
        (
            "businessDateFrom=2025-06-01&businessDateTo=2025-06-02&pageSize=0",
            "pageSize",
        ),
    ];
    for (query, field) in refused {
        query_refused(&s.get(&list_path(query)).await, field);
    }
    // 93 days and the current day are the last that are read.
    let reply = s
        .get(&list_path(
            "businessDateFrom=2025-01-01&businessDateTo=2025-04-03&pageSize=1",
        ))
        .await;
    assert_eq!(reply.body["meta"]["total"], 93);
    let reply = s
        .get(&list_path(&format!(
            "businessDateFrom={today}&businessDateTo={today}"
        )))
        .await;
    assert_eq!(ok(&reply)[0]["businessDate"], today);
    for date in ["2025-02-30", "2999-01-01", "yesterday"] {
        query_refused(&s.get(&report_path(date)).await, "businessDate");
    }
}

// ---- Who may read --------------------------------------------------------------------------

#[tokio::test]
async fn the_reports_follow_the_role_and_the_outlets_of_the_reader() {
    let mut s = shop().await;
    s.push(&[s.ctx.open(1, 1, 0)]).await;
    let manager =
        s.f.add_staff(MANAGER_EMAIL, "Manager", &[id(1).as_str()])
            .await;
    let cashier = s.f.add_staff(CASHIER_EMAIL, "Cashier", &[]).await;

    for path in [
        report_path(DAY),
        payments_path(DAY),
        list_path("businessDateFrom=2025-06-01&businessDateTo=2025-06-01"),
        shift_report_path(1),
    ] {
        ok(&s.f.get(&path, &manager).await);
        // The permission comes first, whatever else is wrong.
        denied(&s.f.get(&path, &cashier).await);
    }
    denied(&s.f.get(&report_path("nope"), &cashier).await);

    // The manager works in the first outlet only, and an unknown outlet is the same refusal.
    let other = |tail: &str| format!("/outlets/{}/{tail}", id(2));
    out_of_scope(
        &s.f.get(&other(&format!("day-close-reports/{DAY}")), &manager)
            .await,
    );
    out_of_scope(
        &s.f.get(
            &other("day-close-reports?businessDateFrom=2025-06-01&businessDateTo=2025-06-01"),
            &manager,
        )
        .await,
    );
    out_of_scope(
        &s.f.get(
            &other(&format!("day-close-reports/{DAY}/non-cash-payments")),
            &manager,
        )
        .await,
    );
    out_of_scope(
        &s.f.get(
            &format!("/outlets/{}/day-close-reports/{DAY}", id(900)),
            &manager,
        )
        .await,
    );
    ok(&s
        .f
        .get(&other(&format!("day-close-reports/{DAY}")), &s.owner)
        .await);
}

#[tokio::test]
async fn a_read_only_tenant_still_reads_the_reports() {
    let mut s = shop().await;
    s.f.run("update subscription set trial_ends_at = now() - interval '8 days'")
        .await;
    ok(&s.get(&report_path(DAY)).await);
    ok(&s.payments("").await);
    ok(&s
        .get(&list_path(
            "businessDateFrom=2025-06-01&businessDateTo=2025-06-01",
        ))
        .await);
}

// ---- The report of a shift -----------------------------------------------------------------

#[tokio::test]
async fn a_shift_report_has_the_totals_the_movements_and_the_refund() {
    let s = shop().await;
    let c = &s.ctx;
    s.push(&[
        c.open(1, 1, 100_000),
        c.sale(2, s.cash_bill(1, 1)),
        c.sale(3, s.card_bill(2, 1, Some("QR-1"))),
        c.movement(4, 1, "pay_out", 2_500, "Parkir"),
    ])
    .await;
    // A refund names an open shift, so it comes before the close.
    created(&s.refund(2, 1, &s.qris, Some(1)).await);
    s.push(&[c.close(5, 1, 141_500)]).await;

    let reply = s.get(&shift_report_path(1)).await;
    let report = ok(&reply);
    assert_eq!(report["shift"]["id"], id(1001));
    assert_eq!(report["shift"]["status"], "closed");
    assert_eq!(report["shift"]["cashDifference"], 0);
    assert_eq!(report["outletName"], "Kedai 1");
    assert_eq!(report["timeZone"], "Asia/Jakarta");
    assert_eq!(report["salesCount"], 2);
    assert_eq!(report["totalAmount"], 88_000);
    assert_eq!(report["passThroughAmount"], 0);
    assert_eq!(report["discountAmount"], 8_000);
    assert_eq!(report["taxAmount"], 8_000);
    assert_eq!(report["cashBreakdown"]["cashSales"], 44_000);
    assert_eq!(report["cashBreakdown"]["payOuts"], 2_500);
    assert_eq!(column(&report["cashMovements"], "kind"), ["pay_out"]);
    assert!(report["generatedAt"].is_string());
    let card = row(&report["tenderTotals"], "QRIS");
    assert_eq!(card["paidAmount"], 44_000);
    assert_eq!(card["refundedAmount"], 22_000);
    assert_eq!(card["netAmount"], 22_000);
    assert_eq!(row(&report["tenderTotals"], "Tunai")["paidAmount"], 44_000);

    // `getShift` carries the same totals.
    let detail = s.get(&format!("/shifts/{}", id(1001))).await;
    assert_eq!(ok(&detail)["tenderTotals"], report["tenderTotals"]);

    assert_error(
        &s.get(&shift_report_path(77)).await,
        StatusCode::NOT_FOUND,
        "E-150001",
        "_root",
    );
}

#[tokio::test]
async fn the_report_of_a_shift_of_another_outlet_is_not_found() {
    let mut s = shop().await;
    s.push(&[s.ctx.open(1, 1, 0)]).await;
    let manager =
        s.f.add_staff(MANAGER_EMAIL, "Manager", &[id(2).as_str()])
            .await;
    assert_error(
        &s.f.get(&shift_report_path(1), &manager).await,
        StatusCode::NOT_FOUND,
        "E-150001",
        "_root",
    );
}
