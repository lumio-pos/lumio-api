// The shift operations a cashier device pushes (`shift.open`, `shift.close`, `cash_movement.create`)
// and the routes that read shifts and force one closed.

use axum::http::StatusCode;
use serde_json::{Value, json};

use crate::common::{
    Reply, SignedIn, assert_error, denied,
    device::{KEY_A, KEY_B, Till},
    fixture::{Fixture, column, id, ok},
    invalid_query, out_of_scope, query_refused,
    sync::{Ctx, error, flags, flags_of, results, statuses, till_shop},
};

const MANAGER_EMAIL: &str = "dewi@warungsiti.example";
const CASHIER_EMAIL: &str = "agus@warungsiti.example";
const SHIFTS: &str = "/shifts";

fn shift_path(number: u32) -> String {
    format!("{SHIFTS}/{}", id(number))
}

fn close_path(number: u32) -> String {
    format!("{SHIFTS}/{}/close", id(number))
}

fn movements_path(number: u32) -> String {
    format!("{SHIFTS}/{}/cash-movements", id(number))
}

impl Fixture {
    async fn shift_column(&mut self, number: u32, column: &str) -> String {
        self.scalar(&format!(
            "select {column}::text from shift where id = '{}'",
            id(1000 + number)
        ))
        .await
    }
}

struct Shop {
    f: Fixture,
    owner: SignedIn,
    till: Till,
    ctx: Ctx,
}

fn with(mut operation: Value, field: &str, key: &str, value: Value) -> Value {
    operation[field][key] = value;
    operation
}

async fn shop() -> Shop {
    let (f, owner, till, ctx) = till_shop(&["Kedai 1", "Kedai 2"]).await;
    Shop {
        f,
        owner,
        till,
        ctx,
    }
}

impl Shop {
    async fn push(&self, operations: &[Value]) -> Reply {
        self.f.push(&self.till, operations, 0).await
    }

    async fn shift(&self, number: u32) -> Value {
        let reply = self.f.get(&shift_path(1000 + number), &self.owner).await;
        ok(&reply).clone()
    }
}

fn not_found(reply: &Reply) {
    assert_error(reply, StatusCode::NOT_FOUND, "E-150001", "_root");
}

// ---- Pushed operations ---------------------------------------------------------------------

#[tokio::test]
async fn a_shift_opens_takes_cash_and_closes_with_the_difference() {
    let mut s = shop().await;
    let c = &s.ctx;
    let tenant = s.f.tenant().await;
    let version = s.f.version(&tenant).await;
    let reply = s
        .push(&[
            c.open(1, 1, 500_000),
            c.movement(2, 1, "pay_in", 10_000, "Kembalian"),
            c.movement(3, 1, "pay_out", 2_500, "Parkir"),
            c.close(4, 1, 507_000),
        ])
        .await;
    assert_eq!(statuses(&reply), ["applied"; 4]);
    assert_eq!(flags(&reply), [[""; 0]; 4]);

    let detail = s.shift(1).await;
    let shift = &detail["shift"];
    assert_eq!(shift["status"], "closed");
    assert_eq!(shift["outletId"], id(1));
    assert_eq!(shift["deviceId"], s.till.device.device);
    assert_eq!(shift["openingFloat"], 500_000);
    assert_eq!(shift["expectedCash"], 507_500);
    assert_eq!(shift["countedCash"], 507_000);
    assert_eq!(shift["cashDifference"], -500);
    assert_eq!(shift["closeSource"], "device");
    assert_eq!(shift["openedBy"]["id"], s.ctx.staff);
    assert!(shift["openedBy"]["name"].is_string());
    assert_eq!(shift["flags"], json!([]));
    assert_eq!(detail["cashBreakdown"]["payIns"], 10_000);
    assert_eq!(detail["cashBreakdown"]["payOuts"], 2_500);
    assert_eq!(detail["tenderTotals"], json!([]));
    let day: String =
        s.f.shift_column(1, "(opened_at at time zone 'Asia/Jakarta')::date")
            .await;
    assert_eq!(shift["businessDate"], day);

    // Each fact is on the audit log, and none of them touches the change log of the tills.
    for action in ["shift.open", "cash_movement.create", "shift.close"] {
        assert!(s.f.audit_entries(action).await >= 1, "{action}");
    }
    assert_eq!(s.f.audit_entries("cash_movement.create").await, 2);
    assert_eq!(s.f.version(&tenant).await, version);

    let movements = s.f.get(&movements_path(1001), &s.owner).await;
    assert_eq!(movements.body["meta"]["total"], 2);
    assert_eq!(
        column(ok(&movements), "kind"),
        ["pay_in", "pay_out"],
        "the oldest first, and a tie in the order of the ids"
    );
}

#[tokio::test]
async fn the_business_date_follows_the_cut_off_of_the_outlet() {
    let mut s = shop().await;
    s.f.run("update outlet_business_day set business_day_cutoff = '04:00'")
        .await;
    // 00:30 in Jakarta on 2 June, which the shift of 1 June still covers. The instant is far in the
    // past, so the clock flag holds whenever the test runs.
    let mut c = s.ctx.clone();
    c.at = "2025-06-01T17:30:00.000Z".to_owned();
    let reply = s.push(&[c.open(1, 1, 0)]).await;
    assert_eq!(flags(&reply), [["clock_out_of_range"]]);
    assert_eq!(s.shift(1).await["shift"]["businessDate"], "2025-06-01");
}

#[tokio::test]
async fn a_second_open_shift_on_one_till_is_flagged_and_kept() {
    let s = shop().await;
    let c = &s.ctx;
    let reply = s.push(&[c.open(1, 1, 0), c.open(2, 2, 0)]).await;
    assert_eq!(statuses(&reply), ["applied", "applied"]);
    assert_eq!(flags(&reply), [vec![], vec!["second_open_on_device"]]);
    assert_eq!(s.shift(1).await["shift"]["flags"], json!([]));
    assert_eq!(
        s.shift(2).await["shift"]["flags"],
        json!(["second_open_on_device"])
    );
}

#[tokio::test]
async fn a_force_close_is_followed_by_what_the_till_pushes() {
    let mut s = shop().await;
    let c = s.ctx.clone();
    ok(&s.push(&[c.open(1, 1, 100_000)]).await);

    let forced =
        s.f.post(
            &close_path(1001),
            &s.owner,
            &json!({"countedCash": 90_000, "note": "The till was lost"}),
        )
        .await;
    let detail = ok(&forced);
    assert_eq!(detail["shift"]["status"], "closed");
    assert_eq!(detail["shift"]["closeSource"], "back_office");
    assert_eq!(detail["shift"]["forceCloseNote"], "The till was lost");
    assert_eq!(detail["shift"]["countedCash"], 90_000);
    assert_eq!(detail["shift"]["cashDifference"], -10_000);
    assert_eq!(detail["shift"]["closedBy"]["id"], s.ctx.staff);
    assert_eq!(detail["shift"]["flags"], json!([]));
    assert_eq!(s.f.audit_entries("shift.force_close").await, 1);
    // A second force close is refused, and the shift is not changed.
    assert_error(
        &s.f.post(
            &close_path(1001),
            &s.owner,
            &json!({"countedCash": 1, "note": "x"}),
        )
        .await,
        StatusCode::CONFLICT,
        "E-150003",
        "_root",
    );

    // Cash that moved is counted after the close, and the shift says so.
    let reply = s.push(&[c.movement(2, 1, "pay_in", 5_000, "Late")]).await;
    assert_eq!(flags(&reply), [["ops_after_close"]]);
    assert_eq!(s.shift(1).await["shift"]["expectedCash"], 105_000);

    // The count of the till replaces the count of the manager, and both are kept.
    let reply = s.push(&[c.close(3, 1, 104_000)]).await;
    assert_eq!(flags(&reply), [["ops_after_close"]]);
    let shift = &s.shift(1).await["shift"];
    assert_eq!(shift["closeSource"], "device");
    assert_eq!(shift["forceCloseNote"], Value::Null);
    assert_eq!(shift["countedCash"], 104_000);
    assert_eq!(shift["cashDifference"], -1_000);
    assert_eq!(shift["flags"], json!(["ops_after_close"]));
    assert_eq!(s.f.shift_column(1, "force_counted_cash").await, "90000");

    // A later close with other values keeps the first close of the till.
    let reply = s.push(&[c.close(4, 1, 1)]).await;
    assert_eq!(flags(&reply), [["ops_after_close"]]);
    assert_eq!(s.shift(1).await["shift"]["countedCash"], 104_000);
}

#[tokio::test]
async fn a_close_that_is_sent_again_changes_nothing() {
    let mut s = shop().await;
    let c = &s.ctx;
    let reply = s
        .push(&[c.open(1, 1, 10), c.close(2, 1, 50), c.close(3, 1, 50)])
        .await;
    assert_eq!(statuses(&reply), ["applied"; 3]);
    assert_eq!(flags(&reply), [[""; 0]; 3]);
    assert_eq!(s.f.audit_entries("shift.close").await, 1);
}

#[tokio::test]
async fn the_outlet_of_a_shift_is_the_outlet_of_the_enrolment_it_was_made_under() {
    let mut s = shop().await;
    let device = s.till.device.device.clone();
    let old = s.ctx.clone();
    // Enrolled again, for the other outlet.
    let till = s.f.till_of(&s.owner, 2, &KEY_A, Some(&device)).await;
    let new = Ctx {
        base: 500,
        epoch: till.device.epoch.clone(),
        ..old.clone()
    };
    let reply =
        s.f.push(&till, &[old.open(1, 1, 0), new.open(1, 2, 0)], 0)
            .await;
    assert_eq!(statuses(&reply), ["applied", "applied"]);
    assert_eq!(s.f.shift_column(1, "outlet_id").await, id(1));
    assert_eq!(s.f.shift_column(2, "outlet_id").await, id(2));
}

#[tokio::test]
async fn a_close_or_a_movement_before_its_open_is_kept_and_counted_when_the_open_comes() {
    let mut s = shop().await;
    let c = &s.ctx;
    let reply = s
        .push(&[
            c.movement(1, 7, "pay_in", 300, "Early"),
            c.close(2, 8, 42),
            c.open(3, 7, 1_000),
        ])
        .await;
    assert_eq!(statuses(&reply), ["applied"; 3]);
    assert_eq!(
        flags(&reply),
        [
            ["unknown_reference"],
            ["unknown_reference"],
            ["unknown_reference"]
        ]
    );
    assert_eq!(s.f.count("cash_movement").await, 1);
    assert_eq!(s.f.count("shift_orphan_op").await, 2);
    // The close that arrived first is not applied, and no shift exists for it.
    assert_eq!(s.f.count("shift").await, 1);
    let shift = &s.shift(7).await["shift"];
    assert_eq!(shift["status"], "open");
    assert_eq!(shift["expectedCash"], 1_300);
    assert_eq!(shift["flags"], json!(["unknown_reference"]));
    let kept: String = s
        .f
        .scalar("select payload->>'countedCash' from shift_orphan_op where op_type = 'shift.close'")
        .await;
    assert_eq!(kept, "42");
}

// Cash that moved before its open is in `expectedCash`, so a value the open cannot trust shows on
// the shift. The other flags of the early op stay on its own result.
#[tokio::test]
async fn an_early_movement_out_of_range_flags_the_shift_when_it_opens() {
    let mut s = shop().await;
    let c = &s.ctx;
    let reply = s
        .push(&[
            c.movement(1, 7, "pay_out", -500, "Negative"),
            c.movement(2, 8, "pay_in", 100, "Fine"),
            c.movement(3, 9, "pay_in", 100, "bad\u{7}note"),
            c.movement(4, 10, "pay_in", 100, "\u{a0} "),
            c.movement(5, 11, "pay_in", 100, &"x".repeat(201)),
            c.open(6, 7, 0),
            c.close(7, 7, 0),
            c.open(8, 8, 0),
            c.close(9, 8, 0),
            c.open(10, 9, 0),
            c.close(11, 9, 0),
            c.open(12, 10, 0),
            c.close(13, 10, 0),
            c.open(14, 11, 0),
        ])
        .await;
    assert_eq!(statuses(&reply), ["applied"; 14]);
    let results = results(&reply);
    let unknown_and_value = vec!["unknown_reference", "value_out_of_range"];
    assert_eq!(flags_of(&results[5]), unknown_and_value);
    assert_eq!(flags_of(&results[7]), ["unknown_reference"]);
    assert_eq!(flags_of(&results[9]), unknown_and_value);
    assert_eq!(flags_of(&results[11]), unknown_and_value);
    assert_eq!(flags_of(&results[13]), unknown_and_value);
    assert_eq!(s.shift(7).await["shift"]["expectedCash"], 500);
    assert_eq!(
        s.shift(7).await["shift"]["flags"],
        json!(["unknown_reference", "value_out_of_range"])
    );
    assert_eq!(
        s.shift(8).await["shift"]["flags"],
        json!(["unknown_reference"])
    );
    assert_eq!(
        s.f.shift_column(7, "flag_reasons").await,
        "{E-150010,E-150011}"
    );
}

#[tokio::test]
async fn a_value_out_of_range_is_stored_as_sent_and_flagged() {
    let mut s = shop().await;
    let c = &s.ctx;
    let long_note = "x".repeat(201);
    let reply = s
        .push(&[
            c.open(1, 1, -5),
            c.movement(2, 1, "pay_in", 0, "Zero"),
            c.movement(3, 1, "pay_in", 100, ""),
            c.movement(4, 1, "pay_in", 100, "   "),
            c.movement(5, 1, "pay_in", 100, &long_note),
            c.movement(6, 1, "pay_in", 100, "bad\u{7}note"),
            c.movement(7, 1, "pay_out", -3, "Negative"),
            c.movement(8, 1, "pay_in", 1, &"x".repeat(200)),
            c.close(9, 1, -1),
        ])
        .await;
    assert_eq!(statuses(&reply), ["applied"; 9]);
    let all = ["value_out_of_range"];
    assert_eq!(
        flags(&reply),
        [
            all.to_vec(),
            all.to_vec(),
            all.to_vec(),
            all.to_vec(),
            all.to_vec(),
            all.to_vec(),
            all.to_vec(),
            vec![],
            all.to_vec()
        ]
    );
    assert_eq!(s.f.count("cash_movement").await, 7);
    assert_eq!(s.f.shift_column(1, "flag_reasons").await, "{E-150011}");
    assert_eq!(s.shift(1).await["shift"]["openingFloat"], -5);
    assert_eq!(s.shift(1).await["shift"]["countedCash"], -1);
}

#[tokio::test]
async fn a_payload_the_server_cannot_read_is_quarantined_and_writes_nothing() {
    let mut s = shop().await;
    let c = &s.ctx;
    let mut no_count = c.close(5, 1, 0);
    no_count["shiftClose"]
        .as_object_mut()
        .unwrap()
        .remove("countedCash");
    let reply = s
        .push(&[
            c.movement(1, 1, "pay_in", 100, "a\u{0}b"),
            c.movement(2, 1, "pay_in", 100, &"x".repeat(1001)),
            c.movement(3, 1, "pay_in", 10_000_000_000_001, "Huge"),
            c.movement(4, 1, "cash_refund", 100, "Refund"),
            no_count,
            with(c.open(6, 1, 0), "shiftOpen", "openedAt", json!("yesterday")),
            with(c.open(7, 1, 0), "shiftOpen", "openingFloat", json!(1.5)),
        ])
        .await;
    assert_eq!(statuses(&reply), ["quarantined"; 7]);
    let fields: Vec<(&str, &str)> = results(&reply).iter().map(error).collect();
    assert_eq!(
        fields,
        [
            ("E-200003", "cashMovementCreate.note"),
            ("E-200003", "cashMovementCreate.note"),
            ("E-200003", "cashMovementCreate.amount"),
            ("E-200003", "cashMovementCreate"),
            ("E-200003", "shiftClose"),
            ("E-200003", "shiftOpen.openedAt"),
            ("E-200003", "shiftOpen"),
        ]
    );
    assert_eq!(flags(&reply), [[""; 0]; 7]);
    for table in ["shift", "cash_movement", "shift_orphan_op"] {
        assert_eq!(s.f.count(table).await, 0, "{table}");
    }
}

#[tokio::test]
async fn a_staff_member_the_tenant_does_not_know_is_flagged_and_the_audit_names_the_till() {
    let mut s = shop().await;
    let mut c = s.ctx.clone();
    c.staff = id(999);
    let reply = s.push(&[c.open(1, 1, 0)]).await;
    assert_eq!(statuses(&reply), ["applied"]);
    assert_eq!(flags(&reply), [["unknown_reference"]]);
    assert_eq!(s.f.shift_column(1, "flag_reasons").await, "{E-150012}");
    let actors: (bool, bool) = sqlx::query_as(
        "select actor_staff_id is null, actor_device_id is not null from audit_event
         where action = 'shift.open'",
    )
    .fetch_one(&mut s.f.superuser)
    .await
    .unwrap();
    assert_eq!(actors, (true, true));
    // The name of a staff member who is not there is null.
    assert_eq!(
        s.shift(1).await["shift"]["openedBy"],
        json!({"id": id(999), "name": null})
    );
}

#[tokio::test]
async fn a_role_without_the_permission_is_flagged_and_the_owner_is_not() {
    let mut s = shop().await;
    let reader: String =
        s.f.scalar(
            "with r as (insert into role (tenant_id, name, is_owner, permissions)
                        select tenant_id, 'Reader', false, '{sales.sell}' from role limit 1
                        returning tenant_id, id)
             insert into staff (tenant_id, name, role_id, has_all_outlets)
             select tenant_id, 'Reader', id, true from r returning id::text",
        )
        .await;
    let mut c = s.ctx.clone();
    let owner = c.open(1, 1, 0);
    c.staff = reader;
    let reply = s
        .push(&[
            owner,
            c.movement(2, 1, "pay_in", 100, "No right"),
            c.close(3, 1, 100),
        ])
        .await;
    assert_eq!(
        flags(&reply),
        [
            vec![],
            vec!["staff_lacked_permission"],
            vec!["staff_lacked_permission"]
        ]
    );
    assert_eq!(statuses(&reply), ["applied"; 3]);
}

#[tokio::test]
async fn a_till_clock_far_from_the_server_clock_is_flagged() {
    let mut s = shop().await;
    let mut c = s.ctx.clone();
    c.at = s.f.at("10 minutes").await;
    let ahead = c.open(1, 1, 0);
    c.at = s.f.at("-8 days").await;
    let behind = c.movement(2, 1, "pay_in", 100, "Old");
    c.at = s.f.at("4 minutes").await;
    let near = c.movement(3, 1, "pay_in", 100, "Near");
    c.at = s.f.at("-6 days").await;
    let recent = c.movement(4, 1, "pay_in", 100, "Recent");
    let reply = s.push(&[ahead, behind, near, recent]).await;
    assert_eq!(
        flags(&reply),
        [
            vec!["clock_out_of_range"],
            vec!["clock_out_of_range"],
            vec![],
            vec![]
        ]
    );
}

#[tokio::test]
async fn an_id_held_with_other_values_is_a_clash_and_the_same_values_change_nothing() {
    let mut s = shop().await;
    let c = &s.ctx;
    let reply = s
        .push(&[
            c.open(1, 1, 100),
            with(c.open(2, 1, 200), "shiftOpen", "openingFloat", json!(200)),
            c.open(3, 1, 100),
            c.movement(4, 1, "pay_in", 100, "First"),
            with(
                c.movement(5, 1, "pay_in", 200, "Other"),
                "cashMovementCreate",
                "movementId",
                json!(id(2004)),
            ),
            with(
                c.movement(6, 1, "pay_in", 100, "First"),
                "cashMovementCreate",
                "movementId",
                json!(id(2004)),
            ),
        ])
        .await;
    assert_eq!(
        statuses(&reply),
        [
            "applied",
            "quarantined",
            "applied",
            "applied",
            "quarantined",
            "applied"
        ]
    );
    assert_eq!(error(&results(&reply)[1]), ("E-200004", "_root"));
    assert_eq!(error(&results(&reply)[4]), ("E-200004", "_root"));
    assert_eq!(s.f.count("cash_movement").await, 1);
    assert_eq!(s.f.audit_entries("shift.open").await, 1);
    assert_eq!(s.f.audit_entries("cash_movement.create").await, 1);
    // What the clash tried to write is rolled back with it.
    assert_eq!(s.shift(1).await["shift"]["openingFloat"], 100);
    assert_eq!(s.shift(1).await["shift"]["expectedCash"], 200);
    assert_eq!(s.f.count("sync_quarantine").await, 2);
}

// ---- Cash reasons --------------------------------------------------------------------------

pub(crate) fn reasoned(movement: Value, reason: impl Into<Value>) -> Value {
    with(movement, "cashMovementCreate", "reason", reason.into())
}

#[tokio::test]
async fn a_movement_keeps_its_reason_and_the_drawer_counts_it_as_before() {
    let mut s = shop().await;
    let c = &s.ctx;
    let reply = s
        .push(&[
            c.open(1, 1, 1_000_000),
            reasoned(
                c.movement(2, 1, "pay_out", 200_000, "Toko Sinar"),
                "stock_purchase",
            ),
            reasoned(c.movement(3, 1, "pay_out", 50_000, "Listrik"), "expense"),
        ])
        .await;
    assert_eq!(statuses(&reply), ["applied"; 3]);
    assert_eq!(flags(&reply), [[""; 0]; 3]);
    assert_eq!(s.shift(1).await["shift"]["expectedCash"], 750_000);

    let reasons = ["stock_purchase", "expense"];
    let movements = s.f.get(&movements_path(1001), &s.owner).await;
    assert_eq!(column(ok(&movements), "reason"), reasons);
    let report =
        s.f.get(&format!("{}/report", shift_path(1001)), &s.owner)
            .await;
    assert_eq!(column(&ok(&report)["cashMovements"], "reason"), reasons);
    let audited: String =
        s.f.scalar(
            "select string_agg(after->>'reason', ',' order by after->>'movementId')
             from audit_event where action = 'cash_movement.create'",
        )
        .await;
    assert_eq!(audited, "stock_purchase,expense");
}

#[tokio::test]
async fn a_wrong_record_is_taken_back_by_the_opposite_one() {
    let s = shop().await;
    let c = &s.ctx;
    let expense = |sequence, kind, amount| {
        reasoned(c.movement(sequence, 1, kind, amount, "Listrik"), "expense")
    };
    let reply = s
        .push(&[
            c.open(1, 1, 1_000_000),
            expense(2, "pay_out", 500_000),
            expense(3, "pay_in", 500_000),
            expense(4, "pay_out", 50_000),
        ])
        .await;
    assert_eq!(statuses(&reply), ["applied"; 4]);
    assert_eq!(flags(&reply), [[""; 0]; 4]);
    let detail = s.shift(1).await;
    assert_eq!(detail["cashBreakdown"]["payOuts"], 550_000);
    assert_eq!(detail["cashBreakdown"]["payIns"], 500_000);
    assert_eq!(detail["shift"]["expectedCash"], 950_000);
    assert_eq!(detail["shift"]["flags"], json!([]));
}

#[tokio::test]
async fn a_reason_the_server_does_not_know_is_stored_as_null_and_flagged() {
    let s = shop().await;
    let c = &s.ctx;
    let reply = s
        .push(&[
            c.open(1, 1, 1_000),
            reasoned(c.movement(2, 1, "pay_out", 300, "Parkir"), "parking"),
            reasoned(c.movement(3, 1, "pay_out", 200, "Parkir"), 5),
        ])
        .await;
    assert_eq!(statuses(&reply), ["applied"; 3]);
    let flagged = vec!["value_out_of_range"];
    assert_eq!(flags(&reply), [vec![], flagged.clone(), flagged]);
    let movements = s.f.get(&movements_path(1001), &s.owner).await;
    assert_eq!(ok(&movements)[0]["reason"], Value::Null);
    assert_eq!(ok(&movements)[1]["reason"], Value::Null);
    let shift = &s.shift(1).await["shift"];
    assert_eq!(shift["expectedCash"], 500);
    assert_eq!(shift["flags"], json!(["value_out_of_range"]));
}

#[tokio::test]
async fn every_reason_of_the_list_is_stored() {
    let s = shop().await;
    let c = &s.ctx;
    let reasons = [
        "stock_purchase",
        "expense",
        "bank_deposit",
        "owner_withdrawal",
        "float_added",
        "cash_withdrawal",
        "other",
    ];
    let mut ops = vec![c.open(1, 1, 1_000)];
    for (sequence, reason) in (2..).zip(reasons) {
        ops.push(reasoned(
            c.movement(sequence, 1, "pay_in", 100, "Kas"),
            reason,
        ));
    }
    let reply = s.push(&ops).await;
    assert_eq!(statuses(&reply), ["applied"; 8]);
    assert_eq!(flags(&reply), [[""; 0]; 8]);
    let movements = s.f.get(&movements_path(1001), &s.owner).await;
    assert_eq!(column(ok(&movements), "reason"), reasons);
}

#[tokio::test]
async fn a_till_that_sends_no_reason_works_as_before() {
    let s = shop().await;
    let c = &s.ctx;
    let reply = s
        .push(&[
            c.open(1, 1, 1_000),
            c.movement(2, 1, "pay_out", 300, "Parkir"),
            reasoned(c.movement(3, 1, "pay_out", 200, "Parkir"), Value::Null),
        ])
        .await;
    assert_eq!(statuses(&reply), ["applied"; 3]);
    assert_eq!(flags(&reply), [[""; 0]; 3]);
    let movements = s.f.get(&movements_path(1001), &s.owner).await;
    assert_eq!(ok(&movements)[0]["reason"], Value::Null);
    assert_eq!(ok(&movements)[1]["reason"], Value::Null);
}

#[tokio::test]
async fn a_repeat_with_another_reason_keeps_the_first() {
    let mut s = shop().await;
    let c = &s.ctx;
    let again = |sequence| {
        with(
            c.movement(sequence, 1, "pay_out", 50_000, "Listrik"),
            "cashMovementCreate",
            "movementId",
            json!(id(2002)),
        )
    };
    let reply = s
        .push(&[
            c.open(1, 1, 100_000),
            reasoned(again(2), "expense"),
            reasoned(again(3), "other"),
            again(4),
        ])
        .await;
    assert_eq!(statuses(&reply), ["applied"; 4]);
    assert_eq!(flags(&reply), [[""; 0]; 4]);
    let movements = s.f.get(&movements_path(1001), &s.owner).await;
    assert_eq!(column(ok(&movements), "reason"), ["expense"]);
    assert_eq!(s.f.audit_entries("cash_movement.create").await, 1);
    assert_eq!(s.shift(1).await["shift"]["expectedCash"], 50_000);
}

// ---- Reads and the force close -------------------------------------------------------------

#[tokio::test]
async fn a_manager_sees_only_the_shifts_of_their_outlets_and_a_cashier_none() {
    let mut s = shop().await;
    let till = s.f.till(&s.owner, 2, &KEY_B).await;
    let other = Ctx {
        base: 500,
        epoch: till.device.epoch.clone(),
        ..s.ctx.clone()
    };
    ok(&s.push(&[s.ctx.open(1, 1, 0)]).await);
    ok(&s.f.push(&till, &[other.open(1, 2, 0)], 0).await);
    let manager =
        s.f.add_staff(MANAGER_EMAIL, "Manager", &[id(1).as_str()])
            .await;
    let cashier = s.f.add_staff(CASHIER_EMAIL, "Cashier", &[]).await;

    let owner_list = s.f.get(SHIFTS, &s.owner).await;
    assert_eq!(column(ok(&owner_list), "id").len(), 2);
    let list = s.f.get(SHIFTS, &manager).await;
    assert_eq!(column(ok(&list), "id"), [id(1001)]);
    ok(&s.f.get(&shift_path(1001), &manager).await);
    ok(&s.f.get(&movements_path(1001), &manager).await);
    // The shift of another outlet is not found, and an outlet outside the scope is refused.
    not_found(&s.f.get(&shift_path(1002), &manager).await);
    not_found(&s.f.get(&movements_path(1002), &manager).await);
    out_of_scope(
        &s.f.get(&format!("{SHIFTS}?outletId={}", id(2)), &manager)
            .await,
    );
    not_found(
        &s.f.post(
            &close_path(1002),
            &manager,
            &json!({"countedCash": 0, "note": "x"}),
        )
        .await,
    );
    not_found(&s.f.get(&shift_path(5000), &s.owner).await);

    denied(&s.f.get(SHIFTS, &cashier).await);
    denied(&s.f.get(&shift_path(1001), &cashier).await);
    denied(&s.f.get(&movements_path(1001), &cashier).await);
    denied(
        &s.f.post(
            &close_path(1001),
            &cashier,
            &json!({"countedCash": 0, "note": "x"}),
        )
        .await,
    );
    // The manager closes a shift of their own outlet.
    ok(&s
        .f
        .post(
            &close_path(1001),
            &manager,
            &json!({"countedCash": null, "note": "Lost"}),
        )
        .await);
    assert_eq!(s.shift(1).await["shift"]["cashDifference"], Value::Null);
}

#[tokio::test]
async fn a_read_only_tenant_pushes_and_reads_shifts_but_cannot_force_close() {
    let mut s = shop().await;
    let c = &s.ctx;
    ok(&s.push(&[c.open(1, 1, 0)]).await);
    s.f.run("update subscription set trial_ends_at = now() - interval '8 days'")
        .await;

    let reply = s.push(&[c.movement(2, 1, "pay_in", 100, "Allowed")]).await;
    assert_eq!(statuses(&reply), ["applied"]);
    ok(&s.f.get(SHIFTS, &s.owner).await);
    ok(&s.f.get(&shift_path(1001), &s.owner).await);
    ok(&s.f.get(&movements_path(1001), &s.owner).await);
    assert_error(
        &s.f.post(
            &close_path(1001),
            &s.owner,
            &json!({"countedCash": 0, "note": "x"}),
        )
        .await,
        StatusCode::FORBIDDEN,
        "E-100010",
        "_root",
    );
    assert_eq!(s.shift(1).await["shift"]["status"], "open");
}

impl Shop {
    // Five shifts of the till with the opening minutes 1, 2, 3, 4 and 4, so the last two tie, the
    // days 2 to 6 of December, and the first two closed.
    async fn add_five_shifts(&mut self) {
        let device = self.till.device.device.clone();
        self.f
            .run(&format!(
                "insert into shift (tenant_id, id, outlet_id, device_id, business_date, opened_at,
                                    opened_by, opening_float)
                 select d.tenant_id, ('0196a3f0-7b3c-7d2e-9c1a-' || lpad(n::text, 12, '0'))::uuid,
                        d.outlet_id, d.id, date '2026-12-01' + n,
                        timestamptz '2026-12-01 10:00+00' + least(n, 4) * interval '1 day',
                        (select id from staff limit 1), 0
                 from device d, generate_series(1, 5) n where d.id = '{device}'"
            ))
            .await;
        self.f
            .run(
                "update shift set status = 'closed', closed_at = opened_at + interval '1 hour',
                     close_received_at = now(), closed_by = opened_by, close_source = 'device',
                     counted_cash = 0
                 where business_date <= date '2026-12-03'",
            )
            .await;
    }
}

fn invalid_cursor(reply: &Reply) {
    assert_error(reply, StatusCode::BAD_REQUEST, "E-100011", "cursor");
}

async fn pages(s: &Shop, query: &str) -> Vec<String> {
    let mut seen = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let path = match &cursor {
            Some(cursor) => format!("{SHIFTS}?{query}&limit=2&cursor={cursor}"),
            None => format!("{SHIFTS}?{query}&limit=2"),
        };
        let page = s.f.get(&path, &s.owner).await;
        seen.extend(column(ok(&page), "id").into_iter().map(str::to_owned));
        let meta = &page.body["meta"];
        if meta["hasMore"] == true {
            cursor = Some(meta["nextCursor"].as_str().unwrap().to_owned());
        } else {
            assert_eq!(meta, &json!({"hasMore": false}));
            return seen;
        }
    }
}

#[tokio::test]
async fn shifts_page_by_keyset_in_both_directions_and_filter() {
    let mut s = shop().await;
    s.add_five_shifts().await;
    let newest_first: Vec<String> =
        sqlx::query_scalar("select id::text from shift order by opened_at desc, id desc")
            .fetch_all(&mut s.f.superuser)
            .await
            .unwrap();
    let mut oldest_first = newest_first.clone();
    oldest_first.reverse();

    assert_eq!(pages(&s, "sort=-openedAt").await, newest_first);
    assert_eq!(pages(&s, "sort=openedAt").await, oldest_first);
    // No sort means the newest first.
    assert_eq!(pages(&s, "status=open").await.len(), 3);

    let closed = pages(&s, "status=closed").await;
    assert_eq!(closed.len(), 2);
    let ranged = pages(
        &s,
        "businessDateFrom=2026-12-03&businessDateTo=2026-12-04&sort=openedAt",
    )
    .await;
    assert_eq!(ranged, [id(2), id(3)]);
    let device = s.till.device.device.clone();
    assert_eq!(pages(&s, &format!("deviceId={device}")).await.len(), 5);
    assert!(pages(&s, &format!("deviceId={}", id(77))).await.is_empty());
    assert_eq!(pages(&s, &format!("outletId={}", id(1))).await.len(), 5);

    // Each answer names the parameter that is wrong. A `status` that is no status cannot be read
    // as a whole, so it is on `_root`.
    for (query, field) in [
        (
            "businessDateFrom=2026-12-05&businessDateTo=2026-12-01",
            "businessDateFrom",
        ),
        ("businessDateFrom=2026-02-30", "businessDateFrom"),
        ("businessDateTo=2026-02-30", "businessDateTo"),
        ("businessDateFrom=2026-13-01", "businessDateFrom"),
        ("businessDateFrom=0000-01-01", "businessDateFrom"),
        ("businessDateTo=20261203", "businessDateTo"),
        ("businessDateFrom=2026-12-3", "businessDateFrom"),
        ("outletId=x", "outletId"),
        ("sort=name", "sort"),
        ("sort=closedAt", "sort"),
        ("limit=0", "limit"),
        ("status=paused", "_root"),
        ("status=bogus", "_root"),
    ] {
        query_refused(
            &s.f.get(&format!("{SHIFTS}?{query}"), &s.owner).await,
            field,
        );
    }
    for cursor in [
        "nope",
        "1~nope",
        "x~0196a3f0-7b3c-7d2e-9c1a-000000000001",
        "",
        // One microsecond before the first instant PostgreSQL holds.
        "-210866803200000001~0196a3f0-7b3c-7d2e-9c1a-000000000001",
    ] {
        invalid_cursor(
            &s.f.get(&format!("{SHIFTS}?cursor={cursor}"), &s.owner)
                .await,
        );
    }
    // The first instant itself is a time the database can compare with.
    let first =
        s.f.get(
            &format!("{SHIFTS}?cursor=-210866803200000000~0196a3f0-7b3c-7d2e-9c1a-000000000001"),
            &s.owner,
        )
        .await;
    ok(&first);
}

#[tokio::test]
async fn shifts_filter_by_a_cash_difference() {
    let mut s = shop().await;
    s.add_five_shifts().await;
    // Shift 1 counts 500 too much and shift 2 is exact. Shift 3 was closed without a count, and
    // shifts 4 and 5 are open.
    s.f.run(&format!(
        "update shift set counted_cash = 500 where id = '{}'",
        id(1)
    ))
    .await;
    s.f.run(&format!(
        "update shift set counted_cash = null where id = '{}'",
        id(3)
    ))
    .await;
    s.f.run(
        "update shift set status = 'closed', closed_at = opened_at + interval '1 hour',
             close_received_at = now(), closed_by = opened_by, close_source = 'device'
         where id = '0196a3f0-7b3c-7d2e-9c1a-000000000003'",
    )
    .await;

    assert_eq!(pages(&s, "hasCashDifference=true").await, [id(1)]);
    assert_eq!(pages(&s, "hasCashDifference=false").await, [id(2)]);
    assert_eq!(pages(&s, "sort=openedAt").await.len(), 5);
}

#[tokio::test]
async fn cash_movements_page_by_number_filter_and_sort() {
    let mut s = shop().await;
    s.add_five_shifts().await;
    s.f.run(
        "insert into cash_movement (tenant_id, id, shift_id, kind, amount, note, created_by, created_at)
         select s.tenant_id, gen_random_uuid(), s.id, case when n % 2 = 1 then 'pay_in' else 'pay_out' end,
                n * 100, 'Note ' || n, s.opened_by, timestamptz '2026-12-01 11:00+00' + n * interval '1 minute'
         from shift s, generate_series(1, 5) n where s.business_date = date '2026-12-02'",
    )
    .await;
    let path = movements_path(1);

    let first = s.f.get(&format!("{path}?pageSize=2"), &s.owner).await;
    assert_eq!(first.body["meta"]["total"], 5);
    assert_eq!(column(ok(&first), "note"), ["Note 1", "Note 2"]);
    let last =
        s.f.get(&format!("{path}?pageSize=2&page=3"), &s.owner)
            .await;
    assert_eq!(column(ok(&last), "note"), ["Note 5"]);
    let newest =
        s.f.get(&format!("{path}?sort=-createdAt&pageSize=2"), &s.owner)
            .await;
    assert_eq!(column(ok(&newest), "note"), ["Note 5", "Note 4"]);
    let outs = s.f.get(&format!("{path}?kind=pay_out"), &s.owner).await;
    assert_eq!(outs.body["meta"]["total"], 2);
    assert_eq!(column(ok(&outs), "kind"), ["pay_out", "pay_out"]);
    assert_eq!(ok(&outs)[0]["createdBy"]["id"], s.ctx.staff);
    invalid_query(&s.f.get(&format!("{path}?kind=bogus"), &s.owner).await);
    not_found(&s.f.get(&movements_path(5000), &s.owner).await);
}
