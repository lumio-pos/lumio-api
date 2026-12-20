// The stock a paid sale takes out when a till pushes it: the movements of a recipe and of a plain
// item, the cost of each line, and the cases that never refuse a sale (`docs/contract/stock.md`,
// "Sale deduction at payment"). Every sale of these tests is free, so its amounts add up with no
// price, and a flag on it comes from stock alone.

use serde_json::{Value, json};

mod common;
use common::{
    Reply, SignedIn,
    device::{KEY_B, Till, revoke_path},
    fixture::{Fixture, ITEMS, commit_later, created, id, ingredient, item, ok},
    sync::{Ctx, envelope, flags, statuses, till_shop},
};

const LATTE: u32 = 3001;
const BREAD: u32 = 3002;
const TEA: u32 = 3003;
const PLAIN: u32 = 3004;
const BEANS: u32 = 3101;
const MILK: u32 = 3102;
const SUGAR: u32 = 3103;
const ICE: u32 = 3104;
// The recipe of the latte: 18 of beans, 200 of milk and 5 of sugar. And an empty one for PLAIN.
const LATTE_RECIPE: u32 = 3301;
const EMPTY_RECIPE: u32 = 3302;

struct Shop {
    f: Fixture,
    owner: SignedIn,
    till: Till,
    ctx: Ctx,
    // The sequence of the next operation of the till.
    next: i64,
}

impl Ctx {
    fn sale(&self, sequence: i64, payload: Value) -> Value {
        envelope(self, sequence, "sale.create", "saleCreate", payload)
    }
}

// A free sale: no price, no tax and no payment, so the amounts add up whatever the lines hold.
fn sale(shop: &Shop, n: u32, lines: Vec<Value>) -> Value {
    json!({
        "id": id(4000 + n),
        "shiftId": id(1001),
        "staffId": shop.ctx.staff,
        "soldAt": shop.ctx.at,
        "orderNumber": "A-001",
        "receiptNumber": format!("R-{n:06}"),
        "orderNote": null,
        "lines": lines,
        "isTaxInclusive": false,
        "taxes": [],
        "itemsAmount": 0,
        "discountAmount": 0,
        "taxAmount": 0,
        "totalAmount": 0,
        "tenders": [],
        "changeAmount": 0,
    })
}

// A line of the sale with its id, its place, the item, the quantity and the version of the recipe,
// and one option that changes the recipe by `deltas`.
fn line(
    line_id: u32,
    position: i32,
    item: u32,
    quantity: i64,
    version: Option<u32>,
    deltas: &[(u32, &str)],
) -> Value {
    let modifiers = if deltas.is_empty() {
        json!([])
    } else {
        json!([{
            "modifierId": id(3201),
            "modifierGroupId": id(3202),
            "name": "Option",
            "priceDelta": 0,
            "ingredientDeltas": deltas
                .iter()
                .map(|(ingredient, quantity)| json!({
                    "ingredientId": id(*ingredient),
                    "quantity": quantity,
                }))
                .collect::<Vec<_>>(),
        }])
    };
    json!({
        "id": id(line_id),
        "position": position,
        "itemId": id(item),
        "itemName": "Item",
        "barcode": null,
        "recipeVersionId": version.map(id),
        "quantity": quantity,
        "listUnitPrice": 0,
        "modifiers": modifiers,
        "note": null,
        "taxRatePercent": null,
        "lineAmount": 0,
        "discounts": [],
        "netAmount": 0,
        "totalAmount": 0,
    })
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
        (TEA, "Tea", false, false),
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
    for (version, item_number, lines) in [
        (
            LATTE_RECIPE,
            LATTE,
            json!([
                {"ingredientId": id(BEANS), "quantity": "18"},
                {"ingredientId": id(MILK), "quantity": "200"},
                {"ingredientId": id(SUGAR), "quantity": "5"},
            ]),
        ),
        (EMPTY_RECIPE, PLAIN, json!([])),
    ] {
        let path = format!("{ITEMS}/{}/recipe-versions", id(item_number));
        created(
            &f.post(&path, &owner, &json!({"id": id(version), "lines": lines}))
                .await,
        );
    }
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
        let path = format!("/api/outlets/{}/stock-receipts", id(1));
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

    async fn cost(&mut self, line_id: u32) -> String {
        self.f
            .scalar(&format!(
                "select coalesce(cost_e4::text, 'null') from sale_line where id = '{}'",
                id(line_id)
            ))
            .await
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
async fn an_empty_shelf_goes_negative_and_the_sale_is_applied_without_a_flag() {
    let mut s = shop().await;
    let reply = s
        .sell(vec![sale(&s, 1, single(1, BREAD, 3, None, &[]))])
        .await;
    assert_eq!(statuses(&reply), ["applied"]);
    assert_eq!(flags(&reply), [[""; 0]]);
    // The level is made at zero on first use, and the average is still 0.
    assert_eq!(s.movements().await, "Bread|-3000|0|true");
    assert_eq!(s.on_hand(BREAD).await, "-3000");
    assert_eq!(s.cost(5001).await, "0");
}

#[tokio::test]
async fn the_cost_of_a_line_is_the_sum_of_its_rounded_movements() {
    let mut s = shop().await;
    // Half of a ten-thousandth at an average of one, taken twice: each movement rounds away from
    // zero to 1, so the line costs 2 and not the 1 that the exact sum would round to. The ice is
    // not stocked, so no receipt makes its level.
    s.f.run(&format!(
        "update stock_level set average_cost_e4 = 1 where item_id = '{}'",
        id(SUGAR)
    ))
    .await;
    s.f.run(&format!(
        "insert into stock_level (tenant_id, outlet_id, item_id, average_cost_e4)
         select tenant_id, outlet_id, '{}', 1 from stock_level limit 1",
        id(ICE)
    ))
    .await;
    let lines = single(1, TEA, 1, None, &[(SUGAR, "0.5"), (ICE, "0.5")]);
    ok(&s.sell(vec![sale(&s, 1, lines)]).await);
    assert_eq!(s.movements().await, "Sugar|-500|1|false;Ice|-500|1|true");
    assert_eq!(s.cost(5001).await, "2");
}

#[tokio::test]
async fn a_stocked_item_without_a_recipe_takes_itself_and_an_unstocked_one_writes_nothing() {
    let mut s = shop().await;
    s.f.run(&format!(
        "insert into stock_level (tenant_id, outlet_id, item_id, on_hand_milli, average_cost_e4)
         select tenant_id, outlet_id, '{}', 5000, 3000000 from stock_level limit 1",
        id(BREAD)
    ))
    .await;
    let lines = vec![
        line(5001, 1, BREAD, 2, None, &[]),
        line(5002, 2, TEA, 4, None, &[]),
    ];
    let reply = s.sell(vec![sale(&s, 1, lines)]).await;
    assert_eq!(flags(&reply), [[""; 0]]);
    assert_eq!(s.movements().await, "Bread|-2000|3000000|false");
    assert_eq!(s.on_hand(BREAD).await, "3000");
    assert_eq!(s.on_hand(TEA).await, "none");
    // 2 at 300 rupiah.
    assert_eq!(s.cost(5001).await, "6000000");
    assert_eq!(s.cost(5002).await, "null");
}

#[tokio::test]
async fn an_empty_recipe_version_means_no_recipe() {
    let mut s = shop().await;
    let reply = s
        .sell(vec![sale(
            &s,
            1,
            single(1, PLAIN, 1, Some(EMPTY_RECIPE), &[]),
        )])
        .await;
    assert_eq!(flags(&reply), [[""; 0]]);
    assert_eq!(s.movements().await, "Plain|-1000|0|true");
    let version: bool =
        s.f.scalar("select recipe_version_id is null from stock_movement where type = 'sale'")
            .await;
    assert!(version);
}

#[tokio::test]
async fn a_version_that_is_unknown_or_belongs_to_another_item_counts_as_no_recipe() {
    let mut s = shop().await;
    let lines = vec![
        // The version of the latte on a bread, and a version nobody made on a plain item.
        line(5001, 1, BREAD, 1, Some(LATTE_RECIPE), &[]),
        line(5002, 2, PLAIN, 1, Some(9999), &[]),
    ];
    let reply = s.sell(vec![sale(&s, 1, lines)]).await;
    assert_eq!(statuses(&reply), ["applied"]);
    assert_eq!(flags(&reply), [[""; 0]]);
    assert_eq!(s.on_hand(BREAD).await, "-1000");
    assert_eq!(s.on_hand(PLAIN).await, "-1000");
    assert_eq!(s.on_hand(BEANS).await, "1000000");
    let versions: i64 =
        s.f.scalar("select count(recipe_version_id) from stock_movement where type = 'sale'")
            .await;
    assert_eq!(versions, 0);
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
    let reply = s
        .sell(vec![sale(&s, 1, single(1, 9998, 2, None, &[]))])
        .await;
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
    assert_eq!(s.cost(5001).await, "null");
}

#[tokio::test]
async fn a_change_of_an_ingredient_the_tenant_does_not_hold_is_skipped() {
    let mut s = shop().await;
    let lines = single(1, BREAD, 1, None, &[(9997, "5"), (SUGAR, "2")]);
    let reply = s.sell(vec![sale(&s, 1, lines)]).await;
    assert_eq!(flags(&reply), [[""; 0]]);
    assert_eq!(
        s.movements().await,
        "Bread|-1000|0|true;Sugar|-2000|100000|false"
    );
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
async fn a_line_of_zero_or_below_takes_nothing_out() {
    let mut s = shop().await;
    let lines = vec![
        line(5001, 1, LATTE, 0, Some(LATTE_RECIPE), &[]),
        line(5002, 2, BREAD, -1, None, &[(SUGAR, "-5")]),
    ];
    let reply = s.sell(vec![sale(&s, 1, lines)]).await;
    assert_eq!(statuses(&reply), ["applied"]);
    // The sale does not add up, and that is all stock says of it.
    assert_eq!(flags(&reply), [["totals_mismatch"]]);
    assert_eq!(s.sale_column(1, "flag_reasons").await, "{E-400013}");
    assert_eq!(s.movements().await, "");
    assert_eq!(s.cost(5001).await, "null");
    assert_eq!(s.cost(5002).await, "null");
    assert_eq!(s.on_hand(SUGAR).await, "1000000");
}

#[tokio::test]
async fn an_option_that_outweighs_the_recipe_never_puts_stock_back() {
    let mut s = shop().await;
    // Beans are 18 in the recipe and the option takes 30 away.
    let lines = single(1, LATTE, 1, Some(LATTE_RECIPE), &[(BEANS, "-30")]);
    ok(&s.sell(vec![sale(&s, 1, lines)]).await);
    assert_eq!(
        s.movements().await,
        "Milk|-200000|200000|false;Sugar|-5000|100000|false"
    );
    assert_eq!(s.on_hand(BEANS).await, "1000000");
}

#[tokio::test]
async fn two_lines_of_one_item_show_the_shelf_running_out_on_the_line_that_emptied_it() {
    let mut s = shop().await;
    s.receive(2, &[(BREAD, "1", "300")]).await;
    // The lines are sent in the other order of their places, and the receipt order wins.
    let lines = vec![
        line(5002, 2, BREAD, 1, None, &[]),
        line(5001, 1, BREAD, 1, None, &[]),
    ];
    ok(&s.sell(vec![sale(&s, 1, lines)]).await);
    assert_eq!(
        s.movements().await,
        "Bread|-1000|3000000|false;Bread|-1000|3000000|true"
    );
    assert_eq!(s.on_hand(BREAD).await, "-1000");
    let first: String =
        s.f.scalar(
            "select sale_line_id::text from stock_movement where type = 'sale' order by id limit 1",
        )
        .await;
    assert_eq!(first, id(5001));
    assert_eq!(s.cost(5001).await, "3000000");
    assert_eq!(s.cost(5002).await, "3000000");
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
