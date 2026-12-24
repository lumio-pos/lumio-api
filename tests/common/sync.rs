// What the tests of `pushOperations` and `pullChanges` share: the requests of a cashier device and
// an operation to push.

use axum::{
    body::Body,
    http::{Request, header},
};
use serde_json::{Value, json};

use super::{
    EMAIL, Reply, SignedIn,
    device::{KEY_A, Till},
    fixture::{Fixture, id, ok},
    send,
};

pub const PUSH: &str = "/sync/push";
pub const PULL: &str = "/sync/pull";
pub const APP_HEADER: &str = "x-lumio-app";
// The device clock of every operation the tests make.
pub const NOW: &str = "2026-12-20T09:00:00.000Z";

// The results of a push, which must have answered 200.
pub fn results(reply: &Reply) -> &Vec<Value> {
    ok(reply)["results"].as_array().unwrap()
}

pub fn statuses(reply: &Reply) -> Vec<&str> {
    results(reply)
        .iter()
        .map(|result| result["status"].as_str().unwrap())
        .collect()
}

// The code and the field of the one error of a result.
pub fn error(result: &Value) -> (&str, &str) {
    let errors = result["errors"].as_array().unwrap();
    assert_eq!(errors.len(), 1, "{result}");
    (
        errors[0]["code"].as_str().unwrap(),
        errors[0]["field"].as_str().unwrap(),
    )
}

// The flags of one result, and of every result of a push, which must all be applied.
pub fn flags_of(result: &Value) -> Vec<&str> {
    result["flags"]
        .as_array()
        .unwrap()
        .iter()
        .map(|flag| flag.as_str().unwrap())
        .collect()
}

pub fn flags(reply: &Reply) -> Vec<Vec<&str>> {
    results(reply).iter().map(flags_of).collect()
}

// A sync request with the device credential, and the app header when there is one.
pub fn sync_post(path: &str, access: &str, app: Option<&str>, body: String) -> Request<Body> {
    let mut builder = Request::post(path)
        .header(header::AUTHORIZATION, format!("Bearer {access}"))
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(app) = app {
        builder = builder.header(APP_HEADER, app);
    }
    builder.body(Body::from(body)).unwrap()
}

impl Till {
    pub fn body(&self, cursor: Option<&str>, limit: i64) -> Value {
        json!({
            "deviceEpoch": self.device.epoch,
            "clientVersion": "1.4.2",
            "cursor": cursor,
            "limit": limit,
        })
    }
}

pub fn push_body(till: &Till, operations: &[Value], pending: i64) -> Value {
    json!({
        "deviceEpoch": till.device.epoch,
        "clientVersion": "1.4.2",
        "operations": operations,
        "pendingOperationCount": pending,
    })
}

// A staff lock report that only a timed lock says, so it changes nothing but the log.
pub fn op(epoch: &str, sequence: i64, number: u32) -> Value {
    json!({
        "id": id(number),
        "createdEpoch": epoch,
        "sequence": sequence,
        "type": "staff_lock.report",
        "version": 1,
        "createdAt": NOW,
        "staffLockReport": {
            "id": id(number + 5000),
            "staffId": id(20),
            "event": "timed_lock",
            "failedAttempts": 3,
            "occurredAt": NOW,
        },
    })
}

// A UTF-8 text of 1 MiB less what `sync_quarantine.stored_bytes` adds: 1 KiB and two quotes.
const MIB_TEXT: usize = 1024 * 1024 - 1024 - 2;

impl Fixture {
    // Gives the till the quarantined operations that leave 1 byte of the 64 MiB a tenant has.
    pub async fn fill_quarantine(&mut self, till: &Till) {
        self.run(&format!(
            "insert into sync_quarantine
                 (tenant_id, device_id, created_epoch, sequence, op_id, code, operation)
             select tenant_id, id, 'seeded', n, gen_random_uuid(), 'E-200003',
                    to_jsonb(repeat('x', {MIB_TEXT} - (n = 1)::int))
             from device, generate_series(1, 64) n where id = '{}'",
            till.device.device
        ))
        .await;
    }

    pub async fn push_with(&self, access: &str, app: Option<&str>, body: &Value) -> Reply {
        send(&self.app, sync_post(PUSH, access, app, body.to_string())).await
    }

    // For the cashier app on Android.
    pub async fn push(&self, till: &Till, operations: &[Value], pending: i64) -> Reply {
        self.push_with(
            &till.access,
            Some("cashier-android"),
            &push_body(till, operations, pending),
        )
        .await
    }

    pub async fn pull_with(&self, access: &str, app: Option<&str>, body: &Value) -> Reply {
        send(&self.app, sync_post(PULL, access, app, body.to_string())).await
    }

    // One page, for the cashier app on Android with the version in the body.
    pub async fn pull(&self, till: &Till, cursor: Option<&str>, limit: i64) -> Reply {
        self.pull_with(
            &till.access,
            Some("cashier-android"),
            &till.body(cursor, limit),
        )
        .await
    }
}

// What the outlet body of a full pull holds, for the till.
pub async fn outlet_body(f: &Fixture, till: &Till) -> Value {
    let reply = f.pull(till, None, 500).await;
    ok(&reply)["changes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|change| change["entity"] == "outlet")
        .unwrap()["outlet"]
        .clone()
}

// The changes after a cursor, and the cursor after them.
pub async fn outlet_changes(f: &Fixture, till: &Till, cursor: &str) -> (Vec<Value>, String) {
    let reply = f.pull(till, Some(cursor), 500).await;
    let result = ok(&reply);
    let changes = result["changes"].as_array().unwrap().clone();
    (changes, result["nextCursor"].as_str().unwrap().to_owned())
}

pub async fn first_cursor(f: &Fixture, till: &Till) -> String {
    let reply = f.pull(till, None, 500).await;
    ok(&reply)["nextCursor"].as_str().unwrap().to_owned()
}

// An instant at an offset from the database clock, written as a till writes it.
impl Fixture {
    pub async fn at(&mut self, offset: &str) -> String {
        self.scalar(&format!(
            "select to_char((now() + interval '{offset}') at time zone 'utc',
                            'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"')"
        ))
        .await
    }
}

// What the operations of one till share. The shift number `n` is the id `id(1000 + n)`, and an
// operation is made with the number of its sequence.
#[derive(Clone)]
pub struct Ctx {
    // Added to the sequence for the id of an operation, so two epochs never repeat one.
    pub base: u32,
    pub epoch: String,
    pub staff: String,
    pub at: String,
}

pub fn envelope(ctx: &Ctx, sequence: i64, kind: &str, field: &str, payload: Value) -> Value {
    json!({
        "id": id(ctx.base + sequence as u32),
        "createdEpoch": ctx.epoch,
        "sequence": sequence,
        "type": kind,
        "version": 1,
        "createdAt": NOW,
        field: payload,
    })
}

impl Ctx {
    pub fn open(&self, sequence: i64, shift: u32, opening_float: i64) -> Value {
        envelope(
            self,
            sequence,
            "shift.open",
            "shiftOpen",
            json!({
                "shiftId": id(1000 + shift),
                "openedAt": self.at,
                "openedByStaffId": self.staff,
                "openingFloat": opening_float,
            }),
        )
    }

    // The movement has the id `id(2000 + sequence)`.
    pub fn movement(
        &self,
        sequence: i64,
        shift: u32,
        kind: &str,
        amount: i64,
        note: &str,
    ) -> Value {
        envelope(
            self,
            sequence,
            "cash_movement.create",
            "cashMovementCreate",
            json!({
                "movementId": id(2000 + sequence as u32),
                "shiftId": id(1000 + shift),
                "kind": kind,
                "amount": amount,
                "note": note,
                "createdAt": self.at,
                "createdByStaffId": self.staff,
            }),
        )
    }

    pub fn close(&self, sequence: i64, shift: u32, counted_cash: i64) -> Value {
        envelope(
            self,
            sequence,
            "shift.close",
            "shiftClose",
            json!({
                "shiftId": id(1000 + shift),
                "closedAt": self.at,
                "closedByStaffId": self.staff,
                "countedCash": counted_cash,
            }),
        )
    }
}

// A fixture that is signed in with the outlets named, numbered from 1, and a till enrolled to the
// first one. The staff member of the context is the owner and its clock is an hour ago.
pub async fn till_shop(outlets: &[&str]) -> (Fixture, SignedIn, Till, Ctx) {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    for (index, name) in outlets.iter().enumerate() {
        f.add_outlet(&owner, index as u32 + 1, name).await;
    }
    let till = f.till(&owner, 1, &KEY_A).await;
    let staff: String = f
        .scalar("select id::text from staff order by created_at limit 1")
        .await;
    let at = f.at("-1 hour").await;
    let ctx = Ctx {
        base: 0,
        epoch: till.device.epoch.clone(),
        staff,
        at,
    };
    (f, owner, till, ctx)
}

// The item that the bill sells. A test makes it with `fixture::item`.
pub const COFFEE: u32 = 3001;

impl Ctx {
    pub fn sale(&self, sequence: i64, payload: Value) -> Value {
        envelope(self, sequence, "sale.create", "saleCreate", payload)
    }

    pub fn refund(&self, sequence: i64, payload: Value) -> Value {
        envelope(self, sequence, "refund.create", "refundCreate", payload)
    }
}

// One till with the context of its operations and the sequence of the next one.
pub struct Counter {
    pub till: Till,
    pub ctx: Ctx,
    pub next: i64,
}

pub fn shift_path(n: u32) -> String {
    format!("/shifts/{}", id(1000 + n))
}

// The refund `n` of the sale `sale` that a till made on the first shift, with the id
// `id(8000 + n)`. Each line is (line id number, quantity, amount).
pub fn pushed_refund(
    ctx: &Ctx,
    n: u32,
    sale: u32,
    lines: &[(u32, i32, i64)],
    tender: &str,
    kind: &str,
) -> Value {
    json!({
        "id": id(8000 + n),
        "saleId": id(4000 + sale),
        "shiftId": id(1001),
        "staffId": ctx.staff,
        "refundedAt": ctx.at,
        "reason": "customer_returned",
        "note": null,
        "tenderId": tender,
        "kind": kind,
        "referenceNumber": null,
        "lines": lines
            .iter()
            .map(|(line, quantity, amount)| json!({
                "saleLineId": id(*line),
                "quantity": quantity,
                "amount": amount,
                "stockAction": "return_to_stock",
            }))
            .collect::<Vec<_>>(),
    })
}

// The refund `n` as `createRefund` takes it, with the id `id(8000 + n)`. Each line is (line id
// number, quantity, stock action).
pub fn refund_body(n: u32, lines: &[(u32, i32, &str)], tender: &str, shift: Option<u32>) -> Value {
    json!({
        "id": id(8000 + n),
        "reason": "customer_returned",
        "note": null,
        "lines": lines
            .iter()
            .map(|(line, quantity, action)| json!({
                "saleLineId": id(*line),
                "quantity": quantity,
                "stockAction": action,
            }))
            .collect::<Vec<_>>(),
        "tenderId": tender,
        "referenceNumber": null,
        "shiftId": shift.map(|n| id(1000 + n)),
    })
}

// The payload with the values at the JSON pointers replaced.
pub fn changed(mut payload: Value, changes: &[(&str, Value)]) -> Value {
    for (pointer, value) in changes {
        *payload
            .pointer_mut(pointer)
            .unwrap_or_else(|| panic!("{pointer}")) = value.clone();
    }
    payload
}

// The ids of a cash tender, which every tenant has, and of a QRIS tender made for the test.
pub async fn cash_and_qris(f: &mut Fixture) -> (String, String) {
    let cash: String = f
        .scalar("select id::text from tender where kind = 'cash'")
        .await;
    let qris: String = f
        .scalar(
            "insert into tender (tenant_id, kind, name)
             select tenant_id, 'edc_qris', 'QRIS' from tender limit 1 returning id::text",
        )
        .await;
    (cash, qris)
}

// Makes the tender accepted at the first outlet.
pub async fn accept_tender(f: &mut Fixture, tender: &str) {
    f.run(&format!(
        "insert into outlet_tender (tenant_id, outlet_id, tender_id, position)
         select tenant_id, id, '{tender}', 5 from outlet where id = '{}'",
        id(1)
    ))
    .await;
}

// A clean bill of sale `n` on shift `shift`: two large coffees at 20000 with a Large of 2000 each,
// a member discount of 4000 on the line and PBJT of 10 percent on top, paid 44000 in the cash
// tender with 50000 handed over. Every id and number follows `n`.
pub fn bill(ctx: &Ctx, cash: &str, n: u32, shift: u32) -> Value {
    json!({
        "id": id(4000 + n),
        "shiftId": id(1000 + shift),
        "staffId": ctx.staff,
        "soldAt": ctx.at,
        "orderNumber": "A-017",
        "receiptNumber": format!("A01-{n:06}"),
        "orderNote": null,
        "lines": [{
            "id": id(5000 + n),
            "position": 1,
            "itemId": id(COFFEE),
            "itemName": "Es kopi susu",
            "barcode": null,
            "recipeVersionId": null,
            "quantity": 2,
            "listUnitPrice": 20_000,
            "modifiers": [{
                "modifierId": id(3101),
                "modifierGroupId": id(3102),
                "name": "Large",
                "priceDelta": 2_000,
                "ingredientDeltas": [{"ingredientId": id(3103), "quantity": "-1.5"}],
            }],
            "note": null,
            "taxRatePercent": "10",
            "lineAmount": 44_000,
            "discounts": [{
                "applicationId": id(7000 + n),
                "discountId": id(3201),
                "name": "Member",
                "kind": "amount",
                "scope": "line",
                "origin": "preset",
                "percent": null,
                "amount": 4_000,
                "reason": null,
                "beneficiaryStaffId": null,
            }],
            "netAmount": 40_000,
            "totalAmount": 44_000,
        }],
        "isTaxInclusive": false,
        "taxes": [{
            "taxType": "pbjt",
            "ratePercent": "10",
            "baseAmount": 40_000,
            "amount": 4_000,
        }],
        "itemsAmount": 44_000,
        "discountAmount": 4_000,
        "taxAmount": 4_000,
        "totalAmount": 44_000,
        "tenders": [{
            "id": id(6000 + n),
            "tenderId": cash,
            "kind": "cash",
            "name": "Tunai",
            "amount": 44_000,
            "tenderedAmount": 50_000,
            "referenceNumber": null,
        }],
        "changeAmount": 6_000,
    })
}

// A free sale: no price, no tax and no payment, so the amounts add up whatever the lines hold.
pub fn free_sale(ctx: &Ctx, n: u32, lines: Vec<Value>) -> Value {
    json!({
        "id": id(4000 + n),
        "shiftId": id(1001),
        "staffId": ctx.staff,
        "soldAt": ctx.at,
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

// A free line of the sale with its id, its place, the item, the quantity and the version of the
// recipe, and one option that changes the recipe by `deltas`.
pub fn free_line(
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

// A line of the item with no tax and no discount, at the price.
pub fn plain_line(line_id: u32, position: i32, item: u32, quantity: i64, price: i64) -> Value {
    let amount = json!(price * quantity);
    changed(
        free_line(line_id, position, item, quantity, None, &[]),
        &[
            ("/listUnitPrice", json!(price)),
            ("/lineAmount", amount.clone()),
            ("/netAmount", amount.clone()),
            ("/totalAmount", amount),
        ],
    )
}

// The two lines of a service in the sale `n`: the amount that the shop only hands on, with the id
// `id(5000 + n)`, and the fee, with the id `id(5500 + n)`.
pub fn service_lines(n: u32, item: u32, quantity: i64, amount: i64, fee: i64) -> Vec<Value> {
    let mut passed_on = plain_line(5000 + n, 1, item, quantity, amount);
    passed_on["isPassThrough"] = json!(true);
    vec![passed_on, plain_line(5500 + n, 2, item, quantity, fee)]
}

// The sale `n` of plain lines on the first shift, paid with one payment of the tender.
pub fn paid_sale(ctx: &Ctx, n: u32, lines: Vec<Value>, tender: &str, kind: &str) -> Value {
    let total: i64 = lines
        .iter()
        .map(|line| line["totalAmount"].as_i64().unwrap())
        .sum();
    let mut sale = free_sale(ctx, n, lines);
    sale["itemsAmount"] = json!(total);
    sale["totalAmount"] = json!(total);
    sale["tenders"] = json!([{
        "id": id(6000 + n),
        "tenderId": tender,
        "kind": kind,
        "name": kind,
        "amount": total,
        "tenderedAmount": null,
        "referenceNumber": null,
    }]);
    sale
}
