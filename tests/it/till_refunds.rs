// `createRefund` from a cashier device (`docs/contract/sales-refunds.md` and `docs/contract/staff.md`,
// "Wrong PINs and locks"): the staff PIN, the locks, the shift of the device and the cash refund
// that the till pulls. Also the refunds of its own sales that a till pulls
// (`docs/contract/sync.md`, "pullChanges"). Every sale is pushed through `pushOperations`, as a
// till does.

use axum::http::StatusCode;
use serde_json::{Value, json};

use crate::common::{
    APP_SIGN_IN, EMAIL, PASSWORD, Reply, SignedIn, assert_error, bad_body, denied,
    device::{KEY_A, KEY_B, Till},
    fixture::{Fixture, ITEMS, commit_once_waiting, created, id, item, ok},
    id_conflict, post_json, send,
    sync::{
        COFFEE, Counter, Ctx, accept_tender, bill, cash_and_qris, first_cursor, free_sale,
        outlet_changes, plain_line, pushed_refund, refund_body, shift_path, statuses, sync_post,
        till_shop,
    },
    until_waiting,
};

const PIN: &str = "482916";
const OTHER_PIN: &str = "739185";
const WRONG: &str = "135792";
const FIRST: usize = 0;
const SECOND: usize = 1;
const OTHER_OUTLET: usize = 2;

fn sale_id(n: u32) -> String {
    id(4000 + n)
}

fn refunds_path(n: u32) -> String {
    format!("/sales/{}/refunds", sale_id(n))
}

fn pin_path(staff: &str) -> String {
    format!("/staff/{staff}/pin")
}

struct Shop {
    f: Fixture,
    owner: SignedIn,
    // The first and the second till of the first outlet, then the till of the second outlet. Each has
    // its shift open: the shifts 1, 2 and 3.
    tills: [Counter; 3],
    cash: String,
    qris: String,
    // The owner profile, who works in every outlet, with the PIN `PIN`.
    staff: String,
}

async fn shop() -> Shop {
    let (mut f, owner, till, ctx) = till_shop(&["Kedai 1", "Kedai 2"]).await;
    created(&f.post(ITEMS, &owner, &item(COFFEE, "Es kopi susu")).await);
    let (cash, qris) = cash_and_qris(&mut f).await;
    let second = f.till(&owner, 1, &KEY_B).await;
    let third = f.till(&owner, 2, &KEY_A).await;
    let context = |till: &Till, base: u32| Ctx {
        base,
        epoch: till.device.epoch.clone(),
        ..ctx.clone()
    };
    let (second_ctx, third_ctx) = (context(&second, 500), context(&third, 1000));
    let staff = ctx.staff.clone();
    let mut shop = Shop {
        f,
        owner,
        tills: [
            Counter { till, ctx, next: 1 },
            Counter {
                till: second,
                ctx: second_ctx,
                next: 1,
            },
            Counter {
                till: third,
                ctx: third_ctx,
                next: 1,
            },
        ],
        cash,
        qris,
        staff,
    };
    for (which, shift) in [(FIRST, 1), (SECOND, 2), (OTHER_OUTLET, 3)] {
        let c = &mut shop.tills[which];
        let open = c.ctx.open(c.next, shift, 0);
        c.next += 1;
        ok(&shop.f.push(&c.till, &[open], 0).await);
    }
    let staff = shop.staff.clone();
    ok(&shop.set_pin(&staff, PIN).await);
    shop
}

// `refund_body` of lines that go back to stock, each as (line id number, quantity).
fn refund(n: u32, lines: &[(u32, i32)], tender: &str, shift: Option<u32>) -> Value {
    let lines: Vec<_> = lines
        .iter()
        .map(|(line, quantity)| (*line, *quantity, "return_to_stock"))
        .collect();
    refund_body(n, &lines, tender, shift)
}

// The same refund for the staff member and the PIN a till sends.
fn by(body: Value, staff: &str, pin: &str) -> Value {
    let mut body = body;
    body["staffId"] = json!(staff);
    body["staffPin"] = json!(pin);
    body
}

impl Shop {
    // Pushes the clean bill `n` of the till `which`, paid in cash on `shift`.
    async fn bill(&mut self, which: usize, n: u32, shift: u32) {
        let c = &mut self.tills[which];
        let operation = c.ctx.sale(c.next, bill(&c.ctx, &self.cash, n, shift));
        c.next += 1;
        let reply = self.f.push(&c.till, &[operation], 0).await;
        assert_eq!(statuses(&reply), ["applied"], "{}", reply.body);
    }

    async fn set_pin(&self, staff: &str, pin: &str) -> Reply {
        self.f
            .put(&pin_path(staff), &self.owner, &json!({"pin": pin}))
            .await
    }

    // The refund `n` of the sale `n` called by the till `which`.
    async fn till_refund(&self, which: usize, n: u32, body: &Value) -> Reply {
        let access = &self.tills[which].till.access;
        send(
            &self.f.app,
            sync_post(&refunds_path(n), access, None, body.to_string()),
        )
        .await
    }

    // A cash refund of the first coffee line of the sale `n`, with the owner and the PIN.
    async fn cash_refund(&self, which: usize, n: u32, shift: u32, pin: &str) -> Reply {
        let body = refund(n, &[(5000 + n, 1)], &self.cash, Some(shift));
        self.till_refund(which, n, &by(body, &self.staff, pin))
            .await
    }

    async fn count_of(&mut self, staff: &str) -> i32 {
        self.f
            .scalar(&format!(
                "select failed_pin_count from staff where id = '{staff}'"
            ))
            .await
    }

    async fn lock_state_of(&mut self, staff: &str) -> String {
        self.f
            .scalar(&format!(
                "select lock_state from staff where id = '{staff}'"
            ))
            .await
    }

    async fn is_timed_locked(&mut self, staff: &str) -> bool {
        self.f
            .scalar(&format!(
                "select coalesce(pin_locked_until > now(), false) from staff where id = '{staff}'"
            ))
            .await
    }

    // What a refund writes, to check that a refused one wrote none of it.
    async fn totals(&mut self) -> [i64; 3] {
        [
            self.f.count("refund").await,
            self.f.count("cash_movement").await,
            self.f.count("sync_change").await,
        ]
    }

    async fn expected_cash(&self, shift: u32) -> i64 {
        let reply = self.f.get(&shift_path(shift), &self.owner).await;
        ok(&reply)["shift"]["expectedCash"].as_i64().unwrap()
    }

    // A profile of the Manager or the Cashier template, with the PIN `OTHER_PIN`, that works in the
    // outlets named.
    async fn profile(&mut self, number: u32, role: &str, outlets: &[u32]) -> String {
        let role = self.f.role_id(role).await;
        self.f
            .create_profile(&self.owner, number, &role, outlets)
            .await;
        ok(&self.set_pin(&id(number), OTHER_PIN).await);
        id(number)
    }
}

fn wrong_pin(reply: &Reply) {
    assert_error(reply, StatusCode::FORBIDDEN, "E-160005", "_root");
}

fn pin_locked(reply: &Reply) {
    assert_error(reply, StatusCode::FORBIDDEN, "E-160006", "_root");
}

fn cash_refunds(changes: &[Value]) -> Vec<&Value> {
    changes
        .iter()
        .filter(|change| change["entity"] == "cash_refund")
        .collect()
}

#[tokio::test]
async fn a_till_refunds_with_the_pin_of_a_staff_member() {
    let mut s = shop().await;
    s.bill(FIRST, 1, 1).await;
    let reply = s.cash_refund(FIRST, 1, 1, PIN).await;
    let result = created(&reply);
    assert_eq!(result["staffId"], s.staff);
    assert_eq!(result["deviceId"], s.tills[FIRST].till.device.device);
    assert_eq!(result["shiftId"], id(1001));
    assert_eq!(result["totalAmount"], 22_000);
    // A device never sees a cost.
    assert_eq!(result["lines"][0]["costAmount"], Value::Null);
    assert_eq!(s.expected_cash(1).await, 22_000);

    let sale = ok(&s.f.get(&format!("/sales/{}", sale_id(1)), &s.owner).await).clone();
    assert_eq!(sale["status"], "partially_refunded");

    // The audit entry names the staff member and the device, and holds no PIN and no verifier.
    let (actor_staff, actor_device): (String, String) = sqlx::query_as(
        "select actor_staff_id::text, actor_device_id::text from audit_event
         where action = 'refund.create'",
    )
    .fetch_one(&mut s.f.superuser)
    .await
    .unwrap();
    assert_eq!(actor_staff, s.staff);
    assert_eq!(actor_device, s.tills[FIRST].till.device.device);
    let (_, after) = s.f.audit_values("refund.create").await;
    assert!(!after.unwrap().to_string().contains(PIN));
    let everything: String =
        s.f.scalar(
            "select coalesce(string_agg(before::text || after::text, ' '), '') from audit_event",
        )
        .await;
    assert!(!everything.contains(PIN) && !everything.contains("pbkdf2"));
}

#[tokio::test]
async fn four_wrong_pins_count_and_the_right_one_resets_the_count() {
    let mut s = shop().await;
    s.bill(FIRST, 1, 1).await;
    let staff = s.staff.clone();
    for count in 1..=4 {
        wrong_pin(&s.cash_refund(FIRST, 1, 1, WRONG).await);
        assert_eq!(s.count_of(&staff).await, count);
    }
    assert!(!s.is_timed_locked(&staff).await);
    created(&s.cash_refund(FIRST, 1, 1, PIN).await);
    assert_eq!(s.count_of(&staff).await, 0);
    // A wrong PIN writes no refund and no audit entry of its own.
    assert_eq!(s.f.count("refund").await, 1);
    assert_eq!(s.f.audit_entries("staff.lock").await, 0);
}

#[tokio::test]
async fn the_fifth_wrong_pin_locks_the_profile_for_a_while_and_the_right_pin_is_refused() {
    let mut s = shop().await;
    s.bill(FIRST, 1, 1).await;
    let staff = s.staff.clone();
    for _ in 0..5 {
        wrong_pin(&s.cash_refund(FIRST, 1, 1, WRONG).await);
    }
    assert_eq!(s.count_of(&staff).await, 5);
    assert!(s.is_timed_locked(&staff).await);
    // Locked for any PIN, and the count and the lock do not move.
    for pin in [PIN, WRONG] {
        pin_locked(&s.cash_refund(FIRST, 1, 1, pin).await);
    }
    assert_eq!(s.count_of(&staff).await, 5);
    assert_eq!(s.lock_state_of(&staff).await, "none");
    assert_eq!(s.f.count("refund").await, 0);
    // The timed lock is not a lock the tills pull.
    assert_eq!(s.f.audit_entries("staff.lock").await, 0);

    // When the time is up the right PIN works again, and the count of 5 stays until it resets.
    s.f.run(&format!(
        "update staff set pin_locked_until = now() - interval '1 minute' where id = '{staff}'"
    ))
    .await;
    wrong_pin(&s.cash_refund(FIRST, 1, 1, WRONG).await);
    assert_eq!(s.count_of(&staff).await, 6);
    assert!(!s.is_timed_locked(&staff).await);
    created(&s.cash_refund(FIRST, 1, 1, PIN).await);
    assert_eq!(s.count_of(&staff).await, 0);
}

#[tokio::test]
async fn the_tenth_wrong_pin_hard_locks_and_a_new_pin_releases_it() {
    let mut s = shop().await;
    s.bill(FIRST, 1, 1).await;
    let staff = s.staff.clone();
    let cursor = first_cursor(&s.f, &s.tills[SECOND].till).await;
    for _ in 0..5 {
        wrong_pin(&s.cash_refund(FIRST, 1, 1, WRONG).await);
    }
    s.f.run(&format!(
        "update staff set pin_locked_until = now() - interval '1 minute' where id = '{staff}'"
    ))
    .await;
    for _ in 0..5 {
        wrong_pin(&s.cash_refund(FIRST, 1, 1, WRONG).await);
    }
    assert_eq!(s.count_of(&staff).await, 10);
    assert_eq!(s.lock_state_of(&staff).await, "hard");
    pin_locked(&s.cash_refund(FIRST, 1, 1, PIN).await);
    assert_eq!(s.count_of(&staff).await, 10);

    // The entry names the device, and says that the lock was applied.
    assert_eq!(s.f.audit_entries("staff.lock").await, 1);
    let (before, after) = s.f.audit_values("staff.lock").await;
    assert_eq!(before, None);
    assert_eq!(
        after.unwrap(),
        json!({"event": "hard_lock", "applied": true})
    );
    let actor: String =
        s.f.scalar("select actor_device_id::text from audit_event where action = 'staff.lock'")
            .await;
    assert_eq!(actor, s.tills[FIRST].till.device.device);

    // Another till of the outlet gets the lock at its next pull.
    let (changes, _) = outlet_changes(&s.f, &s.tills[SECOND].till, &cursor).await;
    let profile = changes
        .iter()
        .find(|change| change["entity"] == "staff_profile" && change["id"] == staff)
        .expect("the profile is stamped");
    assert_eq!(profile["staffProfile"]["lockState"], "hard");

    // A new PIN releases the hard lock, the timed lock and the count.
    s.f.run(&format!(
        "update staff set pin_locked_until = now() + interval '1 hour' where id = '{staff}'"
    ))
    .await;
    ok(&s.set_pin(&staff, OTHER_PIN).await);
    assert_eq!(s.count_of(&staff).await, 0);
    assert_eq!(s.lock_state_of(&staff).await, "none");
    assert!(!s.is_timed_locked(&staff).await);
    wrong_pin(&s.cash_refund(FIRST, 1, 1, PIN).await);
    created(&s.cash_refund(FIRST, 1, 1, OTHER_PIN).await);
}

#[tokio::test]
async fn the_count_stays_whatever_the_refund_is_refused_for() {
    let mut s = shop().await;
    s.bill(FIRST, 1, 1).await;
    let staff = s.staff.clone();
    let line = [(5001, 1)];
    // A wrong PIN counts although the refund could never have been made.
    let no_such_sale = by(refund(1, &line, &s.cash, Some(1)), &staff, WRONG);
    wrong_pin(&s.till_refund(FIRST, 9, &no_such_sale).await);
    assert_eq!(s.count_of(&staff).await, 1);
    // A right PIN resets it although the refund is refused afterwards.
    let too_many = by(refund(1, &[(5001, 3)], &s.cash, Some(1)), &staff, PIN);
    assert_error(
        &s.till_refund(FIRST, 1, &too_many).await,
        StatusCode::CONFLICT,
        "E-400004",
        "lines.0.quantity",
    );
    assert_eq!(s.count_of(&staff).await, 0);
    assert_eq!(s.f.count("refund").await, 0);
}

#[tokio::test]
async fn a_body_that_can_never_refund_counts_no_pin() {
    let mut s = shop().await;
    s.bill(FIRST, 1, 1).await;
    let staff = s.staff.clone();
    let cash = s.cash.clone();

    // A PIN that is not 6 digits is refused for its shape, and so is a missing field.
    for pin in ["12345", "12a456", "1234567", ""] {
        let body = by(refund(1, &[(5001, 1)], &cash, Some(1)), &staff, pin);
        bad_body(&s.till_refund(FIRST, 1, &body).await, "staffPin");
    }
    let mut number = refund(1, &[(5001, 1)], &cash, Some(1));
    number["staffId"] = json!(staff);
    number["staffPin"] = json!(482_916);
    bad_body(&s.till_refund(FIRST, 1, &number).await, "_root");
    bad_body(
        &s.till_refund(FIRST, 1, &refund(1, &[(5001, 1)], &cash, Some(1)))
            .await,
        "staffId",
    );
    let mut no_pin = refund(1, &[(5001, 1)], &cash, Some(1));
    no_pin["staffId"] = json!(staff);
    bad_body(&s.till_refund(FIRST, 1, &no_pin).await, "staffPin");
    let mut bad_staff = no_pin.clone();
    bad_staff["staffId"] = json!("nope");
    bad_staff["staffPin"] = json!(PIN);
    bad_body(&s.till_refund(FIRST, 1, &bad_staff).await, "staffId");
    // A line named twice and `other` without a note are decided by the body alone.
    let twice = by(
        refund(1, &[(5001, 1), (5001, 1)], &cash, Some(1)),
        &staff,
        WRONG,
    );
    assert_error(
        &s.till_refund(FIRST, 1, &twice).await,
        StatusCode::BAD_REQUEST,
        "E-400003",
        "lines.1.saleLineId",
    );
    let mut other = by(refund(1, &[(5001, 1)], &cash, Some(1)), &staff, WRONG);
    other["reason"] = json!("other");
    assert_error(
        &s.till_refund(FIRST, 1, &other).await,
        StatusCode::BAD_REQUEST,
        "E-400008",
        "note",
    );
    assert_eq!(s.count_of(&staff).await, 0);

    // The shape of an easy PIN is fine: it is a wrong PIN, and it counts.
    wrong_pin(&s.cash_refund(FIRST, 1, 1, "123456").await);
    assert_eq!(s.count_of(&staff).await, 1);
}

#[tokio::test]
async fn an_unknown_profile_and_a_profile_with_no_pin_are_a_wrong_pin_that_counts_nothing() {
    let mut s = shop().await;
    s.bill(FIRST, 1, 1).await;
    let cashier = s.f.role_id("Cashier").await;
    s.f.create_profile(&s.owner, 40, &cashier, &[1]).await;
    let before = s.totals().await;
    for staff in [id(41), id(40)] {
        let body = by(refund(1, &[(5001, 1)], &s.cash, Some(1)), &staff, PIN);
        wrong_pin(&s.till_refund(FIRST, 1, &body).await);
    }
    assert_eq!(s.count_of(&id(40)).await, 0);
    assert_eq!(s.totals().await, before);
}

#[tokio::test]
async fn a_tenant_in_read_only_and_a_revoked_device_count_no_pin() {
    let mut s = shop().await;
    s.bill(FIRST, 1, 1).await;
    s.bill(SECOND, 2, 2).await;
    let staff = s.staff.clone();

    let revoked = s.tills[SECOND].till.device.device.clone();
    ok(&s.f.revoke(&revoked, &s.owner).await);
    let body = by(refund(2, &[(5002, 1)], &s.cash, Some(2)), &staff, WRONG);
    assert_error(
        &s.till_refund(SECOND, 2, &body).await,
        StatusCode::FORBIDDEN,
        "E-170005",
        "_root",
    );

    s.f.run("update subscription set trial_ends_at = now() - interval '8 days'")
        .await;
    assert_error(
        &s.cash_refund(FIRST, 1, 1, WRONG).await,
        StatusCode::FORBIDDEN,
        "E-100010",
        "_root",
    );
    assert_error(
        &s.cash_refund(FIRST, 1, 1, PIN).await,
        StatusCode::FORBIDDEN,
        "E-100010",
        "_root",
    );
    assert_eq!(s.count_of(&staff).await, 0);
}

#[tokio::test]
async fn the_staff_member_must_hold_the_permission_and_work_in_the_outlet() {
    let mut s = shop().await;
    s.bill(FIRST, 1, 1).await;
    let cashier = s.profile(41, "Cashier", &[1]).await;
    s.f.run("update role set permissions = '{sales.sell}' where name = 'Cashier'")
        .await;
    let far_manager = s.profile(42, "Manager", &[2]).await;
    let gone_manager = s.profile(43, "Manager", &[1]).await;
    s.f.run(&format!(
        "update staff set deactivated_at = now() where id = '{gone_manager}'"
    ))
    .await;
    let line = [(5001, 1)];

    // The right PIN of a role without `sales.refund` is a refusal of the permission, and the PIN
    // has counted: it is back to 0.
    wrong_pin(
        &s.till_refund(
            FIRST,
            1,
            &by(refund(1, &line, &s.cash, Some(1)), &cashier, WRONG),
        )
        .await,
    );
    assert_eq!(s.count_of(&cashier).await, 1);
    let body = by(refund(1, &line, &s.cash, Some(1)), &cashier, OTHER_PIN);
    denied(&s.till_refund(FIRST, 1, &body).await);
    assert_eq!(s.count_of(&cashier).await, 0);

    // A profile of another outlet, and one that is deactivated, are not there for this device: the
    // answer is the one of an unknown profile and nothing is counted, whatever the PIN.
    for staff in [&far_manager, &gone_manager] {
        for pin in [WRONG, OTHER_PIN] {
            let body = by(refund(1, &line, &s.cash, Some(1)), staff, pin);
            wrong_pin(&s.till_refund(FIRST, 1, &body).await);
            assert_eq!(s.count_of(staff).await, 0);
        }
    }
    assert_eq!(s.f.count("refund").await, 0);

    // The same manager refunds in the outlet that the profile works in.
    s.bill(OTHER_OUTLET, 3, 3).await;
    let body = by(
        refund(3, &[(5003, 1)], &s.cash, Some(3)),
        &far_manager,
        OTHER_PIN,
    );
    assert_eq!(
        created(&s.till_refund(OTHER_OUTLET, 3, &body).await)["staffId"],
        far_manager
    );
}

#[tokio::test]
async fn a_till_refunds_only_a_sale_of_its_outlet_and_a_shift_of_its_own() {
    let mut s = shop().await;
    s.bill(FIRST, 1, 1).await;
    s.bill(OTHER_OUTLET, 3, 3).await;
    let (staff, cash) = (s.staff.clone(), s.cash.clone());
    let line = [(5001, 1)];

    // A sale of another outlet is not found, and the PIN was checked first.
    wrong_pin(
        &s.till_refund(
            OTHER_OUTLET,
            1,
            &by(refund(1, &line, &cash, Some(3)), &staff, WRONG),
        )
        .await,
    );
    assert_error(
        &s.till_refund(
            OTHER_OUTLET,
            1,
            &by(refund(1, &line, &cash, Some(3)), &staff, PIN),
        )
        .await,
        StatusCode::NOT_FOUND,
        "E-400001",
        "_root",
    );

    // The shift of another till of the same outlet, of another outlet and one that is not there.
    for shift in [2, 3, 99] {
        let body = by(refund(1, &line, &cash, Some(shift)), &staff, PIN);
        assert_error(
            &s.till_refund(FIRST, 1, &body).await,
            StatusCode::CONFLICT,
            "E-400007",
            "shiftId",
        );
    }
    // A till names its shift for every tender, because its push needs one.
    accept_tender(&mut s.f, &s.qris).await;
    let qris = s.qris.clone();
    for tender in [&cash, &qris] {
        let body = by(refund(1, &line, tender, None), &staff, PIN);
        assert_error(
            &s.till_refund(FIRST, 1, &body).await,
            StatusCode::BAD_REQUEST,
            "E-400006",
            "shiftId",
        );
    }
    let body = by(refund(1, &line, &qris, Some(2)), &staff, PIN);
    assert_error(
        &s.till_refund(FIRST, 1, &body).await,
        StatusCode::CONFLICT,
        "E-400007",
        "shiftId",
    );
    let body = by(refund(1, &line, &qris, Some(1)), &staff, PIN);
    let result = created(&s.till_refund(FIRST, 1, &body).await).clone();
    assert_eq!(result["shiftId"], id(1001));
    assert_eq!(result["kind"], "edc_qris");
    // It moved no cash.
    assert_eq!(s.f.count("cash_movement").await, 0);
    assert_eq!(s.count_of(&staff).await, 0);

    // A shift that closed is closed for the till too.
    let c = &mut s.tills[FIRST];
    let close = c.ctx.close(c.next, 1, 0);
    c.next += 1;
    ok(&s.f.push(&s.tills[FIRST].till, &[close], 0).await);
    let body = by(refund(2, &line, &qris, Some(1)), &staff, PIN);
    assert_error(
        &s.till_refund(FIRST, 1, &body).await,
        StatusCode::CONFLICT,
        "E-400007",
        "shiftId",
    );
}

#[tokio::test]
async fn a_cash_refund_reaches_the_till_that_owns_the_shift_and_no_other() {
    let mut s = shop().await;
    s.bill(FIRST, 1, 1).await;
    s.bill(FIRST, 2, 1).await;
    let cursors = [
        first_cursor(&s.f, &s.tills[FIRST].till).await,
        first_cursor(&s.f, &s.tills[SECOND].till).await,
        first_cursor(&s.f, &s.tills[OTHER_OUTLET].till).await,
    ];
    assert_eq!(s.expected_cash(1).await, 88_000);

    created(&s.cash_refund(FIRST, 1, 1, PIN).await);
    assert_eq!(s.expected_cash(1).await, 66_000);
    let movement = id(8001);

    // The till that made the refund learns the movement from its pull, once.
    let (changes, next) = outlet_changes(&s.f, &s.tills[FIRST].till, &cursors[FIRST]).await;
    let pulled = cash_refunds(&changes);
    assert_eq!(pulled.len(), 1, "{changes:?}");
    assert_eq!(pulled[0]["action"], "upsert");
    assert_eq!(pulled[0]["id"], movement);
    let body = &pulled[0]["cashRefund"];
    assert_eq!(body["id"], movement);
    assert_eq!(body["shiftId"], id(1001));
    assert_eq!(body["kind"], "cash_refund");
    assert_eq!(body["amount"], 22_000);
    assert_eq!(body["note"], Value::Null);
    assert_eq!(body.get("reason"), Some(&Value::Null));
    assert_eq!(body["createdBy"]["id"], s.staff);
    assert_eq!(pulled[0]["staffProfile"], Value::Null);
    // The till queues the same refund, which moves and stamps nothing.
    let c = &mut s.tills[FIRST];
    let payload = pushed_refund(&c.ctx, 1, 1, &[(5001, 1, 22_000)], &s.cash, "cash");
    let queued = c.ctx.refund(c.next, payload);
    c.next += 1;
    let reply = s.f.push(&s.tills[FIRST].till, &[queued], 0).await;
    assert_eq!(statuses(&reply), ["applied"], "{}", reply.body);
    let (again, _) = outlet_changes(&s.f, &s.tills[FIRST].till, &next).await;
    assert!(cash_refunds(&again).is_empty());

    // Another till of the outlet and a till of another outlet get nothing, and not a delete, and
    // their cursors move past the change.
    for which in [SECOND, OTHER_OUTLET] {
        let reply =
            s.f.pull(&s.tills[which].till, Some(&cursors[which]), 500)
                .await;
        let result = ok(&reply);
        assert!(cash_refunds(result["changes"].as_array().unwrap()).is_empty());
        let next = result["nextCursor"].as_str().unwrap();
        assert_ne!(next, cursors[which]);
        let (after, _) = outlet_changes(&s.f, &s.tills[which].till, next).await;
        assert!(after.is_empty());
    }
    // A page that ends in the change has no more to give, and the cursor of the owner moves on.
    let reply =
        s.f.pull(&s.tills[FIRST].till, Some(&cursors[FIRST]), 1)
            .await;
    assert_eq!(ok(&reply)["changes"].as_array().unwrap().len(), 1);

    // A full download of the till holds the cash refunds of its open shifts, and no other till's.
    let reply = s.f.pull(&s.tills[FIRST].till, None, 500).await;
    let full = ok(&reply)["changes"].as_array().unwrap().clone();
    assert_eq!(cash_refunds(&full).len(), 1);
    for which in [SECOND, OTHER_OUTLET] {
        let reply = s.f.pull(&s.tills[which].till, None, 500).await;
        assert!(cash_refunds(ok(&reply)["changes"].as_array().unwrap()).is_empty());
    }

    // The shift closes: the full download no longer holds it, and a till that did not pull yet still
    // gets the refund from the log.
    let c = &mut s.tills[FIRST];
    let close = c.ctx.close(c.next, 1, 66_000);
    c.next += 1;
    ok(&s.f.push(&s.tills[FIRST].till, &[close], 0).await);
    let reply = s.f.pull(&s.tills[FIRST].till, None, 500).await;
    assert!(cash_refunds(ok(&reply)["changes"].as_array().unwrap()).is_empty());
    let (late, _) = outlet_changes(&s.f, &s.tills[FIRST].till, &cursors[FIRST]).await;
    assert_eq!(cash_refunds(&late).len(), 1);
}

#[tokio::test]
async fn a_cash_refund_of_the_back_office_reaches_the_till_of_the_shift() {
    let mut s = shop().await;
    s.bill(SECOND, 1, 2).await;
    let cursor = first_cursor(&s.f, &s.tills[SECOND].till).await;
    let first = first_cursor(&s.f, &s.tills[FIRST].till).await;
    let body = refund(1, &[(5001, 1)], &s.cash, Some(2));
    let reply = s.f.post(&refunds_path(1), &s.owner, &body).await;
    assert_eq!(created(&reply)["deviceId"], Value::Null);

    let (changes, _) = outlet_changes(&s.f, &s.tills[SECOND].till, &cursor).await;
    let pulled = cash_refunds(&changes);
    assert_eq!(pulled.len(), 1);
    assert_eq!(pulled[0]["cashRefund"]["amount"], 22_000);
    assert_eq!(pulled[0]["cashRefund"]["shiftId"], id(1002));
    let (others, _) = outlet_changes(&s.f, &s.tills[FIRST].till, &first).await;
    assert!(cash_refunds(&others).is_empty());
}

#[tokio::test]
async fn a_repeat_needs_the_pin_again_and_the_same_staff_member() {
    let mut s = shop().await;
    s.bill(FIRST, 1, 1).await;
    let manager = s.profile(41, "Manager", &[1]).await;
    let (staff, cash) = (s.staff.clone(), s.cash.clone());
    let body = by(refund(1, &[(5001, 1)], &cash, Some(1)), &staff, PIN);
    let first = created(&s.till_refund(FIRST, 1, &body).await).clone();
    let before = s.totals().await;

    let reply = s.till_refund(FIRST, 1, &body).await;
    assert_eq!(ok(&reply), &first);
    assert_eq!(s.totals().await, before);

    // The repeat with a wrong PIN is refused and counted, and the refund is not read by it.
    let wrong = by(body.clone(), &staff, WRONG);
    wrong_pin(&s.till_refund(FIRST, 1, &wrong).await);
    assert_eq!(s.count_of(&staff).await, 1);

    // Another staff member with the right PIN has not made this refund.
    let other = by(body.clone(), &manager, OTHER_PIN);
    id_conflict(&s.till_refund(FIRST, 1, &other).await);
    assert_eq!(s.totals().await, before);
    // Nor has the back office.
    let mut office = body.clone();
    office.as_object_mut().unwrap().remove("staffId");
    office.as_object_mut().unwrap().remove("staffPin");
    id_conflict(&s.f.post(&refunds_path(1), &s.owner, &office).await);
}

#[tokio::test]
async fn the_back_office_sends_no_staff_member() {
    let mut s = shop().await;
    s.bill(FIRST, 1, 1).await;
    let (staff, cash) = (s.staff.clone(), s.cash.clone());
    let body = refund(1, &[(5001, 1)], &cash, Some(1));
    let mut with_id = body.clone();
    with_id["staffId"] = json!(staff);
    bad_body(
        &s.f.post(&refunds_path(1), &s.owner, &with_id).await,
        "staffId",
    );
    let mut with_pin = body.clone();
    with_pin["staffPin"] = json!(PIN);
    bad_body(
        &s.f.post(&refunds_path(1), &s.owner, &with_pin).await,
        "staffPin",
    );
    let mut nulls = body.clone();
    nulls["staffId"] = Value::Null;
    nulls["staffPin"] = Value::Null;
    created(&s.f.post(&refunds_path(1), &s.owner, &nulls).await);
    assert_eq!(s.count_of(&staff).await, 0);

    // The shift of a back-office refund is any open shift of the outlet, whatever its till.
    s.bill(FIRST, 2, 1).await;
    let body = refund(2, &[(5002, 1)], &cash, Some(2));
    assert_eq!(
        created(&s.f.post(&refunds_path(2), &s.owner, &body).await)["shiftId"],
        id(1002)
    );
}

#[tokio::test]
async fn a_till_has_thirty_pin_checks_in_ten_minutes() {
    let mut s = shop().await;
    s.bill(FIRST, 1, 1).await;
    let (cash, unknown) = (s.cash.clone(), id(99));
    let body = by(refund(1, &[(5001, 1)], &cash, Some(1)), &unknown, WRONG);
    for _ in 0..30 {
        wrong_pin(&s.till_refund(FIRST, 1, &body).await);
    }
    let reply = s.till_refund(FIRST, 1, &body).await;
    assert_error(&reply, StatusCode::TOO_MANY_REQUESTS, "E-100007", "_root");
    assert!(reply.headers.contains_key("retry-after"));
    // The right PIN of a real profile is refused the same way, and counts nothing.
    let staff = s.staff.clone();
    let reply = s.cash_refund(FIRST, 1, 1, PIN).await;
    assert_error(&reply, StatusCode::TOO_MANY_REQUESTS, "E-100007", "_root");
    assert_eq!(s.count_of(&staff).await, 0);
    // Another till has its own budget: it gets as far as the sale, which is not in its outlet.
    let body = by(refund(1, &[(5001, 1)], &cash, Some(3)), &staff, PIN);
    assert_error(
        &s.till_refund(OTHER_OUTLET, 1, &body).await,
        StatusCode::NOT_FOUND,
        "E-400001",
        "_root",
    );
}

#[tokio::test]
async fn a_cookie_with_the_fields_of_a_device_and_a_token_that_is_no_device_are_refused() {
    let mut s = shop().await;
    s.bill(FIRST, 1, 1).await;
    let (staff, cash) = (s.staff.clone(), s.cash.clone());
    let body = by(refund(1, &[(5001, 1)], &cash, Some(1)), &staff, PIN);
    // A user sends no staff member, whatever the fields say.
    bad_body(
        &s.f.post(&refunds_path(1), &s.owner, &body).await,
        "staffId",
    );
    // A token that is neither a session nor a device, and the access token of the owner app, which
    // is read-only.
    let signed_in = post_json(
        &s.f.app,
        APP_SIGN_IN,
        json!({"email": EMAIL, "password": PASSWORD}),
    )
    .await;
    let app_token = ok(&signed_in)["accessToken"].as_str().unwrap().to_owned();
    for token in ["0".repeat(64), app_token] {
        let reply = send(
            &s.f.app,
            sync_post(&refunds_path(1), &token, None, body.to_string()),
        )
        .await;
        assert_error(&reply, StatusCode::UNAUTHORIZED, "E-110006", "_root");
    }
    assert_eq!(s.count_of(&staff).await, 0);
}

#[tokio::test]
async fn wrong_pins_from_one_outlet_never_count_against_a_profile_of_another() {
    let mut s = shop().await;
    s.bill(OTHER_OUTLET, 3, 3).await;
    let far_manager = s.profile(42, "Manager", &[2]).await;
    let cash = s.cash.clone();
    // A hard lock that is already there is not told to a device of another outlet either.
    s.f.run(&format!(
        "update staff set lock_state = 'hard', locked_at = now() where id = '{far_manager}'"
    ))
    .await;
    let body = by(
        refund(1, &[(5001, 1)], &cash, Some(1)),
        &far_manager,
        OTHER_PIN,
    );
    wrong_pin(&s.till_refund(FIRST, 1, &body).await);
    s.f.run(&format!(
        "update staff set lock_state = 'none', locked_at = null where id = '{far_manager}'"
    ))
    .await;

    // Ten wrong PINs would hard-lock it, and the cashiers of its own outlet with it.
    let body = by(refund(1, &[(5001, 1)], &cash, Some(1)), &far_manager, WRONG);
    for _ in 0..10 {
        wrong_pin(&s.till_refund(FIRST, 1, &body).await);
    }
    assert_eq!(s.count_of(&far_manager).await, 0);
    assert_eq!(s.lock_state_of(&far_manager).await, "none");
    assert!(!s.is_timed_locked(&far_manager).await);
    assert_eq!(s.f.audit_entries("staff.lock").await, 0);

    let body = by(
        refund(3, &[(5003, 1)], &cash, Some(3)),
        &far_manager,
        OTHER_PIN,
    );
    created(&s.till_refund(OTHER_OUTLET, 3, &body).await);
}

#[tokio::test]
async fn a_right_pin_with_nothing_to_reset_writes_nothing() {
    let mut s = shop().await;
    s.bill(FIRST, 1, 1).await;
    s.bill(FIRST, 2, 1).await;
    let staff = s.staff.clone();
    let updated = |staff: &str| format!("select updated_at::text from staff where id = '{staff}'");
    let before: String = s.f.scalar(&updated(&staff)).await;
    created(&s.cash_refund(FIRST, 1, 1, PIN).await);
    created(&s.cash_refund(FIRST, 2, 1, PIN).await);
    assert_eq!(s.f.scalar::<String>(&updated(&staff)).await, before);

    // A reset is a write, and so is a wrong PIN: both move it.
    wrong_pin(&s.cash_refund(FIRST, 1, 1, WRONG).await);
    let counted: String = s.f.scalar(&updated(&staff)).await;
    assert_ne!(counted, before);
    // The repeat of a refund that was made already, with the right PIN, resets the count.
    ok(&s.cash_refund(FIRST, 1, 1, PIN).await);
    assert_eq!(s.count_of(&staff).await, 0);
    assert_ne!(s.f.scalar::<String>(&updated(&staff)).await, counted);
}

#[tokio::test]
async fn two_wrong_pins_at_once_never_pass_the_bound() {
    let mut s = shop().await;
    s.bill(FIRST, 1, 1).await;
    let staff = s.staff.clone();
    // At 4 the first wrong PIN is the fifth and the second finds the profile locked. At 9 the first
    // is the tenth and the second finds it hard locked.
    for (start, end, hard) in [(4, 5, "none"), (9, 10, "hard")] {
        s.f.run(&format!(
            "update staff set failed_pin_count = {start}, pin_locked_until = null where id = '{staff}'"
        ))
        .await;
        let (one, two) = tokio::join!(
            s.cash_refund(FIRST, 1, 1, WRONG),
            s.cash_refund(SECOND, 1, 2, WRONG)
        );
        let mut codes: Vec<String> = [&one, &two]
            .iter()
            .map(|reply| reply.body["errors"][0]["code"].as_str().unwrap().to_owned())
            .collect();
        codes.sort();
        assert_eq!(codes, ["E-160005", "E-160006"], "{} {}", one.body, two.body);
        assert_eq!(s.count_of(&staff).await, end);
        assert_eq!(s.lock_state_of(&staff).await, hard);
    }
}

fn sale_refunds(changes: &[Value]) -> Vec<&Value> {
    changes
        .iter()
        .filter(|change| change["entity"] == "sale_refund")
        .collect()
}

fn refund_ids(changes: &[Value]) -> Vec<String> {
    sale_refunds(changes)
        .iter()
        .map(|change| change["id"].as_str().unwrap().to_owned())
        .collect()
}

impl Shop {
    // Pushes the refund `n` of one unit of the sale `sale` that the till `which` made.
    async fn push_refund(&mut self, which: usize, n: u32, sale: u32, shift: u32) -> Value {
        let c = &mut self.tills[which];
        let line = [(5000 + sale, 1, 22_000)];
        let mut payload = pushed_refund(&c.ctx, n, sale, &line, &self.qris, "edc_qris");
        payload["shiftId"] = json!(id(1000 + shift));
        let operation = c.ctx.refund(c.next, payload);
        c.next += 1;
        let reply = self
            .f
            .push(&c.till, std::slice::from_ref(&operation), 0)
            .await;
        assert_eq!(statuses(&reply), ["applied"], "{}", reply.body);
        operation
    }

    async fn version(&mut self) -> i64 {
        let tenant = self.f.tenant().await;
        self.f.version(&tenant).await
    }

    // The ids of the refunds in a full download of the till `which`, read in pages of `limit`.
    async fn downloaded_refunds(&self, which: usize, limit: i64) -> Vec<String> {
        let mut ids = Vec::new();
        let mut cursor: Option<String> = None;
        loop {
            let reply = self
                .f
                .pull(&self.tills[which].till, cursor.as_deref(), limit)
                .await;
            let result = ok(&reply);
            ids.extend(refund_ids(result["changes"].as_array().unwrap()));
            cursor = Some(result["nextCursor"].as_str().unwrap().to_owned());
            if result["hasMore"] == false {
                return ids;
            }
        }
    }
}

#[tokio::test]
async fn a_refund_by_another_tender_reaches_the_till_that_made_the_sale_and_no_other() {
    let mut s = shop().await;
    accept_tender(&mut s.f, &s.qris).await;
    s.bill(FIRST, 1, 1).await;
    let cursor = first_cursor(&s.f, &s.tills[FIRST].till).await;
    let second = first_cursor(&s.f, &s.tills[SECOND].till).await;
    let body = refund(1, &[(5001, 1)], &s.qris, None);
    let first = created(&s.f.post(&refunds_path(1), &s.owner, &body).await).clone();

    let (changes, _) = outlet_changes(&s.f, &s.tills[FIRST].till, &cursor).await;
    let pulled = sale_refunds(&changes);
    assert_eq!(pulled.len(), 1, "{changes:?}");
    assert_eq!(pulled[0]["action"], "upsert");
    assert_eq!(pulled[0]["id"], id(8001));
    assert_eq!(
        pulled[0]["saleRefund"],
        json!({
            "id": id(8001),
            "saleId": sale_id(1),
            "createdAt": first["createdAt"],
            "lines": [{"saleLineId": id(5001), "quantity": 1}],
        })
    );
    assert!(cash_refunds(&changes).is_empty());

    let (others, next) = outlet_changes(&s.f, &s.tills[SECOND].till, &second).await;
    assert!(others.is_empty(), "{others:?}");
    assert_ne!(next, second);
    assert!(s.downloaded_refunds(SECOND, 500).await.is_empty());

    // A repeat stamps nothing.
    let before = s.version().await;
    ok(&s.f.post(&refunds_path(1), &s.owner, &body).await);
    assert_eq!(s.version().await, before);
}

#[tokio::test]
async fn a_cash_refund_of_the_back_office_comes_as_both_changes_with_one_id() {
    let mut s = shop().await;
    s.bill(FIRST, 1, 1).await;
    let cursor = first_cursor(&s.f, &s.tills[FIRST].till).await;
    let body = refund(1, &[(5001, 1)], &s.cash, Some(1));
    created(&s.f.post(&refunds_path(1), &s.owner, &body).await);

    let (changes, _) = outlet_changes(&s.f, &s.tills[FIRST].till, &cursor).await;
    assert_eq!(refund_ids(&changes), [id(8001)]);
    assert_eq!(cash_refunds(&changes)[0]["id"], id(8001));
}

#[tokio::test]
async fn a_pushed_refund_comes_to_the_till_of_the_sale_only_when_another_till_made_it() {
    let mut s = shop().await;
    accept_tender(&mut s.f, &s.qris).await;
    s.bill(FIRST, 1, 1).await;
    let cursor = first_cursor(&s.f, &s.tills[FIRST].till).await;

    let before = s.version().await;
    s.push_refund(FIRST, 1, 1, 1).await;
    assert_eq!(s.version().await, before);

    let operation = s.push_refund(SECOND, 2, 1, 2).await;
    let (changes, next) = outlet_changes(&s.f, &s.tills[FIRST].till, &cursor).await;
    assert_eq!(refund_ids(&changes), [id(8002)]);

    // Neither the same operation nor the same refund in a new one stamps it again.
    let reply = s.f.push(&s.tills[SECOND].till, &[operation], 0).await;
    assert_eq!(statuses(&reply), ["duplicate"], "{}", reply.body);
    s.push_refund(SECOND, 2, 1, 2).await;
    let (again, _) = outlet_changes(&s.f, &s.tills[FIRST].till, &next).await;
    assert!(again.is_empty(), "{again:?}");
}

#[tokio::test]
async fn a_full_download_holds_the_refunds_of_the_sales_of_the_last_14_days() {
    let mut s = shop().await;
    accept_tender(&mut s.f, &s.qris).await;
    for n in 1..=4 {
        s.bill(FIRST, n, 1).await;
        s.push_refund(FIRST, n, n, 1).await;
    }
    let cursor = first_cursor(&s.f, &s.tills[FIRST].till).await;
    s.f.run(&format!(
        "update sale set sold_at = now() - interval '15 days' where id = '{}';
         update sale set sold_at = now() - interval '13 days' where id = '{}'",
        sale_id(1),
        sale_id(2)
    ))
    .await;

    assert_eq!(
        s.downloaded_refunds(FIRST, 1).await,
        [id(8002), id(8003), id(8004)]
    );
    assert!(s.downloaded_refunds(SECOND, 1).await.is_empty());

    // A page of changes also holds the refund of an older sale.
    let mut body = refund(1, &[(5001, 1)], &s.qris, None);
    body["id"] = json!(id(8005));
    created(&s.f.post(&refunds_path(1), &s.owner, &body).await);
    let (changes, _) = outlet_changes(&s.f, &s.tills[FIRST].till, &cursor).await;
    assert_eq!(refund_ids(&changes), [id(8005)]);

    // A till that moved to another outlet refunds no sale of the first one there.
    let device = s.tills[FIRST].till.device.device.clone();
    s.tills[FIRST].till = s.f.till_of(&s.owner, 2, &KEY_A, Some(&device)).await;
    assert!(s.downloaded_refunds(FIRST, 500).await.is_empty());
}

// The first refund is applied when the second one waits for its sale. The counter of the tenant must
// still be free then.
#[tokio::test]
async fn a_push_takes_the_change_counter_only_after_its_last_operation() {
    let mut s = shop().await;
    accept_tender(&mut s.f, &s.qris).await;
    s.bill(FIRST, 1, 1).await;
    s.bill(FIRST, 2, 1).await;
    let c = &mut s.tills[SECOND];
    let operations: Vec<Value> = [1, 2]
        .into_iter()
        .map(|n| {
            let line = [(5000 + n, 1, 22_000)];
            let mut payload = pushed_refund(&c.ctx, n, n, &line, &s.qris, "edc_qris");
            payload["shiftId"] = json!(id(1002));
            let operation = c.ctx.refund(c.next, payload);
            c.next += 1;
            operation
        })
        .collect();
    let mut held =
        s.f.hold(&format!(
            "select 1 from sale where id = '{}' for update",
            sale_id(2)
        ))
        .await;
    let f = &s.f;
    let till = &s.tills[SECOND].till;
    let release = async {
        until_waiting(&mut f.db.connect("postgres").await, 1).await;
        // Fails at once when the push holds the counter.
        let mut counter = f
            .hold("select 1 from tenant_change_seq for update nowait")
            .await;
        commit_once_waiting(f, &mut counter, 1).await;
        commit_once_waiting(f, &mut held, 1).await;
    };
    let (reply, ()) = tokio::join!(f.push(till, &operations, 0), release);
    assert_eq!(statuses(&reply), ["applied", "applied"], "{}", reply.body);
}

#[tokio::test]
async fn the_lines_of_a_pulled_refund_are_in_the_order_of_the_receipt() {
    let mut s = shop().await;
    accept_tender(&mut s.f, &s.qris).await;
    // The first line of the receipt has the higher id.
    let c = &mut s.tills[FIRST];
    let lines = vec![
        plain_line(5902, 1, COFFEE, 1, 0),
        plain_line(5901, 2, COFFEE, 1, 0),
    ];
    let sale = c.ctx.sale(c.next, free_sale(&c.ctx, 1, lines));
    c.next += 1;
    let reply = s.f.push(&s.tills[FIRST].till, &[sale], 0).await;
    assert_eq!(statuses(&reply), ["applied"], "{}", reply.body);
    let body = refund(1, &[(5901, 1), (5902, 1)], &s.qris, None);
    created(&s.f.post(&refunds_path(1), &s.owner, &body).await);

    let reply = s.f.pull(&s.tills[FIRST].till, None, 500).await;
    let changes = ok(&reply)["changes"].as_array().unwrap();
    assert_eq!(
        sale_refunds(changes)[0]["saleRefund"]["lines"],
        json!([
            {"saleLineId": id(5902), "quantity": 1},
            {"saleLineId": id(5901), "quantity": 1},
        ])
    );
}
