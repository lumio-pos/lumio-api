// The ingest of `refund.create` through `pushOperations` (`docs/contract/sync.md`,
// "RefundCreatePayload"). The money is paid back when the server hears of it, so no refund is
// refused, the cash always leaves the shift, and the units, the tax, the cost and the stock of a
// line come back once, whoever refunded them.

use axum::http::StatusCode;
use serde_json::{Value, json};

use crate::common::{
    Reply, SignedIn, assert_error,
    device::{KEY_A, KEY_B},
    fixture::{Fixture, ITEMS, column, commit_later, created, id, item, ok},
    send,
    sync::{
        COFFEE, Counter, Ctx, accept_tender, bill, cash_and_qris, changed, error, flags, flags_of,
        paid_sale, plain_line, pushed_refund, refund_body, results, service_lines, shift_path,
        statuses, sync_post, till_shop,
    },
};

const BREAD: u32 = 3002;
const TOP_UP: u32 = 3003;
const PIN: &str = "482916";
const FLOAT: i64 = 100_000;
const NONE: [&str; 0] = [];

struct Shop {
    f: Fixture,
    owner: SignedIn,
    // Two tills of the first outlet with the shifts 1 and 2 open.
    tills: [Counter; 2],
    cash: String,
    qris: String,
}

// A shop with 100 coffees at 625.25 that sold nothing yet.
async fn shop() -> Shop {
    let (mut f, owner, till, ctx) = till_shop(&["Kedai 1", "Kedai 2"]).await;
    for (number, name, kind) in [
        (COFFEE, "Es kopi susu", "goods"),
        (BREAD, "Roti bakar", "goods"),
        (TOP_UP, "Top-up DANA", "pass_through"),
    ] {
        let mut body = item(number, name);
        body["saleKind"] = json!(kind);
        body["isTaxed"] = json!(kind == "goods");
        body["isStocked"] = json!(number == COFFEE);
        created(&f.post(ITEMS, &owner, &body).await);
    }
    let receipt = json!({
        "id": id(1), "reference": null, "note": null,
        "lines": [{"itemId": id(COFFEE), "quantity": "100", "unitCostAmount": "625.25"}],
    });
    let path = format!("/outlets/{}/stock-receipts", id(1));
    created(&f.post(&path, &owner, &receipt).await);
    let (cash, qris) = cash_and_qris(&mut f).await;
    accept_tender(&mut f, &qris).await;
    let second = f.till(&owner, 1, &KEY_B).await;
    let second_ctx = Ctx {
        base: 500,
        epoch: second.device.epoch.clone(),
        ..ctx.clone()
    };
    let counter = |till, ctx| Counter { till, ctx, next: 1 };
    let mut shop = Shop {
        f,
        owner,
        tills: [counter(till, ctx), counter(second, second_ctx)],
        cash,
        qris,
    };
    for (which, shift) in [(0, 1), (1, 2)] {
        let open = shop.op(which, |ctx, sequence| ctx.open(sequence, shift, FLOAT));
        assert_eq!(shop.push(which, &[open]).await, [NONE]);
    }
    shop
}

// The shop after the bill 1: two coffees for 44000 in cash, 4000 of it tax.
async fn sold() -> Shop {
    let mut s = shop().await;
    s.bill(1).await;
    s
}

impl Shop {
    // The next operation of a till.
    fn op(&mut self, which: usize, make: impl Fn(&Ctx, i64) -> Value) -> Value {
        let c = &mut self.tills[which];
        c.next += 1;
        make(&c.ctx, c.next - 1)
    }

    async fn send(&self, which: usize, operations: &[Value]) -> Reply {
        self.f.push(&self.tills[which].till, operations, 0).await
    }

    // Pushes operations that must all be applied, and returns the flags of each.
    async fn push(&self, which: usize, operations: &[Value]) -> Vec<Vec<String>> {
        let reply = self.send(which, operations).await;
        assert_eq!(
            statuses(&reply),
            vec!["applied"; operations.len()],
            "{}",
            reply.body
        );
        flags(&reply)
            .into_iter()
            .map(|flags| flags.into_iter().map(str::to_owned).collect())
            .collect()
    }

    async fn sell(&mut self, payload: Value) {
        let operation = self.op(0, |ctx, sequence| ctx.sale(sequence, payload.clone()));
        assert_eq!(self.push(0, &[operation]).await, [NONE]);
    }

    async fn bill(&mut self, n: u32) {
        let payload = bill(&self.tills[0].ctx, &self.cash, n, 1);
        self.sell(payload).await;
    }

    // Pushes a refund as a new operation of a till and returns its flags.
    async fn refund(&mut self, which: usize, payload: &Value) -> Vec<String> {
        let operation = self.op(which, |ctx, sequence| ctx.refund(sequence, payload.clone()));
        self.push(which, &[operation]).await.remove(0)
    }

    // The refund `n` of the sale in cash on the first shift.
    fn in_cash(&self, n: u32, sale: u32, lines: &[(u32, i32, i64)]) -> Value {
        pushed_refund(&self.tills[0].ctx, n, sale, lines, &self.cash, "cash")
    }

    fn by_qris(&self, n: u32, sale: u32, lines: &[(u32, i32, i64)]) -> Value {
        pushed_refund(&self.tills[0].ctx, n, sale, lines, &self.qris, "edc_qris")
    }

    // `createRefund` of the back office by QRIS and without a shift.
    async fn office_refund(&self, n: u32, sale: u32, line: u32, quantity: i32) -> Reply {
        let body = refund_body(n, &[(line, quantity, "return_to_stock")], &self.qris, None);
        let path = format!("/sales/{}/refunds", id(4000 + sale));
        self.f.post(&path, &self.owner, &body).await
    }

    async fn get(&self, path: &str) -> Value {
        ok(&self.f.get(path, &self.owner).await).clone()
    }

    async fn shift(&self, n: u32) -> Value {
        self.get(&shift_path(n)).await
    }

    async fn expected_cash(&self, shift: u32) -> i64 {
        number(&self.shift(shift).await["shift"], "expectedCash")
    }

    async fn sale(&self, n: u32) -> Value {
        self.get(&format!("/sales/{}", id(4000 + n))).await
    }

    async fn stored(&self, n: u32) -> Value {
        self.get(&format!("/refunds/{}", id(8000 + n))).await
    }

    async fn on_hand(&mut self) -> i64 {
        self.f
            .scalar::<i64>(&format!(
                "select on_hand_milli from stock_level where item_id = '{}'",
                id(COFFEE)
            ))
            .await
            / 1000
    }

    // The cost and the counted amount of the line of a refund, `-` for null.
    async fn line_of(&mut self, n: u32) -> String {
        self.f
            .scalar(&format!(
                "select concat_ws('|', coalesce(cost_e4::text, '-'),
                                  coalesce(counted_amount::text, '-'))
                 from refund_line where refund_id = '{}'",
                id(8000 + n)
            ))
            .await
    }

    async fn day_of(&mut self, at: &str) -> String {
        self.f
            .scalar(&format!("select business_date('{at}', '{}')::text", id(1)))
            .await
    }

    // The `SalesTotals` of the last days, today included.
    async fn totals(&mut self) -> Value {
        let (from, to) = (self.f.at("-9 days").await, self.f.at("0").await);
        let (from, to) = (self.day_of(&from).await, self.day_of(&to).await);
        self.summary(&from, &to).await["grandTotals"].clone()
    }

    async fn summary(&self, from: &str, to: &str) -> Value {
        self.get(&format!(
            "/reports/sales-summary?businessDateFrom={from}&businessDateTo={to}"
        ))
        .await
    }

    // What the first shift took, paid back and has left in the tender.
    async fn tender(&self, tender: &str) -> [i64; 3] {
        let shift = self.shift(1).await;
        let row = shift["tenderTotals"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["tenderId"] == tender)
            .unwrap();
        ["paidAmount", "refundedAmount", "netAmount"].map(|field| number(row, field))
    }
}

fn number(object: &Value, field: &str) -> i64 {
    object[field].as_i64().unwrap()
}

fn numbers<const N: usize>(object: &Value, fields: [&str; N]) -> [i64; N] {
    fields.map(|field| number(object, field))
}

// ---- One refund ----------------------------------------------------------------------------

#[tokio::test]
async fn a_till_refunds_offline_and_cash_stock_sale_and_reports_follow() {
    let mut s = sold().await;
    let at = s.f.at("-3 days").await;
    let mut refund = s.in_cash(1, 1, &[(5001, 1, 22_000)]);
    refund["refundedAt"] = json!(at);
    assert_eq!(s.refund(0, &refund).await, NONE);

    assert_eq!(s.expected_cash(1).await, 122_000);
    assert_eq!(s.on_hand().await, 99);
    let sale = s.sale(1).await;
    assert_eq!(sale["status"], "partially_refunded");
    assert_eq!(sale["refunds"][0]["flags"], json!([]));
    let day = s.day_of(&at).await;
    let stored = s.stored(1).await;
    assert_eq!(
        numbers(&stored, ["totalAmount", "taxAmount"]),
        [22_000, 2_000]
    );
    assert_eq!(stored["createdAt"], at);
    assert_eq!(stored["businessDate"], day);
    assert_eq!(stored["deviceId"], s.tills[0].till.device.device);
    assert_eq!(stored["flags"], json!([]));
    let summary = s.summary(&day, &day).await;
    assert_eq!(
        numbers(&summary["grandTotals"], ["salesCount", "refundAmount"]),
        [0, 22_000]
    );
    let movements = s.get(&format!("{}/cash-movements", shift_path(1))).await;
    assert_eq!(column(&movements, "id"), [id(8001)]);
    assert_eq!(movements[0]["kind"], "cash_refund");
    assert_eq!(movements[0]["createdAt"], at);

    let entries: Vec<(String, String)> = sqlx::query_as(
        "select actor_staff_id::text, actor_device_id::text from audit_event
         where action = 'refund.create'",
    )
    .fetch_all(&mut s.f.superuser)
    .await
    .unwrap();
    let c = &s.tills[0];
    assert_eq!(
        entries,
        [(c.ctx.staff.clone(), c.till.device.device.clone())]
    );
}

#[tokio::test]
async fn the_reason_other_with_no_note_is_stored() {
    let mut s = sold().await;
    let refund = changed(
        s.in_cash(1, 1, &[(5001, 1, 22_000)]),
        &[
            ("/reason", json!("other")),
            ("/note", json!("")),
            ("/referenceNumber", json!("")),
        ],
    );
    assert_eq!(s.refund(0, &refund).await, NONE);
    let stored = s.stored(1).await;
    assert_eq!(stored["reason"], "other");
    assert_eq!(stored["note"], Value::Null);
    assert_eq!(stored["referenceNumber"], Value::Null);
}

#[tokio::test]
async fn a_text_that_is_too_long_is_cut_and_the_refund_counts() {
    let mut s = sold().await;
    let refund = changed(
        s.in_cash(1, 1, &[(5001, 1, 22_000)]),
        &[
            ("/note", json!("x".repeat(501))),
            ("/referenceNumber", json!("y".repeat(70))),
        ],
    );
    for _ in 0..2 {
        assert_eq!(s.refund(0, &refund).await, NONE);
        assert_eq!(s.expected_cash(1).await, 122_000);
    }
    let stored = s.stored(1).await;
    assert_eq!(stored["note"], "x".repeat(500));
    assert_eq!(stored["referenceNumber"], "y".repeat(64));
}

#[tokio::test]
async fn an_amount_off_the_rule_is_kept_and_flagged() {
    let mut s = sold().await;
    let refund = s.in_cash(1, 1, &[(5001, 1, 20_000)]);
    assert_eq!(s.refund(0, &refund).await, ["totals_mismatch"]);
    assert_eq!(s.expected_cash(1).await, 124_000);
    let stored = s.stored(1).await;
    assert_eq!(stored["totalAmount"], 20_000);
    assert_eq!(stored["flags"], json!(["totals_mismatch"]));
    let line = &s.sale(1).await["lines"][0];
    assert_eq!(
        numbers(line, ["refundedQuantity", "refundedAmount"]),
        [1, 22_000]
    );
}

#[tokio::test]
async fn a_role_without_the_permission_and_a_far_clock_are_flagged() {
    let mut s = sold().await;
    s.f.run("update role set permissions = '{sales.sell}' where name = 'Cashier'")
        .await;
    let cashier = s.f.role_id("Cashier").await;
    s.f.create_profile(&s.owner, 40, &cashier, &[1]).await;
    let at = s.f.at("-8 days").await;
    let refund = changed(
        s.in_cash(1, 1, &[(5001, 1, 22_000)]),
        &[("/staffId", json!(id(40))), ("/refundedAt", json!(at))],
    );
    assert_eq!(
        s.refund(0, &refund).await,
        ["clock_out_of_range", "staff_lacked_permission"]
    );
    assert_eq!(s.expected_cash(1).await, 122_000);
    let day = s.day_of(&at).await;
    assert_eq!(s.stored(1).await["businessDate"], day);
}

#[tokio::test]
async fn a_cashier_of_the_template_role_refunds_with_no_flag() {
    let mut s = sold().await;
    let cashier = s.f.role_id("Cashier").await;
    s.f.create_profile(&s.owner, 40, &cashier, &[1]).await;
    let refund = changed(
        s.in_cash(1, 1, &[(5001, 1, 22_000)]),
        &[("/staffId", json!(id(40)))],
    );
    assert_eq!(s.refund(0, &refund).await, NONE);
    assert_eq!(s.stored(1).await["staffId"], id(40));
    assert_eq!(s.expected_cash(1).await, 122_000);
}

#[tokio::test]
async fn a_read_only_tenant_and_a_revoked_device_still_store_their_refunds() {
    let mut s = sold().await;
    s.f.run("update subscription set trial_ends_at = now() - interval '8 days'")
        .await;
    let first = s.in_cash(1, 1, &[(5001, 1, 22_000)]);
    assert_eq!(s.refund(0, &first).await, NONE);
    let device = s.tills[0].till.device.device.clone();
    ok(&s.f.revoke(&device, &s.owner).await);
    let second = s.in_cash(2, 1, &[(5001, 1, 22_000)]);
    assert_eq!(s.refund(0, &second).await, NONE);
    assert_eq!(s.expected_cash(1).await, FLOAT);
    assert_eq!(s.sale(1).await["status"], "refunded");
}

#[tokio::test]
async fn a_payload_the_server_cannot_read_is_quarantined_with_the_field() {
    let mut s = sold().await;
    let good = s.in_cash(1, 1, &[(5001, 1, 22_000)]);
    let line = good["lines"][0].clone();
    let lines = |count: usize| json!(vec![line.clone(); count]);
    for (pointer, value, field) in [
        ("/lines/0/amount", json!(-1), "refundCreate.lines.0.amount"),
        (
            "/lines/0/amount",
            json!(10_000_000_000_001_i64),
            "refundCreate.lines.0.amount",
        ),
        ("/note", json!("a\u{0}b"), "refundCreate.note"),
        ("/lines", lines(0), "refundCreate.lines"),
        ("/lines", lines(201), "refundCreate.lines"),
        (
            "/refundedAt",
            json!("2026-12-20T09:00:00+00:00"),
            "refundCreate.refundedAt",
        ),
        ("/refundedAt", json!("2026-02-30T09:00:00Z"), "_root"),
        ("/reason", json!("broken"), "refundCreate"),
    ] {
        let bad = changed(good.clone(), &[(pointer, value)]);
        let operation = s.op(0, |ctx, sequence| ctx.refund(sequence, bad.clone()));
        let reply = s.send(0, &[operation]).await;
        let result = &results(&reply)[0];
        assert_eq!(result["status"], "quarantined", "{pointer}");
        assert_eq!(error(result), ("E-200003", field));
    }
    assert_eq!(s.f.count("refund").await, 0);
    assert_eq!(s.expected_cash(1).await, 144_000);
}

#[tokio::test]
async fn a_refund_beyond_the_stock_ledger_is_stored_without_stock() {
    let mut s = sold().await;
    s.f.run("update stock_level set on_hand_milli = 999999999999999")
        .await;
    let refund = s.in_cash(1, 1, &[(5001, 1, 22_000)]);
    assert_eq!(s.refund(0, &refund).await, ["totals_mismatch"]);
    assert_eq!(s.expected_cash(1).await, 122_000);
    let rows: i64 =
        s.f.scalar("select count(*) from stock_movement where refund_id is not null")
            .await;
    assert_eq!(rows, 0);
}

// ---- Two refunds of one sale ---------------------------------------------------------------

#[tokio::test]
async fn the_same_refund_online_and_in_the_push_counts_once() {
    let mut s = sold().await;
    s.bill(2).await;
    let staff = s.tills[0].ctx.staff.clone();
    let path = format!("/staff/{staff}/pin");
    ok(&s.f.put(&path, &s.owner, &json!({"pin": PIN})).await);
    let online = |s: &Shop, n: u32| {
        let mut body = refund_body(n, &[(5000 + n, 1, "return_to_stock")], &s.cash, Some(1));
        body["staffId"] = json!(staff);
        body["staffPin"] = json!(PIN);
        // The two that a till may leave out.
        for field in ["note", "referenceNumber"] {
            body.as_object_mut().unwrap().remove(field);
        }
        let path = format!("/sales/{}/refunds", id(4000 + n));
        sync_post(&path, &s.tills[0].till.access, None, body.to_string())
    };

    created(&send(&s.f.app, online(&s, 1)).await);
    let first = s.in_cash(1, 1, &[(5001, 1, 22_000)]);
    assert_eq!(s.refund(0, &first).await, NONE);
    assert_eq!(s.expected_cash(1).await, 166_000);

    let second = s.in_cash(2, 2, &[(5002, 1, 22_000)]);
    assert_eq!(s.refund(0, &second).await, NONE);
    let repeat = send(&s.f.app, online(&s, 2)).await;
    assert_eq!(ok(&repeat), &{
        // A device never sees a cost.
        let mut stored = s.stored(2).await;
        stored["lines"][0]["costAmount"] = Value::Null;
        stored
    });
    assert_eq!(s.expected_cash(1).await, 144_000);
    assert_eq!(s.f.count("refund").await, 2);
    assert_eq!(s.f.count("cash_movement").await, 2);

    let other = changed(second, &[("/lines/0/quantity", json!(2))]);
    let operation = s.op(0, |ctx, sequence| ctx.refund(sequence, other.clone()));
    let reply = s.send(0, &[operation]).await;
    assert_eq!(error(&results(&reply)[0]), ("E-200004", "_root"));
    assert_eq!(s.expected_cash(1).await, 144_000);

    // The push took the cash of the third before the server had its sale.
    let third = s.in_cash(3, 3, &[(5003, 1, 22_000)]);
    assert_eq!(s.refund(0, &third).await, ["unknown_reference"]);
    s.bill(3).await;
    created(&send(&s.f.app, online(&s, 3)).await);
    assert_eq!(s.expected_cash(1).await, 166_000);
    assert_eq!(s.f.count("cash_movement").await, 3);
}

#[tokio::test]
async fn units_refunded_elsewhere_are_paid_in_full_and_counted_once() {
    let mut s = sold().await;
    created(&s.office_refund(1, 1, 5001, 1).await);
    let both = s.in_cash(2, 1, &[(5001, 2, 44_000)]);
    assert_eq!(s.refund(0, &both).await, ["quantity_exceeded"]);
    assert_eq!(s.expected_cash(1).await, 100_000);
    let stored = s.stored(2).await;
    assert_eq!(
        numbers(&stored, ["totalAmount", "taxAmount"]),
        [44_000, 2_000]
    );
    assert_eq!(stored["lines"][0]["quantity"], 2);
    assert_eq!(s.line_of(2).await, "6252500|22000");
    assert_eq!(s.on_hand().await, 100);
    let sale = s.sale(1).await;
    assert_eq!(sale["status"], "refunded");
    let counted = ["refundedQuantity", "refundedAmount"];
    assert_eq!(numbers(&sale["lines"][0], counted), [2, 44_000]);
    let paid_back = ["refundAmount", "refundTaxAmount"];
    assert_eq!(numbers(&s.totals().await, paid_back), [66_000, 4_000]);

    let more = s.in_cash(3, 1, &[(5001, 1, 22_000)]);
    assert_eq!(s.refund(0, &more).await, ["quantity_exceeded"]);
    assert_eq!(s.expected_cash(1).await, 78_000);
    assert_eq!(s.stored(3).await["taxAmount"], 0);
    assert_eq!(s.line_of(3).await, "0|0");
    assert_eq!(s.on_hand().await, 100);
    let rows: i64 =
        s.f.scalar(&format!(
            "select count(*) from stock_movement where refund_id = '{}'",
            id(8003)
        ))
        .await;
    assert_eq!(rows, 0);
    assert_eq!(numbers(&s.totals().await, paid_back), [88_000, 4_000]);
}

#[tokio::test]
async fn a_top_up_paid_back_off_the_rule_comes_back_up_to_its_amount() {
    let mut s = shop().await;
    for (n, paid, totals) in [(1, 90_000, [10_000, 0]), (2, 105_000, [10_000, 5_000])] {
        let lines = service_lines(n, TOP_UP, 1, 100_000, 2_500);
        s.sell(paid_sale(&s.tills[0].ctx, n, lines, &s.cash, "cash"))
            .await;
        let refund = s.in_cash(n, n, &[(5000 + n, 1, paid)]);
        assert_eq!(s.refund(0, &refund).await, ["totals_mismatch"]);
        let sums = ["passThroughAmount", "refundAmount"];
        assert_eq!(numbers(&s.totals().await, sums), totals);
    }
}

#[tokio::test]
async fn a_refund_costs_the_same_by_both_ways() {
    let mut s = shop().await;
    for (sale, unit) in [(1, "-"), (2, "28000000")] {
        let line = 5000 + sale;
        let bread = plain_line(line, 1, BREAD, 3, 10_000);
        s.sell(paid_sale(
            &s.tills[0].ctx,
            sale,
            vec![bread],
            &s.cash,
            "cash",
        ))
        .await;
        let n = 10 * sale;
        created(&s.office_refund(n, sale, line, 1).await);
        assert_eq!(s.line_of(n).await, format!("{unit}|10000"));
        let one = s.in_cash(n + 1, sale, &[(line, 1, 10_000)]);
        assert_eq!(s.refund(0, &one).await, NONE);
        assert_eq!(s.line_of(n + 1).await, format!("{unit}|10000"));
        let mut two = s.in_cash(n + 2, sale, &[(line, 2, 20_000)]);
        two["shiftId"] = json!(id(1002));
        assert_eq!(s.refund(1, &two).await, ["quantity_exceeded"]);
        assert_eq!(s.line_of(n + 2).await, format!("{unit}|10000"));
        let last = s.in_cash(n + 3, sale, &[(line, 1, 10_000)]);
        assert_eq!(s.refund(0, &last).await, ["quantity_exceeded"]);
        let nothing = if unit == "-" { "-" } else { "0" };
        assert_eq!(s.line_of(n + 3).await, format!("{nothing}|0"));
        // The first sale was made with no known cost.
        s.f.type_cost(&s.owner, BREAD, "2800").await;
    }
    let rows: i64 =
        s.f.scalar("select count(*) from stock_movement where refund_id is not null")
            .await;
    assert_eq!(rows, 0);
}

#[tokio::test]
async fn a_right_till_that_missed_another_refund_is_not_flagged() {
    let mut s = shop().await;
    // Three breads of 4000 less a discount of 2000.
    for n in [1, 2] {
        let mut line = plain_line(5000 + n, 1, BREAD, 3, 4_000);
        line["discounts"] = json!([{
            "applicationId": id(7000 + n), "discountId": id(3201), "name": "Member",
            "kind": "amount", "scope": "line", "origin": "preset", "percent": null,
            "amount": 2_000, "reason": null, "beneficiaryStaffId": null,
        }]);
        line["netAmount"] = json!(10_000);
        line["totalAmount"] = json!(10_000);
        let sale = paid_sale(&s.tills[0].ctx, n, vec![line], &s.cash, "cash");
        s.sell(changed(
            sale,
            &[
                ("/itemsAmount", json!(12_000)),
                ("/discountAmount", json!(2_000)),
            ],
        ))
        .await;
    }
    let office = s.office_refund(1, 1, 5001, 1).await;
    assert_eq!(created(&office)["totalAmount"], 3_333);
    let right = s.in_cash(2, 1, &[(5001, 1, 3_333)]);
    assert_eq!(s.refund(0, &right).await, NONE);
    assert_eq!(s.sale(1).await["lines"][0]["refundedAmount"], 6_667);
    let wrong = s.in_cash(3, 2, &[(5002, 1, 3_330)]);
    assert_eq!(s.refund(0, &wrong).await, ["totals_mismatch"]);
}

#[tokio::test]
async fn a_refund_of_the_back_office_and_of_a_push_at_once_never_pass_what_was_sold() {
    let mut s = sold().await;
    let both = s.in_cash(2, 1, &[(5001, 2, 44_000)]);
    let operation = s.op(0, |ctx, sequence| ctx.refund(sequence, both.clone()));
    let lock = format!("select 1 from sale where id = '{}' for update", id(4001));
    let mut held = s.f.hold(&lock).await;
    let operations = [operation];
    let (office, pushed, ()) = tokio::join!(
        s.office_refund(1, 1, 5001, 1),
        s.send(0, &operations),
        commit_later(&mut held),
    );
    // Whichever is first, the till paid 44000.
    assert_eq!(statuses(&pushed), ["applied"], "{}", pushed.body);
    if office.status != StatusCode::CREATED {
        assert_error(
            &office,
            StatusCode::CONFLICT,
            "E-400004",
            "lines.0.quantity",
        );
    }
    let line = &s.sale(1).await["lines"][0];
    assert_eq!(
        numbers(line, ["refundedQuantity", "refundedAmount"]),
        [2, 44_000]
    );
    assert_eq!(s.expected_cash(1).await, FLOAT);
}

// ---- A refund that names what the server does not hold -------------------------------------

#[tokio::test]
async fn a_refund_that_cannot_be_stored_still_takes_its_cash_out() {
    let mut s = sold().await;
    s.bill(2).await;
    let far = s.f.till(&s.owner, 2, &KEY_A).await;
    let far_ctx = Ctx {
        base: 1000,
        epoch: far.device.epoch.clone(),
        ..s.tills[0].ctx.clone()
    };
    let operations = [
        far_ctx.open(1, 9, 0),
        far_ctx.sale(2, bill(&far_ctx, &s.cash, 3, 9)),
    ];
    assert_eq!(
        statuses(&s.f.push(&far, &operations, 0).await),
        ["applied"; 2]
    );

    let mut expected = 188_000;
    let mut kept = 0;
    // The unknown staff member is the last, because it leaves a reason on the shift.
    for (case, sale, lines, unknown) in [
        ("sale", 99, vec![(5001, 1, 22_000)], None),
        ("sale of another outlet", 3, vec![(5003, 1, 22_000)], None),
        ("line of another sale", 1, vec![(5002, 1, 22_000)], None),
        (
            "line twice",
            1,
            vec![(5001, 1, 11_000), (5001, 1, 11_000)],
            None,
        ),
        ("no unit", 1, vec![(5001, 0, 22_000)], None),
        ("tender", 1, vec![(5001, 1, 22_000)], Some("/tenderId")),
        ("staff", 1, vec![(5001, 1, 22_000)], Some("/staffId")),
    ] {
        let reasons = s.f.shift_reasons().await;
        assert_eq!(reasons, "{}", "{case}");
        for in_cash in [true, false] {
            let mut refund = if in_cash {
                s.in_cash(kept, sale, &lines)
            } else {
                s.by_qris(kept, sale, &lines)
            };
            if let Some(pointer) = unknown {
                refund = changed(refund, &[(pointer, json!(id(77)))]);
            }
            assert_eq!(s.refund(0, &refund).await, ["unknown_reference"], "{case}");
            kept += 1;
            if in_cash {
                expected -= 22_000;
            }
            assert_eq!(s.expected_cash(1).await, expected, "{case}");
            assert_eq!(s.f.count("shift_orphan_op").await, i64::from(kept));
            let (_, after) = s.f.audit_values("refund.create").await;
            assert_eq!(after.unwrap()["applied"], false);
        }
    }
    assert_eq!(s.f.shift_reasons().await, "{E-150012}");
    assert_eq!(
        s.shift(1).await["shift"]["flags"],
        json!(["unknown_reference"])
    );
    assert_eq!(s.f.count("refund").await, 0);
    assert_eq!(s.f.count("cash_movement").await, 7);
    assert_eq!(s.sale(1).await["status"], "paid");
    assert_eq!(s.totals().await["refundAmount"], 0);
}

impl Fixture {
    async fn shift_reasons(&mut self) -> String {
        self.scalar(&format!(
            "select flag_reasons::text from shift where id = '{}'",
            id(1001)
        ))
        .await
    }
}

#[tokio::test]
async fn a_refund_before_its_sale_gives_the_right_figures_when_it_comes_again() {
    for in_cash in [true, false] {
        let mut s = shop().await;
        let line = [(5001, 1, 22_000)];
        let (refund, tender, out) = if in_cash {
            (s.in_cash(1, 1, &line), s.cash.clone(), 22_000)
        } else {
            (s.by_qris(1, 1, &line), s.qris.clone(), 0)
        };
        for _ in 0..2 {
            assert_eq!(s.refund(0, &refund).await, ["unknown_reference"]);
            assert_eq!(s.expected_cash(1).await, FLOAT - out);
            assert_eq!(s.f.count("shift_orphan_op").await, 1);
            assert_eq!(s.f.audit_entries("refund.create").await, 1);
        }
        // Only the cash that was taken is compared.
        let kind = if in_cash { "edc_qris" } else { "cash" };
        for (pointer, value, is_other_cash) in [
            ("/lines/0/amount", json!(20_000), in_cash),
            ("/kind", json!(kind), true),
        ] {
            let other = changed(refund.clone(), &[(pointer, value)]);
            let operation = s.op(0, |ctx, sequence| ctx.refund(sequence, other.clone()));
            let reply = s.send(0, &[operation]).await;
            let result = &results(&reply)[0];
            if is_other_cash {
                assert_eq!(error(result), ("E-200004", "_root"), "{pointer}");
            } else {
                assert_eq!(flags_of(result), ["unknown_reference"], "{pointer}");
            }
            assert_eq!(s.expected_cash(1).await, FLOAT - out, "{pointer}");
        }
        s.bill(1).await;
        assert_eq!(s.expected_cash(1).await, 144_000 - out);

        assert_eq!(s.refund(0, &refund).await, NONE);
        assert_eq!(s.expected_cash(1).await, 144_000 - out);
        assert_eq!(s.f.count("refund").await, 1);
        assert_eq!(s.f.count("cash_movement").await, i64::from(in_cash));
        assert_eq!(
            numbers(&s.totals().await, ["refundAmount", "refundTaxAmount"]),
            [22_000, 2_000]
        );
        assert_eq!(s.on_hand().await, 99);
        assert_eq!(s.sale(1).await["status"], "partially_refunded");
        let paid = if in_cash { 44_000 } else { 0 };
        assert_eq!(s.tender(&tender).await, [paid, 22_000, paid - 22_000]);
        let at = s.tills[0].ctx.at.clone();
        let day = s.day_of(&at).await;
        let payments = s
            .get(&format!(
                "/outlets/{}/day-close-reports/{day}/non-cash-payments",
                id(1)
            ))
            .await;
        let listed: &[String] = if in_cash { &[] } else { &[id(8001)] };
        assert_eq!(column(&payments, "paymentId"), listed);
    }
}

#[tokio::test]
async fn a_kept_refund_that_is_written_another_way_is_the_same_refund() {
    let mut s = shop().await;
    let refund = s.in_cash(1, 1, &[(5001, 1, 22_000), (5002, 1, 10_000)]);
    let at = s.tills[0].ctx.at.replace('Z', "000Z");
    let again = changed(
        s.in_cash(1, 1, &[(5002, 1, 10_000), (5001, 1, 22_000)]),
        &[("/refundedAt", json!(at))],
    );
    for payload in [&refund, &again] {
        assert_eq!(s.refund(0, payload).await, ["unknown_reference"]);
        assert_eq!(s.expected_cash(1).await, 68_000);
        assert_eq!(s.f.count("shift_orphan_op").await, 1);
    }
    let lines = vec![
        plain_line(5001, 1, BREAD, 1, 22_000),
        plain_line(5002, 2, BREAD, 1, 10_000),
    ];
    s.sell(paid_sale(&s.tills[0].ctx, 1, lines, &s.cash, "cash"))
        .await;
    assert_eq!(s.refund(0, &again).await, NONE);
    assert_eq!(s.expected_cash(1).await, FLOAT);
    assert_eq!(s.stored(1).await["totalAmount"], 32_000);
    assert_eq!(s.sale(1).await["status"], "refunded");
}

#[tokio::test]
async fn a_refund_before_its_shift_counts_when_the_shift_opens() {
    let mut s = shop().await;
    let mut refund = s.in_cash(1, 1, &[(5001, 1, 22_000)]);
    refund["shiftId"] = json!(id(1003));
    let now = s.f.at("0").await;
    let today = s.day_of(&now).await;
    let path = format!("/outlets/{}/day-close-reports/{today}", id(1));
    // Without its sale, then stored without its shift, then again.
    for flagged in [vec!["unknown_reference"], vec!["unknown_reference"], vec![]] {
        assert_eq!(s.refund(0, &refund).await, flagged);
        assert_eq!(s.get(&path).await["unknownShiftOperationCount"], 1);
        if s.f.count("sale").await == 0 {
            s.bill(1).await;
        }
    }
    assert_eq!(s.f.count("refund").await, 1);
    let open = s.op(0, |ctx, sequence| ctx.open(sequence, 3, 50_000));
    assert_eq!(
        s.push(0, &[open]).await,
        [["second_open_on_device", "unknown_reference"]]
    );
    let shift = s.shift(3).await;
    assert_eq!(shift["shift"]["expectedCash"], 28_000);
    assert_eq!(shift["cashBreakdown"]["cashRefunds"], 22_000);
    assert_eq!(s.get(&path).await["unknownShiftOperationCount"], 0);
}

#[tokio::test]
async fn a_refund_after_a_force_close_counts_and_flags_the_shift() {
    let mut s = sold().await;
    let forced = json!({"countedCash": 144_000, "note": "The till was lost"});
    let path = format!("{}/close", shift_path(1));
    ok(&s.f.post(&path, &s.owner, &forced).await);
    let refund = s.in_cash(1, 1, &[(5001, 1, 22_000)]);
    assert_eq!(s.refund(0, &refund).await, NONE);
    let shift = &s.shift(1).await["shift"];
    assert_eq!(shift["expectedCash"], 122_000);
    assert_eq!(shift["flags"], json!(["ops_after_close"]));
}

#[tokio::test]
async fn a_refund_that_cannot_be_stored_puts_its_flags_on_the_shift() {
    let mut s = shop().await;
    s.f.run("update role set permissions = '{sales.sell}' where name = 'Cashier'")
        .await;
    let cashier = s.f.role_id("Cashier").await;
    s.f.create_profile(&s.owner, 40, &cashier, &[1]).await;
    let forced = json!({"countedCash": FLOAT, "note": "The till was lost"});
    let path = format!("{}/close", shift_path(1));
    ok(&s.f.post(&path, &s.owner, &forced).await);
    let at = s.f.at("-8 days").await;
    let refund = changed(
        s.in_cash(1, 1, &[(5001, 1, 22_000)]),
        &[("/staffId", json!(id(40))), ("/refundedAt", json!(at))],
    );
    let raised = [
        "ops_after_close",
        "staff_lacked_permission",
        "clock_out_of_range",
        "unknown_reference",
    ];
    assert_eq!(s.refund(0, &refund).await, raised);
    let shift = &s.shift(1).await["shift"];
    assert_eq!(shift["flags"], json!(raised));
    assert_eq!(shift["expectedCash"], 78_000);
}

#[tokio::test]
async fn a_refund_in_the_shift_of_another_till_is_flagged() {
    let mut s = sold().await;
    let mut refund = s.in_cash(1, 1, &[(5001, 1, 22_000)]);
    refund["shiftId"] = json!(id(1002));
    assert_eq!(s.refund(0, &refund).await, ["unknown_reference"]);
    assert_eq!(s.stored(1).await["shiftId"], id(1002));
    assert_eq!(s.expected_cash(1).await, 144_000);
    assert_eq!(s.expected_cash(2).await, 78_000);
}

// ---- What a till does with a refund and a sale ----------------------------------------------

#[tokio::test]
async fn a_swap_leaves_the_right_cash() {
    for (units, qris, change, expected) in [(1, 0, 14_000, 130_000), (2, 16_000, 0, 144_000)] {
        let mut s = sold().await;
        let bread = plain_line(5002, 1, BREAD, units, 30_000);
        let mut sale = paid_sale(&s.tills[0].ctx, 2, vec![bread], &s.cash, "cash");
        let paid = 30_000 * units - qris;
        sale["tenders"][0]["amount"] = json!(paid);
        sale["tenders"][0]["tenderedAmount"] = json!(44_000);
        sale["changeAmount"] = json!(change);
        if qris > 0 {
            let mut rest = sale["tenders"][0].clone();
            rest["id"] = json!(id(6502));
            rest["tenderId"] = json!(s.qris);
            rest["kind"] = json!("edc_qris");
            rest["amount"] = json!(qris);
            rest["tenderedAmount"] = Value::Null;
            sale["tenders"].as_array_mut().unwrap().push(rest);
        }
        let refund = s.in_cash(1, 1, &[(5001, 2, 44_000)]);
        let operations = [
            s.op(0, |ctx, sequence| ctx.refund(sequence, refund.clone())),
            s.op(0, |ctx, sequence| ctx.sale(sequence, sale.clone())),
        ];
        assert_eq!(s.push(0, &operations).await, [NONE; 2]);
        assert_eq!(s.expected_cash(1).await, expected);
        assert_eq!(s.on_hand().await, 100);
        assert_eq!(
            s.tender(&s.cash).await,
            [44_000 + paid, 44_000, paid],
            "{units}"
        );
    }
}

#[tokio::test]
async fn a_wrong_tender_is_put_right_by_a_refund_and_a_sale() {
    let mut s = sold().await;
    let mut refund = s.in_cash(1, 1, &[(5001, 2, 44_000)]);
    refund["reason"] = json!("cashier_error");
    let right = changed(
        bill(&s.tills[0].ctx, &s.qris, 2, 1),
        &[
            ("/tenders/0/kind", json!("edc_qris")),
            ("/tenders/0/tenderedAmount", Value::Null),
            ("/changeAmount", json!(0)),
        ],
    );
    let operations = [
        s.op(0, |ctx, sequence| ctx.refund(sequence, refund.clone())),
        s.op(0, |ctx, sequence| ctx.sale(sequence, right.clone())),
    ];
    assert_eq!(s.push(0, &operations).await, [NONE; 2]);
    assert_eq!(s.expected_cash(1).await, FLOAT);
    assert_eq!(s.tender(&s.cash).await, [44_000, 44_000, 0]);
    assert_eq!(s.tender(&s.qris).await, [44_000, 0, 44_000]);
    assert_eq!(
        numbers(
            &s.totals().await,
            [
                "totalAmount",
                "refundAmount",
                "taxAmount",
                "refundTaxAmount"
            ]
        ),
        [88_000, 44_000, 8_000, 4_000]
    );
    assert_eq!(s.on_hand().await, 98);
}
