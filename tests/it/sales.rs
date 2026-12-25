// The reads of sales, `listSales` and `getSale` (`docs/contract/sales-refunds.md`). Every sale is
// made by pushing it through `pushOperations`, as a till does, so the rows are the ones the server
// writes.

use axum::{
    body::Body,
    http::{Method, Request, StatusCode, header},
};
use serde_json::{Value, json};

use crate::common::{
    APP_SIGN_IN, EMAIL, PASSWORD, Reply, SignedIn, assert_error, assert_not_signed_in, bearer,
    denied,
    device::{KEY_A, KEY_B, Till, revoke_path},
    fixture::{Fixture, ITEMS, column, commit_later, created, id, item, ok},
    out_of_scope, post_json, query_refused, run, send, sign_up,
    sync::{COFFEE, Counter, Ctx, bill, cash_and_qris, changed, statuses, till_shop},
};

const MANAGER_EMAIL: &str = "dewi@warungsiti.example";
const CASHIER_EMAIL: &str = "agus@warungsiti.example";
const OTHER_EMAIL: &str = "budi@kopibudi.example";
const SALES: &str = "/sales";
const BREAD: u32 = 3002;

fn sale_id(n: u32) -> String {
    id(4000 + n)
}

fn sale_path(n: u32) -> String {
    format!("{SALES}/{}", sale_id(n))
}

fn not_found(reply: &Reply) {
    assert_error(reply, StatusCode::NOT_FOUND, "E-400001", "_root");
}

// A GET with the access token of a cashier device.
async fn as_till(f: &Fixture, till: &Till, path: &str) -> Reply {
    send(&f.app, bearer(Method::GET, path, &till.access)).await
}

fn ids(reply: &Reply) -> Vec<&str> {
    column(ok(reply), "id")
}

fn sale_ids(numbers: &[u32]) -> Vec<String> {
    numbers.iter().map(|n| sale_id(*n)).collect()
}

struct Shop {
    f: Fixture,
    owner: SignedIn,
    // The till of the first outlet, then the till of the second, each with its shift open.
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
    // 2 coffees then cost 1250.5, which is not a whole number of rupiah.
    let receipt = json!({
        "id": id(1),
        "reference": null,
        "note": null,
        "lines": [{"itemId": id(COFFEE), "quantity": "100", "unitCostAmount": "625.25"}],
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
    // A clean bill (`common::sync::bill`) of the till of the first outlet.
    fn bill(&self, n: u32, shift: u32) -> Value {
        bill(&self.counters[0].ctx, &self.cash, n, shift)
    }

    // The bill with a free second line of bread. It has the same place as the coffee and a higher
    // id, and it is pushed first, so the read has to order by the id after the place.
    fn two_lines(&self, n: u32, shift: u32) -> Value {
        let mut payload = self.bill(n, shift);
        let bread = json!({
            "id": id(5900 + n),
            "position": 1,
            "itemId": id(BREAD),
            "itemName": "Roti bakar",
            "barcode": "8991234567890",
            "recipeVersionId": null,
            "quantity": 1,
            "listUnitPrice": 0,
            "modifiers": [],
            "note": "Toasted",
            "taxRatePercent": null,
            "lineAmount": 0,
            "discounts": [],
            "netAmount": 0,
            "totalAmount": 0,
        });
        payload["lines"].as_array_mut().unwrap().insert(0, bread);
        payload
    }

    // Pushes the sale as the next operation of a till and checks that it was applied.
    async fn sell(&mut self, which: usize, payload: Value) {
        let c = &mut self.counters[which];
        let operation = c.ctx.sale(c.next, payload);
        c.next += 1;
        let reply = self.f.push(&c.till, &[operation], 0).await;
        assert_eq!(statuses(&reply), ["applied"], "{}", reply.body);
    }

    // Three sales in the first outlet with the same time, then two in the second.
    async fn seed(&mut self) {
        for n in 1..=3 {
            let payload = self.bill(n, 1);
            self.sell(0, payload).await;
        }
        for n in 4..=5 {
            let payload = self.bill(n, 2);
            self.sell(1, payload).await;
        }
    }

    async fn list(&self, query: &str) -> Reply {
        self.f.get(&format!("{SALES}?{query}"), &self.owner).await
    }

    // Every id of a list read one row at a time, which follows each `nextCursor` to the end.
    async fn walk(&self, who: &SignedIn, query: &str) -> Vec<String> {
        let mut found = Vec::new();
        let mut cursor: Option<String> = None;
        loop {
            let mut path = format!("{SALES}?{query}&limit=1");
            if let Some(cursor) = &cursor {
                path = format!("{path}&cursor={cursor}");
            }
            let reply = self.f.get(&path, who).await;
            found.extend(ids(&reply).into_iter().map(str::to_owned));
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
                    return found;
                }
            }
        }
    }
}

#[tokio::test]
async fn a_device_reads_only_the_sales_of_its_own_outlet() {
    let mut s = shop().await;
    s.seed().await;
    let (f, first, second) = (&s.f, &s.counters[0].till, &s.counters[1].till);

    let reply = as_till(f, first, SALES).await;
    assert_eq!(ids(&reply), sale_ids(&[3, 2, 1]));
    assert_eq!(ids(&as_till(f, second, SALES).await), sale_ids(&[5, 4]));
    ok(&as_till(f, first, &format!("{SALES}?outletId={}", id(1))).await);
    // Another outlet, one that does not exist, and a sale of another outlet.
    for outlet in [id(2), id(99)] {
        out_of_scope(&as_till(f, first, &format!("{SALES}?outletId={outlet}")).await);
    }
    ok(&as_till(f, first, &sale_path(1)).await);
    not_found(&as_till(f, first, &sale_path(4)).await);
    not_found(&as_till(f, first, &format!("{SALES}/{}", id(99))).await);
    // A filter on the till of another outlet finds nothing, and the rows are not told apart from
    // no sales at all.
    let other = &s.counters[1].till.device.device;
    let reply = as_till(f, first, &format!("{SALES}?deviceId={other}")).await;
    assert_eq!(ids(&reply), Vec::<&str>::new());
    // A device needs no outlet to look up an order number, because its outlet narrows the list.
    let reply = as_till(f, first, &format!("{SALES}?orderNumber=a-017")).await;
    assert_eq!(ids(&reply), sale_ids(&[3, 2, 1]));
}

#[tokio::test]
async fn a_revoked_device_is_refused_a_locked_one_and_a_read_only_tenant_are_served() {
    let mut s = shop().await;
    s.seed().await;
    let device = s.counters[0].till.device.device.clone();

    // A locked device reads, and the read is no contact that unlocks it.
    s.f.run(&format!(
        "update device set last_contact_at = now() - interval '8 days' where id = '{device}'"
    ))
    .await;
    let contact = s.f.last_contact(&device).await;
    let till = &s.counters[0].till;
    assert_eq!(ids(&as_till(&s.f, till, SALES).await), sale_ids(&[3, 2, 1]));
    ok(&as_till(&s.f, till, &sale_path(1)).await);
    assert_eq!(s.f.last_contact(&device).await, contact);

    // A tenant in `read_only` is read by the user and by the device.
    s.f.run("update subscription set trial_ends_at = now() - interval '8 days'")
        .await;
    assert_eq!(ids(&s.list("").await).len(), 5);
    ok(&s.f.get(&sale_path(1), &s.owner).await);
    assert_eq!(ids(&as_till(&s.f, till, SALES).await).len(), 3);
    ok(&as_till(&s.f, till, &sale_path(1)).await);

    // A revoked device is refused on both routes.
    ok(&s.f.post(&revoke_path(&device), &s.owner, &json!({})).await);
    for path in [SALES.to_owned(), sale_path(1)] {
        let reply = as_till(&s.f, till, &path).await;
        assert_error(&reply, StatusCode::FORBIDDEN, "E-170005", "_root");
    }
}

#[tokio::test]
async fn a_device_that_is_enrolled_again_reads_the_outlet_it_has_now() {
    let mut s = shop().await;
    s.seed().await;
    let device = s.counters[0].till.device.device.clone();

    let moved = s.f.till_of(&s.owner, 2, &KEY_A, Some(&device)).await;
    // Its own old sales are in the first outlet and are not found any more.
    assert_eq!(ids(&as_till(&s.f, &moved, SALES).await), sale_ids(&[5, 4]));
    not_found(&as_till(&s.f, &moved, &sale_path(1)).await);
    ok(&as_till(&s.f, &moved, &sale_path(4)).await);
    out_of_scope(&as_till(&s.f, &moved, &format!("{SALES}?outletId={}", id(1))).await);
    // The back office still finds them, with the outlet they were made in.
    let sale = s.f.get(&sale_path(1), &s.owner).await;
    assert_eq!(ok(&sale)["outletId"], id(1));
    assert_eq!(ok(&sale)["deviceId"], device);
}

#[tokio::test]
async fn a_user_reads_the_outlets_the_user_works_in() {
    let mut s = shop().await;
    s.seed().await;
    let manager =
        s.f.add_staff(MANAGER_EMAIL, "Manager", &[id(1).as_str()])
            .await;
    let f = &s.f;

    assert_eq!(ids(&f.get(SALES, &manager).await), sale_ids(&[3, 2, 1]));
    ok(&f
        .get(&format!("{SALES}?outletId={}", id(1)), &manager)
        .await);
    // Naming the other outlet is refused whatever it holds, and so is an outlet that is not there.
    for outlet in [id(2), id(99)] {
        out_of_scope(&f.get(&format!("{SALES}?outletId={outlet}"), &manager).await);
    }
    ok(&f.get(&sale_path(1), &manager).await);
    not_found(&f.get(&sale_path(4), &manager).await);

    // A role without `sales.view` reads nothing, and the permission is checked before the query.
    let cashier = s.f.add_staff(CASHIER_EMAIL, "Cashier", &[]).await;
    let f = &s.f;
    denied(&f.get(SALES, &cashier).await);
    denied(&f.get("/sales?limit=0", &cashier).await);
    denied(&f.get(&sale_path(1), &cashier).await);

    // A user who works in all outlets also reads the sales of an archived outlet.
    s.f.run(&format!(
        "update outlet set archived_at = now() where id = '{}'",
        id(2)
    ))
    .await;
    let f = &s.f;
    assert_eq!(ids(&s.list("").await).len(), 5);
    ok(&f.get(&sale_path(4), &s.owner).await);
    assert_eq!(
        ids(&s.list(&format!("outletId={}", id(2))).await),
        sale_ids(&[5, 4])
    );
}

#[tokio::test]
async fn the_owner_app_reads_with_its_bearer_token_and_two_credentials_are_refused() {
    let mut s = shop().await;
    s.seed().await;
    let f = &s.f;
    let signed_in = post_json(
        &f.app,
        APP_SIGN_IN,
        json!({"email": EMAIL, "password": PASSWORD}),
    )
    .await;
    let token = ok(&signed_in)["accessToken"].as_str().unwrap().to_owned();

    let reply = send(&f.app, bearer(Method::GET, SALES, &token)).await;
    assert_eq!(ids(&reply).len(), 5);
    let path = sale_path(1);
    ok(&send(&f.app, bearer(Method::GET, &path, &token)).await);

    // A cookie with a bearer token, a made-up token and no credential are not a caller.
    let both = |token: &str| {
        Request::builder()
            .method(Method::GET)
            .uri(SALES)
            .header(header::COOKIE, &s.owner.cookie)
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .body(Body::empty())
            .unwrap()
    };
    assert_not_signed_in(&send(&f.app, both(&token)).await);
    assert_not_signed_in(&send(&f.app, both(&s.counters[0].till.access)).await);
    assert_not_signed_in(&send(&f.app, bearer(Method::GET, SALES, &"0".repeat(64))).await);
    let none = Request::get(SALES).body(Body::empty()).unwrap();
    assert_not_signed_in(&send(&f.app, none).await);
}

#[tokio::test]
async fn pages_follow_the_time_then_the_id_without_skipping_or_repeating() {
    let mut s = shop().await;
    s.seed().await;
    // Older than the others, so it is the last of the newest first and the first of the oldest first.
    let older = s.f.at("-3 hours").await;
    let payload = changed(s.bill(6, 1), &[("/soldAt", json!(older))]);
    s.sell(0, payload).await;
    let outlet = format!("outletId={}", id(1));

    // Three sales share a time, and the pages of one row hold them in the order of the id.
    assert_eq!(
        s.walk(&s.owner, &outlet).await,
        sale_ids(&[3, 2, 1, 6]),
        "newest first by default"
    );
    assert_eq!(
        s.walk(&s.owner, &format!("{outlet}&sort=-soldAt")).await,
        sale_ids(&[3, 2, 1, 6])
    );
    assert_eq!(
        s.walk(&s.owner, &format!("{outlet}&sort=soldAt")).await,
        sale_ids(&[6, 1, 2, 3])
    );
    // A device reads the same pages, and pages of two rows end where the rows end.
    let till = &s.counters[0].till;
    let reply = as_till(&s.f, till, &format!("{SALES}?limit=3")).await;
    assert_eq!(ids(&reply), sale_ids(&[3, 2, 1]));
    assert_eq!(reply.body["meta"]["hasMore"], true);
    let cursor = reply.body["meta"]["nextCursor"].as_str().unwrap();
    let reply = as_till(&s.f, till, &format!("{SALES}?limit=3&cursor={cursor}")).await;
    assert_eq!(ids(&reply), sale_ids(&[6]));
    assert_eq!(reply.body["meta"]["hasMore"], false);
    assert_eq!(reply.body["meta"]["total"], Value::Null);

    // A cursor that is not a time and an id, and a limit out of range.
    for cursor in ["", "abc", "1~x", "x~0196a3f0-7b3c-7d2e-9c1a-000000000001"] {
        let reply = s.list(&format!("cursor={cursor}")).await;
        assert_error(&reply, StatusCode::BAD_REQUEST, "E-100011", "cursor");
    }
    // A limit that is not a number cannot be read as a whole, so it is on `_root`.
    for (limit, field) in [("0", "limit"), ("201", "limit"), ("x", "_root")] {
        query_refused(&s.list(&format!("limit={limit}")).await, field);
    }
    // The first instant PostgreSQL holds is a cursor time, and one microsecond before it is not.
    let id = "0196a3f0-7b3c-7d2e-9c1a-000000000001";
    ok(&s.list(&format!("cursor=-210866803200000000~{id}")).await);
    let reply = s.list(&format!("cursor=-210866803200000001~{id}")).await;
    assert_error(&reply, StatusCode::BAD_REQUEST, "E-100011", "cursor");
}

#[tokio::test]
async fn a_cost_shows_only_to_a_user_with_the_cost_permission() {
    let mut s = shop().await;
    let payload = s.two_lines(1, 1);
    s.sell(0, payload).await;
    s.f.take_from_managers("costs.view").await;
    let manager = s.f.add_staff(MANAGER_EMAIL, "Manager", &[]).await;
    let f = &s.f;

    // Two coffees at 625.25 cost 1250.5. The bread is not stocked and has no typed cost, so its cost
    // is unknown.
    let costs = |reply: &Reply| -> Vec<Value> {
        ok(reply)["lines"]
            .as_array()
            .unwrap()
            .iter()
            .map(|line| line["costAmount"].clone())
            .collect()
    };
    assert_eq!(
        costs(&f.get(&sale_path(1), &s.owner).await),
        [json!("1250.5"), Value::Null]
    );
    // Without the permission, and for the device of the outlet, every cost is null.
    assert_eq!(
        costs(&f.get(&sale_path(1), &manager).await),
        [Value::Null, Value::Null]
    );
    let device = as_till(f, &s.counters[0].till, &sale_path(1)).await;
    assert_eq!(costs(&device), [Value::Null, Value::Null]);
    // The list holds no cost field at all.
    for sale in ok(&f.get(SALES, &s.owner).await).as_array().unwrap() {
        for key in sale.as_object().unwrap().keys() {
            assert!(!key.to_lowercase().contains("cost"), "{key}");
        }
    }
}

#[tokio::test]
async fn an_order_or_receipt_number_needs_an_outlet_or_a_date_range() {
    let mut s = shop().await;
    s.seed().await;
    let outlet = id(1);
    let (from, to) = ("businessDateFrom=2026-01-01", "businessDateTo=2099-01-01");

    for (name, value) in [("receiptNumber", "A01-000002"), ("orderNumber", "A-017")] {
        let reply = s.list(&format!("{name}={value}")).await;
        query_refused(&reply, name);
        let message = reply.body["errors"][0]["message"].as_str().unwrap();
        assert!(message.contains(&format!("`{name}`")), "{message}");
        // One bound of the range is not a range.
        query_refused(&s.list(&format!("{name}={value}&{from}")).await, name);
        query_refused(&s.list(&format!("{name}={value}&{to}")).await, name);
        ok(&s.list(&format!("{name}={value}&{from}&{to}")).await);
        ok(&s.list(&format!("{name}={value}&outletId={outlet}")).await);
    }
    let reply = s
        .list(&format!("receiptNumber=A01-000002&outletId={outlet}"))
        .await;
    assert_eq!(ids(&reply), sale_ids(&[2]));
    // The order number is not unique, and its case does not matter.
    for number in ["A-017", "a-017"] {
        let reply = s
            .list(&format!("orderNumber={number}&outletId={outlet}"))
            .await;
        assert_eq!(ids(&reply), sale_ids(&[3, 2, 1]));
    }
    let reply = s.list(&format!("orderNumber=A-01&outletId={outlet}")).await;
    assert_eq!(ids(&reply), Vec::<&str>::new());
    // A number that the other outlet holds is not found in this one.
    let reply = s
        .list(&format!("receiptNumber=A01-000004&outletId={outlet}"))
        .await;
    assert_eq!(ids(&reply), Vec::<&str>::new());
    // A device does not name its outlet, and a receipt number alone is found there.
    let till = &s.counters[1].till;
    let reply = as_till(&s.f, till, &format!("{SALES}?receiptNumber=A01-000004")).await;
    assert_eq!(ids(&reply), sale_ids(&[4]));
    query_refused(
        &s.list(&format!("orderNumber=%00&outletId={outlet}")).await,
        "orderNumber",
    );
    query_refused(
        &s.list(&format!("receiptNumber=%00&outletId={outlet}"))
            .await,
        "receiptNumber",
    );
}

#[tokio::test]
async fn an_order_number_is_matched_whole_however_long_it_is() {
    let mut s = shop().await;
    // Two numbers that share their first 70 characters, and a number at the longest length.
    let long = "X".repeat(70);
    for (n, suffix) in [(1, "a"), (2, "b")] {
        let payload = changed(
            s.bill(n, 1),
            &[("/orderNumber", json!(format!("{long}{suffix}")))],
        );
        s.sell(0, payload).await;
    }
    let widest = "\u{1F600}".repeat(1000);
    let payload = changed(s.bill(3, 1), &[("/orderNumber", json!(widest))]);
    s.sell(0, payload).await;
    let outlet = format!("outletId={}", id(1));

    let reply = s.list(&format!("orderNumber={long}A&{outlet}")).await;
    assert_eq!(ids(&reply), sale_ids(&[1]));
    let reply = s.list(&format!("orderNumber={long}&{outlet}")).await;
    assert_eq!(ids(&reply), Vec::<&str>::new());
    let reply = s.f.get(&sale_path(3), &s.owner).await;
    assert_eq!(
        ok(&reply)["orderNumber"].as_str().unwrap().chars().count(),
        1000
    );
}

#[tokio::test]
async fn the_date_filters_bound_the_business_date_and_include_both_days() {
    let mut s = shop().await;
    s.seed().await;
    let date = ok(&s.f.get(&sale_path(1), &s.owner).await)["businessDate"]
        .as_str()
        .unwrap()
        .to_owned();
    let after: String =
        s.f.scalar(&format!("select ('{date}'::date + 1)::text"))
            .await;
    let before: String =
        s.f.scalar(&format!("select ('{date}'::date - 1)::text"))
            .await;
    let count = |query: String| {
        let s = &s;
        async move { ids(&s.list(&query).await).len() }
    };

    assert_eq!(
        count(format!("businessDateFrom={date}&businessDateTo={date}")).await,
        5
    );
    assert_eq!(
        count(format!("businessDateFrom={before}&businessDateTo={after}")).await,
        5
    );
    assert_eq!(count(format!("businessDateFrom={date}")).await, 5);
    assert_eq!(count(format!("businessDateTo={date}")).await, 5);
    assert_eq!(count(format!("businessDateFrom={after}")).await, 0);
    assert_eq!(count(format!("businessDateTo={before}")).await, 0);
    // The bound on the instant reaches past both ends of the calendar.
    let all = "businessDateFrom=0001-01-01&businessDateTo=9999-12-31";
    assert_eq!(count(all.to_owned()).await, 5);

    for (query, field) in [
        (
            format!("businessDateFrom={after}&businessDateTo={before}"),
            "businessDateFrom",
        ),
        (
            format!("businessDateFrom={date}&businessDateTo={before}x"),
            "businessDateTo",
        ),
        ("businessDateFrom=2026-02-30".to_owned(), "businessDateFrom"),
        ("businessDateTo=2026-13-01".to_owned(), "businessDateTo"),
        ("businessDateFrom=2026-2-3".to_owned(), "businessDateFrom"),
        ("businessDateFrom=today".to_owned(), "businessDateFrom"),
        (
            "businessDateFrom=2026-12-20&businessDateTo=2026-12-19".to_owned(),
            "businessDateFrom",
        ),
    ] {
        query_refused(&s.list(&query).await, field);
    }
}

#[tokio::test]
async fn the_other_filters_narrow_the_list() {
    let mut s = shop().await;
    s.seed().await;
    let unknown_staff = changed(s.bill(6, 1), &[("/staffId", json!(id(99)))]);
    s.sell(0, unknown_staff).await;
    s.f.run(&format!(
        "update sale set status = 'partially_refunded' where id = '{}'",
        sale_id(2)
    ))
    .await;
    let second_device = s.counters[1].till.device.device.clone();
    let first_device = s.counters[0].till.device.device.clone();

    let cases: Vec<(String, Vec<u32>)> = vec![
        (format!("outletId={}", id(2)), vec![5, 4]),
        (format!("shiftId={}", id(1002)), vec![5, 4]),
        (format!("deviceId={second_device}"), vec![5, 4]),
        (
            format!("deviceId={first_device}&shiftId={}", id(1002)),
            vec![],
        ),
        (format!("staffId={}", id(99)), vec![6]),
        ("status=partially_refunded".to_owned(), vec![2]),
        ("status=refunded".to_owned(), vec![]),
        ("status=paid&outletId=".to_owned() + &id(2), vec![5, 4]),
    ];
    for (query, expected) in cases {
        let reply = s.list(&query).await;
        assert_eq!(ids(&reply), sale_ids(&expected), "{query}");
    }
    assert_eq!(
        ok(&s.f.get(&sale_path(2), &s.owner).await)["status"],
        "partially_refunded"
    );
    for (query, field) in [
        ("status=void", "_root"),
        ("tenderKind=cheque", "_root"),
        ("sort=name", "sort"),
        ("sort=-id", "sort"),
        ("outletId=x", "outletId"),
        ("shiftId=x", "shiftId"),
        ("staffId=x", "staffId"),
        ("deviceId=x", "deviceId"),
        ("tenderId=x", "tenderId"),
    ] {
        query_refused(&s.list(query).await, field);
    }
}

#[tokio::test]
async fn a_tender_filter_lists_a_sale_once_and_matches_one_payment() {
    let mut s = shop().await;
    s.seed().await;
    // 20000 in cash and 24000 by QRIS.
    let mut split = s.bill(6, 1);
    split["tenders"] = json!([
        {
            "id": id(6006), "tenderId": s.cash, "kind": "cash", "name": "Tunai",
            "amount": 20_000, "tenderedAmount": null, "referenceNumber": null,
        },
        {
            "id": id(6106), "tenderId": s.qris, "kind": "edc_qris", "name": "QRIS",
            "amount": 24_000, "tenderedAmount": null, "referenceNumber": "QR-88123",
        },
    ]);
    split["changeAmount"] = json!(0);
    s.sell(0, split).await;
    let (cash, qris) = (s.cash.clone(), s.qris.clone());

    assert_eq!(
        ids(&s.list(&format!("tenderId={qris}")).await),
        sale_ids(&[6])
    );
    assert_eq!(ids(&s.list("tenderKind=edc_qris").await), sale_ids(&[6]));
    assert_eq!(
        ids(&s
            .list(&format!("tenderId={qris}&tenderKind=edc_qris"))
            .await),
        sale_ids(&[6])
    );
    // The split sale has both payments, and still no one payment that is both.
    assert_eq!(
        ids(&s
            .list(&format!("tenderId={cash}&tenderKind=edc_qris"))
            .await),
        Vec::<String>::new()
    );
    // Every sale was paid with cash in part, and the split one is listed once.
    let reply = s.list(&format!("tenderId={cash}")).await;
    assert_eq!(ids(&reply), sale_ids(&[6, 5, 4, 3, 2, 1]));
    assert_eq!(ids(&s.list("tenderKind=cash").await).len(), 6);
    assert_eq!(
        ids(&s.list(&format!("tenderId={}", id(99))).await),
        Vec::<String>::new()
    );

    let reply = s.list("tenderKind=edc_qris").await;
    assert_eq!(
        ok(&reply)[0]["tenders"],
        json!([
            {"tenderId": cash, "kind": "cash", "name": "Tunai", "amount": 20_000},
            {"tenderId": qris, "kind": "edc_qris", "name": "QRIS", "amount": 24_000},
        ])
    );
}

#[tokio::test]
async fn a_sale_is_read_back_as_the_till_pushed_it() {
    let mut s = shop().await;
    // Two lines on one place, the second pushed first. The first line has two options in a given
    // order, a rate with a decimal, a percent above 100 and one that is an amount.
    let mut payload = s.two_lines(1, 1);
    let coffee = &mut payload["lines"][1];
    coffee["taxRatePercent"] = json!("12.5");
    coffee["modifiers"].as_array_mut().unwrap().push(json!({
        "modifierId": id(3111),
        "modifierGroupId": id(3112),
        "name": "Extra shot",
        "priceDelta": 0,
        "ingredientDeltas": [],
    }));
    coffee["discounts"] = json!([
        {
            "applicationId": id(7001), "discountId": null, "name": "Staff", "kind": "percent",
            "scope": "order", "origin": "manual", "percent": "150", "amount": 66_000,
            "reason": "Owner's friend", "beneficiaryStaffId": id(99),
        },
        {
            "applicationId": id(7002), "discountId": id(3201), "name": "Member", "kind": "amount",
            "scope": "line", "origin": "preset", "percent": null, "amount": 1_000,
            "reason": null, "beneficiaryStaffId": null,
        },
    ]);
    payload["taxes"] = json!([
        {"taxType": "pbjt", "ratePercent": "10", "baseAmount": 40_000, "amount": 4_000},
        {"taxType": "pbjt", "ratePercent": "12.5", "baseAmount": 1_000, "amount": 125},
    ]);
    payload["orderNote"] = json!("No ice");
    s.sell(0, payload).await;
    s.f.run(&format!(
        "update sale_line set refunded_quantity = 1, refunded_amount = 22000 where id = '{}'",
        id(5001)
    ))
    .await;

    let reply = s.f.get(&sale_path(1), &s.owner).await;
    let sale = ok(&reply);
    let device = &s.counters[0].till.device.device;
    assert_eq!(sale["id"], sale_id(1));
    assert_eq!(sale["outletId"], id(1));
    assert_eq!(sale["deviceId"], *device);
    assert_eq!(sale["shiftId"], id(1001));
    assert_eq!(sale["soldAt"], s.counters[0].ctx.at);
    assert!(sale["receivedAt"].as_str().unwrap().ends_with('Z'));
    assert_eq!(sale["orderNote"], "No ice");
    assert_eq!(sale["status"], "paid");
    assert_eq!(sale["refunds"], json!([]));
    assert_eq!(sale["isTaxInclusive"], false);
    assert_eq!(sale["itemsAmount"], 44_000);
    assert_eq!(sale["changeAmount"], 6_000);
    assert!(sale.get("flagReasons").is_none(), "{sale}");

    // The lines are in the order of the place, then the id, not the order they were pushed in.
    let lines = sale["lines"].as_array().unwrap();
    assert_eq!(column(&sale["lines"], "id"), [id(5001), id(5901)]);
    let bread = &lines[1];
    assert_eq!(bread["itemName"], "Roti bakar");
    assert_eq!(bread["barcode"], "8991234567890");
    assert_eq!(bread["note"], "Toasted");
    assert_eq!(bread["taxRatePercent"], Value::Null);
    assert_eq!(bread["modifiers"], json!([]));
    assert_eq!(bread["refundedQuantity"], 0);
    assert_eq!(bread["refundedAmount"], 0);
    let coffee = &lines[0];
    assert_eq!(coffee["taxRatePercent"], "12.5");
    assert_eq!(coffee["refundedQuantity"], 1);
    assert_eq!(coffee["refundedAmount"], 22_000);
    assert_eq!(
        column(&coffee["modifiers"], "name"),
        ["Large", "Extra shot"]
    );
    assert_eq!(
        coffee["modifiers"][0]["ingredientDeltas"],
        json!([{"ingredientId": id(3103), "quantity": "-1.5"}])
    );
    assert_eq!(coffee["modifiers"][0]["priceDelta"], 2_000);
    let discounts = coffee["discounts"].as_array().unwrap();
    assert_eq!(discounts[0]["percent"], "150");
    assert_eq!(discounts[0]["kind"], "percent");
    assert_eq!(discounts[0]["scope"], "order");
    assert_eq!(discounts[0]["origin"], "manual");
    assert_eq!(discounts[0]["reason"], "Owner's friend");
    assert_eq!(discounts[0]["beneficiaryStaffId"], id(99));
    assert_eq!(discounts[1]["percent"], Value::Null);
    assert_eq!(discounts[1]["discountId"], id(3201));

    assert_eq!(sale["taxes"][0]["ratePercent"], "10");
    assert_eq!(sale["taxes"][1]["ratePercent"], "12.5");
    assert_eq!(sale["taxes"][1]["taxType"], "pbjt");
    let tender = &sale["tenders"][0];
    assert_eq!(tender["tenderedAmount"], 50_000);
    assert_eq!(tender["name"], "Tunai");
    assert!(tender.get("feeAmount").is_none(), "{tender}");
}

#[tokio::test]
async fn the_flags_of_a_sale_come_in_a_fixed_order_and_their_reasons_stay_hidden() {
    let mut s = shop().await;
    let ahead = s.f.at("+1 hour").await;
    let payload = changed(
        s.bill(1, 1),
        &[
            ("/staffId", json!(id(99))),
            ("/itemsAmount", json!(1)),
            ("/soldAt", json!(ahead)),
        ],
    );
    s.sell(0, payload).await;
    let clean = s.bill(2, 1);
    s.sell(0, clean).await;
    let flags = json!(["clock_out_of_range", "totals_mismatch", "unknown_reference"]);

    let list = s.list("").await;
    let first = ok(&list)
        .as_array()
        .unwrap()
        .iter()
        .find(|sale| sale["id"] == sale_id(1))
        .unwrap();
    assert_eq!(first["flags"], flags);
    let clean = ok(&list)
        .as_array()
        .unwrap()
        .iter()
        .find(|sale| sale["id"] == sale_id(2))
        .unwrap();
    assert_eq!(clean["flags"], json!([]));
    let reply = s.f.get(&sale_path(1), &s.owner).await;
    assert_eq!(ok(&reply)["flags"], flags);
    assert!(!reply.body.to_string().contains("E-4000"), "{}", reply.body);
}

// The dates of the list also bound `sold_at`, so the first and the last instant of a business date
// in the zones and with the cut-offs furthest apart must stay inside the bound.
#[tokio::test]
async fn a_business_date_lists_its_first_and_its_last_instant() {
    let mut s = shop().await;
    for (outlet, zone, cutoff) in [(1, "Asia/Jayapura", "00:00"), (2, "Asia/Jakarta", "23:59")] {
        s.f.run(&format!(
            "update outlet_business_day set time_zone = '{zone}', business_day_cutoff = '{cutoff}'
             where outlet_id = '{}'",
            id(outlet)
        ))
        .await;
    }
    for (which, n, at) in [
        (0, 1, "2020-01-09T15:00:00Z"),
        (0, 2, "2020-01-10T14:59:59.999999Z"),
        (1, 3, "2020-01-10T16:59:00Z"),
        (1, 4, "2020-01-11T16:58:59.999999Z"),
    ] {
        let payload = changed(s.bill(n, which as u32 + 1), &[("/soldAt", json!(at))]);
        s.sell(which, payload).await;
    }
    let day = s
        .list("businessDateFrom=2020-01-10&businessDateTo=2020-01-10")
        .await;
    assert_eq!(ids(&day), sale_ids(&[4, 3, 2, 1]));
}

#[tokio::test]
async fn a_sale_of_another_tenant_is_not_listed_or_found() {
    let mut s = shop().await;
    s.seed().await;
    sign_up(&s.f.app, &mut s.f.inbox, OTHER_EMAIL).await;
    let other = s.f.sign_in(OTHER_EMAIL).await;

    assert_eq!(ids(&s.f.get(SALES, &other).await), Vec::<&str>::new());
    not_found(&s.f.get(&sale_path(1), &other).await);
    ok(&s.f.get(&sale_path(1), &s.owner).await);
    // A sale id that is not an id.
    query_refused(
        &s.f.get(&format!("{SALES}/not-an-id"), &s.owner).await,
        "saleId",
    );
}

#[tokio::test]
async fn a_shift_and_a_sale_read_during_a_write_add_up() {
    let mut s = shop().await;
    let payload = s.bill(1, 1);
    s.sell(0, payload).await;

    // The read of the payments waits for this transaction, after the row above them is read.
    let mut other = s.f.hold("lock table sale_tender").await;
    run(
        &mut other,
        "update sale_tender set amount = amount + 25000;
         update sale set total_amount = total_amount + 25000;
         update shift set cash_sales = cash_sales + 25000",
    )
    .await;
    let path = format!("/shifts/{}", id(1001));
    let read = async { s.f.get(&path, &s.owner).await };
    let (reply, ()) = tokio::join!(read, commit_later(&mut other));
    let shift = ok(&reply);
    assert_eq!(
        shift["cashBreakdown"]["cashSales"],
        shift["tenderTotals"][0]["paidAmount"]
    );

    let mut other = s.f.hold("lock table sale_tender").await;
    run(
        &mut other,
        "update sale_tender set amount = amount + 25000;
         update sale set total_amount = total_amount + 25000",
    )
    .await;
    let path = sale_path(1);
    let read = async { s.f.get(&path, &s.owner).await };
    let (reply, ()) = tokio::join!(read, commit_later(&mut other));
    let sale = ok(&reply);
    assert_eq!(sale["totalAmount"], sale["tenders"][0]["amount"]);
}

#[tokio::test]
async fn a_sale_shows_the_names_of_the_staff_member_and_the_till_as_they_are_now() {
    let mut s = shop().await;
    let bill = s.bill(1, 1);
    s.sell(0, bill).await;
    let mut unknown = s.bill(2, 1);
    unknown["staffId"] = json!(id(99));
    s.sell(0, unknown).await;
    let staff = s.counters[0].ctx.staff.clone();
    let device = s.counters[0].till.device.device.clone();
    s.f.run(&format!(
        "update staff set name = 'Siti Baru' where id = '{staff}'"
    ))
    .await;
    s.f.run(&format!(
        "update device set name = 'Kasir depan' where id = '{device}'"
    ))
    .await;

    let list = s.list("sort=soldAt").await;
    let rows = ok(&list);
    assert_eq!(column(rows, "deviceName"), ["Kasir depan", "Kasir depan"]);
    assert_eq!(rows[0]["staffName"], "Siti Baru");
    assert_eq!(rows[1]["staffName"], Value::Null);
    for (n, name) in [(1, json!("Siti Baru")), (2, Value::Null)] {
        let reply = s.f.get(&sale_path(n), &s.owner).await;
        assert_eq!(ok(&reply)["staffName"], name);
        assert_eq!(ok(&reply)["deviceName"], "Kasir depan");
    }
}
