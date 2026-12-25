// What a write of a category or an item leaves in the change log, and what a till pulls of them.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Value, json};

use crate::common::{
    self, EMAIL,
    device::{KEY_A, KEY_B, Till},
    fixture::{
        CATEGORIES, Fixture, GROUPS, ITEMS, category_path, created, group_path, id, ingredient,
        item, item_path, ok, option, recipes_path, replace_of,
    },
    sync::{first_cursor, outlet_changes},
};

const NIL: &str = "00000000-0000-0000-0000-000000000000";

fn category(number: u32, name: &str) -> Value {
    json!({"id": id(number), "name": name, "sortOrder": 1, "isActive": true})
}

// The number of a test id, `nil` for the tenant-wide scope.
fn label(uuid: &str) -> String {
    if uuid == NIL {
        "nil".to_owned()
    } else {
        u64::from_str_radix(&uuid[24..], 16).unwrap().to_string()
    }
}

// The change log of one tenant as the tests read it: the lines that its writes added since the last
// read, each as `entity record scope action` with the test numbers of the ids.
struct Log {
    tenant: String,
    seen: i64,
}

impl Log {
    async fn of(f: &mut Fixture) -> Self {
        let tenant = f.tenant().await;
        let seen = f.version(&tenant).await;
        Self { tenant, seen }
    }

    async fn next(&mut self, f: &mut Fixture) -> Vec<String> {
        let rows: Vec<(String, String, String, String, i64)> = sqlx::query_as(
            "select entity, record_id::text, scope_outlet_id::text, action, version
             from sync_change where tenant_id = $1::uuid and version > $2 order by version",
        )
        .bind(&self.tenant)
        .bind(self.seen)
        .fetch_all(&mut f.superuser)
        .await
        .unwrap();
        // One version for each line and no other, so a write stamps each record once.
        let versions: Vec<i64> = rows.iter().map(|row| row.4).collect();
        let expected: Vec<i64> = (self.seen + 1..).take(rows.len()).collect();
        assert_eq!(versions, expected, "{rows:?}");
        self.seen = f.version(&self.tenant).await;
        assert_eq!(self.seen, expected.last().copied().unwrap_or(self.seen));
        rows.iter()
            .map(|(entity, record, scope, action, _)| {
                format!("{entity} {} {} {action}", label(record), label(scope))
            })
            .collect()
    }
}

fn lines(expected: &[&str]) -> Vec<String> {
    expected.iter().map(|line| (*line).to_owned()).collect()
}

#[tokio::test]
async fn a_catalogue_write_stamps_each_record_once_in_the_nil_scope_and_only_when_a_copy_can_change()
 {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 1, "Kedai 1").await;
    f.add_outlet(&owner, 2, "Kedai 2").await;
    let mut log = Log::of(&mut f).await;

    // A category that is on is stamped, and one that is made archived is in no copy.
    created(&f.post(CATEGORIES, &owner, &category(101, "Drinks")).await);
    assert_eq!(log.next(&mut f).await, lines(&["category 101 nil upsert"]));
    let mut off = category(102, "Food");
    off["isActive"] = json!(false);
    created(&f.post(CATEGORIES, &owner, &off).await);
    assert!(log.next(&mut f).await.is_empty());

    // An item that is on sale is stamped once, however many outlets turn it off.
    let mut tea = item(201, "Tea");
    tea["categoryId"] = json!(id(101));
    tea["unavailableOutletIds"] = json!([id(1), id(2)]);
    created(&f.post(ITEMS, &owner, &tea).await);
    assert_eq!(log.next(&mut f).await, lines(&["item 201 nil upsert"]));
    // A repeat of the create, and a replace that changes nothing, stamp nothing.
    assert_eq!(f.post(ITEMS, &owner, &tea).await.status, 200);
    ok(&f.put(&item_path(201), &owner, &replace_of(&tea)).await);
    assert!(log.next(&mut f).await.is_empty());
    // Neither does a refused write.
    let mut twin = item(202, "Twin");
    twin["barcode"] = json!("111");
    created(&f.post(ITEMS, &owner, &twin).await);
    log.next(&mut f).await;
    twin["id"] = json!(id(203));
    assert_eq!(f.post(ITEMS, &owner, &twin).await.status, 409);
    assert!(log.next(&mut f).await.is_empty());

    // A change of the price, and a change of the outlets alone, are one stamp each.
    tea["price"] = json!(9000);
    ok(&f.put(&item_path(201), &owner, &replace_of(&tea)).await);
    assert_eq!(log.next(&mut f).await, lines(&["item 201 nil upsert"]));
    tea["unavailableOutletIds"] = json!([id(2)]);
    ok(&f.put(&item_path(201), &owner, &replace_of(&tea)).await);
    assert_eq!(log.next(&mut f).await, lines(&["item 201 nil upsert"]));
    tea["saleKind"] = json!("open_price");
    ok(&f.put(&item_path(201), &owner, &replace_of(&tea)).await);
    assert_eq!(log.next(&mut f).await, lines(&["item 201 nil upsert"]));
    tea["unavailableOutletIds"] = json!([]);
    tea["price"] = json!(9500);
    tea["name"] = json!("Iced tea");
    ok(&f.put(&item_path(201), &owner, &replace_of(&tea)).await);
    assert_eq!(log.next(&mut f).await, lines(&["item 201 nil upsert"]));

    // An archived item is a delete, and what changes while it is archived is stamped by nothing.
    tea["isActive"] = json!(false);
    ok(&f.put(&item_path(201), &owner, &replace_of(&tea)).await);
    assert_eq!(log.next(&mut f).await, lines(&["item 201 nil delete"]));
    tea["price"] = json!(10000);
    tea["unavailableOutletIds"] = json!([id(1)]);
    ok(&f.put(&item_path(201), &owner, &replace_of(&tea)).await);
    assert!(log.next(&mut f).await.is_empty());
    tea["isActive"] = json!(true);
    ok(&f.put(&item_path(201), &owner, &replace_of(&tea)).await);
    assert_eq!(log.next(&mut f).await, lines(&["item 201 nil upsert"]));

    // An ingredient is never on sale: made one it is a delete of the item and an upsert of the
    // ingredient, and then only the ingredient is stamped. An item that is made an ingredient and
    // archived at once is one delete.
    tea["isIngredient"] = json!(true);
    ok(&f.put(&item_path(201), &owner, &replace_of(&tea)).await);
    assert_eq!(
        log.next(&mut f).await,
        lines(&["item 201 nil delete", "ingredient 201 nil upsert"])
    );
    tea["name"] = json!("Tea leaf");
    ok(&f.put(&item_path(201), &owner, &replace_of(&tea)).await);
    assert_eq!(
        log.next(&mut f).await,
        lines(&["ingredient 201 nil upsert"])
    );
    let mut sugar = ingredient(204, "Sugar");
    created(&f.post(ITEMS, &owner, &sugar).await);
    assert_eq!(
        log.next(&mut f).await,
        lines(&["ingredient 204 nil upsert"])
    );
    sugar["name"] = json!("Brown sugar");
    ok(&f.put(&item_path(204), &owner, &replace_of(&sugar)).await);
    assert_eq!(
        log.next(&mut f).await,
        lines(&["ingredient 204 nil upsert"])
    );
    sugar["isActive"] = json!(false);
    ok(&f.put(&item_path(204), &owner, &replace_of(&sugar)).await);
    assert_eq!(
        log.next(&mut f).await,
        lines(&["ingredient 204 nil delete"])
    );
    tea["isIngredient"] = json!(false);
    ok(&f.put(&item_path(201), &owner, &replace_of(&tea)).await);
    assert_eq!(
        log.next(&mut f).await,
        lines(&["item 201 nil upsert", "ingredient 201 nil delete"])
    );
    tea["isIngredient"] = json!(true);
    tea["isActive"] = json!(false);
    ok(&f.put(&item_path(201), &owner, &replace_of(&tea)).await);
    assert_eq!(log.next(&mut f).await, lines(&["item 201 nil delete"]));

    // A category is stamped while it is on or was, as a discount is.
    let renamed = json!({"name": "Beverages", "sortOrder": 1, "isActive": true});
    ok(&f.put(&category_path(101), &owner, &renamed).await);
    assert_eq!(log.next(&mut f).await, lines(&["category 101 nil upsert"]));
    ok(&f.put(&category_path(101), &owner, &renamed).await);
    assert!(log.next(&mut f).await.is_empty());
    // The category now holds only an archived item, so it can be archived.
    tea["categoryId"] = json!(id(101));
    ok(&f.put(&item_path(201), &owner, &replace_of(&tea)).await);
    log.next(&mut f).await;
    let archive = json!({"name": "Beverages", "sortOrder": 1, "isActive": false});
    ok(&f.put(&category_path(101), &owner, &archive).await);
    assert_eq!(log.next(&mut f).await, lines(&["category 101 nil delete"]));
    let archived_edit = json!({"name": "Beverages 2", "sortOrder": 7, "isActive": false});
    ok(&f.put(&category_path(101), &owner, &archived_edit).await);
    assert!(log.next(&mut f).await.is_empty());
    let on = json!({"name": "Beverages 2", "sortOrder": 7, "isActive": true});
    ok(&f.put(&category_path(101), &owner, &on).await);
    assert_eq!(log.next(&mut f).await, lines(&["category 101 nil upsert"]));
}

#[tokio::test]
async fn a_change_of_the_cost_alone_stamps_the_item() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    let mut tea = item(201, "Tea");
    created(&f.post(ITEMS, &owner, &tea).await);
    let mut log = Log::of(&mut f).await;
    tea["costAmount"] = json!("2800");
    ok(&f.put(&item_path(201), &owner, &replace_of(&tea)).await);
    assert_eq!(log.next(&mut f).await, lines(&["item 201 nil upsert"]));
    tea["costAmount"] = json!("3000");
    tea["price"] = json!(9000);
    ok(&f.put(&item_path(201), &owner, &replace_of(&tea)).await);
    assert_eq!(log.next(&mut f).await, lines(&["item 201 nil upsert"]));
}

fn of_entity<'a>(changes: &'a [Value], entity: &str) -> Vec<&'a Value> {
    changes
        .iter()
        .filter(|change| change["entity"] == entity)
        .collect()
}

fn ids_of(changes: &[Value], entity: &str) -> BTreeSet<String> {
    of_entity(changes, entity)
        .into_iter()
        .map(|change| change["id"].as_str().unwrap().to_owned())
        .collect()
}

fn set(numbers: &[u32]) -> BTreeSet<String> {
    numbers.iter().map(|number| id(*number)).collect()
}

struct Shop {
    f: Fixture,
    owner: common::SignedIn,
    first: Till,
    second: Till,
}

async fn shop() -> Shop {
    let f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 1, "Kedai 1").await;
    f.add_outlet(&owner, 2, "Kedai 2").await;
    let first = f.till(&owner, 1, &KEY_A).await;
    let second = f.till(&owner, 2, &KEY_B).await;
    Shop {
        f,
        owner,
        first,
        second,
    }
}

async fn download(f: &Fixture, till: &Till) -> Vec<Value> {
    ok(&f.pull(till, None, 500).await)["changes"]
        .as_array()
        .unwrap()
        .clone()
}

// The changes since the cursor, for each of the two tills, and the two new cursors.
struct Since {
    first: Vec<Value>,
    second: Vec<Value>,
}

async fn since(s: &Shop, cursors: &mut [String; 2]) -> Since {
    let (first, one) = outlet_changes(&s.f, &s.first, &cursors[0]).await;
    let (second, two) = outlet_changes(&s.f, &s.second, &cursors[1]).await;
    *cursors = [one, two];
    Since { first, second }
}

#[tokio::test]
async fn a_till_pulls_the_active_categories_and_the_items_of_its_outlet_that_are_on_sale() {
    let s = shop().await;
    let f = &s.f;
    created(&f.post(CATEGORIES, &s.owner, &category(101, "Drinks")).await);
    let mut off = category(102, "Food");
    off["isActive"] = json!(false);
    created(&f.post(CATEGORIES, &s.owner, &off).await);
    let mut tea = item(201, "Tea");
    tea["categoryId"] = json!(id(101));
    tea["barcode"] = json!("8991234567890");
    tea["saleKind"] = json!("open_price");
    created(&f.post(ITEMS, &s.owner, &tea).await);
    let sugar = ingredient(202, "Sugar");
    created(&f.post(ITEMS, &s.owner, &sugar).await);
    let mut old = item(203, "Old");
    old["isActive"] = json!(false);
    created(&f.post(ITEMS, &s.owner, &old).await);
    let mut coffee = item(204, "Coffee");
    coffee["unavailableOutletIds"] = json!([id(1)]);
    created(&f.post(ITEMS, &s.owner, &coffee).await);

    // The outlet that turned the coffee off does not get it, and the other one does. No ingredient
    // and no archived record is sent.
    let first = download(f, &s.first).await;
    let second = download(f, &s.second).await;
    assert_eq!(ids_of(&first, "category"), set(&[101]));
    assert_eq!(ids_of(&first, "item"), set(&[201]));
    assert_eq!(ids_of(&second, "category"), set(&[101]));
    assert_eq!(ids_of(&second, "item"), set(&[201, 204]));

    // The body of an item is what a till sells with, and nothing of the other outlets.
    let body = &of_entity(&first, "item")[0]["item"];
    assert_eq!(
        body,
        &json!({
            "id": id(201), "name": "Tea", "categoryId": id(101), "barcode": "8991234567890",
            "price": 8000, "unit": "pcs", "isStocked": false, "isTaxed": true, "saleKind": "open_price",
            "isActive": true,
            "modifierGroupIds": [], "currentRecipeVersionId": null, "thumbnails": [],
        })
    );
    let change = of_entity(&first, "item")[0];
    assert_eq!(change["action"], "upsert");
    assert_eq!(change["category"], Value::Null);
    assert_eq!(change["discount"], Value::Null);
    let category_change = of_entity(&first, "category")[0];
    assert_eq!(category_change["item"], Value::Null);
    assert_eq!(category_change["category"]["name"], "Drinks");
    assert_eq!(category_change["category"]["sortOrder"], 1);
    assert_eq!(category_change["category"]["isActive"], true);
    // The entities come in the order of a snapshot: the category before the items that name it.
    let order: Vec<&str> = first
        .iter()
        .map(|change| change["entity"].as_str().unwrap())
        .collect();
    let position = |entity: &str| order.iter().rposition(|kind| *kind == entity).unwrap();
    assert!(position("role") < position("category"));
    assert!(position("category") < position("item"));

    // After the download, each change reaches each till as what that till may see.
    let mut cursors = [
        first_cursor(f, &s.first).await,
        first_cursor(f, &s.second).await,
    ];
    let write = |number: u32, body: Value| {
        let path = item_path(number);
        let owner = &s.owner;
        async move { ok(&f.put(&path, owner, &replace_of(&body)).await).clone() }
    };
    // The coffee is turned on in the first outlet and off in the second.
    coffee["unavailableOutletIds"] = json!([id(2)]);
    write(204, coffee.clone()).await;
    let seen = since(&s, &mut cursors).await;
    assert_eq!(
        seen.first
            .iter()
            .map(|c| (c["entity"].as_str().unwrap(), c["action"].as_str().unwrap()))
            .collect::<Vec<_>>(),
        [("item", "upsert")]
    );
    assert_eq!(seen.first[0]["item"]["name"], "Coffee");
    assert_eq!(seen.second[0]["action"], "delete");
    assert_eq!(seen.second[0]["item"], Value::Null);
    assert_eq!(seen.second[0]["id"], id(204));

    // An item that one outlet turns off is a delete there and an upsert in the other.
    tea["unavailableOutletIds"] = json!([id(1)]);
    tea["price"] = json!(9000);
    write(201, tea.clone()).await;
    let seen = since(&s, &mut cursors).await;
    assert_eq!(seen.first.len(), 1);
    assert_eq!(seen.first[0]["action"], "delete");
    assert_eq!(seen.first[0]["item"], Value::Null);
    assert_eq!(seen.second.len(), 1);
    assert_eq!(seen.second[0]["action"], "upsert");
    assert_eq!(seen.second[0]["item"]["price"], 9000);
    assert_eq!(ids_of(&download(f, &s.first).await, "item"), set(&[204]));

    // Archived is a delete in both, and a reactivated item returns where it is not turned off.
    tea["isActive"] = json!(false);
    write(201, tea.clone()).await;
    let seen = since(&s, &mut cursors).await;
    assert_eq!(seen.first[0]["action"], "delete");
    assert_eq!(seen.second[0]["action"], "delete");
    tea["isActive"] = json!(true);
    write(201, tea.clone()).await;
    let seen = since(&s, &mut cursors).await;
    assert_eq!(seen.first[0]["action"], "delete");
    assert_eq!(seen.second[0]["action"], "upsert");

    // An ingredient is a delete, and an item that was made one comes back when it is not.
    tea["isIngredient"] = json!(true);
    write(201, tea.clone()).await;
    let seen = since(&s, &mut cursors).await;
    assert_eq!(seen.second[0]["action"], "delete");
    assert_eq!(ids_of(&download(f, &s.second).await, "item"), set(&[]));
    tea["isIngredient"] = json!(false);
    write(201, tea.clone()).await;
    let seen = since(&s, &mut cursors).await;
    assert_eq!(seen.second[0]["action"], "upsert");
    assert_eq!(ids_of(&download(f, &s.second).await, "item"), set(&[201]));

    // A category is pulled, renamed and archived like any record, and the other outlet sees the same.
    let renamed = json!({"name": "Beverages", "sortOrder": 3, "isActive": true});
    ok(&f.put(&category_path(101), &s.owner, &renamed).await);
    let seen = since(&s, &mut cursors).await;
    for changes in [&seen.first, &seen.second] {
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0]["category"]["name"], "Beverages");
    }
    let food_on = json!({"name": "Food", "sortOrder": 1, "isActive": true});
    ok(&f.put(&category_path(102), &s.owner, &food_on).await);
    let seen = since(&s, &mut cursors).await;
    assert_eq!(seen.first[0]["id"], id(102));
    assert_eq!(seen.first[0]["action"], "upsert");
    let food_off = json!({"name": "Food", "sortOrder": 1, "isActive": false});
    ok(&f.put(&category_path(102), &s.owner, &food_off).await);
    let seen = since(&s, &mut cursors).await;
    assert_eq!(seen.first[0]["action"], "delete");
    assert_eq!(seen.first[0]["category"], Value::Null);
}

// A snapshot filters what a till may not hold before it takes a page, so an ingredient, an archived
// item or an item turned off at the outlet between two items never makes a short or an empty page.
#[tokio::test]
async fn a_full_download_in_small_pages_skips_what_the_till_may_not_hold_without_gaps() {
    let s = shop().await;
    let f = &s.f;
    for number in 201..=209 {
        let mut body = item(number, &format!("Item {number}"));
        match number {
            202 | 206 => {
                body["isIngredient"] = json!(true);
                body["price"] = Value::Null;
            }
            203 => body["isActive"] = json!(false),
            204 | 208 => body["unavailableOutletIds"] = json!([id(1)]),
            _ => {}
        }
        created(&f.post(ITEMS, &s.owner, &body).await);
    }
    let total = download(f, &s.first).await.len();

    let mut items = Vec::new();
    let mut cursor: Option<String> = None;
    let mut pages = 0;
    loop {
        let reply = f.pull(&s.first, cursor.as_deref(), 2).await;
        let result = ok(&reply);
        let changes = result["changes"].as_array().unwrap();
        let more = result["hasMore"] == true;
        assert_eq!(changes.len() == 2, more, "page {pages}");
        items.extend(
            changes
                .iter()
                .filter(|change| change["entity"] == "item")
                .map(|change| change["id"].as_str().unwrap().to_owned()),
        );
        cursor = Some(result["nextCursor"].as_str().unwrap().to_owned());
        pages += 1;
        if !more {
            break;
        }
    }
    let expected: Vec<String> = [201, 205, 207, 209].into_iter().map(id).collect();
    assert_eq!(items, expected);
    assert_eq!(pages, total.div_ceil(2));
}

#[tokio::test]
async fn a_modifier_write_stamps_the_group_and_the_options_that_a_till_holds() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 1, "Kedai 1").await;
    created(&f.post(ITEMS, &owner, &ingredient(301, "Sugar")).await);
    let mut log = Log::of(&mut f).await;
    let path = group_path(401);
    let delta = json!({"ingredientId": id(301), "quantity": "1.5"});

    // A group that is on is stamped first and its options after it, in their order.
    let body = json!({
        "id": id(401), "name": "Size", "minChoices": 1, "maxChoices": 1, "isActive": true,
        "options": [option("Large", 3000, vec![delta.clone()]), option("Small", 3000, vec![])],
    });
    let made = created(&f.post(GROUPS, &owner, &body).await).clone();
    let small = made["options"][1]["id"].as_str().unwrap().to_owned();
    let stamped = log.next(&mut f).await;
    assert_eq!(stamped.len(), 3, "{stamped:?}");
    assert_eq!(stamped[0], "modifier_group 401 nil upsert");
    assert!(stamped[1].starts_with("modifier ") && stamped[1].ends_with(" nil upsert"));

    let replace = |made: &Value| {
        let mut body = made.clone();
        for key in ["id", "createdAt", "updatedAt"] {
            body.as_object_mut().unwrap().remove(key);
        }
        body
    };

    // A change of one option stamps that option and not the group.
    let mut next = replace(&made);
    next["options"][1]["priceDelta"] = json!(1000);
    let after = ok(&f.put(&path, &owner, &next).await).clone();
    let stamped = log.next(&mut f).await;
    assert_eq!(stamped.len(), 1, "{stamped:?}");
    assert!(stamped[0].starts_with("modifier ") && stamped[0].ends_with(" nil upsert"));

    // A body that changes nothing stamps nothing.
    ok(&f.put(&path, &owner, &replace(&after)).await);
    assert!(log.next(&mut f).await.is_empty());

    // Another order is a change of the options that moved, and a change of the group name stamps
    // the group.
    let mut moved = replace(&after);
    moved["options"] = json!([after["options"][1], after["options"][0]]);
    moved["name"] = json!("Cup size");
    let after = ok(&f.put(&path, &owner, &moved).await).clone();
    let stamped = log.next(&mut f).await;
    assert_eq!(stamped.len(), 3, "{stamped:?}");
    assert_eq!(stamped[0], "modifier_group 401 nil upsert");
    assert_eq!(after["options"][0]["id"], small);

    // An option that the body leaves out is archived, so a till is told to drop it.
    let mut fewer = replace(&after);
    fewer["options"] = json!([after["options"][0]]);
    ok(&f.put(&path, &owner, &fewer).await);
    let stamped = log.next(&mut f).await;
    assert_eq!(stamped.len(), 1, "{stamped:?}");
    assert!(stamped[0].ends_with(" nil delete"));
    assert!(stamped[0].starts_with("modifier "));

    // Archiving the group deletes it and each option that was on, and a write to an archived group
    // stamps nothing.
    let current = ok(&f.get(&path, &owner).await).clone();
    let mut off = replace(&current);
    off["isActive"] = json!(false);
    let archived = ok(&f.put(&path, &owner, &off).await).clone();
    let stamped = log.next(&mut f).await;
    assert_eq!(stamped.len(), 2, "{stamped:?}");
    assert_eq!(stamped[0], "modifier_group 401 nil delete");
    assert!(stamped[1].starts_with("modifier ") && stamped[1].ends_with(" nil delete"));
    let mut renamed = replace(&archived);
    renamed["name"] = json!("Old");
    ok(&f.put(&path, &owner, &renamed).await);
    assert!(log.next(&mut f).await.is_empty());

    // Turning it on again brings the group and the options that are on back.
    let mut on = replace(&archived);
    on["isActive"] = json!(true);
    ok(&f.put(&path, &owner, &on).await);
    let stamped = log.next(&mut f).await;
    assert_eq!(stamped[0], "modifier_group 401 nil upsert");
    assert_eq!(stamped.len(), 2, "{stamped:?}");
}

#[tokio::test]
async fn a_new_recipe_version_stamps_the_item_that_is_on_sale_and_a_till_pulls_the_modifiers() {
    let s = shop().await;
    let f = &s.f;
    created(&f.post(ITEMS, &s.owner, &ingredient(301, "Sugar")).await);
    let mut tea = item(201, "Tea");
    tea["modifierGroupIds"] = json!([id(401)]);
    let delta = json!({"ingredientId": id(301), "quantity": "-0.25"});
    let body = json!({
        "id": id(401), "name": "Size", "minChoices": 0, "maxChoices": 2, "isActive": true,
        "options": [option("Large", 3000, vec![delta.clone()]), option("Small", 3000, vec![])],
    });
    created(&f.post(GROUPS, &s.owner, &body).await);
    created(&f.post(ITEMS, &s.owner, &tea).await);
    let version = json!({"id": id(501), "lines": [{"ingredientId": id(301), "quantity": "20"}]});
    let recipes = recipes_path(201);
    created(&f.post(&recipes, &s.owner, &version).await);

    // The group, its options and the item come in snapshot order, and the item names both.
    let first = download(f, &s.first).await;
    let order: Vec<&str> = first
        .iter()
        .map(|change| change["entity"].as_str().unwrap())
        .collect();
    let position = |entity: &str| order.iter().rposition(|kind| *kind == entity).unwrap();
    assert!(position("item") < position("modifier_group"));
    assert!(position("modifier_group") < position("modifier"));
    let group = of_entity(&first, "modifier_group")[0];
    assert_eq!(
        group["modifierGroup"],
        json!({"id": id(401), "name": "Size", "minChoices": 0, "maxChoices": 2, "isActive": true})
    );
    assert_eq!(group["item"], Value::Null);
    let modifiers = of_entity(&first, "modifier");
    assert_eq!(modifiers.len(), 2);
    assert_eq!(modifiers[0]["modifier"]["name"], "Large");
    assert_eq!(modifiers[0]["modifier"]["modifierGroupId"], id(401));
    assert_eq!(modifiers[0]["modifier"]["position"], 0);
    assert_eq!(modifiers[0]["modifier"]["priceDelta"], 3000);
    assert_eq!(modifiers[0]["modifier"]["ingredientDeltas"], json!([delta]));
    assert_eq!(modifiers[1]["modifier"]["position"], 1);
    assert_eq!(modifiers[1]["modifier"]["ingredientDeltas"], json!([]));
    let body = &of_entity(&first, "item")[0]["item"];
    assert_eq!(body["modifierGroupIds"], json!([id(401)]));
    assert_eq!(body["currentRecipeVersionId"], id(501));

    // A new version tells the till the item again, and an archived or ingredient item nothing.
    let mut cursors = [
        first_cursor(f, &s.first).await,
        first_cursor(f, &s.second).await,
    ];
    let next = json!({"id": id(502), "lines": []});
    created(&f.post(&recipes, &s.owner, &next).await);
    let seen = since(&s, &mut cursors).await;
    assert_eq!(seen.first.len(), 1);
    assert_eq!(seen.first[0]["entity"], "item");
    assert_eq!(seen.first[0]["item"]["currentRecipeVersionId"], id(502));
    assert_eq!(seen.second.len(), 1);

    let sugar_recipes = recipes_path(301);
    let empty = json!({"id": id(503), "lines": []});
    created(&f.post(&sugar_recipes, &s.owner, &empty).await);
    let seen = since(&s, &mut cursors).await;
    assert!(seen.first.is_empty() && seen.second.is_empty());

    // An archived group leaves the till with its options, and the item still lists it.
    let current = ok(&f.get(&group_path(401), &s.owner).await).clone();
    let mut off = current.clone();
    for key in ["id", "createdAt", "updatedAt"] {
        off.as_object_mut().unwrap().remove(key);
    }
    off["isActive"] = json!(false);
    ok(&f.put(&group_path(401), &s.owner, &off).await);
    let seen = since(&s, &mut cursors).await;
    let kinds: Vec<(&str, &str)> = seen
        .first
        .iter()
        .map(|c| (c["entity"].as_str().unwrap(), c["action"].as_str().unwrap()))
        .collect();
    assert_eq!(
        kinds,
        [
            ("modifier_group", "delete"),
            ("modifier", "delete"),
            ("modifier", "delete")
        ]
    );
    let after = download(f, &s.first).await;
    assert!(of_entity(&after, "modifier_group").is_empty());
    assert!(of_entity(&after, "modifier").is_empty());
    assert_eq!(
        of_entity(&after, "item")[0]["item"]["modifierGroupIds"],
        json!([id(401)])
    );
}

async fn desktop_pull(s: &Shop, cursor: Option<&str>, limit: i64) -> Value {
    let body = s.first.body(cursor, limit);
    let reply =
        s.f.pull_with(&s.first.access, Some("cashier-desktop"), &body)
            .await;
    ok(&reply).clone()
}

// The records a desktop holds after it applied every page from `cursor` on, by entity and id.
async fn desktop_sync(
    s: &Shop,
    held: &mut BTreeMap<(String, String), Value>,
    cursor: &mut Option<String>,
    limit: i64,
) {
    loop {
        let result = desktop_pull(s, cursor.as_deref(), limit).await;
        if result["reset"] == true {
            held.clear();
        }
        for change in result["changes"].as_array().unwrap() {
            let entity = change["entity"].as_str().unwrap().to_owned();
            let key = (entity.clone(), change["id"].as_str().unwrap().to_owned());
            let field = match entity.as_str() {
                "staff_profile" => "staffProfile",
                "modifier_group" => "modifierGroup",
                "cash_refund" => "cashRefund",
                "sale_refund" => "saleRefund",
                other => other,
            };
            if change["action"] == "delete" {
                assert_eq!(change.get(field).unwrap_or(&Value::Null), &Value::Null);
                held.remove(&key);
            } else {
                held.insert(key, change[field].clone());
            }
        }
        *cursor = Some(result["nextCursor"].as_str().unwrap().to_owned());
        if result["hasMore"] == false {
            return;
        }
    }
}

#[tokio::test]
async fn a_desktop_pulls_costs_recipes_and_ingredients_and_an_android_till_does_not() {
    let s = shop().await;
    let f = &s.f;
    let mut sugar = ingredient(301, "Sugar");
    sugar["unit"] = json!("gram");
    sugar["isStocked"] = json!(true);
    sugar["costAmount"] = json!("14.5");
    created(&f.post(ITEMS, &s.owner, &sugar).await);
    let water = ingredient(302, "Water");
    created(&f.post(ITEMS, &s.owner, &water).await);
    let mut off = ingredient(303, "Old syrup");
    off["isActive"] = json!(false);
    created(&f.post(ITEMS, &s.owner, &off).await);
    let mut tea = item(201, "Tea");
    tea["costAmount"] = json!("2800");
    created(&f.post(ITEMS, &s.owner, &tea).await);
    created(&f.post(ITEMS, &s.owner, &item(202, "Coffee")).await);
    let lines = json!([
        {"ingredientId": id(301), "quantity": "20"},
        {"ingredientId": id(302), "quantity": "0.25"},
    ]);
    let version = json!({"id": id(501), "lines": lines.clone()});
    created(&f.post(&recipes_path(201), &s.owner, &version).await);

    let (mut held, mut cursor) = (BTreeMap::new(), None);
    desktop_sync(&s, &mut held, &mut cursor, 500).await;
    let key = |entity: &str, number: u32| (entity.to_owned(), id(number));
    assert_eq!(held[&key("item", 201)]["costAmount"], "2800");
    assert_eq!(held[&key("item", 201)]["recipeLines"], lines);
    assert_eq!(held[&key("item", 202)]["costAmount"], Value::Null);
    assert_eq!(held[&key("item", 202)]["recipeLines"], json!([]));
    assert!(held[&key("item", 202)].get("costAmount").is_some());
    assert_eq!(
        held[&key("ingredient", 301)],
        json!({
            "id": id(301), "name": "Sugar", "unit": "gram", "isStocked": true,
            "costAmount": "14.5",
        })
    );
    assert_eq!(held[&key("ingredient", 302)]["costAmount"], Value::Null);
    assert!(!held.contains_key(&key("ingredient", 303)));
    // Pages of one record give the same download.
    let (mut paged, mut paged_cursor) = (BTreeMap::new(), None);
    desktop_sync(&s, &mut paged, &mut paged_cursor, 1).await;
    assert_eq!(paged, held);

    // Android gets no ingredient and neither field, not even as null.
    for change in download(f, &s.first).await {
        assert_ne!(change["entity"], "ingredient");
        assert!(change.get("ingredient").is_none(), "{change}");
        if change["entity"] == "item" {
            assert!(change["item"].get("costAmount").is_none(), "{change}");
            assert!(change["item"].get("recipeLines").is_none(), "{change}");
        }
    }

    // A cost of an item and every change of an ingredient reach the desktop, and Android is told
    // of the item only.
    let android = first_cursor(f, &s.first).await;
    tea["costAmount"] = json!("3000");
    ok(&f.put(&item_path(201), &s.owner, &replace_of(&tea)).await);
    sugar["costAmount"] = json!("15");
    sugar["name"] = json!("Brown sugar");
    sugar["unit"] = json!("g");
    ok(&f.put(&item_path(301), &s.owner, &replace_of(&sugar)).await);
    let mut water_off = water.clone();
    water_off["isActive"] = json!(false);
    ok(&f
        .put(&item_path(302), &s.owner, &replace_of(&water_off))
        .await);
    desktop_sync(&s, &mut held, &mut cursor, 500).await;
    assert_eq!(held[&key("item", 201)]["costAmount"], "3000");
    assert_eq!(held[&key("ingredient", 301)]["costAmount"], "15");
    assert_eq!(held[&key("ingredient", 301)]["name"], "Brown sugar");
    assert_eq!(held[&key("ingredient", 301)]["unit"], "g");
    assert!(!held.contains_key(&key("ingredient", 302)));
    let (changes, _) = outlet_changes(f, &s.first, &android).await;
    assert_eq!(ids_of(&changes, "item"), set(&[201]));
    assert_eq!(changes.len(), 1, "{changes:?}");

    // An item made an ingredient and back changes what it is on the desktop.
    let mut coffee = ingredient(202, "Coffee");
    ok(&f.put(&item_path(202), &s.owner, &replace_of(&coffee)).await);
    desktop_sync(&s, &mut held, &mut cursor, 1).await;
    assert!(!held.contains_key(&key("item", 202)));
    assert_eq!(held[&key("ingredient", 202)]["name"], "Coffee");
    coffee = item(202, "Coffee");
    ok(&f.put(&item_path(202), &s.owner, &replace_of(&coffee)).await);
    desktop_sync(&s, &mut held, &mut cursor, 1).await;
    assert!(!held.contains_key(&key("ingredient", 202)));
    assert!(held.contains_key(&key("item", 202)));

    // The changes after the download give what a new download gives.
    let (mut fresh, mut fresh_cursor) = (BTreeMap::new(), None);
    desktop_sync(&s, &mut fresh, &mut fresh_cursor, 500).await;
    assert_eq!(held, fresh);
}

#[tokio::test]
async fn a_cursor_of_one_cashier_app_starts_a_download_for_the_other() {
    let s = shop().await;
    let android = first_cursor(&s.f, &s.first).await;
    assert_eq!(desktop_pull(&s, Some(&android), 500).await["reset"], true);
    let desktop = desktop_pull(&s, None, 500).await;
    let desktop = desktop["nextCursor"].as_str().unwrap();
    assert_eq!(desktop_pull(&s, Some(desktop), 500).await["reset"], false);
    let result = s.f.pull(&s.first, Some(desktop), 500).await;
    assert_eq!(ok(&result)["reset"], true);
}
