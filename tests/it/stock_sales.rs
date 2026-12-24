// The stock a paid sale takes out when a till pushes it: the movements of a recipe and of a plain
// item, the cost of each line, and the cases that never refuse a sale (`docs/contract/stock.md`,
// "Sale deduction at payment"). Every sale of these tests is free, so its amounts add up with no
// price, and a flag on it comes from stock alone.

use serde_json::{Value, json};

use crate::common::{
    Reply, SignedIn,
    device::{KEY_B, Till, revoke_path},
    fixture::{Fixture, ITEMS, commit_later, created, id, ingredient, item, ok},
    sync::{
        Ctx, error, flags, free_line as line, free_sale, pushed_refund, results, statuses,
        till_shop,
    },
};

const LATTE: u32 = 3001;
const BREAD: u32 = 3002;
const CAKE: u32 = 3003;
const PLAIN: u32 = 3004;
const BEANS: u32 = 3101;
const MILK: u32 = 3102;
const SUGAR: u32 = 3103;
const ICE: u32 = 3104;
// An item whose recipe has 100 ingredients, so each line of it writes 100 movements.
const BIG: u32 = 3005;
const BIG_RECIPE: u32 = 3302;
const BIG_INGREDIENTS: u32 = 3500;
// The recipe of the latte: 18 of beans, 200 of milk and 5 of sugar.
const LATTE_RECIPE: u32 = 3301;

struct Shop {
    f: Fixture,
    owner: SignedIn,
    till: Till,
    ctx: Ctx,
    // The sequence of the next operation of the till.
    next: i64,
}

// A free sale of the shop: no price, no tax and no payment, so the amounts add up whatever the
// lines hold.
fn sale(shop: &Shop, n: u32, lines: Vec<Value>) -> Value {
    free_sale(&shop.ctx, n, lines)
}

// The one line of a sale, number `n`.
fn single(
    n: u32,
    item: u32,
    quantity: i64,
    version: Option<u32>,
    deltas: &[(u32, &str)],
) -> Vec<Value> {
    vec![line(5000 + n, 1, item, quantity, version, deltas)]
}

async fn shop() -> Shop {
    let (f, owner, till, ctx) = till_shop(&["Kedai 1"]).await;
    for (number, name, stocked, is_ingredient) in [
        (LATTE, "Latte", false, false),
        (BREAD, "Bread", true, false),
        (CAKE, "Cake", false, false),
        (PLAIN, "Plain", true, false),
        (BEANS, "Beans", true, true),
        (MILK, "Milk", true, true),
        (SUGAR, "Sugar", true, true),
        (ICE, "Ice", false, true),
    ] {
        let mut body = if is_ingredient {
            ingredient(number, name)
        } else {
            item(number, name)
        };
        body["isStocked"] = json!(stocked);
        created(&f.post(ITEMS, &owner, &body).await);
    }
    let recipe = json!({"id": id(LATTE_RECIPE), "lines": [
        {"ingredientId": id(BEANS), "quantity": "18"},
        {"ingredientId": id(MILK), "quantity": "200"},
        {"ingredientId": id(SUGAR), "quantity": "5"},
    ]});
    let path = format!("{ITEMS}/{}/recipe-versions", id(LATTE));
    created(&f.post(&path, &owner, &recipe).await);
    let mut shop = Shop {
        f,
        owner,
        till,
        ctx,
        next: 1,
    };
    shop.receive(
        1,
        &[
            (BEANS, "1000", "100"),
            (MILK, "1000", "20"),
            (SUGAR, "1000", "10"),
        ],
    )
    .await;
    let open = shop.ctx.open(1, 1, 0);
    shop.next = 2;
    ok(&shop.f.push(&shop.till, &[open], 0).await);
    shop
}

impl Shop {
    // Goods in, which sets the quantity on hand and the average cost.
    async fn receive(&self, number: u32, lines: &[(u32, &str, &str)]) {
        let body = json!({
            "id": id(number),
            "reference": null,
            "note": null,
            "lines": lines
                .iter()
                .map(|(item, quantity, cost)| json!({
                    "itemId": id(*item),
                    "quantity": quantity,
                    "unitCostAmount": cost,
                }))
                .collect::<Vec<_>>(),
        });
        let path = format!("/outlets/{}/stock-receipts", id(1));
        created(&self.f.post(&path, &self.owner, &body).await);
    }

    // Pushes the sales in one batch, each as the next operation of the till.
    async fn sell(&mut self, sales: Vec<Value>) -> Reply {
        let operations: Vec<Value> = sales
            .into_iter()
            .map(|payload| {
                self.next += 1;
                self.ctx.sale(self.next - 1, payload)
            })
            .collect();
        self.f.push(&self.till, &operations, 0).await
    }

    // The sale movements as text, one per movement in the order they were written: the item, the
    // change, the unit cost and whether the shelf was negative after it.
    async fn movements(&mut self) -> String {
        self.f
            .scalar(
                "select coalesce(string_agg(concat_ws('|', i.name, m.quantity_delta_milli,
                                                      m.unit_cost_e4, m.is_negative_after::text),
                                            ';' order by m.id), '')
                 from stock_movement m join item i on i.tenant_id = m.tenant_id and i.id = m.item_id
                 where m.type = 'sale'",
            )
            .await
    }

    async fn on_hand(&mut self, item: u32) -> String {
        self.f
            .scalar(&format!(
                "select coalesce((select on_hand_milli::text from stock_level
                                  where item_id = '{}'), 'none')",
                id(item)
            ))
            .await
    }

    async fn average(&mut self, item: u32) -> i64 {
        self.f
            .scalar(&format!(
                "select average_cost_e4 from stock_level where item_id = '{}'",
                id(item)
            ))
            .await
    }

    async fn cost(&mut self, line_id: u32) -> String {
        self.f
            .scalar(&format!(
                "select coalesce(cost_e4::text, 'null') from sale_line where id = '{}'",
                id(line_id)
            ))
            .await
    }

    // Sells one line on the sale `n` and answers the cost of the line.
    async fn cost_of(
        &mut self,
        n: u32,
        item: u32,
        quantity: i64,
        version: Option<u32>,
        deltas: &[(u32, &str)],
    ) -> String {
        let payload = sale(self, n, single(n, item, quantity, version, deltas));
        let reply = self.sell(vec![payload]).await;
        assert_eq!(statuses(&reply), ["applied"]);
        assert_eq!(flags(&reply), [[""; 0]]);
        self.cost(5000 + n).await
    }

    async fn sale_column(&mut self, n: u32, column: &str) -> String {
        self.f
            .scalar(&format!(
                "select {column}::text from sale where id = '{}'",
                id(4000 + n)
            ))
            .await
    }

    async fn movement_count(&mut self) -> i64 {
        self.f
            .scalar("select count(*) from stock_movement where type = 'sale'")
            .await
    }
}

#[tokio::test]
async fn a_recipe_and_its_options_take_the_ingredients_out_at_the_average_cost() {
    let mut s = shop().await;
    // Two lattes with "no sugar", which takes the 5 of the recipe away, and an "extra shot", which
    // adds 18 of beans: the sugar nets to nothing and writes no row.
    let lines = single(
        1,
        LATTE,
        2,
        Some(LATTE_RECIPE),
        &[(SUGAR, "-5"), (BEANS, "18")],
    );
    let reply = s.sell(vec![sale(&s, 1, lines)]).await;
    assert_eq!(statuses(&reply), ["applied"]);
    assert_eq!(flags(&reply), [[""; 0]]);

    // Beans 36 times 2 at 100 rupiah, milk 400 at 20, in the order of the items.
    assert_eq!(
        s.movements().await,
        "Beans|-72000|1000000|false;Milk|-400000|200000|false"
    );
    assert_eq!(s.on_hand(BEANS).await, "928000");
    assert_eq!(s.on_hand(MILK).await, "600000");
    assert_eq!(s.on_hand(SUGAR).await, "1000000");
    // 72 x 100 and 400 x 20 rupiah, in ten-thousandths.
    assert_eq!(s.cost(5001).await, "152000000");

    // A row of an ingredient holds the name on the sale line, and goods in names none.
    let path = format!("/outlets/{}/stock-movements?itemId={}", id(1), id(BEANS));
    let reply = s.f.get(&path, &s.owner).await;
    let rows = ok(&reply).as_array().unwrap();
    let sold: Vec<_> = rows
        .iter()
        .map(|row| {
            (
                row["type"].as_str().unwrap(),
                row["itemName"].as_str().unwrap(),
                row["soldItemName"].as_str(),
            )
        })
        .collect();
    assert_eq!(
        sold,
        [("goods_in", "Beans", None), ("sale", "Beans", Some("Item"))]
    );
    assert!(rows.iter().all(|row| row["unit"].is_string()));

    // Each row names the sale, the line, the version and the staff member, and has the time and
    // the business day of the sale.
    let refs: String =
        s.f.scalar(&format!(
            "select string_agg(distinct concat_ws('|', m.sale_id = '{}', m.sale_line_id = '{}',
                                  m.recipe_version_id = '{}', m.staff_id = '{}',
                                  m.occurred_at = s.sold_at, m.business_date = s.business_date,
                                  m.document_id is null, m.reason is null), ';')
             from stock_movement m join sale s on s.id = m.sale_id
             where m.type = 'sale'",
            id(4001),
            id(5001),
            id(LATTE_RECIPE),
            s.ctx.staff
        ))
        .await;
    assert_eq!(refs, "t|t|t|t|t|t|t|t");
    let written_later: bool = s
        .f
        .scalar("select bool_and(created_at > occurred_at) from stock_movement where type = 'sale'")
        .await;
    assert!(written_later, "the row shows when it was written");
}

#[tokio::test]
async fn a_sale_pushed_twice_takes_its_goods_out_once() {
    let mut s = shop().await;
    let first = sale(&s, 1, single(1, LATTE, 1, Some(LATTE_RECIPE), &[]));
    let reply = s.sell(vec![first.clone()]).await;
    assert_eq!(statuses(&reply), ["applied"]);
    let (movements, beans) = (s.movement_count().await, s.on_hand(BEANS).await);
    assert_eq!(movements, 3);

    // The same operation again is a duplicate, and the same sale under another operation id is a
    // repeat that writes nothing.
    let op = s.ctx.sale(2, first.clone());
    let reply = s.f.push(&s.till, &[op], 0).await;
    assert_eq!(statuses(&reply), ["duplicate"]);
    let reply = s.sell(vec![first]).await;
    assert_eq!(statuses(&reply), ["applied"]);
    assert_eq!(flags(&reply), [[""; 0]]);
    assert_eq!(s.movement_count().await, movements);
    assert_eq!(s.on_hand(BEANS).await, beans);
    assert_eq!(s.f.count("sale").await, 1);
}

#[tokio::test]
async fn a_sale_that_syncs_late_takes_stock_out_at_the_average_of_the_day_it_syncs() {
    let mut s = shop().await;
    // Goods at twice the price came in after the till sold: the average is 150 now.
    s.receive(2, &[(BEANS, "1000", "200")]).await;
    let reply = s
        .sell(vec![sale(
            &s,
            1,
            single(1, LATTE, 1, Some(LATTE_RECIPE), &[]),
        )])
        .await;
    assert_eq!(statuses(&reply), ["applied"]);
    assert_eq!(
        s.movements().await,
        "Beans|-18000|1500000|false;Milk|-200000|200000|false;Sugar|-5000|100000|false"
    );
    // The time is that of the sale, not that of the push.
    let at_the_sale: bool = s
        .f
        .scalar(
            "select bool_and(m.occurred_at = s.sold_at and m.occurred_at < now() - interval '30 minutes')
             from stock_movement m join sale s on s.id = m.sale_id
             where m.type = 'sale'",
        )
        .await;
    assert!(at_the_sale);
}

#[tokio::test]
async fn a_staff_member_the_tenant_does_not_hold_is_left_off_the_movements() {
    let mut s = shop().await;
    let mut unknown = sale(&s, 1, single(1, LATTE, 1, Some(LATTE_RECIPE), &[]));
    unknown["staffId"] = json!(id(9999));
    let reply = s.sell(vec![unknown]).await;
    assert_eq!(statuses(&reply), ["applied"]);
    assert_eq!(flags(&reply), [["unknown_reference"]]);
    assert_eq!(s.movement_count().await, 3);
    let staff: i64 =
        s.f.scalar("select count(staff_id) from stock_movement where type = 'sale'")
            .await;
    assert_eq!(staff, 0);
}

#[tokio::test]
async fn an_item_the_tenant_does_not_hold_takes_nothing_out_and_makes_no_level() {
    let mut s = shop().await;
    // An option on the line takes nothing out either.
    let lines = single(1, 9998, 2, None, &[(BEANS, "18")]);
    let reply = s.sell(vec![sale(&s, 1, lines)]).await;
    assert_eq!(statuses(&reply), ["applied"]);
    assert_eq!(flags(&reply), [["unknown_reference"]]);
    assert_eq!(s.sale_column(1, "flag_reasons").await, "{E-400009}");
    assert_eq!(s.movements().await, "");
    let levels: i64 =
        s.f.scalar(&format!(
            "select count(*) from stock_level where item_id = '{}'",
            id(9998)
        ))
        .await;
    assert_eq!(levels, 0);
    assert_eq!(s.on_hand(BEANS).await, "1000000");
    assert_eq!(s.cost(5001).await, "null");
}

#[tokio::test]
async fn an_ingredient_is_taken_out_whether_or_not_it_is_stocked_or_active() {
    let mut s = shop().await;
    s.f.run(&format!(
        "update item set is_active = false, is_ingredient = false, price = 1000
         where id = '{}'",
        id(MILK)
    ))
    .await;
    // The ice is not stocked, and the milk is archived and no longer an ingredient.
    let lines = vec![line(5001, 1, LATTE, 1, Some(LATTE_RECIPE), &[(ICE, "30")])];
    let reply = s.sell(vec![sale(&s, 1, lines)]).await;
    assert_eq!(flags(&reply), [[""; 0]]);
    assert_eq!(
        s.movements().await,
        "Beans|-18000|1000000|false;Milk|-200000|200000|false;Sugar|-5000|100000|false;Ice|-30000|0|true"
    );
}

#[tokio::test]
async fn two_sales_that_use_the_same_line_id_both_take_their_goods_out() {
    let mut s = shop().await;
    let sales = vec![
        sale(&s, 1, vec![line(5001, 1, BREAD, 1, None, &[])]),
        sale(&s, 2, vec![line(5001, 1, BREAD, 2, None, &[])]),
    ];
    let reply = s.sell(sales).await;
    assert_eq!(statuses(&reply), ["applied"; 2]);
    assert_eq!(flags(&reply), [[""; 0]; 2]);
    assert_eq!(s.movement_count().await, 2);
    assert_eq!(s.on_hand(BREAD).await, "-3000");
}

#[tokio::test]
async fn a_deduction_the_ledger_cannot_hold_leaves_the_sale_stored_flagged_and_without_stock() {
    let mut s = shop().await;
    let lines = vec![
        line(5001, 1, BREAD, 1, None, &[]),
        line(5002, 2, LATTE, 2_000_000_000, Some(LATTE_RECIPE), &[]),
    ];
    let big = sale(&s, 1, lines);
    let reply = s.sell(vec![big.clone()]).await;
    assert_eq!(statuses(&reply), ["applied"]);
    assert_eq!(flags(&reply), [["totals_mismatch"]]);
    assert_eq!(s.sale_column(1, "flags").await, "{totals_mismatch}");
    assert_eq!(s.sale_column(1, "flag_reasons").await, "{E-400014}");
    // Nothing at all of the sale, the bread included, and the levels stand where they were.
    assert_eq!(s.movements().await, "");
    assert_eq!(s.on_hand(BEANS).await, "1000000");
    assert_eq!(s.on_hand(BREAD).await, "0");
    assert_eq!(s.cost(5001).await, "null");
    assert_eq!(s.cost(5002).await, "null");
    let (_, after) = s.f.audit_values("sale.create").await;
    assert_eq!(after.unwrap()["flags"], json!(["totals_mismatch"]));

    // A repeat changes nothing.
    let again = s.sell(vec![big]).await;
    assert_eq!(statuses(&again), ["applied"]);
    assert_eq!(flags(&again), [[""; 0]]);
    assert_eq!(s.movements().await, "");
}

#[tokio::test]
async fn an_item_that_is_not_stocked_costs_what_was_typed() {
    let mut s = shop().await;
    assert_eq!(s.cost_of(1, CAKE, 1, None, &[]).await, "null");
    s.f.type_cost(&s.owner, CAKE, "2800").await;
    assert_eq!(s.cost_of(2, CAKE, 3, None, &[]).await, "84000000");
    s.f.type_cost(&s.owner, CAKE, "3000").await;
    assert_eq!(s.cost_of(3, CAKE, 1, None, &[]).await, "30000000");
    s.f.type_cost(&s.owner, CAKE, "0").await;
    assert_eq!(s.cost_of(4, CAKE, 1, None, &[]).await, "0");
    // A new cost changes no sale that is stored, and none of them moved stock.
    assert_eq!(s.cost(5001).await, "null");
    assert_eq!(s.cost(5002).await, "84000000");
    assert_eq!(s.movements().await, "");
}

#[tokio::test]
async fn a_stocked_item_costs_the_typed_cost_until_goods_come_in() {
    let mut s = shop().await;
    s.f.type_cost(&s.owner, BREAD, "2800").await;
    let opening = json!({
        "id": id(2), "itemId": id(BREAD), "quantityDelta": "10", "reason": "opening_balance",
        "note": null,
    });
    let path = format!("/outlets/{}/stock-adjustments", id(1));
    created(&s.f.post(&path, &s.owner, &opening).await);

    assert_eq!(s.cost_of(1, BREAD, 2, None, &[]).await, "56000000");
    assert_eq!(s.movements().await, "Bread|-2000|28000000|false");
    let average_after: i64 =
        s.f.scalar("select average_cost_after_e4 from stock_movement where type = 'sale'")
            .await;
    assert_eq!(average_after, 0);
    assert_eq!(s.average(BREAD).await, 0);

    // 8 on hand at 2800 and 5 at 3000.
    s.receive(3, &[(BREAD, "5", "3000")]).await;
    assert_eq!(s.average(BREAD).await, 28_769_231);
    assert_eq!(s.cost_of(2, BREAD, 1, None, &[]).await, "28769231");
}

#[tokio::test]
async fn goods_sold_before_they_came_in_keep_the_typed_cost() {
    let mut s = shop().await;
    s.f.type_cost(&s.owner, BREAD, "2800").await;
    assert_eq!(s.cost_of(1, BREAD, 5, None, &[]).await, "140000000");
    s.receive(2, &[(BREAD, "10", "3000")]).await;
    assert_eq!(s.on_hand(BREAD).await, "5000");
    assert_eq!(s.average(BREAD).await, 30_000_000);
    assert_eq!(s.cost(5001).await, "140000000");
}

#[tokio::test]
async fn a_recipe_with_one_unknown_ingredient_has_no_cost() {
    let mut s = shop().await;
    let recipe = Some(LATTE_RECIPE);
    // 18 of beans at 100, 200 of milk at 20 and 5 of sugar at 10. The cost of the latte itself does
    // not count.
    s.f.type_cost(&s.owner, LATTE, "9999").await;
    assert_eq!(s.cost_of(1, LATTE, 1, recipe, &[]).await, "58500000");
    let ice = [(ICE, "30")];
    assert_eq!(s.cost_of(2, LATTE, 1, recipe, &ice).await, "null");
    s.f.type_cost(&s.owner, ICE, "0.5").await;
    assert_eq!(s.cost_of(3, LATTE, 1, recipe, &ice).await, "58650000");
    // An ingredient the tenant does not hold.
    let unknown = [(9998, "1")];
    assert_eq!(s.cost_of(4, LATTE, 1, recipe, &unknown).await, "null");
}

#[tokio::test]
async fn an_option_adds_its_ingredient_to_the_typed_cost() {
    let mut s = shop().await;
    s.f.type_cost(&s.owner, CAKE, "2800").await;
    // 2 at 2800, and 4 of beans at 100.
    let beans = [(BEANS, "2")];
    assert_eq!(s.cost_of(1, CAKE, 2, None, &beans).await, "60000000");
}

#[tokio::test]
async fn a_cost_too_large_to_keep_leaves_the_sale_without_costs() {
    let mut s = shop().await;
    s.f.type_cost(&s.owner, CAKE, "999999999.9999").await;
    let lines = vec![
        line(5001, 1, LATTE, 1, Some(LATTE_RECIPE), &[]),
        line(5002, 2, CAKE, 2_000_000_000, None, &[]),
    ];
    let reply = s.sell(vec![sale(&s, 1, lines)]).await;
    assert_eq!(statuses(&reply), ["applied"]);
    assert_eq!(flags(&reply), [["totals_mismatch"]]);
    assert_eq!(s.sale_column(1, "flag_reasons").await, "{E-400014}");
    assert_eq!(s.movements().await, "");
    assert_eq!(s.cost(5001).await, "null");
    assert_eq!(s.cost(5002).await, "null");
}

#[tokio::test]
async fn a_read_only_tenant_and_a_revoked_device_still_take_stock_out() {
    let mut s = shop().await;
    s.f.run("update subscription set trial_ends_at = now() - interval '8 days'")
        .await;
    let reply = s
        .sell(vec![sale(&s, 1, single(1, BREAD, 1, None, &[]))])
        .await;
    assert_eq!(statuses(&reply), ["applied"]);
    assert_eq!(ok(&reply)["deviceState"]["deviceSellingAllowed"], false);

    let device = s.till.device.device.clone();
    ok(&s.f.post(&revoke_path(&device), &s.owner, &json!({})).await);
    let reply = s
        .sell(vec![sale(&s, 2, single(2, BREAD, 1, None, &[]))])
        .await;
    assert_eq!(statuses(&reply), ["applied"]);
    assert_eq!(ok(&reply)["deviceState"]["status"], "revoked");
    assert_eq!(s.on_hand(BREAD).await, "-2000");
}

// The writers of an outlet take one lock before any level, so a sale waits for a writer that holds
// it even when its own levels are free.
fn outlet_lock() -> String {
    format!(
        "select pg_advisory_xact_lock(hashtextextended('stock:' || '{}', 0))",
        id(1)
    )
}

#[tokio::test]
async fn a_sale_waits_for_the_stock_lock_of_its_outlet_before_any_level() {
    let mut s = shop().await;
    let mut held = s.f.hold(&outlet_lock()).await;
    let payload = sale(&s, 1, single(1, BREAD, 1, None, &[]));
    let op = s.ctx.sale(2, payload);
    let waiting = tokio::time::timeout(
        std::time::Duration::from_millis(250),
        s.f.push(&s.till, std::slice::from_ref(&op), 0),
    )
    .await;
    assert!(waiting.is_err(), "the push did not wait for the lock");
    commit_later(&mut held).await;
    // The abandoned push rolled back whole, so the same operation applies now.
    let reply = s.f.push(&s.till, &[op], 0).await;
    assert_eq!(statuses(&reply), ["applied"]);
    assert_eq!(s.on_hand(BREAD).await, "-1000");
}

#[tokio::test]
async fn two_tills_that_sell_the_same_items_in_opposite_orders_both_complete() {
    let mut s = shop().await;
    // The second till has a shift of its own, and each batch holds two sales: bread then plain
    // goods, and plain goods then bread.
    let first = s.ctx.clone();
    let second_till = s.f.till(&s.owner, 1, &KEY_B).await;
    let second = Ctx {
        base: 500,
        epoch: second_till.device.epoch.clone(),
        ..first.clone()
    };
    ok(&s.f.push(&second_till, &[second.open(1, 2, 0)], 0).await);
    let on = |shift: u32, n: u32, item: u32| {
        let mut payload = sale(&s, n, single(n, item, 1, None, &[]));
        payload["shiftId"] = json!(id(1000 + shift));
        payload
    };
    let batch_a = [
        first.sale(2, on(1, 1, BREAD)),
        first.sale(3, on(1, 2, PLAIN)),
    ];
    let batch_b = [
        second.sale(2, on(2, 3, PLAIN)),
        second.sale(3, on(2, 4, BREAD)),
    ];
    // Both pushes wait for the lock of the outlet, and then run one after the other.
    let mut held = s.f.hold(&outlet_lock()).await;
    let (a, b, ()) = tokio::join!(
        s.f.push(&s.till, &batch_a, 0),
        s.f.push(&second_till, &batch_b, 0),
        commit_later(&mut held),
    );
    assert_eq!(statuses(&a), ["applied"; 2]);
    assert_eq!(statuses(&b), ["applied"; 2]);
    assert_eq!(s.on_hand(BREAD).await, "-2000");
    assert_eq!(s.on_hand(PLAIN).await, "-2000");
}

async fn with_big_item(s: &Shop) {
    for n in 0..100 {
        let part = ingredient(BIG_INGREDIENTS + n, "Part");
        created(&s.f.post(ITEMS, &s.owner, &part).await);
    }
    created(&s.f.post(ITEMS, &s.owner, &item(BIG, "Big")).await);
    let lines: Vec<Value> = (0..100)
        .map(|n| json!({"ingredientId": id(BIG_INGREDIENTS + n), "quantity": "1"}))
        .collect();
    let path = format!("{ITEMS}/{}/recipe-versions", id(BIG));
    let recipe = json!({"id": id(BIG_RECIPE), "lines": lines});
    created(&s.f.post(&path, &s.owner, &recipe).await);
}

// A sale of `count` lines of the big item, with `deltas` on the first line.
fn big_sale(s: &Shop, n: u32, count: u32, deltas: &[(u32, &str)]) -> Value {
    let lines = (1..=count)
        .map(|position| {
            let changes = if position == 1 { deltas } else { &[] };
            let line_id = 100_000 * n + position;
            line(line_id, position as i32, BIG, 1, Some(BIG_RECIPE), changes)
        })
        .collect();
    sale(s, n, lines)
}

#[tokio::test]
async fn a_request_stops_before_the_sale_that_would_pass_its_movement_budget() {
    let mut s = shop().await;
    with_big_item(&s).await;
    let device = s.till.device.device.clone();
    // A sale of an item with no recipe and no stock writes no movement, so it does not use the
    // budget. Then three sales of 15,000 movements each. The open shift is sequence 1.
    let nothing = sale(&s, 9, single(9, LATTE, 1, None, &[]));
    let mut ops = vec![s.ctx.sale(2, nothing)];
    ops.extend((1..=3).map(|n| s.ctx.sale(2 + i64::from(n), big_sale(&s, n, 150, &[]))));

    let first = s.f.push(&s.till, &ops, 0).await;
    assert_eq!(
        statuses(&first),
        ["applied", "applied", "not_processed", "not_processed"]
    );
    assert_eq!(error(&results(&first)[2]), ("E-200005", "_root"));
    assert_eq!(s.movement_count().await, 15_000);
    // The two that were skipped are still unsent.
    let unsent =
        format!("select last_pending_operation_count::bigint from device where id = '{device}'");
    assert_eq!(s.f.scalar::<i64>(&unsent).await, 2);

    // The device sends everything again. The two it holds are `duplicate` and use no budget, so
    // the third sale is the first that writes a movement and is stored, and the last one waits.
    let second = s.f.push(&s.till, &ops, 0).await;
    assert_eq!(
        statuses(&second),
        ["duplicate", "duplicate", "applied", "not_processed"]
    );
    assert_eq!(s.movement_count().await, 30_000);
    assert_eq!(s.f.scalar::<i64>(&unsent).await, 1);
    let third = s.f.push(&s.till, &ops[3..], 0).await;
    assert_eq!(statuses(&third), ["applied"]);
    assert_eq!(s.movement_count().await, 45_000);
    assert_eq!(s.f.scalar::<i64>(&unsent).await, 0);
}

#[tokio::test]
async fn a_refund_past_the_movement_budget_waits_for_the_next_request() {
    let mut s = shop().await;
    with_big_item(&s).await;
    let first = big_sale(&s, 1, 150, &[]);
    assert_eq!(statuses(&s.sell(vec![first]).await), ["applied"]);
    // The refund puts back the 15,000 movements of the first sale.
    let cash: String = s.f.scalar("select id::text from tender").await;
    let lines: Vec<_> = (1..=150).map(|line| (100_000 + line, 1, 0)).collect();
    let refund = pushed_refund(&s.ctx, 1, 1, &lines, &cash, "cash");
    let ops = [
        s.ctx.sale(3, big_sale(&s, 2, 150, &[])),
        s.ctx.refund(4, refund),
    ];
    let reply = s.f.push(&s.till, &ops, 0).await;
    assert_eq!(statuses(&reply), ["applied", "not_processed"]);
    assert_eq!(s.f.count("refund").await, 0);
    let reply = s.f.push(&s.till, &ops[1..], 0).await;
    assert_eq!(flags(&reply), [[""; 0]]);
    assert_eq!(
        s.f.count("stock_movement where refund_id is not null")
            .await,
        15_000
    );
}

#[tokio::test]
async fn a_sale_over_the_movement_budget_by_itself_is_stored() {
    let mut s = shop().await;
    with_big_item(&s).await;
    // 200 lines of 100 ingredients and one change of the ice: 20,001 movements.
    let payload = big_sale(&s, 1, 200, &[(ICE, "1")]);
    let reply = s.sell(vec![payload]).await;
    assert_eq!(statuses(&reply), ["applied"]);
    assert_eq!(flags(&reply), [[""; 0]]);
    assert_eq!(s.movement_count().await, 20_001);
}
