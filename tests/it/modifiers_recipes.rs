// The modifier groups of a tenant and the recipe versions of its items: what a manager makes,
// reads and replaces, the rules of the quantities, and who may do it.

use axum::http::StatusCode;
use serde_json::{Value, json};

use crate::common::{
    self, EMAIL, Reply, assert_error, bad_body, denied,
    fixture::{
        Fixture, GROUPS, ITEMS, column, commit_once_waiting, created, group_path, id, ingredient,
        item, item_path, ok, option, recipes_path, replace_of,
    },
    id_conflict, out_of_scope, sign_up,
};

const MANAGER_EMAIL: &str = "dewi@warungsiti.example";
const CASHIER_EMAIL: &str = "agus@warungsiti.example";
const OTHER_EMAIL: &str = "budi@kopibudi.example";

fn delta(ingredient: u32, quantity: &str) -> Value {
    json!({"ingredientId": id(ingredient), "quantity": quantity})
}

fn group(number: u32, name: &str, options: Vec<Value>) -> Value {
    json!({
        "id": id(number), "name": name, "minChoices": 1, "maxChoices": 1, "isActive": true,
        "options": options,
    })
}

// An option with the id that the client made.
fn option_with_id(number: u32, name: &str, price_delta: i64) -> Value {
    let mut body = option(name, price_delta, vec![]);
    body["id"] = json!(id(number));
    body
}

// The body of a replace of a group as it was read back.
fn replace_group(read: &Value) -> Value {
    let mut body = read.clone();
    let fields = body.as_object_mut().unwrap();
    for key in ["id", "createdAt", "updatedAt"] {
        fields.remove(key);
    }
    body
}

async fn shop() -> (Fixture, common::SignedIn) {
    let f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 1, "Kedai 1").await;
    f.add_outlet(&owner, 2, "Kedai 2").await;
    created(&f.post(ITEMS, &owner, &ingredient(301, "Sugar")).await);
    created(&f.post(ITEMS, &owner, &ingredient(302, "Milk")).await);
    created(&f.post(ITEMS, &owner, &item(201, "Tea")).await);
    (f, owner)
}

fn option_ids(read: &Value) -> Vec<String> {
    column(&read["options"], "id")
        .into_iter()
        .map(str::to_owned)
        .collect()
}

#[tokio::test]
async fn a_modifier_group_is_made_read_replaced_and_listed_with_all_its_options() {
    let (mut f, owner) = shop().await;
    let body = group(
        401,
        "Size",
        vec![
            option("Large", 3000, vec![delta(302, "-0.25"), delta(301, "1.5")]),
            option("Small", 0, vec![]),
        ],
    );
    let made = created(&f.post(GROUPS, &owner, &body).await).clone();
    assert_eq!(made["id"], id(401));
    assert_eq!(made["createdAt"], made["updatedAt"]);
    assert_eq!(column(&made["options"], "name"), ["Large", "Small"]);
    // The amounts are in ascending order of ingredient, and written without a trailing zero.
    assert_eq!(
        made["options"][0]["ingredientDeltas"],
        json!([delta(301, "1.5"), delta(302, "-0.25")])
    );
    assert_eq!(made["options"][1]["ingredientDeltas"], json!([]));
    assert_eq!(ok(&f.get(&group_path(401), &owner).await), &made);
    let (before, after) = f.audit_values("modifier_group.create").await;
    assert_eq!(before, None);
    assert_eq!(after.unwrap()["name"], "Size");

    // The same values answer 200 and write nothing, other values on the same id answer 409.
    let audits = f.audit_entries("modifier_group.create").await;
    let repeat = f.post(GROUPS, &owner, &body).await;
    assert_eq!(repeat.status, StatusCode::OK, "{}", repeat.body);
    assert_eq!(repeat.body["result"], made);
    assert_eq!(f.count("modifier_option").await, 2);
    assert_eq!(f.audit_entries("modifier_group.create").await, audits);
    let mut other = body.clone();
    other["name"] = json!("Sizes");
    assert_error(
        &f.post(GROUPS, &owner, &other).await,
        StatusCode::CONFLICT,
        "E-100009",
        "_root",
    );

    // A replace keeps the options it names by id, makes the ones without an id and archives the
    // ones it leaves out, so the list keeps every option in order.
    let large = made["options"][0]["id"].as_str().unwrap().to_owned();
    let small = made["options"][1]["id"].as_str().unwrap().to_owned();
    let mut next = replace_group(&made);
    next["name"] = json!("Cup size");
    next["maxChoices"] = json!(2);
    next["options"] = json!([
        {"id": large, "name": "Large", "priceDelta": 4000, "isActive": true,
         "ingredientDeltas": [delta(301, "2")]},
        option("Jumbo", 6000, vec![]),
    ]);
    let replaced = ok(&f.put(&group_path(401), &owner, &next).await).clone();
    assert_eq!(replaced["name"], "Cup size");
    assert_eq!(replaced["createdAt"], made["createdAt"]);
    assert_ne!(replaced["updatedAt"], made["updatedAt"]);
    assert_eq!(
        column(&replaced["options"], "name"),
        ["Large", "Jumbo", "Small"]
    );
    let ids = option_ids(&replaced);
    assert_eq!(
        (ids[0].as_str(), ids[2].as_str()),
        (large.as_str(), small.as_str())
    );
    assert_eq!(replaced["options"][0]["priceDelta"], 4000);
    assert_eq!(
        replaced["options"][0]["ingredientDeltas"],
        json!([delta(301, "2")])
    );
    assert_eq!(replaced["options"][2]["isActive"], false);
    assert_eq!(f.count("modifier_option").await, 3);
    let (before, after) = f.audit_values("modifier_group.update").await;
    assert_eq!(before.unwrap()["name"], "Size");
    assert_eq!(after.unwrap()["maxChoices"], 2);

    // The same body again writes nothing and leaves the time of the group as it was.
    let audits = f.audit_entries("modifier_group.update").await;
    let again = ok(&f
        .put(&group_path(401), &owner, &replace_group(&replaced))
        .await)
    .clone();
    assert_eq!(again, replaced);
    assert_eq!(f.audit_entries("modifier_group.update").await, audits);

    // A change of an option alone is audited and does not move the time of the group.
    let mut cheaper = replace_group(&replaced);
    cheaper["options"][1]["priceDelta"] = json!(5000);
    let result = ok(&f.put(&group_path(401), &owner, &cheaper).await).clone();
    assert_eq!(result["updatedAt"], replaced["updatedAt"]);
    assert_eq!(result["options"][1]["priceDelta"], 5000);
    assert_eq!(f.audit_entries("modifier_group.update").await, audits + 1);

    // The list holds every group, filters on `isActive`, and sorts by name.
    created(
        &f.post(
            GROUPS,
            &owner,
            &group(402, "Ice", vec![option("Less", 0, vec![])]),
        )
        .await,
    );
    let all = f.get(GROUPS, &owner).await;
    assert_eq!(column(&all.body["result"], "name"), ["Cup size", "Ice"]);
    assert_eq!(all.body["meta"]["total"], 2);
    let mut off = replace_group(&ok(&f.get(&group_path(402), &owner).await).clone());
    off["isActive"] = json!(false);
    ok(&f.put(&group_path(402), &owner, &off).await);
    let active = f.get(&format!("{GROUPS}?isActive=true"), &owner).await;
    assert_eq!(column(&active.body["result"], "name"), ["Cup size"]);
    let by_name = f.get(&format!("{GROUPS}?sort=-name"), &owner).await;
    assert_eq!(column(&by_name.body["result"], "name"), ["Ice", "Cup size"]);
}

#[tokio::test]
async fn an_option_has_the_id_the_client_made_and_a_repeat_makes_no_second_option() {
    let (mut f, owner) = shop().await;
    let path = group_path(401);
    let (large, small) = (
        option_with_id(411, "Large", 3000),
        option_with_id(412, "Small", 0),
    );
    let create = group(401, "Size", vec![large, small.clone()]);
    let made = created(&f.post(GROUPS, &owner, &create).await).clone();
    assert_eq!(option_ids(&made), [id(411), id(412)]);
    assert_eq!(ok(&f.post(GROUPS, &owner, &create).await), &made);
    // The ids are values of the create, so another one or none is another group.
    for other in [option_with_id(413, "Small", 0), option("Small", 0, vec![])] {
        let mut body = create.clone();
        body["options"][1] = other;
        id_conflict(&f.post(GROUPS, &owner, &body).await);
    }

    // A replace changes the option that the group has, makes the new one and archives the third.
    let mut replace = replace_group(&made);
    replace["options"] = json!([
        option_with_id(411, "Large", 4000),
        option_with_id(413, "Jumbo", 6000),
    ]);
    let replaced = ok(&f.put(&path, &owner, &replace).await).clone();
    assert_eq!(option_ids(&replaced), [id(411), id(413), id(412)]);
    assert_eq!(replaced["options"][0]["priceDelta"], 4000);
    assert_eq!(replaced["options"][2]["isActive"], false);
    let audits = f.count("audit_event").await;
    assert_eq!(ok(&f.put(&path, &owner, &replace).await), &replaced);
    assert_eq!(ok(&f.post(GROUPS, &owner, &create).await), &replaced);
    assert_eq!(f.count("audit_event").await, audits);

    // Somebody else changes the group before the requests are sent again. The create changes
    // nothing. The replace writes its values again and archives the option it does not know.
    let mut between = replace_group(&replaced);
    between["options"] = json!([
        option_with_id(411, "Large", 4000),
        option_with_id(413, "Jumbo", 7000),
        option_with_id(414, "Mini", 0),
        small,
    ]);
    let changed = ok(&f.put(&path, &owner, &between).await).clone();
    assert_eq!(ok(&f.post(GROUPS, &owner, &create).await), &changed);
    let again = ok(&f.put(&path, &owner, &replace).await).clone();
    assert_eq!(option_ids(&again), [id(411), id(413), id(414), id(412)]);
    assert_eq!(again["options"][1], replaced["options"][1]);
    for archived in [2, 3] {
        assert_eq!(again["options"][archived]["isActive"], false);
    }
    assert_eq!(f.count("modifier_option").await, 4);
}

#[tokio::test]
async fn an_option_id_of_another_group_is_refused_and_writes_nothing() {
    let (mut f, owner) = shop().await;
    let size = group(
        401,
        "Size",
        vec![
            option_with_id(411, "Large", 0),
            option_with_id(412, "Small", 0),
        ],
    );
    created(&f.post(GROUPS, &owner, &size).await);
    let ice = group(402, "Ice", vec![option_with_id(421, "Less", 0)]);
    let ice = created(&f.post(GROUPS, &owner, &ice).await).clone();
    // An archived option keeps its id too.
    let mut only_large = replace_of(&size);
    only_large["options"] = json!([option_with_id(411, "Large", 0)]);
    let size = ok(&f.put(&group_path(401), &owner, &only_large).await).clone();

    let audits = f.count("audit_event").await;
    for (taken, name) in [(411, "Large"), (412, "Small")] {
        let options = vec![
            option_with_id(431, "New", 0),
            option_with_id(taken, name, 0),
        ];
        let body = group(403, "Cup", options);
        let refused = |reply: &Reply| {
            assert_error(reply, StatusCode::CONFLICT, "E-100009", "options.1.id");
        };
        refused(&f.post(GROUPS, &owner, &body).await);
        let replace = replace_of(&body);
        refused(&f.put(&group_path(402), &owner, &replace).await);
    }
    let twice = vec![option_with_id(431, "A", 0), option_with_id(431, "B", 0)];
    let twice = group(403, "Cup", twice);
    bad_body(&f.post(GROUPS, &owner, &twice).await, "options.1.id");
    assert_eq!(ok(&f.get(GROUPS, &owner).await), &json!([ice, size]));
    assert_eq!(f.count("modifier_option").await, 3);
    assert_eq!(f.count("audit_event").await, audits);

    // The options of another tenant are other options, also with the same ids.
    sign_up(&f.app, &mut f.inbox, OTHER_EMAIL).await;
    let other = f.sign_in(OTHER_EMAIL).await;
    let same = group(401, "Theirs", vec![option_with_id(411, "Theirs", 0)]);
    let same = created(&f.post(GROUPS, &other, &same).await).clone();
    assert_eq!(option_ids(&same), [id(411)]);
    let mut more = replace_group(&same);
    more["options"] = json!([
        option_with_id(411, "Theirs", 0),
        option_with_id(421, "Too", 0)
    ]);
    let more = ok(&f.put(&group_path(401), &other, &more).await).clone();
    assert_eq!(option_ids(&more), [id(411), id(421)]);
    assert_eq!(ok(&f.get(GROUPS, &owner).await), &json!([ice, size]));
}

#[tokio::test]
async fn an_option_id_is_made_once_by_requests_at_the_same_time() {
    let (mut f, owner) = shop().await;
    let path = group_path(401);
    let large = option_with_id(411, "Large", 0);
    let size = group(401, "Size", vec![large.clone()]);
    created(&f.post(GROUPS, &owner, &size).await);
    let ice = group(402, "Ice", vec![option_with_id(421, "Less", 0)]);
    created(&f.post(GROUPS, &owner, &ice).await);
    let with_new = |number: u32| {
        let mut body = replace_of(&size);
        body["options"] = json!([large, option_with_id(number, "New", 0)]);
        body
    };

    // The same replace two times: the second one finds the option that the first one made.
    let body = with_new(412);
    let lock = "select 1 from modifier_group for update";
    let mut held = f.hold(lock).await;
    let (first, second, ()) = tokio::join!(
        f.put(&path, &owner, &body),
        f.put(&path, &owner, &body),
        commit_once_waiting(&f, &mut held, 2),
    );
    assert_eq!(ok(&first), ok(&second));
    assert_eq!(option_ids(ok(&first)), [id(411), id(412)]);

    // Another group takes the id between the read and the insert.
    let mut held = f
        .hold(&format!(
            "insert into modifier_option
                 (tenant_id, id, group_id, name, price_delta, is_active, position)
             select tenant_id, '{}', id, 'Taken', 0, true, 1 from modifier_group where id = '{}'",
            id(413),
            id(402)
        ))
        .await;
    let body = with_new(413);
    let (reply, ()) = tokio::join!(
        f.put(&path, &owner, &body),
        commit_once_waiting(&f, &mut held, 1),
    );
    assert_error(&reply, StatusCode::CONFLICT, "E-100009", "options.1.id");
    assert_eq!(f.count("modifier_option").await, 4);
}

// The largest valid body of any JSON operation but `pushOperations`: every list and name at its
// most, and the names escaped, which takes 12 bytes for a character.
#[tokio::test]
async fn the_largest_modifier_group_is_stored_and_a_body_over_256_kib_is_refused() {
    let (f, owner) = shop().await;
    for number in 303..321 {
        created(
            &f.post(ITEMS, &owner, &ingredient(number, &format!("I{number}")))
                .await,
        );
    }
    let name = |number: u32| format!("{number:02}{}", "\u{1F600}".repeat(78));
    // The first two have the largest price changes a sale takes.
    let options = (0..50)
        .map(|number| {
            let deltas = (301..321).map(|i| delta(i, "-123456789.123")).collect();
            let price_delta = match number {
                0 => 10_000_000_000_000,
                1 => -10_000_000_000_000,
                _ => 0,
            };
            option(&name(number), price_delta, deltas)
        })
        .collect();
    let largest = group(401, &name(50), options)
        .to_string()
        .replace('\u{1F600}', r"\ud83d\ude00");
    let post = |body: String| {
        let mut request =
            common::post_json_with(GROUPS, Some(&owner.cookie), Some(&owner.csrf), &Value::Null);
        *request.body_mut() = body.into();
        common::send(&f.app, request)
    };

    assert!(largest.len() > 128 * 1024);
    // Padded with spaces, which JSON allows after a value.
    let padded = |length: usize| largest.clone() + &" ".repeat(length - largest.len());
    assert_error(
        &post(padded(256 * 1024 + 1)).await,
        StatusCode::PAYLOAD_TOO_LARGE,
        "E-100006",
        "_root",
    );
    created(&post(padded(256 * 1024)).await);
}

#[tokio::test]
async fn a_group_is_saved_after_one_of_its_ingredients_became_a_product() {
    let (f, owner) = shop().await;
    let body = group(401, "Size", vec![option("Large", 0, vec![delta(301, "1")])]);
    created(&f.post(GROUPS, &owner, &body).await);
    let mut product = replace_of(&item(301, "Sugar"));
    product["isStocked"] = json!(true);
    ok(&f.put(&item_path(301), &owner, &product).await);

    let mut renamed = replace_group(&ok(&f.get(&group_path(401), &owner).await).clone());
    renamed["name"] = json!("Cup size");
    let saved = ok(&f.put(&group_path(401), &owner, &renamed).await).clone();
    assert_eq!(saved["name"], "Cup size");
    assert_eq!(
        saved["options"][0]["ingredientDeltas"],
        json!([delta(301, "1")])
    );

    // A plain item that the group did not hold is still refused.
    renamed["options"][0]["ingredientDeltas"] = json!([delta(301, "1"), delta(201, "1")]);
    assert_error(
        &f.put(&group_path(401), &owner, &renamed).await,
        StatusCode::BAD_REQUEST,
        "E-210007",
        "options.0.ingredientDeltas.1.ingredientId",
    );
}

#[tokio::test]
async fn createmodifiergroup_and_replacemodifiergroup_refuse_what_the_rules_do_not_allow() {
    let (mut f, owner) = shop().await;
    let good = || group(401, "Size", vec![option("Large", 0, vec![delta(301, "1")])]);
    let with = |key: &str, value: Value| {
        let mut body = good();
        body[key] = value;
        body
    };
    let with_delta = |deltas: Vec<Value>| {
        let mut body = good();
        body["options"][0]["ingredientDeltas"] = json!(deltas);
        body
    };

    for (body, field) in [
        (with("name", json!("")), "name"),
        (with("minChoices", json!(-1)), "minChoices"),
        (with("maxChoices", json!(0)), "maxChoices"),
        (with("id", json!("not-an-id")), "id"),
        (
            with(
                "options",
                json!([option("Large", 10_000_000_000_001, vec![])]),
            ),
            "options.0.priceDelta",
        ),
        (
            with(
                "options",
                json!([option("Large", -10_000_000_000_001, vec![])]),
            ),
            "options.0.priceDelta",
        ),
        (
            with_delta(vec![delta(301, "1.2345")]),
            "options.0.ingredientDeltas.0.quantity",
        ),
        (
            with_delta(vec![delta(301, "abc")]),
            "options.0.ingredientDeltas.0.quantity",
        ),
        (
            with_delta(vec![delta(301, "1234567890")]),
            "options.0.ingredientDeltas.0.quantity",
        ),
        (
            with_delta(vec![json!({"ingredientId": "x", "quantity": "1"})]),
            "options.0.ingredientDeltas.0.ingredientId",
        ),
    ] {
        bad_body(&f.post(GROUPS, &owner, &body).await, field);
    }
    bad_body(
        &f.post(GROUPS, &owner, &json!({"name": "Size"})).await,
        "_root",
    );

    let refused = |reply: Reply, status: StatusCode, code: &str, field: &str| {
        assert_error(&reply, status, code, field);
    };
    let min_above_max = {
        let mut body = with("minChoices", json!(2));
        body["maxChoices"] = json!(1);
        body
    };
    refused(
        f.post(GROUPS, &owner, &min_above_max).await,
        StatusCode::BAD_REQUEST,
        "E-210012",
        "minChoices",
    );
    // An active group needs as many active options as its minimum, and at least one.
    refused(
        f.post(GROUPS, &owner, &with("options", json!([]))).await,
        StatusCode::BAD_REQUEST,
        "E-210013",
        "options",
    );
    let mut too_few = with("minChoices", json!(2));
    too_few["maxChoices"] = json!(3);
    refused(
        f.post(GROUPS, &owner, &too_few).await,
        StatusCode::BAD_REQUEST,
        "E-210013",
        "options",
    );
    let mut archived = with("options", json!([]));
    archived["isActive"] = json!(false);
    archived["id"] = json!(id(450));
    created(&f.post(GROUPS, &owner, &archived).await);
    let twice = with_delta(vec![delta(301, "1"), delta(302, "1"), delta(301, "2")]);
    refused(
        f.post(GROUPS, &owner, &twice).await,
        StatusCode::BAD_REQUEST,
        "E-210014",
        "options.0.ingredientDeltas.2.ingredientId",
    );
    // An item that is not an ingredient, and one that is not there.
    refused(
        f.post(GROUPS, &owner, &with_delta(vec![delta(201, "1")]))
            .await,
        StatusCode::BAD_REQUEST,
        "E-210007",
        "options.0.ingredientDeltas.0.ingredientId",
    );
    refused(
        f.post(
            GROUPS,
            &owner,
            &with_delta(vec![delta(301, "1"), delta(999, "1")]),
        )
        .await,
        StatusCode::BAD_REQUEST,
        "E-210007",
        "options.0.ingredientDeltas.1.ingredientId",
    );
    let mut malformed = good();
    malformed["options"][0]["id"] = json!("not-an-id");
    bad_body(&f.post(GROUPS, &owner, &malformed).await, "options.0.id");
    assert_eq!(f.count("modifier_option").await, 0);

    // A replace: the group, an option named twice.
    let made = created(&f.post(GROUPS, &owner, &good()).await).clone();
    refused(
        f.put(&group_path(999), &owner, &replace_group(&made)).await,
        StatusCode::NOT_FOUND,
        "E-210015",
        "_root",
    );
    let mut repeated = replace_group(&made);
    repeated["options"] = json!([made["options"][0], made["options"][0]]);
    bad_body(
        &f.put(&group_path(401), &owner, &repeated).await,
        "options.1.id",
    );
    refused(
        f.get(&group_path(999), &owner).await,
        StatusCode::NOT_FOUND,
        "E-210015",
        "_root",
    );
    refused(
        f.get(&format!("{GROUPS}/not-an-id"), &owner).await,
        StatusCode::BAD_REQUEST,
        "E-100008",
        "modifierGroupId",
    );
    assert_eq!(f.count("modifier_option").await, 1);
}

#[tokio::test]
async fn an_item_lists_its_modifier_groups_in_order_and_a_replace_needs_the_list() {
    let (mut f, owner) = shop().await;
    for number in [401, 402, 403] {
        created(
            &f.post(
                GROUPS,
                &owner,
                &group(number, &format!("G{number}"), vec![option("A", 0, vec![])]),
            )
            .await,
        );
    }
    let mut tea = item(202, "Coffee");
    tea["modifierGroupIds"] = json!([id(403), id(401)]);
    let made = created(&f.post(ITEMS, &owner, &tea).await).clone();
    assert_eq!(made["modifierGroupIds"], json!([id(403), id(401)]));
    assert_eq!(ok(&f.get(&item_path(202), &owner).await), &made);

    // A create may leave the list out, and the item then has no group.
    let mut plain = item(203, "Plain");
    plain.as_object_mut().unwrap().remove("modifierGroupIds");
    assert_eq!(
        created(&f.post(ITEMS, &owner, &plain).await)["modifierGroupIds"],
        json!([])
    );

    // The order is kept, a change of it alone is a change, and it does not move `updatedAt`.
    let mut body = replace_of(&tea);
    body["modifierGroupIds"] = json!([id(401), id(402), id(403)]);
    let result = ok(&f.put(&item_path(202), &owner, &body).await).clone();
    assert_eq!(
        result["modifierGroupIds"],
        json!([id(401), id(402), id(403)])
    );
    assert_eq!(result["updatedAt"], made["updatedAt"]);
    let (before, after) = f.audit_values("item.update").await;
    assert_eq!(
        before,
        Some(json!({"modifierGroupIds": [id(403), id(401)]}))
    );
    assert_eq!(
        after,
        Some(json!({"modifierGroupIds": [id(401), id(402), id(403)]}))
    );
    let listed = f.get(ITEMS, &owner).await;
    let in_list = listed.body["result"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == id(202))
        .unwrap();
    assert_eq!(in_list["modifierGroupIds"], result["modifierGroupIds"]);

    // An archived group stays on the list, and a list that is left out of a replace is refused.
    let mut off = replace_group(&ok(&f.get(&group_path(402), &owner).await).clone());
    off["isActive"] = json!(false);
    ok(&f.put(&group_path(402), &owner, &off).await);
    assert_eq!(
        ok(&f.put(&item_path(202), &owner, &body).await)["modifierGroupIds"],
        json!([id(401), id(402), id(403)])
    );
    let mut missing = body.clone();
    missing.as_object_mut().unwrap().remove("modifierGroupIds");
    bad_body(&f.put(&item_path(202), &owner, &missing).await, "_root");
    body["modifierGroupIds"] = json!([]);
    assert_eq!(
        ok(&f.put(&item_path(202), &owner, &body).await)["modifierGroupIds"],
        json!([])
    );

    for (list, field) in [
        (json!([id(401), id(401)]), "modifierGroupIds"),
        (json!(["not-an-id"]), "modifierGroupIds.0"),
        (json!(vec![id(401); 21]), "modifierGroupIds"),
    ] {
        body["modifierGroupIds"] = list;
        bad_body(&f.put(&item_path(202), &owner, &body).await, field);
    }
    body["modifierGroupIds"] = json!([id(401), id(999)]);
    assert_error(
        &f.put(&item_path(202), &owner, &body).await,
        StatusCode::BAD_REQUEST,
        "E-210007",
        "modifierGroupIds.1",
    );
}

#[tokio::test]
async fn a_recipe_version_is_never_changed_and_the_item_points_at_the_newest() {
    let (mut f, owner) = shop().await;
    let path = recipes_path(201);
    assert_eq!(ok(&f.get(&path, &owner).await), &json!([]));
    assert_eq!(
        ok(&f.get(&item_path(201), &owner).await)["currentRecipeVersionId"],
        Value::Null
    );

    let first = json!({"id": id(501), "lines": [delta(302, "0.5"), delta(301, "20")]});
    let item_before = ok(&f.get(&item_path(201), &owner).await).clone();
    let made = created(&f.post(&path, &owner, &first).await).clone();
    // The item names another version now, so its own time moves.
    assert_ne!(
        ok(&f.get(&item_path(201), &owner).await)["updatedAt"],
        item_before["updatedAt"]
    );
    assert_eq!(made["id"], id(501));
    assert_eq!(made["itemId"], id(201));
    assert_eq!(made["versionNumber"], 1);
    assert_eq!(made["lines"], json!([delta(301, "20"), delta(302, "0.5")]));
    assert_eq!(
        ok(&f.get(&item_path(201), &owner).await)["currentRecipeVersionId"],
        id(501)
    );
    let (before, after) = f.audit_values("recipe_version.create").await;
    assert_eq!(before, None);
    assert_eq!(after.unwrap()["lines"][0]["ingredientId"], id(301));

    // A repeat answers 200 and makes nothing, another body on the id answers 409.
    let repeat = f.post(&path, &owner, &first).await;
    assert_eq!(repeat.status, StatusCode::OK, "{}", repeat.body);
    assert_eq!(repeat.body["result"], made);
    assert_eq!(f.count("recipe_version").await, 1);
    assert_error(
        &f.post(&path, &owner, &json!({"id": id(501), "lines": []}))
            .await,
        StatusCode::CONFLICT,
        "E-100009",
        "_root",
    );

    // The next version has the next number, the old one stays, and an empty list is no recipe.
    let second = json!({"id": id(502), "lines": [delta(301, "25")]});
    assert_eq!(
        created(&f.post(&path, &owner, &second).await)["versionNumber"],
        2
    );
    let third = json!({"id": id(503), "lines": []});
    assert_eq!(
        created(&f.post(&path, &owner, &third).await)["versionNumber"],
        3
    );
    assert_eq!(
        ok(&f.get(&item_path(201), &owner).await)["currentRecipeVersionId"],
        id(503)
    );
    let listed = f.get(&path, &owner).await;
    assert_eq!(
        column(&listed.body["result"], "id"),
        [id(503), id(502), id(501)]
    );
    assert_eq!(listed.body["result"][2]["lines"], made["lines"]);
    let oldest = f
        .get(&format!("{path}?sort=versionNumber&pageSize=1"), &owner)
        .await;
    assert_eq!(column(&oldest.body["result"], "id"), [id(501)]);
    assert_eq!(oldest.body["meta"]["total"], 3);
    assert_eq!(f.count("recipe_line").await, 3);

    // What a body may not hold.
    let bad = |lines: Vec<Value>| json!({"id": id(504), "lines": lines});
    assert_error(
        &f.post(&path, &owner, &bad(vec![delta(301, "0")])).await,
        StatusCode::BAD_REQUEST,
        "E-210017",
        "lines.0.quantity",
    );
    assert_error(
        &f.post(&path, &owner, &bad(vec![delta(301, "1"), delta(302, "-1")]))
            .await,
        StatusCode::BAD_REQUEST,
        "E-210017",
        "lines.1.quantity",
    );
    bad_body(
        &f.post(&path, &owner, &bad(vec![delta(301, "1.2345")]))
            .await,
        "lines.0.quantity",
    );
    assert_error(
        &f.post(&path, &owner, &bad(vec![delta(301, "1"), delta(301, "2")]))
            .await,
        StatusCode::BAD_REQUEST,
        "E-210014",
        "lines.1.ingredientId",
    );
    assert_error(
        &f.post(&path, &owner, &bad(vec![delta(201, "1")])).await,
        StatusCode::BAD_REQUEST,
        "E-210007",
        "lines.0.ingredientId",
    );
    assert_error(
        &f.post(&path, &owner, &bad(vec![delta(301, "1"), delta(999, "1")]))
            .await,
        StatusCode::BAD_REQUEST,
        "E-210007",
        "lines.1.ingredientId",
    );
    bad_body(
        &f.post(&path, &owner, &json!({"id": "x", "lines": []}))
            .await,
        "id",
    );
    bad_body(
        &f.post(&path, &owner, &json!({"id": id(504)})).await,
        "_root",
    );
    assert_error(
        &f.post(&recipes_path(999), &owner, &first).await,
        StatusCode::NOT_FOUND,
        "E-210009",
        "_root",
    );
    assert_error(
        &f.get(&recipes_path(999), &owner).await,
        StatusCode::NOT_FOUND,
        "E-210009",
        "_root",
    );
    assert_eq!(f.count("recipe_version").await, 3);
    assert_eq!(f.audit_entries("recipe_version.create").await, 3);
}

#[tokio::test]
async fn the_new_operations_need_their_permission_and_every_outlet_and_stop_when_the_tenant_is_read_only()
 {
    let (mut f, owner) = shop().await;
    created(
        &f.post(
            GROUPS,
            &owner,
            &group(401, "Size", vec![option("A", 0, vec![])]),
        )
        .await,
    );
    let scoped = f
        .add_staff(MANAGER_EMAIL, "Manager", &[id(1).as_str()])
        .await;
    let manager = f.add_staff("rina@warungsiti.example", "Manager", &[]).await;
    let cashier = f.add_staff(CASHIER_EMAIL, "Cashier", &[]).await;
    let new_group = group(402, "Ice", vec![option("Less", 0, vec![])]);
    let replace = replace_group(ok(&f.get(&group_path(401), &owner).await));
    let version = json!({"id": id(501), "lines": [delta(301, "1")]});
    let path = recipes_path(201);

    denied(&f.get(GROUPS, &cashier).await);
    denied(&f.get(&group_path(401), &cashier).await);
    denied(&f.get(&group_path(999), &cashier).await);
    denied(&f.post(GROUPS, &cashier, &new_group).await);
    denied(&f.post(GROUPS, &cashier, &json!({})).await);
    denied(&f.put(&group_path(401), &cashier, &replace).await);
    denied(&f.get(&path, &cashier).await);
    denied(&f.get(&recipes_path(999), &cashier).await);
    denied(&f.post(&path, &cashier, &version).await);
    denied(&f.post(&recipes_path(999), &cashier, &json!({})).await);

    // The Manager template reads and writes both.
    created(&f.post(GROUPS, &manager, &new_group).await);
    ok(&f.put(&group_path(401), &manager, &replace).await);
    let made = created(&f.post(&path, &manager, &version).await).clone();
    assert_eq!(made["versionNumber"], 1);

    // A user of one outlet reads and changes nothing.
    assert_eq!(ok(&f.get(&group_path(401), &scoped).await)["name"], "Size");
    assert_eq!(
        ok(&f.get(&path, &scoped).await).as_array().unwrap().len(),
        1
    );
    let another = group(403, "Third", vec![option("A", 0, vec![])]);
    out_of_scope(&f.post(GROUPS, &scoped, &another).await);
    out_of_scope(&f.put(&group_path(401), &scoped, &replace).await);
    out_of_scope(&f.put(&group_path(999), &scoped, &replace).await);
    let next = json!({"id": id(502), "lines": []});
    out_of_scope(&f.post(&path, &scoped, &next).await);
    out_of_scope(&f.post(&recipes_path(999), &scoped, &next).await);

    // A tenant in `read_only` reads and writes nothing.
    f.run("update subscription set trial_ends_at = now() - interval '8 days'")
        .await;
    let audit = f.count("audit_event").await;
    assert_eq!(
        ok(&f.get(GROUPS, &owner).await).as_array().unwrap().len(),
        2
    );
    assert_eq!(ok(&f.get(&path, &owner).await).as_array().unwrap().len(), 1);
    let refused = |reply: &Reply| assert_error(reply, StatusCode::FORBIDDEN, "E-100010", "_root");
    refused(&f.post(GROUPS, &owner, &another).await);
    refused(&f.put(&group_path(401), &owner, &replace).await);
    refused(&f.post(&path, &owner, &next).await);
    assert_eq!(f.count("audit_event").await, audit);
    assert_eq!(f.count("modifier_group").await, 2);
    assert_eq!(f.count("recipe_version").await, 1);
}
