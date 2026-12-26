// The state of the tills of a shop on the console and their failed operations
// (`docs/contract/platform.md`, "listPlatformTills" and "Failed operations"): what sets one aside,
// what takes it off the list again, and how little of it Lumio staff see.

use axum::http::StatusCode;
use serde_json::{Value, json};

use crate::common::{
    Reply, app_with_inbox, assert_error, denied,
    device::{KEY_A, KEY_B, Till},
    fixture::{column, id, ok},
    platform::Platform,
    platform_shop::{Shop, TENANTS, UNKNOWN},
    query_refused, run, send, sign_up,
    sync::{bill, cash_id, flags, op, pushed_refund, statuses},
};

const OTHER_EMAIL: &str = "budi@kopibudi.example";

fn tills_path(tenant: &str) -> String {
    format!("{TENANTS}/{tenant}/tills")
}

fn failed_path(tenant: &str, till: &str) -> String {
    format!("{TENANTS}/{tenant}/tills/{till}/failed-operations")
}

// What the server keeps of a failed operation beside the operation: field, type and record.
type Kept = (Option<String>, Option<String>, Option<String>);

impl Shop {
    async fn failed(&self) -> Vec<Value> {
        let path = failed_path(&self.tenant, &self.till.device.device);
        let list = self.on_console(&path).await;
        list.as_array().unwrap().clone()
    }

    async fn push(&self, operations: &[Value]) -> Vec<String> {
        let reply = self.f.push(&self.till, operations, 0).await;
        statuses(&reply).into_iter().map(str::to_owned).collect()
    }

    async fn kept(&mut self) -> Vec<Kept> {
        sqlx::query_as(
            "select field, op_type, record_id::text from sync_quarantine order by sequence",
        )
        .fetch_all(&mut self.f.superuser)
        .await
        .unwrap()
    }

    // One operation of each type that names a record, from sequence 1 on, in an order in which the
    // server applies them all.
    async fn one_of_each(&mut self) -> Vec<Value> {
        let cash = cash_id(&mut self.f).await;
        let ctx = &self.ctx;
        let refund = pushed_refund(ctx, 1, 1, &[(5001, 1, 22_000)], &cash, "cash");
        vec![
            ctx.open(1, 1, 0),
            ctx.movement(2, 1, "pay_in", 5_000, "Change"),
            ctx.sale(3, bill(ctx, &cash, 1, 1)),
            ctx.refund(4, refund),
            ctx.close(5, 1, 0),
        ]
    }
}

// The operation as a till cannot send it yet: the server refuses its version.
fn too_new(operation: &Value) -> Value {
    let mut operation = operation.clone();
    operation["version"] = json!(2);
    operation
}

// The operation as the till sends it again: at another sequence, with the id of this number.
fn again(operation: &Value, sequence: i64, number: u32) -> Value {
    let mut operation = operation.clone();
    operation["sequence"] = json!(sequence);
    operation["id"] = json!(id(number));
    operation
}

fn text(value: &str) -> Option<String> {
    Some(value.to_owned())
}

#[tokio::test]
async fn an_operation_of_each_type_leaves_the_list_when_it_is_applied_under_a_new_id() {
    let mut shop = Shop::open().await;
    let operations = shop.one_of_each().await;
    let set_aside: Vec<Value> = operations.iter().map(too_new).collect();
    assert_eq!(shop.push(&set_aside).await, ["quarantined"; 5]);
    let kept = |kind: &str, record: u32| (text("version"), text(kind), Some(id(record)));
    assert_eq!(
        shop.kept().await,
        [
            kept("shift.open", 1001),
            kept("cash_movement.create", 2002),
            kept("sale.create", 4001),
            kept("refund.create", 8001),
            kept("shift.close", 1001),
        ]
    );

    // The open and the close of a shift name the same record, and only the one that is applied goes.
    let mut left = column(&json!(shop.failed().await), "id")
        .into_iter()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    assert_eq!(left.len(), 5);
    for (index, operation) in operations.iter().enumerate() {
        let number = index as u32 + 6;
        let sent = again(operation, number.into(), 100 + number);
        assert_eq!(shop.push(&[sent]).await, ["applied"], "{operation}");
        // The newest is first, so the oldest goes from the end.
        left.pop();
        assert_eq!(column(&json!(shop.failed().await), "id"), left);
    }
    // The rows stay: they can be the only copy.
    assert_eq!(shop.f.count("sync_quarantine").await, 5);
}

#[tokio::test]
async fn an_operation_of_each_type_leaves_the_list_when_it_is_applied_under_its_own_id() {
    let mut shop = Shop::open().await;
    let mut operations = shop.one_of_each().await;
    operations.push(op(&shop.ctx.epoch, 6, 6));
    let set_aside: Vec<Value> = operations.iter().map(too_new).collect();
    shop.push(&set_aside).await;
    // The case of a row without the id of its record, such as one from before the column.
    shop.f
        .run("update sync_quarantine set record_id = null, op_type = null")
        .await;

    for (index, operation) in operations.iter().enumerate() {
        assert_eq!(shop.failed().await.len(), 6 - index);
        let number = index as u32 + 1;
        let sent = again(operation, i64::from(number) + 6, number);
        assert_eq!(shop.push(&[sent]).await, ["applied"], "{operation}");
    }
    assert!(shop.failed().await.is_empty());
}

#[tokio::test]
async fn a_lock_report_leaves_the_list_only_by_the_id_of_the_operation() {
    let mut shop = Shop::open().await;
    let report = op(&shop.ctx.epoch, 1, 1);
    shop.push(&[too_new(&report)]).await;
    assert_eq!(
        shop.kept().await,
        [(text("version"), text("staff_lock.report"), None)]
    );

    assert_eq!(shop.push(&[again(&report, 2, 2)]).await, ["applied"]);
    assert_eq!(shop.failed().await.len(), 1);
    assert_eq!(shop.push(&[again(&report, 3, 1)]).await, ["applied"]);
    assert!(shop.failed().await.is_empty());
}

#[tokio::test]
async fn what_cannot_be_read_of_an_operation_is_left_out_and_the_batch_goes_on() {
    let mut shop = Shop::open().await;
    let sale = shop.one_of_each().await[2].clone();
    let changed = |sequence: u32, change: &dyn Fn(&mut Value)| {
        let mut operation = again(&sale, sequence.into(), sequence);
        change(&mut operation);
        operation
    };
    let batch = [
        // A type of a later release, with a name of two words.
        changed(1, &|o| {
            o["type"] = json!("stock_count.create");
            o["stockCountCreate"] = json!({"id": id(77)});
        }),
        changed(2, &|o| o["type"] = json!("sale.update")),
        changed(3, &|o| o["type"] = json!(5)),
        changed(4, &|o| o["type"] = json!("x\u{0}y")),
        changed(5, &|o| o["type"] = json!("x".repeat(65))),
        changed(6, &|o| o["saleCreate"]["id"] = json!("4001")),
        changed(7, &|o| o["saleCreate"]["id"] = json!(4001)),
        changed(8, &|o| o["saleCreate"] = json!([id(4001)])),
        // The database keeps this one as a text, because jsonb refuses it.
        changed(9, &|o| o["saleCreate"]["orderNote"] = json!("a\u{0}b")),
        changed(10, &|o| o["saleCreate"]["lines"][0]["itemId"] = json!("x")),
        // Empty words, and one that starts with a letter of two bytes.
        changed(11, &|o| o["type"] = json!("..é_x")),
    ];
    assert_eq!(shop.push(&batch).await, ["quarantined"; 11]);

    let sale_type = || text("sale.create");
    assert_eq!(
        shop.kept().await,
        [
            (text("type"), text("stock_count.create"), Some(id(77))),
            (text("type"), text("sale.update"), None),
            (text("type"), None, None),
            (text("type"), None, None),
            (text("type"), None, None),
            (text("saleCreate.id"), sale_type(), None),
            (text("saleCreate"), sale_type(), None),
            (text("saleCreate"), sale_type(), None),
            (text("saleCreate.orderNote"), sale_type(), Some(id(4001))),
            (
                text("saleCreate.lines.0.itemId"),
                sale_type(),
                Some(id(4001))
            ),
            (text("type"), text("..é_x"), None),
        ]
    );
    let is_text: bool = shop
        .f
        .scalar("select jsonb_typeof(operation) = 'string' from sync_quarantine where sequence = 9")
        .await;
    assert!(is_text);

    // The sale goes through under the id of the first one, so three are solved.
    assert_eq!(shop.push(&[again(&sale, 12, 1)]).await, ["applied"]);
    let left: Vec<i64> = sqlx::query_scalar(
        "select sequence from sync_quarantine where solved_at is null order by sequence",
    )
    .fetch_all(&mut shop.f.superuser)
    .await
    .unwrap();
    assert_eq!(left, [2, 3, 4, 5, 6, 7, 8, 11]);
    assert_eq!(shop.failed().await.len(), 8);
}

#[tokio::test]
async fn a_clash_and_an_operation_of_an_unknown_enrolment_stay_in_the_list() {
    let mut shop = Shop::open().await;
    let sale = shop.one_of_each().await[2].clone();
    let mut unknown = again(&sale, 1, 1);
    unknown["createdEpoch"] = json!(id(77));
    let mut other_content = again(&sale, 2, 2);
    other_content["saleCreate"]["orderNumber"] = json!("A-018");
    let batch = [unknown, again(&sale, 1, 3), other_content];
    assert_eq!(
        shop.push(&batch).await,
        ["quarantined", "applied", "quarantined"]
    );

    // The same sale is applied once more, and then the ids of the two operations are.
    for sent in [again(&sale, 3, 4), again(&sale, 4, 1), again(&sale, 5, 2)] {
        assert_eq!(shop.push(&[sent]).await, ["applied"]);
    }

    let failed = shop.failed().await;
    assert_eq!(
        column(&json!(failed), "errorCode"),
        ["E-200004", "E-200003"]
    );
    assert_eq!(failed[0]["outletId"], id(1));
    assert_eq!(failed[0]["outletName"], "Pusat");
    assert_eq!(failed[1]["outletId"], json!(null));
    assert_eq!(failed[1]["outletName"], json!(null));
}

// The sale is in the list under many ids, and the lock report many times under one.
#[tokio::test]
async fn an_applied_operation_marks_at_most_a_thousand_and_the_rest_stay() {
    let mut shop = Shop::open().await;
    let sale = shop.one_of_each().await[2].clone();
    let report = op(&shop.ctx.epoch, 2, 2);
    shop.push(&[too_new(&again(&sale, 1, 1)), too_new(&report)])
        .await;
    shop.f
        .run(
            "insert into sync_quarantine
                 (tenant_id, device_id, created_epoch, sequence, op_id, code, outlet_id,
                  operation, op_type, record_id)
             select tenant_id, device_id, created_epoch, sequence,
                 case when record_id is null then op_id else uuidv7() end, code, outlet_id,
                 '{}', op_type, record_id
             from sync_quarantine, generate_series(1, 1004)",
        )
        .await;

    for (number, left) in [(3, 5), (4, 0)] {
        let sent = again(&sale, number.into(), number);
        assert_eq!(shop.push(&[sent]).await, ["applied"]);
        let open = "select count(*) from sync_quarantine
                    where solved_at is null and op_type = 'sale.create'";
        assert_eq!(shop.f.scalar::<i64>(open).await, left);
    }
    assert_eq!(shop.push(&[again(&report, 5, 2)]).await, ["applied"]);
    assert_eq!(shop.failed().await.len(), 5);
}

#[tokio::test]
async fn a_refund_that_is_applied_without_its_sale_solves_its_failed_one() {
    let mut shop = Shop::open().await;
    let refund = shop.one_of_each().await[3].clone();
    shop.push(&[too_new(&again(&refund, 1, 1))]).await;
    assert_eq!(shop.failed().await.len(), 1);

    let sent = [again(&refund, 2, 2)];
    let reply = shop.f.push(&shop.till, &sent, 0).await;
    assert_eq!(statuses(&reply), ["applied"]);
    assert_eq!(flags(&reply), [["unknown_reference"]]);
    assert!(shop.failed().await.is_empty());
}

#[tokio::test]
async fn an_operation_that_is_rolled_back_solves_nothing() {
    let mut shop = Shop::open().await;
    let sale = shop.one_of_each().await[2].clone();
    shop.push(&[too_new(&again(&sale, 1, 1))]).await;

    // The database refuses the date after the operation has its row, so its savepoint goes back.
    let mut no_date = again(&sale, 2, 1);
    no_date["saleCreate"]["soldAt"] = json!("2026-02-30T09:00:00.000Z");
    let batch = [no_date, op(&shop.ctx.epoch, 3, 3)];
    assert_eq!(shop.push(&batch).await, ["quarantined", "applied"]);

    assert_eq!(shop.failed().await.len(), 2);
    // It is the operation as a whole that the server could not take.
    assert_eq!(
        shop.kept().await[1],
        (None, text("sale.create"), Some(id(4001)))
    );
    assert_eq!(shop.push(&[again(&sale, 4, 4)]).await, ["applied"]);
    assert!(shop.failed().await.is_empty());
}

// An operation is solved by a later one, so one that fails after the same sale was applied stays,
// also within one push.
#[tokio::test]
async fn an_operation_that_fails_after_its_record_was_applied_stays_in_the_list() {
    let mut shop = Shop::open().await;
    let sale = shop.one_of_each().await[2].clone();
    let batch = [again(&sale, 1, 1), too_new(&again(&sale, 2, 2))];
    assert_eq!(shop.push(&batch).await, ["applied", "quarantined"]);
    assert_eq!(shop.failed().await.len(), 1);
}

#[tokio::test]
async fn another_shop_with_the_same_ids_keeps_its_failed_operations() {
    let mut shop = Shop::open().await;
    let (other_tenant, other) = other_shop(&mut shop).await;
    let ours = shop.one_of_each().await[2].clone();
    let mut theirs = ours.clone();
    theirs["createdEpoch"] = json!(other.device.epoch);
    shop.push(&[too_new(&again(&ours, 1, 1))]).await;
    let sent = [too_new(&again(&theirs, 1, 1))];
    let pushed = shop.f.push(&other, &sent, 0).await;
    assert_eq!(statuses(&pushed), ["quarantined"]);

    assert_eq!(shop.push(&[again(&ours, 2, 1)]).await, ["applied"]);

    assert!(shop.failed().await.is_empty());
    let path = failed_path(&other_tenant, &other.device.device);
    let list = shop.on_console(&path).await;
    assert_eq!(list.as_array().unwrap().len(), 1);
    let tills = shop.on_console(&tills_path(&other_tenant)).await;
    assert_eq!(tills[0]["failedOperationCount"], 1);

    // Neither shop has the till of the other.
    for (tenant, till) in [
        (&shop.tenant, &other.device.device),
        (&other_tenant, &shop.till.device.device),
    ] {
        till_missing(&read(&shop, &failed_path(tenant, till)).await);
    }
}

// The release before this one names none of the new columns in its insert.
#[tokio::test]
async fn an_operation_that_the_release_before_set_aside_is_listed_and_leaves_by_its_id() {
    let mut shop = Shop::open().await;
    let sale = shop.one_of_each().await[2].clone();
    let mut app = shop.f.db.connect("lumio_app").await;
    run(
        &mut app,
        &format!(
            "set app.tenant_id = '{}';
             insert into sync_quarantine
                 (tenant_id, device_id, created_epoch, sequence, op_id, code, outlet_id,
                  op_created_at, operation, payload_hash, stored_bytes)
             values ('{}', '{}', '{}', 1, '{}', 'E-200003', '{}', now(), '{{}}', null, 1024)",
            shop.tenant,
            shop.tenant,
            shop.till.device.device,
            shop.ctx.epoch,
            id(1),
            id(1),
        ),
    )
    .await;

    assert_eq!(shop.push(&[again(&sale, 1, 2)]).await, ["applied"]);
    assert_eq!(shop.failed().await.len(), 1);
    assert_eq!(shop.push(&[again(&sale, 2, 1)]).await, ["applied"]);
    assert!(shop.failed().await.is_empty());
}

#[tokio::test]
async fn the_pages_hold_every_failed_operation_once_newest_first() {
    let mut shop = Shop::open().await;
    // One push, so they all have the same time and the id decides, and one more that is newer.
    let batch: Vec<Value> = (1..=4)
        .map(|n| too_new(&op(&shop.ctx.epoch, n.into(), n)))
        .collect();
    shop.push(&batch).await;
    shop.push(&[too_new(&op(&shop.ctx.epoch, 5, 5))]).await;
    let expected: Vec<String> =
        sqlx::query_scalar("select id::text from sync_quarantine order by sequence desc")
            .fetch_all(&mut shop.f.superuser)
            .await
            .unwrap();
    let path = failed_path(&shop.tenant, &shop.till.device.device);

    let mut found = Vec::new();
    let mut query = "limit=2".to_owned();
    for size in [2, 2, 1] {
        let reply = read(&shop, &format!("{path}?{query}")).await;
        let page = column(ok(&reply), "id");
        assert_eq!(page.len(), size);
        found.extend(page.into_iter().map(str::to_owned));
        assert_eq!(reply.body["meta"]["hasMore"], found.len() < 5);
        if let Some(next) = reply.body["meta"]["nextCursor"].as_str() {
            query = format!("limit=2&cursor={next}");
        }
    }
    assert_eq!(found, expected);

    let bad = read(&shop, &format!("{path}?cursor=x")).await;
    assert_error(&bad, StatusCode::BAD_REQUEST, "E-100011", "cursor");
    let bad = read(&shop, &format!("{path}?limit=201")).await;
    query_refused(&bad, "limit");
}

#[tokio::test]
async fn the_tills_show_their_contact_and_lock_and_a_removed_one_is_gone() {
    let mut shop = Shop::open().await;
    shop.f.add_outlet(&shop.owner, 2, "cabang").await;
    let locked = shop.f.till(&shop.owner, 2, &KEY_A).await;
    let removed = shop.f.till(&shop.owner, 1, &KEY_B).await;
    let sent = [too_new(&op(&removed.device.epoch, 1, 9))];
    ok(&shop.f.push(&removed, &sent, 0).await);
    shop.push(&[too_new(&op(&shop.ctx.epoch, 1, 1))]).await;
    // The names in other letters, so an order by the bytes would put "Pusat" first.
    let first = shop.till.device.device.clone();
    shop.f
        .run(&format!(
            "update device set last_contact_at = '2026-12-01T00:00:00Z', name = 'Bar'
             where id = '{}';
             update device set name = 'antar' where id = '{}'",
            locked.device.device, removed.device.device
        ))
        .await;
    let logged = shop.f.count("platform_audit").await;
    let path = tills_path(&shop.tenant);
    let name: String = shop
        .f
        .scalar(&format!("select name from device where id = '{first}'"))
        .await;
    assert_eq!(
        column(&shop.on_console(&path).await, "name"),
        ["Bar", "antar", &name]
    );

    ok(&shop.f.revoke(&removed.device.device, &shop.owner).await);

    let tills = shop.on_console(&path).await;
    assert_eq!(tills.as_array().unwrap().len(), 2);
    assert_eq!(
        tills[0],
        json!({
            "id": locked.device.device,
            "name": "Bar",
            "outletId": id(2),
            "outletName": "cabang",
            "state": "locked",
            "lastContactAt": "2026-12-01T00:00:00.000Z",
            "locksAt": "2026-12-08T00:00:00.000Z",
            "failedOperationCount": 0,
        })
    );
    assert_eq!(tills[1]["id"], first);
    assert_eq!(tills[1]["state"], "active");
    assert_eq!(tills[1]["failedOperationCount"], 1);

    till_missing(&read(&shop, &failed_path(&shop.tenant, &removed.device.device)).await);
    till_missing(&read(&shop, &failed_path(&shop.tenant, UNKNOWN)).await);
    // A read of the state writes no entry.
    assert_eq!(shop.f.count("platform_audit").await, logged);
}

// The values of a whole sale are in the database, and none of them may be in the answer.
#[tokio::test]
async fn a_failed_operation_shows_its_time_and_its_code_and_nothing_else() {
    let mut shop = Shop::open().await;
    let operations = shop.one_of_each().await;
    shop.push(&[too_new(&again(&operations[2], 1, 1))]).await;
    let (row, name, at): (String, String, String) = sqlx::query_as(
        "select q.id::text, d.name::text,
                to_char(q.received_at at time zone 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"')
         from sync_quarantine q join device d on d.id = q.device_id",
    )
    .fetch_one(&mut shop.f.superuser)
    .await
    .unwrap();

    assert_eq!(
        json!(shop.failed().await),
        json!([{
            "id": row,
            "deviceId": shop.till.device.device,
            "deviceName": name,
            "outletId": id(1),
            "outletName": "Pusat",
            "failedAt": at,
            "errorCode": "E-200002",
        }])
    );
}

#[tokio::test]
async fn a_role_reads_the_tills_with_the_permission_alone_and_not_without_it() {
    let shop = Shop::open().await;
    let mut p = Platform::on(shop.f.db).await;
    let with = p.staff(&["tills.view"]).await;
    let without = p
        .staff(&[
            "invoices.view",
            "invoices.mark-paid",
            "tenants.extend",
            "audit.view",
        ])
        .await;
    let paths = |tenant: &str, till: &str| [tills_path(tenant), failed_path(tenant, till)];

    for path in paths(&shop.tenant, &shop.till.device.device) {
        ok(&send(&p.app, with.get(&path)).await);
        denied(&send(&p.app, without.get(&path)).await);
    }
    for path in paths(UNKNOWN, &shop.till.device.device) {
        let reply = send(&p.app, with.get(&path)).await;
        assert_error(&reply, StatusCode::NOT_FOUND, "E-700011", "_root");
        // The permission is checked before anything that says whether the shop exists.
        denied(&send(&p.app, without.get(&path)).await);
    }
    query_refused(
        &send(&p.app, with.get(&failed_path(&shop.tenant, "x"))).await,
        "deviceId",
    );
}

async fn read(shop: &Shop, path: &str) -> Reply {
    send(&shop.f.app, shop.console.get(path)).await
}

fn till_missing(reply: &Reply) {
    assert_error(reply, StatusCode::NOT_FOUND, "E-170001", "_root");
}

// Another shop with a till, whose outlet has the same id as the one of the first.
async fn other_shop(shop: &mut Shop) -> (String, Till) {
    // The app with the console sends its emails nowhere.
    let (app, mut inbox) = app_with_inbox(shop.f.db.database()).await;
    sign_up(&app, &mut inbox, OTHER_EMAIL).await;
    let owner = shop.f.sign_in(OTHER_EMAIL).await;
    shop.f.add_outlet(&owner, 1, "Warung").await;
    let till = shop.f.till(&owner, 1, &KEY_B).await;
    let tenant = shop
        .f
        .scalar(&format!(
            "select tenant_id::text from account where email = '{OTHER_EMAIL}'"
        ))
        .await;
    (tenant, till)
}
