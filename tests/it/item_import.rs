// The import of many items from the rows of a file: what each row does, what it leaves alone, and
// what a dry run and a repeat leave behind.

use axum::http::{Method, StatusCode};
use serde_json::{Value, json};

use crate::common::{
    EMAIL, Reply, SignedIn, assert_error, assert_not_signed_in, bad_body, bearer, denied,
    device::KEY_A,
    fixture::{
        CATEGORIES, Fixture, GROUPS, ITEMS, category_path, column, commit_later, created, id,
        ingredient, item, item_path, ok, option,
    },
    out_of_scope, send,
    sync::{first_cursor, outlet_changes},
};

const IMPORT: &str = "/items/import";
const INDOMIE: &str = "8998866200319";

// A tenant with the category Makanan and two items: Indomie Goreng in it, with a barcode, a price
// of 3,500 and a cost of 2,800, and Beras with no barcode and a price of 14,000.
async fn shop() -> (Fixture, SignedIn) {
    let f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 1, "Pusat").await;
    add_category(&f, &owner, 101, "Makanan").await;
    let mut indomie = item(201, "Indomie Goreng");
    indomie["categoryId"] = json!(id(101));
    indomie["barcode"] = json!(INDOMIE);
    indomie["price"] = json!(3500);
    indomie["costAmount"] = json!("2800");
    indomie["isTaxed"] = json!(false);
    created(&f.post(ITEMS, &owner, &indomie).await);
    let mut beras = item(202, "Beras");
    beras["price"] = json!(14_000);
    beras["unit"] = json!("kg");
    created(&f.post(ITEMS, &owner, &beras).await);
    (f, owner)
}

async fn add_category(f: &Fixture, who: &SignedIn, number: u32, name: &str) {
    let body = json!({"id": id(number), "name": name, "sortOrder": 1, "isActive": true});
    created(&f.post(CATEGORIES, who, &body).await);
}

async fn import(f: &Fixture, who: &SignedIn, rows: &Value) -> Reply {
    let body = json!({"isDryRun": false, "rows": rows});
    f.post(IMPORT, who, &body).await
}

fn six_rows() -> Value {
    json!([
        {"name": "Indomie Goreng", "barcode": INDOMIE, "price": 3700},
        {"name": "Beras", "price": 14_000},
        {"name": "Kerupuk Udang", "categoryName": "makanan", "price": 2500, "costAmount": "18233",
         "isTaxed": false},
        {"name": "Pulsa 100.000", "saleKind": "pass_through", "price": 2500, "costAmount": "1000"},
        {"name": "Sabun Cuci", "categoryName": "Kebersihan", "price": 5000},
        {"name": "Tanpa Harga"},
    ])
}

// What the six rows do to the shop. The items that a dry run would make have no id.
fn six_outcomes() -> Value {
    let outcome = |status: &str, item: Option<u32>, previous: Option<i64>, below: bool| {
        json!({
            "status": status, "itemId": item.map(id), "previousPrice": previous,
            "isBelowCost": below, "error": null,
        })
    };
    json!([
        outcome("updated", Some(201), Some(3500), false),
        outcome("unchanged", Some(202), Some(14_000), false),
        outcome("created", None, None, true),
        outcome("created", None, None, false),
        outcome("created", None, None, false),
        {
            "status": "skipped", "itemId": null, "previousPrice": null, "isBelowCost": null,
            "error": {
                "code": "E-100005", "field": "price", "message": "A new item needs a price.",
            },
        },
    ])
}

async fn counts(f: &mut Fixture) -> [i64; 4] {
    [
        f.count("item").await,
        f.count("category").await,
        f.count("audit_event").await,
        f.count("sync_change").await,
    ]
}

fn statuses(reply: &Reply) -> Vec<&str> {
    column(&ok(reply)["rows"], "status")
}

#[tokio::test]
async fn a_dry_run_says_what_would_happen_and_writes_nothing() {
    let (mut f, owner) = shop().await;
    let tenant = f.tenant().await;
    let before = (counts(&mut f).await, f.version(&tenant).await);
    let body = json!({"isDryRun": true, "rows": six_rows()});
    let reply = f.post(IMPORT, &owner, &body).await;
    assert_eq!(
        ok(&reply),
        &json!({"newCategories": ["Kebersihan"], "rows": six_outcomes()})
    );
    assert_eq!((counts(&mut f).await, f.version(&tenant).await), before);
    assert_eq!(ok(&f.get(&item_path(201), &owner).await)["price"], 3500);
}

#[tokio::test]
async fn an_import_makes_and_updates_items_and_a_repeat_changes_nothing() {
    let (mut f, owner) = shop().await;
    let till = f.till(&owner, 1, &KEY_A).await;
    let cursor = first_cursor(&f, &till).await;
    let tenant = f.tenant().await;
    let version = f.version(&tenant).await;

    let reply = import(&f, &owner, &six_rows()).await;
    let mut result = ok(&reply).clone();
    let mut made = Vec::new();
    for row in [2, 3, 4] {
        let item_id = result["rows"][row]["itemId"].take();
        made.push(format!("{ITEMS}/{}", item_id.as_str().unwrap()));
    }
    assert_eq!(
        result,
        json!({"newCategories": ["Kebersihan"], "rows": six_outcomes()})
    );
    assert_eq!(f.count("item").await, 5);
    assert_eq!(f.count("category").await, 2);
    assert_eq!(ok(&f.get(&item_path(201), &owner).await)["price"], 3700);
    let kerupuk = ok(&f.get(&made[0], &owner).await).clone();
    assert_eq!(kerupuk["categoryId"], id(101));
    assert_eq!(kerupuk["costAmount"], "18233");
    assert_eq!(kerupuk["isTaxed"], false);
    let pulsa = ok(&f.get(&made[1], &owner).await).clone();
    assert_eq!(pulsa["saleKind"], "pass_through");
    assert_eq!(pulsa["isTaxed"], false);
    let sabun = ok(&f.get(&made[2], &owner).await).clone();
    assert_eq!(sabun["isTaxed"], true);
    assert_eq!(sabun["unit"], "pcs");
    assert_eq!(sabun["isActive"], true);

    assert_eq!(f.audit_entries("item.update").await, 1);
    assert_eq!(
        f.audit_values("item.update").await,
        (Some(json!({"price": 3500})), Some(json!({"price": 3700})))
    );
    assert_eq!(f.audit_entries("item.create").await, 5);
    assert_eq!(f.audit_entries("category.create").await, 2);
    let costs: i64 = f
        .scalar("select count(*) from audit_event where concat(before, after) ilike '%cost%'")
        .await;
    assert_eq!(costs, 0);

    assert_eq!(f.version(&tenant).await, version + 5);
    let (changes, _) = outlet_changes(&f, &till, &cursor).await;
    assert_eq!(changes.len(), 5);
    assert_eq!(changes[0]["category"]["name"], "Kebersihan");
    assert_eq!(changes[0]["id"], sabun["categoryId"]);

    let before = counts(&mut f).await;
    let repeat = import(&f, &owner, &six_rows()).await;
    let mut expected = vec!["unchanged"; 5];
    expected.push("skipped");
    assert_eq!(statuses(&repeat), expected);
    assert_eq!(ok(&repeat)["newCategories"], json!([]));
    assert_eq!(counts(&mut f).await, before);
    assert_eq!(f.version(&tenant).await, version + 5);
}

#[tokio::test]
async fn a_row_changes_only_what_it_says() {
    let (mut f, owner) = shop().await;
    let group = json!({
        "id": id(301), "name": "Pedas", "minChoices": 0, "maxChoices": 1, "isActive": true,
        "options": [option("Level 1", 0, vec![])],
    });
    created(&f.post(GROUPS, &owner, &group).await);
    let mut body = ok(&f.get(&item_path(201), &owner).await).clone();
    body["unit"] = json!("bks");
    body["isStocked"] = json!(true);
    body["modifierGroupIds"] = json!([id(301)]);
    body["unavailableOutletIds"] = json!([id(1)]);
    let mut before = ok(&f.put(&item_path(201), &owner, &body).await).clone();

    let row = json!([{"name": "Indomie Goreng Jumbo", "barcode": INDOMIE, "price": 4000}]);
    assert_eq!(statuses(&import(&f, &owner, &row).await), ["updated"]);
    let after = ok(&f.get(&item_path(201), &owner).await).clone();
    before["name"] = json!("Indomie Goreng Jumbo");
    before["price"] = json!(4000);
    before["updatedAt"] = after["updatedAt"].clone();
    assert_eq!(after, before);
    let (_, changed) = f.audit_values("item.update").await;
    assert_eq!(
        changed,
        Some(json!({"name": "Indomie Goreng Jumbo", "price": 4000}))
    );
}

#[tokio::test]
async fn a_cost_of_0_says_nothing() {
    let (f, owner) = shop().await;
    let rows = json!([
        {"name": "Indomie Goreng", "barcode": INDOMIE, "costAmount": "0"},
        {"name": "Permen", "price": 500, "costAmount": "0.0000"},
    ]);
    let reply = import(&f, &owner, &rows).await;
    assert_eq!(statuses(&reply), ["unchanged", "created"]);
    let permen = &ok(&reply)["rows"][1];
    assert_eq!(permen["isBelowCost"], false);
    let path = format!("{ITEMS}/{}", permen["itemId"].as_str().unwrap());
    assert_eq!(ok(&f.get(&path, &owner).await)["costAmount"], Value::Null);
    let indomie = f.get(&item_path(201), &owner).await;
    assert_eq!(ok(&indomie)["costAmount"], "2800");
}

#[tokio::test]
async fn only_a_price_under_the_cost_is_below_it() {
    let (f, owner) = shop().await;
    let rows = json!([
        {"name": "Teh", "price": 2800, "costAmount": "2800"},
        {"name": "Kopi", "price": 2800, "costAmount": "2800.0001"},
        {"name": "Sayur campur", "saleKind": "open_price", "price": 0, "costAmount": "2800"},
        {"name": "Telur curah", "saleKind": "open_price", "price": 2000, "costAmount": "2800"},
    ]);
    let reply = import(&f, &owner, &rows).await;
    let rows = ok(&reply)["rows"].as_array().unwrap();
    let below: Vec<&Value> = rows.iter().map(|row| &row["isBelowCost"]).collect();
    assert_eq!(below, [false, true, false, true]);
}

#[tokio::test]
async fn the_rows_of_a_new_category_share_it() {
    let (mut f, owner) = shop().await;
    let rows = json!([
        {"name": "Tanpa Harga", "categoryName": "Rokok"},
        {"name": "Teh", "categoryName": "Minuman", "price": 4000},
        {"name": "Kopi", "categoryName": "minuman", "price": 5000},
        {"name": "Indomie Goreng", "barcode": INDOMIE, "categoryName": "MINUMAN"},
    ]);
    let reply = import(&f, &owner, &rows).await;
    assert_eq!(
        statuses(&reply),
        ["skipped", "created", "created", "updated"]
    );
    assert_eq!(ok(&reply)["newCategories"], json!(["Minuman"]));
    assert_eq!(f.count("category").await, 2);
    let mut category_ids = Vec::new();
    for row in 1..4 {
        let item_id = ok(&reply)["rows"][row]["itemId"].as_str().unwrap();
        let item = f.get(&format!("{ITEMS}/{item_id}"), &owner).await;
        category_ids.push(ok(&item)["categoryId"].clone());
    }
    assert_ne!(category_ids[0], id(101));
    assert_eq!(category_ids, vec![category_ids[0].clone(); 3]);
}

#[tokio::test]
async fn a_change_of_the_cost_alone_stamps_the_item_for_the_desktop() {
    let (mut f, owner) = shop().await;
    let tenant = f.tenant().await;
    let version = f.version(&tenant).await;
    let rows = json!([{"name": "Indomie Goreng", "barcode": INDOMIE, "costAmount": "2900"}]);
    assert_eq!(statuses(&import(&f, &owner, &rows).await), ["updated"]);
    let indomie = f.get(&item_path(201), &owner).await;
    assert_eq!(ok(&indomie)["costAmount"], "2900");
    let (_, after) = f.audit_values("item.update").await;
    assert_eq!(after, Some(json!({"isCostChanged": true})));
    assert_eq!(f.version(&tenant).await, version + 1);
}

#[tokio::test]
async fn a_clash_with_the_catalogue_skips_only_its_row() {
    let (mut f, owner) = shop().await;
    add_category(&f, &owner, 102, "Lama").await;
    let archive = json!({"name": "Lama", "sortOrder": 1, "isActive": false});
    ok(&f.put(&category_path(102), &owner, &archive).await);
    for number in [203, 204] {
        created(&f.post(ITEMS, &owner, &item(number, "Telur")).await);
    }

    let rows = json!([
        {"name": "Kopi", "categoryName": "lama", "price": 5000},
        {"name": "telur", "price": 2000},
        {"name": "Beras", "saleKind": "pass_through"},
        {"name": "Gula", "price": 15_000},
    ]);
    let reply = import(&f, &owner, &rows).await;
    assert_eq!(
        statuses(&reply),
        ["skipped", "skipped", "skipped", "created"]
    );
    let rows = &ok(&reply)["rows"];
    for (row, code, field) in [
        (0, "E-210005", "categoryName"),
        (1, "E-100005", "name"),
        (2, "E-100005", "isTaxed"),
    ] {
        assert_eq!(rows[row]["error"]["code"], code);
        assert_eq!(rows[row]["error"]["field"], field);
    }
    assert_eq!(f.count("item").await, 5);
    assert_eq!(f.audit_entries("item.update").await, 0);
}

#[tokio::test]
async fn a_fault_of_the_request_refuses_all_of_it() {
    let (mut f, owner) = shop().await;
    let before = counts(&mut f).await;
    let good = |number: u32| json!({"name": format!("Barang {number}"), "price": 1000});
    let many: Vec<Value> = (0..501).map(good).collect();
    for (rows, field) in [
        (json!([]), "rows"),
        (json!(many), "rows"),
        (
            json!([good(0), {"name": "Teh", "barcode": "899 1", "price": 1000}]),
            "rows.1.barcode",
        ),
        (
            json!([{"name": "Teh", "price": -1}, good(1)]),
            "rows.0.price",
        ),
        (
            json!([good(0), {"name": "Teh", "price": 10_000_000_000_001_i64}]),
            "rows.1.price",
        ),
        (
            json!([{"name": "Teh", "price": 1000, "costAmount": "1.00001"}, good(1)]),
            "rows.0.costAmount",
        ),
        (
            json!([
                {"name": "Teh", "barcode": "111", "price": 1000},
                good(1),
                {"name": "Kopi", "barcode": "111", "price": 2000},
            ]),
            "rows.2.barcode",
        ),
        (
            json!([{"name": "Gula", "price": 1000}, {"name": "gula", "price": 1000}]),
            "rows.1.name",
        ),
    ] {
        bad_body(&import(&f, &owner, &rows).await, field);
    }
    assert_eq!(counts(&mut f).await, before);
}

#[tokio::test]
async fn the_row_of_an_archived_item_makes_a_new_one() {
    let (mut f, owner) = shop().await;
    let mut body = ok(&f.get(&item_path(201), &owner).await).clone();
    body["isActive"] = json!(false);
    ok(&f.put(&item_path(201), &owner, &body).await);
    let rows = json!([{"name": "Indomie Goreng", "barcode": INDOMIE, "price": 3700}]);
    assert_eq!(statuses(&import(&f, &owner, &rows).await), ["created"]);
    assert_eq!(f.count("item").await, 3);
    let old = f.get(&item_path(201), &owner).await;
    assert_eq!(ok(&old)["isActive"], false);
    assert_eq!(ok(&old)["price"], 3500);
}

#[tokio::test]
async fn an_ingredient_gets_its_cost_by_name() {
    let (mut f, owner) = shop().await;
    created(&f.post(ITEMS, &owner, &ingredient(203, "Gula Pasir")).await);
    let tenant = f.tenant().await;
    let version = f.version(&tenant).await;
    let rows = json!([{"name": "Gula Pasir", "costAmount": "17.5"}]);
    let reply = import(&f, &owner, &rows).await;
    assert_eq!(statuses(&reply), ["updated"]);
    assert_eq!(ok(&reply)["rows"][0]["isBelowCost"], false);
    let sugar = f.get(&item_path(203), &owner).await;
    assert_eq!(ok(&sugar)["costAmount"], "17.5");
    assert_eq!(ok(&sugar)["isIngredient"], true);
    let stamped: String = f
        .scalar(&format!(
            "select entity || ' ' || action from sync_change where version > {version}"
        ))
        .await;
    assert_eq!(stamped, "ingredient upsert");
}

#[tokio::test]
async fn a_row_with_a_price_leaves_an_ingredient_alone() {
    let (f, owner) = shop().await;
    let mut sugar = ingredient(203, "Gula Pasir");
    sugar["costAmount"] = json!("17.5");
    created(&f.post(ITEMS, &owner, &sugar).await);
    let before = ok(&f.get(&item_path(203), &owner).await).clone();
    let rows = json!([
        {"name": "Gula Pasir", "price": 15_000, "costAmount": "14000", "unit": "kg"},
    ]);
    let reply = import(&f, &owner, &rows).await;
    assert_eq!(statuses(&reply), ["skipped"]);
    let error = &ok(&reply)["rows"][0]["error"];
    assert_eq!(error["code"], "E-100005");
    assert_eq!(error["field"], "price");
    assert_eq!(ok(&f.get(&item_path(203), &owner).await), &before);
}

#[tokio::test]
async fn a_service_that_becomes_goods_is_taxed_like_a_new_item() {
    let (f, owner) = shop().await;
    let row = |kind: &str| json!([{"name": "Keripik", "saleKind": kind, "price": 10_000}]);
    let reply = import(&f, &owner, &row("pass_through")).await;
    assert_eq!(statuses(&reply), ["created"]);
    let item_id = ok(&reply)["rows"][0]["itemId"].as_str().unwrap();
    let path = format!("{ITEMS}/{item_id}");
    assert_eq!(
        statuses(&import(&f, &owner, &row("goods")).await),
        ["updated"]
    );
    let keripik = ok(&f.get(&path, &owner).await).clone();
    assert_eq!(keripik["saleKind"], "goods");
    assert_eq!(keripik["isTaxed"], true);

    // Goods keep the answer of the shop.
    let rows = json!([{"name": "Indomie Goreng", "barcode": INDOMIE, "saleKind": "goods"}]);
    assert_eq!(statuses(&import(&f, &owner, &rows).await), ["unchanged"]);
}

#[tokio::test]
async fn two_imports_at_once_make_each_item_once() {
    let (mut f, owner) = shop().await;
    let rows = six_rows();
    let (first, second) = tokio::join!(import(&f, &owner, &rows), import(&f, &owner, &rows));
    ok(&first);
    ok(&second);
    assert_eq!(f.count("item").await, 5);
    assert_eq!(f.count("category").await, 2);
}

#[tokio::test]
async fn a_barcode_taken_meanwhile_stores_nothing() {
    let (mut f, owner) = shop().await;
    let mut other = f
        .hold(&format!(
            "insert into item (tenant_id, id, name, barcode, price, unit, is_stocked, is_active, create_hash)
             select tenant_id, '{}', 'Teh', '111', 3000, 'pcs', false, true, decode(repeat('00', 32), 'hex')
             from category where id = '{}'",
            id(203),
            id(101)
        ))
        .await;
    let rows = json!([
        {"name": "Kopi", "categoryName": "Minuman", "price": 5000},
        {"name": "Teh", "barcode": "111", "price": 4000},
    ]);
    let (reply, ()) = tokio::join!(import(&f, &owner, &rows), commit_later(&mut other));
    assert_error(&reply, StatusCode::CONFLICT, "E-210006", "barcode");
    assert_eq!(f.count("item").await, 3);
    assert_eq!(f.count("category").await, 1);
    let repeat = import(&f, &owner, &rows).await;
    assert_eq!(statuses(&repeat), ["created", "updated"]);
}

#[tokio::test]
async fn who_may_import() {
    let (mut f, owner) = shop().await;
    f.take_from_managers("costs.view").await;
    let cashier = f.add_staff("agus@warungsiti.example", "Cashier", &[]).await;
    let manager = f.add_staff("dewi@warungsiti.example", "Manager", &[]).await;
    let scoped = f
        .add_staff("rina@warungsiti.example", "Manager", &[id(1).as_str()])
        .await;
    let till = f.till(&owner, 1, &KEY_A).await;
    let rows = json!([{"name": "Indomie Goreng", "barcode": INDOMIE, "price": 1000}]);
    denied(&import(&f, &cashier, &rows).await);
    out_of_scope(&import(&f, &scoped, &rows).await);
    let request = bearer(Method::POST, IMPORT, &till.access);
    assert_not_signed_in(&send(&f.app, request).await);

    // The price is below the cost, which this user may not see.
    let mut costly = rows.clone();
    costly[0]["costAmount"] = json!("0");
    denied(&import(&f, &manager, &costly).await);
    let reply = import(&f, &manager, &rows).await;
    assert_eq!(statuses(&reply), ["updated"]);
    assert_eq!(ok(&reply)["rows"][0]["isBelowCost"], Value::Null);
    let indomie = f.get(&item_path(201), &owner).await;
    assert_eq!(ok(&indomie)["costAmount"], "2800");

    f.run("update subscription set trial_ends_at = now() - interval '8 days'")
        .await;
    let body = json!({"isDryRun": true, "rows": rows});
    let reply = f.post(IMPORT, &owner, &body).await;
    assert_error(&reply, StatusCode::FORBIDDEN, "E-100010", "_root");
}

#[tokio::test]
async fn the_largest_import_fits_the_body_limit() {
    let (mut f, owner) = shop().await;
    let rows: Vec<Value> = (0..500)
        .map(|row| {
            json!({
                "name": format!("{row:x>120}"),
                "barcode": format!("{row:0>64}"),
                "categoryName": format!("{row:x>60}"),
                "price": 10_000_000_000_000_i64,
                "costAmount": "999999999.9999",
                "unit": "x".repeat(16),
                "saleKind": "cash_withdrawal",
                "isTaxed": false,
                "isStocked": false,
            })
        })
        .collect();
    let reply = import(&f, &owner, &json!(rows)).await;
    assert_eq!(statuses(&reply), vec!["created"; 500]);
    assert_eq!(f.count("item").await, 502);
}
