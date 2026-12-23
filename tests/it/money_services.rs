// The services that hand money on, such as a top-up (`docs/contract/sync.md`, "Money that only
// passes through"): only the fee is sales, and the reports show the money apart. The till sells on
// a past day and refunds on the next one, and the back office refunds today, so each is on a day of
// its own.

use axum::{
    body::{Body, to_bytes},
    http::{Request, header},
};
use serde_json::{Value, json};
use tower::ServiceExt;

use crate::common::{
    SignedIn,
    device::Till,
    fixture::{Fixture, ITEMS, column, created, id, item, ok, profit},
    sync::{
        Ctx, cash_and_qris, changed, flags, paid_sale, plain_line, pushed_refund, service_lines,
        statuses, till_shop,
    },
};

const TOP_UP: u32 = 3001;
const DEPOSIT: u32 = 3002;
const WITHDRAWAL: u32 = 3003;
const NOODLES: u32 = 3004;
// 10:00 in Jakarta on this business date, which the outlet cuts at midnight.
const DAY: &str = "2025-06-01";
const SOLD: &str = "2025-06-01T03:00:00.000Z";
const DAY2: &str = "2025-06-02";
const REFUNDED: &str = "2025-06-02T03:00:00.000Z";
const FLOAT: i64 = 1_000_000;

struct Shop {
    f: Fixture,
    owner: SignedIn,
    till: Till,
    ctx: Ctx,
    cash: String,
    qris: String,
    today: String,
}

// A shop whose till has opened the first shift.
async fn shop() -> Shop {
    let (mut f, owner, till, mut ctx) = till_shop(&["Kedai 1"]).await;
    for (number, name, kind) in [
        (TOP_UP, "Top-up DANA", "pass_through"),
        (DEPOSIT, "Setor tunai", "pass_through"),
        (WITHDRAWAL, "Tarik tunai", "cash_withdrawal"),
        (NOODLES, "Mi instan", "goods"),
    ] {
        let mut body = item(number, name);
        body["saleKind"] = json!(kind);
        body["isTaxed"] = json!(false);
        body["isStocked"] = json!(kind == "goods");
        created(&f.post(ITEMS, &owner, &body).await);
    }
    let (cash, qris) = cash_and_qris(&mut f).await;
    f.run(&format!(
        "insert into outlet_tender (tenant_id, outlet_id, tender_id, position)
         select tenant_id, id, '{qris}', 5 from outlet"
    ))
    .await;
    // The till was enrolled long before the past day it sells on.
    f.run("update device_enrolment set enrolled_at = '2025-01-01T00:00:00Z'")
        .await;
    ctx.at = SOLD.to_owned();
    let today = f
        .scalar(&format!("select business_date(now(), '{}')::text", id(1)))
        .await;
    let shop = Shop {
        f,
        owner,
        till,
        ctx,
        cash,
        qris,
        today,
    };
    shop.push(shop.ctx.open(1, 1, FLOAT)).await;
    shop
}

impl Shop {
    // Pushes one operation, which must be applied, and returns the flags of its result.
    async fn push(&self, operation: Value) -> Vec<String> {
        let reply = self.f.push(&self.till, &[operation], 0).await;
        assert_eq!(statuses(&reply), ["applied"], "{}", reply.body);
        flags(&reply)[0].iter().map(|&flag| flag.into()).collect()
    }

    // Pushes a sale whose only flag is that its day is long past.
    async fn sell(&self, sequence: i64, sale: Value) {
        let flags = self.push(self.ctx.sale(sequence, sale)).await;
        assert_eq!(flags, ["clock_out_of_range"]);
    }

    fn cash_sale(&self, n: u32, lines: Vec<Value>) -> Value {
        paid_sale(&self.ctx, n, lines, &self.cash, "cash")
    }

    fn qris_sale(&self, n: u32, lines: Vec<Value>) -> Value {
        changed(
            paid_sale(&self.ctx, n, lines, &self.qris, "edc_qris"),
            &[("/tenders/0/referenceNumber", json!("QR-1"))],
        )
    }

    // The sale 1: a top-up of 100000 with a fee of 2500, paid with 105000 in cash.
    fn top_up(&self) -> Value {
        changed(
            self.cash_sale(1, service_lines(1, TOP_UP, 1, 100_000, 2_500)),
            &[
                ("/tenders/0/tenderedAmount", json!(105_000)),
                ("/changeAmount", json!(2_500)),
            ],
        )
    }

    // Sells a cash withdrawal of 100000 with a fee of 5000 as the sale 1: 105000 by QRIS, and the
    // cash that leaves the drawer.
    async fn withdraw(&self) {
        let lines = service_lines(1, WITHDRAWAL, 1, 100_000, 5_000);
        self.sell(2, self.qris_sale(1, lines)).await;
        self.push(self.ctx.movement(3, 1, "pay_out", 100_000, "R-000001"))
            .await;
    }

    // Refunds one unit of each line of the sale 1 in the tender, on the shift, and returns the
    // amount paid back.
    async fn refund(&self, lines: &[u32], action: &str, tender: &str) -> i64 {
        let body = json!({
            "id": id(8001),
            "reason": "other",
            "note": "Top-up gagal",
            "lines": lines
                .iter()
                .map(|line| json!({
                    "saleLineId": id(*line), "quantity": 1, "stockAction": action,
                }))
                .collect::<Vec<_>>(),
            "tenderId": tender,
            "referenceNumber": null,
            "shiftId": id(1001),
        });
        let path = format!("/sales/{}/refunds", id(4001));
        created(&self.f.post(&path, &self.owner, &body).await)["totalAmount"]
            .as_i64()
            .unwrap()
    }

    // The till pays back lines of the sale 1 in cash on DAY2 and does not know that the back office
    // refunded units of them. Each line is (line id number, quantity, amount).
    async fn refund_on_the_till(&self, lines: &[(u32, i32, i64)]) {
        let refund = changed(
            pushed_refund(&self.ctx, 2, 1, lines, &self.cash, "cash"),
            &[("/refundedAt", json!(REFUNDED))],
        );
        let flags = self.push(self.ctx.refund(3, refund)).await;
        assert_eq!(flags, ["clock_out_of_range", "quantity_exceeded"]);
    }

    async fn get(&self, path: &str) -> Value {
        ok(&self.f.get(path, &self.owner).await).clone()
    }

    async fn sale(&self) -> Value {
        self.get(&format!("/sales/{}", id(4001))).await
    }

    // The `SalesTotals` of a day.
    async fn totals(&self, day: &str) -> Value {
        self.get(&format!("/reports/sales-summary?{}", range(day)))
            .await["grandTotals"]
            .clone()
    }

    async fn item_rows(&self, day: &str) -> Value {
        self.get(&format!(
            "/reports/item-sales?{}&sort=-passThroughAmount",
            range(day)
        ))
        .await
    }

    async fn profit(&self, day: &str) -> Value {
        profit(&self.totals(day).await, &self.item_rows(day).await)
    }

    async fn shift_report(&self) -> Value {
        self.get(&format!("/shifts/{}/report", id(1001))).await
    }

    async fn drawer(&self) -> i64 {
        number(&self.shift_report().await["shift"], "expectedCash") - FLOAT
    }

    // The records of an exported file, each without its CRLF.
    async fn records(&self, report: &str, day: &str) -> Vec<String> {
        let request = Request::get(format!("/reports/{report}/export?{}", range(day)))
            .header(header::COOKIE, &self.owner.cookie)
            .body(Body::empty())
            .unwrap();
        let response = self.f.app.clone().oneshot(request).await.unwrap();
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        String::from_utf8(bytes.to_vec())
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    // The payments hold the money that passes through and the reports show it apart. Every refund
    // of these tests names the shift, so the day close of its day has all the payments.
    async fn payments_are_the_sales_and_the_money_passed_on(&self) {
        let close = self
            .get(&format!("/outlets/{}/day-close-reports/{DAY}", id(1)))
            .await;
        let net: i64 = close["tenderTotals"]
            .as_array()
            .unwrap()
            .iter()
            .map(|tender| number(tender, "netAmount"))
            .sum();
        let mut split = 0;
        for day in [DAY, DAY2, &self.today] {
            let totals = self.totals(day).await;
            split += number(&totals, "totalAmount") - number(&totals, "refundAmount")
                + number(&totals, "passThroughAmount");
        }
        assert_eq!(net, split);
    }
}

fn range(day: &str) -> String {
    format!("businessDateFrom={day}&businessDateTo={day}")
}

fn number(object: &Value, field: &str) -> i64 {
    object[field].as_i64().unwrap()
}

fn split(object: &Value) -> [i64; 2] {
    ["refundAmount", "passThroughAmount"].map(|field| number(object, field))
}

// ---- The sales -----------------------------------------------------------------------------

#[tokio::test]
async fn the_examples_of_the_owner_give_the_drawer_and_the_sales_the_owner_wrote() {
    let s = shop().await;
    let c = &s.ctx;
    let noodles = vec![plain_line(5002, 1, NOODLES, 1, 3_500)];
    let withdrawal = service_lines(3, WITHDRAWAL, 1, 100_000, 5_000);
    let deposit = service_lines(4, DEPOSIT, 1, 100_000, 5_000);
    let paid_out = |sequence, amount, note| c.movement(sequence, 1, "pay_out", amount, note);
    // What each one adds to the drawer, the sales and the money passed on.
    let mut sums = [0, 0, 0];
    for (operations, adds) in [
        (vec![c.sale(2, s.cash_sale(2, noodles))], [3_500, 3_500, 0]),
        (vec![c.sale(3, s.top_up())], [102_500, 2_500, 100_000]),
        (
            vec![
                c.sale(4, s.qris_sale(3, withdrawal)),
                paid_out(5, 100_000, "R-000003"),
            ],
            [-100_000, 5_000, 100_000],
        ),
        (
            vec![c.sale(6, s.cash_sale(4, deposit))],
            [105_000, 5_000, 100_000],
        ),
        (vec![paid_out(7, 500_000, "Bank")], [-500_000, 0, 0]),
        (vec![paid_out(8, 200_000, "Supplier")], [-200_000, 0, 0]),
        (vec![paid_out(9, 50_000, "Listrik")], [-50_000, 0, 0]),
    ] {
        for operation in operations {
            s.push(operation).await;
        }
        for (sum, add) in sums.iter_mut().zip(adds) {
            *sum += add;
        }
        let report = s.shift_report().await;
        assert_eq!(
            [
                number(&report["shift"], "expectedCash") - FLOAT,
                number(&report, "totalAmount"),
                number(&report, "passThroughAmount"),
            ],
            sums
        );
    }

    assert_eq!(
        s.totals(DAY).await,
        json!({
            "salesCount": 4, "itemsAmount": 16_000, "discountAmount": 0, "taxAmount": 0,
            "totalAmount": 16_000, "salesExcludingTaxAmount": 16_000, "refundAmount": 0,
            "refundTaxAmount": 0, "passThroughAmount": 300_000, "costAmount": "0",
            "grossProfitAmount": "0", "uncostedAmount": 16_000,
        })
    );
    // The most money first, and ties by the item.
    let rows = s.item_rows(DAY).await;
    let rows: Vec<_> = rows
        .as_array()
        .unwrap()
        .iter()
        .map(|row| {
            let [quantity, items, passed_on] =
                ["quantity", "itemsAmount", "passThroughAmount"].map(|field| number(row, field));
            (row["itemId"].clone(), quantity, items, passed_on)
        })
        .collect();
    assert_eq!(
        rows,
        [
            (json!(id(TOP_UP)), 1, 2_500, 100_000),
            (json!(id(DEPOSIT)), 1, 5_000, 100_000),
            (json!(id(WITHDRAWAL)), 1, 5_000, 100_000),
            (json!(id(NOODLES)), 1, 3_500, 0),
        ]
    );

    let report = s.shift_report().await;
    assert_eq!(report["salesCount"], 4);
    let close = s
        .get(&format!("/outlets/{}/day-close-reports/{DAY}", id(1)))
        .await;
    for (breakdown, expected_cash) in [
        (&report["cashBreakdown"], &report["shift"]["expectedCash"]),
        (&close["cash"]["breakdown"], &close["cash"]["expectedCash"]),
    ] {
        assert_eq!(breakdown["cashSales"], 211_000);
        assert_eq!(breakdown["cashRefunds"], 0);
        assert_eq!(breakdown["payIns"], 0);
        assert_eq!(breakdown["payOuts"], 850_000);
        assert_eq!(*expected_cash, 361_000);
    }
    let tenders: Vec<_> = close["tenderTotals"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tender| {
            (
                tender["kind"].as_str().unwrap(),
                number(tender, "paymentCount"),
                number(tender, "paidAmount"),
            )
        })
        .collect();
    assert_eq!(tenders, [("cash", 3, 211_000), ("edc_qris", 1, 105_000)]);
    assert_eq!(close["nonCashPaymentCount"], 1);
    let payments = s
        .get(&format!(
            "/outlets/{}/day-close-reports/{DAY}/non-cash-payments",
            id(1)
        ))
        .await;
    assert_eq!(column(&payments, "referenceNumber"), ["QR-1"]);
    assert_eq!(payments[0]["amount"], 105_000);

    let summary = s.records("sales_summary", DAY).await;
    assert_eq!(summary.len(), 2);
    assert!(summary[1].ends_with(",4,16000,0,0,16000,16000,0,0,300000,0,0,16000"));
    let items = s.records("item_sales", DAY).await;
    let ends = [
        ",1,2500,0,100000,0,0,2500",
        ",1,5000,0,100000,0,0,5000",
        ",1,5000,0,100000,0,0,5000",
        ",1,3500,0,0,0,0,3500",
    ];
    assert_eq!(items.len(), 1 + ends.len());
    for (record, end) in items[1..].iter().zip(ends) {
        assert!(record.ends_with(end), "{record}");
    }
    let lines = s.records("sales_refunds", DAY).await;
    assert_eq!(lines.len(), 1 + 7);
    let marked: Vec<_> = lines
        .iter()
        .filter(|line| line.ends_with(",true"))
        .collect();
    assert_eq!(marked.len(), 3);
    for line in marked {
        assert!(line.contains(",1,100000,0,100000,false,"), "{line}");
    }
    s.payments_are_the_sales_and_the_money_passed_on().await;
}

#[tokio::test]
async fn an_order_discount_and_the_tax_never_touch_the_money_passed_on() {
    let s = shop().await;
    let mut lines = service_lines(1, TOP_UP, 1, 100_000, 2_500);
    lines.push(plain_line(5900, 3, NOODLES, 1, 3_500));
    // An order discount of 1000 over 3500 and 2500, and PBJT of 10 percent on top of the goods.
    for (line, share, tax) in [(2, 583, 292), (1, 417, 0)] {
        let net = number(&lines[line], "netAmount") - share;
        lines[line]["discounts"] = json!([order_discount(share)]);
        lines[line]["netAmount"] = json!(net);
        lines[line]["totalAmount"] = json!(net + tax);
    }
    lines[2]["taxRatePercent"] = json!("10");
    let mut sale = changed(
        s.cash_sale(1, lines),
        &[
            ("/itemsAmount", json!(106_000)),
            ("/discountAmount", json!(1_000)),
            ("/taxAmount", json!(292)),
        ],
    );
    sale["taxes"] = json!([{
        "taxType": "pbjt", "ratePercent": "10", "baseAmount": 2_917, "amount": 292,
    }]);
    assert_eq!(sale["totalAmount"], 105_292);
    s.sell(2, sale).await;
    assert_eq!(
        s.totals(DAY).await,
        json!({
            "salesCount": 1, "itemsAmount": 6_000, "discountAmount": 1_000, "taxAmount": 292,
            "totalAmount": 5_292, "salesExcludingTaxAmount": 5_000, "refundAmount": 0,
            "refundTaxAmount": 0, "passThroughAmount": 100_000, "costAmount": "0",
            "grossProfitAmount": "0", "uncostedAmount": 5_000,
        })
    );
    s.payments_are_the_sales_and_the_money_passed_on().await;
}

fn order_discount(amount: i64) -> Value {
    json!({
        "applicationId": id(7001), "discountId": id(3201), "name": "Member", "kind": "amount",
        "scope": "order", "origin": "preset", "percent": null, "amount": amount, "reason": null,
        "beneficiaryStaffId": null,
    })
}

#[tokio::test]
async fn a_marked_line_with_a_tax_rate_or_a_discount_is_flagged_and_stored() {
    let s = shop().await;
    let mut lines = service_lines(1, TOP_UP, 1, 100_000, 2_500);
    lines[0]["discounts"] = json!([order_discount(1_000)]);
    lines[0]["netAmount"] = json!(99_000);
    lines[0]["totalAmount"] = json!(99_000);
    let discounted = changed(
        s.cash_sale(1, lines),
        &[
            ("/itemsAmount", json!(102_500)),
            ("/discountAmount", json!(1_000)),
        ],
    );
    let mut lines = service_lines(2, TOP_UP, 1, 100_000, 2_500);
    lines[0]["taxRatePercent"] = json!("10");
    let taxed = s.cash_sale(2, lines);

    let flagged = ["clock_out_of_range", "totals_mismatch"];
    assert_eq!(s.push(s.ctx.sale(2, discounted)).await, flagged);
    // The figures still add up: 3500 less 1000 is 2500.
    let totals = s.totals(DAY).await;
    let figures = [
        "itemsAmount",
        "discountAmount",
        "totalAmount",
        "passThroughAmount",
    ];
    assert_eq!(
        figures.map(|field| number(&totals, field)),
        [3_500, 1_000, 2_500, 99_000]
    );
    assert_eq!(s.push(s.ctx.sale(3, taxed)).await, flagged);
    s.payments_are_the_sales_and_the_money_passed_on().await;
}

#[tokio::test]
async fn a_service_costs_its_admin_cost_once() {
    let s = shop().await;
    s.f.type_cost(&s.owner, TOP_UP, "1000").await;
    s.sell(2, s.top_up()).await;
    let sale = s.sale().await;
    assert_eq!(sale["totalAmount"], 102_500);
    let lines = &sale["lines"];
    assert_eq!(lines[0]["isPassThrough"], true);
    assert_eq!(lines[0]["costAmount"], Value::Null);
    assert_eq!(lines[1]["isPassThrough"], false);
    assert_eq!(lines[1]["costAmount"], "1000");
}

// ---- The refunds ---------------------------------------------------------------------------

#[tokio::test]
async fn a_failed_top_up_is_paid_back_with_the_fee() {
    let s = shop().await;
    s.sell(2, s.top_up()).await;
    assert_eq!(
        s.refund(&[5001, 5501], "return_to_stock", &s.cash).await,
        102_500
    );
    assert_eq!(split(&s.totals(&s.today).await), [2_500, -100_000]);
    let rows = s.item_rows(&s.today).await;
    assert_eq!(column(&rows, "itemId"), [id(TOP_UP)]);
    assert_eq!(rows[0]["quantity"], 0);
    assert_eq!(rows[0]["passThroughAmount"], -100_000);
    let records = s.records("sales_refunds", &s.today).await;
    let ends = [
        ",100000,false,,other,return_to_stock,true",
        ",2500,false,,other,return_to_stock,false",
    ];
    assert_eq!(records.len(), 1 + ends.len());
    for (record, end) in records[1..].iter().zip(ends) {
        assert!(record.ends_with(end), "{record}");
    }
    assert_eq!(s.drawer().await, 0);
    assert_eq!(s.sale().await["status"], "refunded");
    // The day of the sale and the report of the shift keep the sale as it was made.
    assert_eq!(split(&s.totals(DAY).await), [0, 100_000]);
    let report = s.shift_report().await;
    assert_eq!(report["totalAmount"], 2_500);
    assert_eq!(report["passThroughAmount"], 100_000);
    s.payments_are_the_sales_and_the_money_passed_on().await;
}

#[tokio::test]
async fn a_failed_top_up_is_paid_back_and_the_fee_stays() {
    let s = shop().await;
    s.sell(2, s.top_up()).await;
    assert_eq!(s.refund(&[5001], "return_to_stock", &s.cash).await, 100_000);
    assert_eq!(split(&s.totals(&s.today).await), [0, -100_000]);
    assert_eq!(s.drawer().await, 2_500);
    assert_eq!(s.sale().await["status"], "partially_refunded");
    s.payments_are_the_sales_and_the_money_passed_on().await;
}

#[tokio::test]
async fn money_that_is_gone_counts_as_a_loss_and_stays_passed_on() {
    let s = shop().await;
    s.sell(2, s.top_up()).await;
    assert_eq!(s.refund(&[5001, 5501], "waste", &s.cash).await, 102_500);
    assert_eq!(split(&s.totals(&s.today).await), [102_500, 0]);
    let rows = s.item_rows(&s.today).await;
    assert_eq!(column(&rows, "itemId"), [id(TOP_UP)]);
    assert_eq!(rows[0]["quantity"], 0);
    assert_eq!(rows[0]["passThroughAmount"], 0);
    // The admin cost is unknown, so the fee that is paid back is no loss.
    assert_eq!(s.profit(&s.today).await, json!(["0", "-100000", -2_500]));
    s.payments_are_the_sales_and_the_money_passed_on().await;
}

#[tokio::test]
async fn a_failed_service_gives_its_cost_back() {
    let s = shop().await;
    s.f.type_cost(&s.owner, TOP_UP, "1000").await;
    s.sell(2, s.top_up()).await;
    s.refund(&[5001, 5501], "return_to_stock", &s.cash).await;
    assert_eq!(s.profit(DAY).await, json!(["1000", "1500", 0]));
    assert_eq!(s.profit(&s.today).await, json!(["-1000", "-1500", 0]));
    assert_eq!(split(&s.totals(&s.today).await), [2_500, -100_000]);
}

#[tokio::test]
async fn money_that_is_gone_is_a_loss_in_full() {
    let s = shop().await;
    s.f.type_cost(&s.owner, TOP_UP, "1000").await;
    s.sell(2, s.top_up()).await;
    s.refund(&[5001, 5501], "waste", &s.cash).await;
    assert_eq!(s.profit(DAY).await, json!(["1000", "1500", 0]));
    assert_eq!(s.profit(&s.today).await, json!(["0", "-102500", 0]));
}

#[tokio::test]
async fn two_tills_that_refund_one_failed_top_up_lose_the_money_once() {
    let s = shop().await;
    s.f.type_cost(&s.owner, TOP_UP, "0").await;
    s.sell(2, s.top_up()).await;
    s.refund(&[5001, 5501], "return_to_stock", &s.cash).await;
    s.refund_on_the_till(&[(5001, 1, 100_000), (5501, 1, 2_500)])
        .await;
    assert_eq!(split(&s.totals(&s.today).await), [2_500, -100_000]);
    assert_eq!(s.profit(&s.today).await, json!(["0", "-2500", 0]));
    assert_eq!(split(&s.totals(DAY2).await), [102_500, 0]);
    assert_eq!(s.profit(DAY2).await, json!(["0", "-102500", 0]));

    // With the sale, which earned 2500 and passed 100000 on.
    let mut sums = [0, 0, 0];
    for day in [DAY, DAY2, &s.today] {
        let totals = s.totals(day).await;
        let [refunded, passed_on] = split(&totals);
        let gross = totals["grossProfitAmount"].as_str().unwrap();
        for (sum, add) in sums
            .iter_mut()
            .zip([refunded, passed_on, gross.parse().unwrap()])
        {
            *sum += add;
        }
    }
    assert_eq!(sums, [105_000, 0, -102_500]);
    s.payments_are_the_sales_and_the_money_passed_on().await;
}

#[tokio::test]
async fn a_second_refund_of_goods_without_a_cost_is_a_loss() {
    let s = shop().await;
    let goods = vec![plain_line(5001, 1, NOODLES, 1, 10_000)];
    s.sell(2, s.cash_sale(1, goods)).await;
    s.refund(&[5001], "return_to_stock", &s.cash).await;
    s.refund_on_the_till(&[(5001, 1, 10_000)]).await;
    assert_eq!(s.profit(&s.today).await, json!(["0", "0", -10_000]));
    assert_eq!(s.profit(DAY2).await, json!(["0", "-10000", 0]));
}

#[tokio::test]
async fn a_refund_of_more_units_than_were_left_loses_only_the_units_above() {
    let s = shop().await;
    let goods = vec![plain_line(5001, 1, NOODLES, 3, 10_000)];
    s.sell(2, s.cash_sale(1, goods)).await;
    s.refund(&[5001], "return_to_stock", &s.cash).await;
    s.refund_on_the_till(&[(5001, 3, 30_000)]).await;
    assert_eq!(s.profit(&s.today).await, json!(["0", "0", -10_000]));
    assert_eq!(s.profit(DAY2).await, json!(["0", "-10000", -20_000]));
}

#[tokio::test]
async fn a_cash_withdrawal_that_is_taken_back_leaves_nothing() {
    let s = shop().await;
    s.withdraw().await;
    assert_eq!(
        s.refund(&[5001, 5501], "return_to_stock", &s.qris).await,
        105_000
    );
    s.push(s.ctx.movement(4, 1, "pay_in", 100_000, "R-000001"))
        .await;
    let report = s.shift_report().await;
    assert_eq!(report["tenderTotals"][0]["netAmount"], 0);
    assert_eq!(report["cashBreakdown"]["payIns"], 100_000);
    assert_eq!(report["cashBreakdown"]["payOuts"], 100_000);
    assert_eq!(s.drawer().await, 0);
    assert_eq!(split(&s.totals(&s.today).await), [5_000, -100_000]);
    s.payments_are_the_sales_and_the_money_passed_on().await;
}

#[tokio::test]
async fn a_cash_withdrawal_whose_transfer_never_came_is_a_loss() {
    let s = shop().await;
    s.withdraw().await;
    assert_eq!(s.refund(&[5001, 5501], "waste", &s.qris).await, 105_000);
    let report = s.shift_report().await;
    assert_eq!(report["tenderTotals"][0]["netAmount"], 0);
    assert_eq!(s.drawer().await, -100_000);
    assert_eq!(split(&s.totals(&s.today).await), [105_000, 0]);
    s.payments_are_the_sales_and_the_money_passed_on().await;
}

#[tokio::test]
async fn two_top_ups_in_one_line_come_back_one_at_a_time() {
    let s = shop().await;
    let lines = service_lines(1, TOP_UP, 2, 50_000, 2_500);
    s.sell(2, s.cash_sale(1, lines)).await;
    assert_eq!(s.refund(&[5001], "return_to_stock", &s.cash).await, 50_000);
    assert_eq!(split(&s.totals(&s.today).await), [0, -50_000]);
    s.payments_are_the_sales_and_the_money_passed_on().await;
}
