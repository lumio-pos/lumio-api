use std::time::{Duration, Instant};

use axum::http::{Method, StatusCode};
use serde_json::{Value, json};

use crate::common::{
    APP_SIGN_IN, BUSINESS, EMAIL, GET_SESSION, PASSWORD, REFRESH, Reply, SIGN_IN, SignedIn,
    WRONG_PASSWORD, assert_error, assert_not_signed_in, assert_sign_in_refused, bearer, denied,
    device::{Enrolled, KEY_A, KEY_B, invalid_code},
    fixture::{Fixture, column, commit_later, commit_once_waiting, created, id, ok},
    out_of_scope, post_json, request, run, send, sign_up,
};

const MANAGER_EMAIL: &str = "dewi@warungsiti.example";
const CASHIER_EMAIL: &str = "agus@warungsiti.example";
const OWNER2_EMAIL: &str = "rina@warungsiti.example";
const OTHER_EMAIL: &str = "budi@kopibudi.example";
const STAFF: &str = "/staff";
const OUTLETS: &str = "/outlets";
const ROLES: &str = "/roles";

fn staff_path(number: u32) -> String {
    format!("{STAFF}/{}", id(number))
}

fn action_path(number: u32, action: &str) -> String {
    format!("{}/{action}", staff_path(number))
}

// The test ids of staff are 1 to 99 and those of outlets 901 and up.
fn ids(outlets: &[u32]) -> Vec<String> {
    outlets.iter().map(|outlet| id(*outlet)).collect()
}

fn body(number: u32, name: &str, role: &str, outlets: &[u32]) -> Value {
    json!({
        "id": id(number),
        "name": name,
        "roleId": role,
        "hasAllOutlets": outlets.is_empty(),
        "outletIds": ids(outlets),
    })
}

fn invalid(reply: &Reply, field: &str) {
    assert_error(reply, StatusCode::BAD_REQUEST, "E-100005", field);
}

fn exceeds(reply: &Reply) {
    assert_error(reply, StatusCode::FORBIDDEN, "E-130005", "_root");
}

fn not_found(reply: &Reply) {
    assert_error(reply, StatusCode::NOT_FOUND, "E-160001", "_root");
}

fn last_owner(reply: &Reply) {
    assert_error(reply, StatusCode::CONFLICT, "E-130007", "_root");
}

fn names(reply: &Reply) -> Vec<&str> {
    column(ok(reply), "name")
}

fn sorted(mut names: Vec<&str>) -> Vec<&str> {
    names.sort_unstable();
    names
}

impl Fixture {
    // Creates a profile and checks that it answered 201.
    async fn add_profile(
        &self,
        who: &SignedIn,
        number: u32,
        name: &str,
        role: &str,
        outlets: &[u32],
    ) -> Value {
        created(
            &self
                .post(STAFF, who, &body(number, name, role, outlets))
                .await,
        )
        .clone()
    }

    async fn reactivate(&self, who: &SignedIn, number: u32) -> Reply {
        self.post(&action_path(number, "reactivate"), who, &json!({}))
            .await
    }

    async fn staff_id(&mut self, name: &str) -> String {
        self.scalar(&format!("select id::text from staff where name = '{name}'"))
            .await
    }

    // The codes of a profile that can still enrol a till.
    async fn live_codes_of(&mut self, staff: &str) -> i64 {
        self.scalar(&format!(
            "select count(*) from device_enrolment_code
             where created_by = '{staff}' and used_at is null and ended_at is null"
        ))
        .await
    }

    async fn is_active(&mut self, number: u32) -> bool {
        self.scalar(&format!(
            "select deactivated_at is null from staff where id = '{}'",
            id(number)
        ))
        .await
    }

    async fn outlets_of(&mut self, number: u32) -> Vec<String> {
        self.scalar(&format!(
            "select coalesce(array_agg(outlet_id::text order by outlet_id), '{{}}')
             from staff_outlet where staff_id = '{}'",
            id(number)
        ))
        .await
    }
}

#[tokio::test]
async fn a_first_create_gives_201_a_repeat_200_and_another_body_409() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 901, "Kedai 1").await;
    let cashier = f.role_id("Cashier").await;

    let request = body(1, "Agus Santoso", &cashier, &[901]);
    let first = f.post(STAFF, &owner, &request).await;
    let profile = created(&first);
    assert_eq!(
        profile,
        &json!({
            "id": id(1),
            "name": "Agus Santoso",
            "roleId": cashier,
            "hasAllOutlets": false,
            "outletIds": [id(901)],
            "isActive": true,
            "hasBackOfficeAccess": false,
            "isPinSet": false,
            "lockState": "none",
            "createdAt": profile["createdAt"],
            "updatedAt": profile["updatedAt"],
        })
    );
    assert_eq!(f.audit_entries("staff.create").await, 1);
    assert_eq!(
        f.audit_values("staff.create").await,
        (
            None,
            Some(json!({
                "name": "Agus Santoso",
                "roleId": cashier,
                "hasAllOutlets": false,
                "outletIds": [id(901)],
            }))
        )
    );

    // The same values answer the stored profile, whatever the order of the keys.
    let repeat = f.post(STAFF, &owner, &request).await;
    assert_eq!(ok(&repeat), profile);
    assert_eq!(f.audit_entries("staff.create").await, 1);
    assert_eq!(f.outlets_of(1).await, [id(901)]);

    let mut other = request.clone();
    other["name"] = json!("Agus S.");
    assert_error(
        &f.post(STAFF, &owner, &other).await,
        StatusCode::CONFLICT,
        "E-100009",
        "_root",
    );

    // The order of `outletIds` does not make another request.
    f.add_outlet(&owner, 902, "Kedai 2").await;
    let two = body(3, "Citra", &cashier, &[902, 901]);
    let made = created(&f.post(STAFF, &owner, &two).await).clone();
    let reordered = f
        .post(STAFF, &owner, &body(3, "Citra", &cashier, &[901, 902]))
        .await;
    assert_eq!(ok(&reordered), &made);

    // A profile that works in all outlets has no list of its own, and two may share a name.
    let all = body(2, "Agus Santoso", &cashier, &[]);
    let profile = created(&f.post(STAFF, &owner, &all).await).clone();
    assert_eq!(profile["hasAllOutlets"], true);
    assert_eq!(profile["outletIds"], json!([]));
}

#[tokio::test]
async fn a_bad_body_is_refused_on_its_field_and_writes_nothing() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 901, "Kedai 1").await;
    let cashier = f.role_id("Cashier").await;
    let manager = f.role_id("Manager").await;
    f.add_profile(&owner, 1, "Agus", &cashier, &[901]).await;
    f.add_profile(&owner, 2, "Citra", &manager, &[]).await;
    f.run(&format!(
        "update staff set has_all_outlets = true where id = '{}'",
        id(2)
    ))
    .await;
    let audit_before = f.count("audit_event").await;
    let hundred_and_one = "x".repeat(101);
    let fifty_one: Vec<String> = (0..51).map(|n| id(1000 + n)).collect();

    let create = |change: Value| {
        let mut request = body(3, "Dewi", &cashier, &[901]);
        for (key, value) in change.as_object().unwrap() {
            request[key] = value.clone();
        }
        request
    };
    for (change, field) in [
        (json!({"id": "x"}), "id"),
        (json!({"name": ""}), "name"),
        (json!({"name": " Dewi"}), "name"),
        (json!({"name": hundred_and_one}), "name"),
        (json!({"roleId": "x"}), "roleId"),
        (json!({"roleId": id(700)}), "roleId"),
        (json!({"outletIds": ["x"]}), "outletIds.0"),
        (json!({"outletIds": [id(901), id(901)]}), "outletIds.1"),
        (json!({"outletIds": [id(999)]}), "outletIds.0"),
        (json!({"outletIds": fifty_one}), "outletIds"),
        (json!({"outletIds": []}), "outletIds"),
        (json!({"hasAllOutlets": true}), "outletIds"),
    ] {
        invalid(&f.post(STAFF, &owner, &create(change)).await, field);
    }
    invalid(
        &f.post(STAFF, &owner, &json!({"id": id(3), "name": "Dewi"}))
            .await,
        "_root",
    );

    // Profile 1 works in one outlet and profile 2 in all of them.
    for (target, change, field) in [
        (1, json!({"name": ""}), "name"),
        (1, json!({"roleId": "x"}), "roleId"),
        (1, json!({"roleId": id(700)}), "roleId"),
        (1, json!({"outletIds": [id(999)]}), "outletIds.0"),
        (
            1,
            json!({"hasAllOutlets": true, "outletIds": [id(901)]}),
            "outletIds",
        ),
        (
            1,
            json!({"hasAllOutlets": false, "outletIds": []}),
            "outletIds",
        ),
        // The result would work in no outlet.
        (2, json!({"hasAllOutlets": false}), "outletIds"),
    ] {
        invalid(&f.patch(&staff_path(target), &owner, &change).await, field);
    }
    // A profile that works in all outlets takes no list.
    invalid(
        &f.patch(&staff_path(2), &owner, &json!({"outletIds": [id(901)]}))
            .await,
        "outletIds",
    );

    assert_eq!(f.count("staff").await, 3);
    assert_eq!(f.outlets_of(1).await, [id(901)]);
    assert_eq!(f.count("audit_event").await, audit_before);
}

#[tokio::test]
async fn profiles_are_listed_filtered_paged_and_read() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    let manager = f.add_staff(MANAGER_EMAIL, "Manager", &[]).await;
    let cashier_user = f.add_staff(CASHIER_EMAIL, "Cashier", &[]).await;
    f.add_outlet(&owner, 901, "Kedai 1").await;
    f.add_outlet(&owner, 902, "Kedai 2").await;
    let cashier = f.role_id("Cashier").await;
    f.add_profile(&owner, 1, "Ayu", &cashier, &[901]).await;
    f.add_profile(&owner, 2, "Budi", &cashier, &[902]).await;
    f.add_profile(&owner, 3, "Citra", &cashier, &[901, 902])
        .await;
    ok(&f.deactivate(&owner, 3).await);

    // The three accounts of the fixture have their own profiles, named by their email.
    let all = f.get(STAFF, &owner).await;
    assert_eq!(
        sorted(column(ok(&all), "name")),
        sorted(vec![
            "Ayu",
            "Budi",
            "Citra",
            BUSINESS,
            MANAGER_EMAIL,
            CASHIER_EMAIL
        ])
    );
    assert_eq!(
        all.body["meta"],
        json!({"page": 1, "pageSize": 50, "total": 6})
    );

    let in_902 = f
        .get(&format!("{STAFF}?outletId={}", id(902)), &owner)
        .await;
    // Budi and Citra work in it, and so do the three profiles that work in all outlets.
    assert_eq!(
        sorted(names(&in_902)),
        sorted(vec![
            "Budi",
            "Citra",
            BUSINESS,
            MANAGER_EMAIL,
            CASHIER_EMAIL
        ])
    );
    let found = f.get(&format!("{STAFF}?search=uD"), &owner).await;
    assert_eq!(names(&found), ["Budi"]);
    // A wildcard is a plain character.
    let none = f.get(&format!("{STAFF}?search=%25"), &owner).await;
    assert_eq!(ok(&none), &json!([]));
    let inactive = f.get(&format!("{STAFF}?isActive=false"), &owner).await;
    assert_eq!(names(&inactive), ["Citra"]);
    let active_in_901 = f
        .get(
            &format!(
                "{STAFF}?isActive=true&outletId={}&sort=-name&pageSize=2",
                id(901)
            ),
            &owner,
        )
        .await;
    assert_eq!(names(&active_in_901).len(), 2);
    assert_eq!(
        active_in_901.body["meta"],
        json!({"page": 1, "pageSize": 2, "total": 4})
    );
    let second = f
        .get(&format!("{STAFF}?pageSize=2&page=2&sort=createdAt"), &owner)
        .await;
    assert_eq!(second.body["meta"]["total"], 6);
    assert_eq!(names(&second).len(), 2);
    let past_the_end = f.get(&format!("{STAFF}?page=9"), &owner).await;
    assert_eq!(ok(&past_the_end), &json!([]));

    assert_error(
        &f.get(&format!("{STAFF}?outletId={}", id(999)), &owner)
            .await,
        StatusCode::FORBIDDEN,
        "E-180002",
        "_root",
    );
    for (query, field) in [
        ("outletId=x", "outletId"),
        ("sort=role", "sort"),
        ("pageSize=0", "pageSize"),
        ("isActive=maybe", "_root"),
        ("search=", "search"),
    ] {
        assert_error(
            &f.get(&format!("{STAFF}?{query}"), &owner).await,
            StatusCode::BAD_REQUEST,
            "E-100008",
            field,
        );
    }

    let one = f.get(&staff_path(1), &owner).await;
    assert_eq!(ok(&one)["name"], "Ayu");
    assert_eq!(ok(&one)["isActive"], true);
    assert_eq!(ok(&f.get(&staff_path(3), &owner).await)["isActive"], false);
    let linked = f.staff_id(MANAGER_EMAIL).await;
    let linked = f.get(&format!("{STAFF}/{linked}"), &owner).await;
    assert_eq!(ok(&linked)["hasBackOfficeAccess"], true);
    not_found(&f.get(&staff_path(50), &owner).await);
    assert_error(
        &f.get(&format!("{STAFF}/x"), &owner).await,
        StatusCode::BAD_REQUEST,
        "E-100008",
        "staffId",
    );

    // staff.view reads, and the Cashier template lacks it.
    assert_eq!(
        ok(&f.get(STAFF, &manager).await).as_array().unwrap().len(),
        6
    );
    assert_error(
        &f.get(STAFF, &cashier_user).await,
        StatusCode::FORBIDDEN,
        "E-110011",
        "_root",
    );
    assert_error(
        &f.get(&staff_path(1), &cashier_user).await,
        StatusCode::FORBIDDEN,
        "E-110011",
        "_root",
    );
}

#[tokio::test]
async fn a_user_who_works_in_some_outlets_sees_and_changes_only_their_part() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    for (number, name) in [(901, "Kedai 1"), (902, "Kedai 2"), (903, "Kedai 3")] {
        f.add_outlet(&owner, number, name).await;
    }
    let cashier = f.role_id("Cashier").await;
    let manager_outlets = ids(&[901, 903]);
    let manager_outlets: Vec<&str> = manager_outlets.iter().map(String::as_str).collect();
    let manager = f
        .add_staff(MANAGER_EMAIL, "Manager", &manager_outlets)
        .await;
    f.add_profile(&owner, 1, "Pia", &cashier, &[901, 902]).await;
    f.add_profile(&owner, 2, "Rudi", &cashier, &[902]).await;
    f.add_profile(&owner, 3, "Sari", &cashier, &[]).await;
    f.add_profile(&owner, 4, "Tono", &cashier, &[903]).await;

    // Pia shares an outlet with the manager, Tono works in one of theirs, Rudi shares none, and
    // Sari works in all outlets, which the manager does not.
    let list = f.get(STAFF, &manager).await;
    assert_eq!(
        sorted(column(ok(&list), "name")),
        sorted(vec!["Pia", "Tono", MANAGER_EMAIL])
    );
    assert_eq!(list.body["meta"]["total"], 3);
    let pia = f.get(&staff_path(1), &manager).await;
    // Pia's second outlet is not the manager's to know, so the list can be sent back unchanged.
    assert_eq!(ok(&pia)["outletIds"], json!([id(901)]));
    assert_eq!(ok(&f.get(&staff_path(4), &manager).await)["name"], "Tono");
    for number in [2, 3] {
        not_found(&f.get(&staff_path(number), &manager).await);
        not_found(
            &f.patch(&staff_path(number), &manager, &json!({"name": "Baru"}))
                .await,
        );
        not_found(&f.deactivate(&manager, number).await);
        not_found(&f.reactivate(&manager, number).await);
        not_found(&f.delete(&staff_path(number), &manager).await);
    }
    // The same answer as for an id nobody has.
    let unknown = f.get(&staff_path(50), &manager).await;
    let hidden = f.get(&staff_path(2), &manager).await;
    assert_eq!(unknown.body, hidden.body);

    let in_901 = f
        .get(&format!("{STAFF}?outletId={}", id(901)), &manager)
        .await;
    assert_eq!(
        sorted(column(ok(&in_901), "name")),
        sorted(vec!["Pia", MANAGER_EMAIL])
    );
    out_of_scope(
        &f.get(&format!("{STAFF}?outletId={}", id(902)), &manager)
            .await,
    );
    out_of_scope(
        &f.get(&format!("{STAFF}?outletId={}", id(999)), &manager)
            .await,
    );

    // Creating: an outlet outside the scope, an unknown one, and all outlets are refused.
    out_of_scope(
        &f.post(STAFF, &manager, &body(10, "Uni", &cashier, &[902]))
            .await,
    );
    out_of_scope(
        &f.post(STAFF, &manager, &body(10, "Uni", &cashier, &[999]))
            .await,
    );
    out_of_scope(
        &f.post(STAFF, &manager, &body(10, "Uni", &cashier, &[]))
            .await,
    );
    let made = created(
        &f.post(STAFF, &manager, &body(10, "Uni", &cashier, &[901, 903]))
            .await,
    )
    .clone();
    assert_eq!(made["outletIds"], json!([id(901), id(903)]));

    // A new role would hold in every outlet of the profile, also the one outside the scope.
    let manager_role = f.role_id("Manager").await;
    out_of_scope(
        &f.patch(&staff_path(1), &manager, &json!({"roleId": manager_role}))
            .await,
    );

    // Updating: only the part inside the scope is replaced.
    out_of_scope(
        &f.patch(&staff_path(1), &manager, &json!({"outletIds": [id(902)]}))
            .await,
    );
    out_of_scope(
        &f.patch(&staff_path(1), &manager, &json!({"hasAllOutlets": true}))
            .await,
    );
    let moved = f
        .patch(&staff_path(1), &manager, &json!({"outletIds": [id(903)]}))
        .await;
    assert_eq!(ok(&moved)["outletIds"], json!([id(903)]));
    assert_eq!(f.outlets_of(1).await, [id(902), id(903)]);
    assert_eq!(
        f.audit_values("staff.update").await,
        (
            Some(json!({"outletIds": [id(901), id(902)]})),
            Some(json!({"outletIds": [id(902), id(903)]}))
        )
    );
    // A result that works in no outlet is refused, and one that keeps an outlet of its own is not.
    invalid(
        &f.patch(&staff_path(10), &manager, &json!({"outletIds": []}))
            .await,
        "outletIds",
    );
    // The form sends both fields, and the empty list is its part of the result only.
    let form = json!({"hasAllOutlets": false, "outletIds": []});
    let kept = f.patch(&staff_path(1), &manager, &form).await;
    assert_eq!(ok(&kept)["outletIds"], json!([]));
    assert_eq!(f.outlets_of(1).await, [id(902)]);
    // Now Pia shares no outlet with the manager.
    not_found(&f.get(&staff_path(1), &manager).await);
    assert!(f.is_active(2).await);

    // The owner sees everything, and the outlets of a profile in full.
    assert_eq!(
        ok(&f.get(&staff_path(1), &owner).await)["outletIds"],
        json!([id(902)])
    );
}

#[tokio::test]
async fn a_manager_cannot_touch_a_profile_above_their_rights() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    let manager = f.add_staff(MANAGER_EMAIL, "Manager", &[]).await;
    let owner_role = f.role_id("Owner").await;
    let manager_role = f.role_id("Manager").await;
    let cashier = f.role_id("Cashier").await;
    // A role of the tenant that holds more than the Manager template.
    created(
        &f.post(
            ROLES,
            &owner,
            &json!({"id": id(700), "name": "Boss", "sourceRoleId": owner_role}),
        )
        .await,
    );
    f.add_profile(&owner, 1, "Rina", &owner_role, &[]).await;
    f.add_profile(&owner, 2, "Sinta", &id(700), &[]).await;
    f.add_profile(&manager, 3, "Tina", &cashier, &[]).await;
    let audit_before = f.count("audit_event").await;

    // A new profile, with an owner's role or any role above the manager's own rights.
    exceeds(
        &f.post(STAFF, &manager, &body(4, "Uli", &owner_role, &[]))
            .await,
    );
    exceeds(
        &f.post(STAFF, &manager, &body(4, "Uli", &id(700), &[]))
            .await,
    );
    // A profile that holds such a role, edited, moved, switched off or deleted.
    for number in [1, 2] {
        exceeds(
            &f.patch(&staff_path(number), &manager, &json!({"name": "Baru"}))
                .await,
        );
        exceeds(
            &f.patch(
                &staff_path(number),
                &manager,
                &json!({"roleId": manager_role}),
            )
            .await,
        );
        exceeds(&f.deactivate(&manager, number).await);
        exceeds(&f.delete(&staff_path(number), &manager).await);
    }
    // A profile moved into such a role.
    for role in [&owner_role, &id(700)] {
        exceeds(
            &f.patch(&staff_path(3), &manager, &json!({"roleId": role}))
                .await,
        );
    }
    // A deactivated owner cannot be brought back by a manager either.
    ok(&f.deactivate(&owner, 1).await);
    exceeds(&f.reactivate(&manager, 1).await);
    assert!(!f.is_active(1).await);
    assert_eq!(f.count("audit_event").await, audit_before + 1);

    // What is within the manager's rights is allowed.
    let moved = f
        .patch(&staff_path(3), &manager, &json!({"roleId": manager_role}))
        .await;
    assert_eq!(ok(&moved)["roleId"], manager_role);
    ok(&f.deactivate(&manager, 3).await);
    ok(&f.reactivate(&manager, 3).await);
    ok(&f.delete(&staff_path(3), &manager).await);
    // The owner may do all of it.
    ok(&f.reactivate(&owner, 1).await);
    let owner_moved = f
        .patch(&staff_path(2), &owner, &json!({"roleId": cashier}))
        .await;
    assert_eq!(ok(&owner_moved)["roleId"], cashier);
}

#[tokio::test]
async fn the_last_active_owner_cannot_be_deactivated_deleted_or_moved() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    let owner_role = f.role_id("Owner").await;
    let manager_role = f.role_id("Manager").await;
    let me = f.staff_id(BUSINESS).await;
    let me_path = format!("{STAFF}/{me}");

    last_owner(
        &f.post(&format!("{me_path}/deactivate"), &owner, &json!({}))
            .await,
    );
    last_owner(&f.delete(&me_path, &owner).await);
    last_owner(
        &f.patch(&me_path, &owner, &json!({"roleId": manager_role}))
            .await,
    );
    // Not an owner change: a rename and the same role are fine.
    ok(&f
        .patch(
            &me_path,
            &owner,
            &json!({"name": "Bu Siti", "roleId": owner_role}),
        )
        .await);
    assert_eq!(f.audit_entries("staff.deactivate").await, 0);

    // With a second active owner, either may go, but not both.
    f.add_profile(&owner, 1, "Rina", &owner_role, &[]).await;
    ok(&f.deactivate(&owner, 1).await);
    last_owner(
        &f.post(&format!("{me_path}/deactivate"), &owner, &json!({}))
            .await,
    );
    // A deactivated owner no longer counts, so it can be moved or deleted at once.
    ok(&f
        .patch(&staff_path(1), &owner, &json!({"roleId": manager_role}))
        .await);
    assert!(!f.is_active(1).await);
    ok(&f.delete(&staff_path(1), &owner).await);
    assert_eq!(f.count("staff").await, 1);
}

#[tokio::test]
async fn an_owner_profile_without_an_account_does_not_keep_the_tenant_owned() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    let owner_role = f.role_id("Owner").await;
    let manager_role = f.role_id("Manager").await;
    let me_path = format!("{STAFF}/{}", f.staff_id(BUSINESS).await);
    f.add_profile(&owner, 1, "Rina", &owner_role, &[]).await;

    last_owner(
        &f.post(&format!("{me_path}/deactivate"), &owner, &json!({}))
            .await,
    );
    last_owner(
        &f.patch(&me_path, &owner, &json!({"roleId": manager_role}))
            .await,
    );
    // The profile without an account never kept the tenant owned, so it may go.
    ok(&f.deactivate(&owner, 1).await);
}

#[tokio::test]
async fn the_only_owner_who_works_in_all_outlets_cannot_be_narrowed_or_removed() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 901, "Kedai 1").await;
    let manager_role = f.role_id("Manager").await;
    let me = f.staff_id(BUSINESS).await;
    let me_path = format!("{STAFF}/{me}");
    let narrow = json!({"hasAllOutlets": false, "outletIds": [id(901)]});

    last_owner(&f.patch(&me_path, &owner, &narrow).await);

    // A second Owner who works in one outlet only does not keep the catalogue and the settings
    // reachable, because those need all outlets.
    f.add_staff(OWNER2_EMAIL, "Owner", &[&id(901)]).await;
    let second_path = format!("{STAFF}/{}", f.staff_id(OWNER2_EMAIL).await);
    last_owner(&f.patch(&me_path, &owner, &narrow).await);
    last_owner(
        &f.patch(&me_path, &owner, &json!({"roleId": manager_role}))
            .await,
    );
    last_owner(
        &f.post(&format!("{me_path}/deactivate"), &owner, &json!({}))
            .await,
    );
    last_owner(&f.delete(&me_path, &owner).await);
    assert_eq!(
        ok(&f.get(&me_path, &owner).await)["hasAllOutlets"],
        json!(true)
    );

    // A second Owner in all outlets frees the first.
    ok(&f
        .patch(
            &second_path,
            &owner,
            &json!({"hasAllOutlets": true, "outletIds": []}),
        )
        .await);
    ok(&f.patch(&me_path, &owner, &narrow).await);
    // The second Owner is now the last one that works in all outlets.
    let second = f.sign_in(OWNER2_EMAIL).await;
    last_owner(
        &f.patch(
            &second_path,
            &second,
            &json!({"hasAllOutlets": false, "outletIds": [id(901)]}),
        )
        .await,
    );
}

#[tokio::test]
async fn a_tenant_with_no_owner_in_all_outlets_can_still_change_its_owners() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 901, "Kedai 1").await;
    let manager_role = f.role_id("Manager").await;
    let second = f.add_staff(OWNER2_EMAIL, "Owner", &[&id(901)]).await;
    let first = f.staff_id(BUSINESS).await;
    let first_path = format!("{STAFF}/{first}");
    let second_path = format!("{STAFF}/{}", f.staff_id(OWNER2_EMAIL).await);
    // Put the tenant in the state the earlier code allowed: both Owners work in one outlet.
    f.run(&format!(
        "update staff set has_all_outlets = false where id = '{first}';
         insert into staff_outlet (tenant_id, staff_id, outlet_id)
         select tenant_id, id, '{}' from staff where id = '{first}'",
        id(901),
    ))
    .await;

    ok(&f
        .patch(&second_path, &second, &json!({"name": "Rina S."}))
        .await);
    ok(&f
        .patch(&first_path, &second, &json!({"roleId": manager_role}))
        .await);
}

#[tokio::test]
async fn two_moves_of_the_two_owners_at_once_let_only_one_through() {
    let mut f = Fixture::signed_up().await;
    let first = f.sign_in(EMAIL).await;
    let second = f.add_staff(OWNER2_EMAIL, "Owner", &[]).await;
    let manager_role = f.role_id("Manager").await;
    let first_staff = f.staff_id(BUSINESS).await;
    let second_staff = f.staff_id(OWNER2_EMAIL).await;
    // Another transaction holds the Owner role, so both requests reach the check and wait there.
    let mut other = f
        .hold("select id from role where is_owner for no key update")
        .await;

    // Each owner moves their own profile, so the two requests share no staff row.
    let change = json!({"roleId": manager_role});
    let (first_path, second_path) = (
        format!("{STAFF}/{first_staff}"),
        format!("{STAFF}/{second_staff}"),
    );
    let demote_first = f.patch(&first_path, &first, &change);
    let demote_second = f.patch(&second_path, &second, &change);
    let (one, two, ()) = tokio::join!(demote_first, demote_second, commit_later(&mut other));

    let statuses = [one.status, two.status];
    assert!(statuses.contains(&StatusCode::OK), "{statuses:?}");
    let refused = if one.status == StatusCode::OK {
        &two
    } else {
        &one
    };
    last_owner(refused);
    let owners: i64 = f
        .scalar("select count(*) from staff s join role r on r.id = s.role_id where r.is_owner")
        .await;
    assert_eq!(owners, 1);
}

#[tokio::test]
async fn a_person_deactivated_while_their_write_waits_stays_deactivated() {
    let mut f = Fixture::signed_up().await;
    let manager = f.add_staff(MANAGER_EMAIL, "Manager", &[]).await;
    let staff = f.staff_id(MANAGER_EMAIL).await;
    let mut other = f
        .hold(&format!(
            "update staff set deactivated_at = now() where id = '{staff}'"
        ))
        .await;

    let (path, body) = (format!("{STAFF}/{staff}/reactivate"), json!({}));
    let (reply, ()) = tokio::join!(
        f.post(&path, &manager, &body),
        commit_once_waiting(&f, &mut other, 1)
    );
    assert_not_signed_in(&reply);
    let is_active: bool = f
        .scalar(&format!(
            "select deactivated_at is null from staff where id = '{staff}'"
        ))
        .await;
    assert!(!is_active);
}

#[tokio::test]
async fn a_session_that_ends_while_its_write_waits_writes_nothing() {
    let mut f = Fixture::signed_up().await;
    let manager = f.add_staff(MANAGER_EMAIL, "Manager", &[]).await;
    let staff = f.staff_id(MANAGER_EMAIL).await;
    let mut other = f.hold("select from staff for no key update").await;
    run(&mut other, "delete from credential").await;

    let (path, body) = (format!("{STAFF}/{staff}"), json!({"name": "Dewi"}));
    let (reply, ()) = tokio::join!(
        f.patch(&path, &manager, &body),
        commit_once_waiting(&f, &mut other, 1)
    );
    assert_not_signed_in(&reply);
    assert_eq!(f.staff_id(MANAGER_EMAIL).await, staff);
}

#[tokio::test]
async fn a_person_demoted_while_their_write_waits_does_not_get_the_role_back() {
    let mut f = Fixture::signed_up().await;
    let manager = f.add_staff(MANAGER_EMAIL, "Manager", &[]).await;
    let staff = f.staff_id(MANAGER_EMAIL).await;
    let manager_role = f.role_id("Manager").await;
    let cashier_role = f.role_id("Cashier").await;
    let mut other = f
        .hold(&format!(
            "update staff set role_id = '{cashier_role}' where id = '{staff}'"
        ))
        .await;

    let (path, body) = (format!("{STAFF}/{staff}"), json!({"roleId": manager_role}));
    let (reply, ()) = tokio::join!(
        f.patch(&path, &manager, &body),
        commit_once_waiting(&f, &mut other, 1)
    );
    denied(&reply);
    let role: String = f
        .scalar(&format!(
            "select role_id::text from staff where id = '{staff}'"
        ))
        .await;
    assert_eq!(role, cashier_role);
}

#[tokio::test]
async fn a_permission_cut_from_the_role_of_the_caller_counts_in_a_write_that_waits() {
    let mut f = Fixture::signed_up().await;
    let manager = f.add_staff(MANAGER_EMAIL, "Manager", &[]).await;
    let cashier_role = f.role_id("Cashier").await;
    let before = f.count("staff").await;

    // The first cut leaves the manager without a permission of the Cashier role, and the second
    // without the one that the write needs.
    for (permission, code) in [("sales.sell", "E-130005"), ("staff.manage", "E-110011")] {
        let mut other = f
            .hold(&format!(
                "update role set permissions = array_remove(permissions, '{permission}')
                 where name = 'Manager'"
            ))
            .await;
        let body = body(1, "Agus", &cashier_role, &[]);
        let (reply, ()) = tokio::join!(
            f.post(STAFF, &manager, &body),
            commit_once_waiting(&f, &mut other, 1)
        );
        assert_error(&reply, StatusCode::FORBIDDEN, code, "_root");
    }
    assert_eq!(f.count("staff").await, before);
}

#[tokio::test]
async fn of_two_managers_who_deactivate_each_other_at_once_one_wins() {
    let mut f = Fixture::signed_up().await;
    let first = f.add_staff(MANAGER_EMAIL, "Manager", &[]).await;
    let second = f.add_staff(OTHER_EMAIL, "Manager", &[]).await;
    let first_path = format!("{STAFF}/{}/deactivate", f.staff_id(MANAGER_EMAIL).await);
    let second_path = format!("{STAFF}/{}/deactivate", f.staff_id(OTHER_EMAIL).await);
    // Both requests wait for their first lock, so they take their locks at the same time.
    let mut other = f.hold("select from staff for no key update").await;

    let body = json!({});
    let (one, two, ()) = tokio::join!(
        f.post(&second_path, &first, &body),
        f.post(&first_path, &second, &body),
        commit_once_waiting(&f, &mut other, 2)
    );
    let (won, refused) = if one.status == StatusCode::OK {
        (one, two)
    } else {
        (two, one)
    };
    assert_eq!(ok(&won)["isActive"], false);
    assert_not_signed_in(&refused);
}

// What the owner app keeps after a sign-in.
async fn app_tokens(f: &Fixture, email: &str) -> (String, String) {
    let reply = post_json(
        &f.app,
        APP_SIGN_IN,
        json!({"email": email, "password": PASSWORD}),
    )
    .await;
    let result = ok(&reply);
    (
        result["accessToken"].as_str().unwrap().to_owned(),
        result["refreshToken"].as_str().unwrap().to_owned(),
    )
}

// The session cookie, the access token and the refresh token of a person no longer work.
async fn assert_cut_off(f: &Fixture, session: &SignedIn, access: &str, refresh: &str) {
    assert_not_signed_in(&f.get(GET_SESSION, session).await);
    assert_not_signed_in(&send(&f.app, bearer(Method::GET, GET_SESSION, access)).await);
    assert_error(
        &post_json(&f.app, REFRESH, json!({"refreshToken": refresh})).await,
        StatusCode::UNAUTHORIZED,
        "E-110012",
        "_root",
    );
}

#[tokio::test]
async fn a_deactivation_ends_every_session_and_token_and_blocks_sign_in_until_reactivation() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    let manager = f.add_staff(MANAGER_EMAIL, "Manager", &[]).await;
    let (access, refresh) = app_tokens(&f, MANAGER_EMAIL).await;
    let staff = f.staff_id(MANAGER_EMAIL).await;
    assert_eq!(
        ok(&f.get(GET_SESSION, &manager).await)["email"],
        MANAGER_EMAIL
    );
    let live = send(&f.app, bearer(Method::GET, GET_SESSION, &access)).await;
    assert_eq!(ok(&live)["email"], MANAGER_EMAIL);

    let deactivated = f
        .post(&format!("{STAFF}/{staff}/deactivate"), &owner, &json!({}))
        .await;
    assert_eq!(ok(&deactivated)["isActive"], false);
    assert_eq!(ok(&deactivated)["hasBackOfficeAccess"], true);

    assert_cut_off(&f, &manager, &access, &refresh).await;
    let credentials: i64 = f.count("credential").await;
    // Only the owner's session is left.
    assert_eq!(credentials, 1);

    // A new sign-in fails exactly like one with an unknown email.
    let unknown = post_json(
        &f.app,
        SIGN_IN,
        json!({"email": "nobody@warungsiti.example", "password": PASSWORD}),
    )
    .await;
    assert_sign_in_refused(&unknown);
    let web = post_json(
        &f.app,
        SIGN_IN,
        json!({"email": MANAGER_EMAIL, "password": PASSWORD}),
    )
    .await;
    assert_sign_in_refused(&web);
    assert_eq!((web.status, &web.body), (unknown.status, &unknown.body));
    let app = post_json(
        &f.app,
        APP_SIGN_IN,
        json!({"email": MANAGER_EMAIL, "password": PASSWORD}),
    )
    .await;
    assert_sign_in_refused(&app);
    assert_eq!(app.body, unknown.body);
    // The failed tries do not lock the account: a wrong password is the only thing that counts.
    let wrong = post_json(
        &f.app,
        SIGN_IN,
        json!({"email": MANAGER_EMAIL, "password": WRONG_PASSWORD}),
    )
    .await;
    assert_eq!(wrong.body, unknown.body);

    let reactivated = f
        .post(&format!("{STAFF}/{staff}/reactivate"), &owner, &json!({}))
        .await;
    assert_eq!(ok(&reactivated)["isActive"], true);
    // The earlier session and tokens stay dead, and the person signs in again.
    assert_cut_off(&f, &manager, &access, &refresh).await;
    let again = f.sign_in(MANAGER_EMAIL).await;
    assert_eq!(
        ok(&f.get(GET_SESSION, &again).await)["email"],
        MANAGER_EMAIL
    );
    let (fresh, _) = app_tokens(&f, MANAGER_EMAIL).await;
    let renewed = send(&f.app, bearer(Method::GET, GET_SESSION, &fresh)).await;
    ok(&renewed);
}

#[tokio::test]
async fn a_deactivation_ends_the_live_enrolment_codes_the_profile_made() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 901, "Kedai 1").await;
    let manager = f.add_staff(MANAGER_EMAIL, "Manager", &[]).await;
    let staff = f.staff_id(MANAGER_EMAIL).await;
    let till = f.code(&owner, 901, None).await;
    let device = Enrolled::of(&f.enrol(&till, &KEY_A, None).await).device;
    let (first, second, spent) = (
        f.code(&manager, 901, None).await,
        f.code(&manager, 901, Some(&device)).await,
        f.code(&manager, 901, None).await,
    );
    let owners = f.code(&owner, 901, None).await;
    created(&f.enrol(&spent, &KEY_B, None).await);
    // Two of the three codes are live, and the third was used.
    assert_eq!(f.live_codes_of(&staff).await, 2);

    ok(&f
        .post(&format!("{STAFF}/{staff}/deactivate"), &owner, &json!({}))
        .await);
    assert_eq!(f.live_codes_of(&staff).await, 0);
    invalid_code(&f.enrol(&first, &KEY_B, None).await);
    // A code that re-enrols a device ends too, and the code of someone else still works.
    invalid_code(&f.enrol(&second, &KEY_B, Some(&device)).await);
    created(&f.enrol(&owners, &KEY_B, None).await);
}

#[tokio::test]
async fn a_deactivation_waits_for_a_refresh_that_holds_the_account() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    let manager = f.add_staff(MANAGER_EMAIL, "Manager", &[]).await;
    let (access, refresh) = app_tokens(&f, MANAGER_EMAIL).await;
    let staff = f.staff_id(MANAGER_EMAIL).await;
    // A refresh takes this lock before it issues a pair, so a deactivation has to wait for it and
    // then removes the pair as well.
    let mut other = f
        .hold(&format!(
            "select id from account where email = '{MANAGER_EMAIL}' for share"
        ))
        .await;

    let started = Instant::now();
    let deactivate = async {
        f.post(&format!("{STAFF}/{staff}/deactivate"), &owner, &json!({}))
            .await
    };
    let (reply, ()) = tokio::join!(deactivate, commit_later(&mut other));
    assert!(started.elapsed() >= Duration::from_millis(250));
    assert_eq!(ok(&reply)["isActive"], false);
    assert_cut_off(&f, &manager, &access, &refresh).await;
}

#[tokio::test]
async fn deactivate_and_reactivate_repeat_safely_and_only_deactivate_works_in_a_read_only_tenant() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    let cashier = f.role_id("Cashier").await;
    f.add_outlet(&owner, 901, "Kedai 1").await;
    f.add_profile(&owner, 1, "Agus", &cashier, &[901]).await;
    f.add_profile(&owner, 2, "Budi", &cashier, &[901]).await;

    let first = f.deactivate(&owner, 1).await;
    assert_eq!(ok(&first)["isActive"], false);
    let repeat = f.deactivate(&owner, 1).await;
    assert_eq!(ok(&repeat)["isActive"], false);
    assert_eq!(f.audit_entries("staff.deactivate").await, 1);
    assert_eq!(
        f.audit_values("staff.deactivate").await,
        (
            Some(json!({"isActive": true})),
            Some(json!({"isActive": false}))
        )
    );
    // The role and the outlets stay.
    assert_eq!(ok(&first)["roleId"], cashier);
    assert_eq!(f.outlets_of(1).await, [id(901)]);

    let back = f.reactivate(&owner, 1).await;
    assert_eq!(ok(&back)["isActive"], true);
    let repeat = f.reactivate(&owner, 1).await;
    assert_eq!(ok(&repeat)["isActive"], true);
    assert_eq!(f.audit_entries("staff.reactivate").await, 1);
    assert_eq!(
        f.audit_values("staff.reactivate").await,
        (
            Some(json!({"isActive": false})),
            Some(json!({"isActive": true}))
        )
    );

    f.run("update subscription set trial_ends_at = now() - interval '8 days'")
        .await;
    let audit_before = f.count("audit_event").await;
    let read_only = |reply: &Reply| assert_error(reply, StatusCode::FORBIDDEN, "E-100010", "_root");
    read_only(
        &f.post(STAFF, &owner, &body(3, "Citra", &cashier, &[901]))
            .await,
    );
    read_only(
        &f.patch(&staff_path(2), &owner, &json!({"name": "Baru"}))
            .await,
    );
    read_only(&f.delete(&staff_path(2), &owner).await);
    assert_eq!(f.count("audit_event").await, audit_before);
    // Reads stay open, and so does switching a person off.
    assert_eq!(ok(&f.get(&staff_path(2), &owner).await)["name"], "Budi");
    let locked = f.deactivate(&owner, 2).await;
    assert_eq!(ok(&locked)["isActive"], false);
    read_only(&f.reactivate(&owner, 2).await);
    assert!(!f.is_active(2).await);
}

#[tokio::test]
async fn only_a_profile_that_no_record_names_is_deleted() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_staff(MANAGER_EMAIL, "Manager", &[]).await;
    f.add_outlet(&owner, 901, "Kedai 1").await;
    let cashier = f.role_id("Cashier").await;
    f.add_profile(&owner, 1, "Agus", &cashier, &[901]).await;
    f.add_profile(&owner, 2, "Budi", &cashier, &[901]).await;

    let gone = f.delete(&staff_path(1), &owner).await;
    assert_eq!(ok(&gone), &Value::Null);
    not_found(&f.get(&staff_path(1), &owner).await);
    assert_eq!(f.outlets_of(1).await, Vec::<String>::new());
    assert_eq!(f.audit_entries("staff.delete").await, 1);
    assert_eq!(
        f.audit_values("staff.delete").await,
        (
            Some(json!({
                "name": "Agus",
                "roleId": cashier,
                "hasAllOutlets": false,
                "outletIds": [id(901)],
            })),
            None
        )
    );
    not_found(&f.delete(&staff_path(1), &owner).await);

    // An audit entry made by the profile names it.
    f.run(&format!(
        "insert into audit_event (tenant_id, actor_staff_id, action, entity_type, entity_id)
         select tenant_id, id, 'shift.open', 'shift', gen_random_uuid()
         from staff where id = '{}'",
        id(2)
    ))
    .await;
    let named = f.delete(&staff_path(2), &owner).await;
    assert_error(&named, StatusCode::CONFLICT, "E-160004", "_root");
    assert_eq!(ok(&f.get(&staff_path(2), &owner).await)["name"], "Budi");
    assert_eq!(f.outlets_of(2).await, [id(901)]);
    assert_eq!(f.audit_entries("staff.delete").await, 1);

    // A linked account names it too, and the way out is to deactivate.
    let manager = f.staff_id(MANAGER_EMAIL).await;
    assert_error(
        &f.delete(&format!("{STAFF}/{manager}"), &owner).await,
        StatusCode::CONFLICT,
        "E-160004",
        "_root",
    );
    assert_error(
        &f.delete("/staff/x", &owner).await,
        StatusCode::BAD_REQUEST,
        "E-100008",
        "staffId",
    );
}

#[tokio::test]
async fn an_archived_outlet_can_stay_on_a_profile_but_cannot_be_added() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    let cashier = f.role_id("Cashier").await;
    f.add_outlet(&owner, 901, "Kedai 1").await;
    f.add_outlet(&owner, 902, "Kedai 2").await;
    f.add_profile(&owner, 1, "Agus", &cashier, &[901, 902])
        .await;
    f.add_profile(&owner, 2, "Budi", &cashier, &[902]).await;
    ok(&f
        .post(
            &format!("{OUTLETS}/{}/archive", id(901)),
            &owner,
            &json!({}),
        )
        .await);

    let conflict = |reply: &Reply| assert_error(reply, StatusCode::CONFLICT, "E-180004", "_root");
    // A profile that holds the archived outlet is renamed, and keeps it when the list repeats it.
    let renamed = f
        .patch(&staff_path(1), &owner, &json!({"name": "Agus S."}))
        .await;
    assert_eq!(ok(&renamed)["outletIds"], json!([id(901), id(902)]));
    ok(&f
        .patch(
            &staff_path(1),
            &owner,
            &json!({"outletIds": [id(901), id(902)]}),
        )
        .await);
    // An archived outlet is not added to another profile, nor to a new one.
    conflict(
        &f.patch(
            &staff_path(2),
            &owner,
            &json!({"outletIds": [id(901), id(902)]}),
        )
        .await,
    );
    conflict(
        &f.post(STAFF, &owner, &body(3, "Citra", &cashier, &[901]))
            .await,
    );
    assert_eq!(f.outlets_of(2).await, [id(902)]);
    assert_eq!(f.count("staff").await, 3);
    // It may be taken away, and then it is an addition if it comes back.
    ok(&f
        .patch(&staff_path(1), &owner, &json!({"outletIds": [id(902)]}))
        .await);
    conflict(
        &f.patch(
            &staff_path(1),
            &owner,
            &json!({"outletIds": [id(901), id(902)]}),
        )
        .await,
    );
    let fresh = f
        .post(STAFF, &owner, &body(3, "Citra", &cashier, &[902]))
        .await;
    created(&fresh);
}

#[tokio::test]
async fn an_assignment_waits_for_an_archive_in_flight_and_then_answers_e_180004() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    let cashier = f.role_id("Cashier").await;
    f.add_outlet(&owner, 901, "Kedai 1").await;
    f.add_outlet(&owner, 902, "Kedai 2").await;
    f.add_profile(&owner, 1, "Agus", &cashier, &[902]).await;
    // Another transaction archives the outlet and has not committed yet.
    let mut other = f
        .hold(&format!(
            "update outlet set archived_at = now() where id = '{}'",
            id(901)
        ))
        .await;

    let patch = async {
        f.patch(&staff_path(1), &owner, &json!({"outletIds": [id(901)]}))
            .await
    };
    let create = async {
        f.post(STAFF, &owner, &body(2, "Budi", &cashier, &[901]))
            .await
    };
    let (patched, made, ()) = tokio::join!(patch, create, commit_later(&mut other));
    assert_error(&patched, StatusCode::CONFLICT, "E-180004", "_root");
    assert_error(&made, StatusCode::CONFLICT, "E-180004", "_root");
    assert_eq!(f.outlets_of(1).await, [id(902)]);
    assert_eq!(f.count("staff").await, 2);
}

#[tokio::test]
async fn a_role_deleted_while_a_write_runs_answers_e_130003() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    let cashier = f.role_id("Cashier").await;
    for (number, name) in [(701, "Temp"), (702, "Spare")] {
        let clone = json!({"id": id(number), "name": name, "sourceRoleId": cashier});
        created(&f.post(ROLES, &owner, &clone).await);
    }
    f.add_profile(&owner, 1, "Agus", &cashier, &[]).await;

    // No profile holds either role, so another transaction may delete it. The write reads the role
    // before that commits, and the key to the role is what refuses it afterwards.
    let mut other = f
        .hold(&format!("delete from role where id = '{}'", id(701)))
        .await;
    let make = async { f.post(STAFF, &owner, &body(2, "Budi", &id(701), &[])).await };
    let (made, ()) = tokio::join!(make, commit_later(&mut other));
    assert_error(&made, StatusCode::NOT_FOUND, "E-130003", "_root");
    assert_eq!(f.count("staff").await, 2);

    let mut other = f
        .hold(&format!("delete from role where id = '{}'", id(702)))
        .await;
    let patch = async {
        f.patch(&staff_path(1), &owner, &json!({"roleId": id(702)}))
            .await
    };
    let (patched, ()) = tokio::join!(patch, commit_later(&mut other));
    assert_error(&patched, StatusCode::NOT_FOUND, "E-130003", "_root");
    assert_eq!(ok(&f.get(&staff_path(1), &owner).await)["roleId"], cashier);
}

#[tokio::test]
async fn an_update_changes_only_what_differs_and_records_the_changed_fields() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    let cashier = f.role_id("Cashier").await;
    let manager = f.role_id("Manager").await;
    f.add_outlet(&owner, 901, "Kedai 1").await;
    f.add_outlet(&owner, 902, "Kedai 2").await;
    f.add_profile(&owner, 1, "Agus", &cashier, &[901]).await;

    // The same values, and null or absent fields, change nothing and record nothing.
    for change in [
        json!({}),
        json!({"name": "Agus", "roleId": cashier, "hasAllOutlets": false}),
        json!({"name": null, "roleId": null, "hasAllOutlets": null, "outletIds": null}),
        json!({"outletIds": [id(901)]}),
    ] {
        ok(&f.patch(&staff_path(1), &owner, &change).await);
    }
    assert_eq!(f.audit_entries("staff.update").await, 0);

    let both = f
        .patch(
            &staff_path(1),
            &owner,
            &json!({"name": "Agus S.", "roleId": manager}),
        )
        .await;
    assert_eq!(ok(&both)["name"], "Agus S.");
    assert_eq!(ok(&both)["roleId"], manager);
    assert_eq!(
        f.audit_values("staff.update").await,
        (
            Some(json!({"name": "Agus", "roleId": cashier})),
            Some(json!({"name": "Agus S.", "roleId": manager}))
        )
    );

    let outlets = f
        .patch(
            &staff_path(1),
            &owner,
            &json!({"outletIds": [id(902), id(901)]}),
        )
        .await;
    assert_eq!(ok(&outlets)["outletIds"], json!([id(901), id(902)]));
    assert_eq!(
        f.audit_values("staff.update").await,
        (
            Some(json!({"outletIds": [id(901)]})),
            Some(json!({"outletIds": [id(901), id(902)]}))
        )
    );

    // To all outlets and back: the list goes with the flag.
    let every = f
        .patch(&staff_path(1), &owner, &json!({"hasAllOutlets": true}))
        .await;
    assert_eq!(ok(&every)["hasAllOutlets"], true);
    assert_eq!(ok(&every)["outletIds"], json!([]));
    assert_eq!(f.outlets_of(1).await, Vec::<String>::new());
    assert_eq!(
        f.audit_values("staff.update").await,
        (
            Some(json!({"hasAllOutlets": false, "outletIds": [id(901), id(902)]})),
            Some(json!({"hasAllOutlets": true, "outletIds": []}))
        )
    );
    let some = f
        .patch(
            &staff_path(1),
            &owner,
            &json!({"hasAllOutlets": false, "outletIds": [id(902)]}),
        )
        .await;
    assert_eq!(ok(&some)["outletIds"], json!([id(902)]));
    assert_eq!(f.audit_entries("staff.update").await, 4);
    assert_eq!(f.outlets_of(1).await, [id(902)]);
}

#[tokio::test]
async fn an_outlet_change_moves_updated_at() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    let cashier = f.role_id("Cashier").await;
    f.add_outlet(&owner, 901, "Kedai 1").await;
    f.add_outlet(&owner, 902, "Kedai 2").await;
    let before = f.add_profile(&owner, 1, "Agus", &cashier, &[901]).await;
    tokio::time::sleep(Duration::from_millis(5)).await;
    let after = f
        .patch(
            &staff_path(1),
            &owner,
            &json!({"outletIds": [id(901), id(902)]}),
        )
        .await;
    assert_ne!(ok(&after)["updatedAt"], before["updatedAt"]);
}

#[tokio::test]
async fn a_repeat_create_after_its_outlet_was_archived_answers_200() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    let cashier = f.role_id("Cashier").await;
    f.add_outlet(&owner, 901, "Kedai 1").await;
    f.add_profile(&owner, 1, "Agus", &cashier, &[901]).await;
    ok(&f
        .post(
            &format!("{OUTLETS}/{}/archive", id(901)),
            &owner,
            &json!({}),
        )
        .await);
    let repeat = f
        .post(STAFF, &owner, &body(1, "Agus", &cashier, &[901]))
        .await;
    assert_eq!(ok(&repeat)["id"], id(1));
}

#[tokio::test]
async fn a_create_reports_an_unknown_outlet_at_its_position_in_the_request() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    let cashier = f.role_id("Cashier").await;
    f.add_outlet(&owner, 902, "Kedai 2").await;

    // Sorted, the unknown outlet 901 would come first.
    invalid(
        &f.post(STAFF, &owner, &body(1, "Agus", &cashier, &[902, 901]))
            .await,
        "outletIds.1",
    );
    assert_eq!(f.count("staff").await, 1);
}

#[tokio::test]
async fn another_tenants_records_are_not_found_and_ids_repeat_across_tenants() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    sign_up(&f.app, &mut f.inbox, OTHER_EMAIL).await;
    let other = f.sign_in(OTHER_EMAIL).await;
    f.add_outlet(&other, 901, "Kedai Budi").await;
    let other_role: String = f
        .scalar(&format!(
            "select r.id::text from role r join account a on a.tenant_id = r.tenant_id
             where a.email = '{OTHER_EMAIL}' and r.name = 'Cashier'"
        ))
        .await;
    f.add_profile(&other, 1, "Budi", &other_role, &[901]).await;

    not_found(&f.get(&staff_path(1), &owner).await);
    not_found(
        &f.patch(&staff_path(1), &owner, &json!({"name": "Baru"}))
            .await,
    );
    not_found(&f.deactivate(&owner, 1).await);
    not_found(&f.reactivate(&owner, 1).await);
    not_found(&f.delete(&staff_path(1), &owner).await);
    assert_eq!(ok(&f.get(&staff_path(1), &other).await)["name"], "Budi");
    assert_eq!(ok(&f.get(STAFF, &owner).await).as_array().unwrap().len(), 1);

    // Its role and its outlet do not exist for this tenant either.
    invalid(
        &f.post(STAFF, &owner, &body(2, "Citra", &other_role, &[]))
            .await,
        "roleId",
    );
    let cashier = f.role_id("Cashier").await;
    invalid(
        &f.post(STAFF, &owner, &body(2, "Citra", &cashier, &[901]))
            .await,
        "outletIds.0",
    );
    // The key of a profile is its tenant and its id.
    let same = f
        .post(STAFF, &owner, &body(1, "Citra", &cashier, &[]))
        .await;
    assert_eq!(created(&same)["name"], "Citra");
    assert_eq!(ok(&f.get(&staff_path(1), &other).await)["name"], "Budi");
}

#[tokio::test]
async fn the_routes_need_the_session_cookie_the_csrf_token_and_the_permission() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    let cashier = f.add_staff(CASHIER_EMAIL, "Cashier", &[]).await;
    let (access, _) = app_tokens(&f, EMAIL).await;
    let item = staff_path(1);
    let deactivate = action_path(1, "deactivate");
    let reactivate = action_path(1, "reactivate");
    let pin = action_path(1, "pin");

    for (method, uri) in [
        (Method::GET, STAFF),
        (Method::POST, STAFF),
        (Method::GET, item.as_str()),
        (Method::PATCH, item.as_str()),
        (Method::DELETE, item.as_str()),
        (Method::POST, deactivate.as_str()),
        (Method::POST, reactivate.as_str()),
        (Method::PUT, pin.as_str()),
    ] {
        assert_not_signed_in(&send(&f.app, request(method.clone(), uri, None, None)).await);
        // The owner app has no access to the staff.
        assert_not_signed_in(&send(&f.app, bearer(method.clone(), uri, &access)).await);
        if method != Method::GET {
            let reply = send(
                &f.app,
                request(method.clone(), uri, Some(&owner.cookie), Some("wrong")),
            )
            .await;
            assert_error(&reply, StatusCode::FORBIDDEN, "E-110007", "_root");
        }
        // The cashier template holds neither staff.view nor staff.manage.
        let reply = f.call(method, uri, &cashier, Some(&json!({}))).await;
        assert_error(&reply, StatusCode::FORBIDDEN, "E-110011", "_root");
    }
    assert_eq!(f.audit_entries("staff.delete").await, 0);
}

// The deactivation deletes the credentials, and every lookup checks the profile as well, so a
// token that outlived the delete would still be refused.
#[tokio::test]
async fn a_deactivated_profile_fails_every_lookup_even_with_a_live_credential() {
    let mut f = Fixture::signed_up().await;
    let manager = f.add_staff(MANAGER_EMAIL, "Manager", &[]).await;
    let (access, refresh) = app_tokens(&f, MANAGER_EMAIL).await;

    f.run(&format!(
        "update staff set deactivated_at = now() where name = '{MANAGER_EMAIL}'"
    ))
    .await;
    assert_cut_off(&f, &manager, &access, &refresh).await;
    assert_eq!(f.count("credential").await, 3);

    // The refusal came from the profile and nothing else: the same credentials work again.
    f.run(&format!(
        "update staff set deactivated_at = null where name = '{MANAGER_EMAIL}'"
    ))
    .await;
    assert_eq!(
        ok(&f.get(GET_SESSION, &manager).await)["email"],
        MANAGER_EMAIL
    );
    ok(&send(&f.app, bearer(Method::GET, GET_SESSION, &access)).await);
    ok(&post_json(&f.app, REFRESH, json!({"refreshToken": refresh})).await);
}
