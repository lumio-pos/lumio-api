// The products that a person changes on a till (`docs/contract/catalogue.md`, "Operations"): what
// the audit log says about it, who may write what applies in every outlet, and what a person reads
// there. What a till needs to act for a person at all is in `till_staff.rs`.

use axum::http::Method;
use serde_json::{Value, json};

use crate::{
    common::{
        denied,
        device::KEY_A,
        fixture::{
            CATEGORIES, GROUPS, ITEMS, category_path, created, group_path, id, item, item_path, ok,
            option, recipes_path, replace_of,
        },
        out_of_scope, run,
    },
    till_staff::{Call, Shop, done, shop},
};

const MANAGER: u32 = 42;
const MANAGER_EMAIL: &str = "dewi@warungsiti.example";
const TABLES: [&str; 6] = [
    "category",
    "item",
    "modifier_group",
    "modifier_option",
    "recipe_version",
    "audit_event",
];

fn post(path: String, body: Value, action: &'static str) -> Call {
    Call {
        method: Method::POST,
        path,
        body: Some(body),
        action: Some(action),
    }
}

fn put(path: String, body: Value, action: &'static str) -> Call {
    Call {
        method: Method::PUT,
        ..post(path, body, action)
    }
}

// Every write that a till makes in the catalogue, in an order in which each one finds the records
// that it needs. They make the category, the item, the group with its option and the recipe version
// with the ids `first` to `first + 4`.
fn writes(first: u32) -> Vec<Call> {
    let category = json!({
        "id": id(first), "name": format!("Drinks {first}"), "sortOrder": 1, "isActive": true,
    });
    let mut tea = item(first + 1, "Tea");
    tea["categoryId"] = json!(id(first));
    let mut large = option("Large", 3000, vec![]);
    large["id"] = json!(id(first + 3));
    let size = json!({
        "id": id(first + 2), "name": "Size", "minChoices": 1, "maxChoices": 1, "isActive": true,
        "options": [large],
    });
    let recipe = json!({"id": id(first + 4), "lines": []});
    let renamed = |body: &Value, name: &str| {
        let mut body = replace_of(body);
        body["name"] = json!(name);
        body
    };
    let hot = renamed(&category, &format!("Hot drinks {first}"));
    let iced = renamed(&tea, "Iced tea");
    let cup = renamed(&size, "Cup size");
    vec![
        post(CATEGORIES.to_owned(), category, "category.create"),
        put(category_path(first), hot, "category.update"),
        post(ITEMS.to_owned(), tea, "item.create"),
        put(item_path(first + 1), iced, "item.update"),
        post(GROUPS.to_owned(), size, "modifier_group.create"),
        put(group_path(first + 2), cup, "modifier_group.update"),
        post(recipes_path(first + 1), recipe, "recipe_version.create"),
    ]
}

// Every read of the catalogue that a till makes, of the records of `writes`.
fn reads(first: u32) -> [String; 5] {
    [
        CATEGORIES.to_owned(),
        ITEMS.to_owned(),
        item_path(first + 1),
        GROUPS.to_owned(),
        group_path(first + 2),
    ]
}

// The statement that gives the permission to the Manager role (`append`) or takes it (`remove`).
fn manager_role(change: &str, permission: &str) -> String {
    format!(
        "update role set permissions = array_{change}(permissions, '{permission}')
         where name = 'Manager'"
    )
}

impl Shop {
    // The records of `writes`, made in the back office.
    async fn made_by_owner(&self, first: u32) {
        for call in writes(first) {
            let (method, body) = (call.method.clone(), call.body.as_ref());
            let reply = self.f.call(method, &call.path, &self.owner, body).await;
            assert!(done(&reply), "{} {}", call.path, reply.body);
        }
    }

    // How many rows each table of `TABLES` has.
    async fn rows(&mut self) -> Vec<i64> {
        let mut rows = Vec::new();
        for table in TABLES {
            rows.push(self.f.count(table).await);
        }
        rows
    }
}

#[tokio::test]
async fn a_manager_changes_products_on_a_till_and_every_record_names_the_person_and_the_till() {
    let mut s = shop().await;
    let manager = s.profile(MANAGER, "Manager", &[]).await;
    let proof = s.till.acts_for(&manager, &KEY_A);
    let by_both = (json!(manager), json!(s.till.device.device));
    for call in writes(500) {
        let reply = s.by_till(&call, Some(&proof)).await;
        assert!(done(&reply), "{} {}", call.path, reply.body);
        let action = call.action.unwrap();
        assert_eq!(s.actors(action).await, by_both, "{action}");
    }

    // The back office has the same products.
    let tea = s.f.get(&item_path(501), &s.owner).await;
    assert_eq!(ok(&tea)["name"], "Iced tea");
    assert_eq!(ok(&tea)["currentRecipeVersionId"], id(504));
    let size = s.f.get(&group_path(502), &s.owner).await;
    assert_eq!(ok(&size)["name"], "Cup size");
    assert_eq!(ok(&size)["options"][0]["id"], id(503));

    // A till that got no answer sends a call again, and nothing is made or recorded twice.
    let rows = s.rows().await;
    for call in writes(500) {
        ok(&s.by_till(&call, Some(&proof)).await);
    }
    assert_eq!(s.rows().await, rows);
}

#[tokio::test]
async fn a_person_on_a_till_reads_products_as_a_user_who_works_only_in_its_outlet() {
    let mut s = shop().await;
    s.made_by_owner(500).await;
    let mut old = item(102, "Old");
    old["isActive"] = json!(false);
    old["costAmount"] = json!("5000");
    old["unavailableOutletIds"] = json!([id(1), id(2)]);
    created(&s.f.post(ITEMS, &s.owner, &old).await);

    let user =
        s.f.add_staff(MANAGER_EMAIL, "Manager", &[id(1).as_str()])
            .await;
    let of_outlet = s.profile(MANAGER, "Manager", &[1]).await;
    let of_all = s.profile(43, "Manager", &[]).await;
    for cost in [json!("5000"), Value::Null] {
        for path in reads(500) {
            let by_user = s.f.get(&path, &user).await;
            ok(&by_user);
            for staff in [&of_outlet, &of_all] {
                let proof = s.till.acts_for(staff, &KEY_A);
                let by_till = s.read_by_till(&path, Some(&proof)).await;
                assert_eq!(by_till.body, by_user.body, "{path}");
            }
        }
        let proof = s.till.acts_for(&of_outlet, &KEY_A);
        let read = s.read_by_till(&item_path(102), Some(&proof)).await;
        assert_eq!(ok(&read)["costAmount"], cost);
        assert_eq!(ok(&read)["unavailableOutletIds"], json!([id(1), id(2)]));
        s.f.take_from_managers("costs.view").await;
    }
}

#[tokio::test]
async fn only_a_person_of_all_outlets_with_the_permission_writes_what_applies_in_every_outlet() {
    let mut s = shop().await;
    s.made_by_owner(500).await;
    // Both outlets by name are not all outlets: a third one would not be among them.
    let of_outlet = s.profile(MANAGER, "Manager", &[1]).await;
    let of_both = s.profile(43, "Manager", &[1, 2]).await;
    let cashier = s.profile(44, "Cashier", &[]).await;
    let rows = s.rows().await;
    for call in writes(500).iter().chain(&writes(600)) {
        for staff in [&of_outlet, &of_both] {
            let proof = s.till.acts_for(staff, &KEY_A);
            out_of_scope(&s.by_till(call, Some(&proof)).await);
        }
        let proof = s.till.acts_for(&cashier, &KEY_A);
        denied(&s.by_till(call, Some(&proof)).await);
    }
    assert_eq!(s.rows().await, rows);
    assert_eq!(
        ok(&s.f.get(&item_path(501), &s.owner).await)["name"],
        "Iced tea"
    );

    let proof = s.till.acts_for(&cashier, &KEY_A);
    for path in reads(500) {
        denied(&s.read_by_till(&path, Some(&proof)).await);
    }
}

#[tokio::test]
async fn a_person_who_may_no_longer_change_products_when_the_body_is_there_writes_nothing() {
    let mut s = shop().await;
    let manager = s.profile(MANAGER, "Manager", &[]).await;
    let proof = s.till.acts_for(&manager, &KEY_A);
    let mut other = s.f.db.connect("postgres").await;
    let to_one_outlet = format!(
        "insert into staff_outlet (tenant_id, staff_id, outlet_id)
             select tenant_id, id, '{}' from staff where id = '{manager}';
         update staff set has_all_outlets = false where id = '{manager}'",
        id(1)
    );
    let to_all = format!(
        "update staff set has_all_outlets = true where id = '{manager}';
         delete from staff_outlet where staff_id = '{manager}'"
    );

    for call in writes(500) {
        let rows = s.rows().await;
        let moved = run(&mut other, &to_one_outlet);
        out_of_scope(&s.by_till_during(&call, &proof, moved).await);
        run(&mut other, &to_all).await;

        let needed = match call.action {
            Some("recipe_version.create") => "recipes.manage",
            _ => "catalogue.manage",
        };
        let take = manager_role("remove", needed);
        let taken = run(&mut other, &take);
        denied(&s.by_till_during(&call, &proof, taken).await);
        run(&mut other, &manager_role("append", needed)).await;
        assert_eq!(s.rows().await, rows);

        // The slow body alone refuses nothing, and it makes the record of the next call.
        let reply = s.by_till_during(&call, &proof, async {}).await;
        assert!(done(&reply), "{} {}", call.path, reply.body);
    }
}

#[tokio::test]
async fn a_person_on_a_till_types_and_sees_a_cost_only_with_the_permission() {
    let mut s = shop().await;
    s.made_by_owner(500).await;
    let manager = s.profile(MANAGER, "Manager", &[]).await;
    let proof = s.till.acts_for(&manager, &KEY_A);
    let make = |cost: Value| {
        let mut body = item(601, "Bread");
        body["costAmount"] = cost;
        post(ITEMS.to_owned(), body, "item.create")
    };
    let change = |cost: Value| {
        let mut body = replace_of(&item(501, "Iced tea"));
        body["costAmount"] = cost;
        put(item_path(501), body, "item.update")
    };
    let typed = s.by_till(&change(json!("5000")), Some(&proof)).await;
    assert_eq!(ok(&typed)["costAmount"], "5000");

    // The permission is taken while the body arrives, and is gone for the next call.
    let mut other = s.f.db.connect("postgres").await;
    let take = manager_role("remove", "costs.view");
    for call in [make(json!("6000")), change(json!("6000"))] {
        let taken = run(&mut other, &take);
        denied(&s.by_till_during(&call, &proof, taken).await);
        denied(&s.by_till(&call, Some(&proof)).await);
        run(&mut other, &manager_role("append", "costs.view")).await;
    }

    // Without it no cost is shown, and a replace keeps the one that is there.
    s.f.take_from_managers("costs.view").await;
    let changed = s.by_till(&change(Value::Null), Some(&proof)).await;
    assert_eq!(ok(&changed)["costAmount"], Value::Null);
    let bread = s.by_till(&make(Value::Null), Some(&proof)).await;
    assert_eq!(created(&bread)["costAmount"], Value::Null);
    let read = s.f.get(&item_path(501), &s.owner).await;
    assert_eq!(ok(&read)["costAmount"], "5000");
}
