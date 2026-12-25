// The staff that a person changes on a till (`docs/contract/staff.md`, "Operations"): what the audit
// log says about it, whom a person sees there, and what only the back office does. What a till needs
// to act for a person at all is in `till_staff.rs`.

use axum::http::StatusCode;
use serde_json::{Value, json};

use crate::common::{
    GET_SESSION, Reply, assert_error, bad_body, denied,
    device::{KEY_A, KEY_B},
    fixture::{column, commit_once_waiting, created, id, ok},
    out_of_scope, run,
    sync::{first_cursor, outlet_changes},
    till::{Call, Shop, done, manager_role, not_on_this_till, patch, post, put, shop, staff_of},
};

const STAFF: &str = "/staff";
const MANAGER: u32 = 42;
const USER_EMAIL: &str = "dewi@warungsiti.example";

fn staff_path(staff: &str) -> String {
    format!("{STAFF}/{staff}")
}

fn create(number: u32, role: &str, outlets: &[u32]) -> Call {
    let outlet_ids: Vec<String> = outlets.iter().map(|outlet| id(*outlet)).collect();
    let body = json!({
        "id": id(number), "name": format!("Profile {number}"), "roleId": role,
        "hasAllOutlets": outlets.is_empty(), "outletIds": outlet_ids,
    });
    post(STAFF.to_owned(), body, "staff.create")
}

fn update(staff: &str, body: Value) -> Call {
    patch(staff_path(staff), body, "staff.update")
}

fn new_pin(staff: &str) -> Call {
    let body = json!({"pin": "739164"});
    put(format!("{STAFF}/{staff}/pin"), body, "staff.pin_set")
}

fn deactivate(staff: &str) -> Call {
    let path = format!("{STAFF}/{staff}/deactivate");
    Call {
        body: None,
        ..post(path, Value::Null, "staff.deactivate")
    }
}

// Every change that a till makes to a profile. The role is a new one for it.
fn changes(staff: &str, new_role: &str) -> [Call; 4] {
    [
        update(staff, json!({"name": "Agus"})),
        update(staff, json!({"roleId": new_role})),
        new_pin(staff),
        deactivate(staff),
    ]
}

fn missing(reply: &Reply) {
    assert_error(reply, StatusCode::NOT_FOUND, "E-160001", "_root");
}

fn exceeds(reply: &Reply) {
    assert_error(reply, StatusCode::FORBIDDEN, "E-130005", "_root");
}

impl Shop {
    // What a write of staff changes, and the length of the audit log.
    async fn staff_rows(&mut self) -> String {
        self.f
            .scalar(
                "select concat_ws(' ',
                     (select string_agg(concat_ws('/', id, name, role_id, has_all_outlets,
                                                  deactivated_at, pin_verifier, lock_state), ' '
                                        order by id) from staff),
                     (select string_agg(concat_ws('/', staff_id, outlet_id), ' '
                                        order by staff_id, outlet_id) from staff_outlet),
                     (select count(*) from audit_event))",
            )
            .await
    }
}

#[tokio::test]
async fn a_manager_changes_staff_on_a_till_and_every_record_names_the_person_and_the_till() {
    let mut s = shop().await;
    let manager = s.profile(MANAGER, "Manager", &[1]).await;
    let (cashiers, managers) = (s.f.role_id("Cashier").await, s.f.role_id("Manager").await);
    let next_till = s.f.till(&s.owner, 1, &KEY_B).await;
    let far_till = s.f.till(&s.owner, 2, &KEY_B).await;
    let mut cursor = first_cursor(&s.f, &next_till).await;
    let far_cursor = first_cursor(&s.f, &far_till).await;
    let proof = s.till.acts_for(&manager, &KEY_A);
    let by_both = (json!(manager), json!(s.till.device.device));

    let agus = id(500);
    let of_agus = s.till.acts_for(&agus, &KEY_A);
    let renamed = json!({"name": "Agus", "roleId": managers});
    // Each call, and what the new staff member then gets on the till: nothing without a PIN, and
    // the staff list only as a manager.
    for (call, then) in [
        (create(500, &cashiers, &[1]), "E-160007"),
        (new_pin(&agus), "E-110011"),
        (update(&agus, renamed), "OK"),
        (deactivate(&agus), "E-160007"),
    ] {
        let reply = s.by_till(&call, Some(&proof)).await;
        assert!(done(&reply), "{} {}", call.path, reply.body);
        let action = call.action.unwrap();
        assert_eq!(s.actors(action).await, by_both, "{action}");

        let (pulled, next) = outlet_changes(&s.f, &next_till, &cursor).await;
        cursor = next;
        assert_eq!(column(&json!(pulled), "id"), [agus.as_str()], "{action}");
        let gone = action == "staff.deactivate";
        assert_eq!(pulled[0]["action"] == "delete", gone, "{action}");

        let read = s.read_by_till(STAFF, Some(&of_agus)).await;
        let code = read.body["errors"][0]["code"].as_str().unwrap_or("OK");
        assert_eq!(code, then, "{action}");
    }
    let (elsewhere, _) = outlet_changes(&s.f, &far_till, &far_cursor).await;
    assert!(elsewhere.is_empty(), "{elsewhere:?}");

    let stored = s.f.get(&staff_path(&agus), &s.owner).await;
    let stored = ok(&stored);
    assert_eq!(
        (&stored["name"], &stored["roleId"], &stored["isActive"]),
        (&json!("Agus"), &json!(managers), &json!(false))
    );
    assert_eq!(stored["outletIds"], json!([id(1)]));

    // A till that got no answer sends the call again, and nothing is made or recorded twice.
    let rows = s.staff_rows().await;
    for call in [create(500, &cashiers, &[1]), deactivate(&agus)] {
        ok(&s.by_till(&call, Some(&proof)).await);
    }
    assert_eq!(s.staff_rows().await, rows);
}

#[tokio::test]
async fn a_person_on_a_till_sees_the_staff_that_a_user_of_its_outlet_alone_sees() {
    let mut s = shop().await;
    let of_outlet = s.profile(MANAGER, "Manager", &[1]).await;
    let of_both = s.profile(43, "Manager", &[1, 2]).await;
    let of_all = s.profile(44, "Manager", &[]).await;
    let far = s.profile(45, "Cashier", &[2]).await;
    let owner = s.owner_on_till().await;
    let first = id(1);
    let user =
        s.f.add_staff(USER_EMAIL, "Manager", &[first.as_str()])
            .await;
    let cashiers = s.f.role_id("Cashier").await;
    let rows = s.staff_rows().await;

    let mut seen = [
        s.cashier.clone(),
        of_outlet.clone(),
        of_both.clone(),
        staff_of(&user),
    ];
    seen.sort();
    for staff in [&of_outlet, &of_both, &of_all, &owner] {
        let proof = s.till.acts_for(staff, &KEY_A);
        for path in [
            STAFF.to_owned(),
            format!("{STAFF}?outletId={first}&isActive=true&sort=-createdAt"),
            format!("{STAFF}?search=profile&pageSize=1&page=2"),
            staff_path(&of_both),
        ] {
            let by_till = s.read_by_till(&path, Some(&proof)).await;
            ok(&by_till);
            assert_eq!(by_till.body, s.f.get(&path, &user).await.body, "{path}");
        }
        let list = s.read_by_till(STAFF, Some(&proof)).await;
        let mut listed = column(ok(&list), "id");
        listed.sort_unstable();
        assert_eq!(listed, seen);
        assert_eq!(list.body["meta"]["total"], 4);
        let both = s.read_by_till(&staff_path(&of_both), Some(&proof)).await;
        assert_eq!(ok(&both)["outletIds"], json!([first]));

        let elsewhere = format!("{STAFF}?outletId={}", id(2));
        out_of_scope(&s.read_by_till(&elsewhere, Some(&proof)).await);
        for hidden in [&of_all, &owner, &far] {
            missing(&s.read_by_till(&staff_path(hidden), Some(&proof)).await);
            for call in changes(hidden, &cashiers) {
                missing(&s.by_till(&call, Some(&proof)).await);
            }
        }
    }
    assert_eq!(s.staff_rows().await, rows);
}

#[tokio::test]
async fn a_till_gives_nobody_an_outlet_but_its_own() {
    let mut s = shop().await;
    let of_outlet = s.profile(MANAGER, "Manager", &[1]).await;
    let of_both = s.profile(43, "Manager", &[1, 2]).await;
    let of_all = s.profile(44, "Manager", &[]).await;
    let owner = s.owner_on_till().await;
    let cashiers = s.f.role_id("Cashier").await;
    let rows = s.staff_rows().await;

    for staff in [&of_outlet, &of_both, &of_all, &owner] {
        let proof = s.till.acts_for(staff, &KEY_A);
        for outlets in [&[2][..], &[1, 2], &[]] {
            let call = create(500, &cashiers, outlets);
            out_of_scope(&s.by_till(&call, Some(&proof)).await);
        }
        // The outlets of a profile that is there are not for a till, not even its own.
        for (field, value) in [
            ("hasAllOutlets", json!(true)),
            ("hasAllOutlets", json!(false)),
            ("outletIds", json!([id(1)])),
            ("outletIds", json!([])),
        ] {
            let mut body = json!({"name": "Agus"});
            body[field] = value;
            let call = update(&s.cashier, body);
            bad_body(&s.by_till(&call, Some(&proof)).await, field);
        }
    }
    assert_eq!(s.staff_rows().await, rows);

    // `null` is as good as left out, and the back office changes the outlets as before.
    let proof = s.till.acts_for(&of_outlet, &KEY_A);
    let empty = json!({"name": "Agus", "hasAllOutlets": null, "outletIds": null});
    ok(&s.by_till(&update(&s.cashier, empty), Some(&proof)).await);
    let path = staff_path(&s.cashier);
    let both = json!({"hasAllOutlets": false, "outletIds": [id(1), id(2)]});
    let moved = s.f.patch(&path, &s.owner, &both).await;
    assert_eq!(ok(&moved)["outletIds"], json!([id(1), id(2)]));
    assert_eq!(ok(&moved)["name"], "Agus");
}

#[tokio::test]
async fn a_till_changes_only_the_name_and_the_pin_of_somebody_who_signs_in_to_the_back_office() {
    let mut s = shop().await;
    let of_outlet = s.profile(MANAGER, "Manager", &[1]).await;
    let owner = s.owner_on_till().await;
    let user =
        s.f.add_staff(USER_EMAIL, "Cashier", &[id(1).as_str()])
            .await;
    let (cashiers, managers) = (s.f.role_id("Cashier").await, s.f.role_id("Manager").await);
    let staff = staff_of(&user);

    for caller in [&of_outlet, &owner] {
        let proof = s.till.acts_for(caller, &KEY_A);
        // The role that the person has is no new one.
        let named = json!({"name": format!("Dewi {caller}"), "roleId": cashiers});
        for call in [update(&staff, named), new_pin(&staff)] {
            ok(&s.by_till(&call, Some(&proof)).await);
        }
        let rows = s.staff_rows().await;
        let promoted = json!({"name": "Dewi", "roleId": managers});
        for call in [update(&staff, promoted), deactivate(&staff)] {
            exceeds(&s.by_till(&call, Some(&proof)).await);
        }
        assert_eq!(s.staff_rows().await, rows);
    }
    ok(&s.f.get(GET_SESSION, &user).await);

    // The back office does both.
    let promoted = json!({"roleId": managers});
    let path = staff_path(&staff);
    ok(&s.f.patch(&path, &s.owner, &promoted).await);
    let path = deactivate(&staff).path;
    ok(&s.f.post(&path, &s.owner, &json!({})).await);
}

#[tokio::test]
async fn nobody_on_a_till_makes_or_changes_an_owner() {
    let mut s = shop().await;
    let of_all = s.profile(MANAGER, "Manager", &[]).await;
    let owner = s.owner_on_till().await;
    let second = s.profile(43, "Owner", &[1]).await;
    let (owners, managers) = (s.f.role_id("Owner").await, s.f.role_id("Manager").await);
    let rows = s.staff_rows().await;

    // The second Owner works in the outlet, so the till shows them, and they act there too.
    for staff in [&of_all, &owner, &second] {
        let proof = s.till.acts_for(staff, &KEY_A);
        let made = [
            create(500, &owners, &[1]),
            update(&s.cashier, json!({"roleId": owners})),
        ];
        for call in made.iter().chain(&changes(&second, &managers)) {
            exceeds(&s.by_till(call, Some(&proof)).await);
        }
    }
    assert_eq!(s.staff_rows().await, rows);
}

#[tokio::test]
async fn a_new_role_that_holds_in_another_outlet_too_is_given_in_the_back_office() {
    let mut s = shop().await;
    let of_both = s.profile(MANAGER, "Manager", &[1, 2]).await;
    let of_all = s.profile(43, "Manager", &[]).await;
    let agus = s.profile(44, "Cashier", &[1, 2]).await;
    let managers = s.f.role_id("Manager").await;

    for staff in [&of_both, &of_all] {
        let proof = s.till.acts_for(staff, &KEY_A);
        let rows = s.staff_rows().await;
        let promoted = update(&agus, json!({"roleId": managers}));
        out_of_scope(&s.by_till(&promoted, Some(&proof)).await);
        assert_eq!(s.staff_rows().await, rows);
        let named = update(&agus, json!({"name": format!("Agus {staff}")}));
        ok(&s.by_till(&named, Some(&proof)).await);
    }
}

#[tokio::test]
async fn a_pin_and_a_deactivation_from_a_till_hold_in_the_other_outlet_of_the_person_too() {
    let mut s = shop().await;
    let manager = s.profile(MANAGER, "Manager", &[1]).await;
    let agus = s.profile(43, "Cashier", &[1, 2]).await;
    let far_till = s.f.till(&s.owner, 2, &KEY_B).await;
    let mut cursor = first_cursor(&s.f, &far_till).await;
    let proof = s.till.acts_for(&manager, &KEY_A);

    for (call, action) in [(new_pin(&agus), "upsert"), (deactivate(&agus), "delete")] {
        ok(&s.by_till(&call, Some(&proof)).await);
        let (pulled, next) = outlet_changes(&s.f, &far_till, &cursor).await;
        cursor = next;
        assert_eq!(column(&json!(pulled), "id"), [agus.as_str()], "{action}");
        assert_eq!(pulled[0]["action"], action);
    }
}

#[tokio::test]
async fn a_new_role_and_a_deactivation_from_a_till_cancel_the_invitation_of_the_person() {
    let mut s = shop().await;
    let manager = s.profile(MANAGER, "Manager", &[1]).await;
    let managers = s.f.role_id("Manager").await;
    let proof = s.till.acts_for(&manager, &KEY_A);
    let by_both = (json!(manager), json!(s.till.device.device));

    let new_role = update(&s.cashier, json!({"roleId": managers}));
    for (call, number) in [(new_role, 1), (deactivate(&s.cashier), 2)] {
        let invited = json!({"id": id(600 + number), "staffId": s.cashier, "email": USER_EMAIL});
        created(&s.f.post("/invitations", &s.owner, &invited).await);
        ok(&s.by_till(&call, Some(&proof)).await);
        assert_eq!(
            s.f.audit_entries("invitation.cancel").await,
            i64::from(number)
        );
        assert_eq!(s.actors("invitation.cancel").await, by_both);
    }
}

#[tokio::test]
async fn a_cashier_on_a_till_reads_and_changes_no_staff() {
    let mut s = shop().await;
    let agus = s.profile(MANAGER, "Cashier", &[1]).await;
    let (cashiers, managers) = (s.f.role_id("Cashier").await, s.f.role_id("Manager").await);
    let rows = s.staff_rows().await;
    let proof = s.till.acts_for(&s.cashier, &KEY_A);
    for path in [STAFF.to_owned(), staff_path(&agus)] {
        denied(&s.read_by_till(&path, Some(&proof)).await);
    }
    let made = create(500, &cashiers, &[1]);
    for call in changes(&agus, &managers).iter().chain([&made]) {
        denied(&s.by_till(call, Some(&proof)).await);
    }
    assert_eq!(s.staff_rows().await, rows);
}

#[tokio::test]
async fn a_read_only_tenant_locks_people_out_on_a_till_and_changes_nothing_else() {
    let mut s = shop().await;
    let manager = s.profile(MANAGER, "Manager", &[1]).await;
    let (cashiers, managers) = (s.f.role_id("Cashier").await, s.f.role_id("Manager").await);
    s.f.run("update subscription set trial_ends_at = now() - interval '8 days'")
        .await;
    let proof = s.till.acts_for(&manager, &KEY_A);
    ok(&s.read_by_till(STAFF, Some(&proof)).await);
    let made = create(500, &cashiers, &[1]);
    let of_cashier = changes(&s.cashier, &managers);
    for call in [&made].into_iter().chain(&of_cashier) {
        let reply = s.by_till(call, Some(&proof)).await;
        if call.action == Some("staff.deactivate") {
            assert_eq!(ok(&reply)["isActive"], false);
        } else {
            assert_error(&reply, StatusCode::FORBIDDEN, "E-100010", "_root");
        }
    }
}

// ---- What changes while a write waits --------------------------------------------------------

// Another transaction changes the caller, the till or the role while each write waits for its first
// lock. The write decides on what that transaction left.
#[tokio::test]
async fn a_person_who_may_no_longer_change_staff_when_the_lock_is_free_writes_nothing() {
    let mut s = shop().await;
    let manager = s.profile(MANAGER, "Manager", &[1]).await;
    let (cashiers, managers) = (s.f.role_id("Cashier").await, s.f.role_id("Manager").await);
    let proof = s.till.acts_for(&manager, &KEY_A);
    let of = |set: &str| format!("update staff set {set} where id = '{manager}'");
    let works_in = |outlet| {
        let (moved, outlet) = (of("updated_at = now()"), id(outlet));
        format!(
            "{moved}; update staff_outlet set outlet_id = '{outlet}' where staff_id = '{manager}'"
        )
    };
    let revoked = |at: &str| format!("{}; update device set revoked_at = {at}", of("name = name"));
    let cases = [
        (
            of("deactivated_at = now()"),
            of("deactivated_at = null"),
            "E-160007",
        ),
        (works_in(2), works_in(1), "E-160007"),
        (
            of("lock_state = 'hard', locked_at = now()"),
            of("lock_state = 'none', locked_at = null"),
            "E-160006",
        ),
        (revoked("now()"), revoked("null"), "E-170005"),
        (
            of(&format!("role_id = '{cashiers}'")),
            of(&format!("role_id = '{managers}'")),
            "E-110011",
        ),
        (
            manager_role("remove", "staff.manage"),
            manager_role("append", "staff.manage"),
            "E-110011",
        ),
    ];
    // The last one is how somebody who is locked would let themselves in again.
    let [rename, promote, _, end] = changes(&s.cashier, &managers);
    let made = create(500, &cashiers, &[1]);
    let calls = [made, rename, promote, end, new_pin(&manager)];

    let rows = s.staff_rows().await;
    for (change, undo, code) in &cases {
        for call in &calls {
            let mut other = s.f.hold(change).await;
            let (reply, ()) = tokio::join!(
                s.by_till(call, Some(&proof)),
                commit_once_waiting(&s.f, &mut other, 1)
            );
            assert_error(&reply, StatusCode::FORBIDDEN, code, "_root");
            run(&mut other, undo).await;
        }
    }
    assert_eq!(s.staff_rows().await, rows);
}

#[tokio::test]
async fn a_permission_that_the_caller_loses_while_a_new_profile_waits_is_not_given_away() {
    let mut s = shop().await;
    let manager = s.profile(MANAGER, "Manager", &[1]).await;
    let cashiers = s.f.role_id("Cashier").await;
    let proof = s.till.acts_for(&manager, &KEY_A);
    // The Cashier role holds the permission too.
    let mut other = s.f.hold(&manager_role("remove", "sales.sell")).await;
    let call = create(500, &cashiers, &[1]);
    let (reply, ()) = tokio::join!(
        s.by_till(&call, Some(&proof)),
        commit_once_waiting(&s.f, &mut other, 1)
    );
    exceeds(&reply);
}

#[tokio::test]
async fn of_two_managers_who_deactivate_each_other_on_a_till_at_once_one_wins() {
    let mut s = shop().await;
    let first = s.profile(MANAGER, "Manager", &[1]).await;
    let second = s.profile(43, "Manager", &[1]).await;
    let by_first = s.till.acts_for(&first, &KEY_A);
    let by_second = s.till.acts_for(&second, &KEY_A);
    // Both requests wait for their first lock, so they take their locks at the same time.
    let mut other = s.f.hold("select from staff for no key update").await;

    let (of_first, of_second) = (deactivate(&first), deactivate(&second));
    let (one, two, ()) = tokio::join!(
        s.by_till(&of_second, Some(&by_first)),
        s.by_till(&of_first, Some(&by_second)),
        commit_once_waiting(&s.f, &mut other, 2)
    );
    let (won, refused) = if one.status == StatusCode::OK {
        (one, two)
    } else {
        (two, one)
    };
    assert_eq!(ok(&won)["isActive"], false);
    not_on_this_till(&refused);
}

#[tokio::test]
async fn a_login_that_a_profile_gets_while_a_till_changes_it_counts() {
    let mut s = shop().await;
    let manager = s.profile(MANAGER, "Manager", &[1]).await;
    let managers = s.f.role_id("Manager").await;
    let proof = s.till.acts_for(&manager, &KEY_A);
    let calls = [
        update(&s.cashier, json!({"roleId": managers})),
        deactivate(&s.cashier),
    ];
    for (number, call) in calls.iter().enumerate() {
        let link = format!(
            "with a as (
                 insert into account (tenant_id, email, password_hash)
                 select tenant_id, 'agus{number}@warungsiti.example', password_hash from account
                 limit 1 returning id)
             update staff set account_id = a.id from a where staff.id = '{}'",
            s.cashier
        );
        let mut other = s.f.hold(&link).await;
        let (reply, ()) = tokio::join!(
            s.by_till(call, Some(&proof)),
            commit_once_waiting(&s.f, &mut other, 1)
        );
        exceeds(&reply);
        let unlink = format!(
            "update staff set account_id = null where id = '{}'",
            s.cashier
        );
        run(&mut other, &unlink).await;
    }
    // It was the login alone.
    for call in &calls {
        ok(&s.by_till(call, Some(&proof)).await);
    }
}
