// Stock: goods in, adjustments and waste, the levels with their moving-average cost and thresholds,
// the alerts, and the ledger. The concurrency tests hold a row lock from a second connection, so a
// request waits for it and the order of the writers is certain.

use std::collections::BTreeSet;

use axum::http::StatusCode;
use serde_json::{Value, json};

mod common;
use common::{
    EMAIL, SignedIn, assert_error, bad_body, denied,
    fixture::{Fixture, ITEMS, column, commit_later, created, id, ingredient, item, ok},
    id_conflict, invalid_query, out_of_scope,
};

const MANAGER_EMAIL: &str = "dewi@warungsiti.example";
const CASHIER_EMAIL: &str = "agus@warungsiti.example";

// Items of the shop: 101 Sugar and 102 Milk are stocked, 103 Cup is not, 104 Beans is a stocked
// ingredient.
const SUGAR: u32 = 101;
const MILK: u32 = 102;
const CUP: u32 = 103;
const BEANS: u32 = 104;

fn receipts(outlet: u32) -> String {
    format!("/api/outlets/{}/stock-receipts", id(outlet))
}

fn adjustments(outlet: u32) -> String {
    format!("/api/outlets/{}/stock-adjustments", id(outlet))
}

fn waste(outlet: u32) -> String {
    format!("/api/outlets/{}/waste-entries", id(outlet))
}

fn levels(outlet: u32) -> String {
    format!("/api/outlets/{}/stock-levels", id(outlet))
}

fn level(outlet: u32, item: u32) -> String {
    format!("{}/{}", levels(outlet), id(item))
}

fn threshold(outlet: u32, item: u32) -> String {
    format!("{}/low-stock-threshold", level(outlet, item))
}

fn movements(outlet: u32) -> String {
    format!("/api/outlets/{}/stock-movements", id(outlet))
}

const ALERTS: &str = "/api/stock-alerts";

// A receipt body. A line is the item number, the quantity and the unit cost.
fn receipt(number: u32, lines: &[(u32, &str, &str)]) -> Value {
    json!({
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
    })
}

fn adjustment(number: u32, item: u32, delta: &str, reason: &str) -> Value {
    json!({
        "id": id(number),
        "itemId": id(item),
        "quantityDelta": delta,
        "reason": reason,
        "note": null,
    })
}

fn wasted(number: u32, item: u32, quantity: &str, reason: &str) -> Value {
    json!({
        "id": id(number),
        "itemId": id(item),
        "quantity": quantity,
        "reason": reason,
        "note": null,
    })
}

async fn shop() -> (Fixture, SignedIn) {
    let f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 1, "Kedai 1").await;
    f.add_outlet(&owner, 2, "Kedai 2").await;
    for (number, name, stocked) in [
        (SUGAR, "Sugar", true),
        (MILK, "Milk", true),
        (CUP, "Cup", false),
        (BEANS, "Beans", true),
    ] {
        let mut body = if number == BEANS {
            ingredient(number, name)
        } else {
            item(number, name)
        };
        body["isStocked"] = json!(stocked);
        created(&f.post(ITEMS, &owner, &body).await);
    }
    (f, owner)
}

async fn on_hand(f: &Fixture, who: &SignedIn, outlet: u32, item: u32) -> (String, String) {
    let reply = f.get(&level(outlet, item), who).await;
    let result = ok(&reply);
    (
        result["onHand"].as_str().unwrap().to_owned(),
        result["averageCostAmount"].as_str().unwrap().to_owned(),
    )
}

// Every key that holds "Cost" in a JSON value, with its value.
fn cost_fields<'a>(value: &'a Value, found: &mut Vec<(&'a str, &'a Value)>) {
    match value {
        Value::Object(map) => {
            for (key, inner) in map {
                if key.contains("Cost") {
                    found.push((key, inner));
                }
                cost_fields(inner, found);
            }
        }
        Value::Array(items) => items.iter().for_each(|inner| cost_fields(inner, found)),
        _ => {}
    }
}

// ---- Goods in ------------------------------------------------------------------------------

#[tokio::test]
async fn goods_in_works_out_the_moving_average_and_writes_the_ledger() {
    let (mut f, owner) = shop().await;
    let staff: String = f
        .scalar("select id::text from staff order by created_at limit 1")
        .await;
    let mut body = receipt(1, &[(SUGAR, "10", "1000")]);
    body["reference"] = json!("INV-1");
    body["note"] = json!("Morning truck");
    let reply = f.post(&receipts(1), &owner, &body).await;
    let made = created(&reply).as_array().unwrap();
    assert_eq!(made.len(), 1);
    let first = &made[0];
    assert_eq!(first["type"], "goods_in");
    assert_eq!(first["itemName"], "Sugar");
    assert_eq!(first["quantityDelta"], "10");
    assert_eq!(first["unitCostAmount"], "1000");
    assert_eq!(first["totalCostAmount"], "10000");
    assert_eq!(first["averageCostAfterAmount"], "1000");
    assert_eq!(first["isNegativeAfter"], false);
    assert_eq!(first["reference"], "INV-1");
    assert_eq!(first["note"], "Morning truck");
    assert_eq!(first["documentId"], id(1));
    assert_eq!(first["reason"], Value::Null);
    assert_eq!(first["wastedQuantity"], Value::Null);
    assert_eq!(first["saleId"], Value::Null);
    assert_ne!(first["id"], id(1));
    assert_eq!(first["staffId"], staff);
    assert_eq!(
        on_hand(&f, &owner, 1, SUGAR).await,
        ("10".into(), "1000".into())
    );

    // 10 at 1000 and 5 at 1300 average to 1100.
    let second = f
        .post(&receipts(1), &owner, &receipt(2, &[(SUGAR, "5", "1300")]))
        .await;
    assert_eq!(created(&second)[0]["averageCostAfterAmount"], "1100");
    assert_eq!(created(&second)[0]["totalCostAmount"], "6500");
    assert_eq!(
        on_hand(&f, &owner, 1, SUGAR).await,
        ("15".into(), "1100".into())
    );
    // Another outlet has its own level.
    assert_eq!(
        f.get(&level(2, SUGAR), &owner).await.status,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn the_average_is_kept_to_four_decimals_and_rounds_half_up() {
    let (f, owner) = shop().await;
    created(
        &f.post(&receipts(1), &owner, &receipt(1, &[(MILK, "1", "0.0001")]))
            .await,
    );
    let free = f
        .post(&receipts(1), &owner, &receipt(2, &[(MILK, "1", "0")]))
        .await;
    // 0.00005 rounds up to 0.0001.
    let row = &created(&free)[0];
    assert_eq!(row["unitCostAmount"], "0");
    assert_eq!(row["totalCostAmount"], "0");
    assert_eq!(row["averageCostAfterAmount"], "0.0001");
    // 0.5 at 3 is 1.5 in total.
    let half = f
        .post(&receipts(1), &owner, &receipt(3, &[(BEANS, "0.5", "3")]))
        .await;
    assert_eq!(created(&half)[0]["totalCostAmount"], "1.5");
    assert_eq!(created(&half)[0]["quantityDelta"], "0.5");
}

#[tokio::test]
async fn a_receipt_answers_its_lines_in_the_order_they_were_sent() {
    let (f, owner) = shop().await;
    let reply = f
        .post(
            &receipts(1),
            &owner,
            &receipt(
                1,
                &[(MILK, "2", "500"), (SUGAR, "3", "700"), (BEANS, "1", "90")],
            ),
        )
        .await;
    assert_eq!(
        column(&reply.body["result"], "itemName"),
        ["Milk", "Sugar", "Beans"]
    );
    let ids = column(&reply.body["result"], "id");
    assert_eq!(ids.iter().collect::<BTreeSet<_>>().len(), 3);
    // The repeat in another order answers in that order.
    let repeat = f
        .post(
            &receipts(1),
            &owner,
            &receipt(
                1,
                &[
                    (BEANS, "1.0", "90.00"),
                    (MILK, "2", "500"),
                    (SUGAR, "3", "700"),
                ],
            ),
        )
        .await;
    assert_eq!(repeat.status, StatusCode::OK, "{}", repeat.body);
    assert_eq!(
        column(&repeat.body["result"], "itemName"),
        ["Beans", "Milk", "Sugar"]
    );
}

#[tokio::test]
async fn a_receipt_on_zero_or_negative_stock_takes_the_price_paid() {
    let (f, owner) = shop().await;
    // Below zero: the goods on hand are not there, so the price paid is the average.
    let short = f
        .post(
            &adjustments(1),
            &owner,
            &adjustment(10, SUGAR, "-5", "correction"),
        )
        .await;
    assert_eq!(created(&short)["isNegativeAfter"], true);
    assert_eq!(
        on_hand(&f, &owner, 1, SUGAR).await,
        ("-5".into(), "0".into())
    );
    let reply = f
        .post(&receipts(1), &owner, &receipt(1, &[(SUGAR, "10", "2000")]))
        .await;
    assert_eq!(created(&reply)[0]["averageCostAfterAmount"], "2000");
    assert_eq!(created(&reply)[0]["isNegativeAfter"], false);
    assert_eq!(
        on_hand(&f, &owner, 1, SUGAR).await,
        ("5".into(), "2000".into())
    );
    // Exactly zero is the same.
    created(
        &f.post(
            &adjustments(1),
            &owner,
            &adjustment(11, SUGAR, "-5", "correction"),
        )
        .await,
    );
    let zero = f
        .post(&receipts(1), &owner, &receipt(2, &[(SUGAR, "4", "3000")]))
        .await;
    assert_eq!(created(&zero)[0]["averageCostAfterAmount"], "3000");
}

// ---- Adjustments and waste -----------------------------------------------------------------

#[tokio::test]
async fn adjustments_and_waste_use_the_average_cost_and_never_change_it() {
    let (mut f, owner) = shop().await;
    created(
        &f.post(&receipts(1), &owner, &receipt(1, &[(SUGAR, "10", "1000")]))
            .await,
    );

    let minus = f
        .post(
            &adjustments(1),
            &owner,
            &adjustment(20, SUGAR, "-2.5", "correction"),
        )
        .await;
    let row = created(&minus);
    assert_eq!(row["id"], id(20));
    assert_eq!(row["type"], "adjustment");
    assert_eq!(row["reason"], "correction");
    assert_eq!(row["quantityDelta"], "-2.5");
    assert_eq!(row["unitCostAmount"], "1000");
    assert_eq!(row["totalCostAmount"], "-2500");
    assert_eq!(row["averageCostAfterAmount"], "1000");
    assert_eq!(row["documentId"], Value::Null);
    assert_eq!(row["reference"], Value::Null);

    let lost = f
        .post(&waste(1), &owner, &wasted(21, SUGAR, "1.5", "damaged"))
        .await;
    let row = created(&lost);
    assert_eq!(row["type"], "waste");
    assert_eq!(row["quantityDelta"], "-1.5");
    assert_eq!(row["totalCostAmount"], "-1500");
    assert_eq!(row["reason"], "damaged");

    let plus = f
        .post(
            &adjustments(1),
            &owner,
            &adjustment(22, SUGAR, "4", "opening_balance"),
        )
        .await;
    assert_eq!(created(&plus)["totalCostAmount"], "4000");
    assert_eq!(
        on_hand(&f, &owner, 1, SUGAR).await,
        ("10".into(), "1000".into())
    );

    // The audit entries name the staff member and the quantities, and no cost.
    let staff: String = f
        .scalar("select id::text from staff order by created_at limit 1")
        .await;
    for action in [
        "stock_receipt.create",
        "stock_adjustment.create",
        "waste_entry.create",
    ] {
        let actor: String = f
            .scalar(&format!(
                "select actor_staff_id::text from audit_event where action = '{action}'
                 order by id desc limit 1"
            ))
            .await;
        assert_eq!(actor, staff, "{action}");
        let (before, after) = f.audit_values(action).await;
        assert_eq!(before, None);
        let text = after.unwrap().to_string().to_lowercase();
        assert!(!text.contains("cost"), "{action}: {text}");
    }
    let (_, after) = f.audit_values("stock_adjustment.create").await;
    assert_eq!(
        after,
        Some(json!({
            "outletId": id(1),
            "itemId": id(SUGAR),
            "quantityDelta": "4",
            "reason": "opening_balance",
            "note": null,
        }))
    );
    let (_, after) = f.audit_values("waste_entry.create").await;
    assert_eq!(after.unwrap()["quantityDelta"], "-1.5");
    let (_, after) = f.audit_values("stock_receipt.create").await;
    assert_eq!(
        after,
        Some(json!({
            "outletId": id(1),
            "reference": null,
            "note": null,
            "lines": [{"itemId": id(SUGAR), "quantity": "10"}],
        }))
    );
    assert_eq!(f.audit_entries("stock_adjustment.create").await, 2);
}

#[tokio::test]
async fn negative_stock_is_written_and_flagged_never_refused() {
    let (f, owner) = shop().await;
    created(
        &f.post(&receipts(1), &owner, &receipt(1, &[(SUGAR, "2", "1000")]))
            .await,
    );
    let lost = f
        .post(&waste(1), &owner, &wasted(30, SUGAR, "3", "spoiled"))
        .await;
    assert_eq!(created(&lost)["isNegativeAfter"], true);
    let read = f.get(&level(1, SUGAR), &owner).await;
    assert_eq!(ok(&read)["onHand"], "-1");
    assert_eq!(ok(&read)["isNegative"], true);
    assert_eq!(ok(&read)["isLow"], false);
    // With no threshold it is still an alert, because it is negative.
    let alerts = f.get(ALERTS, &owner).await;
    let alert = &ok(&alerts)[0];
    assert_eq!(alert["itemId"], id(SUGAR));
    assert_eq!(alert["isNegative"], true);
    assert_eq!(alert["isLow"], false);
    assert_eq!(alert["lowStockThreshold"], Value::Null);
}

#[tokio::test]
async fn the_rules_of_a_receipt_name_the_field_and_the_code() {
    let (mut f, owner) = shop().await;
    let post = async |body: Value| f.post(&receipts(1), &owner, &body).await;

    let mut empty = receipt(1, &[]);
    empty["lines"] = json!([]);
    assert_error(
        &post(empty).await,
        StatusCode::BAD_REQUEST,
        "E-220006",
        "lines",
    );
    let many: Vec<(u32, &str, &str)> = vec![(SUGAR, "1", "1"); 201];
    assert_error(
        &post(receipt(1, &many)).await,
        StatusCode::BAD_REQUEST,
        "E-220006",
        "lines",
    );
    assert_error(
        &post(receipt(
            1,
            &[(SUGAR, "1", "1"), (MILK, "1", "1"), (SUGAR, "2", "1")],
        ))
        .await,
        StatusCode::BAD_REQUEST,
        "E-220006",
        "lines.2.itemId",
    );
    assert_error(
        &post(receipt(1, &[(SUGAR, "0", "1")])).await,
        StatusCode::BAD_REQUEST,
        "E-220003",
        "lines.0.quantity",
    );
    assert_error(
        &post(receipt(1, &[(SUGAR, "1", "1"), (MILK, "-1", "1")])).await,
        StatusCode::BAD_REQUEST,
        "E-220003",
        "lines.1.quantity",
    );
    assert_error(
        &post(receipt(1, &[(SUGAR, "1", "-0.5")])).await,
        StatusCode::BAD_REQUEST,
        "E-220004",
        "lines.0.unitCostAmount",
    );
    bad_body(
        &post(receipt(1, &[(SUGAR, "1.2345", "1")])).await,
        "lines.0.quantity",
    );
    bad_body(
        &post(receipt(1, &[(SUGAR, "1", "1.23456")])).await,
        "lines.0.unitCostAmount",
    );
    bad_body(
        &post(receipt(1, &[(SUGAR, "1e3", "1")])).await,
        "lines.0.quantity",
    );
    bad_body(
        &post(receipt(1, &[(SUGAR, "1234567890", "1")])).await,
        "lines.0.quantity",
    );
    bad_body(
        &post(receipt(1, &[(SUGAR, "1", "12345678901")])).await,
        "lines.0.unitCostAmount",
    );
    for (field, value) in [
        ("reference", json!("")),
        ("note", json!("  ")),
        ("reference", json!("x".repeat(101))),
        ("note", json!("x".repeat(501))),
    ] {
        let mut body = receipt(1, &[(SUGAR, "1", "1")]);
        body[field] = value;
        bad_body(&post(body).await, field);
    }
    let mut body = receipt(1, &[(SUGAR, "1", "1")]);
    body["id"] = json!("not-a-uuid");
    bad_body(&post(body).await, "id");
    // The item rules come after the shape rules, on the line that breaks them.
    assert_error(
        &post(receipt(1, &[(SUGAR, "1", "1"), (900, "1", "1")])).await,
        StatusCode::NOT_FOUND,
        "E-220001",
        "lines.1.itemId",
    );
    assert_error(
        &post(receipt(1, &[(CUP, "1", "1"), (SUGAR, "1", "1")])).await,
        StatusCode::CONFLICT,
        "E-220002",
        "lines.0.itemId",
    );
    assert_eq!(f.count("stock_receipt").await, 0);
    assert_eq!(f.count("stock_movement").await, 0);
    assert_eq!(f.count("stock_level").await, 0);
}

#[tokio::test]
async fn the_rules_of_an_adjustment_and_a_waste_entry() {
    let (mut f, owner) = shop().await;
    let adjust = async |body: Value| f.post(&adjustments(1), &owner, &body).await;
    assert_error(
        &adjust(adjustment(1, SUGAR, "0", "correction")).await,
        StatusCode::BAD_REQUEST,
        "E-220003",
        "quantityDelta",
    );
    assert_error(
        &adjust(adjustment(1, SUGAR, "0.000", "correction")).await,
        StatusCode::BAD_REQUEST,
        "E-220003",
        "quantityDelta",
    );
    bad_body(
        &adjust(adjustment(1, SUGAR, "1.2345", "correction")).await,
        "quantityDelta",
    );
    for reason in ["expired", "refund", "staff_meal"] {
        assert_error(
            &adjust(adjustment(1, SUGAR, "1", reason)).await,
            StatusCode::BAD_REQUEST,
            "E-220005",
            "reason",
        );
    }
    assert_error(
        &adjust(adjustment(1, SUGAR, "1", "other")).await,
        StatusCode::BAD_REQUEST,
        "E-220005",
        "note",
    );
    let mut blank = adjustment(1, SUGAR, "1", "other");
    blank["note"] = json!(" ");
    bad_body(&adjust(blank).await, "note");
    let unknown = adjust(adjustment(1, SUGAR, "1", "bogus")).await;
    assert_eq!(unknown.status, StatusCode::BAD_REQUEST, "{}", unknown.body);
    assert_eq!(unknown.body["errors"][0]["code"], "E-100005");
    assert_error(
        &adjust(adjustment(1, 900, "1", "correction")).await,
        StatusCode::NOT_FOUND,
        "E-220001",
        "itemId",
    );
    assert_error(
        &adjust(adjustment(1, CUP, "1", "correction")).await,
        StatusCode::CONFLICT,
        "E-220002",
        "itemId",
    );
    let mut other = adjustment(2, SUGAR, "1", "other");
    other["note"] = json!("Counted again");
    let made = adjust(other).await;
    assert_eq!(created(&made)["note"], "Counted again");

    let lose = async |body: Value| f.post(&waste(1), &owner, &body).await;
    assert_error(
        &lose(wasted(3, SUGAR, "0", "expired")).await,
        StatusCode::BAD_REQUEST,
        "E-220003",
        "quantity",
    );
    assert_error(
        &lose(wasted(3, SUGAR, "-1", "expired")).await,
        StatusCode::BAD_REQUEST,
        "E-220003",
        "quantity",
    );
    for reason in ["opening_balance", "correction", "refund"] {
        assert_error(
            &lose(wasted(3, SUGAR, "1", reason)).await,
            StatusCode::BAD_REQUEST,
            "E-220005",
            "reason",
        );
    }
    assert_error(
        &lose(wasted(3, SUGAR, "1", "other")).await,
        StatusCode::BAD_REQUEST,
        "E-220005",
        "note",
    );
    assert_error(
        &lose(wasted(3, CUP, "1", "expired")).await,
        StatusCode::CONFLICT,
        "E-220002",
        "itemId",
    );
    assert_eq!(f.count("stock_movement").await, 1);
}

#[tokio::test]
async fn the_quantity_on_hand_stays_inside_its_bounds() {
    let (mut f, owner) = shop().await;
    created(
        &f.post(&receipts(1), &owner, &receipt(1, &[(SUGAR, "1", "1")]))
            .await,
    );
    f.run("update stock_level set on_hand_milli = 999999999999000")
        .await;
    assert_error(
        &f.post(&receipts(1), &owner, &receipt(2, &[(SUGAR, "1", "1")]))
            .await,
        StatusCode::BAD_REQUEST,
        "E-220003",
        "lines.0.quantity",
    );
    assert_error(
        &f.post(
            &adjustments(1),
            &owner,
            &adjustment(3, SUGAR, "1", "correction"),
        )
        .await,
        StatusCode::BAD_REQUEST,
        "E-220003",
        "quantityDelta",
    );
    // The last 0.999 fits.
    let fits = f
        .post(
            &adjustments(1),
            &owner,
            &adjustment(4, SUGAR, "0.999", "correction"),
        )
        .await;
    assert_eq!(created(&fits)["quantityDelta"], "0.999");
    assert_eq!(on_hand(&f, &owner, 1, SUGAR).await.0, "999999999999.999");
    f.run("update stock_level set on_hand_milli = -999999999999000")
        .await;
    assert_error(
        &f.post(&waste(1), &owner, &wasted(5, SUGAR, "1", "expired"))
            .await,
        StatusCode::BAD_REQUEST,
        "E-220003",
        "quantity",
    );
    // Nothing was written by the refused ones.
    assert_eq!(f.count("stock_movement").await, 2);
}

#[tokio::test]
async fn an_ingredient_and_an_archived_item_can_be_stocked() {
    let (mut f, owner) = shop().await;
    f.run(&format!(
        "update item set is_active = false where id = '{}'",
        id(SUGAR)
    ))
    .await;
    let reply = f
        .post(
            &receipts(1),
            &owner,
            &receipt(1, &[(SUGAR, "1", "100"), (BEANS, "1", "100")]),
        )
        .await;
    assert_eq!(created(&reply).as_array().unwrap().len(), 2);
}

// ---- Repeats and ids -----------------------------------------------------------------------

#[tokio::test]
async fn a_repeat_changes_nothing_and_another_body_under_the_id_conflicts() {
    let (mut f, owner) = shop().await;
    let body = receipt(1, &[(SUGAR, "10", "1000"), (MILK, "2", "500")]);
    let first = f.post(&receipts(1), &owner, &body).await;
    let again = f.post(&receipts(1), &owner, &body).await;
    assert_eq!(again.status, StatusCode::OK, "{}", again.body);
    assert_eq!(again.body["result"], first.body["result"]);
    assert_eq!(f.count("stock_movement").await, 2);
    assert_eq!(f.count("stock_receipt").await, 1);
    assert_eq!(f.audit_entries("stock_receipt.create").await, 1);
    assert_eq!(on_hand(&f, &owner, 1, SUGAR).await.0, "10");

    id_conflict(
        &f.post(
            &receipts(1),
            &owner,
            &receipt(1, &[(SUGAR, "11", "1000"), (MILK, "2", "500")]),
        )
        .await,
    );
    id_conflict(
        &f.post(&receipts(1), &owner, &receipt(1, &[(SUGAR, "10", "1000")]))
            .await,
    );
    let mut other_note = body.clone();
    other_note["note"] = json!("Other");
    id_conflict(&f.post(&receipts(1), &owner, &other_note).await);
    // The same id and lines in another outlet is another value.
    id_conflict(&f.post(&receipts(2), &owner, &body).await);
    assert_eq!(f.count("stock_movement").await, 2);

    let adjust = adjustment(20, SUGAR, "-1", "correction");
    let made = f.post(&adjustments(1), &owner, &adjust).await;
    let repeat = f.post(&adjustments(1), &owner, &adjust).await;
    assert_eq!(repeat.status, StatusCode::OK, "{}", repeat.body);
    assert_eq!(repeat.body["result"], made.body["result"]);
    assert_eq!(on_hand(&f, &owner, 1, SUGAR).await.0, "9");
    id_conflict(
        &f.post(
            &adjustments(1),
            &owner,
            &adjustment(20, SUGAR, "-2", "correction"),
        )
        .await,
    );
    id_conflict(
        &f.post(
            &adjustments(1),
            &owner,
            &adjustment(20, SUGAR, "-1", "opening_balance"),
        )
        .await,
    );
    id_conflict(&f.post(&adjustments(2), &owner, &adjust).await);
    // A waste entry with the id of an adjustment is another movement, and one made by a receipt
    // has no hash to repeat.
    id_conflict(
        &f.post(&waste(1), &owner, &wasted(20, SUGAR, "1", "expired"))
            .await,
    );
    let receipt_movement = first.body["result"][0]["id"].as_str().unwrap().to_owned();
    let mut taken = adjustment(20, SUGAR, "-1", "correction");
    taken["id"] = json!(receipt_movement);
    id_conflict(&f.post(&adjustments(1), &owner, &taken).await);
    assert_eq!(on_hand(&f, &owner, 1, SUGAR).await.0, "9");
}

#[tokio::test]
async fn a_twin_posted_at_once_is_applied_once() {
    let (mut f, owner) = shop().await;
    let body = receipt(1, &[(SUGAR, "10", "1000"), (MILK, "2", "500")]);
    let path = receipts(1);
    let (a, b) = tokio::join!(f.post(&path, &owner, &body), f.post(&path, &owner, &body));
    let mut statuses = [a.status, b.status];
    statuses.sort();
    assert_eq!(statuses, [StatusCode::OK, StatusCode::CREATED]);
    assert_eq!(a.body["result"], b.body["result"]);
    assert_eq!(f.count("stock_receipt").await, 1);
    assert_eq!(f.count("stock_movement").await, 2);
    assert_eq!(on_hand(&f, &owner, 1, SUGAR).await.0, "10");

    let adjust = adjustment(20, SUGAR, "-3", "correction");
    let path = adjustments(1);
    let (a, b) = tokio::join!(
        f.post(&path, &owner, &adjust),
        f.post(&path, &owner, &adjust)
    );
    let mut statuses = [a.status, b.status];
    statuses.sort();
    assert_eq!(statuses, [StatusCode::OK, StatusCode::CREATED]);
    assert_eq!(on_hand(&f, &owner, 1, SUGAR).await.0, "7");
    assert_eq!(f.audit_entries("stock_adjustment.create").await, 1);
}

// ---- Locks ---------------------------------------------------------------------------------

// Makes the level of each item, with no movement.
async fn make_levels(f: &Fixture, owner: &SignedIn, items: &[u32]) {
    for item in items {
        ok(&f
            .put(
                &threshold(1, *item),
                owner,
                &json!({"lowStockThreshold": null}),
            )
            .await);
    }
}

fn level_lock(item: u32) -> String {
    format!(
        "select 1 from stock_level where outlet_id = '{}' and item_id = '{}' for update",
        id(1),
        id(item)
    )
}

#[tokio::test]
async fn two_receipts_at_once_do_not_lose_an_update() {
    let (f, owner) = shop().await;
    make_levels(&f, &owner, &[SUGAR]).await;
    let mut held = f.hold(&level_lock(SUGAR)).await;
    let path = receipts(1);
    let (first, second) = (
        receipt(1, &[(SUGAR, "10", "1000")]),
        receipt(2, &[(SUGAR, "10", "2000")]),
    );
    let (a, b, ()) = tokio::join!(
        f.post(&path, &owner, &first),
        f.post(&path, &owner, &second),
        commit_later(&mut held),
    );
    created(&a);
    created(&b);
    assert_eq!(
        on_hand(&f, &owner, 1, SUGAR).await,
        ("20".into(), "1500".into())
    );
    // Whichever went first, the second one saw its result.
    let mut averages = vec![
        created(&a)[0]["averageCostAfterAmount"]
            .as_str()
            .unwrap()
            .to_owned(),
        created(&b)[0]["averageCostAfterAmount"]
            .as_str()
            .unwrap()
            .to_owned(),
    ];
    averages.sort();
    assert!(
        averages == ["1000", "1500"] || averages == ["1500", "2000"],
        "{averages:?}"
    );
}

#[tokio::test]
async fn lines_in_opposite_orders_lock_in_one_order_and_never_deadlock() {
    let (mut f, owner) = shop().await;
    make_levels(&f, &owner, &[SUGAR, MILK]).await;
    // The lower id is locked first, whatever order the lines come in.
    let (first, second) = if id(SUGAR) < id(MILK) {
        (SUGAR, MILK)
    } else {
        (MILK, SUGAR)
    };
    let mut held = f.hold(&level_lock(first)).await;
    let path = receipts(1);
    let (one, two) = (
        receipt(1, &[(first, "1", "100"), (second, "1", "100")]),
        receipt(2, &[(second, "1", "100"), (first, "1", "100")]),
    );
    let (a, b, ()) = tokio::join!(
        f.post(&path, &owner, &one),
        f.post(&path, &owner, &two),
        commit_later(&mut held),
    );
    created(&a);
    created(&b);
    assert_eq!(on_hand(&f, &owner, 1, first).await.0, "2");
    assert_eq!(on_hand(&f, &owner, 1, second).await.0, "2");
    assert_eq!(f.count("stock_movement").await, 4);
}

// ---- Costs are hidden ----------------------------------------------------------------------

#[tokio::test]
async fn every_cost_field_is_null_without_the_cost_permission() {
    let (mut f, owner) = shop().await;
    f.run(
        "update role set permissions = array_remove(permissions, 'costs.view')
           where name = 'Manager'",
    )
    .await;
    let manager = f.add_staff(MANAGER_EMAIL, "Manager", &[]).await;

    let mut replies = vec![
        f.post(
            &receipts(1),
            &manager,
            &receipt(1, &[(SUGAR, "10", "1000")]),
        )
        .await,
        f.post(
            &adjustments(1),
            &manager,
            &adjustment(2, SUGAR, "-1", "correction"),
        )
        .await,
        f.post(&waste(1), &manager, &wasted(3, SUGAR, "1", "expired"))
            .await,
        // The repeats too.
        f.post(
            &receipts(1),
            &manager,
            &receipt(1, &[(SUGAR, "10", "1000")]),
        )
        .await,
        f.post(
            &adjustments(1),
            &manager,
            &adjustment(2, SUGAR, "-1", "correction"),
        )
        .await,
        f.put(
            &threshold(1, SUGAR),
            &manager,
            &json!({"lowStockThreshold": "100"}),
        )
        .await,
        f.get(&levels(1), &manager).await,
        f.get(&level(1, SUGAR), &manager).await,
        f.get(&movements(1), &manager).await,
        f.get(ALERTS, &manager).await,
    ];
    replies.push(
        f.get(&format!("{}?type=waste", movements(1)), &manager)
            .await,
    );
    let mut seen = 0;
    for reply in &replies {
        assert!(
            matches!(reply.status, StatusCode::OK | StatusCode::CREATED),
            "{}",
            reply.body
        );
        let mut found = Vec::new();
        cost_fields(&reply.body, &mut found);
        for (key, value) in &found {
            assert_eq!(**value, Value::Null, "{key} in {}", reply.body);
        }
        seen += found.len();
    }
    assert!(seen >= 20, "the walk found only {seen} cost fields");

    // The owner sees the same data with the costs.
    let all = f.get(&movements(1), &owner).await;
    let mut found = Vec::new();
    cost_fields(&all.body, &mut found);
    assert_eq!(found.len(), 9);
    assert!(found.iter().all(|(_, value)| !value.is_null()));
    assert_eq!(
        ok(&f.get(&level(1, SUGAR), &owner).await)["averageCostAmount"],
        "1000"
    );
}

// ---- Who may and where ---------------------------------------------------------------------

#[tokio::test]
async fn the_permission_the_scope_the_subscription_and_the_outlet_state_are_checked() {
    let (mut f, owner) = shop().await;
    created(
        &f.post(&receipts(2), &owner, &receipt(1, &[(SUGAR, "1", "100")]))
            .await,
    );
    let manager = f
        .add_staff(MANAGER_EMAIL, "Manager", &[id(1).as_str()])
        .await;
    let cashier = f.add_staff(CASHIER_EMAIL, "Cashier", &[]).await;

    // The manager works in outlet 1 only.
    created(
        &f.post(&receipts(1), &manager, &receipt(2, &[(SUGAR, "1", "100")]))
            .await,
    );
    out_of_scope(
        &f.post(&receipts(2), &manager, &receipt(3, &[(SUGAR, "1", "100")]))
            .await,
    );
    out_of_scope(
        &f.post(
            &adjustments(2),
            &manager,
            &adjustment(4, SUGAR, "1", "correction"),
        )
        .await,
    );
    out_of_scope(
        &f.post(&waste(2), &manager, &wasted(5, SUGAR, "1", "expired"))
            .await,
    );
    out_of_scope(&f.get(&levels(2), &manager).await);
    out_of_scope(&f.get(&level(2, SUGAR), &manager).await);
    out_of_scope(&f.get(&movements(2), &manager).await);
    out_of_scope(
        &f.put(
            &threshold(2, SUGAR),
            &manager,
            &json!({"lowStockThreshold": null}),
        )
        .await,
    );
    out_of_scope(
        &f.get(&format!("{ALERTS}?outletId={}", id(2)), &manager)
            .await,
    );
    let unknown = f.get(&levels(9), &manager).await;
    assert_error(&unknown, StatusCode::NOT_FOUND, "E-180001", "_root");
    let unknown = f
        .post(&receipts(9), &owner, &receipt(6, &[(SUGAR, "1", "100")]))
        .await;
    assert_error(&unknown, StatusCode::NOT_FOUND, "E-180001", "_root");

    // A cashier holds no stock permission.
    denied(
        &f.post(&receipts(1), &cashier, &receipt(7, &[(SUGAR, "1", "100")]))
            .await,
    );
    denied(
        &f.post(
            &adjustments(1),
            &cashier,
            &adjustment(8, SUGAR, "1", "correction"),
        )
        .await,
    );
    denied(
        &f.post(&waste(1), &cashier, &wasted(9, SUGAR, "1", "expired"))
            .await,
    );
    denied(
        &f.put(
            &threshold(1, SUGAR),
            &cashier,
            &json!({"lowStockThreshold": null}),
        )
        .await,
    );
    denied(&f.get(&levels(1), &cashier).await);
    denied(&f.get(&level(1, SUGAR), &cashier).await);
    denied(&f.get(&movements(1), &cashier).await);
    denied(&f.get(ALERTS, &cashier).await);

    // An archived outlet still reads and refuses every write.
    f.run(&format!(
        "update outlet set archived_at = now() where id = '{}'",
        id(2)
    ))
    .await;
    for reply in [
        f.post(&receipts(2), &owner, &receipt(10, &[(SUGAR, "1", "100")]))
            .await,
        f.post(
            &adjustments(2),
            &owner,
            &adjustment(11, SUGAR, "1", "correction"),
        )
        .await,
        f.post(&waste(2), &owner, &wasted(12, SUGAR, "1", "expired"))
            .await,
        f.put(
            &threshold(2, SUGAR),
            &owner,
            &json!({"lowStockThreshold": "1"}),
        )
        .await,
    ] {
        assert_error(&reply, StatusCode::CONFLICT, "E-180004", "_root");
    }
    ok(&f.get(&levels(2), &owner).await);
    ok(&f.get(&level(2, SUGAR), &owner).await);
    ok(&f.get(&movements(2), &owner).await);

    // A lapsed tenant reads and cannot write.
    f.run("update subscription set trial_ends_at = now() - interval '8 days'")
        .await;
    for reply in [
        f.post(&receipts(1), &owner, &receipt(13, &[(SUGAR, "1", "100")]))
            .await,
        f.post(
            &adjustments(1),
            &owner,
            &adjustment(14, SUGAR, "1", "correction"),
        )
        .await,
        f.post(&waste(1), &owner, &wasted(15, SUGAR, "1", "expired"))
            .await,
        f.put(
            &threshold(1, SUGAR),
            &owner,
            &json!({"lowStockThreshold": "1"}),
        )
        .await,
    ] {
        assert_error(&reply, StatusCode::FORBIDDEN, "E-100010", "_root");
    }
    ok(&f.get(&levels(1), &owner).await);
    ok(&f.get(&level(1, SUGAR), &owner).await);
    ok(&f.get(&movements(1), &owner).await);
    ok(&f.get(ALERTS, &owner).await);
}

// ---- Levels --------------------------------------------------------------------------------

#[tokio::test]
async fn levels_are_listed_filtered_sorted_and_paged() {
    let (mut f, owner) = shop().await;
    created(
        &f.post(
            &receipts(1),
            &owner,
            &receipt(
                1,
                &[
                    (SUGAR, "10", "1000"),
                    (MILK, "2", "500"),
                    (BEANS, "7.5", "90"),
                ],
            ),
        )
        .await,
    );
    created(
        &f.post(&waste(1), &owner, &wasted(2, BEANS, "9", "spoiled"))
            .await,
    );
    ok(&f
        .put(
            &threshold(1, MILK),
            &owner,
            &json!({"lowStockThreshold": "2"}),
        )
        .await);

    let all = f.get(&levels(1), &owner).await;
    assert_eq!(column(ok(&all), "itemName"), ["Beans", "Milk", "Sugar"]);
    assert_eq!(all.body["meta"]["total"], 3);
    let beans = &ok(&all)[0];
    assert_eq!(beans["onHand"], "-1.5");
    assert_eq!(beans["isNegative"], true);
    assert_eq!(beans["unit"], "pcs");
    assert_eq!(beans["averageCostAmount"], "90");
    let milk = &ok(&all)[1];
    assert_eq!(milk["lowStockThreshold"], "2");
    assert_eq!(milk["isLow"], true);

    let low = f.get(&format!("{}?status=low", levels(1)), &owner).await;
    assert_eq!(column(ok(&low), "itemName"), ["Beans", "Milk"]);
    let negative = f
        .get(&format!("{}?status=negative", levels(1)), &owner)
        .await;
    assert_eq!(column(ok(&negative), "itemName"), ["Beans"]);
    let search = f.get(&format!("{}?search=SUG", levels(1)), &owner).await;
    assert_eq!(column(ok(&search), "itemName"), ["Sugar"]);
    // The characters LIKE reads are plain text.
    for text in ["%25", "_", "%25ugar"] {
        let none = f.get(&format!("{}?search={text}", levels(1)), &owner).await;
        assert_eq!(ok(&none), &json!([]), "{text}");
    }
    let by_quantity = f.get(&format!("{}?sort=onHand", levels(1)), &owner).await;
    assert_eq!(
        column(ok(&by_quantity), "itemName"),
        ["Beans", "Milk", "Sugar"]
    );
    let by_quantity = f.get(&format!("{}?sort=-onHand", levels(1)), &owner).await;
    assert_eq!(
        column(ok(&by_quantity), "itemName"),
        ["Sugar", "Milk", "Beans"]
    );
    let descending = f
        .get(&format!("{}?sort=-itemName", levels(1)), &owner)
        .await;
    assert_eq!(
        column(ok(&descending), "itemName"),
        ["Sugar", "Milk", "Beans"]
    );
    let page = f
        .get(&format!("{}?pageSize=2&page=2", levels(1)), &owner)
        .await;
    assert_eq!(column(ok(&page), "itemName"), ["Sugar"]);
    assert_eq!(page.body["meta"]["total"], 3);
    for query in ["sort=price", "status=huge", "page=0", "pageSize=201"] {
        invalid_query(&f.get(&format!("{}?{query}", levels(1)), &owner).await);
    }

    // An item that stops being stocked keeps its level and its ledger, and takes no more writes.
    f.run(&format!(
        "update item set is_stocked = false where id = '{}'",
        id(SUGAR)
    ))
    .await;
    assert_eq!(
        ok(&f.get(&levels(1), &owner).await)
            .as_array()
            .unwrap()
            .len(),
        3
    );
    assert_eq!(ok(&f.get(&level(1, SUGAR), &owner).await)["onHand"], "10");
    let movements_of = f
        .get(&format!("{}?itemId={}", movements(1), id(SUGAR)), &owner)
        .await;
    assert_eq!(ok(&movements_of).as_array().unwrap().len(), 1);
    assert_error(
        &f.post(&receipts(1), &owner, &receipt(3, &[(SUGAR, "1", "1")]))
            .await,
        StatusCode::CONFLICT,
        "E-220002",
        "lines.0.itemId",
    );
    assert_error(
        &f.put(
            &threshold(1, SUGAR),
            &owner,
            &json!({"lowStockThreshold": "1"}),
        )
        .await,
        StatusCode::CONFLICT,
        "E-220002",
        "itemId",
    );
    f.run(&format!(
        "update item set is_stocked = true where id = '{}'",
        id(SUGAR)
    ))
    .await;

    // No level, or no such item.
    for item in [CUP, 900] {
        assert_error(
            &f.get(&level(1, item), &owner).await,
            StatusCode::NOT_FOUND,
            "E-220001",
            "itemId",
        );
    }
}

#[tokio::test]
async fn the_threshold_is_set_changed_and_removed() {
    let (mut f, owner) = shop().await;
    assert_eq!(f.count("stock_level").await, 0);
    let set = f
        .put(
            &threshold(1, SUGAR),
            &owner,
            &json!({"lowStockThreshold": "5.5"}),
        )
        .await;
    let read = ok(&set);
    assert_eq!(read["lowStockThreshold"], "5.5");
    // Made at zero, which is under the threshold.
    assert_eq!(read["onHand"], "0");
    assert_eq!(read["averageCostAmount"], "0");
    assert_eq!(read["isLow"], true);
    assert_eq!(f.count("stock_level").await, 1);
    assert_eq!(f.audit_entries("stock_level.update").await, 1);
    let (before, after) = f.audit_values("stock_level.update").await;
    assert_eq!(
        before,
        Some(json!({"outletId": id(1), "lowStockThreshold": null}))
    );
    assert_eq!(
        after,
        Some(json!({"outletId": id(1), "lowStockThreshold": "5.5"}))
    );
    let entity: String = f
        .scalar("select entity_id::text from audit_event where action = 'stock_level.update'")
        .await;
    assert_eq!(entity, id(SUGAR));

    // The same value writes nothing.
    ok(&f
        .put(
            &threshold(1, SUGAR),
            &owner,
            &json!({"lowStockThreshold": "5.50"}),
        )
        .await);
    assert_eq!(f.audit_entries("stock_level.update").await, 1);
    let changed = f
        .put(
            &threshold(1, SUGAR),
            &owner,
            &json!({"lowStockThreshold": "0"}),
        )
        .await;
    assert_eq!(ok(&changed)["lowStockThreshold"], "0");
    assert_eq!(ok(&changed)["isLow"], true);
    assert_eq!(f.audit_entries("stock_level.update").await, 2);
    let removed = f
        .put(
            &threshold(1, SUGAR),
            &owner,
            &json!({"lowStockThreshold": null}),
        )
        .await;
    assert_eq!(ok(&removed)["lowStockThreshold"], Value::Null);
    assert_eq!(ok(&removed)["isLow"], false);
    let absent = f.put(&threshold(1, SUGAR), &owner, &json!({})).await;
    assert_eq!(ok(&absent)["lowStockThreshold"], Value::Null);
    assert_eq!(f.audit_entries("stock_level.update").await, 3);

    // A missing level with no threshold is made and not recorded.
    ok(&f
        .put(
            &threshold(1, MILK),
            &owner,
            &json!({"lowStockThreshold": null}),
        )
        .await);
    assert_eq!(f.count("stock_level").await, 2);
    assert_eq!(f.audit_entries("stock_level.update").await, 3);

    assert_error(
        &f.put(
            &threshold(1, SUGAR),
            &owner,
            &json!({"lowStockThreshold": "-1"}),
        )
        .await,
        StatusCode::BAD_REQUEST,
        "E-220003",
        "lowStockThreshold",
    );
    bad_body(
        &f.put(
            &threshold(1, SUGAR),
            &owner,
            &json!({"lowStockThreshold": "1.2345"}),
        )
        .await,
        "lowStockThreshold",
    );
    let number = f
        .put(
            &threshold(1, SUGAR),
            &owner,
            &json!({"lowStockThreshold": 5}),
        )
        .await;
    assert_eq!(number.status, StatusCode::BAD_REQUEST, "{}", number.body);
    assert_eq!(number.body["errors"][0]["code"], "E-100005");
    assert_error(
        &f.put(
            &threshold(1, CUP),
            &owner,
            &json!({"lowStockThreshold": "1"}),
        )
        .await,
        StatusCode::CONFLICT,
        "E-220002",
        "itemId",
    );
    assert_error(
        &f.put(
            &threshold(1, 900),
            &owner,
            &json!({"lowStockThreshold": "1"}),
        )
        .await,
        StatusCode::NOT_FOUND,
        "E-220001",
        "itemId",
    );
    assert_eq!(f.count("stock_level").await, 2);
}

#[tokio::test]
async fn alerts_list_the_low_and_negative_items_of_the_outlets_in_scope() {
    let (mut f, owner) = shop().await;
    for outlet in [1, 2] {
        created(
            &f.post(
                &receipts(outlet),
                &owner,
                &receipt(
                    outlet * 10,
                    &[
                        (SUGAR, "10", "100"),
                        (MILK, "10", "100"),
                        (BEANS, "10", "100"),
                    ],
                ),
            )
            .await,
        );
    }
    // Sugar is low in both outlets, Milk is under no threshold, Beans is negative in outlet 2.
    for outlet in [1, 2] {
        ok(&f
            .put(
                &threshold(outlet, SUGAR),
                &owner,
                &json!({"lowStockThreshold": "10"}),
            )
            .await);
        ok(&f
            .put(
                &threshold(outlet, MILK),
                &owner,
                &json!({"lowStockThreshold": "9"}),
            )
            .await);
    }
    created(
        &f.post(&waste(2), &owner, &wasted(50, BEANS, "11", "expired"))
            .await,
    );

    let all = f.get(ALERTS, &owner).await;
    let rows = ok(&all).as_array().unwrap();
    let keys: Vec<(&str, &str)> = rows
        .iter()
        .map(|row| {
            (
                row["itemName"].as_str().unwrap(),
                row["outletId"].as_str().unwrap(),
            )
        })
        .collect();
    let (one, two) = (id(1), id(2));
    assert_eq!(
        keys,
        [
            ("Sugar", one.as_str()),
            ("Beans", two.as_str()),
            ("Sugar", two.as_str())
        ]
    );
    assert_eq!(all.body["meta"]["total"], 3);
    assert_eq!(rows[0]["isLow"], true);
    assert_eq!(rows[0]["lowStockThreshold"], "10");
    assert_eq!(rows[0]["onHand"], "10");
    assert_eq!(rows[1]["isNegative"], true);
    assert_eq!(rows[1]["onHand"], "-1");

    let one_outlet = f.get(&format!("{ALERTS}?outletId={}", id(1)), &owner).await;
    assert_eq!(ok(&one_outlet).as_array().unwrap().len(), 1);
    let page = f.get(&format!("{ALERTS}?pageSize=2&page=2"), &owner).await;
    assert_eq!(column(ok(&page), "itemName"), ["Sugar"]);
    assert_eq!(page.body["meta"]["total"], 3);
    invalid_query(&f.get(&format!("{ALERTS}?outletId=nope"), &owner).await);

    // Scope: a manager of outlet 1 sees outlet 1 only.
    let manager = f
        .add_staff(MANAGER_EMAIL, "Manager", &[id(1).as_str()])
        .await;
    assert_eq!(
        ok(&f.get(ALERTS, &manager).await).as_array().unwrap().len(),
        1
    );
    out_of_scope(
        &f.get(&format!("{ALERTS}?outletId={}", id(2)), &manager)
            .await,
    );
    assert_error(
        &f.get(&format!("{ALERTS}?outletId={}", id(99)), &manager)
            .await,
        StatusCode::NOT_FOUND,
        "E-180001",
        "_root",
    );

    // An item that is off the shelf, no longer stocked, or in an archived outlet is left out.
    f.run(&format!(
        "update item set is_active = false where id = '{}'",
        id(BEANS)
    ))
    .await;
    f.run(&format!(
        "update item set is_stocked = false where id = '{}'",
        id(SUGAR)
    ))
    .await;
    assert_eq!(ok(&f.get(ALERTS, &owner).await), &json!([]));
    f.run(&format!(
        "update item set is_stocked = true where id = '{}'",
        id(SUGAR)
    ))
    .await;
    f.run(&format!(
        "update outlet set archived_at = now() where id = '{}'",
        id(2)
    ))
    .await;
    let left = f.get(ALERTS, &owner).await;
    assert_eq!(column(ok(&left), "outletId"), [id(1)]);
}

// ---- The ledger ----------------------------------------------------------------------------

#[tokio::test]
async fn the_ledger_is_filtered_and_paged_without_skipping_rows_of_one_instant() {
    let (mut f, owner) = shop().await;
    // Three rows of one receipt share an instant, so the order falls back on the id.
    created(
        &f.post(
            &receipts(1),
            &owner,
            &receipt(
                1,
                &[
                    (SUGAR, "10", "100"),
                    (MILK, "10", "100"),
                    (BEANS, "10", "100"),
                ],
            ),
        )
        .await,
    );
    created(
        &f.post(&waste(1), &owner, &wasted(2, SUGAR, "1", "expired"))
            .await,
    );
    created(
        &f.post(&waste(1), &owner, &wasted(3, MILK, "1", "spoiled"))
            .await,
    );
    created(
        &f.post(
            &adjustments(1),
            &owner,
            &adjustment(4, BEANS, "2", "opening_balance"),
        )
        .await,
    );
    created(
        &f.post(&receipts(2), &owner, &receipt(5, &[(SUGAR, "1", "100")]))
            .await,
    );

    let all = f.get(&movements(1), &owner).await;
    assert_eq!(ok(&all).as_array().unwrap().len(), 6);
    assert_eq!(all.body["meta"]["hasMore"], false);
    assert_eq!(all.body["meta"]["nextCursor"], Value::Null);
    // The newest first, and the outlet 2 row is not there.
    let newest: Vec<&str> = column(ok(&all), "occurredAt");
    let mut sorted = newest.clone();
    sorted.sort();
    sorted.reverse();
    assert_eq!(newest, sorted);
    assert!(
        ok(&all)
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row["outletId"] == id(1))
    );

    for order in ["-occurredAt", "occurredAt"] {
        let mut seen = Vec::new();
        let mut cursor = String::new();
        loop {
            let page = f
                .get(
                    &format!("{}?limit=2&sort={order}{cursor}", movements(1)),
                    &owner,
                )
                .await;
            seen.extend(column(ok(&page), "id").into_iter().map(str::to_owned));
            if page.body["meta"]["hasMore"] != true {
                break;
            }
            cursor = format!(
                "&cursor={}",
                page.body["meta"]["nextCursor"].as_str().unwrap()
            );
        }
        assert_eq!(seen.len(), 6, "{order}");
        assert_eq!(seen.iter().collect::<BTreeSet<_>>().len(), 6, "{order}");
    }

    let waste_log = f.get(&format!("{}?type=waste", movements(1)), &owner).await;
    assert_eq!(ok(&waste_log).as_array().unwrap().len(), 2);
    let expired = f
        .get(
            &format!("{}?type=waste&reason=expired", movements(1)),
            &owner,
        )
        .await;
    assert_eq!(column(ok(&expired), "id"), [id(2)]);
    let item_rows = f
        .get(&format!("{}?itemId={}", movements(1), id(SUGAR)), &owner)
        .await;
    assert_eq!(ok(&item_rows).as_array().unwrap().len(), 2);
    let nobody = f
        .get(&format!("{}?itemId={}", movements(1), id(900)), &owner)
        .await;
    assert_eq!(ok(&nobody), &json!([]));

    // The business date of the rows is the outlet's day, whatever today is.
    let day: String = f
        .scalar(&format!(
            "select max(business_date)::text from stock_movement where outlet_id = '{}'",
            id(1)
        ))
        .await;
    let on_day = f
        .get(
            &format!(
                "{}?businessDateFrom={day}&businessDateTo={day}",
                movements(1)
            ),
            &owner,
        )
        .await;
    assert_eq!(ok(&on_day).as_array().unwrap().len(), 6);
    f.run("update stock_movement set business_date = date '2020-01-10' where type = 'waste'")
        .await;
    let before = f
        .get(
            &format!("{}?businessDateTo=2020-01-10", movements(1)),
            &owner,
        )
        .await;
    assert_eq!(ok(&before).as_array().unwrap().len(), 2);
    let after = f
        .get(
            &format!("{}?businessDateFrom=2020-01-11", movements(1)),
            &owner,
        )
        .await;
    assert_eq!(ok(&after).as_array().unwrap().len(), 4);

    for query in [
        "businessDateFrom=2026-02-01&businessDateTo=2026-01-01",
        "businessDateFrom=2026-02-30",
        "businessDateFrom=today",
        "businessDateTo=2026-1-1",
        "type=huge",
        "reason=huge",
        "sort=price",
        "limit=0",
        "limit=201",
        "itemId=nope",
    ] {
        invalid_query(&f.get(&format!("{}?{query}", movements(1)), &owner).await);
    }
    assert_error(
        &f.get(&format!("{}?cursor=garbage", movements(1)), &owner)
            .await,
        StatusCode::BAD_REQUEST,
        "E-100011",
        "cursor",
    );
}

#[tokio::test]
async fn the_item_name_of_a_movement_is_the_name_now() {
    let (mut f, owner) = shop().await;
    created(
        &f.post(&receipts(1), &owner, &receipt(1, &[(SUGAR, "1", "100")]))
            .await,
    );
    f.run(&format!(
        "update item set name = 'Gula' where id = '{}'",
        id(SUGAR)
    ))
    .await;
    let list = f.get(&movements(1), &owner).await;
    assert_eq!(column(ok(&list), "itemName"), ["Gula"]);
    assert_eq!(
        ok(&f.get(&level(1, SUGAR), &owner).await)["itemName"],
        "Gula"
    );
}

#[tokio::test]
async fn a_twin_that_finds_the_room_used_up_still_gets_the_repeat() {
    let (mut f, owner) = shop().await;
    make_levels(&f, &owner, &[SUGAR]).await;
    f.run("update stock_level set on_hand_milli = 999999999999994")
        .await;
    let mut held = f.hold(&level_lock(SUGAR)).await;
    let path = adjustments(1);
    let body = adjustment(1, SUGAR, "0.005", "correction");
    let (a, b, ()) = tokio::join!(
        f.post(&path, &owner, &body),
        f.post(&path, &owner, &body),
        commit_later(&mut held),
    );
    let mut statuses = [a.status, b.status];
    statuses.sort();
    assert_eq!(statuses, [StatusCode::OK, StatusCode::CREATED]);
    assert_eq!(on_hand(&f, &owner, 1, SUGAR).await.0, "999999999999.999");
    assert_eq!(f.count("stock_movement").await, 1);
}
