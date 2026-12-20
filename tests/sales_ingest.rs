// The operation `sale.create` that a cashier device pushes: what is stored as sent, what is
// flagged, what counts in the shift, and what is refused (`docs/contract/sync.md`).

use serde_json::{Value, json};

mod common;
use common::{
    DEVICE_KEY_A, EMAIL, Reply, SignedIn,
    device::{KEY_A, KEY_B, Till, revoke_path},
    fixture::{Fixture, created, id, item, ok},
    sync::{NOW, error, results, statuses},
};

const CASHIER_EMAIL: &str = "agus@warungsiti.example";
const ITEMS: &str = "/api/items";
const SHIFTS: &str = "/api/shifts";
const COFFEE: u32 = 3001;
const BREAD: u32 = 3002;
const TEXT_MAX: usize = 1000;

fn shift_path(number: u32) -> String {
    format!("{SHIFTS}/{}", id(1000 + number))
}

fn close_path(number: u32) -> String {
    format!("{SHIFTS}/{}/close", id(1000 + number))
}

// An instant at an offset from the database clock, written as a till writes it.
impl Fixture {
    async fn at(&mut self, offset: &str) -> String {
        self.scalar(&format!(
            "select to_char((now() + interval '{offset}') at time zone 'utc',
                            'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"')"
        ))
        .await
    }

    // One column of the sale with the number, as text.
    async fn sale_column(&mut self, number: u32, column: &str) -> String {
        self.scalar(&format!(
            "select {column}::text from sale where id = '{}'",
            id(4000 + number)
        ))
        .await
    }

    async fn cash_sales(&mut self, shift: u32) -> i64 {
        self.scalar(&format!(
            "select cash_sales from shift where id = '{}'",
            id(1000 + shift)
        ))
        .await
    }
}

struct Shop {
    f: Fixture,
    owner: SignedIn,
    till: Till,
    ctx: Ctx,
    cash: String,
    qris: String,
}

// What the operations of one till share. The shift number `n` is the id `id(1000 + n)`, and an
// operation is made with the number of its sequence.
#[derive(Clone)]
struct Ctx {
    // Added to the sequence for the id of an operation, so two epochs never repeat one.
    base: u32,
    epoch: String,
    staff: String,
    at: String,
}

fn envelope(ctx: &Ctx, sequence: i64, kind: &str, field: &str, payload: Value) -> Value {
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
    fn open(&self, sequence: i64, shift: u32, opening_float: i64) -> Value {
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

    fn close(&self, sequence: i64, shift: u32, counted_cash: i64) -> Value {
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

    fn sale(&self, sequence: i64, payload: Value) -> Value {
        envelope(self, sequence, "sale.create", "saleCreate", payload)
    }
}

// The payload with the values at the JSON pointers replaced.
fn changed(mut payload: Value, changes: &[(&str, Value)]) -> Value {
    for (pointer, value) in changes {
        *payload
            .pointer_mut(pointer)
            .unwrap_or_else(|| panic!("{pointer}")) = value.clone();
    }
    payload
}

async fn shop() -> Shop {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 1, "Kedai 1").await;
    for (number, name) in [(COFFEE, "Es kopi susu"), (BREAD, "Roti bakar")] {
        created(&f.post(ITEMS, &owner, &item(number, name)).await);
    }
    let till = f.till(&owner, 1, &KEY_A).await;
    let staff: String = f
        .scalar("select id::text from staff order by created_at limit 1")
        .await;
    let at = f.at("-1 hour").await;
    let cash: String = f
        .scalar("select id::text from tender where kind = 'cash'")
        .await;
    let qris: String = f
        .scalar(
            "insert into tender (tenant_id, kind, name)
             select tenant_id, 'edc_qris', 'QRIS' from tender limit 1 returning id::text",
        )
        .await;
    let ctx = Ctx {
        base: 0,
        epoch: till.device.epoch.clone(),
        staff,
        at,
    };
    Shop {
        f,
        owner,
        till,
        ctx,
        cash,
        qris,
    }
}

fn flags_of(result: &Value) -> Vec<&str> {
    result["flags"]
        .as_array()
        .unwrap()
        .iter()
        .map(|flag| flag.as_str().unwrap())
        .collect()
}

fn flags(reply: &Reply) -> Vec<Vec<&str>> {
    results(reply).iter().map(flags_of).collect()
}

impl Shop {
    async fn push(&self, operations: &[Value]) -> Reply {
        self.f.push(&self.till, operations, 0).await
    }

    async fn shift(&self, number: u32) -> Value {
        ok(&self.f.get(&shift_path(number), &self.owner).await).clone()
    }

    // A clean bill of sale `n` on shift `shift`: two large coffees at 20000 with a Large of 2000
    // each, a member discount of 4000 on the line and PBJT of 10 percent on top, paid 44000 in cash
    // with 50000 handed over. Every id and number follows `n`.
    fn bill(&self, n: u32, shift: u32) -> Value {
        json!({
            "id": id(4000 + n),
            "shiftId": id(1000 + shift),
            "staffId": self.ctx.staff,
            "soldAt": self.ctx.at,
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
                "tenderId": self.cash,
                "kind": "cash",
                "name": "Tunai",
                "amount": 44_000,
                "tenderedAmount": 50_000,
                "referenceNumber": null,
            }],
            "changeAmount": 6_000,
        })
    }

    // The same coffees with the tax inside the price: 40000 holds 36364 and 3636.
    fn inclusive(&self, n: u32, shift: u32) -> Value {
        changed(
            self.bill(n, shift),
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

    // An order discount of 1500 split over two lines, of which the second carries no tax.
    fn split(&self, n: u32, shift: u32) -> Value {
        let mut payload = self.bill(n, shift);
        let first = changed(
            payload["lines"][0].clone(),
            &[
                ("/quantity", json!(1)),
                ("/listUnitPrice", json!(10_000)),
                ("/modifiers", json!([])),
                ("/lineAmount", json!(10_000)),
                ("/discounts/0/scope", json!("order")),
                ("/discounts/0/amount", json!(1_000)),
                ("/netAmount", json!(9_000)),
                ("/totalAmount", json!(9_900)),
            ],
        );
        let second = changed(
            first.clone(),
            &[
                ("/id", json!(id(5500 + n))),
                ("/position", json!(2)),
                ("/listUnitPrice", json!(5_000)),
                ("/taxRatePercent", json!(null)),
                ("/lineAmount", json!(5_000)),
                ("/discounts/0/amount", json!(500)),
                ("/netAmount", json!(4_500)),
                ("/totalAmount", json!(4_500)),
            ],
        );
        payload["lines"] = json!([first, second]);
        changed(
            payload,
            &[
                ("/itemsAmount", json!(15_000)),
                ("/discountAmount", json!(1_500)),
                ("/taxAmount", json!(900)),
                ("/totalAmount", json!(14_400)),
                ("/taxes/0/baseAmount", json!(9_000)),
                ("/taxes/0/amount", json!(900)),
                ("/tenders/0/amount", json!(14_400)),
                ("/tenders/0/tenderedAmount", json!(15_000)),
                ("/changeAmount", json!(600)),
            ],
        )
    }

    // A bill discounted to zero: no tax and no tender.
    fn free(&self, n: u32, shift: u32) -> Value {
        changed(
            self.bill(n, shift),
            &[
                ("/lines/0/quantity", json!(1)),
                ("/lines/0/modifiers", json!([])),
                ("/lines/0/lineAmount", json!(20_000)),
                ("/lines/0/discounts/0/amount", json!(20_000)),
                ("/lines/0/netAmount", json!(0)),
                ("/lines/0/totalAmount", json!(0)),
                ("/lines/0/taxRatePercent", json!(null)),
                ("/taxes", json!([])),
                ("/itemsAmount", json!(20_000)),
                ("/discountAmount", json!(20_000)),
                ("/taxAmount", json!(0)),
                ("/totalAmount", json!(0)),
                ("/tenders", json!([])),
                ("/changeAmount", json!(0)),
            ],
        )
    }

    async fn second_till(&self) -> (Till, Ctx) {
        let till = self.f.till(&self.owner, 1, &KEY_B).await;
        let ctx = Ctx {
            base: 500,
            epoch: till.device.epoch.clone(),
            ..self.ctx.clone()
        };
        (till, ctx)
    }
}

// ---- What is stored and what counts ----------------------------------------------------------

#[tokio::test]
async fn a_cash_sale_with_a_split_payment_is_stored_as_sent_and_adds_its_cash_to_the_shift() {
    let mut s = shop().await;
    let c = s.ctx.clone();
    let tenant = s.f.tenant().await;
    let version = s.f.version(&tenant).await;
    let mut bill = s.bill(1, 1);
    bill["lines"][0]["barcode"] = json!("8991234567890");
    bill["orderNote"] = json!("No ice");
    bill["tenders"] = json!([
        {
            "id": id(6001), "tenderId": s.cash, "kind": "cash", "name": "Tunai",
            "amount": 30_000, "tenderedAmount": 50_000, "referenceNumber": null,
        },
        {
            "id": id(6101), "tenderId": s.qris, "kind": "edc_qris", "name": "QRIS",
            "amount": 14_000, "tenderedAmount": null, "referenceNumber": "QR-77",
        },
    ]);
    bill["changeAmount"] = json!(20_000);
    let reply = s.push(&[c.open(1, 1, 100_000), c.sale(2, bill)]).await;
    assert_eq!(statuses(&reply), ["applied"; 2]);
    assert_eq!(flags(&reply), [[""; 0]; 2]);

    assert_eq!(s.f.sale_column(1, "outlet_id").await, id(1));
    assert_eq!(s.f.sale_column(1, "device_id").await, s.till.device.device);
    assert_eq!(s.f.sale_column(1, "status").await, "paid");
    assert_eq!(s.f.sale_column(1, "flags").await, "{}");
    assert_eq!(s.f.sale_column(1, "flag_reasons").await, "{}");
    assert_eq!(s.f.sale_column(1, "order_number").await, "A-017");
    assert_eq!(s.f.sale_column(1, "receipt_number").await, "A01-000001");
    assert_eq!(s.f.sale_column(1, "order_note").await, "No ice");
    assert_eq!(s.f.sale_column(1, "total_amount").await, "44000");
    assert_eq!(s.f.sale_column(1, "change_amount").await, "20000");
    assert_eq!(s.f.sale_column(1, "is_tax_inclusive").await, "false");
    let received: bool = s.f.scalar("select received_at > sold_at from sale").await;
    assert!(received, "the server sets the time it arrived");
    // The outlet has no cut-off, so the business date is the day in its time zone.
    let day: String =
        s.f.sale_column(1, "(sold_at at time zone 'Asia/Jakarta')::date")
            .await;
    assert_eq!(s.f.sale_column(1, "business_date").await, day);

    let line: String =
        s.f.scalar(
            "select concat_ws('|', item_id, item_name, barcode, quantity, list_unit_price,
                              tax_rate_bp, line_amount, net_amount, total_amount, position)
             from sale_line",
        )
        .await;
    assert_eq!(
        line,
        format!(
            "{}|Es kopi susu|8991234567890|2|20000|1000|44000|40000|44000|1",
            id(COFFEE)
        )
    );
    let modifier: String =
        s.f.scalar(
            "select concat_ws('|', ordinal, modifier_id, modifier_group_id, name, price_delta,
                              ingredient_deltas->0->>'ingredientId',
                              ingredient_deltas->0->>'quantity')
             from sale_line_modifier",
        )
        .await;
    assert_eq!(
        modifier,
        format!("0|{}|{}|Large|2000|{}|-1.5", id(3101), id(3102), id(3103))
    );
    let discount: String =
        s.f.scalar(
            "select concat_ws('|', ordinal, application_id, discount_id, name, kind, scope, origin,
                              coalesce(percent_bp::text, 'null'), amount)
             from sale_line_discount",
        )
        .await;
    assert_eq!(
        discount,
        format!(
            "0|{}|{}|Member|amount|line|preset|null|4000",
            id(7001),
            id(3201)
        )
    );
    let tax: String =
        s.f.scalar(
            "select concat_ws('|', ordinal, tax_type, rate_bp, base_amount, amount) from sale_tax",
        )
        .await;
    assert_eq!(tax, "0|pbjt|1000|40000|4000");
    let tenders: String =
        s.f.scalar(
            "select string_agg(concat_ws('|', position, kind, name, amount,
                                         coalesce(tendered_amount::text, 'null'),
                                         coalesce(reference_number, 'null'), fee_amount),
                               ';' order by position)
             from sale_tender",
        )
        .await;
    assert_eq!(
        tenders,
        "0|cash|Tunai|30000|50000|null|0;1|edc_qris|QRIS|14000|null|QR-77|0"
    );

    // Only the cash part counts in the drawer, and the sale leaves the change log alone.
    assert_eq!(s.f.cash_sales(1).await, 30_000);
    assert_eq!(s.shift(1).await["shift"]["expectedCash"], 130_000);
    assert_eq!(s.shift(1).await["shift"]["flags"], json!([]));
    assert_eq!(s.f.version(&tenant).await, version);

    assert_eq!(s.f.audit_entries("sale.create").await, 1);
    let (before, after) = s.f.audit_values("sale.create").await;
    assert_eq!(before, None);
    assert_eq!(
        after,
        Some(json!({
            "shiftId": id(1001),
            "receiptNumber": "A01-000001",
            "totalAmount": 44_000,
            "flags": [],
        }))
    );
    let actors: (bool, bool) = sqlx::query_as(
        "select actor_staff_id is not null, actor_device_id is not null from audit_event
         where action = 'sale.create'",
    )
    .fetch_one(&mut s.f.superuser)
    .await
    .unwrap();
    assert_eq!(actors, (true, true));
}

#[tokio::test]
async fn the_kind_of_a_payment_is_the_kind_the_till_wrote_and_not_the_tender_it_names() {
    let mut s = shop().await;
    let c = s.ctx.clone();
    // The tender row says QRIS, and the snapshot on the sale says cash, so it is cash.
    let as_cash = changed(s.bill(1, 1), &[("/tenders/0/tenderId", json!(s.qris))]);
    // The tender row says cash, and the snapshot says card, so it is not.
    let as_card = changed(
        s.bill(2, 1),
        &[
            ("/tenders/0/kind", json!("edc_card")),
            ("/tenders/0/tenderedAmount", json!(null)),
            ("/changeAmount", json!(0)),
        ],
    );
    let reply = s
        .push(&[c.open(1, 1, 0), c.sale(2, as_cash), c.sale(3, as_card)])
        .await;
    assert_eq!(statuses(&reply), ["applied"; 3]);
    assert_eq!(flags(&reply), [[""; 0]; 3]);
    assert_eq!(s.f.cash_sales(1).await, 44_000);
}

#[tokio::test]
async fn a_sale_that_is_sent_again_changes_nothing_and_another_content_or_till_is_a_clash() {
    let mut s = shop().await;
    let c = s.ctx.clone();
    let (till_b, cb) = s.second_till().await;
    let bill = s.bill(1, 1);
    ok(&s.push(&[c.open(1, 1, 0), c.sale(2, bill.clone())]).await);

    // The same operation again is acknowledged already.
    let reply = s.push(&[c.sale(2, bill.clone())]).await;
    assert_eq!(statuses(&reply), ["duplicate"]);
    // The same sale under another operation id is applied and changes nothing.
    let reply = s.push(&[c.sale(3, bill.clone())]).await;
    assert_eq!(statuses(&reply), ["applied"]);
    assert_eq!(flags(&reply), [[""; 0]]);
    assert_eq!(s.f.audit_entries("sale.create").await, 1);
    assert_eq!(s.f.cash_sales(1).await, 44_000);

    // Other content under the id, or the same content from another till, is quarantined.
    let other = changed(bill.clone(), &[("/orderNote", json!("Other"))]);
    let reply = s.push(&[c.sale(4, other)]).await;
    assert_eq!(statuses(&reply), ["quarantined"]);
    assert_eq!(error(&results(&reply)[0]), ("E-200004", "_root"));
    let reply = s.f.push(&till_b, &[cb.sale(1, bill)], 0).await;
    assert_eq!(statuses(&reply), ["quarantined"]);
    assert_eq!(error(&results(&reply)[0]), ("E-200004", "_root"));

    assert_eq!(s.f.count("sale").await, 1);
    assert_eq!(s.f.count("sale_line").await, 1);
    assert_eq!(
        s.f.sale_column(1, "coalesce(order_note, 'null')").await,
        "null"
    );
    assert_eq!(s.f.count("sync_quarantine").await, 2);
    assert_eq!(s.f.audit_entries("sale.create").await, 1);
    assert_eq!(s.f.cash_sales(1).await, 44_000);
}

#[tokio::test]
async fn a_sale_before_its_shift_is_flagged_and_the_open_starts_with_its_cash() {
    let mut s = shop().await;
    let c = s.ctx.clone();
    let reply = s.push(&[c.sale(1, s.bill(1, 1))]).await;
    assert_eq!(statuses(&reply), ["applied"]);
    assert_eq!(flags(&reply), [["unknown_reference"]]);
    assert_eq!(s.f.sale_column(1, "flag_reasons").await, "{E-150010}");
    assert_eq!(s.f.count("shift").await, 0);
    assert_eq!(s.f.count("shift_orphan_op").await, 0);

    // The sale carries the flag, so the shift that opens later has none.
    let reply = s.push(&[c.open(2, 1, 1_000)]).await;
    assert_eq!(flags(&reply), [[""; 0]]);
    assert_eq!(s.f.cash_sales(1).await, 44_000);
    let shift = &s.shift(1).await["shift"];
    assert_eq!(shift["expectedCash"], 45_000);
    assert_eq!(shift["flags"], json!([]));
}

#[tokio::test]
async fn a_sale_of_a_closed_shift_counts_and_the_shift_says_so() {
    let mut s = shop().await;
    let c = s.ctx.clone();
    // A shift the till closed, and one that a manager closed.
    let reply = s
        .push(&[
            c.open(1, 1, 100_000),
            c.close(2, 1, 100_000),
            c.sale(3, s.bill(1, 1)),
            c.open(4, 2, 0),
        ])
        .await;
    assert_eq!(flags(&reply), [[""; 0]; 4]);
    ok(&s
        .f
        .post(
            &close_path(2),
            &s.owner,
            &json!({"countedCash": 0, "note": "Lost"}),
        )
        .await);
    let reply = s.push(&[c.sale(5, s.bill(2, 2))]).await;
    // A sale is not flagged for the shift being closed.
    assert_eq!(flags(&reply), [[""; 0]]);

    for number in [1, 2] {
        assert_eq!(s.f.cash_sales(number).await, 44_000, "{number}");
        assert_eq!(
            s.shift(number).await["shift"]["flags"],
            json!(["ops_after_close"]),
            "{number}"
        );
    }
    assert_eq!(s.shift(1).await["shift"]["expectedCash"], 144_000);
}

#[tokio::test]
async fn a_sale_of_the_shift_of_another_till_is_flagged_and_its_cash_still_counts() {
    let mut s = shop().await;
    let (till_b, cb) = s.second_till().await;
    ok(&s.f.push(&till_b, &[cb.open(1, 2, 0)], 0).await);

    let reply = s.push(&[s.ctx.sale(1, s.bill(1, 2))]).await;
    assert_eq!(flags(&reply), [["unknown_reference"]]);
    assert_eq!(s.f.sale_column(1, "flag_reasons").await, "{E-150010}");
    assert_eq!(s.f.cash_sales(2).await, 44_000);
    // The sale carries the flag and the shift has none.
    assert_eq!(s.shift(2).await["shift"]["flags"], json!([]));
}

// ---- What is flagged -------------------------------------------------------------------------

#[tokio::test]
async fn an_item_a_tender_or_a_staff_member_the_tenant_does_not_hold_is_flagged() {
    let mut s = shop().await;
    let c = s.ctx.clone();
    let unknown_item = changed(s.bill(1, 1), &[("/lines/0/itemId", json!(id(9001)))]);
    let unknown_tender = changed(s.bill(2, 1), &[("/tenders/0/tenderId", json!(id(9002)))]);
    let unknown_staff = changed(s.bill(3, 1), &[("/staffId", json!(id(9003)))]);
    let all_three = changed(
        s.bill(4, 1),
        &[
            ("/lines/0/itemId", json!(id(9001))),
            ("/tenders/0/tenderId", json!(id(9002))),
            ("/staffId", json!(id(9003))),
        ],
    );
    let reply = s
        .push(&[
            c.open(1, 1, 0),
            c.sale(2, unknown_item),
            c.sale(3, unknown_tender),
            c.sale(4, unknown_staff),
            c.sale(5, all_three),
        ])
        .await;
    assert_eq!(statuses(&reply), ["applied"; 5]);
    assert_eq!(
        flags(&reply),
        [
            vec![],
            vec!["unknown_reference"],
            vec!["unknown_reference"],
            vec!["unknown_reference"],
            vec!["unknown_reference"]
        ]
    );
    assert_eq!(s.f.sale_column(1, "flag_reasons").await, "{E-400009}");
    assert_eq!(s.f.sale_column(2, "flag_reasons").await, "{E-400010}");
    assert_eq!(s.f.sale_column(3, "flag_reasons").await, "{E-400011}");
    assert_eq!(
        s.f.sale_column(4, "flag_reasons").await,
        "{E-400009,E-400010,E-400011}"
    );
    // The sale is stored whole, and its cash counts.
    assert_eq!(s.f.count("sale_line").await, 4);
    assert_eq!(s.f.cash_sales(1).await, 4 * 44_000);

    // An unknown staff member leaves the device as the actor of the entry.
    let actors: (bool, bool) = sqlx::query_as(
        "select actor_staff_id is null, actor_device_id is not null from audit_event
         where action = 'sale.create' and entity_id::text = $1",
    )
    .bind(id(4003))
    .fetch_one(&mut s.f.superuser)
    .await
    .unwrap();
    assert_eq!(actors, (true, true));
}

#[tokio::test]
async fn an_archived_item_and_an_inactive_tender_are_still_known() {
    let mut s = shop().await;
    let c = s.ctx.clone();
    s.f.run(&format!(
        "update item set is_active = false where id = '{}'",
        id(COFFEE)
    ))
    .await;
    s.f.run("update tender set is_active = false where kind = 'edc_qris'")
        .await;
    let sale = changed(
        s.bill(1, 1),
        &[
            ("/tenders/0/tenderId", json!(s.qris)),
            ("/tenders/0/kind", json!("edc_qris")),
            ("/tenders/0/tenderedAmount", json!(null)),
            ("/changeAmount", json!(0)),
        ],
    );
    let reply = s.push(&[c.open(1, 1, 0), c.sale(2, sale)]).await;
    assert_eq!(flags(&reply), [[""; 0]; 2]);
}

#[tokio::test]
async fn a_date_that_does_not_exist_is_quarantined_by_the_database() {
    let mut s = shop().await;
    let c = s.ctx.clone();
    let sale = changed(
        s.bill(1, 1),
        &[("/soldAt", json!("2026-02-30T10:00:00.000Z"))],
    );
    let reply = s.push(&[c.open(1, 1, 0), c.sale(2, sale)]).await;
    assert_eq!(statuses(&reply), ["applied", "quarantined"]);
    assert_eq!(error(&results(&reply)[1]).0, "E-200003");
    assert_eq!(s.f.count("sale").await, 0);
    assert_eq!(s.f.cash_sales(1).await, 0);
}

#[tokio::test]
async fn a_receipt_number_that_the_till_used_before_flags_the_later_sale() {
    let mut s = shop().await;
    let c = s.ctx.clone();
    let (till_b, cb) = s.second_till().await;
    let reused = |n: u32| changed(s.bill(n, 1), &[("/receiptNumber", json!("A01-000001"))]);
    // The second sale of the batch reuses the number of the first, and a later push does too.
    let reply = s
        .push(&[
            c.open(1, 1, 0),
            c.sale(2, s.bill(1, 1)),
            c.sale(3, reused(2)),
        ])
        .await;
    assert_eq!(
        flags(&reply),
        [vec![], vec![], vec!["receipt_number_reused"]]
    );
    let reply = s.push(&[c.sale(4, reused(3))]).await;
    assert_eq!(flags(&reply), [["receipt_number_reused"]]);
    assert_eq!(s.f.sale_column(1, "flags").await, "{}");
    assert_eq!(s.f.sale_column(2, "flag_reasons").await, "{E-400012}");
    // Only the later sale is flagged, and a repeat of the first is not a reuse.
    let reply = s.push(&[c.sale(5, s.bill(1, 1))]).await;
    assert_eq!(flags(&reply), [[""; 0]]);

    // The number of another till is its own: the counter is per till.
    let other = changed(s.bill(4, 2), &[("/receiptNumber", json!("A01-000001"))]);
    let reply =
        s.f.push(&till_b, &[cb.open(1, 2, 0), cb.sale(2, other)], 0)
            .await;
    assert_eq!(flags(&reply), [[""; 0]; 2]);
}

#[tokio::test]
async fn a_bill_whose_sums_do_not_add_up_is_stored_and_flagged() {
    let mut s = shop().await;
    let c = s.ctx.clone();
    let mismatches = [
        ("line amount", vec![("/lines/0/lineAmount", json!(43_999))]),
        ("net amount", vec![("/lines/0/netAmount", json!(39_999))]),
        ("line total", vec![("/lines/0/totalAmount", json!(39_000))]),
        ("items", vec![("/itemsAmount", json!(1))]),
        ("discounts", vec![("/discountAmount", json!(1))]),
        ("tax", vec![("/taxAmount", json!(1))]),
        ("total", vec![("/totalAmount", json!(1))]),
        ("payments", vec![("/tenders/0/amount", json!(43_999))]),
        ("change", vec![("/changeAmount", json!(5_000))]),
        ("tax base", vec![("/taxes/0/baseAmount", json!(1))]),
        ("no payment", vec![("/tenders", json!([]))]),
        ("quantity", vec![("/lines/0/quantity", json!(0))]),
        (
            "negative price",
            vec![("/lines/0/listUnitPrice", json!(-1))],
        ),
    ];
    let mut operations = vec![c.open(1, 1, 0)];
    for (index, (_, changes)) in mismatches.iter().enumerate() {
        let n = index as u32 + 1;
        operations.push(c.sale(i64::from(n) + 1, changed(s.bill(n, 1), changes)));
    }
    let reply = s.push(&operations).await;
    assert_eq!(statuses(&reply), ["applied"; 14]);
    let seen = flags(&reply);
    for (index, (name, _)) in mismatches.iter().enumerate() {
        assert_eq!(seen[index + 1], ["totals_mismatch"], "{name}");
        let n = index as u32 + 1;
        assert_eq!(
            s.f.sale_column(n, "flags").await,
            "{totals_mismatch}",
            "{name}"
        );
        assert_eq!(
            s.f.sale_column(n, "flag_reasons").await,
            "{E-400013}",
            "{name}"
        );
    }
    assert_eq!(s.f.count("sale").await, 13);

    // The bills a till makes in every mode add up.
    let base = 20;
    let clean = [
        s.bill(base, 1),
        s.inclusive(base + 1, 1),
        s.split(base + 2, 1),
        s.free(base + 3, 1),
    ];
    let operations: Vec<Value> = clean
        .into_iter()
        .enumerate()
        .map(|(index, bill)| c.sale(15 + index as i64, bill))
        .collect();
    let reply = s.push(&operations).await;
    assert_eq!(statuses(&reply), ["applied"; 4]);
    assert_eq!(flags(&reply), [[""; 0]; 4]);
}

#[tokio::test]
async fn a_role_without_the_permission_is_flagged_and_the_owner_is_not() {
    let mut s = shop().await;
    let c = s.ctx.clone();
    s.f.add_staff(CASHIER_EMAIL, "Cashier", &[]).await;
    let cashier: String =
        s.f.scalar(&format!(
            "select id::text from staff where name = '{CASHIER_EMAIL}'"
        ))
        .await;
    let reader: String =
        s.f.scalar(
            "with r as (insert into role (tenant_id, name, is_owner, permissions)
                        select tenant_id, 'Reader', false, '{shifts.open}' from role limit 1
                        returning tenant_id, id)
             insert into staff (tenant_id, name, role_id, has_all_outlets)
             select tenant_id, 'Reader', id, true from r returning id::text",
        )
        .await;
    let manual = |n: u32, staff: &str| {
        changed(
            s.bill(n, 1),
            &[
                ("/staffId", json!(staff)),
                ("/lines/0/discounts/0/origin", json!("manual")),
            ],
        )
    };
    let preset = |n: u32, staff: &str| changed(s.bill(n, 1), &[("/staffId", json!(staff))]);
    let reply = s
        .push(&[
            c.open(1, 1, 0),
            c.sale(2, preset(1, &reader)),
            c.sale(3, manual(2, &cashier)),
            c.sale(4, preset(3, &cashier)),
            c.sale(5, manual(4, &c.staff)),
        ])
        .await;
    assert_eq!(
        flags(&reply),
        [
            vec![],
            vec!["staff_lacked_permission"],
            vec!["staff_lacked_permission"],
            vec![],
            vec![]
        ]
    );
    // The flag has no code behind it, because it names no record.
    assert_eq!(s.f.sale_column(1, "flag_reasons").await, "{}");
}

#[tokio::test]
async fn a_till_clock_far_from_the_server_clock_is_flagged_and_any_date_is_stored() {
    let mut s = shop().await;
    let c = s.ctx.clone();
    let ahead = s.f.at("10 minutes").await;
    let behind = s.f.at("-8 days").await;
    let near = s.f.at("4 minutes").await;
    let recent = s.f.at("-6 days").await;
    let at = |n: u32, instant: &str| changed(s.bill(n, 1), &[("/soldAt", json!(instant))]);
    let reply = s
        .push(&[
            c.open(1, 1, 0),
            c.sale(2, at(1, &ahead)),
            c.sale(3, at(2, &behind)),
            c.sale(4, at(3, &near)),
            c.sale(5, at(4, &recent)),
            c.sale(6, at(5, "2001-03-04T05:06:07.000Z")),
        ])
        .await;
    assert_eq!(
        flags(&reply),
        [
            vec![],
            vec!["clock_out_of_range"],
            vec!["clock_out_of_range"],
            vec![],
            vec![],
            vec!["clock_out_of_range"]
        ]
    );
    assert_eq!(s.f.sale_column(5, "business_date").await, "2001-03-04");
}

// ---- What is refused -------------------------------------------------------------------------

#[tokio::test]
async fn a_payload_the_server_cannot_read_is_quarantined_and_writes_nothing() {
    let mut s = shop().await;
    let c = s.ctx.clone();
    let big = json!(10_000_000_000_001_i64);
    let nul = json!("a\u{0}b");
    let line = |n: u32| s.bill(n, 1)["lines"][0].clone();
    let mut no_change = s.bill(0, 1);
    no_change.as_object_mut().unwrap().remove("changeAmount");
    let two_lines = changed(s.bill(0, 1), &[("/lines", json!([line(0), line(0)]))]);
    let six_tenders = {
        let tender = s.bill(0, 1)["tenders"][0].clone();
        changed(s.bill(0, 1), &[("/tenders", json!(vec![tender; 6]))])
    };
    let at = |pointer: &str, value: Value| changed(s.bill(0, 1), &[(pointer, value)]);
    let cases = [
        (at("/lines/0/quantity", json!(1.5)), "saleCreate"),
        (at("/tenders/0/kind", json!("crypto")), "saleCreate"),
        (no_change, "saleCreate"),
        (at("/id", json!(id(4000).to_uppercase())), "saleCreate.id"),
        (at("/soldAt", json!("yesterday")), "saleCreate.soldAt"),
        (at("/orderNumber", nul.clone()), "saleCreate.orderNumber"),
        (
            at("/receiptNumber", json!("x".repeat(TEXT_MAX + 1))),
            "saleCreate.receiptNumber",
        ),
        (at("/totalAmount", big), "saleCreate.totalAmount"),
        (
            at("/lines/0/taxRatePercent", json!("100")),
            "saleCreate.lines.0.taxRatePercent",
        ),
        (
            at("/lines/0/discounts/0/percent", json!("1000")),
            "saleCreate.lines.0.discounts.0.percent",
        ),
        (
            at(
                "/lines/0/modifiers/0/ingredientDeltas/0/quantity",
                json!("1.2345"),
            ),
            "saleCreate.lines.0.modifiers.0.ingredientDeltas.0.quantity",
        ),
        (at("/lines", json!([])), "saleCreate.lines"),
        (two_lines, "saleCreate.lines.1.id"),
        (six_tenders, "saleCreate.tenders"),
    ];
    let mut operations = Vec::new();
    for (index, (payload, _)) in cases.iter().enumerate() {
        operations.push(c.sale(index as i64 + 1, payload.clone()));
    }
    let reply = s.push(&operations).await;
    assert_eq!(statuses(&reply), ["quarantined"; 14]);
    let found: Vec<(&str, &str)> = results(&reply).iter().map(error).collect();
    let expected: Vec<(&str, &str)> = cases
        .iter()
        .map(|(_, field)| ("E-200003", *field))
        .collect();
    assert_eq!(found, expected);
    assert_eq!(flags(&reply), [[""; 0]; 14]);
    for table in [
        "sale",
        "sale_line",
        "sale_line_modifier",
        "sale_line_discount",
        "sale_tax",
        "sale_tender",
    ] {
        assert_eq!(s.f.count(table).await, 0, "{table}");
    }
    assert_eq!(s.f.audit_entries("sale.create").await, 0);
}

#[tokio::test]
async fn a_sale_that_breaks_a_rule_the_server_does_not_enforce_is_stored_as_sent() {
    let mut s = shop().await;
    let c = s.ctx.clone();
    let accented = "é".repeat(TEXT_MAX);
    let at = |n: u32, changes: &[(&str, Value)]| changed(s.bill(n, 1), changes);
    let reply = s
        .push(&[
            c.open(1, 1, 0),
            c.sale(2, at(1, &[("/orderNumber", json!(""))])),
            c.sale(3, at(2, &[("/lines/0/itemName", json!("tab\there"))])),
            c.sale(4, at(3, &[("/orderNote", json!(accented))])),
            c.sale(5, at(4, &[("/lines/0/quantity", json!(0))])),
            c.sale(6, at(5, &[("/itemsAmount", json!(-5))])),
            c.sale(
                7,
                at(
                    6,
                    &[
                        ("/lines/0/discounts/0/kind", json!("percent")),
                        ("/lines/0/discounts/0/percent", json!("999.99")),
                        ("/lines/0/discounts/0/discountId", json!(id(9100))),
                    ],
                ),
            ),
            c.sale(8, at(7, &[("/receiptNumber", json!("  "))])),
        ])
        .await;
    assert_eq!(statuses(&reply), ["applied"; 8]);
    assert_eq!(
        flags(&reply),
        [
            vec![],
            vec![],
            vec![],
            vec![],
            vec!["totals_mismatch"],
            vec!["totals_mismatch"],
            vec![],
            vec![]
        ]
    );
    assert_eq!(s.f.sale_column(1, "order_number").await, "");
    assert_eq!(
        s.f.scalar::<String>(&format!(
            "select item_name from sale_line where sale_id = '{}'",
            id(4002)
        ))
        .await,
        "tab\there"
    );
    assert_eq!(
        s.f.sale_column(3, "length(order_note)").await,
        TEXT_MAX.to_string()
    );
    assert_eq!(s.f.sale_column(5, "items_amount").await, "-5");
    let percent: String =
        s.f.scalar(&format!(
            "select percent_bp::text from sale_line_discount where sale_id = '{}'",
            id(4006)
        ))
        .await;
    assert_eq!(percent, "99999");
    assert_eq!(s.f.sale_column(7, "receipt_number").await, "  ");
}

// ---- Who may push ----------------------------------------------------------------------------

#[tokio::test]
async fn a_read_only_tenant_and_a_revoked_device_still_store_their_sales() {
    let mut s = shop().await;
    let c = s.ctx.clone();
    ok(&s.push(&[c.open(1, 1, 0)]).await);
    s.f.run("update subscription set trial_ends_at = now() - interval '8 days'")
        .await;
    let reply = s.push(&[c.sale(2, s.bill(1, 1))]).await;
    assert_eq!(statuses(&reply), ["applied"]);
    assert_eq!(ok(&reply)["deviceState"]["deviceSellingAllowed"], false);

    let device = s.till.device.device.clone();
    ok(&s.f.post(&revoke_path(&device), &s.owner, &json!({})).await);
    let reply = s.push(&[c.sale(3, s.bill(2, 1))]).await;
    assert_eq!(statuses(&reply), ["applied"]);
    assert_eq!(ok(&reply)["deviceState"]["status"], "revoked");
    assert_eq!(s.f.count("sale").await, 2);
    assert_eq!(s.f.cash_sales(1).await, 88_000);
}

#[tokio::test]
async fn the_same_sale_id_in_another_tenant_is_no_clash() {
    let mut s = shop().await;
    let c = s.ctx.clone();
    s.f.run(&format!(
        "with t as (insert into tenant (name) values ('Other') returning id),
              o as (insert into outlet (tenant_id, name, time_zone)
                    select id, 'Other', 'Asia/Jakarta' from t returning tenant_id, id),
              d as (insert into device (tenant_id, outlet_id, name, public_key, device_letter)
                    select tenant_id, id, 'Till', decode('{}', 'base64'), 'A' from o
                    returning tenant_id, id, outlet_id)
         insert into sale
             (tenant_id, id, outlet_id, device_id, shift_id, staff_id, sold_at, business_date,
              order_number, receipt_number, is_tax_inclusive, items_amount, discount_amount,
              tax_amount, total_amount, change_amount, payload_hash)
         select tenant_id, '{}', outlet_id, id, gen_random_uuid(), gen_random_uuid(), now(),
                current_date, 'X', 'X', false, 0, 0, 0, 0, 0, decode(repeat('00', 32), 'hex')
         from d",
        DEVICE_KEY_A.trim(),
        id(4001)
    ))
    .await;
    let reply = s.push(&[c.open(1, 1, 0), c.sale(2, s.bill(1, 1))]).await;
    assert_eq!(flags(&reply), [[""; 0]; 2]);
    assert_eq!(s.f.count("sale").await, 2);
    let tenant = s.f.tenant().await;
    let own: i64 =
        s.f.scalar(&format!(
            "select count(*) from sale where tenant_id = '{tenant}'"
        ))
        .await;
    assert_eq!(own, 1);
    assert_eq!(s.f.sale_column(1, "order_number").await, "X");
}

#[tokio::test]
async fn fifty_sales_apply_in_one_push() {
    let mut s = shop().await;
    let c = s.ctx.clone();
    ok(&s.push(&[c.open(1, 1, 0)]).await);
    let operations: Vec<Value> = (1..=50)
        .map(|n| c.sale(i64::from(n) + 1, s.bill(n, 1)))
        .collect();
    let reply = s.push(&operations).await;
    assert_eq!(statuses(&reply), ["applied"; 50]);
    assert_eq!(flags(&reply), [[""; 0]; 50]);
    assert_eq!(s.f.count("sale").await, 50);
    assert_eq!(s.f.count("sale_line").await, 50);
    assert_eq!(s.f.audit_entries("sale.create").await, 50);
    assert_eq!(s.f.cash_sales(1).await, 50 * 44_000);
}

// ---- The contract ----------------------------------------------------------------------------

#[test]
fn the_document_gives_the_result_flags_one_enum_of_eight_values() {
    let document: Value = serde_json::from_str(include_str!("../openapi.json")).unwrap();
    let schemas = &document["components"]["schemas"];
    assert_eq!(
        schemas["SyncOperationResult"]["properties"]["flags"]["items"]["$ref"],
        "#/components/schemas/SyncOperationFlag"
    );
    assert_eq!(
        schemas["SyncOperationFlag"]["enum"],
        json!([
            "second_open_on_device",
            "ops_after_close",
            "staff_lacked_permission",
            "clock_out_of_range",
            "unknown_reference",
            "value_out_of_range",
            "receipt_number_reused",
            "totals_mismatch"
        ])
    );
    assert_eq!(
        schemas["SaleCreatePayload"]["properties"]["lines"]["minItems"],
        1
    );
    assert!(schemas["SyncOperation"]["properties"]["saleCreate"].is_object());
}
