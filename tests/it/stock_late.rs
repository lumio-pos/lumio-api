// Stock that a till recorded without internet and sends later (`docs/contract/stock.md`, "Records
// that waited"): the time and the day of a record, and a count that leaves alone what moved after
// it. Also goods in with no price. The till gives every record of the past its time, so a test
// builds the day of a shop through the API.

use axum::http::{Method, StatusCode};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::common::{
    Reply, SignedIn, assert_error, bad_body,
    device::{KEY_A, KEY_B, Till},
    fixture::{Fixture, ITEMS, column, commit_once_waiting, created, id, item, ok},
    id_conflict,
    stock::{COUNTS, RECEIPTS, WASTE, count, receipt, records, wasted},
    sync::{Ctx, free_line, free_sale, statuses, till_shop},
    until_waiting,
};

const SUGAR: u32 = 101;
const MILK: u32 = 102;

fn path(outlet: u32, name: &str) -> String {
    format!("/outlets/{}/{name}", id(outlet))
}

// Goods in of one item, at the price or with none.
fn goods(number: u32, item: u32, quantity: &str, price: Option<&str>) -> Value {
    let mut body = receipt(number, &[(item, quantity, "0")]);
    body["lines"][0]["unitCostAmount"] = json!(price);
    body
}

fn at_time(mut body: Value, at: &str) -> Value {
    body["occurredAt"] = json!(at);
    body
}

// The time and the business day that a record got.
fn when(result: &Value) -> (&str, &str) {
    let record = if result.is_array() {
        &result[0]
    } else {
        result
    };
    let at = record.get("countedAt").unwrap_or(&record["occurredAt"]);
    (
        at.as_str().unwrap(),
        record["businessDate"].as_str().unwrap(),
    )
}

// The expected quantity, the difference and its cost of the line of the item.
fn found(result: &Value, item: u32) -> [&str; 3] {
    let lines = result["lines"].as_array().unwrap();
    let line = lines.iter().find(|line| line["itemId"] == id(item));
    ["expectedQuantity", "difference", "differenceCostAmount"]
        .map(|field| line.unwrap()[field].as_str().unwrap())
}

struct Shop {
    f: Fixture,
    owner: SignedIn,
    // Enrolled in the first of two outlets, with a shift that is open for 6 days.
    till: Till,
    ctx: Ctx,
    // Signs the owner in on the till, who sees the costs.
    proof: String,
}

async fn shop() -> Shop {
    let (mut f, owner, till, mut ctx) = till_shop(&["Kedai 1", "Kedai 2"]).await;
    for (number, name) in [(SUGAR, "Sugar"), (MILK, "Milk")] {
        let mut body = item(number, name);
        body["isStocked"] = json!(true);
        created(&f.post(ITEMS, &owner, &body).await);
    }
    let pin = format!("/staff/{}/pin", ctx.staff);
    ok(&f.put(&pin, &owner, &json!({"pin": "482916"})).await);
    let proof = till.acts_for(&ctx.staff, &KEY_A);
    ctx.at = f.at("-6 days").await;
    let opened = f.push(&till, &[ctx.open(1, 1, 0)], 0).await;
    assert_eq!(statuses(&opened), ["applied"]);
    Shop {
        f,
        owner,
        till,
        ctx,
        proof,
    }
}

impl Shop {
    // A record that the till sends for the owner.
    async fn send(&self, name: &str, body: &Value) -> Reply {
        self.send_as(&self.proof, name, body).await
    }

    async fn send_as(&self, proof: &str, name: &str, body: &Value) -> Reply {
        let (path, access) = (path(1, name), &self.till.access);
        self.f
            .call_with_token(Method::POST, &path, access, Some(proof), Some(body))
            .await
    }

    // A record that waited on the till since `offset`, an interval such as `-2 hours`.
    async fn late(&mut self, name: &str, body: Value, offset: &str) -> Reply {
        let at = self.f.at(offset).await;
        self.send(name, &at_time(body, &at)).await
    }

    // 10 sugar at 1000 that came in at `offset`, with the id 1.
    async fn stocked(&mut self, offset: &str) {
        let body = receipt(1, &[(SUGAR, "10", "1000")]);
        created(&self.late(RECEIPTS, body, offset).await);
    }

    // The sale `n` of sugar at `offset`, which the till pushes now. The first one is 1.
    async fn sell(&mut self, n: u32, quantity: i64, offset: &str) {
        let line = free_line(5000 + n, 1, SUGAR, quantity, None, &[]);
        let mut sale = free_sale(&self.ctx, n, vec![line]);
        sale["soldAt"] = json!(self.f.at(offset).await);
        let operation = self.ctx.sale(i64::from(n) + 1, sale);
        let reply = self.f.push(&self.till, &[operation], 0).await;
        assert_eq!(statuses(&reply), ["applied"], "{}", reply.body);
    }

    // What is on hand of the item in the first outlet, and its average cost.
    async fn level(&self, item: u32) -> [String; 2] {
        let path = format!("{}/{}", path(1, "stock-levels"), id(item));
        let reply = self.f.get(&path, &self.owner).await;
        ["onHand", "averageCostAmount"].map(|field| ok(&reply)[field].as_str().unwrap().to_owned())
    }

    async fn on_hand(&self, item: u32) -> String {
        let [on_hand, _] = self.level(item).await;
        on_hand
    }

    // The newest `count` movements, the newest first.
    async fn count_movements(&self) -> Value {
        let path = format!("{}?type=count", path(1, "stock-movements"));
        ok(&self.f.get(&path, &self.owner).await).clone()
    }

    // A time of yesterday on the wall clock of the outlet as the till writes it, and that day.
    async fn yesterday(&mut self, time: &str) -> (String, String) {
        let both: String = self
            .f
            .scalar(&format!(
                "select to_char((day + time '{time}') at time zone 'Asia/Jakarta' at time zone 'utc',
                                'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"') || ' ' || day
                 from (select (now() at time zone 'Asia/Jakarta')::date - 1 as day) d"
            ))
            .await;
        let (at, day) = both.split_once(' ').unwrap();
        (at.to_owned(), day.to_owned())
    }

    // The rows of the three tables that a stock record writes.
    async fn rows(&mut self) -> [i64; 3] {
        [
            self.f.count("stock_receipt").await,
            self.f.count("stock_movement").await,
            self.f.count("stock_count").await,
        ]
    }

    // Gives the stored record the hash of these values, as if it had been made from them.
    async fn set_hash(&mut self, table: &str, number: u32, values: &Value) {
        let hash: String = Sha256::digest(values.to_string())
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        self.f
            .run(&format!(
                "update {table} set create_hash = decode('{hash}', 'hex') where id = '{}'",
                id(number)
            ))
            .await;
    }
}

// ---- The time and the day --------------------------------------------------------------------

#[tokio::test]
async fn a_record_of_the_evening_that_arrives_the_next_morning_is_on_its_own_day() {
    let mut s = shop().await;
    let (at, day) = s.yesterday("21:10").await;
    for (name, body) in records(10, SUGAR) {
        let reply = s.send(name, &at_time(body, &at)).await;
        assert_eq!(when(created(&reply)), (at.as_str(), day.as_str()), "{name}");
    }

    // The ledger of that day has all of them, and shows that they came later.
    let list = path(1, "stock-movements");
    let on_day = format!("{list}?businessDateFrom={day}&businessDateTo={day}");
    let reply = s.f.get(&on_day, &s.owner).await;
    let rows = ok(&reply);
    let mut kinds = column(rows, "type");
    kinds.sort();
    assert_eq!(kinds, ["adjustment", "count", "goods_in", "waste"]);
    let made = column(rows, "createdAt");
    assert!(made.iter().all(|made| *made > at.as_str()));

    // A record with no time is of today.
    let reply = s.send(WASTE, &wasted(20, SUGAR, "1", "expired")).await;
    assert!(when(created(&reply)).1 > day.as_str());
}

#[tokio::test]
async fn the_day_of_a_record_follows_the_cut_off_of_the_outlet() {
    let mut s = shop().await;
    s.f.run("update outlet_business_day set business_day_cutoff = '04:00'")
        .await;
    let (at, day) = s.yesterday("01:30").await;
    let before: String =
        s.f.scalar(&format!("select (date '{day}' - 1)::text"))
            .await;
    let reply = s
        .send(WASTE, &at_time(wasted(10, SUGAR, "1", "expired"), &at))
        .await;
    assert_eq!(when(created(&reply)), (at.as_str(), before.as_str()));
}

#[tokio::test]
async fn a_time_that_cannot_be_right_gives_way_to_the_server_but_refuses_a_count() {
    let mut s = shop().await;
    // Whether a record keeps the time, and whether a count takes it.
    for (index, (offset, is_kept, is_counted)) in [
        ("6 minutes", false, false),
        ("5 minutes", true, true),
        ("-6 days -23 hours -59 minutes", true, true),
        ("-7 days -1 minute", true, false),
        ("-13 days -23 hours -59 minutes", true, false),
        ("-14 days -1 minute", false, false),
    ]
    .into_iter()
    .enumerate()
    {
        let given = s.f.at(offset).await;
        let before = s.f.at("0 seconds").await;
        for (name, body) in records(10 * (index as u32 + 1), SUGAR) {
            let reply = s.send(name, &at_time(body, &given)).await;
            if name == COUNTS && !is_counted {
                bad_body(&reply, "occurredAt");
                continue;
            }
            let (at, _) = when(created(&reply));
            if is_kept {
                assert_eq!(at, given, "{name} {offset}");
            } else {
                let after = s.f.at("0 seconds").await;
                assert!(before.as_str() <= at && at <= after.as_str(), "{name} {at}");
            }
        }
    }
    assert_eq!(s.f.count("stock_count").await, 2);
    assert_eq!(s.f.audit_entries("stock_count.create").await, 2);
}

#[tokio::test]
async fn a_time_that_is_no_instant_in_utc_is_refused_and_writes_nothing() {
    let mut s = shop().await;
    for bad in [
        "2026-12-20T09:00:00+07:00",
        // The right shape for a day and a time that do not exist.
        "2026-13-45T25:61:61Z",
        "0000-01-01T00:00:00Z",
    ] {
        for (name, body) in records(10, SUGAR) {
            bad_body(&s.send(name, &at_time(body, bad)).await, "occurredAt");
        }
    }
    assert_eq!(s.rows().await, [0; 3]);
}

#[tokio::test]
async fn the_back_office_sends_no_time() {
    let mut s = shop().await;
    let at = s.f.at("-1 hour").await;
    for (name, body) in records(10, SUGAR) {
        let late = at_time(body.clone(), &at);
        bad_body(
            &s.f.post(&path(1, name), &s.owner, &late).await,
            "occurredAt",
        );
    }
    assert_eq!(s.rows().await, [0; 3]);
    for (name, mut body) in records(10, SUGAR) {
        body["occurredAt"] = Value::Null;
        created(&s.f.post(&path(1, name), &s.owner, &body).await);
    }
}

// ---- A repeat --------------------------------------------------------------------------------

#[tokio::test]
async fn a_repeat_of_a_record_that_waited_answers_with_the_stored_one() {
    let mut s = shop().await;
    let at = s.f.at("-1 hour").await;
    let other = s.f.at("-2 hours").await;
    for (name, body) in records(10, SUGAR) {
        let late = at_time(body.clone(), &at);
        let first = s.send(name, &late).await;
        created(&first);
        let rows = s.rows().await;
        assert_eq!(ok(&s.send(name, &late).await), &first.body["result"]);
        // Another time or none is another record.
        id_conflict(&s.send(name, &at_time(body.clone(), &other)).await);
        id_conflict(&s.send(name, &body).await);
        assert_eq!(s.rows().await, rows, "{name}");
    }
}

#[tokio::test]
async fn a_repeat_of_an_old_record_answers_with_the_stored_one() {
    let mut s = shop().await;
    let old = s.f.at("-15 days").await;
    let entry = |kind: &str, delta: &str, reason: &str| {
        json!({
            "type": kind, "outletId": id(1), "itemId": id(SUGAR), "quantityDelta": delta,
            "reason": reason, "note": null,
        })
    };
    let stored = [
        (
            "stock_receipt",
            json!({
                "outletId": id(1), "reference": null, "note": null,
                "lines": [{"itemId": id(SUGAR), "quantity": "10", "unitCostAmount": "1000"}],
            }),
        ),
        ("stock_movement", entry("adjustment", "2", "correction")),
        ("stock_movement", entry("waste", "-1", "expired")),
        (
            "stock_count",
            json!({
                "outletId": id(1), "name": null,
                "lines": [{"itemId": id(SUGAR), "countedQuantity": "8"}],
            }),
        ),
    ];
    for (number, ((name, body), (table, values))) in
        (10..).zip(records(10, SUGAR).into_iter().zip(&stored))
    {
        let first = s.send(name, &body).await;
        created(&first);
        // As a till stored it before a record had a time.
        s.set_hash(table, number, values).await;
        assert_eq!(ok(&s.send(name, &body).await), &first.body["result"]);
        let mut with_null = body.clone();
        with_null["occurredAt"] = Value::Null;
        ok(&s.send(name, &with_null).await);
        // As if it had been stored 15 days ago, so its time is outside of the window now.
        let mut values = values.clone();
        values["occurredAt"] = json!(old);
        s.set_hash(table, number, &values).await;
        let again = s.send(name, &at_time(body, &old)).await;
        assert_eq!(ok(&again), &first.body["result"], "{name}");
    }
}

// ---- A late count ----------------------------------------------------------------------------

#[tokio::test]
async fn a_late_count_leaves_a_delivery_that_came_after_it() {
    let mut s = shop().await;
    s.stocked("-5 hours").await;
    let delivery = receipt(2, &[(SUGAR, "5", "1300")]);
    created(&s.late(RECEIPTS, delivery, "-1 hour").await);
    // The same in the other outlet and of another item, which are not of this count.
    let elsewhere = path(2, RECEIPTS);
    let body = receipt(3, &[(SUGAR, "70", "1")]);
    created(&s.f.post(&elsewhere, &s.owner, &body).await);
    created(&s.send(RECEIPTS, &receipt(4, &[(MILK, "90", "1")])).await);

    let at = s.f.at("-3 hours").await;
    let body = at_time(count(10, &[(SUGAR, "8")]), &at);
    let reply = s.send(COUNTS, &body).await;
    let result = created(&reply);
    assert_eq!(result["countedAt"], at);
    // 15 on hand now, less the 5 that came after the count, at the average of now.
    assert_eq!(found(result, SUGAR), ["10", "-2", "-2200"]);
    assert_eq!(result["totalDifferenceCostAmount"], "-2200");
    assert_eq!(s.level(SUGAR).await, ["13", "1100"]);

    let movements = s.count_movements().await;
    let movement = &movements[0];
    assert_eq!(movement["id"], result["lines"][0]["movementId"]);
    assert_eq!(movement["quantityDelta"], "-2");
    assert_eq!(movement["occurredAt"], at);
    assert_eq!(movement["averageCostAfterAmount"], "1100");
    assert_eq!(movement["isNegativeAfter"], false);
}

// The till sends its queue a little more than 7 days after the waste, and the count behind it is not
// 7 days old yet.
#[tokio::test]
async fn waste_that_is_too_old_for_a_count_is_still_before_the_count_behind_it() {
    let mut s = shop().await;
    s.stocked("-8 days").await;
    let body = wasted(2, SUGAR, "1", "expired");
    created(&s.late(WASTE, body, "-7 days -10 minutes").await);
    let body = count(10, &[(SUGAR, "8")]);
    let reply = s.late(COUNTS, body, "-6 days -23 hours").await;
    assert_eq!(found(created(&reply), SUGAR), ["9", "-1", "-1000"]);
    assert_eq!(s.on_hand(SUGAR).await, "8");
}

#[tokio::test]
async fn a_late_count_knows_what_was_sold_before_it_and_after_it() {
    let mut s = shop().await;
    s.stocked("-5 hours").await;
    s.sell(1, 1, "-4 hours").await;
    s.sell(2, 2, "-2 hours").await;
    created(
        &s.late(WASTE, wasted(5, SUGAR, "0.5", "expired"), "-1 hour")
            .await,
    );
    // 9 were there, less 1 that nobody recorded.
    let reply = s.late(COUNTS, count(10, &[(SUGAR, "8")]), "-3 hours").await;
    assert_eq!(found(created(&reply), SUGAR), ["9", "-1", "-1000"]);
    assert_eq!(s.on_hand(SUGAR).await, "5.5");

    // A count with nothing to correct writes no movement.
    let reply = s
        .late(COUNTS, count(11, &[(SUGAR, "8")]), "-150 minutes")
        .await;
    assert_eq!(found(created(&reply), SUGAR), ["8", "0", "0"]);
    assert_eq!(created(&reply)["lines"][0]["movementId"], Value::Null);
    assert_eq!(s.on_hand(SUGAR).await, "5.5");
    assert_eq!(s.count_movements().await.as_array().unwrap().len(), 1);
}

// Why a till sends its queue in the order things happened.
#[tokio::test]
async fn a_sale_from_before_a_count_that_arrives_after_it_goes_off_twice() {
    let mut s = shop().await;
    s.stocked("-5 hours").await;
    // The shelf shows the 8 that the sale left, and the server does not know the sale yet.
    let reply = s.late(COUNTS, count(10, &[(SUGAR, "8")]), "-2 hours").await;
    assert_eq!(found(created(&reply), SUGAR), ["10", "-2", "-2000"]);
    s.sell(1, 2, "-3 hours").await;
    assert_eq!(s.on_hand(SUGAR).await, "6");
    let read = format!("{}/{}", path(1, COUNTS), id(10));
    assert_eq!(
        ok(&s.f.get(&read, &s.owner).await),
        &reply.body["result"],
        "the count keeps its difference"
    );
}

#[tokio::test]
async fn a_late_count_changes_nothing_of_an_item_that_was_counted_after_it() {
    let mut s = shop().await;
    s.stocked("-5 hours").await;
    let milk = receipt(2, &[(MILK, "5", "2000")]);
    created(&s.late(RECEIPTS, milk, "-5 hours").await);
    created(&s.late(COUNTS, count(10, &[(SUGAR, "7")]), "-1 hour").await);

    let late = count(11, &[(SUGAR, "9"), (MILK, "4")]);
    let reply = s.late(COUNTS, late, "-3 hours").await;
    let result = created(&reply);
    // The line says what the count found, and the later count holds the loss.
    assert_eq!(found(result, SUGAR), ["10", "-1", "0"]);
    assert_eq!(found(result, MILK), ["5", "-1", "-2000"]);
    assert_eq!(result["totalDifferenceCostAmount"], "-2000");
    let moved: Vec<bool> = result["lines"]
        .as_array()
        .unwrap()
        .iter()
        .map(|line| line["movementId"].is_string())
        .collect();
    // By name, so milk is the first.
    assert_eq!(moved, [true, false]);
    assert_eq!(s.on_hand(SUGAR).await, "7");
    assert_eq!(s.on_hand(MILK).await, "4");
}

#[tokio::test]
async fn a_later_count_that_found_no_difference_counts_too() {
    let mut s = shop().await;
    s.stocked("-5 hours").await;
    // From the back office, at the time of the server, and a count of the other outlet.
    created(
        &s.f.post(&path(1, COUNTS), &s.owner, &count(10, &[(SUGAR, "10")]))
            .await,
    );
    let reply = s.late(COUNTS, count(11, &[(SUGAR, "9")]), "-3 hours").await;
    assert_eq!(found(created(&reply), SUGAR), ["10", "-1", "0"]);
    assert_eq!(s.on_hand(SUGAR).await, "10");
    assert_eq!(s.count_movements().await, json!([]));

    let elsewhere = count(12, &[(MILK, "3")]);
    created(&s.f.post(&path(2, COUNTS), &s.owner, &elsewhere).await);
    let reply = s.late(COUNTS, count(13, &[(MILK, "2")]), "-3 hours").await;
    assert_eq!(found(created(&reply), MILK), ["0", "2", "0"]);
    assert_eq!(s.on_hand(MILK).await, "2");
}

#[tokio::test]
async fn what_has_the_time_of_a_count_happened_before_it() {
    let mut s = shop().await;
    let at = s.f.at("-1 hour").await;
    let delivery = receipt(1, &[(SUGAR, "10", "1000")]);
    created(&s.send(RECEIPTS, &at_time(delivery, &at)).await);
    let first = at_time(count(10, &[(SUGAR, "8")]), &at);
    let reply = s.send(COUNTS, &first).await;
    assert_eq!(found(created(&reply), SUGAR), ["10", "-2", "-2000"]);
    // The second count of one time is the one that counts.
    let second = at_time(count(11, &[(SUGAR, "9")]), &at);
    let reply = s.send(COUNTS, &second).await;
    assert_eq!(found(created(&reply), SUGAR), ["8", "1", "1000"]);
    assert_eq!(s.on_hand(SUGAR).await, "9");
}

#[tokio::test]
async fn a_late_count_can_leave_less_than_nothing() {
    let mut s = shop().await;
    s.stocked("-5 hours").await;
    s.sell(1, 9, "-1 hour").await;
    let reply = s.late(COUNTS, count(10, &[(SUGAR, "5")]), "-3 hours").await;
    assert_eq!(found(created(&reply), SUGAR), ["10", "-5", "-5000"]);
    assert_eq!(s.on_hand(SUGAR).await, "-4");
    assert_eq!(s.count_movements().await[0]["isNegativeAfter"], true);
}

#[tokio::test]
async fn a_sale_of_a_clock_that_runs_ahead_does_not_come_after_every_count() {
    let mut s = shop().await;
    s.stocked("-5 hours").await;
    s.sell(1, 2, "7 hours").await;
    // The server held the sale 2 hours before the shelf was counted.
    s.f.run(
        "update stock_movement set created_at = now() - interval '3 hours' where type = 'sale'",
    )
    .await;
    let reply = s.late(COUNTS, count(10, &[(SUGAR, "8")]), "-1 hour").await;
    assert_eq!(found(created(&reply), SUGAR), ["8", "0", "0"]);
    assert_eq!(s.on_hand(SUGAR).await, "8");
}

#[tokio::test]
async fn a_late_count_waits_for_a_delivery_that_is_being_stored() {
    let mut s = shop().await;
    s.stocked("-5 hours").await;
    let level = format!(
        "select 1 from stock_level where item_id = '{}' for update",
        id(SUGAR)
    );
    let mut held = s.f.hold(&level).await;
    let mut watch = s.f.db.connect("postgres").await;
    let at = s.f.at("-1 hour").await;
    let late = at_time(count(10, &[(SUGAR, "8")]), &at);
    let (receipts, delivery) = (path(1, RECEIPTS), receipt(2, &[(SUGAR, "5", "1000")]));
    let (stored, counted, ()) = tokio::join!(
        s.f.post(&receipts, &s.owner, &delivery),
        async {
            until_waiting(&mut watch, 1).await;
            s.send(COUNTS, &late).await
        },
        commit_once_waiting(&s.f, &mut held, 2),
    );
    created(&stored);
    assert_eq!(found(created(&counted), SUGAR), ["10", "-2", "-2000"]);
    assert_eq!(s.on_hand(SUGAR).await, "13");
}

#[tokio::test]
async fn a_late_count_warns_of_the_other_devices_that_hold_operations_now() {
    let mut s = shop().await;
    // What this till holds came after the count.
    s.f.push(&s.till, &[], 2).await;
    let other = s.f.till(&s.owner, 1, &KEY_B).await;
    s.f.push(&other, &[], 1).await;
    let reply = s.late(COUNTS, count(10, &[(SUGAR, "8")]), "-2 days").await;
    assert_eq!(created(&reply)["pendingDeviceCount"], 1);

    // The push window of the other one ended an hour ago, and was open when the shelf was counted.
    s.f.run(&format!(
        "update device set revoked_at = now() - interval '7 days 1 hour' where id = '{}'",
        other.device.device
    ))
    .await;
    let reply = s.late(COUNTS, count(11, &[(SUGAR, "8")]), "-2 days").await;
    assert_eq!(created(&reply)["pendingDeviceCount"], 0);
}

// ---- A record that is refused ----------------------------------------------------------------

#[tokio::test]
async fn another_person_can_send_a_record_that_is_refused_for_its_person() {
    let mut s = shop().await;
    let role = s.f.role_id("Cashier").await;
    s.f.create_profile(&s.owner, 41, &role, &[1]).await;
    let pin = format!("/staff/{}/pin", id(41));
    ok(&s.f.put(&pin, &s.owner, &json!({"pin": "482916"})).await);
    let cashier = s.till.acts_for(&id(41), &KEY_A);
    ok(&s.f.deactivate(&s.owner, 41).await);

    let at = s.f.at("-1 hour").await;
    for (name, body) in records(10, SUGAR) {
        let late = at_time(body, &at);
        let refused = s.send_as(&cashier, name, &late).await;
        assert_error(&refused, StatusCode::FORBIDDEN, "E-160007", "_root");
        let reply = s.send(name, &late).await;
        assert_eq!(when(created(&reply)).0, at, "{name}");
    }
    let ledger = s.f.get(&path(1, "stock-movements"), &s.owner).await;
    assert_eq!(
        column(ok(&ledger), "staffId"),
        [s.ctx.staff.as_str(); 4],
        "the person who sent it"
    );
}

#[tokio::test]
async fn a_refused_record_goes_again_with_its_id_once_it_is_corrected() {
    let mut s = shop().await;
    let at = s.f.at("-1 hour").await;
    let lines = [(SUGAR, "10", "1000"), (99, "1", "1000")];
    let refused = s.send(RECEIPTS, &at_time(receipt(10, &lines), &at)).await;
    assert_error(
        &refused,
        StatusCode::NOT_FOUND,
        "E-220001",
        "lines.1.itemId",
    );
    let corrected = at_time(receipt(10, &lines[..1]), &at);
    created(&s.send(RECEIPTS, &corrected).await);
}

// ---- Goods in with no price ------------------------------------------------------------------

#[tokio::test]
async fn goods_with_no_price_come_in_at_the_cost_of_the_item_and_leave_the_average() {
    let s = shop().await;
    let receive = |number, item, quantity, price| {
        let (s, body) = (&s, goods(number, item, quantity, price));
        async move {
            let reply = s.f.post(&path(1, RECEIPTS), &s.owner, &body).await;
            let movement = &created(&reply)[0];
            [
                "unitCostAmount",
                "totalCostAmount",
                "averageCostAfterAmount",
            ]
            .map(|field| movement[field].as_str().unwrap().to_owned())
        }
    };
    // At the average, on a shelf with stock and on one below zero.
    receive(1, SUGAR, "10", Some("1000")).await;
    assert_eq!(receive(2, SUGAR, "5", None).await, ["1000", "5000", "1000"]);
    created(&s.send(WASTE, &wasted(3, SUGAR, "20", "expired")).await);
    assert_eq!(receive(4, SUGAR, "1", None).await, ["1000", "1000", "1000"]);
    assert_eq!(s.level(SUGAR).await, ["-4", "1000"]);

    // With no average the cost is unknown, or the one that somebody typed, and neither becomes the
    // average.
    assert_eq!(receive(5, MILK, "2", None).await, ["0", "0", "0"]);
    s.f.type_cost(&s.owner, MILK, "2800").await;
    assert_eq!(receive(6, MILK, "3", None).await, ["2800", "8400", "0"]);
    assert_eq!(s.level(MILK).await, ["5", "0"]);
    // The first price is mixed with the 5 at their typed cost. A price of 0 is a price.
    assert_eq!(
        receive(7, MILK, "5", Some("3000")).await,
        ["3000", "15000", "2900"]
    );
    assert_eq!(receive(8, MILK, "10", Some("0")).await, ["0", "0", "1450"]);
}

#[tokio::test]
async fn a_price_may_be_left_out_and_is_part_of_a_repeat() {
    let s = shop().await;
    let none = goods(1, SUGAR, "10", None);
    created(&s.send(RECEIPTS, &none).await);
    ok(&s.send(RECEIPTS, &none).await);
    let mut absent = none.clone();
    let line = absent["lines"][0].as_object_mut().unwrap();
    line.remove("unitCostAmount");
    ok(&s.send(RECEIPTS, &absent).await);
    let priced = receipt(1, &[(SUGAR, "10", "0")]);
    id_conflict(&s.send(RECEIPTS, &priced).await);
    assert_eq!(s.level(SUGAR).await, ["10", "0"]);
}
