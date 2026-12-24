use axum::http::{Method, StatusCode};
use serde_json::{Value, json};

use crate::common::{
    APP_SIGN_IN, EMAIL, GET_SESSION, PASSWORD, Reply, assert_error, assert_not_signed_in, bearer,
    denied,
    fixture::{Fixture, column, commit_later, created, id, ok},
    post_json, request, send,
};

const MANAGER_EMAIL: &str = "dewi@warungsiti.example";
const CASHIER_EMAIL: &str = "agus@warungsiti.example";
const ROLES: &str = "/roles";
const PERMISSIONS: &str = "/permissions";

fn role_path(role: &str) -> String {
    format!("{ROLES}/{role}")
}

fn clone_body(number: u32, name: &str, source: &str) -> Value {
    json!({"id": id(number), "name": name, "sourceRoleId": source})
}

fn permissions_of(role: &Value) -> Vec<&str> {
    role["permissions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|name| name.as_str().unwrap())
        .collect()
}

#[tokio::test]
async fn permissions_are_listed_in_the_order_of_the_contract_and_paged() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    let manager = f.add_staff(MANAGER_EMAIL, "Manager", &[]).await;
    let cashier = f.add_staff(CASHIER_EMAIL, "Cashier", &[]).await;

    let all = f.get(PERMISSIONS, &owner).await;
    let rows = ok(&all).as_array().unwrap();
    assert_eq!(rows.len(), 37);
    assert_eq!(
        rows[1],
        json!({
            "code": "sales.manual-discount",
            "area": "sales",
            "description": "Type a discount amount or percent. Preset discounts need no permission beyond `sales.sell`.",
        })
    );
    assert_eq!(rows[0]["code"], "sales.sell");
    assert_eq!(rows[2]["code"], "sales.manual-price");
    assert_eq!(rows[36]["code"], "audit.view");
    assert_eq!(rows[9]["area"], "shifts");
    assert_eq!(
        all.body["meta"],
        json!({"page": 1, "pageSize": 50, "total": 37})
    );

    let second = f
        .get(&format!("{PERMISSIONS}?page=2&pageSize=30"), &owner)
        .await;
    let codes = column(ok(&second), "code");
    assert_eq!(
        codes,
        [
            "outlets.view",
            "outlets.manage",
            "roles.view",
            "roles.manage",
            "billing.view",
            "billing.manage",
            "audit.view"
        ]
    );
    assert_eq!(
        second.body["meta"],
        json!({"page": 2, "pageSize": 30, "total": 37})
    );
    let past_the_end = f
        .get(&format!("{PERMISSIONS}?page=9&pageSize=30"), &owner)
        .await;
    assert_eq!(ok(&past_the_end), &json!([]));

    // The Manager template holds roles.view, so a manager can offer a role to a new profile.
    assert_eq!(
        ok(&f.get(PERMISSIONS, &manager).await)
            .as_array()
            .unwrap()
            .len(),
        37
    );
    denied(&f.get(PERMISSIONS, &cashier).await);
    assert_error(
        &f.get(&format!("{PERMISSIONS}?pageSize=0"), &owner).await,
        StatusCode::BAD_REQUEST,
        "E-100008",
        "pageSize",
    );
}

#[tokio::test]
async fn roles_are_listed_and_read_and_the_owner_role_always_lists_every_permission() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    let manager = f.add_staff(MANAGER_EMAIL, "Manager", &[]).await;
    let cashier = f.add_staff(CASHIER_EMAIL, "Cashier", &[]).await;
    // A list stored short is still the Owner role's: it holds every permission.
    f.run("update role set permissions = '{sales.sell}' where is_owner")
        .await;

    let list = f.get(ROLES, &manager).await;
    let rows = ok(&list);
    assert_eq!(column(rows, "name"), ["Cashier", "Manager", "Owner"]);
    assert_eq!(
        list.body["meta"],
        json!({"page": 1, "pageSize": 50, "total": 3})
    );
    let owner_row = &rows[2];
    assert_eq!(owner_row["isOwner"], true);
    assert_eq!(permissions_of(owner_row).len(), 37);
    assert_eq!(owner_row["version"], 1);
    assert_eq!(rows[0]["isOwner"], false);
    assert_eq!(
        permissions_of(&rows[0]),
        [
            "sales.sell",
            "sales.refund",
            "shifts.open",
            "shifts.close",
            "shifts.cash-movement",
            "stock.view",
            "stock.manage"
        ]
    );

    let newest_first = f
        .get(&format!("{ROLES}?sort=-name&pageSize=2"), &owner)
        .await;
    assert_eq!(column(ok(&newest_first), "name"), ["Owner", "Manager"]);
    assert_error(
        &f.get(&format!("{ROLES}?sort=version"), &owner).await,
        StatusCode::BAD_REQUEST,
        "E-100008",
        "sort",
    );

    let manager_role = f.role_id("Manager").await;
    let one = f.get(&role_path(&manager_role), &manager).await;
    assert_eq!(ok(&one)["name"], "Manager");
    assert!(!permissions_of(&one.body["result"]).contains(&"roles.manage"));
    assert_error(
        &f.get(&role_path(&id(77)), &manager).await,
        StatusCode::NOT_FOUND,
        "E-130003",
        "_root",
    );
    assert_error(
        &f.get(&role_path("not-a-uuid"), &manager).await,
        StatusCode::BAD_REQUEST,
        "E-100008",
        "roleId",
    );
    denied(&f.get(ROLES, &cashier).await);
    denied(&f.get(&role_path(&manager_role), &cashier).await);
}

#[tokio::test]
async fn a_manager_template_user_cannot_create_edit_or_delete_a_role() {
    let mut f = Fixture::signed_up().await;
    let manager = f.add_staff(MANAGER_EMAIL, "Manager", &[]).await;
    let cashier_role = f.role_id("Cashier").await;
    let audit_before = f.count("audit_event").await;

    denied(
        &f.post(
            ROLES,
            &manager,
            &clone_body(1, "Kasir Senior", &cashier_role),
        )
        .await,
    );
    denied(
        &f.patch(
            &role_path(&cashier_role),
            &manager,
            &json!({"name": "Kasir"}),
        )
        .await,
    );
    denied(&f.delete(&role_path(&cashier_role), &manager).await);

    let roles = f.count("role").await;
    assert_eq!(roles, 3);
    let audit_after = f.count("audit_event").await;
    assert_eq!(audit_after, audit_before);
}

#[tokio::test]
async fn a_clone_of_the_owner_role_lacks_roles_manage_and_a_repeat_answers_the_same_role() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    let owner_role = f.role_id("Owner").await;
    let manager_role = f.role_id("Manager").await;

    let first = f
        .post(ROLES, &owner, &clone_body(1, "Co-owner", &owner_role))
        .await;
    let co_owner = created(&first);
    assert_eq!(co_owner["id"], id(1));
    assert_eq!(co_owner["isOwner"], false);
    assert_eq!(co_owner["version"], 1);
    let permissions = permissions_of(co_owner);
    assert_eq!(permissions.len(), 36);
    assert!(!permissions.contains(&"roles.manage"));
    assert!(permissions.contains(&"billing.manage"));
    let stored: i32 = f
        .scalar("select cardinality(permissions) from role where name = 'Co-owner'")
        .await;
    assert_eq!(stored, 36);
    let (before, after) = f.audit_values("role.create").await;
    assert_eq!(before, None);
    assert_eq!(
        after,
        Some(json!({
            "name": "Co-owner",
            "sourceRoleId": owner_role,
            "permissions": permissions,
        }))
    );

    // The key order and an unknown field change nothing.
    let repeat = f
        .post(
            ROLES,
            &owner,
            &json!({"sourceRoleId": owner_role, "extra": 1, "name": "Co-owner", "id": id(1)}),
        )
        .await;
    assert_eq!(ok(&repeat), co_owner);
    assert_eq!(f.audit_entries("role.create").await, 1);

    // The copy of a role that never held roles.manage is a plain copy.
    let deputy = f
        .post(ROLES, &owner, &clone_body(2, "Deputy", &manager_role))
        .await;
    let manager = f.get(&role_path(&manager_role), &owner).await;
    assert_eq!(
        permissions_of(created(&deputy)),
        permissions_of(&manager.body["result"])
    );

    assert_error(
        &f.post(ROLES, &owner, &clone_body(1, "Else", &owner_role))
            .await,
        StatusCode::CONFLICT,
        "E-100009",
        "_root",
    );
    assert_error(
        &f.post(ROLES, &owner, &clone_body(1, "Co-owner", &manager_role))
            .await,
        StatusCode::CONFLICT,
        "E-100009",
        "_root",
    );
    let roles = f.count("role").await;
    assert_eq!(roles, 5);
}

#[tokio::test]
async fn a_repeated_create_answers_the_stored_role_after_its_source_was_deleted() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    let cashier_role = f.role_id("Cashier").await;
    created(
        &f.post(ROLES, &owner, &clone_body(1, "Source", &cashier_role))
            .await,
    );
    let first = f.post(ROLES, &owner, &clone_body(2, "Copy", &id(1))).await;
    let copy = created(&first).clone();
    let deleted = f.delete(&role_path(&id(1)), &owner).await;
    assert_eq!(deleted.status, StatusCode::OK, "{}", deleted.body);
    let audit_before = f.audit_entries("role.create").await;
    let versions = f.count("sync_change").await;

    let repeat = f.post(ROLES, &owner, &clone_body(2, "Copy", &id(1))).await;
    assert_eq!(ok(&repeat), &copy);
    assert_eq!(f.audit_entries("role.create").await, audit_before);
    assert_eq!(f.count("sync_change").await, versions);

    // Another body with the same id is still a conflict, and a new id with the gone source is
    // still an unknown source.
    assert_error(
        &f.post(ROLES, &owner, &clone_body(2, "Other", &id(1))).await,
        StatusCode::CONFLICT,
        "E-100009",
        "_root",
    );
    assert_error(
        &f.post(ROLES, &owner, &clone_body(3, "Copy 2", &id(1)))
            .await,
        StatusCode::NOT_FOUND,
        "E-130003",
        "_root",
    );
}

#[tokio::test]
async fn a_create_is_refused_for_a_taken_name_an_unknown_source_and_a_bad_body() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    let cashier_role = f.role_id("Cashier").await;

    // The name is compared ignoring letter case.
    for name in ["cashier", "CASHIER", "Cashier"] {
        let reply = f
            .post(ROLES, &owner, &clone_body(1, name, &cashier_role))
            .await;
        assert_error(&reply, StatusCode::CONFLICT, "E-130002", "name");
    }
    assert_error(
        &f.post(ROLES, &owner, &clone_body(1, "Kasir", &id(404)))
            .await,
        StatusCode::NOT_FOUND,
        "E-130003",
        "_root",
    );
    let mut bad_id = clone_body(1, "Kasir", &cashier_role);
    bad_id["id"] = json!("1");
    for (body, field) in [
        (clone_body(1, " Kasir", &cashier_role), "name"),
        (clone_body(1, "", &cashier_role), "name"),
        (clone_body(1, &"k".repeat(61), &cashier_role), "name"),
        (clone_body(1, "Kasir", "not-a-uuid"), "sourceRoleId"),
        (bad_id, "id"),
        (json!({"name": "Kasir"}), "_root"),
    ] {
        assert_error(
            &f.post(ROLES, &owner, &body).await,
            StatusCode::BAD_REQUEST,
            "E-100005",
            field,
        );
    }
    let roles = f.count("role").await;
    assert_eq!(roles, 3);
    assert_eq!(f.audit_entries("role.create").await, 0);

    // A name of 60 characters is the longest there is.
    let longest = f
        .post(
            ROLES,
            &owner,
            &clone_body(2, &"k".repeat(60), &cashier_role),
        )
        .await;
    created(&longest);
}

#[tokio::test]
async fn two_creates_of_one_name_at_once_give_one_role_and_one_409() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    let cashier_role = f.role_id("Cashier").await;

    let (body_1, body_2) = (
        clone_body(1, "Kasir", &cashier_role),
        clone_body(2, "kasir", &cashier_role),
    );
    let (first, second) = tokio::join!(
        f.post(ROLES, &owner, &body_1),
        f.post(ROLES, &owner, &body_2),
    );
    let (made, refused) = if first.status == StatusCode::CREATED {
        (&first, &second)
    } else {
        (&second, &first)
    };
    created(made);
    assert_error(refused, StatusCode::CONFLICT, "E-130002", "name");
    let roles: i64 = f
        .scalar("select count(*) from role where lower(name) = 'kasir'")
        .await;
    assert_eq!(roles, 1);
    assert_eq!(f.audit_entries("role.create").await, 1);
}

#[tokio::test]
async fn an_edit_bumps_the_version_a_no_op_does_not_and_the_audit_holds_the_changed_fields() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    let cashier_role = f.role_id("Cashier").await;
    let path = role_path(&cashier_role);
    let original = f.get(&path, &owner).await.body["result"].clone();

    let renamed = f.patch(&path, &owner, &json!({"name": "Kasir"})).await;
    let renamed = ok(&renamed);
    assert_eq!(renamed["name"], "Kasir");
    assert_eq!(renamed["version"], 2);
    assert_eq!(renamed["permissions"], original["permissions"]);
    assert_eq!(renamed["createdAt"], original["createdAt"]);
    assert_ne!(renamed["updatedAt"], original["updatedAt"]);
    assert_eq!(
        f.audit_values("role.update").await,
        (
            Some(json!({"name": "Cashier"})),
            Some(json!({"name": "Kasir"}))
        )
    );

    // The list is stored in the order of the permission list, whatever order the request has.
    let reordered = f
        .patch(
            &path,
            &owner,
            &json!({"permissions": ["stock.view", "shifts.close", "sales.sell"]}),
        )
        .await;
    let reordered = ok(&reordered);
    assert_eq!(reordered["version"], 3);
    assert_eq!(
        permissions_of(reordered),
        ["sales.sell", "shifts.close", "stock.view"]
    );
    assert_eq!(
        f.audit_values("role.update").await,
        (
            Some(json!({"permissions": [
                "sales.sell", "sales.refund", "shifts.open", "shifts.close",
                "shifts.cash-movement", "stock.view", "stock.manage"
            ]})),
            Some(json!({"permissions": ["sales.sell", "shifts.close", "stock.view"]})),
        )
    );

    // Nothing changes, so nothing is written: not the version, not the date, not the audit log.
    let stored = f.get(&path, &owner).await.body["result"].clone();
    for body in [
        json!({}),
        json!({"name": "Kasir"}),
        json!({"name": null, "permissions": null}),
        json!({"permissions": ["sales.sell", "stock.view", "shifts.close"]}),
        json!({"name": "Kasir", "permissions": ["shifts.close", "stock.view", "sales.sell"]}),
    ] {
        let reply = f.patch(&path, &owner, &body).await;
        assert_eq!(ok(&reply), &stored, "{body}");
    }
    assert_eq!(f.audit_entries("role.update").await, 2);

    // Only the letter case of the name changes, which the unique name allows for the same role.
    let recased = f.patch(&path, &owner, &json!({"name": "kasir"})).await;
    assert_eq!(ok(&recased)["version"], 4);
    let emptied = f.patch(&path, &owner, &json!({"permissions": []})).await;
    assert_eq!(ok(&emptied)["version"], 5);
    assert_eq!(permissions_of(&emptied.body["result"]), Vec::<&str>::new());
    let saved: i32 = f
        .scalar("select version from role where name = 'kasir'")
        .await;
    assert_eq!(saved, 5);
}

#[tokio::test]
async fn an_edit_is_refused_for_the_owner_role_a_bad_list_a_taken_name_and_an_unknown_role() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    let owner_role = f.role_id("Owner").await;
    let cashier_role = f.role_id("Cashier").await;
    let path = role_path(&cashier_role);
    let audit_before = f.count("audit_event").await;

    for body in [
        json!({"name": "Boss"}),
        json!({"permissions": ["sales.sell"]}),
        json!({}),
    ] {
        assert_error(
            &f.patch(&role_path(&owner_role), &owner, &body).await,
            StatusCode::FORBIDDEN,
            "E-130001",
            "_root",
        );
    }
    assert_error(
        &f.patch(&path, &owner, &json!({"name": "MANAGER"})).await,
        StatusCode::CONFLICT,
        "E-130002",
        "name",
    );
    // The position counts from 0.
    for (permissions, code, field) in [
        (
            json!(["sales.sell", "roles.manage"]),
            "E-130008",
            "permissions.1",
        ),
        (json!(["roles.manage"]), "E-130008", "permissions.0"),
        (
            json!(["sales.sell", "sales.nothing"]),
            "E-100005",
            "permissions.1",
        ),
        (json!(["Sales.Sell"]), "E-100005", "permissions.0"),
        (
            json!(["sales.sell", "stock.view", "sales.sell"]),
            "E-100005",
            "permissions.2",
        ),
        (json!([1]), "E-100005", "_root"),
        (json!("sales.sell"), "E-100005", "_root"),
    ] {
        assert_error(
            &f.patch(&path, &owner, &json!({"permissions": permissions}))
                .await,
            StatusCode::BAD_REQUEST,
            code,
            field,
        );
    }
    assert_error(
        &f.patch(&path, &owner, &json!({"name": ""})).await,
        StatusCode::BAD_REQUEST,
        "E-100005",
        "name",
    );
    assert_error(
        &f.patch(&role_path(&id(404)), &owner, &json!({"name": "Kasir"}))
            .await,
        StatusCode::NOT_FOUND,
        "E-130003",
        "_root",
    );
    assert_error(
        &f.patch(&role_path("1"), &owner, &json!({"name": "Kasir"}))
            .await,
        StatusCode::BAD_REQUEST,
        "E-100008",
        "roleId",
    );

    let versions: i64 = f
        .scalar("select count(*) from role where version <> 1")
        .await;
    assert_eq!(versions, 0);
    let audit_after = f.count("audit_event").await;
    assert_eq!(audit_after, audit_before);
}

#[tokio::test]
async fn two_edits_of_one_role_at_once_run_one_after_the_other_and_both_count() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    let path = role_path(&f.role_id("Cashier").await);

    let (body_a, body_b) = (json!({"name": "Kasir A"}), json!({"name": "Kasir B"}));
    let (first, second) = tokio::join!(
        f.patch(&path, &owner, &body_a),
        f.patch(&path, &owner, &body_b),
    );
    let mut versions = [
        ok(&first)["version"].as_i64().unwrap(),
        ok(&second)["version"].as_i64().unwrap(),
    ];
    versions.sort_unstable();
    assert_eq!(versions, [2, 3]);
    assert_eq!(f.audit_entries("role.update").await, 2);
}

#[tokio::test]
async fn a_caller_never_gives_a_role_a_permission_the_caller_lacks() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    // No template but the Owner role holds roles.manage. It is given to the Manager here, as the
    // database allows, so that the rule has a caller to refuse.
    f.run("update role set permissions = array_append(permissions, 'roles.manage') where name = 'Manager'")
        .await;
    let manager = f.add_staff(MANAGER_EMAIL, "Manager", &[]).await;
    let owner_role = f.role_id("Owner").await;
    let manager_role = f.role_id("Manager").await;
    let cashier_role = f.role_id("Cashier").await;
    let path = role_path(&cashier_role);
    // The manager lacks outlets.manage and billing.view.
    assert!(
        !permissions_of(&f.get(GET_SESSION, &manager).await.body["result"])
            .contains(&"outlets.manage")
    );

    assert_error(
        &f.patch(
            &path,
            &manager,
            &json!({"permissions": ["sales.sell", "outlets.manage"]}),
        )
        .await,
        StatusCode::FORBIDDEN,
        "E-130005",
        "_root",
    );
    let unchanged: i32 = f
        .scalar("select version from role where name = 'Cashier'")
        .await;
    assert_eq!(unchanged, 1);
    // Roles.manage stays the Owner role's, whoever asks.
    assert_error(
        &f.patch(&path, &manager, &json!({"permissions": ["roles.manage"]}))
            .await,
        StatusCode::BAD_REQUEST,
        "E-130008",
        "permissions.0",
    );
    // A permission the manager holds can be added.
    let added = f
        .patch(
            &path,
            &manager,
            &json!({"permissions": ["sales.sell", "sales.view"]}),
        )
        .await;
    assert_eq!(ok(&added)["version"], 2);

    // Only an addition counts: a permission the role holds already stays, and one can be removed.
    f.run("update role set permissions = array_append(permissions, 'outlets.manage') where name = 'Cashier'")
        .await;
    let renamed = f
        .patch(
            &path,
            &manager,
            &json!({"name": "Kasir", "permissions": ["sales.sell", "sales.view", "outlets.manage"]}),
        )
        .await;
    assert_eq!(ok(&renamed)["name"], "Kasir");
    let removed = f
        .patch(&path, &manager, &json!({"permissions": ["sales.sell"]}))
        .await;
    assert_eq!(permissions_of(ok(&removed)), ["sales.sell"]);

    // A copy gives the new role every permission of the source, so the same rule holds.
    assert_error(
        &f.post(ROLES, &manager, &clone_body(1, "Co-owner", &owner_role))
            .await,
        StatusCode::FORBIDDEN,
        "E-130005",
        "_root",
    );
    let copy = f
        .post(ROLES, &manager, &clone_body(2, "Deputy", &manager_role))
        .await;
    assert!(!permissions_of(created(&copy)).contains(&"roles.manage"));
    assert_eq!(f.audit_entries("role.create").await, 1);

    // The owner is not bound by it, because the Owner role holds every permission.
    let by_owner = f
        .patch(&path, &owner, &json!({"permissions": ["outlets.manage"]}))
        .await;
    assert_eq!(permissions_of(ok(&by_owner)), ["outlets.manage"]);
}

#[tokio::test]
async fn a_role_nobody_holds_is_deleted_and_the_entry_keeps_what_it_was() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    let cashier_role = f.role_id("Cashier").await;
    created(
        &f.post(ROLES, &owner, &clone_body(1, "Temp", &cashier_role))
            .await,
    );

    let deleted = f.delete(&role_path(&id(1)), &owner).await;
    assert_eq!(deleted.status, StatusCode::OK, "{}", deleted.body);
    assert_eq!(deleted.body["success"], true);
    assert_eq!(deleted.body["result"], Value::Null);
    assert_error(
        &f.get(&role_path(&id(1)), &owner).await,
        StatusCode::NOT_FOUND,
        "E-130003",
        "_root",
    );
    assert_eq!(
        f.audit_values("role.delete").await,
        (
            Some(json!({
                "name": "Temp",
                "permissions": [
                    "sales.sell", "sales.refund", "shifts.open", "shifts.close",
                    "shifts.cash-movement", "stock.view", "stock.manage"
                ],
            })),
            None
        )
    );
    // The name is free again.
    created(
        &f.post(ROLES, &owner, &clone_body(2, "Temp", &cashier_role))
            .await,
    );
}

#[tokio::test]
async fn a_delete_is_refused_for_the_owner_role_a_role_in_use_and_an_unknown_role() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_staff(CASHIER_EMAIL, "Cashier", &[]).await;
    let owner_role = f.role_id("Owner").await;
    let cashier_role = f.role_id("Cashier").await;
    let audit_before = f.count("audit_event").await;

    assert_error(
        &f.delete(&role_path(&owner_role), &owner).await,
        StatusCode::FORBIDDEN,
        "E-130001",
        "_root",
    );
    assert_error(
        &f.delete(&role_path(&cashier_role), &owner).await,
        StatusCode::CONFLICT,
        "E-130004",
        "_root",
    );
    assert_error(
        &f.delete(&role_path(&id(404)), &owner).await,
        StatusCode::NOT_FOUND,
        "E-130003",
        "_root",
    );
    assert_error(
        &f.delete(&role_path("1"), &owner).await,
        StatusCode::BAD_REQUEST,
        "E-100008",
        "roleId",
    );
    let roles = f.count("role").await;
    assert_eq!(roles, 3);
    let audit_after = f.count("audit_event").await;
    assert_eq!(audit_after, audit_before);
}

#[tokio::test]
async fn a_staff_profile_assigned_while_the_delete_runs_still_blocks_it() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    let cashier_role = f.role_id("Cashier").await;
    created(
        &f.post(ROLES, &owner, &clone_body(1, "Temp", &cashier_role))
            .await,
    );
    // Another transaction gives the role to a profile and has not committed yet.
    let mut other = f
        .hold(
            "insert into staff (tenant_id, name, role_id, has_all_outlets)
             select tenant_id, 'Agus', id, true from role where name = 'Temp'",
        )
        .await;

    let path = role_path(&id(1));
    let delete = f.delete(&path, &owner);
    let (reply, ()) = tokio::join!(delete, commit_later(&mut other));
    assert_error(&reply, StatusCode::CONFLICT, "E-130004", "_root");
    let roles: i64 = f
        .scalar("select count(*) from role where name = 'Temp'")
        .await;
    assert_eq!(roles, 1);
    assert_eq!(f.audit_entries("role.delete").await, 0);
}

#[tokio::test]
async fn a_read_only_tenant_reads_roles_but_cannot_write_them() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    let cashier_role = f.role_id("Cashier").await;
    created(
        &f.post(ROLES, &owner, &clone_body(1, "Temp", &cashier_role))
            .await,
    );
    let audit_before = f.count("audit_event").await;
    // The trial ended 8 days ago and the grace lasts 7.
    f.run("update subscription set trial_ends_at = now() - interval '8 days'")
        .await;

    assert_eq!(
        column(ok(&f.get(ROLES, &owner).await), "name"),
        ["Cashier", "Manager", "Owner", "Temp"]
    );
    assert_eq!(
        ok(&f.get(PERMISSIONS, &owner).await)
            .as_array()
            .unwrap()
            .len(),
        37
    );
    let refused = |reply: &Reply| assert_error(reply, StatusCode::FORBIDDEN, "E-100010", "_root");
    refused(
        &f.post(ROLES, &owner, &clone_body(2, "Kasir", &cashier_role))
            .await,
    );
    refused(
        &f.patch(&role_path(&id(1)), &owner, &json!({"name": "Baru"}))
            .await,
    );
    refused(&f.delete(&role_path(&id(1)), &owner).await);
    let audit_after = f.count("audit_event").await;
    assert_eq!(audit_after, audit_before);
}

#[tokio::test]
async fn a_change_of_a_role_applies_to_a_signed_in_user_at_the_next_request() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    let manager = f.add_staff(MANAGER_EMAIL, "Manager", &[]).await;
    let manager_role = f.role_id("Manager").await;
    assert_eq!(
        ok(&f.get(ROLES, &manager).await).as_array().unwrap().len(),
        3
    );

    let changed = f
        .patch(
            &role_path(&manager_role),
            &owner,
            &json!({"permissions": ["sales.sell"]}),
        )
        .await;
    assert_eq!(ok(&changed)["version"], 2);
    denied(&f.get(ROLES, &manager).await);
    let session = f.get(GET_SESSION, &manager).await;
    assert_eq!(permissions_of(ok(&session)), ["sales.sell"]);
}

#[tokio::test]
async fn the_routes_need_the_session_cookie_and_the_csrf_token() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    let cashier_role = f.role_id("Cashier").await;
    let path = role_path(&cashier_role);
    let tokens = post_json(
        &f.app,
        APP_SIGN_IN,
        json!({"email": EMAIL, "password": PASSWORD}),
    )
    .await;
    let access = tokens.body["result"]["accessToken"]
        .as_str()
        .unwrap()
        .to_owned();

    for (method, uri) in [
        (Method::GET, PERMISSIONS),
        (Method::GET, ROLES),
        (Method::POST, ROLES),
        (Method::GET, path.as_str()),
        (Method::PATCH, path.as_str()),
        (Method::DELETE, path.as_str()),
    ] {
        assert_not_signed_in(&send(&f.app, request(method.clone(), uri, None, None)).await);
        // The owner app has no access to the roles.
        assert_not_signed_in(&send(&f.app, bearer(method.clone(), uri, &access)).await);
        if method != Method::GET {
            let reply = send(
                &f.app,
                request(method, uri, Some(&owner.cookie), Some("wrong")),
            )
            .await;
            assert_error(&reply, StatusCode::FORBIDDEN, "E-110007", "_root");
        }
    }
    assert_eq!(f.audit_entries("role.delete").await, 0);
}
