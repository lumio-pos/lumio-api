// `getSalesSummaryReport`, `listItemSalesReport`, `exportReport`, `getCashSummaryReport`,
// `listCashMovementReport` and `getProfitReport` (`docs/contract/reports-owner-app.md`). Every sale is made by pushing it through `pushOperations`,
// as a till does, and every refund through `createRefund`, so the figures under test are the ones
// the server keeps as it stores them, and each is checked against a direct sum over the stored
// rows. A past business date has a fixed instant, so no test depends on the day it runs on.

use axum::{
    body::{Body, to_bytes},
    http::{HeaderMap, Method, Request, StatusCode, header},
    response::Response,
};
use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

use serde_json::{Value, json};
use tower::ServiceExt;

use crate::common::{
    Reply, SignedIn, assert_error, bearer, denied,
    device::{KEY_B, Till},
    fixture::{
        Fixture, ITEMS, PROFIT_FIELDS, column, commit_later, created, id, ingredient, item, ok,
        profit,
    },
    invalid_query, out_of_scope, query_refused, send, sign_up,
    sync::{
        COFFEE, Ctx, accept_tender, bill, cash_and_qris, changed, free_line, free_sale, paid_sale,
        plain_line, refund_body, service_lines, statuses, sync_post, till_shop,
    },
};
use crate::shifts::reasoned;

const MANAGER_EMAIL: &str = "dewi@warungsiti.example";
const CASHIER_EMAIL: &str = "agus@warungsiti.example";
const OTHER_EMAIL: &str = "budi@kopibudi.example";
const TEA: u32 = 3002;
const SPECIAL: u32 = 3003;
const BREAD: u32 = 3004;
const TOP_UP: u32 = 3011;
const WITHDRAWAL: u32 = 3012;
const DEPOSIT: u32 = 3013;
// An item the catalogue does not hold, which a sale may still name.
const UNKNOWN: u32 = 3100;
// 10:00 in Jakarta on the business dates, which the outlets cut at midnight.
const DAY1: &str = "2025-06-01";
const DAY2: &str = "2025-06-02";
const AT1: &str = "2025-06-01T03:00:00.000Z";
const AT2: &str = "2025-06-02T03:00:00.000Z";
const BOM: [u8; 3] = [0xEF, 0xBB, 0xBF];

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
    for (number, name, stocked) in [
        (COFFEE, "Es kopi susu", false),
        (TEA, "Teh manis", false),
        (SPECIAL, "Spesial", false),
        (BREAD, "Roti", true),
    ] {
        let mut body = item(number, name);
        body["isStocked"] = json!(stocked);
        created(&f.post(ITEMS, &owner, &body).await);
    }
    let (cash, qris) = cash_and_qris(&mut f).await;
    accept_tender(&mut f, &qris).await;
    // The till was enrolled long before the past days that the tests sell on.
    f.run("update device_enrolment set enrolled_at = '2025-01-01T00:00:00Z'")
        .await;
    ctx.at = AT1.to_owned();
    Shop {
        f,
        owner,
        till,
        ctx,
        cash,
        qris,
    }
}

// A raw answer, which is a CSV file and not JSON.
struct File {
    status: StatusCode,
    headers: HeaderMap,
    bytes: Vec<u8>,
}

impl File {
    // The records after the byte order mark, each without its CRLF.
    fn records(&self) -> Vec<&str> {
        assert!(self.bytes.starts_with(&BOM), "no byte order mark");
        let text = std::str::from_utf8(&self.bytes[BOM.len()..]).unwrap();
        let body = text
            .strip_suffix("\r\n")
            .expect("the last record has a CRLF");
        body.split("\r\n").collect()
    }
}

// The cells of a record whose cells hold no line break: a quoted cell has its quotes doubled.
fn cells(record: &str) -> Vec<String> {
    let mut cells = vec![String::new()];
    let mut quoted = false;
    let mut chars = record.chars().peekable();
    while let Some(c) = chars.next() {
        match (c, quoted) {
            ('"', true) if chars.peek() == Some(&'"') => {
                chars.next();
                cells.last_mut().unwrap().push('"');
            }
            ('"', _) => quoted = !quoted,
            (',', false) => cells.push(String::new()),
            (c, _) => cells.last_mut().unwrap().push(c),
        }
    }
    cells
}

impl Shop {
    fn at(&self, when: &str) -> Ctx {
        let mut ctx = self.ctx.clone();
        ctx.at = when.to_owned();
        ctx
    }

    // The clean bill of sale `n` on the first shift, made at `when`: 44000 with the tax on top.
    fn exclusive(&self, when: &str, n: u32) -> Value {
        bill(&self.at(when), &self.cash, n, 1)
    }

    // The same coffees with the tax inside the price: 40000 holds 36364 and 3636.
    fn inclusive(&self, when: &str, n: u32) -> Value {
        changed(
            self.exclusive(when, n),
            &[
                ("/isTaxInclusive", json!(true)),
                ("/taxes/0/baseAmount", json!(36_364)),
                ("/taxes/0/amount", json!(3_636)),
                ("/taxAmount", json!(3_636)),
                ("/totalAmount", json!(40_000)),
                ("/lines/0/totalAmount", json!(40_000)),
                ("/tenders/0/amount", json!(40_000)),
                ("/changeAmount", json!(10_000)),
            ],
        )
    }

    // Two lines of the coffee in one sale, the second under another name.
    fn two_lines(&self, when: &str, n: u32) -> Value {
        let mut payload = self.exclusive(when, n);
        let first = payload["lines"][0].clone();
        let second = changed(
            first.clone(),
            &[
                ("/id", json!(id(5500 + n))),
                ("/position", json!(2)),
                ("/itemName", json!("Kopi susu")),
                ("/discounts/0/applicationId", json!(id(7500 + n))),
            ],
        );
        payload["lines"] = json!([first, second]);
        changed(
            payload,
            &[
                ("/itemsAmount", json!(88_000)),
                ("/discountAmount", json!(8_000)),
                ("/taxAmount", json!(8_000)),
                ("/totalAmount", json!(88_000)),
                ("/taxes/0/baseAmount", json!(80_000)),
                ("/taxes/0/amount", json!(8_000)),
                ("/tenders/0/amount", json!(88_000)),
                ("/tenders/0/tenderedAmount", json!(100_000)),
                ("/changeAmount", json!(12_000)),
            ],
        )
    }

    // The clean bill of another item, under the name given.
    fn of_item(&self, when: &str, n: u32, item_number: u32, name: &str) -> Value {
        changed(
            self.exclusive(when, n),
            &[
                ("/lines/0/itemId", json!(id(item_number))),
                ("/lines/0/itemName", json!(name)),
            ],
        )
    }

    // A till of the outlet with the number, which has a context of its own.
    async fn second_till(&mut self, outlet: u32) -> (Till, Ctx) {
        let till = self.f.till(&self.owner, outlet, &KEY_B).await;
        self.f
            .run("update device_enrolment set enrolled_at = '2025-01-01T00:00:00Z'")
            .await;
        let ctx = Ctx {
            base: 500,
            epoch: till.device.epoch.clone(),
            ..self.ctx.clone()
        };
        (till, ctx)
    }

    // Pushes the operations of a till and checks that every one was applied.
    async fn push(&self, till: &Till, operations: &[Value]) {
        let reply = self.f.push(till, operations, 0).await;
        assert!(
            statuses(&reply).iter().all(|status| *status == "applied"),
            "{}",
            reply.body
        );
    }

    async fn get(&self, path: &str) -> Reply {
        self.f.get(path, &self.owner).await
    }

    // The answer of a download, whose body nobody has read yet.
    async fn open(&self, path: &str, who: &SignedIn) -> Response {
        let request = Request::builder()
            .method(Method::GET)
            .uri(path)
            .header(header::COOKIE, &who.cookie)
            .body(Body::empty())
            .unwrap();
        self.f.app.clone().oneshot(request).await.unwrap()
    }

    async fn download(&self, path: &str, who: &SignedIn) -> File {
        let response = self.open(path, who).await;
        File {
            status: response.status(),
            headers: response.headers().clone(),
            bytes: to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap()
                .to_vec(),
        }
    }

    async fn export(&self, path: &str) -> File {
        self.download(path, &self.owner).await
    }

    // Outlet 1 sells three sales on the first day (the tax added, the tax inside the price, and
    // two lines of one item) and two on the second (of two other items), and outlet 2 sells one
    // on the first day.
    async fn month() -> Self {
        let mut s = shop().await;
        let c = s.ctx.clone();
        s.push(
            &s.till,
            &[
                c.open(1, 1, 0),
                c.sale(2, s.exclusive(AT1, 1)),
                c.sale(3, s.inclusive(AT1, 2)),
                c.sale(4, s.two_lines(AT1, 3)),
                c.sale(5, s.of_item(AT2, 4, TEA, "Teh manis")),
                c.sale(6, s.of_item(AT2, 5, SPECIAL, "Spesial")),
            ],
        )
        .await;
        let (till, d) = s.second_till(2).await;
        let outlet_two = bill(&s.at(AT1), &s.cash, 6, 2);
        s.push(&till, &[d.open(1, 2, 0), d.sale(2, outlet_two)])
            .await;
        s
    }

    // A refund of one coffee of the sale `n` in the QRIS tender, which the owner makes in the back
    // office. It is dated by the clock of the server.
    async fn refund(&self, n: u32, refund: u32) -> Reply {
        self.refund_as(n, refund, "return_to_stock").await
    }

    async fn refund_as(&self, n: u32, refund: u32, action: &str) -> Reply {
        let body = json!({
            "id": id(8000 + refund),
            "reason": "customer_returned",
            "note": null,
            "lines": [{
                "saleLineId": id(5000 + n),
                "quantity": 1,
                "stockAction": action,
            }],
            "tenderId": self.qris,
            "referenceNumber": "RF-1",
            "shiftId": null,
        });
        self.f
            .post(
                &format!("/sales/{}/refunds", id(4000 + n)),
                &self.owner,
                &body,
            )
            .await
    }

    // Pushes the first shift and the sales.
    async fn sell(&self, sales: Vec<Value>) {
        let mut operations = vec![self.ctx.open(1, 1, 0)];
        for (sequence, sale) in (2..).zip(sales) {
            operations.push(self.ctx.sale(sequence, sale));
        }
        self.push(&self.till, &operations).await;
    }

    async fn profit(&self, day: &str) -> Value {
        let summary = self.get(&summary_path(&one_day(day))).await;
        let items = self.get(&items_path(&one_day(day))).await;
        profit(&ok(&summary)["grandTotals"], ok(&items))
    }

    async fn today(&mut self) -> String {
        self.f
            .scalar(&format!("select business_date(now(), '{}')::text", id(1)))
            .await
    }

    // The sum of the stored refunds: the amount paid back and the tax inside it.
    async fn refunded(&mut self) -> (i64, i64) {
        (
            self.f
                .scalar("select sum(total_amount)::bigint from refund")
                .await,
            self.f
                .scalar("select sum(tax_amount)::bigint from refund")
                .await,
        )
    }
}

fn summary_path(query: &str) -> String {
    format!("/reports/sales-summary?{query}")
}

fn items_path(query: &str) -> String {
    format!("/reports/item-sales?{query}")
}

fn export_path(report: &str, query: &str) -> String {
    format!("/reports/{report}/export?{query}")
}

fn cash_summary_path(query: &str) -> String {
    format!("/reports/cash-summary?{query}")
}

fn cash_path(query: &str) -> String {
    format!("/reports/cash-movements?{query}")
}

fn profit_path(query: &str) -> String {
    format!("/reports/profit?{query}")
}

// The sums of one reason: how many records and how much went in, then out.
fn cash_row(reason: Value, pay_in: (i64, i64), pay_out: (i64, i64)) -> Value {
    json!({
        "reason": reason,
        "payInCount": pay_in.0,
        "payInAmount": pay_in.1,
        "payOutCount": pay_out.0,
        "payOutAmount": pay_out.1,
        "netAmount": pay_in.1 - pay_out.1,
    })
}

fn both_days() -> String {
    format!("businessDateFrom={DAY1}&businessDateTo={DAY2}")
}

fn one_day(day: &str) -> String {
    format!("businessDateFrom={day}&businessDateTo={day}")
}

// The totals of a row, with the figures that the report works out. No item has a cost.
fn totals(
    count: i64,
    items: i64,
    discount: i64,
    tax: i64,
    total: i64,
    refund: (i64, i64),
) -> Value {
    json!({
        "salesCount": count,
        "itemsAmount": items,
        "discountAmount": discount,
        "taxAmount": tax,
        "totalAmount": total,
        "salesExcludingTaxAmount": total - tax,
        "refundAmount": refund.0,
        "refundTaxAmount": refund.1,
        "passThroughAmount": 0,
        "costAmount": "0",
        "grossProfitAmount": "0",
        "uncostedAmount": total - tax - (refund.0 - refund.1),
    })
}

// The sales of the rows, in the text of the direct sum below.
fn summary_text(rows: &Value) -> String {
    rows.as_array()
        .unwrap()
        .iter()
        .filter(|row| row["totals"]["salesCount"] != 0)
        .map(|row| {
            let t = &row["totals"];
            format!(
                "{}|{}|{}|{}|{}|{}|{}",
                row["businessDate"].as_str().unwrap(),
                row["outletId"].as_str().unwrap(),
                t["salesCount"],
                t["itemsAmount"],
                t["discountAmount"],
                t["taxAmount"],
                t["totalAmount"],
            )
        })
        .collect::<Vec<_>>()
        .join(";")
}

// The same sums, straight from the stored sales.
async fn stored_summary(f: &mut Fixture) -> String {
    f.scalar(
        "select coalesce(string_agg(concat_ws('|', business_date, outlet_id, n, items, discount,
                                              tax, total),
                                    ';' order by business_date, outlet_id), '')
         from (select business_date, outlet_id, count(*) n, sum(items_amount) items,
                      sum(discount_amount) discount, sum(tax_amount) tax, sum(total_amount) total
               from sale group by business_date, outlet_id) sums",
    )
    .await
}

fn items_text(rows: &Value) -> String {
    rows.as_array()
        .unwrap()
        .iter()
        .map(|row| {
            format!(
                "{}|{}|{}|{}|{}|{}",
                row["businessDate"].as_str().unwrap(),
                row["outletId"].as_str().unwrap(),
                row["itemId"].as_str().unwrap(),
                row["quantity"],
                row["itemsAmount"],
                row["discountAmount"],
            )
        })
        .collect::<Vec<_>>()
        .join(";")
}

async fn stored_items(f: &mut Fixture) -> String {
    f.scalar(
        "select coalesce(string_agg(concat_ws('|', business_date, outlet_id, item_id, quantity,
                                              items, discount),
                                    ';' order by business_date, outlet_id, item_id), '')
         from (select s.business_date, s.outlet_id, l.item_id, sum(l.quantity) quantity,
                      sum(l.line_amount) items, sum(l.line_amount - l.net_amount) discount
               from sale s
               join sale_line l on l.tenant_id = s.tenant_id and l.sale_id = s.id
               group by s.business_date, s.outlet_id, l.item_id) sums",
    )
    .await
}

// The rollups hold what the stored sales hold, whatever happened to a push.
async fn rollups_equal_sales(f: &mut Fixture) {
    let counted: i64 = f
        .scalar("select coalesce(sum(sales_count), 0)::bigint from daily_sales_rollup")
        .await;
    assert_eq!(counted, f.count("sale").await);
    let sold: i64 = f
        .scalar("select coalesce(sum(quantity), 0)::bigint from daily_item_sales_rollup")
        .await;
    let lines: i64 = f
        .scalar("select coalesce(sum(quantity), 0)::bigint from sale_line")
        .await;
    assert_eq!(sold, lines);
}

fn without_time(report: &Value) -> Value {
    let mut report = report.clone();
    report.as_object_mut().unwrap().remove("dataAsOf");
    report
}

// ---- The figures ---------------------------------------------------------------------------

#[tokio::test]
async fn the_summary_equals_the_stored_sales_and_a_refund_counts_on_its_own_date() {
    let mut s = Shop::month().await;
    let reply = s.get(&summary_path(&both_days())).await;
    let report = ok(&reply).clone();
    assert_eq!(report["businessDateFrom"], DAY1);
    assert_eq!(report["businessDateTo"], DAY2);
    assert!(report["dataAsOf"].is_string());
    let rows = report["rows"].as_array().unwrap();
    assert_eq!(
        rows.iter()
            .map(|row| (row["businessDate"].clone(), row["outletId"].clone()))
            .collect::<Vec<_>>(),
        [
            (json!(DAY1), json!(id(1))),
            (json!(DAY1), json!(id(2))),
            (json!(DAY2), json!(id(1))),
        ]
    );
    // The tax added, the tax inside the price, and two lines. The customers owed 44000, 40000 and
    // 88000, and the tax is 4000, 3636 and 8000.
    assert_eq!(
        rows[0]["totals"],
        totals(3, 176_000, 16_000, 15_636, 172_000, (0, 0))
    );
    assert_eq!(
        rows[1]["totals"],
        totals(1, 44_000, 4_000, 4_000, 44_000, (0, 0))
    );
    assert_eq!(
        rows[2]["totals"],
        totals(2, 88_000, 8_000, 8_000, 88_000, (0, 0))
    );
    assert_eq!(
        report["grandTotals"],
        totals(6, 308_000, 28_000, 27_636, 304_000, (0, 0))
    );
    assert_eq!(
        summary_text(&report["rows"]),
        stored_summary(&mut s.f).await
    );

    // A refund of one of the two coffees of the first sale, made now. It counts on the business
    // date of the server clock and not on the date of the sale.
    let today = s.today().await;
    created(&s.refund(1, 1).await);
    let (amount, tax) = s.refunded().await;
    assert!(amount > 0 && tax > 0);
    let after = ok(&s.get(&summary_path(&both_days())).await).clone();
    assert_eq!(without_time(&after), without_time(&report));
    let reply = s.get(&summary_path(&one_day(&today))).await;
    let refunded = ok(&reply).clone();
    assert_eq!(refunded["rows"].as_array().unwrap().len(), 1);
    let row = &refunded["rows"][0];
    assert_eq!(row["businessDate"], today);
    assert_eq!(row["outletId"], id(1));
    assert_eq!(row["totals"], totals(0, 0, 0, 0, 0, (amount, tax)));
    assert_eq!(refunded["grandTotals"], row["totals"]);

    // The same refund sent again is the same refund, so it counts once.
    assert!(s.refund(1, 1).await.status.is_success());
    let repeated = ok(&s.get(&summary_path(&one_day(&today))).await).clone();
    assert_eq!(without_time(&repeated), without_time(&refunded));

    // A refund of the second sale adds to the same row. It takes nothing off the quantity, the
    // amount and the discount of the item sales.
    created(&s.refund(2, 2).await);
    let (amount, tax) = s.refunded().await;
    let second = ok(&s.get(&summary_path(&one_day(&today))).await).clone();
    assert_eq!(second["rows"][0]["totals"]["refundAmount"], amount);
    assert_eq!(second["rows"][0]["totals"]["refundTaxAmount"], tax);
    assert_eq!(s.profit(&today).await, json!(["0", "0", tax - amount]));
    let items = s
        .get(&items_path(&format!("{}&pageSize=200", both_days())))
        .await;
    assert_eq!(items_text(ok(&items)), stored_items(&mut s.f).await);
}

#[tokio::test]
async fn a_change_of_the_tax_setting_moves_no_stored_figure() {
    let mut s = Shop::month().await;
    let report = ok(&s.get(&summary_path(&both_days())).await).clone();
    s.f.run("update bill_settings set is_tax_inclusive = true")
        .await;
    let switched = ok(&s.get(&summary_path(&both_days())).await).clone();
    assert_eq!(without_time(&switched), without_time(&report));
}

#[tokio::test]
async fn the_item_report_equals_the_stored_lines_and_names_the_latest_line() {
    let mut s = Shop::month().await;
    let reply = s
        .get(&items_path(&format!("{}&sort=businessDate", both_days())))
        .await;
    assert_eq!(reply.body["meta"]["total"], 4);
    let found: Vec<(String, String, String, String, i64, i64, i64)> = ok(&reply)
        .as_array()
        .unwrap()
        .iter()
        .map(|row| {
            let text = |key: &str| row[key].as_str().unwrap().to_owned();
            (
                text("businessDate"),
                text("outletId"),
                text("itemId"),
                text("itemName"),
                row["quantity"].as_i64().unwrap(),
                row["itemsAmount"].as_i64().unwrap(),
                row["discountAmount"].as_i64().unwrap(),
            )
        })
        .collect();
    let line = |date: &str, outlet: u32, number: u32, name: &str, quantity, items, discount| {
        (
            date.to_owned(),
            id(outlet),
            id(number),
            name.to_owned(),
            quantity,
            items,
            discount,
        )
    };
    assert_eq!(
        found,
        [
            // The two lines of the third sale are one row, and the name of its later line wins.
            line(DAY1, 1, COFFEE, "Kopi susu", 8, 176_000, 16_000),
            line(DAY1, 2, COFFEE, "Es kopi susu", 2, 44_000, 4_000),
            line(DAY2, 1, TEA, "Teh manis", 2, 44_000, 4_000),
            line(DAY2, 1, SPECIAL, "Spesial", 2, 44_000, 4_000),
        ]
    );
    let all = s
        .get(&items_path(&format!("{}&pageSize=200", both_days())))
        .await;
    assert_eq!(items_text(ok(&all)), stored_items(&mut s.f).await);

    // An item sold under another name later that day shows the later name.
    let renamed = s.of_item(AT1, 7, COFFEE, "Kopi susu es");
    s.push(&s.till, &[s.ctx.sale(7, renamed)]).await;
    let query = format!("{}&outletId={}", one_day(DAY1), id(1));
    let reply = s.get(&items_path(&query)).await;
    assert_eq!(ok(&reply)[0]["itemName"], "Kopi susu es");
    assert_eq!(ok(&reply)[0]["quantity"], 10);
}

#[tokio::test]
async fn a_sale_that_is_sent_again_counts_once() {
    let mut s = Shop::month().await;
    let before = ok(&s.get(&summary_path(&both_days())).await).clone();
    let c = &s.ctx;
    // The same operation again is a duplicate, and the same sale under a new operation id is the
    // sale the server holds already.
    let again =
        s.f.push(&s.till, &[c.sale(2, s.exclusive(AT1, 1))], 0)
            .await;
    assert_eq!(statuses(&again), ["duplicate"]);
    let renumbered =
        s.f.push(&s.till, &[c.sale(7, s.exclusive(AT1, 1))], 0)
            .await;
    assert_eq!(statuses(&renumbered).len(), 1, "{}", renumbered.body);
    let after = ok(&s.get(&summary_path(&both_days())).await).clone();
    assert_eq!(without_time(&after), without_time(&before));
    assert_eq!(s.f.count("sale").await, 6);
    rollups_equal_sales(&mut s.f).await;
}

#[tokio::test]
async fn a_refund_of_nothing_changes_no_figure() {
    let mut s = shop().await;
    let c = s.ctx.clone();
    let free = free_sale(&c, 7, vec![free_line(5007, 1, COFFEE, 1, None, &[])]);
    s.push(&s.till, &[c.open(1, 1, 0), c.sale(2, free)]).await;
    let before = ok(&s.get(&summary_path(&one_day(DAY1))).await).clone();
    assert_eq!(before["grandTotals"]["salesCount"], 1);

    created(&s.refund(7, 1).await);
    let amount: i64 = s.f.scalar("select total_amount from refund").await;
    assert_eq!(amount, 0);
    let today = s.today().await;
    let after = ok(&s.get(&summary_path(&one_day(DAY1))).await).clone();
    assert_eq!(without_time(&after), without_time(&before));
    // A refund of 0 adds no row on its own date either.
    let rows = ok(&s.get(&summary_path(&one_day(&today))).await).clone();
    assert_eq!(rows["rows"], json!([]));
}

#[tokio::test]
async fn a_refund_a_till_makes_counts_like_one_of_the_back_office() {
    let mut s = Shop::month().await;
    let staff = s.ctx.staff.clone();
    ok(&s
        .f
        .put(
            &format!("/staff/{staff}/pin"),
            &s.owner,
            &json!({"pin": "482916"}),
        )
        .await);
    let body = json!({
        "id": id(8001),
        "reason": "customer_returned",
        "note": null,
        "lines": [{
            "saleLineId": id(5001),
            "quantity": 1,
            "stockAction": "return_to_stock",
        }],
        "tenderId": s.cash,
        "referenceNumber": null,
        "shiftId": id(1001),
        "staffId": staff,
        "staffPin": "482916",
    });
    let reply = send(
        &s.f.app,
        sync_post(
            &format!("/sales/{}/refunds", id(4001)),
            &s.till.access,
            None,
            body.to_string(),
        ),
    )
    .await;
    created(&reply);
    let (amount, tax) = s.refunded().await;
    assert_eq!(amount, 22_000);
    let today = s.today().await;
    let report = ok(&s.get(&summary_path(&one_day(&today))).await).clone();
    assert_eq!(
        report["rows"][0]["totals"],
        totals(0, 0, 0, 0, 0, (amount, tax))
    );
}

// ---- The cash records ----------------------------------------------------------------------

#[tokio::test]
async fn the_cash_summary_adds_up_each_reason_with_the_net() {
    let s = shop().await;
    let c = &s.ctx;
    let record = |sequence, kind, amount| c.movement(sequence, 1, kind, amount, "Kas");
    s.push(
        &s.till,
        &[
            c.open(1, 1, 1_000_000),
            reasoned(record(2, "pay_out", 200_000), "stock_purchase"),
            reasoned(record(3, "pay_out", 500_000), "expense"),
            reasoned(record(4, "pay_in", 500_000), "expense"),
            reasoned(record(5, "pay_out", 50_000), "expense"),
            record(6, "pay_in", 10_000),
        ],
    )
    .await;

    let report = ok(&s.get(&cash_summary_path(&one_day(DAY1))).await).clone();
    assert_eq!(report["businessDateFrom"], DAY1);
    assert_eq!(report["businessDateTo"], DAY1);
    assert!(report["dataAsOf"].is_string());
    assert_eq!(
        report["rows"],
        json!([
            cash_row(json!("stock_purchase"), (0, 0), (1, 200_000)),
            cash_row(json!("expense"), (1, 500_000), (2, 550_000)),
            cash_row(Value::Null, (1, 10_000), (0, 0)),
        ])
    );

    // The day close of the same day holds 510000 in and 750000 out, the sums of the rows.
    let close = s
        .get(&format!("/outlets/{}/day-close-reports/{DAY1}", id(1)))
        .await;
    let breakdown = &ok(&close)["cash"]["breakdown"];
    assert_eq!(breakdown["payIns"], 510_000);
    assert_eq!(breakdown["payOuts"], 750_000);
}

#[tokio::test]
async fn a_cash_record_counts_on_the_date_of_its_shift() {
    let s = shop().await;
    // 23:30 on the first day in Jakarta, and 00:30 on the second.
    let before = s.at("2025-06-01T16:30:00.000Z");
    let after = s.at("2025-06-01T17:30:00.000Z");
    s.push(
        &s.till,
        &[
            before.open(1, 1, 0),
            after.movement(2, 1, "pay_out", 300, "Parkir"),
        ],
    )
    .await;

    let list = s.get(&cash_path(&one_day(DAY1))).await;
    assert_eq!(ok(&list)[0]["businessDate"], DAY1);
    assert_eq!(ok(&list)[0]["outletId"], id(1));
    assert_eq!(
        ok(&list)[0]["movement"]["createdAt"],
        "2025-06-01T17:30:00.000Z"
    );
    let summary = s.get(&cash_summary_path(&one_day(DAY1))).await;
    assert_eq!(ok(&summary)["rows"][0]["payOutAmount"], 300);
    assert_eq!(ok(&s.get(&cash_path(&one_day(DAY2))).await), &json!([]));
    let summary = s.get(&cash_summary_path(&one_day(DAY2))).await;
    assert_eq!(ok(&summary)["rows"], json!([]));
}

#[tokio::test]
async fn the_cash_list_has_the_note_and_filters_by_reason() {
    let s = shop().await;
    let paid = |sequence, when, note, reason| {
        let record = s.at(when).movement(sequence, 1, "pay_out", 1_000, note);
        reasoned(record, reason)
    };
    s.push(
        &s.till,
        &[
            s.ctx.open(1, 1, 100_000),
            paid(
                2,
                "2025-06-01T03:01:00.000Z",
                "Toko Sinar",
                "stock_purchase",
            ),
            paid(3, "2025-06-01T03:02:00.000Z", "Bu Ani", "stock_purchase"),
            paid(4, "2025-06-01T03:03:00.000Z", "Pak Budi", "stock_purchase"),
            paid(5, "2025-06-01T03:04:00.000Z", "Listrik", "expense"),
        ],
    )
    .await;

    let day = one_day(DAY1);
    let notes = |reply: &Reply| -> Vec<Value> {
        ok(reply)
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["movement"]["note"].clone())
            .collect()
    };
    let query = format!("{day}&reason=stock_purchase&pageSize=2");
    let list = s.get(&cash_path(&query)).await;
    assert_eq!(notes(&list), ["Pak Budi", "Bu Ani"]);
    assert_eq!(list.body["meta"]["total"], 3);
    let next = s.get(&cash_path(&format!("{query}&page=2"))).await;
    assert_eq!(notes(&next), ["Toko Sinar"]);
    let oldest = s.get(&cash_path(&format!("{day}&sort=createdAt"))).await;
    assert_eq!(
        notes(&oldest),
        ["Toko Sinar", "Bu Ani", "Pak Budi", "Listrik"]
    );
    invalid_query(&s.get(&cash_path(&format!("{day}&reason=parking"))).await);
    invalid_query(&s.get(&cash_path(&format!("{day}&sort=amount"))).await);
}

#[tokio::test]
async fn a_cash_refund_and_a_record_of_an_unknown_shift_are_in_no_cash_report() {
    let s = shop().await;
    let c = &s.ctx;
    s.push(
        &s.till,
        &[
            c.open(1, 1, 100_000),
            c.sale(2, s.exclusive(AT1, 1)),
            c.movement(3, 2, "pay_in", 300, "Early"),
        ],
    )
    .await;
    let refund = refund_body(1, &[(5001, 1, "return_to_stock")], &s.cash, Some(1));
    let path = format!("/sales/{}/refunds", id(4001));
    created(&s.f.post(&path, &s.owner, &refund).await);

    // The shift of the refund opened on the first day, and the shift of the pay-in is not here yet.
    let day = one_day(DAY1);
    let summary = s.get(&cash_summary_path(&day)).await;
    assert_eq!(ok(&summary)["rows"], json!([]));
    assert_eq!(ok(&s.get(&cash_path(&day)).await), &json!([]));

    s.push(&s.till, &[c.open(4, 2, 0)]).await;
    let summary = s.get(&cash_summary_path(&day)).await;
    assert_eq!(
        ok(&summary)["rows"],
        json!([cash_row(Value::Null, (1, 300), (0, 0))])
    );
    let list = s.get(&cash_path(&day)).await;
    assert_eq!(list.body["meta"]["total"], 1);
    assert_eq!(ok(&list)[0]["movement"]["note"], "Early");
}

// ---- The gross profit ----------------------------------------------------------------------

#[tokio::test]
async fn the_gross_profit_is_the_income_less_the_cost_in_both_price_settings() {
    let s = shop().await;
    s.f.type_cost(&s.owner, COFFEE, "8000").await;
    s.sell(vec![s.exclusive(AT1, 1), s.inclusive(AT1, 2)]).await;
    // Two cups each, for 40000 and 36364 without the tax.
    assert_eq!(s.profit(DAY1).await, json!(["32000", "44364", 0]));
}

#[tokio::test]
async fn an_inclusive_sale_gives_each_item_its_own_share_of_the_tax() {
    let s = shop().await;
    s.f.type_cost(&s.owner, COFFEE, "1000").await;
    s.f.type_cost(&s.owner, TEA, "500").await;
    let mut lines = vec![
        plain_line(5001, 1, COFFEE, 1, 3_000),
        plain_line(5002, 2, TEA, 1, 1_000),
    ];
    for line in &mut lines {
        line["taxRatePercent"] = json!("10");
    }
    let sale = changed(
        paid_sale(&s.ctx, 1, lines, &s.cash, "cash"),
        &[
            ("/isTaxInclusive", json!(true)),
            ("/taxAmount", json!(364)),
            (
                "/taxes",
                json!([{
                    "taxType": "pbjt", "ratePercent": "10", "baseAmount": 3_636, "amount": 364,
                }]),
            ),
        ],
    );
    s.sell(vec![sale]).await;
    // The tax is 273 and 91.
    let items = s.get(&items_path(&one_day(DAY1))).await;
    assert_eq!(column(ok(&items), "grossProfitAmount"), ["1727", "409"]);
    assert_eq!(s.profit(DAY1).await, json!(["1500", "2136", 0]));
}

#[tokio::test]
async fn an_unknown_cost_is_never_profit() {
    let s = shop().await;
    s.f.type_cost(&s.owner, COFFEE, "2800").await;
    let lines = vec![
        plain_line(5001, 1, COFFEE, 1, 3_500),
        plain_line(5002, 2, TEA, 1, 10_000),
    ];
    s.sell(vec![paid_sale(&s.ctx, 1, lines, &s.cash, "cash")])
        .await;
    assert_eq!(s.profit(DAY1).await, json!(["2800", "700", 10_000]));
}

#[tokio::test]
async fn a_refund_to_stock_gives_the_cost_back_and_waste_does_not() {
    for (action, expected) in [
        ("return_to_stock", json!(["-8000", "-12000", 0])),
        ("waste", json!(["0", "-20000", 0])),
    ] {
        let mut s = shop().await;
        s.f.type_cost(&s.owner, COFFEE, "8000").await;
        s.sell(vec![s.exclusive(AT1, 1)]).await;
        created(&s.refund_as(1, 1, action).await);
        let today = s.today().await;
        assert_eq!(s.profit(&today).await, expected);
        let items = s.get(&items_path(&one_day(&today))).await;
        assert_eq!(ok(&items)[0]["quantity"], 0);
        assert_eq!(ok(&items)[0]["itemName"], "Es kopi susu");
        assert_eq!(s.profit(DAY1).await, json!(["16000", "24000", 0]));
    }
}

#[tokio::test]
async fn a_free_item_that_goes_back_to_stock_returns_its_cost() {
    let mut s = shop().await;
    s.f.type_cost(&s.owner, COFFEE, "8000").await;
    let free = free_sale(&s.ctx, 7, vec![free_line(5007, 1, COFFEE, 1, None, &[])]);
    s.sell(vec![free]).await;
    assert_eq!(created(&s.refund(7, 1).await)["totalAmount"], 0);
    let today = s.today().await;
    assert_eq!(s.profit(&today).await, json!(["-8000", "8000", 0]));
}

#[tokio::test]
async fn a_fraction_of_a_rupiah_is_kept() {
    let s = shop().await;
    s.f.type_cost(&s.owner, COFFEE, "2800.5").await;
    let lines = vec![plain_line(5001, 1, COFFEE, 3, 3_500)];
    s.sell(vec![paid_sale(&s.ctx, 1, lines, &s.cash, "cash")])
        .await;
    assert_eq!(s.profit(DAY1).await, json!(["8401.5", "2098.5", 0]));
}

#[tokio::test]
async fn a_cost_sum_past_64_bits_still_stores_the_sale() {
    let s = shop().await;
    s.f.type_cost(&s.owner, COFFEE, "999999999.9999").await;
    let line = |id, position| free_line(id, position, COFFEE, 900_000, None, &[]);
    s.sell(vec![free_sale(
        &s.ctx,
        1,
        vec![line(5001, 1), line(5002, 2)],
    )])
    .await;
    assert_eq!(
        s.profit(DAY1).await,
        json!(["1799999999999820", "-1799999999999820", 0])
    );
}

#[tokio::test]
async fn a_sale_the_rollup_did_not_cost_is_uncosted() {
    let mut s = shop().await;
    s.f.type_cost(&s.owner, COFFEE, "8000").await;
    s.sell(vec![s.exclusive(AT1, 1)]).await;
    // As a release before the profit stores the day.
    s.f.run("update daily_sales_rollup set costed_amount = 0, cost_e4 = 0")
        .await;
    let report = s.get(&summary_path(&one_day(DAY1))).await;
    assert_eq!(
        ok(&report)["grandTotals"],
        totals(1, 44_000, 4_000, 4_000, 44_000, (0, 0))
    );
}

#[tokio::test]
async fn a_reader_without_costs_view_sees_no_cost_and_no_profit() {
    let mut s = shop().await;
    s.f.type_cost(&s.owner, COFFEE, "8000").await;
    s.sell(vec![
        s.exclusive(AT1, 1),
        s.of_item(AT1, 2, TEA, "Teh manis"),
    ])
    .await;
    assert_eq!(s.profit(DAY1).await, json!(["16000", "24000", 40_000]));
    let manager = s.f.add_staff(MANAGER_EMAIL, "Manager", &[]).await;
    s.f.take_from_managers("costs.view").await;
    let day = one_day(DAY1);
    let hidden = |mut row: Value| {
        for field in PROFIT_FIELDS {
            row[field] = Value::Null;
        }
        row
    };

    let seen = ok(&s.get(&summary_path(&day)).await).clone();
    let summary = ok(&s.f.get(&summary_path(&day), &manager).await).clone();
    let expected = hidden(seen["grandTotals"].clone());
    assert_eq!(summary["grandTotals"], expected);
    assert_eq!(summary["rows"][0]["totals"], expected);
    let seen = ok(&s.get(&items_path(&day)).await).clone();
    let items = ok(&s.f.get(&items_path(&day), &manager).await).clone();
    let expected: Vec<Value> = seen
        .as_array()
        .unwrap()
        .iter()
        .cloned()
        .map(hidden)
        .collect();
    assert_eq!(expected.len(), 2);
    assert_eq!(items, json!(expected));

    let file = s
        .download(&export_path("sales_summary", &day), &manager)
        .await;
    assert_eq!(
        file.records()[1..],
        [summary_record(&summary["rows"][0], "Kedai 1")]
    );
    assert!(file.records()[1].ends_with(",0,,,"));
    let file = s.download(&export_path("item_sales", &day), &manager).await;
    let records: Vec<String> = expected
        .iter()
        .map(|row| item_record(row, "Kedai 1"))
        .collect();
    assert_eq!(file.records()[1..], records);
}

// ---- The item totals -----------------------------------------------------------------------

fn totals_path(query: &str) -> String {
    format!("/reports/item-sales/totals?{query}")
}

// A decimal of up to 4 places in ten-thousandths.
fn e4(text: &str) -> i128 {
    let (sign, digits) = text.strip_prefix('-').map_or((1, text), |rest| (-1, rest));
    let (whole, part) = digits.split_once('.').unwrap_or((digits, ""));
    sign * format!("{whole}{part:0<4}").parse::<i128>().unwrap()
}

// The figures of each item, added up from the rows of `listItemSalesReport`. A figure that is null
// in a row stays null.
fn summed(rows: &Value) -> BTreeMap<String, Vec<Option<i128>>> {
    let mut sums: BTreeMap<String, Vec<Option<i128>>> = BTreeMap::new();
    for row in rows.as_array().unwrap() {
        let figures = figures(row);
        sums.entry(row["itemId"].as_str().unwrap().to_owned())
            .and_modify(|sum| {
                for (sum, figure) in sum.iter_mut().zip(&figures) {
                    *sum = sum.zip(*figure).map(|(a, b)| a + b);
                }
            })
            .or_insert(figures);
    }
    sums
}

fn figures(row: &Value) -> Vec<Option<i128>> {
    [
        "quantity",
        "itemsAmount",
        "discountAmount",
        "passThroughAmount",
        "uncostedAmount",
        "costAmount",
        "grossProfitAmount",
    ]
    .map(|field| match &row[field] {
        Value::Null => None,
        Value::String(text) => Some(e4(text)),
        number => Some(number.as_i64().unwrap().into()),
    })
    .to_vec()
}

// The totals of the query, checked against the rows of `listItemSalesReport` for the same query.
async fn compared_totals(s: &Shop, who: &SignedIn, query: &str) -> Vec<Value> {
    let rows = s.f.get(&items_path(query), who).await;
    let totals = s.f.get(&totals_path(query), who).await;
    let lines = ok(&totals).as_array().unwrap();
    let found: BTreeMap<String, Vec<Option<i128>>> = lines
        .iter()
        .map(|line| (line["itemId"].as_str().unwrap().to_owned(), figures(line)))
        .collect();
    assert_eq!(found, summed(ok(&rows)), "{query}");
    assert_eq!(totals.body["meta"]["total"], lines.len());
    lines.clone()
}

#[tokio::test]
async fn the_item_totals_are_the_sums_of_the_item_report() {
    let mut s = shop().await;
    s.f.type_cost(&s.owner, COFFEE, "8000.1234").await;
    let c = s.ctx.clone();
    s.push(
        &s.till,
        &[
            c.open(1, 1, 0),
            c.sale(2, s.exclusive(AT1, 1)),
            c.sale(3, s.of_item(AT1, 2, TEA, "Teh manis")),
            c.sale(4, s.of_item(AT2, 3, COFFEE, "Kopi satu")),
        ],
    )
    .await;
    let (till, d) = s.second_till(2).await;
    let older = bill(&s.at(AT1), &s.cash, 4, 2);
    let latest = changed(
        bill(&s.at(AT2), &s.cash, 5, 2),
        &[("/lines/0/itemName", json!("Kopi dua"))],
    );
    s.push(
        &till,
        &[d.open(1, 2, 0), d.sale(2, older), d.sale(3, latest)],
    )
    .await;
    let manager = s.f.add_staff(MANAGER_EMAIL, "Manager", &[&id(1)]).await;

    let lines = compared_totals(&s, &s.owner, &both_days()).await;
    // The largest amount first. The name is of the latest date and, on it, of the last outlet.
    assert_eq!(lines[0]["itemId"], id(COFFEE));
    assert_eq!(lines[0]["itemName"], "Kopi dua");
    assert_eq!(lines[1]["itemId"], id(TEA));
    assert!(lines[0]["costAmount"].as_str().unwrap().contains('.'));
    compared_totals(&s, &s.owner, &format!("{}&outletId={}", both_days(), id(2))).await;
    let of_one_outlet = compared_totals(&s, &manager, &both_days()).await;
    assert_eq!(of_one_outlet[0]["itemName"], "Kopi satu");

    let second = s
        .get(&totals_path(&format!(
            "{}&sort=itemsAmount&page=2&pageSize=1",
            both_days()
        )))
        .await;
    assert_eq!(second.body["meta"]["total"], 2);
    assert_eq!(column(ok(&second), "itemId"), [id(COFFEE)]);
    query_refused(
        &s.get(&totals_path(&format!("{}&sort=businessDate", both_days())))
            .await,
        "sort",
    );

    s.f.take_from_managers("costs.view").await;
    let hidden = compared_totals(&s, &manager, &both_days()).await;
    for field in PROFIT_FIELDS {
        assert_eq!(hidden[0][field], Value::Null, "{field}");
    }
}

// ---- The net profit ------------------------------------------------------------------------

impl Shop {
    // The examples that the owner wrote, on a shift of the first day with a float of 1000000. Each
    // has what it adds to the drawer, the sales, the gross profit and the net profit.
    async fn examples(&self) -> Vec<(Vec<Value>, [i64; 4])> {
        self.f.type_cost(&self.owner, COFFEE, "2800").await;
        for (number, name, kind) in [
            (TOP_UP, "Top-up DANA", "pass_through"),
            (WITHDRAWAL, "Tarik tunai", "cash_withdrawal"),
            (DEPOSIT, "Setor tunai", "pass_through"),
        ] {
            let mut body = item(number, name);
            body["saleKind"] = json!(kind);
            body["isTaxed"] = json!(false);
            body["costAmount"] = json!("0");
            created(&self.f.post(ITEMS, &self.owner, &body).await);
        }
        self.push(&self.till, &[self.ctx.open(1, 1, 1_000_000)])
            .await;
        let c = &self.ctx;
        let sale = |sequence, n, lines, tender, kind| {
            c.sale(sequence, paid_sale(c, n, lines, tender, kind))
        };
        let goods = vec![plain_line(5001, 1, COFFEE, 1, 3_500)];
        let top_up = service_lines(2, TOP_UP, 1, 100_000, 2_500);
        let withdrawal = service_lines(3, WITHDRAWAL, 1, 100_000, 5_000);
        let deposit = service_lines(4, DEPOSIT, 1, 100_000, 5_000);
        let paid_out = |sequence, amount, reason| {
            reasoned(c.movement(sequence, 1, "pay_out", amount, "Kas"), reason)
        };
        vec![
            (
                vec![sale(2, 1, goods, &self.cash, "cash")],
                [3_500, 3_500, 700, 700],
            ),
            (
                vec![sale(3, 2, top_up, &self.cash, "cash")],
                [102_500, 2_500, 2_500, 2_500],
            ),
            (
                vec![
                    sale(4, 3, withdrawal, &self.qris, "edc_qris"),
                    paid_out(5, 100_000, "cash_withdrawal"),
                ],
                [-100_000, 5_000, 5_000, 5_000],
            ),
            (
                vec![sale(6, 4, deposit, &self.cash, "cash")],
                [105_000, 5_000, 5_000, 5_000],
            ),
            (
                vec![paid_out(7, 500_000, "bank_deposit")],
                [-500_000, 0, 0, 0],
            ),
            (
                vec![paid_out(8, 200_000, "stock_purchase")],
                [-200_000, 0, 0, 0],
            ),
            (
                vec![paid_out(9, 50_000, "expense")],
                [-50_000, 0, 0, -50_000],
            ),
        ]
    }

    // The examples, the rent of each outlet on the first day and the wages of the whole business on
    // the second.
    async fn examples_and_entered_costs(&self) {
        for (operations, _) in self.examples().await {
            self.push(&self.till, &operations).await;
        }
        self.enter_cost(101, Some(1), DAY1, "rent", 2_000_000).await;
        self.enter_cost(102, None, DAY2, "wages", 1_500_000).await;
        self.enter_cost(103, Some(2), DAY1, "rent", 700_000).await;
    }

    async fn enter_cost(&self, n: u32, outlet: Option<u32>, date: &str, kind: &str, amount: i64) {
        let body = json!({
            "id": id(n),
            "outletId": outlet.map(id),
            "businessDate": date,
            "kind": kind,
            "amount": amount,
        });
        created(&self.f.post("/expenses", &self.owner, &body).await);
    }

    async fn profit_report(&self, query: &str, who: &SignedIn) -> Value {
        ok(&self.f.get(&profit_path(query), who).await).clone()
    }
}

// The date and the net profit of each row, and the net profit of all of them.
fn net_profits(report: &Value) -> Value {
    let rows: Vec<Value> = report["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| json!([row["businessDate"], row["totals"]["netProfitAmount"]]))
        .collect();
    json!([rows, report["grandTotals"]["netProfitAmount"]])
}

#[tokio::test]
async fn the_examples_of_the_owner_give_the_drawer_the_sales_and_the_profit() {
    let s = shop().await;
    let day = one_day(DAY1);
    let mut sums = [1_000_000, 0, 0, 0];
    for (operations, adds) in s.examples().await {
        s.push(&s.till, &operations).await;
        for (sum, add) in sums.iter_mut().zip(adds) {
            *sum += add;
        }
        let shift = s.get(&format!("/shifts/{}/report", id(1001))).await;
        let totals = &s.profit_report(&day, &s.owner).await["grandTotals"];
        assert_eq!(
            json!([
                ok(&shift)["shift"]["expectedCash"],
                totals["netSalesExcludingTaxAmount"],
                totals["grossProfitAmount"],
                totals["netProfitAmount"],
            ]),
            json!([sums[0], sums[1], sums[2].to_string(), sums[3].to_string()])
        );
    }
    assert_eq!(sums[0], 361_000);

    let report = s.profit_report(&day, &s.owner).await;
    let totals = json!({
        "netSalesExcludingTaxAmount": 16_000,
        "costAmount": "2800",
        "uncostedAmount": 0,
        "grossProfitAmount": "13200",
        "drawerExpenseAmount": 50_000,
        "enteredExpenseAmount": 0,
        "netProfitAmount": "-36800",
    });
    assert_eq!(
        without_time(&report),
        json!({
            "businessDateFrom": DAY1,
            "businessDateTo": DAY1,
            "rows": [{ "businessDate": DAY1, "totals": totals }],
            "grandTotals": totals,
        })
    );
}

#[tokio::test]
async fn an_entered_cost_counts_on_its_date_and_outlet() {
    let s = shop().await;
    s.examples_and_entered_costs().await;
    let days = both_days();
    assert_eq!(
        net_profits(&s.profit_report(&days, &s.owner).await),
        json!([[[DAY1, "-2736800"], [DAY2, "-1500000"]], "-4236800"])
    );
    let outlet = format!("{days}&outletId={}", id(1));
    assert_eq!(
        net_profits(&s.profit_report(&outlet, &s.owner).await),
        json!([[[DAY1, "-2036800"]], "-2036800"])
    );
    for number in [101, 102, 103] {
        ok(&s
            .f
            .delete(&format!("/expenses/{}", id(number)), &s.owner)
            .await);
    }
    assert_eq!(
        net_profits(&s.profit_report(&days, &s.owner).await),
        json!([[[DAY1, "-36800"]], "-36800"])
    );
}

#[tokio::test]
async fn a_manager_of_one_outlet_does_not_see_the_costs_of_the_whole_business() {
    let mut s = shop().await;
    s.examples_and_entered_costs().await;
    let manager =
        s.f.add_staff(MANAGER_EMAIL, "Manager", &[id(1).as_str()])
            .await;
    let report = s.profit_report(&both_days(), &manager).await;
    assert_eq!(report["grandTotals"]["enteredExpenseAmount"], 2_000_000);
    assert_eq!(
        net_profits(&report),
        json!([[[DAY1, "-2036800"]], "-2036800"])
    );
}

#[tokio::test]
async fn a_cost_that_was_taken_back_does_not_lower_the_profit() {
    let s = shop().await;
    let expense = |sequence, kind| {
        let record = s.ctx.movement(sequence, 1, kind, 500_000, "Listrik");
        reasoned(record, "expense")
    };
    s.push(
        &s.till,
        &[
            s.ctx.open(1, 1, 1_000_000),
            expense(2, "pay_out"),
            expense(3, "pay_in"),
        ],
    )
    .await;
    let report = s.profit_report(&one_day(DAY1), &s.owner).await;
    assert_eq!(report["grandTotals"]["drawerExpenseAmount"], 0);
    assert_eq!(net_profits(&report), json!([[[DAY1, "0"]], "0"]));
}

#[tokio::test]
async fn a_drawer_cost_counts_on_the_date_of_its_shift() {
    let s = shop().await;
    // 23:30 on the first day in Jakarta, and 00:30 on the second.
    let before = s.at("2025-06-01T16:30:00.000Z");
    let after = s.at("2025-06-01T17:30:00.000Z");
    let record = after.movement(2, 1, "pay_out", 300, "Parkir");
    s.push(
        &s.till,
        &[before.open(1, 1, 0), reasoned(record, "expense")],
    )
    .await;
    assert_eq!(
        net_profits(&s.profit_report(&both_days(), &s.owner).await),
        json!([[[DAY1, "-300"]], "-300"])
    );
}

#[tokio::test]
async fn the_gross_profit_equals_the_sales_summary() {
    let mut s = shop().await;
    s.f.type_cost(&s.owner, COFFEE, "2800.5").await;
    // A refund counts on the day it is made, so the sales are of today too.
    s.ctx.at = s.f.at("-1 hour").await;
    let now = &s.ctx.at;
    s.sell(vec![
        s.exclusive(now, 1),
        s.of_item(now, 2, TEA, "Teh manis"),
    ])
    .await;
    let (till, d) = s.second_till(2).await;
    let outlet_two = bill(&s.ctx, &s.cash, 3, 2);
    s.push(&till, &[d.open(1, 2, 0), d.sale(2, outlet_two)])
        .await;
    created(&s.refund(1, 1).await);

    let yesterday: String =
        s.f.scalar(&format!(
            "select (business_date(now(), '{}') - 1)::text",
            id(1)
        ))
        .await;
    let days = format!(
        "businessDateFrom={yesterday}&businessDateTo={}",
        s.today().await
    );
    let gross = |totals: &Value| json!(PROFIT_FIELDS.map(|field| &totals[field]));
    let summary = s.get(&summary_path(&days)).await;
    let report = s.profit_report(&days, &s.owner).await;
    // Three cups that cost 2800.5 were sold for 20000 each without the tax, after the refund of
    // one. Nobody knows the cost of the tea.
    let expected = json!(["8401.5", "51598.5", 40_000]);
    assert_eq!(gross(&ok(&summary)["grandTotals"]), expected);
    assert_eq!(gross(&report["grandTotals"]), expected);
}

#[tokio::test]
async fn the_profit_report_needs_its_three_permissions() {
    let mut s = shop().await;
    let manager = s.f.add_staff(MANAGER_EMAIL, "Manager", &[]).await;
    let path = profit_path(&one_day(DAY1));
    for permission in ["reports.view", "costs.view", "expenses.manage"] {
        ok(&s.f.get(&path, &manager).await);
        s.f.take_from_managers(permission).await;
        denied(&s.f.get(&path, &manager).await);
        s.f.run(&format!(
            "update role set permissions = array_append(permissions, '{permission}')
             where name = 'Manager'"
        ))
        .await;
    }
    let reply = send(&s.f.app, bearer(Method::GET, &path, &s.till.access)).await;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED, "{}", reply.body);
}

// ---- What leaves no figure -----------------------------------------------------------------

// An item whose recipe has 100 ingredients, so each line of it writes 100 stock movements.
const BIG: u32 = 3005;
const BIG_RECIPE: u32 = 3302;
const BIG_INGREDIENTS: u32 = 3500;

#[tokio::test]
async fn a_sale_the_movement_budget_defers_counts_when_it_is_stored() {
    let (mut f, owner, till, ctx) = till_shop(&["Kedai 1"]).await;
    created(&f.post(ITEMS, &owner, &item(COFFEE, "Es kopi susu")).await);
    for n in 0..100 {
        let part = ingredient(BIG_INGREDIENTS + n, "Part");
        created(&f.post(ITEMS, &owner, &part).await);
    }
    created(&f.post(ITEMS, &owner, &item(BIG, "Big")).await);
    let lines: Vec<Value> = (0..100)
        .map(|n| json!({"ingredientId": id(BIG_INGREDIENTS + n), "quantity": "1"}))
        .collect();
    let path = format!("{ITEMS}/{}/recipe-versions", id(BIG));
    let recipe = json!({"id": id(BIG_RECIPE), "lines": lines});
    created(&f.post(&path, &owner, &recipe).await);
    ok(&f.push(&till, &[ctx.open(1, 1, 0)], 0).await);

    // A sale with no stock writes no movement. Then three sales of 15,000 movements each, which
    // the budget of one push stops after the first of them.
    let c = &ctx;
    let nothing = free_sale(c, 9, vec![free_line(5009, 1, COFFEE, 1, None, &[])]);
    let big = |n: u32| {
        let lines = (1..=150)
            .map(|position| {
                let line_id = 100_000 * n + position;
                free_line(line_id, position as i32, BIG, 1, Some(BIG_RECIPE), &[])
            })
            .collect();
        free_sale(c, n, lines)
    };
    let mut operations = vec![c.sale(2, nothing)];
    operations.extend((1..=3).map(|n| c.sale(2 + i64::from(n), big(n))));
    let big_rows = format!(
        "select coalesce(sum(quantity), 0)::bigint from daily_item_sales_rollup
         where item_id = '{}'",
        id(BIG)
    );

    let first = f.push(&till, &operations, 0).await;
    assert_eq!(
        statuses(&first),
        ["applied", "applied", "not_processed", "not_processed"]
    );
    assert_eq!(f.count("sale").await, 2);
    rollups_equal_sales(&mut f).await;
    assert_eq!(f.scalar::<i64>(&big_rows).await, 150);

    // The device sends them again. The sale the second push stores is counted then, and the one
    // that waits is not.
    let second = f.push(&till, &operations, 0).await;
    assert_eq!(
        statuses(&second),
        ["duplicate", "duplicate", "applied", "not_processed"]
    );
    assert_eq!(f.count("sale").await, 3);
    rollups_equal_sales(&mut f).await;
    assert_eq!(f.scalar::<i64>(&big_rows).await, 300);
}

#[tokio::test]
async fn a_sale_the_server_refuses_leaves_no_figure() {
    let mut s = shop().await;
    let c = s.ctx.clone();
    // A date no day has is quarantined by the database, and a quantity that is not a whole number
    // is quarantined before any write.
    let impossible = changed(
        s.exclusive(AT1, 2),
        &[("/soldAt", json!("2025-02-30T10:00:00.000Z"))],
    );
    let fraction = changed(s.exclusive(AT1, 3), &[("/lines/0/quantity", json!(1.5))]);
    let reply =
        s.f.push(
            &s.till,
            &[
                c.open(1, 1, 0),
                c.sale(2, s.exclusive(AT1, 1)),
                c.sale(3, impossible),
                c.sale(4, fraction),
            ],
            0,
        )
        .await;
    assert_eq!(
        statuses(&reply),
        ["applied", "applied", "quarantined", "quarantined"]
    );
    assert_eq!(s.f.count("sale").await, 1);
    rollups_equal_sales(&mut s.f).await;
    let counted: i64 =
        s.f.scalar("select sales_count from daily_sales_rollup")
            .await;
    assert_eq!(counted, 1);
}

// The lock that every writer of the stock of the first outlet takes.
fn outlet_lock() -> String {
    format!(
        "select pg_advisory_xact_lock(hashtextextended('stock:' || '{}', 0))",
        id(1)
    )
}

#[tokio::test]
async fn two_pushes_of_one_outlet_in_opposite_orders_never_deadlock() {
    let mut s = shop().await;
    let first = s.ctx.clone();
    let (second_till, second) = s.second_till(1).await;
    ok(&s.f.push(&s.till, &[first.open(1, 1, 0)], 0).await);
    ok(&s.f.push(&second_till, &[second.open(1, 2, 0)], 0).await);
    // A sale of an item that is not stocked takes no stock lock of its own, and one of a stocked
    // item does. One batch sells them in one order and the other in the opposite order.
    let sale = |ctx: &Ctx, shift: u32, n: u32, item: u32, sequence: i64| {
        let payload = free_sale(ctx, n, vec![free_line(5000 + n, 1, item, 1, None, &[])]);
        ctx.sale(
            sequence,
            changed(payload, &[("/shiftId", json!(id(1000 + shift)))]),
        )
    };

    // The first round holds the lock of the outlet while both pushes start, so both wait at the
    // same place and then take their rollup rows one after the other.
    let mut held = s.f.hold(&outlet_lock()).await;
    let batch_a = [sale(&first, 1, 1, COFFEE, 2), sale(&first, 1, 2, BREAD, 3)];
    let batch_b = [
        sale(&second, 2, 3, BREAD, 2),
        sale(&second, 2, 4, COFFEE, 3),
    ];
    let (a, b, ()) = tokio::join!(
        s.f.push(&s.till, &batch_a, 0),
        s.f.push(&second_till, &batch_b, 0),
        commit_later(&mut held),
    );
    assert_eq!(statuses(&a), ["applied"; 2], "{}", a.body);
    assert_eq!(statuses(&b), ["applied"; 2], "{}", b.body);

    // Then rounds that nothing holds back.
    for round in 1..=3_u32 {
        let base = 10 * round;
        let sequence = 2 + 2 * i64::from(round);
        let batch_a = [
            sale(&first, 1, base + 1, COFFEE, sequence),
            sale(&first, 1, base + 2, BREAD, sequence + 1),
        ];
        let batch_b = [
            sale(&second, 2, base + 3, BREAD, sequence),
            sale(&second, 2, base + 4, COFFEE, sequence + 1),
        ];
        let (a, b) = tokio::join!(
            s.f.push(&s.till, &batch_a, 0),
            s.f.push(&second_till, &batch_b, 0)
        );
        assert_eq!(statuses(&a), ["applied"; 2], "{}", a.body);
        assert_eq!(statuses(&b), ["applied"; 2], "{}", b.body);
    }
    assert_eq!(s.f.count("sale").await, 16);
    rollups_equal_sales(&mut s.f).await;
}

// ---- The CSV file --------------------------------------------------------------------------

// The last three cells of a rollup row. A figure that the reader may not see is an empty cell.
fn profit_cells(row: &Value) -> [String; 3] {
    let text = |field: &str| row[field].as_str().unwrap_or_default().to_owned();
    let uncosted = row["uncostedAmount"].as_i64();
    [
        text("costAmount"),
        text("grossProfitAmount"),
        uncosted.map_or_else(String::new, |amount| amount.to_string()),
    ]
}

// The record of a row of the summary, as the file writes it.
fn summary_record(row: &Value, outlet_name: &str) -> String {
    let t = &row["totals"];
    [
        row["businessDate"].as_str().unwrap().to_owned(),
        row["outletId"].as_str().unwrap().to_owned(),
        outlet_name.to_owned(),
        t["salesCount"].to_string(),
        t["itemsAmount"].to_string(),
        t["discountAmount"].to_string(),
        t["taxAmount"].to_string(),
        t["totalAmount"].to_string(),
        t["salesExcludingTaxAmount"].to_string(),
        t["refundAmount"].to_string(),
        t["refundTaxAmount"].to_string(),
        t["passThroughAmount"].to_string(),
        profit_cells(t).join(","),
    ]
    .join(",")
}

fn item_record(row: &Value, outlet_name: &str) -> String {
    [
        row["businessDate"].as_str().unwrap().to_owned(),
        row["outletId"].as_str().unwrap().to_owned(),
        outlet_name.to_owned(),
        row["itemId"].as_str().unwrap().to_owned(),
        row["itemName"].as_str().unwrap().to_owned(),
        row["quantity"].to_string(),
        row["itemsAmount"].to_string(),
        row["discountAmount"].to_string(),
        row["passThroughAmount"].to_string(),
        profit_cells(row).join(","),
    ]
    .join(",")
}

#[tokio::test]
async fn the_csv_file_holds_the_rows_of_the_report() {
    let mut s = Shop::month().await;
    let query = both_days();
    let summary = ok(&s.get(&summary_path(&query)).await).clone();
    let file = s.export(&export_path("sales_summary", &query)).await;
    assert_eq!(file.status, StatusCode::OK);
    assert_eq!(
        file.headers[header::CONTENT_TYPE],
        "text/csv; charset=utf-8"
    );
    assert_eq!(
        file.headers[header::CONTENT_DISPOSITION],
        format!("attachment; filename=\"sales_summary_{DAY1}_{DAY2}.csv\"")
    );
    let mut expected = vec![
        "businessDate,outletId,outletName,salesCount,itemsAmount,discountAmount,taxAmount,\
         totalAmount,salesExcludingTaxAmount,refundAmount,refundTaxAmount,passThroughAmount,\
         costAmount,grossProfitAmount,uncostedAmount"
            .to_owned(),
    ];
    for row in summary["rows"].as_array().unwrap() {
        let name = if row["outletId"] == id(1) {
            "Kedai 1"
        } else {
            "Kedai 2"
        };
        expected.push(summary_record(row, name));
    }
    assert_eq!(file.records(), expected);

    // A day with a refund and no sale is a row with a count of 0, in the file as in the report.
    let today = s.today().await;
    created(&s.refund(1, 1).await);
    let query = one_day(&today);
    let refunded = ok(&s.get(&summary_path(&query)).await).clone();
    let file = s.export(&export_path("sales_summary", &query)).await;
    let records = file.records();
    assert_eq!(records.len(), 2);
    assert_eq!(records[1], summary_record(&refunded["rows"][0], "Kedai 1"));
    assert!(records[1].contains(",0,0,0,0,0,0,22000,"), "{}", records[1]);

    // The item sales have no paging in the file, and the outlet filter shows in its name.
    let query = format!("{}&outletId={}", both_days(), id(2));
    let items = s.get(&items_path(&format!("{query}&pageSize=200"))).await;
    let file = s.export(&export_path("item_sales", &query)).await;
    assert_eq!(
        file.headers[header::CONTENT_DISPOSITION],
        format!(
            "attachment; filename=\"item_sales_{DAY1}_{DAY2}_{}.csv\"",
            id(2)
        )
    );
    let mut expected = vec![
        "businessDate,outletId,outletName,itemId,itemName,quantity,itemsAmount,discountAmount,\
         passThroughAmount,costAmount,grossProfitAmount,uncostedAmount"
            .to_owned(),
    ];
    for row in ok(&items).as_array().unwrap() {
        expected.push(item_record(row, "Kedai 2"));
    }
    assert_eq!(expected.len(), 2);
    assert_eq!(file.records(), expected);
}

#[tokio::test]
async fn the_csv_file_quotes_what_needs_it_and_never_leaves_a_formula() {
    let mut s = shop().await;
    s.f.run(&format!(
        "update outlet set name = 'Kedai, \"Satu\"' where id = '{}'",
        id(1)
    ))
    .await;
    let c = s.ctx.clone();
    // The five items, in the order of their ids, each with a name that a spreadsheet may read as
    // something else than text.
    let names = [
        (COFFEE, "=1+1,\"x\""),
        (TEA, "+62 811"),
        (SPECIAL, "-5"),
        (BREAD, "@home"),
        (UNKNOWN, "\tcell"),
    ];
    let mut operations = vec![c.open(1, 1, 0)];
    for (index, (number, name)) in names.iter().enumerate() {
        let sale = s.of_item(AT1, index as u32 + 1, *number, name);
        operations.push(c.sale(index as i64 + 2, sale));
    }
    s.push(&s.till, &operations).await;

    let file = s.export(&export_path("item_sales", &one_day(DAY1))).await;
    let records = file.records();
    assert_eq!(records.len(), 6);
    let mut found = Vec::new();
    for record in &records[1..] {
        let row = cells(record);
        assert_eq!(row.len(), 12, "{record}");
        // The comma and the quotes of the outlet name are quoted and doubled in every record.
        assert_eq!(row[2], "Kedai, \"Satu\"");
        assert!(record.contains(",\"Kedai, \"\"Satu\"\"\","), "{record}");
        // The numbers keep their digits and are never quoted.
        assert!(record.ends_with(",2,44000,4000,0,0,0,40000"), "{record}");
        found.push(row[4].clone());
    }
    assert_eq!(
        found,
        ["'=1+1,\"x\"", "'+62 811", "'-5", "'@home", "'\tcell"]
    );
    // The first of them is quoted whole, with its quotes doubled and the guard inside.
    assert!(
        records[1].contains(",\"'=1+1,\"\"x\"\"\","),
        "{}",
        records[1]
    );
}

#[tokio::test]
async fn the_csv_file_is_sent_in_chunks_that_hold_every_row_once() {
    let mut s = shop().await;
    // 12,000 lines of one day, which is more than two chunks of 5,000 rows.
    s.f.run(&format!(
        "insert into daily_item_sales_rollup
             (tenant_id, business_date, outlet_id, item_id, item_name, quantity, items_amount,
              discount_amount)
         select (select id from tenant), '{DAY1}', '{}',
                ('00000000-0000-4000-8000-' || lpad(to_hex(g), 12, '0'))::uuid,
                'Item ' || g, 1, 1000, 0
         from generate_series(1, 12000) g",
        id(1)
    ))
    .await;
    let file = s.export(&export_path("item_sales", &one_day(DAY1))).await;
    let records = file.records();
    assert_eq!(records.len(), 12_001);
    let ids: Vec<String> = records[1..]
        .iter()
        .map(|record| cells(record)[3].clone())
        .collect();
    let mut sorted = ids.clone();
    sorted.sort();
    sorted.dedup();
    assert_eq!(sorted, ids, "every row once, in the order of the key");
    assert_eq!(cells(records[12_000])[4], "Item 12000");
    // The list pages through the same rows.
    let reply = s
        .get(&items_path(&format!(
            "{}&pageSize=200&page=60",
            one_day(DAY1)
        )))
        .await;
    assert_eq!(reply.body["meta"]["total"], 12_000);
    assert_eq!(ok(&reply).as_array().unwrap().len(), 200);
}

#[tokio::test]
async fn a_client_that_reads_nothing_cannot_hold_the_export_slot_for_ever() {
    let mut s = shop().await;
    // 12,000 lines are three chunks. With nothing read, two wait in the channel and the third
    // waits to be handed over.
    s.f.run(&format!(
        "insert into daily_item_sales_rollup
             (tenant_id, business_date, outlet_id, item_id, item_name, quantity, items_amount,
              discount_amount)
         select (select id from tenant), '{DAY1}', '{}',
                ('00000000-0000-4000-8000-' || lpad(to_hex(g), 12, '0'))::uuid,
                'Item ' || g, 1, 1000, 0
         from generate_series(1, 12000) g",
        id(1)
    ))
    .await;
    let path = export_path("item_sales", &one_day(DAY1));
    let started = Instant::now();
    let held = s.open(&path, &s.owner).await;
    assert_eq!(held.status(), StatusCode::OK);

    // A second export waits 30 seconds for the slot and is then told to retry.
    let busy = s.get(&path).await;
    assert_error(&busy, StatusCode::SERVICE_UNAVAILABLE, "E-600003", "_root");
    assert_eq!(busy.headers[header::RETRY_AFTER], "30");
    assert!(started.elapsed() >= Duration::from_secs(29));

    // The reader that reads nothing is dropped 60 seconds after the third chunk was ready, so a
    // later export gets the slot and the whole file.
    tokio::time::sleep(Duration::from_secs(15)).await;
    let file = s.export(&path).await;
    assert_eq!(file.status, StatusCode::OK);
    assert_eq!(file.records().len(), 12_001);

    // What the first client reads is the two chunks that were queued and then an error, never a
    // short file that ends as if it were whole.
    let stopped = to_bytes(held.into_body(), usize::MAX).await;
    assert!(stopped.is_err());
}

// ---- The list of sales and refunds ----------------------------------------------------------

const LINES_HEADER: &str = "businessDate,outletId,outletName,occurredAt,rowType,saleId,refundId,\
     receiptNumber,orderNumber,saleLineId,itemId,itemName,quantity,itemsAmount,discountAmount,\
     amount,isTaxInclusive,taxRatePercent,reason,stockAction,isPassThrough";
const BUSINESS_DATE: usize = 0;
const OUTLET_ID: usize = 1;
const OUTLET_NAME: usize = 2;
const OCCURRED_AT: usize = 3;
const ROW_TYPE: usize = 4;
const SALE_ID: usize = 5;
const REFUND_ID: usize = 6;
const RECEIPT_NUMBER: usize = 7;
const ORDER_NUMBER: usize = 8;
const SALE_LINE_ID: usize = 9;
const ITEM_NAME: usize = 11;
const QUANTITY: usize = 12;
const ITEMS_AMOUNT: usize = 13;
const DISCOUNT_AMOUNT: usize = 14;
const AMOUNT: usize = 15;
const IS_TAX_INCLUSIVE: usize = 16;
const TAX_RATE_PERCENT: usize = 17;
const REASON: usize = 18;
const STOCK_ACTION: usize = 19;

// The rows of a list file, each as its 21 cells, after the check of the header.
fn line_rows(file: &File) -> Vec<Vec<String>> {
    let records = file.records();
    assert_eq!(records[0], LINES_HEADER);
    records[1..]
        .iter()
        .map(|record| {
            let row = cells(record);
            assert_eq!(row.len(), 21, "{record}");
            row
        })
        .collect()
}

// The sum of a number column, where an empty cell is no number.
fn column_sum(rows: &[Vec<String>], column: usize) -> i64 {
    rows.iter()
        .filter(|row| !row[column].is_empty())
        .map(|row| row[column].parse::<i64>().unwrap())
        .sum()
}

// What a row of the list names, which is unique in the file.
fn line_key(row: &[String]) -> String {
    format!(
        "{},{},{},{}",
        row[ROW_TYPE], row[SALE_ID], row[REFUND_ID], row[SALE_LINE_ID]
    )
}

#[tokio::test]
async fn the_list_has_a_row_for_each_sale_line() {
    let s = Shop::month().await;
    // A free sale, whose line has no tax, on the first day of the first outlet.
    let c = s.ctx.clone();
    let free = free_sale(&c, 7, vec![free_line(5007, 1, COFFEE, 1, None, &[])]);
    s.push(&s.till, &[c.sale(7, free)]).await;

    let query = both_days();
    let file = s.export(&export_path("sales_refunds", &query)).await;
    let rows = line_rows(&file);
    // The date, the outlet, the time, and then the sale and the line.
    let lines: Vec<&str> = rows.iter().map(|row| row[SALE_LINE_ID].as_str()).collect();
    let expected: Vec<String> = [5001, 5002, 5003, 5503, 5007, 5006, 5004, 5005]
        .map(id)
        .to_vec();
    assert_eq!(lines, expected);
    assert!(rows.iter().all(|row| row[ROW_TYPE] == "sale_line"));
    assert!(
        rows.iter()
            .all(|row| row[REFUND_ID].is_empty() && row[REASON].is_empty())
    );

    // The first line as the till sold it: two coffees, PBJT of 10 percent on top.
    assert_eq!(
        file.records()[1],
        format!(
            "{DAY1},{},Kedai 1,{AT1},sale_line,{},,A01-000001,A-017,{},{},Es kopi susu,2,44000,\
             4000,44000,false,10,,,false",
            id(1),
            id(4001),
            id(5001),
            id(COFFEE)
        )
    );
    // The sale with the tax inside the price, and the line with no tax.
    assert_eq!(rows[1][IS_TAX_INCLUSIVE], "true");
    assert_eq!(rows[1][AMOUNT], "40000");
    assert_eq!(rows[4][SALE_ID], id(4007));
    assert_eq!(rows[4][TAX_RATE_PERCENT], "");
    assert_eq!(rows[4][RECEIPT_NUMBER], "R-000007");
    assert_eq!(rows[4][ORDER_NUMBER], "A-001");
    // The second outlet's line comes after the first outlet's lines of the same day.
    assert_eq!(rows[5][OUTLET_ID], id(2));
    assert_eq!(rows[5][OUTLET_NAME], "Kedai 2");
    assert_eq!(rows[6][BUSINESS_DATE], DAY2);

    // The sale rows add up to the item sales and, for sales that add up, to the summary.
    let items = s.export(&export_path("item_sales", &query)).await;
    let item_rows: Vec<Vec<String>> = items.records()[1..].iter().map(|r| cells(r)).collect();
    assert_eq!(column_sum(&rows, QUANTITY), column_sum(&item_rows, 5));
    assert_eq!(column_sum(&rows, ITEMS_AMOUNT), column_sum(&item_rows, 6));
    assert_eq!(
        column_sum(&rows, DISCOUNT_AMOUNT),
        column_sum(&item_rows, 7)
    );
    let summary = ok(&s.get(&summary_path(&query)).await).clone();
    let grand = &summary["grandTotals"];
    assert_eq!(column_sum(&rows, ITEMS_AMOUNT), grand["itemsAmount"]);
    assert_eq!(column_sum(&rows, DISCOUNT_AMOUNT), grand["discountAmount"]);
    assert_eq!(column_sum(&rows, AMOUNT), grand["totalAmount"]);
}

#[tokio::test]
async fn the_list_has_a_refund_line_on_the_date_the_refund_was_made() {
    let mut s = Shop::month().await;
    // Three refunds, made now: two of one line of the first sale and one of the third.
    created(&s.refund(1, 1).await);
    created(&s.refund(3, 2).await);
    created(&s.refund(1, 3).await);

    // The dates of the sales have no refund row, and a range that holds only the date of the
    // refunds has their rows and no sale row.
    let sales = s.export(&export_path("sales_refunds", &both_days())).await;
    assert!(
        line_rows(&sales)
            .iter()
            .all(|row| row[ROW_TYPE] == "sale_line")
    );
    let today = s.today().await;
    let query = one_day(&today);
    let file = s.export(&export_path("sales_refunds", &query)).await;
    let refunds = line_rows(&file);
    assert_eq!(
        refunds.iter().map(|row| line_key(row)).collect::<Vec<_>>(),
        [
            format!("refund_line,{},{},{}", id(4001), id(8001), id(5001)),
            format!("refund_line,{},{},{}", id(4003), id(8002), id(5003)),
            format!("refund_line,{},{},{}", id(4001), id(8003), id(5001)),
        ]
    );
    let first = &refunds[0];
    assert_eq!(first[BUSINESS_DATE], today);
    assert_eq!(first[OUTLET_ID], id(1));
    assert_eq!(first[RECEIPT_NUMBER], "A01-000001");
    assert_eq!(first[ORDER_NUMBER], "A-017");
    assert_eq!(first[ITEM_NAME], "Es kopi susu");
    assert_eq!(first[QUANTITY], "1");
    assert_eq!(first[ITEMS_AMOUNT], "");
    assert_eq!(first[DISCOUNT_AMOUNT], "");
    assert_eq!(first[IS_TAX_INCLUSIVE], "false");
    assert_eq!(first[TAX_RATE_PERCENT], "10");
    assert_eq!(first[REASON], "customer_returned");
    assert_eq!(first[STOCK_ACTION], "return_to_stock");
    let created_at: String =
        s.f.scalar(&format!(
            "select to_char(created_at at time zone 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"')
             from refund where id = '{}'",
            id(8001)
        ))
        .await;
    assert_eq!(first[OCCURRED_AT], created_at);
    // The numbers are the ones stored, and they are the ones of the summary of the date.
    let paid: i64 =
        s.f.scalar("select sum(amount)::bigint from refund_line")
            .await;
    assert!(paid > 0);
    assert_eq!(column_sum(&refunds, AMOUNT), paid);
    let summary = ok(&s.get(&summary_path(&query)).await).clone();
    assert_eq!(summary["grandTotals"]["refundAmount"], paid);
}

#[tokio::test]
async fn the_list_writes_text_that_needs_care_as_the_other_files_do() {
    let s = shop().await;
    let c = s.ctx.clone();
    let sale = changed(
        s.exclusive(AT1, 1),
        &[
            ("/orderNumber", json!("=A-017")),
            ("/receiptNumber", json!("-R-1")),
            ("/lines/0/itemName", json!("Kopi, \"susu\"")),
        ],
    );
    s.push(&s.till, &[c.open(1, 1, 0), c.sale(2, sale)]).await;
    let file = s
        .export(&export_path("sales_refunds", &one_day(DAY1)))
        .await;
    let records = file.records();
    assert_eq!(records.len(), 2);
    assert!(
        records[1].contains(",\"'-R-1\",\"'=A-017\","),
        "{}",
        records[1]
    );
    assert!(
        records[1].contains(",\"Kopi, \"\"susu\"\"\","),
        "{}",
        records[1]
    );
    let row = cells(records[1]);
    assert_eq!(row[RECEIPT_NUMBER], "'-R-1");
    assert_eq!(row[ORDER_NUMBER], "'=A-017");
    assert_eq!(row[ITEM_NAME], "Kopi, \"susu\"");
}

#[tokio::test]
async fn the_list_writes_a_flagged_sale_as_stored() {
    let mut s = shop().await;
    let c = s.ctx.clone();
    // No quantity, and a line that gives money back: a till can send both, and the server keeps
    // the sale and flags it.
    let sale = changed(
        s.exclusive(AT1, 1),
        &[
            ("/lines/0/quantity", json!(0)),
            ("/lines/0/lineAmount", json!(-1_000)),
            ("/lines/0/netAmount", json!(-500)),
            ("/lines/0/totalAmount", json!(-550)),
        ],
    );
    s.push(&s.till, &[c.open(1, 1, 0), c.sale(2, sale)]).await;
    let flags: String = s.f.scalar("select flags::text from sale").await;
    assert!(flags.contains("totals_mismatch"), "{flags}");

    let query = one_day(DAY1);
    let file = s.export(&export_path("sales_refunds", &query)).await;
    let rows = line_rows(&file);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0][QUANTITY], "0");
    assert_eq!(rows[0][ITEMS_AMOUNT], "-1000");
    assert_eq!(rows[0][DISCOUNT_AMOUNT], "-500");
    assert_eq!(rows[0][AMOUNT], "-550");
    // The item sales hold the same figures.
    let items = s.export(&export_path("item_sales", &query)).await;
    let item = cells(items.records()[1]);
    assert_eq!(item[5..], ["0", "-1000", "-500", "0", "0", "0", "-550"]);
}

#[tokio::test]
async fn the_list_reads_the_outlet_asked_for_and_a_refund_is_in_the_outlet_of_its_sale() {
    let mut s = Shop::month().await;
    let query = format!("{}&outletId={}", both_days(), id(2));
    let file = s.export(&export_path("sales_refunds", &query)).await;
    assert_eq!(
        file.headers[header::CONTENT_DISPOSITION],
        format!(
            "attachment; filename=\"sales_refunds_{DAY1}_{DAY2}_{}.csv\"",
            id(2)
        )
    );
    let rows = line_rows(&file);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0][OUTLET_ID], id(2));
    assert_eq!(rows[0][OUTLET_NAME], "Kedai 2");

    // A refund is in the outlet of its sale.
    created(&s.refund(1, 1).await);
    let today = s.today().await;
    let file = s
        .export(&export_path(
            "sales_refunds",
            &format!("{}&outletId={}", one_day(&today), id(2)),
        ))
        .await;
    assert_eq!(line_rows(&file).len(), 0);
    let file = s
        .export(&export_path("sales_refunds", &one_day(&today)))
        .await;
    assert_eq!(line_rows(&file).len(), 1);
}

// The business date and the instant of the rows that the chunk tests seed. The instant has
// microseconds, and the file has only milliseconds, so a chunk that took its next key from the
// text would repeat rows.
const TIE_DAY: &str = "2025-06-10";
const TIE_INSTANT: &str = "2025-06-10 03:00:00.123456+00";
// The line that both tests refund, in the sale given.
const TIED_LINE: u32 = 7;

fn tied_sale(sale: u32) -> String {
    format!("00000000-0000-4000-8000-{sale:012x}")
}

fn tied_line(line: u32) -> String {
    format!("00000000-0000-4000-9000-{line:012x}")
}

fn tied_refund(refund: u32) -> String {
    format!("00000000-0000-4000-b000-{refund:012x}")
}

// A shop with `sales` sales of one instant, each with `lines` lines, which the file lists in the
// order of the ids. They are copies of a sale that was pushed on the first day.
async fn shop_with_tied_sales(sales: u32, lines: u32) -> Shop {
    let mut s = shop().await;
    let c = s.ctx.clone();
    s.push(&s.till, &[c.open(1, 1, 0), c.sale(2, s.exclusive(AT1, 1))])
        .await;
    s.f.run(&format!(
        "insert into sale (tenant_id, id, outlet_id, device_id, shift_id, staff_id, sold_at,
                          business_date, order_number, receipt_number, is_tax_inclusive,
                          items_amount, discount_amount, tax_amount, total_amount,
                          change_amount, payload_hash)
         select tenant_id, ('00000000-0000-4000-8000-' || lpad(to_hex(g), 12, '0'))::uuid,
                outlet_id, device_id, shift_id, staff_id, '{TIE_INSTANT}', '{TIE_DAY}',
                'A-' || g, 'R-' || g, is_tax_inclusive, items_amount, discount_amount,
                tax_amount, total_amount, change_amount, payload_hash
         from sale, generate_series(1, {sales}) g where id = '{}'",
        id(4001)
    ))
    .await;
    s.f.run(&format!(
        "insert into sale_line (tenant_id, sale_id, id, position, item_id, item_name, quantity,
                                list_unit_price, tax_rate_bp, line_amount, net_amount,
                                total_amount)
         select s.tenant_id, s.id,
                ('00000000-0000-4000-9000-' || lpad(to_hex(n), 12, '0'))::uuid, n,
                '00000000-0000-4000-a000-000000000001', 'Item ' || n, 1, 1000, 1000, 1000, 900,
                990
         from sale s, generate_series(1, {lines}) n where s.business_date = '{TIE_DAY}'"
    ))
    .await;
    s
}

// A refund of the line `TIED_LINE` of the sale, made at the instant of the sales.
async fn refund_at_the_instant(s: &mut Shop, refund: u32, sale: u32) {
    s.f.run(&format!(
        "insert into refund (tenant_id, id, sale_id, outlet_id, business_date, created_at,
                             reason, tender_id, kind, total_amount, tax_amount, staff_id,
                             staff_name, create_hash)
         select tenant_id, '{}', id, outlet_id, business_date, '{TIE_INSTANT}',
                'customer_returned', '{}', 'edc_qris', 990, 0, staff_id, 'Dewi',
                decode(repeat('00', 32), 'hex')
         from sale where id = '{}'",
        tied_refund(refund),
        s.qris,
        tied_sale(sale)
    ))
    .await;
    s.f.run(&format!(
        "insert into refund_line (tenant_id, refund_id, sale_id, sale_line_id, quantity, amount,
                                  tax_amount, stock_action)
         select tenant_id, '{}', id, '{}', 1, 990, 0, 'waste'
         from sale where id = '{}'",
        tied_refund(refund),
        tied_line(TIED_LINE),
        tied_sale(sale)
    ))
    .await;
}

// The keys that the file of the tied sales must have, in order: the lines of each sale.
fn tied_sale_keys(sales: u32, lines: u32) -> Vec<String> {
    (1..=sales)
        .flat_map(|sale| {
            (1..=lines)
                .map(move |line| format!("sale_line,{},,{}", tied_sale(sale), tied_line(line)))
        })
        .collect()
}

fn tied_refund_key(refund: u32, sale: u32) -> String {
    format!(
        "refund_line,{},{},{}",
        tied_sale(sale),
        tied_refund(refund),
        tied_line(TIED_LINE)
    )
}

async fn tied_rows(s: &Shop) -> Vec<Vec<String>> {
    let file = s
        .export(&export_path("sales_refunds", &one_day(TIE_DAY)))
        .await;
    let rows = line_rows(&file);
    assert!(
        rows.iter()
            .all(|row| row[OCCURRED_AT] == "2025-06-10T03:00:00.123Z")
    );
    rows
}

#[tokio::test]
async fn a_chunk_that_ends_inside_rows_of_one_instant_loses_and_repeats_none() {
    // Three sales of 3,333 lines are 9,999 rows, and two refunds of one line follow at that very
    // instant. The first chunk of 5,000 rows ends inside the second sale, and the second ends on
    // the first refund, so the other refund starts the third.
    let mut s = shop_with_tied_sales(3, 3_333).await;
    refund_at_the_instant(&mut s, 1, 2).await;
    refund_at_the_instant(&mut s, 2, 2).await;

    let rows = tied_rows(&s).await;
    let mut expected = tied_sale_keys(3, 3_333);
    expected.extend([tied_refund_key(1, 2), tied_refund_key(2, 2)]);
    assert_eq!(rows.len(), 10_001);
    assert_eq!(
        rows.iter().map(|row| line_key(row)).collect::<Vec<_>>(),
        expected
    );
}

#[tokio::test]
async fn a_chunk_that_ends_on_the_last_sale_line_of_an_instant_is_followed_by_its_refund() {
    // 5,000 lines of one sale fill the first chunk, and the refund of that instant is the second.
    let mut s = shop_with_tied_sales(1, 5_000).await;
    refund_at_the_instant(&mut s, 1, 1).await;

    let rows = tied_rows(&s).await;
    let mut expected = tied_sale_keys(1, 5_000);
    expected.push(tied_refund_key(1, 1));
    assert_eq!(
        rows.iter().map(|row| line_key(row)).collect::<Vec<_>>(),
        expected
    );
}

// ---- The paging and the order of the item list ----------------------------------------------

type Key = (String, String, String);

#[tokio::test]
async fn the_item_list_pages_and_sorts_with_ties_in_a_stable_order() {
    let s = Shop::month().await;
    // The four lines, named by their key: the date, the outlet and the item.
    let key =
        |date: &str, outlet: u32, number: u32| -> Key { (date.to_owned(), id(outlet), id(number)) };
    let coffee_one = key(DAY1, 1, COFFEE);
    let coffee_two = key(DAY1, 2, COFFEE);
    let tea = key(DAY2, 1, TEA);
    let special = key(DAY2, 1, SPECIAL);
    let read = |row: &Value| -> Key {
        (
            row["businessDate"].as_str().unwrap().to_owned(),
            row["outletId"].as_str().unwrap().to_owned(),
            row["itemId"].as_str().unwrap().to_owned(),
        )
    };
    // Three lines sold 2 and for 44000, so they tie in both sorts and fall back to the key.
    let cases: [(&str, [&Key; 4]); 6] = [
        ("quantity", [&coffee_two, &tea, &special, &coffee_one]),
        ("-quantity", [&coffee_one, &coffee_two, &tea, &special]),
        ("itemsAmount", [&coffee_two, &tea, &special, &coffee_one]),
        ("-itemsAmount", [&coffee_one, &coffee_two, &tea, &special]),
        ("businessDate", [&coffee_one, &coffee_two, &tea, &special]),
        ("-businessDate", [&tea, &special, &coffee_one, &coffee_two]),
    ];
    for (sort, order) in cases {
        let expected: Vec<Key> = order.iter().map(|line| (*line).clone()).collect();
        let whole = s
            .get(&items_path(&format!(
                "{}&sort={sort}&pageSize=200",
                both_days()
            )))
            .await;
        let found: Vec<Key> = ok(&whole).as_array().unwrap().iter().map(read).collect();
        assert_eq!(found, expected, "{sort}");
        // One line a page walks the same order, with none skipped or repeated.
        let mut paged = Vec::new();
        for page in 1..=4 {
            let reply = s
                .get(&items_path(&format!(
                    "{}&sort={sort}&pageSize=1&page={page}",
                    both_days()
                )))
                .await;
            assert_eq!(reply.body["meta"]["total"], 4, "{sort}");
            assert_eq!(reply.body["meta"]["page"], page);
            paged.extend(ok(&reply).as_array().unwrap().iter().map(read));
        }
        assert_eq!(paged, expected, "{sort} by page");
    }
    // The default is the largest amount first, and a page past the end is empty.
    let default = s.get(&items_path(&both_days())).await;
    assert_eq!(ok(&default)[0]["itemsAmount"], 176_000);
    let past = s
        .get(&items_path(&format!("{}&page=2&pageSize=200", both_days())))
        .await;
    assert_eq!(ok(&past), &json!([]));
    assert_eq!(past.body["meta"]["total"], 4);
}

// ---- The range and the query ----------------------------------------------------------------

#[tokio::test]
async fn a_range_of_more_than_93_days_or_a_reversed_one_is_refused() {
    let s = shop().await;
    // 1 June to 1 September is 93 days, both ends included.
    let longest = "businessDateFrom=2025-06-01&businessDateTo=2025-09-01";
    let too_long = "businessDateFrom=2025-06-01&businessDateTo=2025-09-02";
    let reversed = "businessDateFrom=2025-06-02&businessDateTo=2025-06-01";
    ok(&s.get(&summary_path(longest)).await);
    ok(&s.get(&items_path(longest)).await);
    ok(&s.get(&profit_path(longest)).await);
    for report in ["sales_summary", "sales_refunds"] {
        assert_eq!(
            s.export(&export_path(report, longest)).await.status,
            StatusCode::OK
        );
    }
    for path in [
        summary_path(too_long),
        items_path(too_long),
        export_path("sales_summary", too_long),
        export_path("item_sales", too_long),
        export_path("sales_refunds", too_long),
        profit_path(too_long),
    ] {
        assert_error(
            &s.get(&path).await,
            StatusCode::BAD_REQUEST,
            "E-600002",
            "businessDateTo",
        );
    }
    for path in [
        summary_path(reversed),
        items_path(reversed),
        export_path("sales_summary", reversed),
        export_path("item_sales", reversed),
        export_path("sales_refunds", reversed),
        profit_path(reversed),
    ] {
        assert_error(
            &s.get(&path).await,
            StatusCode::BAD_REQUEST,
            "E-600001",
            "businessDateFrom",
        );
    }
    // A leap day is a day, and a range may cross a year.
    ok(&s
        .get(&summary_path(
            "businessDateFrom=2024-02-29&businessDateTo=2024-03-01",
        ))
        .await);
    ok(&s
        .get(&summary_path(
            "businessDateFrom=2024-12-31&businessDateTo=2025-01-01",
        ))
        .await);
}

#[tokio::test]
async fn a_query_that_is_not_valid_is_refused_with_the_one_code() {
    let s = shop().await;
    let day = one_day(DAY1);
    let queries = [
        String::new(),
        format!("businessDateFrom={DAY1}"),
        format!("businessDateTo={DAY1}"),
        "businessDateFrom=2025-02-30&businessDateTo=2025-03-01".to_owned(),
        "businessDateFrom=yesterday&businessDateTo=today".to_owned(),
        format!("{day}&outletId=kedai"),
    ];
    for query in &queries {
        invalid_query(&s.get(&summary_path(query)).await);
        invalid_query(&s.get(&items_path(query)).await);
        invalid_query(&s.get(&export_path("sales_summary", query)).await);
    }
    for query in [
        format!("{day}&sort=name"),
        format!("{day}&sort=-"),
        format!("{day}&page=0"),
        format!("{day}&pageSize=0"),
        format!("{day}&pageSize=201"),
    ] {
        invalid_query(&s.get(&items_path(&query)).await);
    }
    for report in [
        "sales",
        "SALES_SUMMARY",
        "sales-summary",
        "day_close",
        "sales-refunds",
    ] {
        query_refused(&s.get(&export_path(report, &day)).await, "report");
    }
    // The message names the three reports.
    let refused = s.get(&export_path("nope", &day)).await;
    query_refused(&refused, "report");
    let message = refused.body["errors"][0]["message"].as_str().unwrap();
    assert!(message.contains("`sales_refunds`"), "{message}");
}

// ---- Who may read ---------------------------------------------------------------------------

#[tokio::test]
async fn the_reports_follow_the_role_and_the_outlets_of_the_reader() {
    let mut s = Shop::month().await;
    let manager =
        s.f.add_staff(MANAGER_EMAIL, "Manager", &[id(1).as_str()])
            .await;
    let cashier = s.f.add_staff(CASHIER_EMAIL, "Cashier", &[]).await;
    // Shift 1 belongs to the first outlet and shift 2 to the second, and the first till sends both.
    let records = [
        s.ctx.movement(7, 1, "pay_in", 300, "Kas"),
        s.ctx.movement(8, 2, "pay_in", 500, "Kas"),
    ];
    s.push(&s.till, &records).await;
    let day = both_days();
    let paths = [
        summary_path(&day),
        items_path(&day),
        export_path("sales_summary", &day),
        export_path("item_sales", &day),
        export_path("sales_refunds", &day),
        cash_summary_path(&day),
        cash_path(&day),
    ];

    // The manager works in the first outlet only: without `outletId` the rows are its own.
    let summary = ok(&s.f.get(&paths[0], &manager).await).clone();
    assert!(
        summary["rows"]
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row["outletId"] == id(1))
    );
    assert_eq!(summary["grandTotals"]["salesCount"], 5);
    let items = s.f.get(&paths[1], &manager).await;
    assert_eq!(items.body["meta"]["total"], 3);
    let file = s.download(&paths[2], &manager).await;
    assert_eq!(file.status, StatusCode::OK);
    assert_eq!(file.records().len(), 3);
    // The five sales of the first outlet hold six lines.
    let file = s.download(&paths[4], &manager).await;
    assert_eq!(file.status, StatusCode::OK);
    assert_eq!(file.records().len(), 7);
    assert!(line_rows(&file).iter().all(|row| row[OUTLET_ID] == id(1)));
    let cash = s.f.get(&paths[5], &manager).await;
    assert_eq!(
        ok(&cash)["rows"],
        json!([cash_row(Value::Null, (1, 300), (0, 0))])
    );
    assert_eq!(s.f.get(&paths[6], &manager).await.body["meta"]["total"], 1);
    let cash = s.get(&paths[5]).await;
    assert_eq!(
        ok(&cash)["rows"],
        json!([cash_row(Value::Null, (2, 800), (0, 0))])
    );
    assert_eq!(s.get(&paths[6]).await.body["meta"]["total"], 2);

    // Another outlet and an unknown one are the same refusal, in every operation.
    for outlet in [id(2), id(900)] {
        let query = format!("{day}&outletId={outlet}");
        for path in [
            summary_path(&query),
            items_path(&query),
            export_path("sales_summary", &query),
            export_path("sales_refunds", &query),
            cash_summary_path(&query),
            cash_path(&query),
            profit_path(&query),
        ] {
            out_of_scope(&s.f.get(&path, &manager).await);
        }
    }
    ok(&s
        .get(&summary_path(&format!("{day}&outletId={}", id(2))))
        .await);

    // The cashier holds neither permission, and the permission comes before the query is read.
    for path in &paths {
        denied(&s.f.get(path, &cashier).await);
    }
    denied(&s.f.get(&summary_path("businessDateFrom=x"), &cashier).await);
    denied(&s.f.get(&export_path("nope", &day), &cashier).await);

    // A role that may read the reports and not export them.
    s.f.take_from_managers("reports.export").await;
    ok(&s.f.get(&paths[0], &manager).await);
    ok(&s.f.get(&paths[1], &manager).await);
    ok(&s.f.get(&paths[5], &manager).await);
    ok(&s.f.get(&paths[6], &manager).await);
    denied(&s.f.get(&paths[2], &manager).await);
    denied(&s.f.get(&paths[3], &manager).await);
    denied(&s.f.get(&paths[4], &manager).await);
    s.f.take_from_managers("reports.view").await;
    denied(&s.f.get(&paths[0], &manager).await);
    denied(&s.f.get(&paths[1], &manager).await);
    denied(&s.f.get(&paths[5], &manager).await);
    denied(&s.f.get(&paths[6], &manager).await);

    // The bearer token of a till is no session of the back office.
    for path in &paths {
        let reply = send(&s.f.app, bearer(Method::GET, path, &s.till.access)).await;
        assert_eq!(reply.status, StatusCode::UNAUTHORIZED, "{}", reply.body);
    }
}

#[tokio::test]
async fn a_tenant_reads_its_own_sales_only() {
    let mut s = Shop::month().await;
    let record = s.ctx.movement(7, 1, "pay_in", 300, "Kas");
    s.push(&s.till, &[record]).await;
    s.enter_cost(101, None, DAY1, "wages", 1_500_000).await;
    sign_up(&s.f.app, &mut s.f.inbox, OTHER_EMAIL).await;
    let other = s.f.sign_in(OTHER_EMAIL).await;
    let day = both_days();

    let summary = ok(&s.f.get(&summary_path(&day), &other).await).clone();
    assert_eq!(summary["rows"], json!([]));
    assert_eq!(summary["grandTotals"], totals(0, 0, 0, 0, 0, (0, 0)));
    let items = s.f.get(&items_path(&day), &other).await;
    assert_eq!(ok(&items), &json!([]));
    assert_eq!(items.body["meta"]["total"], 0);
    let file = s.download(&export_path("item_sales", &day), &other).await;
    assert_eq!(file.records().len(), 1);
    // The list of sales and refunds holds the header and not a line of the first tenant.
    let file = s
        .download(&export_path("sales_refunds", &day), &other)
        .await;
    assert_eq!(file.status, StatusCode::OK);
    assert_eq!(file.records(), [LINES_HEADER]);
    let cash = s.f.get(&cash_summary_path(&day), &other).await;
    assert_eq!(ok(&cash)["rows"], json!([]));
    assert_eq!(ok(&s.f.get(&cash_path(&day), &other).await), &json!([]));
    let profit = s.profit_report(&day, &other).await;
    assert_eq!(net_profits(&profit), json!([[], "0"]));
    // An outlet of the first tenant is no outlet of this one.
    out_of_scope(
        &s.f.get(&summary_path(&format!("{day}&outletId={}", id(1))), &other)
            .await,
    );
    // And the first tenant still reads its own.
    assert_eq!(
        ok(&s.get(&summary_path(&day)).await)["grandTotals"]["salesCount"],
        6
    );
}

#[tokio::test]
async fn a_read_only_tenant_still_reads_and_exports_the_reports() {
    let mut s = Shop::month().await;
    let record = s.ctx.movement(7, 1, "pay_in", 300, "Kas");
    s.push(&s.till, &[record]).await;
    s.f.run("update subscription set trial_ends_at = now() - interval '8 days'")
        .await;
    let day = both_days();
    ok(&s.get(&summary_path(&day)).await);
    ok(&s.get(&items_path(&day)).await);
    ok(&s.get(&profit_path(&day)).await);
    let cash = s.get(&cash_summary_path(&day)).await;
    assert_eq!(ok(&cash)["rows"][0]["payInAmount"], 300);
    let list = s.get(&cash_path(&day)).await;
    assert_eq!(ok(&list)[0]["movement"]["amount"], 300);
    for report in ["sales_summary", "item_sales", "sales_refunds"] {
        let file = s.export(&export_path(report, &day)).await;
        assert_eq!(file.status, StatusCode::OK);
        assert!(file.records().len() > 1);
    }
}
