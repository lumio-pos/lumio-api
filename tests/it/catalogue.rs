// The categories and items of a tenant: what a manager makes, reads, lists and replaces, and the
// rules that keep an archived category free of active items and a barcode on one active item.

use axum::http::StatusCode;
use serde_json::{Value, json};

use crate::common::{
    self, EMAIL, Reply, assert_error, bad_body, denied,
    fixture::{
        CATEGORIES, Fixture, ITEMS, archive_path, category_path, column, commit_later, created, id,
        ingredient, item, item_path, ok, replace_of,
    },
    out_of_scope, run, sign_up,
};

const OTHER_EMAIL: &str = "budi@kopibudi.example";
const MANAGER_EMAIL: &str = "dewi@warungsiti.example";
const CASHIER_EMAIL: &str = "agus@warungsiti.example";

fn category(number: u32, name: &str, sort_order: i32) -> Value {
    json!({"id": id(number), "name": name, "sortOrder": sort_order, "isActive": true})
}

async fn add_category(f: &Fixture, who: &common::SignedIn, number: u32, name: &str) -> Value {
    created(&f.post(CATEGORIES, who, &category(number, name, 1)).await).clone()
}

async fn add_item(f: &Fixture, who: &common::SignedIn, body: &Value) -> Value {
    created(&f.post(ITEMS, who, body).await).clone()
}

fn names(reply: &Reply) -> Vec<String> {
    column(&reply.body["result"], "name")
        .into_iter()
        .map(str::to_owned)
        .collect()
}

#[tokio::test]
async fn a_category_is_made_read_replaced_and_listed_and_each_tenant_sees_its_own() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;

    let made = created(
        &f.post(CATEGORIES, &owner, &category(101, "Drinks", 2))
            .await,
    )
    .clone();
    assert_eq!(made["id"], id(101));
    assert_eq!(made["name"], "Drinks");
    assert_eq!(made["sortOrder"], 2);
    assert_eq!(made["isActive"], true);
    assert_eq!(made["createdAt"], made["updatedAt"]);
    assert_eq!(ok(&f.get(&category_path(101), &owner).await), &made);
    let (before, after) = f.audit_values("category.create").await;
    assert_eq!(before, None);
    assert_eq!(
        after,
        Some(json!({"name": "Drinks", "sortOrder": 2, "isActive": true}))
    );

    // The default order is the position, then the name.
    created(&f.post(CATEGORIES, &owner, &category(102, "Food", 1)).await);
    created(
        &f.post(CATEGORIES, &owner, &category(103, "Bakery", 1))
            .await,
    );
    for (query, expected) in [
        ("", ["Bakery", "Food", "Drinks"]),
        ("?sort=sortOrder", ["Bakery", "Food", "Drinks"]),
        ("?sort=-sortOrder", ["Drinks", "Bakery", "Food"]),
        ("?sort=name", ["Bakery", "Drinks", "Food"]),
        ("?sort=-name", ["Food", "Drinks", "Bakery"]),
    ] {
        let reply = f.get(&format!("{CATEGORIES}{query}"), &owner).await;
        ok(&reply);
        assert_eq!(names(&reply), expected, "{query}");
    }
    let page = f
        .get(&format!("{CATEGORIES}?pageSize=2&page=2"), &owner)
        .await;
    ok(&page);
    assert_eq!(names(&page), ["Drinks"]);
    assert_eq!(page.body["meta"]["total"], 3);
    assert_error(
        &f.get(&format!("{CATEGORIES}?sort=price"), &owner).await,
        StatusCode::BAD_REQUEST,
        "E-100008",
        "sort",
    );

    // A replace changes the fields it differs in, and the audit entry holds those only.
    let audits = f.audit_entries("category.update").await;
    let body = json!({"name": "Hot drinks", "sortOrder": 5, "isActive": true});
    let replaced = ok(&f.put(&category_path(101), &owner, &body).await).clone();
    assert_eq!(replaced["name"], "Hot drinks");
    assert_eq!(replaced["sortOrder"], 5);
    assert_eq!(replaced["createdAt"], made["createdAt"]);
    assert_ne!(replaced["updatedAt"], made["updatedAt"]);
    let (before, after) = f.audit_values("category.update").await;
    assert_eq!(before, Some(json!({"name": "Drinks", "sortOrder": 2})));
    assert_eq!(after, Some(json!({"name": "Hot drinks", "sortOrder": 5})));
    // A body that changes nothing is answered and writes nothing.
    assert_eq!(
        ok(&f.put(&category_path(101), &owner, &body).await),
        &replaced
    );
    assert_eq!(f.audit_entries("category.update").await, audits + 1);

    // Archived categories are listed unless the filter says otherwise, and come back by a replace.
    let archived = json!({"name": "Bakery", "sortOrder": 1, "isActive": false});
    assert_eq!(
        ok(&f.put(&category_path(103), &owner, &archived).await)["isActive"],
        false
    );
    let active = f.get(&format!("{CATEGORIES}?isActive=true"), &owner).await;
    assert_eq!(names(&active), ["Food", "Hot drinks"]);
    let off = f.get(&format!("{CATEGORIES}?isActive=false"), &owner).await;
    assert_eq!(names(&off), ["Bakery"]);
    assert_eq!(names(&f.get(CATEGORIES, &owner).await).len(), 3);
    let back = json!({"name": "Bakery", "sortOrder": 1, "isActive": true});
    assert_eq!(
        ok(&f.put(&category_path(103), &owner, &back).await)["isActive"],
        true
    );

    // Another tenant sees none of it, and may use the same id and name.
    sign_up(&f.app, &mut f.inbox, OTHER_EMAIL).await;
    let other = f.sign_in(OTHER_EMAIL).await;
    assert_error(
        &f.get(&category_path(101), &other).await,
        StatusCode::NOT_FOUND,
        "E-210004",
        "_root",
    );
    assert_error(
        &f.put(&category_path(101), &other, &body).await,
        StatusCode::NOT_FOUND,
        "E-210004",
        "_root",
    );
    assert!(names(&f.get(CATEGORIES, &other).await).is_empty());
    created(
        &f.post(CATEGORIES, &other, &category(101, "Drinks", 1))
            .await,
    );
    assert_eq!(f.count("category").await, 4);
    assert_error(
        &f.get(&format!("{CATEGORIES}/not-an-id"), &owner).await,
        StatusCode::BAD_REQUEST,
        "E-100008",
        "categoryId",
    );
    assert_error(
        &f.get(&category_path(999), &owner).await,
        StatusCode::NOT_FOUND,
        "E-210004",
        "_root",
    );
}

#[tokio::test]
async fn createcategory_and_updatecategory_refuse_what_the_rules_do_not_allow() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    add_category(&f, &owner, 101, "Drinks").await;
    let with = |key: &str, value: Value| {
        let mut body = category(102, "Food", 1);
        body[key] = value;
        body
    };

    for (body, field) in [
        (with("name", json!("")), "name"),
        (with("name", json!(" Food")), "name"),
        (with("name", json!("Fo\u{7}od")), "name"),
        (with("name", json!("a".repeat(61))), "name"),
        (with("sortOrder", json!(-1)), "sortOrder"),
        (with("id", json!("not-an-id")), "id"),
    ] {
        bad_body(&f.post(CATEGORIES, &owner, &body).await, field);
    }
    // A wrong type or a missing field is refused as a whole.
    for body in [
        with("sortOrder", json!("1")),
        with("isActive", json!(null)),
        json!({"id": id(102), "name": "Food", "sortOrder": 1}),
    ] {
        bad_body(&f.post(CATEGORIES, &owner, &body).await, "_root");
    }
    bad_body(
        &f.put(
            &category_path(101),
            &owner,
            &json!({"name": "x", "sortOrder": 0}),
        )
        .await,
        "_root",
    );
    bad_body(
        &f.put(
            &category_path(101),
            &owner,
            &json!({"name": "", "sortOrder": 0, "isActive": true}),
        )
        .await,
        "name",
    );
    assert_eq!(f.count("category").await, 1);
    assert_eq!(f.audit_entries("category.create").await, 1);

    // A name is compared ignoring letter case, and an archived category keeps its name.
    let duplicate = f
        .post(CATEGORIES, &owner, &category(102, "dRINKS", 1))
        .await;
    assert_error(&duplicate, StatusCode::CONFLICT, "E-210003", "name");
    created(&f.post(CATEGORIES, &owner, &category(102, "Food", 1)).await);
    let archive = json!({"name": "Food", "sortOrder": 1, "isActive": false});
    ok(&f.put(&category_path(102), &owner, &archive).await);
    assert_error(
        &f.post(CATEGORIES, &owner, &category(103, "FOOD", 1)).await,
        StatusCode::CONFLICT,
        "E-210003",
        "name",
    );
    assert_error(
        &f.put(
            &category_path(102),
            &owner,
            &json!({"name": "drinks", "sortOrder": 1, "isActive": false}),
        )
        .await,
        StatusCode::CONFLICT,
        "E-210003",
        "name",
    );
    // A replace that keeps its own name, in other letters, is the same category.
    ok(&f
        .put(
            &category_path(102),
            &owner,
            &json!({"name": "FOOD", "sortOrder": 1, "isActive": false}),
        )
        .await);

    // A repeat of a create answers the stored category and writes nothing, and the same id with
    // other values is a clash of ids.
    let audits = f.audit_entries("category.create").await;
    let repeat = f
        .post(CATEGORIES, &owner, &category(101, "Drinks", 1))
        .await;
    assert_eq!(repeat.status, StatusCode::OK, "{}", repeat.body);
    assert_eq!(repeat.body["result"]["name"], "Drinks");
    assert_eq!(f.audit_entries("category.create").await, audits);
    assert_error(
        &f.post(CATEGORIES, &owner, &category(101, "Drinks", 2))
            .await,
        StatusCode::CONFLICT,
        "E-100009",
        "_root",
    );
    assert_eq!(f.count("category").await, 2);
}

#[tokio::test]
async fn a_category_with_an_active_item_is_not_archived_and_an_archived_one_takes_no_active_item() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    add_category(&f, &owner, 101, "Drinks").await;
    let mut tea = item(201, "Tea");
    tea["categoryId"] = json!(id(101));
    add_item(&f, &owner, &tea).await;
    let archive = json!({"name": "Drinks", "sortOrder": 1, "isActive": false});
    let on = json!({"name": "Drinks", "sortOrder": 1, "isActive": true});

    // An active item holds it, an ingredient included.
    assert_error(
        &f.put(&category_path(101), &owner, &archive).await,
        StatusCode::CONFLICT,
        "E-210005",
        "isActive",
    );
    let mut sugar = ingredient(202, "Sugar");
    sugar["categoryId"] = json!(id(101));
    add_item(&f, &owner, &sugar).await;
    tea["isActive"] = json!(false);
    ok(&f.put(&item_path(201), &owner, &replace_of(&tea)).await);
    assert_error(
        &f.put(&category_path(101), &owner, &archive).await,
        StatusCode::CONFLICT,
        "E-210005",
        "isActive",
    );
    sugar["isActive"] = json!(false);
    ok(&f.put(&item_path(202), &owner, &replace_of(&sugar)).await);

    // Only archived items are left, so it can be archived. A body that keeps it as it is passes.
    assert_eq!(
        ok(&f.put(&category_path(101), &owner, &archive).await)["isActive"],
        false
    );
    ok(&f.put(&category_path(101), &owner, &archive).await);

    // An item that is on cannot join it or stay in it, but an archived item can.
    let mut coffee = item(203, "Coffee");
    coffee["categoryId"] = json!(id(101));
    assert_error(
        &f.post(ITEMS, &owner, &coffee).await,
        StatusCode::CONFLICT,
        "E-210005",
        "categoryId",
    );
    tea["isActive"] = json!(true);
    assert_error(
        &f.put(&item_path(201), &owner, &replace_of(&tea)).await,
        StatusCode::CONFLICT,
        "E-210005",
        "categoryId",
    );
    coffee["isActive"] = json!(false);
    add_item(&f, &owner, &coffee).await;
    // Turning the category on again lets the item come back.
    ok(&f.put(&category_path(101), &owner, &on).await);
    ok(&f.put(&item_path(201), &owner, &replace_of(&tea)).await);
    assert_eq!(f.count("item").await, 3);
}

#[tokio::test]
async fn an_item_write_and_an_archive_of_its_category_never_pass_each_other() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    add_category(&f, &owner, 101, "Drinks").await;
    let archive = json!({"name": "Drinks", "sortOrder": 1, "isActive": false});
    let mut tea = item(201, "Tea");
    tea["categoryId"] = json!(id(101));

    // An archive that has not committed yet: the item waits for it and is refused after it.
    let mut other = f
        .hold(&format!(
            "update category set is_active = false where id = '{}'",
            id(101)
        ))
        .await;
    let create = async { f.post(ITEMS, &owner, &tea).await };
    let (reply, ()) = tokio::join!(create, commit_later(&mut other));
    assert_error(&reply, StatusCode::CONFLICT, "E-210005", "categoryId");
    assert_eq!(f.count("item").await, 0);
    ok(&f
        .put(
            &category_path(101),
            &owner,
            &json!({"name": "Drinks", "sortOrder": 1, "isActive": true}),
        )
        .await);

    // An item that is being made and has not committed yet: the archive waits for it and finds it.
    let mut other = f
        .hold(&format!(
            "select 1 from category where id = '{}' for share",
            id(101)
        ))
        .await;
    run(
        &mut other,
        &format!(
            "insert into item (tenant_id, id, category_id, name, price, unit, is_stocked, is_active, create_hash)
             select tenant_id, '{}', id, 'Tea', 8000, 'pcs', false, true, decode(repeat('00', 32), 'hex')
             from category where id = '{}'",
            id(201),
            id(101)
        ),
    )
    .await;
    let archive_call = async { f.put(&category_path(101), &owner, &archive).await };
    let (reply, ()) = tokio::join!(archive_call, commit_later(&mut other));
    assert_error(&reply, StatusCode::CONFLICT, "E-210005", "isActive");
    assert_eq!(f.count("item").await, 1);
}

#[tokio::test]
async fn an_item_is_made_with_its_defaults_and_createitem_refuses_what_the_rules_do_not_allow() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 1, "Kedai 1").await;
    f.add_outlet(&owner, 2, "Kedai 2").await;
    add_category(&f, &owner, 101, "Drinks").await;

    // `isIngredient`, `isTaxed` and `saleKind` may be left out, and then they are false, true and goods.
    let body = json!({
        "id": id(201), "name": "Iced tea", "categoryId": id(101), "barcode": "8991234567890",
        "price": 8000, "unit": "glass", "isStocked": false, "isActive": true,
        "unavailableOutletIds": [id(2), id(1)],
    });
    let made = created(&f.post(ITEMS, &owner, &body).await).clone();
    assert_eq!(made["name"], "Iced tea");
    assert_eq!(made["categoryId"], id(101));
    assert_eq!(made["barcode"], "8991234567890");
    assert_eq!(made["price"], 8000);
    assert_eq!(made["unit"], "glass");
    assert_eq!(made["isStocked"], false);
    assert_eq!(made["isIngredient"], false);
    assert_eq!(made["isTaxed"], true);
    assert_eq!(made["isActive"], true);
    assert_eq!(made["saleKind"], "goods");
    assert_eq!(made["unavailableOutletIds"], json!([id(1), id(2)]));
    assert_eq!(made["createdAt"], made["updatedAt"]);
    assert_eq!(made.as_object().unwrap().len(), 18, "{made}");
    assert_eq!(made["photo"], Value::Null);
    assert_eq!(made["modifierGroupIds"], json!([]));
    assert_eq!(made["currentRecipeVersionId"], Value::Null);
    assert_eq!(ok(&f.get(&item_path(201), &owner).await), &made);
    let (before, after) = f.audit_values("item.create").await;
    assert_eq!(before, None);
    assert_eq!(
        after,
        Some(json!({
            "name": "Iced tea", "categoryId": id(101), "barcode": "8991234567890", "price": 8000,
            "unit": "glass", "isStocked": false, "isIngredient": false, "isTaxed": true,
            "isActive": true, "modifierGroupIds": [], "unavailableOutletIds": [id(1), id(2)],
        }))
    );

    // An ingredient has no price, whether the field is null or left out, and no category.
    let mut sugar = json!({
        "id": id(202), "name": "Sugar", "price": null, "unit": "kg", "isStocked": true,
        "isIngredient": true, "isActive": true, "unavailableOutletIds": [],
    });
    let sugar_made = created(&f.post(ITEMS, &owner, &sugar).await).clone();
    assert_eq!(sugar_made["price"], Value::Null);
    assert_eq!(sugar_made["categoryId"], Value::Null);
    assert_eq!(sugar_made["barcode"], Value::Null);
    sugar["id"] = json!(id(203));
    sugar["name"] = json!("Salt");
    sugar.as_object_mut().unwrap().remove("price");
    assert_eq!(
        created(&f.post(ITEMS, &owner, &sugar).await)["price"],
        Value::Null
    );
    // A price of 0 and the largest price are valid.
    let mut free = item(204, "Water");
    free["price"] = json!(0);
    assert_eq!(add_item(&f, &owner, &free).await["price"], 0);
    let mut large = item(205, "Gold");
    // The most a sale takes.
    large["price"] = json!(10_000_000_000_000_i64);
    assert_eq!(
        add_item(&f, &owner, &large).await["price"],
        10_000_000_000_000_i64
    );

    let with = |key: &str, value: Value| {
        let mut body = item(206, "Coffee");
        body[key] = value;
        body
    };
    let count = f.count("item").await;
    for (body, field) in [
        (with("price", Value::Null), "price"),
        (with("price", json!(-1)), "price"),
        (with("price", json!(10_000_000_000_001_i64)), "price"),
        (with("name", json!("")), "name"),
        (with("name", json!("a".repeat(121))), "name"),
        (with("name", json!("Coffee ")), "name"),
        (with("unit", json!("")), "unit"),
        (with("unit", json!("a".repeat(17))), "unit"),
        (with("barcode", json!("")), "barcode"),
        (with("barcode", json!("8991 234")), "barcode"),
        (with("barcode", json!("８９９１")), "barcode"),
        (with("barcode", json!("9".repeat(65))), "barcode"),
        (with("categoryId", json!("not-an-id")), "categoryId"),
        (with("id", json!("not-an-id")), "id"),
        (
            with("unavailableOutletIds", json!(["not-an-id"])),
            "unavailableOutletIds.0",
        ),
        (
            with("unavailableOutletIds", json!([id(1), "not-an-id"])),
            "unavailableOutletIds.1",
        ),
        (
            with("unavailableOutletIds", json!([id(1), id(1)])),
            "unavailableOutletIds",
        ),
    ] {
        bad_body(&f.post(ITEMS, &owner, &body).await, field);
    }
    // A wrong type or a missing field is refused as a whole.
    for body in [
        with("price", json!("8000")),
        with("isActive", json!(null)),
        with("unavailableOutletIds", json!(null)),
        json!({"id": id(206), "name": "Coffee", "price": 1, "unit": "pcs", "isActive": true}),
    ] {
        bad_body(&f.post(ITEMS, &owner, &body).await, "_root");
    }

    // A category or an outlet that is not there, and the position of the outlet.
    assert_error(
        &f.post(ITEMS, &owner, &with("categoryId", json!(id(999))))
            .await,
        StatusCode::BAD_REQUEST,
        "E-210007",
        "categoryId",
    );
    assert_error(
        &f.post(
            ITEMS,
            &owner,
            &with("unavailableOutletIds", json!([id(1), id(999)])),
        )
        .await,
        StatusCode::BAD_REQUEST,
        "E-210007",
        "unavailableOutletIds.1",
    );
    // The position is the one in the body, not the one after the ids are sorted.
    assert_error(
        &f.post(
            ITEMS,
            &owner,
            &with("unavailableOutletIds", json!([id(999), id(1)])),
        )
        .await,
        StatusCode::BAD_REQUEST,
        "E-210007",
        "unavailableOutletIds.0",
    );
    assert_eq!(f.count("item").await, count);
    assert_eq!(f.count("item_unavailable_outlet").await, 2);

    // An archived outlet is still an outlet, so what a client read back can be sent again.
    ok(&f.post(&archive_path(2), &owner, &json!({})).await);
    let mut off = with("unavailableOutletIds", json!([id(2)]));
    off["name"] = json!("Tea bag");
    assert_eq!(
        created(&f.post(ITEMS, &owner, &off).await)["unavailableOutletIds"],
        json!([id(2)])
    );
    // Another tenant's category and outlet are not there for this one.
    sign_up(&f.app, &mut f.inbox, OTHER_EMAIL).await;
    let other = f.sign_in(OTHER_EMAIL).await;
    assert_error(
        &f.post(ITEMS, &other, &with("categoryId", json!(id(101))))
            .await,
        StatusCode::BAD_REQUEST,
        "E-210007",
        "categoryId",
    );
    assert_error(
        &f.post(ITEMS, &other, &with("unavailableOutletIds", json!([id(1)])))
            .await,
        StatusCode::BAD_REQUEST,
        "E-210007",
        "unavailableOutletIds.0",
    );
    assert_error(
        &f.get(&item_path(201), &other).await,
        StatusCode::NOT_FOUND,
        "E-210009",
        "_root",
    );
    assert_error(
        &f.get(&format!("{ITEMS}/not-an-id"), &owner).await,
        StatusCode::BAD_REQUEST,
        "E-100008",
        "itemId",
    );
}

#[tokio::test]
async fn a_service_has_no_tax_no_stock_and_is_no_ingredient() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    let service = |n, kind: &str| {
        json!({
            "id": id(n), "name": kind, "price": 2500, "unit": "pcs", "isStocked": false,
            "isActive": true, "saleKind": kind, "unavailableOutletIds": [],
        })
    };
    for (n, kind) in [(202, "pass_through"), (204, "cash_withdrawal")] {
        let made = created(&f.post(ITEMS, &owner, &service(n, kind)).await).clone();
        assert_eq!(made["saleKind"], kind);
        assert_eq!(made["isTaxed"], false);
        let (_, after) = f.audit_values("item.create").await;
        assert_eq!(after.unwrap()["saleKind"], kind);

        for flag in ["isTaxed", "isStocked", "isIngredient"] {
            let mut body = service(n + 1, kind);
            body[flag] = json!(true);
            bad_body(&f.post(ITEMS, &owner, &body).await, flag);
        }
    }
    bad_body(
        &f.post(ITEMS, &owner, &service(206, "service")).await,
        "_root",
    );
    assert_eq!(f.count("item").await, 2);
}

#[tokio::test]
async fn a_replace_needs_the_sale_kind() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    let mut top_up = item(201, "Top-up");
    top_up["saleKind"] = json!("pass_through");
    top_up["isTaxed"] = json!(false);
    add_item(&f, &owner, &top_up).await;

    let mut without = replace_of(&top_up);
    without.as_object_mut().unwrap().remove("saleKind");
    bad_body(&f.put(&item_path(201), &owner, &without).await, "_root");
    assert_eq!(
        ok(&f.get(&item_path(201), &owner).await)["saleKind"],
        "pass_through"
    );

    top_up["saleKind"] = json!("open_price");
    let replaced = f.put(&item_path(201), &owner, &replace_of(&top_up)).await;
    assert_eq!(ok(&replaced)["saleKind"], "open_price");
    assert_eq!(ok(&f.get(ITEMS, &owner).await)[0]["saleKind"], "open_price");
    let (before, after) = f.audit_values("item.update").await;
    assert_eq!(before, Some(json!({"saleKind": "pass_through"})));
    assert_eq!(after, Some(json!({"saleKind": "open_price"})));
}

#[tokio::test]
async fn a_typed_cost_is_hidden_kept_and_cleared() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.take_from_managers("costs.view").await;
    let manager = f.add_staff(MANAGER_EMAIL, "Manager", &[]).await;
    let mut tea = item(201, "Tea");
    tea["costAmount"] = json!("2800.50");
    assert_eq!(add_item(&f, &owner, &tea).await["costAmount"], "2800.5");
    let (_, after) = f.audit_values("item.create").await;
    assert!(!after.unwrap().to_string().contains("cost"));
    // The same cost written another way is a repeat.
    tea["costAmount"] = json!("2800.5");
    assert_eq!(f.post(ITEMS, &owner, &tea).await.status, StatusCode::OK);

    // A user without `costs.view` reads null and sends it back, which keeps the cost.
    let path = item_path(201);
    let read = ok(&f.get(&path, &manager).await).clone();
    assert_eq!(read["costAmount"], Value::Null);
    assert_eq!(
        ok(&f.get(ITEMS, &manager).await)[0]["costAmount"],
        Value::Null
    );
    let mut renamed = replace_of(&read);
    renamed["name"] = json!("Iced tea");
    let reply = f.put(&path, &manager, &renamed).await;
    assert_eq!(ok(&reply)["costAmount"], Value::Null);
    assert_eq!(ok(&f.get(&path, &owner).await)["costAmount"], "2800.5");
    // Any value from that user is refused.
    renamed["costAmount"] = json!("2800.5");
    denied(&f.put(&path, &manager, &renamed).await);
    let mut other = item(202, "Coffee");
    other["costAmount"] = json!("0");
    denied(&f.post(ITEMS, &manager, &other).await);

    let mut without = renamed.clone();
    without.as_object_mut().unwrap().remove("costAmount");
    bad_body(&f.put(&path, &owner, &without).await, "_root");
    for bad in ["-1", "1.00001", "1000000000", ""] {
        renamed["costAmount"] = json!(bad);
        bad_body(&f.put(&path, &owner, &renamed).await, "costAmount");
    }
    renamed["costAmount"] = Value::Null;
    let reply = f.put(&path, &owner, &renamed).await;
    assert_eq!(ok(&reply)["costAmount"], Value::Null);
    assert_eq!(ok(&f.get(&path, &owner).await)["costAmount"], Value::Null);
    let (before, after) = f.audit_values("item.update").await;
    assert_eq!(before, Some(json!({"isCostChanged": false})));
    assert_eq!(after, Some(json!({"isCostChanged": true})));
}

#[tokio::test]
async fn a_barcode_belongs_to_one_active_item_and_an_archived_item_never_blocks_it() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    let mut tea = item(201, "Tea");
    tea["barcode"] = json!("8991234567890");
    add_item(&f, &owner, &tea).await;

    // A second active item with the barcode is refused on create, and nothing of it is written.
    let mut twin = item(202, "Twin");
    twin["barcode"] = json!("8991234567890");
    let audits = f.audit_entries("item.create").await;
    assert_error(
        &f.post(ITEMS, &owner, &twin).await,
        StatusCode::CONFLICT,
        "E-210006",
        "barcode",
    );
    assert_eq!(f.count("item").await, 1);
    assert_eq!(f.audit_entries("item.create").await, audits);
    // The comparison is exact: another case, or one more character, is another barcode.
    let mut other_case = item(203, "Case");
    other_case["barcode"] = json!("ab-1");
    add_item(&f, &owner, &other_case).await;
    other_case["id"] = json!(id(204));
    other_case["name"] = json!("Upper");
    other_case["barcode"] = json!("AB-1");
    add_item(&f, &owner, &other_case).await;
    twin["barcode"] = json!("89912345678900");
    add_item(&f, &owner, &twin).await;

    // An archived item gives its barcode up, so a new item takes it.
    tea["isActive"] = json!(false);
    ok(&f.put(&item_path(201), &owner, &replace_of(&tea)).await);
    let mut coffee = item(205, "Coffee");
    coffee["barcode"] = json!("8991234567890");
    add_item(&f, &owner, &coffee).await;
    // Two archived items may share it, and turning the old one on again meets the new one.
    let mut old = item(206, "Old");
    old["barcode"] = json!("8991234567890");
    old["isActive"] = json!(false);
    add_item(&f, &owner, &old).await;
    tea["isActive"] = json!(true);
    assert_error(
        &f.put(&item_path(201), &owner, &replace_of(&tea)).await,
        StatusCode::CONFLICT,
        "E-210006",
        "barcode",
    );
    old["isActive"] = json!(true);
    assert_error(
        &f.put(&item_path(206), &owner, &replace_of(&old)).await,
        StatusCode::CONFLICT,
        "E-210006",
        "barcode",
    );
    // The refused replace changed nothing.
    assert_eq!(ok(&f.get(&item_path(201), &owner).await)["isActive"], false);
    assert_eq!(ok(&f.get(&item_path(206), &owner).await)["isActive"], false);
    assert_eq!(f.audit_entries("item.update").await, 1);

    // A change of the barcode meets the index too, and freeing the barcode lets the old item in.
    tea["barcode"] = json!("ab-1");
    assert_error(
        &f.put(&item_path(201), &owner, &replace_of(&tea)).await,
        StatusCode::CONFLICT,
        "E-210006",
        "barcode",
    );
    tea["barcode"] = Value::Null;
    assert_eq!(
        ok(&f.put(&item_path(201), &owner, &replace_of(&tea)).await)["barcode"],
        Value::Null
    );
    coffee["barcode"] = Value::Null;
    ok(&f.put(&item_path(205), &owner, &replace_of(&coffee)).await);
    old["isActive"] = json!(true);
    assert_eq!(
        ok(&f.put(&item_path(206), &owner, &replace_of(&old)).await)["isActive"],
        true
    );

    // Another tenant may use the same barcode.
    sign_up(&f.app, &mut f.inbox, OTHER_EMAIL).await;
    let other = f.sign_in(OTHER_EMAIL).await;
    add_item(&f, &other, &old).await;
}

#[tokio::test]
async fn updateitem_replaces_the_item_and_records_what_changed() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    for number in 1..=3 {
        f.add_outlet(&owner, number, &format!("Kedai {number}"))
            .await;
    }
    add_category(&f, &owner, 101, "Drinks").await;
    add_category(&f, &owner, 102, "Food").await;
    let mut tea = item(201, "Tea");
    tea["categoryId"] = json!(id(101));
    tea["barcode"] = json!("8991234567890");
    tea["unavailableOutletIds"] = json!([id(1)]);
    let made = add_item(&f, &owner, &tea).await;

    // A price change records the old and the new price, and nothing else.
    tea["price"] = json!(9000);
    let replaced = ok(&f.put(&item_path(201), &owner, &replace_of(&tea)).await).clone();
    assert_eq!(replaced["price"], 9000);
    assert_eq!(replaced["createdAt"], made["createdAt"]);
    assert_ne!(replaced["updatedAt"], made["updatedAt"]);
    let (before, after) = f.audit_values("item.update").await;
    assert_eq!(before, Some(json!({"price": 8000})));
    assert_eq!(after, Some(json!({"price": 9000})));

    // Every field can change at once, and a field that is left out counts as null.
    let all = json!({
        "name": "Hot tea", "categoryId": id(102), "price": 12000, "costAmount": null, "unit": "cup",
        "isStocked": true, "isIngredient": false, "isTaxed": false, "isActive": false,
        "saleKind": "goods", "modifierGroupIds": [], "unavailableOutletIds": [id(3), id(2)],
    });
    let result = ok(&f.put(&item_path(201), &owner, &all).await).clone();
    assert_eq!(result["barcode"], Value::Null);
    assert_eq!(result["isTaxed"], false);
    assert_eq!(result["unavailableOutletIds"], json!([id(2), id(3)]));
    let (before, after) = f.audit_values("item.update").await;
    assert_eq!(
        before,
        Some(json!({
            "name": "Tea", "categoryId": id(101), "barcode": "8991234567890", "price": 9000,
            "unit": "pcs", "isStocked": false, "isTaxed": true, "isActive": true,
            "unavailableOutletIds": [id(1)],
        }))
    );
    assert_eq!(
        after,
        Some(json!({
            "name": "Hot tea", "categoryId": id(102), "barcode": null, "price": 12000,
            "unit": "cup", "isStocked": true, "isTaxed": false, "isActive": false,
            "unavailableOutletIds": [id(2), id(3)],
        }))
    );
    assert_eq!(f.count("item_unavailable_outlet").await, 2);

    // A change of the outlets alone is audited and leaves the time of the item as it was.
    let outlets_only = json!({
        "name": "Hot tea", "categoryId": id(102), "price": 12000, "costAmount": null, "unit": "cup",
        "isStocked": true, "isIngredient": false, "isTaxed": false, "isActive": false,
        "saleKind": "goods", "modifierGroupIds": [], "unavailableOutletIds": [id(3)],
    });
    let audits = f.audit_entries("item.update").await;
    let result_after = ok(&f.put(&item_path(201), &owner, &outlets_only).await).clone();
    assert_eq!(result_after["unavailableOutletIds"], json!([id(3)]));
    assert_eq!(result_after["updatedAt"], result["updatedAt"]);
    assert_eq!(f.audit_entries("item.update").await, audits + 1);
    let (before, after) = f.audit_values("item.update").await;
    assert_eq!(
        before,
        Some(json!({"unavailableOutletIds": [id(2), id(3)]}))
    );
    assert_eq!(after, Some(json!({"unavailableOutletIds": [id(3)]})));
    assert_eq!(
        ok(&f.get(&item_path(201), &owner).await)["unavailableOutletIds"],
        json!([id(3)])
    );

    // A body that changes nothing is answered and writes nothing.
    assert_eq!(
        ok(&f.put(&item_path(201), &owner, &outlets_only).await),
        &result_after
    );
    assert_eq!(f.audit_entries("item.update").await, audits + 1);

    // The same checks as a create, and an item that is not there.
    for (key, value, field) in [
        ("price", Value::Null, "price"),
        ("barcode", json!("a b"), "barcode"),
        ("name", json!(""), "name"),
    ] {
        let mut body = outlets_only.clone();
        body[key] = value;
        bad_body(&f.put(&item_path(201), &owner, &body).await, field);
    }
    let mut body = outlets_only.clone();
    body["categoryId"] = json!(id(999));
    assert_error(
        &f.put(&item_path(201), &owner, &body).await,
        StatusCode::BAD_REQUEST,
        "E-210007",
        "categoryId",
    );
    let mut body = outlets_only.clone();
    body["unavailableOutletIds"] = json!([id(999)]);
    assert_error(
        &f.put(&item_path(201), &owner, &body).await,
        StatusCode::BAD_REQUEST,
        "E-210007",
        "unavailableOutletIds.0",
    );
    // A field that a replace needs is refused when it is missing.
    bad_body(
        &f.put(&item_path(201), &owner, &json!({"name": "Tea"}))
            .await,
        "_root",
    );
    assert_error(
        &f.put(&item_path(999), &owner, &outlets_only).await,
        StatusCode::NOT_FOUND,
        "E-210009",
        "_root",
    );
    assert_error(
        &f.put(&format!("{ITEMS}/not-an-id"), &owner, &outlets_only)
            .await,
        StatusCode::BAD_REQUEST,
        "E-100008",
        "itemId",
    );
    assert_eq!(f.audit_entries("item.update").await, audits + 1);
}

#[tokio::test]
async fn a_repeat_of_createitem_answers_the_stored_item_and_a_clash_of_ids_is_refused() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 1, "Kedai 1").await;
    f.add_outlet(&owner, 2, "Kedai 2").await;
    let mut tea = item(201, "Tea");
    tea["unavailableOutletIds"] = json!([id(1), id(2)]);
    let mut first = tea.clone();
    first.as_object_mut().unwrap().remove("saleKind");
    let made = add_item(&f, &owner, &first).await;

    // The same values answer 200, the outlets in another order and the defaults left out or
    // written included.
    let audits = f.audit_entries("item.create").await;
    let versions = f.count("sync_change").await;
    let mut again = tea.clone();
    again["unavailableOutletIds"] = json!([id(2), id(1)]);
    let again = again;
    let reply = f.post(ITEMS, &owner, &again).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert_eq!(reply.body["result"], made);
    let mut without_defaults = tea.clone();
    let fields = without_defaults.as_object_mut().unwrap();
    fields.remove("isIngredient");
    fields.remove("isTaxed");
    fields.remove("saleKind");
    assert_eq!(
        f.post(ITEMS, &owner, &without_defaults).await.status,
        StatusCode::OK
    );
    assert_eq!(f.count("item").await, 1);
    assert_eq!(f.count("item_unavailable_outlet").await, 2);
    assert_eq!(f.audit_entries("item.create").await, audits);
    assert_eq!(f.count("sync_change").await, versions);

    // A rename comes between, and the repeat still gets the stored item.
    let mut renamed = tea.clone();
    renamed["name"] = json!("Iced tea");
    ok(&f.put(&item_path(201), &owner, &replace_of(&renamed)).await);
    let reply = f.post(ITEMS, &owner, &tea).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert_eq!(reply.body["result"]["name"], "Iced tea");

    // Other values with the same id are a clash, whatever differs.
    for (key, value) in [
        ("name", json!("Coffee")),
        ("price", json!(1)),
        ("unavailableOutletIds", json!([id(1)])),
        ("isTaxed", json!(false)),
        ("saleKind", json!("open_price")),
        ("costAmount", json!("2800")),
    ] {
        let mut other = tea.clone();
        other[key] = value;
        assert_error(
            &f.post(ITEMS, &owner, &other).await,
            StatusCode::CONFLICT,
            "E-100009",
            "_root",
        );
    }
    assert_eq!(f.count("item").await, 1);
}

#[tokio::test]
async fn a_repeat_of_createitem_stays_a_repeat_after_the_item_and_its_category_were_archived() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    add_category(&f, &owner, 101, "Drinks").await;
    let mut tea = item(201, "Tea");
    tea["categoryId"] = json!(id(101));
    add_item(&f, &owner, &tea).await;
    let mut archived_tea = tea.clone();
    archived_tea["isActive"] = json!(false);
    ok(&f
        .put(&item_path(201), &owner, &replace_of(&archived_tea))
        .await);
    let archive = json!({"name": "Drinks", "sortOrder": 1, "isActive": false});
    ok(&f.put(&category_path(101), &owner, &archive).await);
    let audits = f.audit_entries("item.create").await;
    let versions = f.count("sync_change").await;

    // The first body was active and its category is archived now, which a new create refuses.
    let reply = f.post(ITEMS, &owner, &tea).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert_eq!(reply.body["result"]["id"], id(201));
    assert_eq!(reply.body["result"]["isActive"], false);
    assert_eq!(f.audit_entries("item.create").await, audits);
    assert_eq!(f.count("sync_change").await, versions);

    // Another body with the same id is still a clash, and a new id still meets the checks.
    let mut other = tea.clone();
    other["name"] = json!("Coffee");
    assert_error(
        &f.post(ITEMS, &owner, &other).await,
        StatusCode::CONFLICT,
        "E-100009",
        "_root",
    );
    let mut fresh = tea.clone();
    fresh["id"] = json!(id(202));
    assert_error(
        &f.post(ITEMS, &owner, &fresh).await,
        StatusCode::CONFLICT,
        "E-210005",
        "categoryId",
    );
    assert_eq!(f.count("item").await, 1);
}

#[tokio::test]
async fn listitems_filters_searches_sorts_and_pages() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 1, "Kedai 1").await;
    add_category(&f, &owner, 101, "Drinks").await;
    add_category(&f, &owner, 102, "Food").await;
    let make = |number: u32, name: &str, price: Value, barcode: Option<&str>, category: u32| {
        let mut body = item(number, name);
        body["price"] = price;
        body["barcode"] = barcode.map_or(Value::Null, |barcode| json!(barcode));
        body["categoryId"] = json!(id(category));
        body
    };
    let bodies = [
        make(201, "Iced Tea", json!(8000), Some("8991111111111"), 101),
        make(202, "Hot tea", json!(6000), Some("8992222222222"), 101),
        make(203, "100% Juice", json!(15000), Some("8993333333333"), 101),
        make(204, "Bread", json!(5000), None, 102),
    ];
    for body in &bodies {
        add_item(&f, &owner, body).await;
    }
    // An archived item and an ingredient, which `isActive` and `isIngredient` tell apart.
    let mut cake = make(205, "Tea cake", json!(20000), None, 102);
    cake["isActive"] = json!(false);
    add_item(&f, &owner, &cake).await;
    let mut tea_leaf = item(206, "Tea leaf");
    tea_leaf["price"] = Value::Null;
    tea_leaf["isIngredient"] = json!(true);
    add_item(&f, &owner, &tea_leaf).await;
    f.run(&format!(
        "insert into item_unavailable_outlet (tenant_id, item_id, outlet_id)
         select tenant_id, '{}', '{}' from outlet",
        id(201),
        id(1)
    ))
    .await;

    let list = |query: &str| {
        let path = format!("{ITEMS}{query}");
        let owner = &owner;
        let f = &f;
        async move { f.get(&path, owner).await }
    };
    let listed = |reply: &Reply| {
        ok(reply);
        names(reply)
    };
    assert_eq!(
        listed(&list("").await),
        [
            "100% Juice",
            "Bread",
            "Hot tea",
            "Iced Tea",
            "Tea cake",
            "Tea leaf"
        ]
    );
    assert_eq!(list("").await.body["meta"]["total"], 6);
    // The outlets of each item are on the page, and an item that is on everywhere has none.
    let all = list("").await;
    let by_name = |name: &str| {
        all.body["result"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["name"] == name)
            .unwrap()
            .clone()
    };
    assert_eq!(by_name("Iced Tea")["unavailableOutletIds"], json!([id(1)]));
    assert_eq!(by_name("Hot tea")["unavailableOutletIds"], json!([]));

    // The name matches in any letter case and anywhere, and the barcode only as a whole.
    assert_eq!(
        listed(&list("?search=tea").await),
        ["Hot tea", "Iced Tea", "Tea cake", "Tea leaf"]
    );
    assert_eq!(listed(&list("?search=ICED").await), ["Iced Tea"]);
    assert_eq!(listed(&list("?search=8992222222222").await), ["Hot tea"]);
    assert!(listed(&list("?search=899222").await).is_empty());
    // A character that `LIKE` reads is only itself.
    assert_eq!(listed(&list("?search=100%25").await), ["100% Juice"]);
    assert!(listed(&list("?search=%25").await).len() == 1);
    assert!(listed(&list("?search=_ea").await).is_empty());
    assert!(listed(&list("?search=%5C").await).is_empty());
    for search in ["", &"a".repeat(121), "%00"] {
        assert_error(
            &list(&format!("?search={search}")).await,
            StatusCode::BAD_REQUEST,
            "E-100008",
            "search",
        );
    }
    assert_eq!(
        listed(&list(&format!("?search={}", "a".repeat(120))).await).len(),
        0
    );

    // The barcode filter is exact, and the others combine.
    assert_eq!(listed(&list("?barcode=8991111111111").await), ["Iced Tea"]);
    assert!(listed(&list("?barcode=899111").await).is_empty());
    assert_error(
        &list("?barcode=%00").await,
        StatusCode::BAD_REQUEST,
        "E-100008",
        "barcode",
    );
    assert_eq!(
        listed(&list(&format!("?categoryId={}", id(102))).await),
        ["Bread", "Tea cake"]
    );
    assert!(listed(&list(&format!("?categoryId={}", id(999))).await).is_empty());
    assert_error(
        &list("?categoryId=not-an-id").await,
        StatusCode::BAD_REQUEST,
        "E-100008",
        "categoryId",
    );
    assert_eq!(listed(&list("?isActive=false").await), ["Tea cake"]);
    assert_eq!(listed(&list("?isIngredient=true").await), ["Tea leaf"]);
    assert_eq!(
        listed(&list("?isIngredient=false&isActive=true").await).len(),
        4
    );
    assert_eq!(
        listed(&list(&format!("?categoryId={}&search=tea&isActive=true", id(101))).await),
        ["Hot tea", "Iced Tea"]
    );

    // The price orders the items, and an item with no price comes last when it rises.
    assert_eq!(
        listed(&list("?sort=price").await),
        [
            "Bread",
            "Hot tea",
            "Iced Tea",
            "100% Juice",
            "Tea cake",
            "Tea leaf"
        ]
    );
    assert_eq!(
        listed(&list("?sort=-price").await),
        [
            "Tea leaf",
            "Tea cake",
            "100% Juice",
            "Iced Tea",
            "Hot tea",
            "Bread"
        ]
    );
    assert_eq!(
        listed(&list("?sort=createdAt").await),
        [
            "Iced Tea",
            "Hot tea",
            "100% Juice",
            "Bread",
            "Tea cake",
            "Tea leaf"
        ]
    );
    assert_eq!(
        listed(&list("?sort=-name&pageSize=2").await),
        ["Tea leaf", "Tea cake"]
    );
    assert_eq!(
        listed(&list("?sort=-name&pageSize=2&page=3").await),
        ["Bread", "100% Juice"]
    );
    assert_error(
        &list("?sort=sortOrder").await,
        StatusCode::BAD_REQUEST,
        "E-100008",
        "sort",
    );
    assert_error(
        &list("?pageSize=201").await,
        StatusCode::BAD_REQUEST,
        "E-100008",
        "pageSize",
    );

    // Another tenant lists none of it.
    sign_up(&f.app, &mut f.inbox, OTHER_EMAIL).await;
    let other = f.sign_in(OTHER_EMAIL).await;
    assert!(names(&f.get(ITEMS, &other).await).is_empty());
    assert!(names(&f.get(&format!("{ITEMS}?search=tea"), &other).await).is_empty());
}

#[tokio::test]
async fn the_catalogue_operations_check_permission_scope_and_the_subscription() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 1, "Kedai 1").await;
    f.add_outlet(&owner, 2, "Kedai 2").await;
    add_category(&f, &owner, 101, "Drinks").await;
    add_item(&f, &owner, &item(201, "Tea")).await;
    let scoped = f
        .add_staff(MANAGER_EMAIL, "Manager", &[id(1).as_str()])
        .await;
    let manager = f.add_staff("rina@warungsiti.example", "Manager", &[]).await;
    let cashier = f.add_staff(CASHIER_EMAIL, "Cashier", &[]).await;
    let new_category = category(102, "Food", 1);
    let new_item = item(202, "Coffee");
    let category_body = replace_of(&category(101, "Drinks", 3));
    let item_body = replace_of(&item(201, "Tea"));

    // A cashier does none of it, and no body or id is read first.
    denied(&f.get(CATEGORIES, &cashier).await);
    denied(&f.get(&category_path(101), &cashier).await);
    denied(&f.get(&category_path(999), &cashier).await);
    denied(&f.post(CATEGORIES, &cashier, &new_category).await);
    denied(&f.post(CATEGORIES, &cashier, &json!({})).await);
    denied(&f.put(&category_path(101), &cashier, &category_body).await);
    denied(&f.put(&category_path(999), &cashier, &json!({})).await);
    denied(&f.get(ITEMS, &cashier).await);
    denied(&f.get(&item_path(201), &cashier).await);
    denied(&f.get(&item_path(999), &cashier).await);
    denied(&f.post(ITEMS, &cashier, &new_item).await);
    denied(&f.post(ITEMS, &cashier, &json!({})).await);
    denied(&f.put(&item_path(201), &cashier, &item_body).await);
    denied(&f.put(&item_path(999), &cashier, &json!({})).await);

    // A manager of every outlet reads and writes.
    assert_eq!(names(&f.get(CATEGORIES, &manager).await), ["Drinks"]);
    created(&f.post(CATEGORIES, &manager, &new_category).await);
    created(&f.post(ITEMS, &manager, &new_item).await);
    ok(&f.put(&item_path(201), &manager, &item_body).await);

    // A user of one outlet reads, and changes nothing, because a category and an item apply in
    // every outlet. The body is read before the scope, and the scope before the record.
    assert_eq!(names(&f.get(CATEGORIES, &scoped).await).len(), 2);
    assert_eq!(names(&f.get(ITEMS, &scoped).await).len(), 2);
    assert_eq!(ok(&f.get(&item_path(201), &scoped).await)["name"], "Tea");
    assert_eq!(
        ok(&f.get(&category_path(101), &scoped).await)["name"],
        "Drinks"
    );
    let third = category(103, "Third", 1);
    let fresh = item(203, "Third");
    out_of_scope(&f.post(CATEGORIES, &scoped, &third).await);
    out_of_scope(&f.post(ITEMS, &scoped, &fresh).await);
    out_of_scope(&f.put(&category_path(101), &scoped, &category_body).await);
    out_of_scope(&f.put(&category_path(999), &scoped, &category_body).await);
    out_of_scope(&f.put(&item_path(201), &scoped, &item_body).await);
    out_of_scope(&f.put(&item_path(999), &scoped, &item_body).await);
    let mut bad = fresh.clone();
    bad["price"] = Value::Null;
    bad_body(&f.post(ITEMS, &scoped, &bad).await, "price");
    assert_eq!(f.count("category").await, 2);
    assert_eq!(f.count("item").await, 2);

    // A tenant in `read_only` reads and writes nothing.
    f.run("update subscription set trial_ends_at = now() - interval '8 days'")
        .await;
    let audit = f.count("audit_event").await;
    assert_eq!(names(&f.get(CATEGORIES, &owner).await).len(), 2);
    assert_eq!(names(&f.get(ITEMS, &owner).await).len(), 2);
    assert_eq!(ok(&f.get(&item_path(201), &owner).await)["name"], "Tea");
    assert_eq!(
        ok(&f.get(&category_path(101), &owner).await)["name"],
        "Drinks"
    );
    let refused = |reply: &Reply| assert_error(reply, StatusCode::FORBIDDEN, "E-100010", "_root");
    refused(&f.post(CATEGORIES, &owner, &third).await);
    refused(&f.post(ITEMS, &owner, &fresh).await);
    refused(&f.put(&category_path(101), &owner, &category_body).await);
    refused(&f.put(&category_path(999), &owner, &category_body).await);
    refused(&f.put(&item_path(201), &owner, &item_body).await);
    refused(&f.put(&item_path(999), &owner, &item_body).await);
    assert_eq!(f.count("audit_event").await, audit);
    assert_eq!(f.count("category").await, 2);
    assert_eq!(f.count("item").await, 2);
}

#[tokio::test]
async fn a_name_sorts_without_regard_to_case_where_the_database_compares_by_code_point() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    // How a database of the locale `C.UTF-8` compares, which the test server does not use.
    for table in ["item", "category"] {
        f.run(&format!(
            "alter table {table} alter column name type display_name collate pg_c_utf8"
        ))
        .await;
    }
    for (number, name) in [(1, "Zuppa"), (2, "ayam geprek"), (3, "Air mineral")] {
        add_item(&f, &owner, &item(200 + number, name)).await;
        add_category(&f, &owner, 100 + number, name).await;
    }
    let sorted = ["Air mineral", "ayam geprek", "Zuppa"];
    for path in [ITEMS, CATEGORIES, "/categories?sort=name"] {
        assert_eq!(names(&f.get(path, &owner).await), sorted, "{path}");
    }
    let second = f.get("/items?pageSize=1&page=2", &owner).await;
    assert_eq!(names(&second), ["ayam geprek"]);
    let reversed = f.get("/items?sort=-name", &owner).await;
    assert_eq!(names(&reversed), ["Zuppa", "ayam geprek", "Air mineral"]);
}
