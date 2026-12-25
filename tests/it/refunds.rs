// `createRefund`, `listRefunds` and `getRefund` (`docs/contract/sales-refunds.md`). Every sale is
// made by pushing it through `pushOperations`, as a till does, so the rows a refund reads are the
// ones the server writes.

use axum::http::{Method, StatusCode};
use serde_json::{Value, json};

use crate::common::{
    Reply, SignedIn, assert_error, bad_body, bearer, capture_logs, denied,
    device::KEY_B,
    fixture::{
        Fixture, ITEMS, column, commit_later, commit_once_waiting, created, id, ingredient, item,
        ok,
    },
    id_conflict, invalid_query, out_of_scope, query_refused, run, send,
    stock::outlet_lock,
    sync::{
        COFFEE, Counter, Ctx, accept_tender, bill, cash_and_qris, changed, free_line, free_sale,
        refund_body as refund, shift_path, statuses, till_shop,
    },
    until_waiting,
};

const MANAGER_EMAIL: &str = "dewi@warungsiti.example";
const CASHIER_EMAIL: &str = "agus@warungsiti.example";
const BREAD: u32 = 3002;
const LATTE: u32 = 3003;
const TEA: u32 = 3004;
const BEANS: u32 = 3101;
const MILK: u32 = 3102;
const LATTE_RECIPE: u32 = 3301;
const REFUNDS: &str = "/refunds";

fn sale_id(n: u32) -> String {
    id(4000 + n)
}

fn sale_path(n: u32) -> String {
    format!("/sales/{}", sale_id(n))
}

fn refunds_path(n: u32) -> String {
    format!("{}/refunds", sale_path(n))
}

fn refund_path(n: u32) -> String {
    format!("{REFUNDS}/{}", id(8000 + n))
}

fn not_found_sale(reply: &Reply) {
    assert_error(reply, StatusCode::NOT_FOUND, "E-400001", "_root");
}

fn not_found_refund(reply: &Reply) {
    assert_error(reply, StatusCode::NOT_FOUND, "E-400002", "_root");
}

struct Shop {
    f: Fixture,
    owner: SignedIn,
    // The till of the first outlet, then the till of the second, each with its shift open: the
    // shifts 1 and 2.
    counters: [Counter; 2],
    cash: String,
    qris: String,
}

async fn shop() -> Shop {
    let (mut f, owner, till, ctx) = till_shop(&["Kedai 1", "Kedai 2"]).await;
    let mut coffee = item(COFFEE, "Es kopi susu");
    coffee["isStocked"] = json!(true);
    created(&f.post(ITEMS, &owner, &coffee).await);
    created(&f.post(ITEMS, &owner, &item(BREAD, "Roti bakar")).await);
    created(&f.post(ITEMS, &owner, &item(LATTE, "Latte")).await);
    for (number, name) in [(BEANS, "Beans"), (MILK, "Milk")] {
        let mut body = ingredient(number, name);
        body["isStocked"] = json!(true);
        created(&f.post(ITEMS, &owner, &body).await);
    }
    let recipe = json!({"id": id(LATTE_RECIPE), "lines": [
        {"ingredientId": id(BEANS), "quantity": "18"},
        {"ingredientId": id(MILK), "quantity": "200"},
    ]});
    let path = format!("{ITEMS}/{}/recipe-versions", id(LATTE));
    created(&f.post(&path, &owner, &recipe).await);
    let receipt = json!({
        "id": id(1),
        "reference": null,
        "note": null,
        "lines": [
            {"itemId": id(COFFEE), "quantity": "100", "unitCostAmount": "625.25"},
            {"itemId": id(BEANS), "quantity": "1000", "unitCostAmount": "100"},
            {"itemId": id(MILK), "quantity": "1000", "unitCostAmount": "20"},
        ],
    });
    let path = format!("/outlets/{}/stock-receipts", id(1));
    created(&f.post(&path, &owner, &receipt).await);
    let (cash, qris) = cash_and_qris(&mut f).await;
    let second_till = f.till(&owner, 2, &KEY_B).await;
    let second_ctx = Ctx {
        base: 500,
        epoch: second_till.device.epoch.clone(),
        ..ctx.clone()
    };
    let mut shop = Shop {
        f,
        owner,
        counters: [
            Counter { till, ctx, next: 1 },
            Counter {
                till: second_till,
                ctx: second_ctx,
                next: 1,
            },
        ],
        cash,
        qris,
    };
    for (which, shift) in [(0, 1), (1, 2)] {
        let c = &mut shop.counters[which];
        let open = c.ctx.open(c.next, shift, 0);
        c.next += 1;
        ok(&shop.f.push(&c.till, &[open], 0).await);
    }
    shop
}

impl Shop {
    // Pushes the sale as the next operation of a till and checks that it was applied.
    async fn sell(&mut self, which: usize, payload: Value) {
        let c = &mut self.counters[which];
        let operation = c.ctx.sale(c.next, payload);
        c.next += 1;
        let reply = self.f.push(&c.till, &[operation], 0).await;
        assert_eq!(statuses(&reply), ["applied"], "{}", reply.body);
    }

    // The clean bill `n` of the first outlet, paid in cash on the shift 1: 2 coffees of 44000,
    // 4000 of it tax added on top.
    async fn bill(&mut self, n: u32) {
        let payload = bill(&self.counters[0].ctx, &self.cash, n, 1);
        self.sell(0, payload).await;
    }

    async fn free(&mut self, n: u32, lines: Vec<Value>) {
        let payload = free_sale(&self.counters[0].ctx, n, lines);
        self.sell(0, payload).await;
    }

    // A stocked item with this typed cost and an opening balance of 10.
    async fn tea(&self, cost: Value) {
        let mut tea = item(TEA, "Teh botol");
        tea["isStocked"] = json!(true);
        tea["costAmount"] = cost;
        created(&self.f.post(ITEMS, &self.owner, &tea).await);
        let opening = json!({
            "id": id(9), "itemId": id(TEA), "quantityDelta": "10", "reason": "opening_balance",
            "note": null,
        });
        let path = format!("/outlets/{}/stock-adjustments", id(1));
        created(&self.f.post(&path, &self.owner, &opening).await);
    }

    async fn refund(&self, n: u32, body: &Value) -> Reply {
        self.f.post(&refunds_path(n), &self.owner, body).await
    }

    async fn sale(&self, n: u32) -> Value {
        ok(&self.f.get(&sale_path(n), &self.owner).await).clone()
    }

    async fn shift(&self, n: u32) -> Value {
        ok(&self.f.get(&shift_path(n), &self.owner).await).clone()
    }

    async fn on_hand(&mut self, item: u32) -> String {
        self.f
            .scalar(&format!(
                "select on_hand_milli::text from stock_level
                 where outlet_id = '{}' and item_id = '{}'",
                id(1),
                id(item)
            ))
            .await
    }

    async fn average(&mut self, item: u32) -> String {
        self.f
            .scalar(&format!(
                "select average_cost_e4::text from stock_level
                 where outlet_id = '{}' and item_id = '{}'",
                id(1),
                id(item)
            ))
            .await
    }

    // The stock rows of a refund, one per item in the order of the names: the item, the type, the
    // reason, the change, the wasted quantity and the unit cost.
    async fn rows(&mut self, n: u32) -> String {
        self.f
            .scalar(&format!(
                "select coalesce(string_agg(concat_ws('|', i.name, m.type,
                                    coalesce(m.reason, '-'), m.quantity_delta_milli,
                                    coalesce(m.wasted_quantity_milli::text, '-'),
                                    m.unit_cost_e4),
                                 ';' order by i.name), '')
                 from stock_movement m
                 join item i on i.tenant_id = m.tenant_id and i.id = m.item_id
                 where m.refund_id = '{}'",
                id(8000 + n)
            ))
            .await
    }

    async fn count(&mut self, table: &str) -> i64 {
        self.f.count(table).await
    }

    // What a refund writes, to check that a refused one wrote none of it.
    async fn totals(&mut self) -> [i64; 4] {
        [
            self.count("refund").await,
            self.count("stock_movement").await,
            self.count("cash_movement").await,
            self.count("audit_event").await,
        ]
    }

    async fn ids(&self, query: &str) -> Vec<String> {
        let reply = self.f.get(&format!("{REFUNDS}?{query}"), &self.owner).await;
        column(ok(&reply), "id")
            .into_iter()
            .map(str::to_owned)
            .collect()
    }
}

fn lines_of(result: &Value, key: &str) -> Vec<Value> {
    result["lines"]
        .as_array()
        .unwrap()
        .iter()
        .map(|line| line[key].clone())
        .collect()
}

#[tokio::test]
async fn two_partial_refunds_never_pass_the_line_total() {
    let mut s = shop().await;
    s.bill(1).await;
    let cash = s.cash.clone();
    let line = [(5001, 1, "return_to_stock")];

    let first = s.refund(1, &refund(1, &line, &cash, Some(1))).await;
    let first = created(&first);
    assert_eq!(first["id"], id(8001));
    assert_eq!(first["saleId"], sale_id(1));
    assert_eq!(first["outletId"], id(1));
    assert_eq!(first["reason"], "customer_returned");
    assert_eq!(first["kind"], "cash");
    assert_eq!(first["totalAmount"], 22_000);
    assert_eq!(first["taxAmount"], 2_000);
    assert_eq!(first["staffId"], s.counters[0].ctx.staff);
    assert!(first["staffName"].is_string());
    assert_eq!(first["shiftId"], id(1001));
    assert_eq!(first["deviceId"], Value::Null);
    assert_eq!(first["tenderId"], s.cash);
    assert!(first["tenderName"].is_string());
    assert_eq!(first["lines"][0]["saleLineId"], id(5001));
    assert_eq!(first["lines"][0]["itemName"], "Es kopi susu");
    assert_eq!(first["lines"][0]["quantity"], 1);
    assert_eq!(first["lines"][0]["amount"], 22_000);
    assert_eq!(first["lines"][0]["stockAction"], "return_to_stock");
    assert_eq!(first["lines"][0]["costAmount"], "625.25");

    let sale = s.sale(1).await;
    assert_eq!(sale["status"], "partially_refunded");
    assert_eq!(sale["lines"][0]["refundedQuantity"], 1);
    assert_eq!(sale["lines"][0]["refundedAmount"], 22_000);
    assert_eq!(sale["refunds"].as_array().unwrap().len(), 1);
    assert_eq!(sale["refunds"][0]["id"], id(8001));
    assert_eq!(sale["refunds"][0]["totalAmount"], 22_000);
    let listed = s.f.get(REFUNDS, &s.owner).await;
    for row in [&sale["refunds"][0], &ok(&listed)[0]] {
        assert_eq!(row["staffName"], first["staffName"]);
        assert_eq!(row["tenderId"], s.cash);
        assert_eq!(row["tenderName"], "Tunai");
    }

    let second = s.refund(1, &refund(2, &line, &cash, Some(1))).await;
    assert_eq!(created(&second)["totalAmount"], 22_000);
    let sale = s.sale(1).await;
    assert_eq!(sale["status"], "refunded");
    assert_eq!(sale["lines"][0]["refundedQuantity"], 2);
    assert_eq!(sale["lines"][0]["refundedAmount"], 44_000);
    assert_eq!(
        column(&sale["refunds"], "id"),
        [id(8001), id(8002)],
        "the oldest first"
    );

    // Nothing is left to refund.
    let third = s.refund(1, &refund(3, &line, &cash, Some(1))).await;
    assert_error(&third, StatusCode::CONFLICT, "E-400004", "lines.0.quantity");
    assert_eq!(s.count("refund").await, 2);

    // A till reads the refunds of its sale too.
    let reply = send(
        &s.f.app,
        bearer(Method::GET, &sale_path(1), &s.counters[0].till.access),
    )
    .await;
    assert_eq!(ok(&reply)["refunds"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn a_return_puts_the_goods_back_at_the_cost_of_the_sale_and_moves_the_average() {
    let mut s = shop().await;
    s.bill(1).await;
    assert_eq!(s.on_hand(COFFEE).await, "98000");
    // Goods at a dearer price came in after the sale, so the average is not the cost of the sale.
    let receipt = json!({
        "id": id(2),
        "reference": null,
        "note": null,
        "lines": [{"itemId": id(COFFEE), "quantity": "100", "unitCostAmount": "1000"}],
    });
    let path = format!("/outlets/{}/stock-receipts", id(1));
    created(&s.f.post(&path, &s.owner, &receipt).await);
    assert_eq!(s.average(COFFEE).await, "8145177");

    let cash = s.cash.clone();
    let reply = s
        .refund(
            1,
            &refund(1, &[(5001, 1, "return_to_stock")], &cash, Some(1)),
        )
        .await;
    created(&reply);
    assert_eq!(
        s.rows(1).await,
        "Es kopi susu|refund_return|-|1000|-|6252500"
    );
    assert_eq!(s.on_hand(COFFEE).await, "199000");
    // 198000 at 8145177 and 1000 at the cost of the sale, 6252500.
    assert_eq!(s.average(COFFEE).await, "8135666");

    // The row names its refund, the sale, the line and the staff member, and has the time and
    // the business day of the refund.
    let refs: String =
        s.f.scalar(&format!(
            "select string_agg(distinct concat_ws('|', m.sale_id = '{}', m.sale_line_id = '{}',
                                  m.staff_id = r.staff_id, m.occurred_at = r.created_at,
                                  m.business_date = r.business_date,
                                  m.average_cost_after_e4 = 8135666), ';')
             from stock_movement m
             join refund r on r.tenant_id = m.tenant_id and r.id = m.refund_id
             where m.type = 'refund_return'",
            sale_id(1),
            id(5001)
        ))
        .await;
    assert_eq!(refs, "t|t|t|t|t|t");
}

#[tokio::test]
async fn a_return_below_zero_stock_keeps_the_average() {
    let mut s = shop().await;
    // More than the 100 in stock, then a receipt that leaves the level at -5.
    let line = free_line(5001, 1, COFFEE, 110, None, &[]);
    s.free(1, vec![line]).await;
    let receipt = json!({
        "id": id(2),
        "reference": null,
        "note": null,
        "lines": [{"itemId": id(COFFEE), "quantity": "5", "unitCostAmount": "5000"}],
    });
    let path = format!("/outlets/{}/stock-receipts", id(1));
    created(&s.f.post(&path, &s.owner, &receipt).await);

    let body = refund(1, &[(5001, 1, "return_to_stock")], &s.cash, Some(1));
    created(&s.refund(1, &body).await);
    assert_eq!(s.on_hand(COFFEE).await, "-4000");
    assert_eq!(s.average(COFFEE).await, "50000000");
}

#[tokio::test]
async fn a_return_never_gives_an_item_its_first_average() {
    let mut s = shop().await;
    s.tea(json!("2800")).await;
    s.free(1, vec![free_line(5001, 1, TEA, 2, None, &[])]).await;
    let body = refund(1, &[(5001, 1, "return_to_stock")], &s.cash, Some(1));
    created(&s.refund(1, &body).await);
    assert_eq!(s.on_hand(TEA).await, "9000");
    assert_eq!(s.average(TEA).await, "0");
    // 2800 mixed with 8 at an average of 0 would be 311.1111.
    s.free(2, vec![free_line(5002, 1, TEA, 1, None, &[])]).await;
    assert_eq!(s.sale(2).await["lines"][0]["costAmount"], "2800");
}

#[tokio::test]
async fn a_return_of_goods_with_no_known_cost_keeps_the_average() {
    let mut s = shop().await;
    s.tea(Value::Null).await;
    s.free(1, vec![free_line(5001, 1, TEA, 1, None, &[])]).await;
    assert_eq!(s.sale(1).await["lines"][0]["costAmount"], Value::Null);
    let receipt = json!({
        "id": id(2),
        "reference": null,
        "note": null,
        "lines": [{"itemId": id(TEA), "quantity": "10", "unitCostAmount": "3000"}],
    });
    let path = format!("/outlets/{}/stock-receipts", id(1));
    created(&s.f.post(&path, &s.owner, &receipt).await);
    assert_eq!(s.average(TEA).await, "30000000");

    let body = refund(1, &[(5001, 1, "return_to_stock")], &s.cash, Some(1));
    let reply = s.refund(1, &body).await;
    assert_eq!(created(&reply)["lines"][0]["costAmount"], Value::Null);
    assert_eq!(s.on_hand(TEA).await, "20000");
    assert_eq!(s.average(TEA).await, "30000000");
}

#[tokio::test]
async fn a_return_of_goods_sold_at_a_typed_cost_keeps_the_average() {
    let mut s = shop().await;
    s.tea(json!("28000")).await;
    let ten = |n: u32| vec![free_line(5000 + n, 1, TEA, 10, None, &[])];
    s.free(1, ten(1)).await;
    let receipt = json!({
        "id": id(2),
        "reference": null,
        "note": null,
        "lines": [{"itemId": id(TEA), "quantity": "10", "unitCostAmount": "2800"}],
    });
    let path = format!("/outlets/{}/stock-receipts", id(1));
    created(&s.f.post(&path, &s.owner, &receipt).await);
    s.free(2, ten(2)).await;
    assert_eq!(s.on_hand(TEA).await, "0");

    let body = refund(1, &[(5001, 1, "return_to_stock")], &s.cash, Some(1));
    created(&s.refund(1, &body).await);
    assert_eq!(s.on_hand(TEA).await, "1000");
    assert_eq!(s.average(TEA).await, "28000000");
    s.free(3, vec![free_line(5003, 1, TEA, 1, None, &[])]).await;
    assert_eq!(s.sale(3).await["lines"][0]["costAmount"], "2800");
}

#[tokio::test]
async fn a_waste_refund_writes_the_loss_and_leaves_the_level() {
    let mut s = shop().await;
    s.bill(1).await;
    let cash = s.cash.clone();
    let reply = s
        .refund(1, &refund(1, &[(5001, 1, "waste")], &cash, Some(1)))
        .await;
    let result = created(&reply);
    assert_eq!(result["lines"][0]["stockAction"], "waste");
    assert_eq!(result["lines"][0]["costAmount"], "625.25");
    assert_eq!(s.rows(1).await, "Es kopi susu|waste|refund|0|1000|6252500");
    assert_eq!(s.on_hand(COFFEE).await, "98000");
    assert_eq!(s.average(COFFEE).await, "6252500");
    // The money still goes back.
    assert_eq!(result["totalAmount"], 22_000);
}

#[tokio::test]
async fn a_recipe_returns_each_ingredient_in_proportion_and_a_free_line_pays_back_nothing() {
    let mut s = shop().await;
    // Four lattes with an extra 2 of beans each: 80 of beans and 800 of milk in all.
    let line = free_line(5021, 1, LATTE, 4, Some(LATTE_RECIPE), &[(BEANS, "2")]);
    s.free(21, vec![line]).await;
    assert_eq!(s.on_hand(BEANS).await, "920000");
    assert_eq!(s.on_hand(MILK).await, "200000");

    let cash = s.cash.clone();
    let first = s
        .refund(
            21,
            &refund(1, &[(5021, 1, "return_to_stock")], &cash, Some(1)),
        )
        .await;
    let first = created(&first);
    assert_eq!(first["totalAmount"], 0);
    assert_eq!(first["taxAmount"], 0);
    assert_eq!(lines_of(first, "amount"), [json!(0)]);
    assert_eq!(
        s.rows(1).await,
        "Beans|refund_return|-|20000|-|1000000;Milk|refund_return|-|200000|-|200000"
    );
    let second = s
        .refund(
            21,
            &refund(2, &[(5021, 3, "return_to_stock")], &cash, Some(1)),
        )
        .await;
    created(&second);
    assert_eq!(
        s.rows(2).await,
        "Beans|refund_return|-|60000|-|1000000;Milk|refund_return|-|600000|-|200000"
    );
    assert_eq!(s.on_hand(BEANS).await, "1000000");
    assert_eq!(s.on_hand(MILK).await, "1000000");
    assert_eq!(s.sale(21).await["status"], "refunded");

    // Cash of 0 leaves no movement and does not touch the shift.
    assert_eq!(s.count("cash_movement").await, 0);
    assert_eq!(s.shift(1).await["cashBreakdown"]["cashRefunds"], 0);
}

#[tokio::test]
async fn an_item_that_moved_no_stock_writes_no_row_and_has_no_cost() {
    let mut s = shop().await;
    // Bread is not stocked, and the coffee is.
    s.free(
        22,
        vec![
            free_line(5101, 1, BREAD, 1, None, &[]),
            free_line(5102, 2, COFFEE, 1, None, &[]),
        ],
    )
    .await;
    let cash = s.cash.clone();
    let reply = s
        .refund(
            22,
            &refund(
                1,
                &[(5102, 1, "return_to_stock"), (5101, 1, "return_to_stock")],
                &cash,
                Some(1),
            ),
        )
        .await;
    let result = created(&reply);
    // The lines come in the order of the receipt, whatever the order of the body.
    assert_eq!(lines_of(result, "saleLineId"), [id(5101), id(5102)]);
    assert_eq!(
        lines_of(result, "costAmount"),
        [Value::Null, json!("625.25")]
    );
    assert_eq!(
        s.rows(1).await,
        "Es kopi susu|refund_return|-|1000|-|6252500"
    );
    assert_eq!(s.sale(22).await["status"], "refunded");
}

#[tokio::test]
async fn a_refund_of_an_item_that_is_not_stocked_gives_its_cost_back() {
    let mut s = shop().await;
    s.f.type_cost(&s.owner, BREAD, "2800").await;
    s.free(1, vec![free_line(5001, 1, BREAD, 3, None, &[])])
        .await;
    let cash = s.cash.clone();
    for (n, quantity, action, cost) in [(1, 1, "return_to_stock", "2800"), (2, 2, "waste", "5600")]
    {
        let body = refund(n, &[(5001, quantity, action)], &cash, Some(1));
        let reply = s.refund(1, &body).await;
        assert_eq!(created(&reply)["lines"][0]["costAmount"], cost);
        assert_eq!(s.rows(n).await, "");
    }
}

#[tokio::test]
async fn the_refunds_of_a_line_add_up_to_a_cost_that_does_not_divide() {
    let mut s = shop().await;
    s.f.type_cost(&s.owner, BREAD, "0").await;
    // 0.003 of a coffee at 625.25 is 1.87575.
    let option = [(COFFEE, "0.001")];
    s.free(1, vec![free_line(5001, 1, BREAD, 3, None, &option)])
        .await;
    assert_eq!(s.sale(1).await["lines"][0]["costAmount"], "1.8758");
    let cash = s.cash.clone();
    for (n, cost) in [(1, "0.6253"), (2, "0.6252"), (3, "0.6253")] {
        let body = refund(n, &[(5001, 1, "waste")], &cash, Some(1));
        let reply = s.refund(1, &body).await;
        assert_eq!(created(&reply)["lines"][0]["costAmount"], cost);
    }
}

#[tokio::test]
async fn two_refunds_of_the_last_unit_at_once_give_one_refund_and_one_refusal() {
    let mut s = shop().await;
    s.bill(1).await;
    let cash = s.cash.clone();
    let line = [(5001, 2, "return_to_stock")];
    let mut held =
        s.f.hold(&format!(
            "select 1 from sale where id = '{}' for update",
            sale_id(1)
        ))
        .await;
    let path = refunds_path(1);
    let (first, second) = (
        refund(1, &line, &cash, Some(1)),
        refund(2, &line, &cash, Some(1)),
    );
    let (a, b, ()) = tokio::join!(
        s.f.post(&path, &s.owner, &first),
        s.f.post(&path, &s.owner, &second),
        commit_later(&mut held),
    );
    let mut statuses = [a.status, b.status];
    statuses.sort();
    assert_eq!(statuses, [StatusCode::CREATED, StatusCode::CONFLICT]);
    let refused = if a.status == StatusCode::CONFLICT {
        &a
    } else {
        &b
    };
    assert_error(
        refused,
        StatusCode::CONFLICT,
        "E-400004",
        "lines.0.quantity",
    );
    assert_eq!(s.count("refund").await, 1);
    assert_eq!(s.on_hand(COFFEE).await, "100000");
}

// `holder` keeps the sale until the refund and then `other`, which has the stock of the outlet,
// wait for it. So the cycle is closed when the refund gets the sale and asks for the stock, however
// slow this test runs. PostgreSQL stops the side that looks for a cycle first, after a second, and
// `other` looks after 10 seconds.
#[tokio::test]
async fn a_refund_that_is_stopped_by_a_deadlock_can_be_sent_again() {
    let (logs, _default) = capture_logs();
    let mut s = shop().await;
    s.bill(1).await;
    let body = refund(1, &[(5001, 1, "return_to_stock")], &s.cash, Some(1));
    let before = s.totals().await;
    let sale = format!("select 1 from sale where id = '{}' for update", sale_id(1));
    let mut holder = s.f.hold(&sale).await;
    let mut other = s.f.hold("set local deadlock_timeout = '10s'").await;
    run(&mut other, &outlet_lock()).await;
    let take_the_sale = async {
        let mut watch = s.f.db.connect("postgres").await;
        until_waiting(&mut watch, 1).await;
        run(&mut other, &sale).await;
        run(&mut other, "commit").await;
    };
    let (stopped, (), ()) = tokio::join!(
        s.refund(1, &body),
        take_the_sale,
        commit_once_waiting(&s.f, &mut holder, 2),
    );
    assert_error(
        &stopped,
        StatusCode::SERVICE_UNAVAILABLE,
        "E-100004",
        "_root",
    );
    // An `ERROR` sends an alert, and the client has done what is needed by sending it again.
    assert!(!logs.text().contains(r#""level":"ERROR""#));
    assert_eq!(s.totals().await, before);
    created(&s.refund(1, &body).await);
}

#[tokio::test]
async fn twins_with_one_id_give_one_refund_and_one_repeat() {
    let mut s = shop().await;
    s.bill(1).await;
    let cash = s.cash.clone();
    let body = refund(1, &[(5001, 1, "return_to_stock")], &cash, Some(1));
    let mut held =
        s.f.hold(&format!(
            "select 1 from sale where id = '{}' for update",
            sale_id(1)
        ))
        .await;
    let path = refunds_path(1);
    let (a, b, ()) = tokio::join!(
        s.f.post(&path, &s.owner, &body),
        s.f.post(&path, &s.owner, &body),
        commit_later(&mut held),
    );
    let mut statuses = [a.status, b.status];
    statuses.sort();
    assert_eq!(statuses, [StatusCode::OK, StatusCode::CREATED]);
    assert_eq!(a.body["result"], b.body["result"]);
    assert_eq!(s.count("refund").await, 1);
    assert_eq!(s.count("cash_movement").await, 1);
    assert_eq!(s.f.audit_entries("refund.create").await, 1);
    assert_eq!(s.on_hand(COFFEE).await, "99000");
}

#[tokio::test]
async fn a_repeat_changes_nothing_and_the_same_id_with_other_values_is_refused() {
    let mut s = shop().await;
    s.bill(1).await;
    s.bill(2).await;
    let cash = s.cash.clone();
    let body = refund(1, &[(5001, 1, "return_to_stock")], &cash, Some(1));
    let first = s.refund(1, &body).await;
    let first = created(&first).clone();
    let counts = [
        s.count("refund").await,
        s.count("refund_line").await,
        s.count("cash_movement").await,
        s.count("stock_movement").await,
    ];

    let again = s.refund(1, &body).await;
    assert_eq!(ok(&again), &first);
    assert_eq!(
        [
            s.count("refund").await,
            s.count("refund_line").await,
            s.count("cash_movement").await,
            s.count("stock_movement").await,
        ],
        counts
    );
    assert_eq!(s.f.audit_entries("refund.create").await, 1);
    assert_eq!(s.shift(1).await["cashBreakdown"]["cashRefunds"], 22_000);

    // Other values, or another sale, with the id of a refund.
    let other = refund(1, &[(5001, 2, "return_to_stock")], &cash, Some(1));
    id_conflict(&s.refund(1, &other).await);
    let reason = changed_reason(&body);
    id_conflict(&s.refund(1, &reason).await);
    let elsewhere = refund(1, &[(5002, 1, "return_to_stock")], &cash, Some(1));
    id_conflict(&s.refund(2, &elsewhere).await);
    assert_eq!(s.count("refund").await, 1);
}

#[tokio::test]
async fn the_order_of_the_lines_of_the_body_is_not_another_refund() {
    let mut s = shop().await;
    s.free(
        22,
        vec![
            free_line(5101, 1, BREAD, 1, None, &[]),
            free_line(5102, 2, COFFEE, 1, None, &[]),
        ],
    )
    .await;
    let cash = s.cash.clone();
    let lines = [(5101, 1, "waste"), (5102, 1, "return_to_stock")];
    let body = refund(1, &lines, &cash, Some(1));
    let first = s.refund(22, &body).await;
    let first = created(&first).clone();
    let mut reversed = body.clone();
    reversed["lines"].as_array_mut().unwrap().reverse();
    let again = s.refund(22, &reversed).await;
    assert_eq!(ok(&again), &first);
    assert_eq!(s.count("refund").await, 1);
}

fn changed_reason(body: &Value) -> Value {
    let mut body = body.clone();
    body["reason"] = json!("wrong_item");
    body
}

#[tokio::test]
async fn a_cash_refund_takes_the_cash_out_of_the_shift() {
    let mut s = shop().await;
    s.bill(1).await;
    s.bill(2).await;
    let (cash, qris) = (s.cash.clone(), s.qris.clone());
    assert_eq!(s.shift(1).await["shift"]["expectedCash"], 88_000);

    let reply = s
        .refund(
            1,
            &refund(1, &[(5001, 1, "return_to_stock")], &cash, Some(1)),
        )
        .await;
    created(&reply);
    let detail = s.shift(1).await;
    assert_eq!(detail["shift"]["expectedCash"], 66_000);
    assert_eq!(detail["cashBreakdown"]["cashRefunds"], 22_000);
    let movements =
        s.f.get(&format!("{}/cash-movements", shift_path(1)), &s.owner)
            .await;
    assert_eq!(column(ok(&movements), "kind"), ["cash_refund"]);
    assert_eq!(ok(&movements)[0]["amount"], 22_000);
    let movement: String =
        s.f.scalar(
            "select concat_ws('|', created_by = (select staff_id from refund), note is null)
             from cash_movement where kind = 'cash_refund'",
        )
        .await;
    assert_eq!(movement, "t|t");

    // The audit entry names the movement and holds no cost.
    let (before, after) = s.f.audit_values("refund.create").await;
    assert_eq!(before, None);
    let after = after.unwrap();
    assert_eq!(after["totalAmount"], 22_000);
    assert_eq!(after["shiftId"], id(1001));
    assert_eq!(after["lines"][0]["amount"], 22_000);
    assert_eq!(after["cashMovementId"], id(8001));
    assert_eq!(after["flags"], json!([]));
    assert!(!after.to_string().contains("cost"), "{after}");

    // Cash with no shift writes nothing.
    let before = s.count("refund").await;
    let no_shift = refund(2, &[(5002, 1, "return_to_stock")], &cash, None);
    assert_error(
        &s.refund(2, &no_shift).await,
        StatusCode::BAD_REQUEST,
        "E-400006",
        "shiftId",
    );

    // The shift must be an open one of the outlet of the sale: one of another outlet, one that is
    // closed, and one that is not there.
    let counter = &mut s.counters[0];
    let operations = [
        counter.ctx.open(counter.next, 3, 0),
        counter.ctx.close(counter.next + 1, 3, 0),
    ];
    counter.next += 2;
    ok(&s.f.push(&s.counters[0].till, &operations, 0).await);
    for shift in [2, 3, 99] {
        let body = refund(2, &[(5002, 1, "return_to_stock")], &cash, Some(shift));
        assert_error(
            &s.refund(2, &body).await,
            StatusCode::CONFLICT,
            "E-400007",
            "shiftId",
        );
    }
    // A tender that is not cash needs no shift, and with one it changes no cash.
    accept_tender(&mut s.f, &s.qris).await;
    let body = refund(2, &[(5002, 1, "return_to_stock")], &qris, Some(1));
    let reply = s.refund(2, &body).await;
    assert_eq!(created(&reply)["shiftId"], id(1001));
    assert_eq!(created(&reply)["kind"], "edc_qris");
    let body = refund(3, &[(5002, 1, "return_to_stock")], &qris, None);
    let reply = s.refund(2, &body).await;
    assert_eq!(created(&reply)["shiftId"], Value::Null);
    assert_eq!(s.count("refund").await, before + 2);
    assert_eq!(s.count("cash_movement").await, 1);
    assert_eq!(s.shift(1).await["shift"]["expectedCash"], 66_000);
    // A shift with no cash refund reads 0 for them.
    assert_eq!(s.shift(2).await["cashBreakdown"]["cashRefunds"], 0);
}

#[tokio::test]
async fn a_cash_refund_never_takes_the_id_of_another_movement() {
    let mut s = shop().await;
    s.bill(1).await;
    let counter = &mut s.counters[0];
    let pay_in = counter
        .ctx
        .movement(counter.next, 1, "pay_in", 22_000, "Change");
    let mut body = refund(1, &[(5001, 1, "return_to_stock")], &s.cash, Some(1));
    body["id"] = pay_in["cashMovementCreate"]["movementId"].clone();
    ok(&s.f.push(&s.counters[0].till, &[pay_in], 0).await);
    id_conflict(&s.refund(1, &body).await);
    assert_eq!(s.count("refund").await, 0);
    assert_eq!(s.sale(1).await["status"], "paid");
}

#[tokio::test]
async fn the_tender_is_one_the_outlet_accepts() {
    let mut s = shop().await;
    s.bill(1).await;
    let qris = s.qris.clone();
    let body = refund(1, &[(5001, 1, "return_to_stock")], &qris, None);

    // Not accepted at the outlet, not there, and then accepted.
    for tender in [qris.clone(), id(9990)] {
        let body = refund(1, &[(5001, 1, "return_to_stock")], &tender, None);
        assert_error(
            &s.refund(1, &body).await,
            StatusCode::BAD_REQUEST,
            "E-400005",
            "tenderId",
        );
    }
    accept_tender(&mut s.f, &s.qris).await;
    let mut with_reference = body.clone();
    with_reference["referenceNumber"] = json!("TRF-20261221-0042");
    with_reference["note"] = json!("Wrong size");
    with_reference["reason"] = json!("other");
    let reply = s.refund(1, &with_reference).await;
    let result = created(&reply);
    assert_eq!(result["kind"], "edc_qris");
    assert_eq!(result["tenderName"], "QRIS");
    assert_eq!(result["referenceNumber"], "TRF-20261221-0042");
    assert_eq!(result["note"], "Wrong size");
    assert_eq!(result["reason"], "other");

    // A tender that is off is refused as one that is not there.
    s.f.run("update tender set is_active = false where kind = 'edc_qris'")
        .await;
    let mut next = body.clone();
    next["id"] = json!(id(8002));
    assert_error(
        &s.refund(1, &next).await,
        StatusCode::BAD_REQUEST,
        "E-400005",
        "tenderId",
    );
}

#[tokio::test]
async fn a_refund_that_breaks_a_rule_writes_nothing() {
    let mut s = shop().await;
    s.bill(1).await;
    let cash = s.cash.clone();
    let line = (5001, 1, "return_to_stock");
    let before = s.totals().await;

    // The shape of the body, in the order of its fields.
    let mut body = refund(1, &[line], &cash, Some(1));
    body["id"] = json!("not-a-uuid");
    bad_body(&s.refund(1, &body).await, "id");
    let mut body = refund(1, &[line], &cash, Some(1));
    body["lines"] = json!([]);
    bad_body(&s.refund(1, &body).await, "lines");
    let mut body = refund(1, &[line], &cash, Some(1));
    body["lines"][0]["quantity"] = json!(0);
    bad_body(&s.refund(1, &body).await, "lines.0.quantity");
    let mut body = refund(1, &[line], &cash, Some(1));
    body["lines"][0]["saleLineId"] = json!("x");
    bad_body(&s.refund(1, &body).await, "lines.0.saleLineId");
    let mut body = refund(1, &[line], &cash, Some(1));
    body["note"] = json!("x".repeat(501));
    bad_body(&s.refund(1, &body).await, "note");
    let mut body = refund(1, &[line], &cash, Some(1));
    body["referenceNumber"] = json!("");
    bad_body(&s.refund(1, &body).await, "referenceNumber");
    let mut body = refund(1, &[line], &cash, Some(1));
    body["shiftId"] = json!("x");
    bad_body(&s.refund(1, &body).await, "shiftId");

    // The reason `other` needs a note.
    let mut body = refund(1, &[line], &cash, Some(1));
    body["reason"] = json!("other");
    assert_error(
        &s.refund(1, &body).await,
        StatusCode::BAD_REQUEST,
        "E-400008",
        "note",
    );

    // A line that is not on the sale, and a line named twice.
    let body = refund(1, &[(5999, 1, "waste")], &cash, Some(1));
    assert_error(
        &s.refund(1, &body).await,
        StatusCode::BAD_REQUEST,
        "E-400003",
        "lines.0.saleLineId",
    );
    let body = refund(1, &[line, line], &cash, Some(1));
    assert_error(
        &s.refund(1, &body).await,
        StatusCode::BAD_REQUEST,
        "E-400003",
        "lines.1.saleLineId",
    );
    // More than was sold.
    let body = refund(1, &[(5001, 3, "waste")], &cash, Some(1));
    assert_error(
        &s.refund(1, &body).await,
        StatusCode::CONFLICT,
        "E-400004",
        "lines.0.quantity",
    );

    // A sale that is not there, and an id that is not an id.
    let body = refund(1, &[line], &cash, Some(1));
    not_found_sale(&s.refund(9, &body).await);
    invalid_query(&s.f.post("/sales/not-a-uuid/refunds", &s.owner, &body).await);
    assert_eq!(s.totals().await, before);
    assert_eq!(s.sale(1).await["status"], "paid");
}

#[tokio::test]
async fn a_user_needs_the_permission_and_a_lapsed_tenant_cannot_refund() {
    let mut s = shop().await;
    s.bill(1).await;
    let cash = s.cash.clone();
    let body = refund(1, &[(5001, 1, "return_to_stock")], &cash, Some(1));

    // A role with neither `sales.refund` nor `sales.view`. The permission is checked before the sale
    // is looked up.
    s.f.run("update role set permissions = '{sales.sell}' where name = 'Cashier'")
        .await;
    let cashier = s.f.add_staff(CASHIER_EMAIL, "Cashier", &[]).await;
    denied(&s.f.post(&refunds_path(1), &cashier, &body).await);
    denied(&s.f.post(&refunds_path(9), &cashier, &body).await);
    denied(&s.f.get(REFUNDS, &cashier).await);
    denied(&s.f.get(&refund_path(1), &cashier).await);

    // A token that is neither a session nor a device is not signed in.
    let reply = send(
        &s.f.app,
        bearer(Method::POST, &refunds_path(1), &"0".repeat(64)),
    )
    .await;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED, "{}", reply.body);

    created(&s.refund(1, &body).await);
    s.f.run("update subscription set trial_ends_at = now() - interval '8 days'")
        .await;
    let next = refund(2, &[(5001, 1, "return_to_stock")], &cash, Some(1));
    assert_error(
        &s.refund(1, &next).await,
        StatusCode::FORBIDDEN,
        "E-100010",
        "_root",
    );
    // A repeat is not a write either, and the reads work.
    assert_error(
        &s.refund(1, &body).await,
        StatusCode::FORBIDDEN,
        "E-100010",
        "_root",
    );
    ok(&s.f.get(&refund_path(1), &s.owner).await);
    ok(&s.f.get(REFUNDS, &s.owner).await);
}

#[tokio::test]
async fn a_user_reaches_only_the_refunds_of_the_outlets_the_user_works_in() {
    let mut s = shop().await;
    s.bill(1).await;
    let second = bill(&s.counters[1].ctx, &s.cash, 2, 2);
    s.sell(1, second).await;
    let cash = s.cash.clone();
    created(
        &s.refund(
            1,
            &refund(1, &[(5001, 1, "return_to_stock")], &cash, Some(1)),
        )
        .await,
    );
    created(
        &s.refund(
            2,
            &refund(2, &[(5002, 1, "return_to_stock")], &cash, Some(2)),
        )
        .await,
    );
    let manager =
        s.f.add_staff(MANAGER_EMAIL, "Manager", &[id(1).as_str()])
            .await;

    let f = &s.f;
    assert_eq!(
        column(ok(&f.get(REFUNDS, &manager).await), "id"),
        [id(8001)]
    );
    assert_eq!(
        column(ok(&f.get(REFUNDS, &s.owner).await), "id"),
        [id(8002), id(8001)]
    );
    ok(&f.get(&refund_path(1), &manager).await);
    not_found_refund(&f.get(&refund_path(2), &manager).await);
    not_found_refund(&f.get(&refund_path(9), &manager).await);
    for outlet in [id(2), id(99)] {
        out_of_scope(
            &f.get(&format!("{REFUNDS}?outletId={outlet}"), &manager)
                .await,
        );
    }
    // The sale of the other outlet is not found, as one that is not there is.
    let body = refund(3, &[(5002, 1, "return_to_stock")], &cash, Some(2));
    not_found_sale(&f.post(&refunds_path(2), &manager, &body).await);
    // The same outlet is fine, and the sale of another outlet reads as 404 to the manager.
    not_found_sale(&f.get(&sale_path(2), &manager).await);
}

#[tokio::test]
async fn a_cost_shows_only_to_a_user_with_the_cost_permission() {
    let mut s = shop().await;
    s.bill(1).await;
    let cash = s.cash.clone();
    created(
        &s.refund(
            1,
            &refund(1, &[(5001, 1, "return_to_stock")], &cash, Some(1)),
        )
        .await,
    );
    s.f.take_from_managers("costs.view").await;
    let manager = s.f.add_staff(MANAGER_EMAIL, "Manager", &[]).await;
    let f = &s.f;
    assert_eq!(
        ok(&f.get(&refund_path(1), &s.owner).await)["lines"][0]["costAmount"],
        "625.25"
    );
    assert_eq!(
        ok(&f.get(&refund_path(1), &manager).await)["lines"][0]["costAmount"],
        Value::Null
    );
    // The manager has `sales.refund` but not `costs.view`, so the answer of a refund hides it too.
    let body = refund(2, &[(5001, 1, "waste")], &cash, Some(1));
    let reply = f.post(&refunds_path(1), &manager, &body).await;
    assert_eq!(created(&reply)["lines"][0]["costAmount"], Value::Null);
}

#[tokio::test]
async fn a_refund_of_an_archived_outlet_is_made() {
    let mut s = shop().await;
    s.bill(1).await;
    accept_tender(&mut s.f, &s.qris).await;
    let qris = s.qris.clone();
    s.f.run(&format!(
        "update outlet set archived_at = now() where id = '{}'",
        id(1)
    ))
    .await;
    let reply = s
        .refund(1, &refund(1, &[(5001, 2, "return_to_stock")], &qris, None))
        .await;
    assert_eq!(created(&reply)["totalAmount"], 44_000);
    assert_eq!(created(&reply)["taxAmount"], 4_000);
    assert_eq!(s.sale(1).await["status"], "refunded");
}

#[tokio::test]
async fn refunds_are_listed_with_filters_and_a_cursor_that_survives_equal_times() {
    let mut s = shop().await;
    s.bill(1).await;
    s.bill(2).await;
    let second = bill(&s.counters[1].ctx, &s.cash, 3, 2);
    s.sell(1, second).await;
    accept_tender(&mut s.f, &s.qris).await;
    let (cash, qris) = (s.cash.clone(), s.qris.clone());
    let body = |n, line, quantity, tender: &str, shift, reason: &str| {
        let mut body = refund(n, &[(line, quantity, "return_to_stock")], tender, shift);
        body["reason"] = json!(reason);
        body
    };
    for (sale, request) in [
        (1, body(1, 5001, 1, &cash, Some(1), "customer_returned")),
        (1, body(2, 5001, 1, &qris, None, "wrong_item")),
        (2, body(3, 5002, 2, &cash, Some(1), "quality_issue")),
        (3, body(4, 5003, 1, &cash, Some(2), "cashier_error")),
    ] {
        created(&s.refund(sale, &request).await);
    }
    // Equal times, and business days to filter by.
    s.f.run(
        "update refund set created_at = '2026-12-20T09:00:00Z', business_date = date '2026-12-20'",
    )
    .await;
    s.f.run(&format!(
        "update refund set business_date = date '2026-12-19' where id = '{}'",
        id(8001)
    ))
    .await;

    let newest = [id(8004), id(8003), id(8002), id(8001)];
    assert_eq!(s.ids("").await, newest);
    assert_eq!(s.ids("sort=-createdAt").await, newest);
    assert_eq!(
        s.ids("sort=createdAt").await,
        [id(8001), id(8002), id(8003), id(8004)]
    );
    assert_eq!(
        s.ids(&format!("outletId={}", id(1))).await,
        [id(8003), id(8002), id(8001)]
    );
    assert_eq!(
        s.ids(&format!("saleId={}", sale_id(1))).await,
        [id(8002), id(8001)]
    );
    assert_eq!(s.ids(&format!("shiftId={}", id(1002))).await, [id(8004)]);
    let staff = s.counters[0].ctx.staff.clone();
    assert_eq!(s.ids(&format!("staffId={staff}")).await.len(), 4);
    assert_eq!(s.ids("tenderKind=edc_qris").await, [id(8002)]);
    assert_eq!(
        s.ids("tenderKind=cash").await,
        [id(8004), id(8003), id(8001)]
    );
    assert_eq!(s.ids("reason=quality_issue").await, [id(8003)]);
    assert_eq!(
        s.ids("businessDateFrom=2026-12-20").await,
        [id(8004), id(8003), id(8002)]
    );
    assert_eq!(s.ids("businessDateTo=2026-12-19").await, [id(8001)]);
    assert_eq!(
        s.ids("businessDateFrom=2026-12-19&businessDateTo=2026-12-19")
            .await,
        [id(8001)]
    );
    assert!(s.ids("businessDateFrom=2026-12-21").await.is_empty());
    for (query, field) in [
        ("sort=total", "sort"),
        ("reason=nope", "_root"),
        ("tenderKind=nope", "_root"),
        (
            "businessDateFrom=2026-12-21&businessDateTo=2026-12-19",
            "businessDateFrom",
        ),
        ("businessDateFrom=2026-02-30", "businessDateFrom"),
        ("businessDateTo=2026-02-30", "businessDateTo"),
        ("outletId=x", "outletId"),
    ] {
        query_refused(
            &s.f.get(&format!("{REFUNDS}?{query}"), &s.owner).await,
            field,
        );
    }

    // One row at a time, following each `nextCursor`, in both directions.
    for (sort, expected) in [
        ("-createdAt", newest.to_vec()),
        ("createdAt", vec![id(8001), id(8002), id(8003), id(8004)]),
    ] {
        let mut found = Vec::new();
        let mut cursor: Option<String> = None;
        loop {
            let mut path = format!("{REFUNDS}?sort={sort}&limit=1");
            if let Some(cursor) = &cursor {
                path = format!("{path}&cursor={cursor}");
            }
            let reply = s.f.get(&path, &s.owner).await;
            found.extend(column(ok(&reply), "id").into_iter().map(str::to_owned));
            match reply.body["meta"]["hasMore"].as_bool() {
                Some(true) => {
                    cursor = Some(
                        reply.body["meta"]["nextCursor"]
                            .as_str()
                            .unwrap()
                            .to_owned(),
                    );
                }
                _ => {
                    assert_eq!(reply.body["meta"]["nextCursor"], Value::Null);
                    break;
                }
            }
        }
        assert_eq!(found, expected, "{sort}");
    }
}

#[tokio::test]
async fn an_inclusive_sale_gives_back_the_tax_that_its_prices_held() {
    let mut s = shop().await;
    // Two coffees of 44000 less 4000 of discount, 40000 with the tax inside: 10 percent of the
    // 40000 is 3636, and the base is the rest.
    let payload = changed(
        bill(&s.counters[0].ctx, &s.cash, 1, 1),
        &[
            ("/isTaxInclusive", json!(true)),
            ("/taxes/0/baseAmount", json!(36_364)),
            ("/taxes/0/amount", json!(3_636)),
            ("/taxAmount", json!(3_636)),
            ("/totalAmount", json!(40_000)),
            ("/lines/0/netAmount", json!(40_000)),
            ("/lines/0/totalAmount", json!(40_000)),
            ("/tenders/0/amount", json!(40_000)),
            ("/changeAmount", json!(10_000)),
        ],
    );
    s.sell(0, payload).await;
    let cash = s.cash.clone();
    let line = [(5001, 1, "return_to_stock")];
    let first = s.refund(1, &refund(1, &line, &cash, Some(1))).await;
    let first = created(&first);
    assert_eq!(first["totalAmount"], 20_000);
    assert_eq!(first["taxAmount"], 1_818);
    let second = s.refund(1, &refund(2, &line, &cash, Some(1))).await;
    let second = created(&second);
    assert_eq!(second["totalAmount"], 20_000);
    // Together they take out all the tax of the line, and no more.
    assert_eq!(second["taxAmount"], 1_818);
    let tax: i64 =
        s.f.scalar("select sum(tax_amount)::bigint from refund")
            .await;
    assert_eq!(tax, 3_636);
}

#[tokio::test]
async fn a_flagged_sale_refunds_what_its_lines_allow() {
    let mut s = shop().await;
    // A line of 0 units, and a line that was charged less than nothing: the sale is flagged and
    // kept as the till sent it.
    let empty = {
        let mut line = free_line(5201, 1, BREAD, 1, None, &[]);
        line["quantity"] = json!(0);
        line
    };
    let negative = {
        let mut line = free_line(5202, 2, BREAD, 1, None, &[]);
        line["netAmount"] = json!(-500);
        line["totalAmount"] = json!(-500);
        line
    };
    s.free(23, vec![empty, negative]).await;
    let cash = s.cash.clone();

    // A line of 0 units has nothing to refund.
    let body = refund(1, &[(5201, 1, "waste")], &cash, Some(1));
    assert_error(
        &s.refund(23, &body).await,
        StatusCode::CONFLICT,
        "E-400004",
        "lines.0.quantity",
    );
    // A negative total pays back nothing, and the unit still goes back.
    let body = refund(2, &[(5202, 1, "waste")], &cash, Some(1));
    let reply = s.refund(23, &body).await;
    let result = created(&reply);
    assert_eq!(result["totalAmount"], 0);
    assert_eq!(result["taxAmount"], 0);
    assert_eq!(lines_of(result, "amount"), [json!(0)]);
    let sale = s.sale(23).await;
    assert_eq!(sale["lines"][1]["refundedQuantity"], 1);
    assert_eq!(sale["lines"][1]["refundedAmount"], 0);
}
