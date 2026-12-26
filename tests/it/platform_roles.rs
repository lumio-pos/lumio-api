// The roles of Lumio staff (`docs/contract/platform.md`): that they belong to an Owner alone, also
// to one who stops being an Owner while a change waits, and that the log holds what was done and
// nothing else.

use axum::{
    body::Body,
    http::{Method, Request, StatusCode},
};
use serde_json::{Value, json};

use crate::common::{
    Reply, assert_error, assert_not_signed_in, assert_ok, bad_body, denied,
    fixture::{column, created, id, ok},
    id_conflict,
    platform::{AUDIT_ENTRIES, Platform, Staff, app_with_console},
    run, scalar, send, until_waiting,
};

const ROLES: &str = "/platform/roles";

fn create(who: &Staff, number: u32, name: &str, permissions: &[&str]) -> Request<Body> {
    let body = json!({"id": id(number), "name": name, "permissions": permissions});
    who.send(Method::POST, ROLES, body)
}

fn update(who: &Staff, role: &str, body: Value) -> Request<Body> {
    who.send(Method::PATCH, &format!("{ROLES}/{role}"), body)
}

fn delete(who: &Staff, role: &str) -> Request<Body> {
    who.send(Method::DELETE, &format!("{ROLES}/{role}"), json!({}))
}

// Every role and the whole log, as text, so a refusal can show that it wrote nothing.
async fn written(p: &mut Platform) -> String {
    scalar(
        &mut p.superuser,
        "select jsonb_build_object(
             'roles', (select jsonb_agg(to_jsonb(r) order by r.id) from platform_role r),
             'log', (select jsonb_agg(to_jsonb(a) order by a.id) from platform_audit a)
         )::text",
    )
    .await
}

// Each request is wrong in another way too, so only a check that runs before all others gives 403.
#[tokio::test]
async fn every_route_refuses_a_role_that_is_not_owner() {
    let mut p = Platform::start().await;
    let everything = [
        "invoices.view",
        "invoices.mark-paid",
        "tenants.extend",
        "audit.view",
        "tills.view",
    ];
    let staff = p.staff(&everything).await;

    for request in [
        staff.get(&format!("{ROLES}?page=0")),
        create(&staff, 1, "Support", &["x"]),
        update(&staff, "x", json!({"permissions": ["x"]})),
        delete(&staff, "x"),
    ] {
        denied(&send(&p.app, request).await);
    }
}

#[tokio::test]
async fn each_change_leaves_one_entry_that_says_what_changed() {
    let mut p = Platform::start().await;
    let owner = p.owner().await;

    // Stored in the order of the permission list, so a list in another order is the same list.
    let role = create(&owner, 1, "Finance", &["audit.view", "invoices.view"]);
    let reply = send(&p.app, role).await;
    let role = created(&reply);
    assert_eq!(role["permissions"], json!(["invoices.view", "audit.view"]));
    let repeat = create(&owner, 1, "Finance", &["invoices.view", "audit.view"]);
    assert_eq!(ok(&send(&p.app, repeat).await), role);
    let same = json!({"name": "Finance", "permissions": ["audit.view", "invoices.view"]});
    assert_eq!(ok(&send(&p.app, update(&owner, &id(1), same)).await), role);

    let less = json!({"name": "Finance", "permissions": ["invoices.view"]});
    ok(&send(&p.app, update(&owner, &id(1), less)).await);
    let reply = send(&p.app, update(&owner, &id(1), json!({"name": "Billing"}))).await;
    let mut now = role.clone();
    now["name"] = json!("Billing");
    now["permissions"] = json!(["invoices.view"]);
    assert_eq!(ok(&reply), &now);
    let list = send(&p.app, owner.get(ROLES)).await;
    assert_eq!(ok(&list)[0], now);

    assert_ok(&send(&p.app, delete(&owner, &id(1))).await);
    let list = send(&p.app, owner.get(ROLES)).await;
    assert_eq!(column(ok(&list), "name"), ["Owner"]);

    let log = send(&p.app, owner.get(AUDIT_ENTRIES)).await;
    let entries: Vec<Value> = ok(&log)
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| {
            assert_eq!(entry["actorStaffId"], owner.id.to_string());
            assert_eq!(entry["actorName"], owner.name);
            json!([entry["action"], entry["details"]])
        })
        .collect();
    assert_eq!(
        entries,
        [
            json!(["role.delete", {
                "roleId": id(1),
                "name": "Billing",
                "permissions": ["invoices.view"],
            }]),
            json!(["role.update", {
                "roleId": id(1),
                "name": "Finance",
                "before": {"name": "Finance"},
                "after": {"name": "Billing"},
            }]),
            json!(["role.update", {
                "roleId": id(1),
                "name": "Finance",
                "before": {"permissions": ["invoices.view", "audit.view"]},
                "after": {"permissions": ["invoices.view"]},
            }]),
            json!(["role.create", {
                "roleId": id(1),
                "name": "Finance",
                "permissions": ["invoices.view", "audit.view"],
            }]),
        ]
    );
}

#[tokio::test]
async fn a_change_does_not_stand_without_its_entry() {
    let mut p = Platform::start().await;
    let owner = p.owner().await;
    created(&send(&p.app, create(&owner, 1, "Finance", &[])).await);
    let before = written(&mut p).await;
    run(
        &mut p.superuser,
        "revoke insert on platform_audit from lumio_operator",
    )
    .await;

    for request in [
        create(&owner, 2, "Support", &[]),
        update(&owner, &id(1), json!({"name": "Billing"})),
        delete(&owner, &id(1)),
    ] {
        let reply = send(&p.app, request).await;
        assert_error(
            &reply,
            StatusCode::INTERNAL_SERVER_ERROR,
            "E-100001",
            "_root",
        );
    }

    assert_eq!(written(&mut p).await, before);
}

#[tokio::test]
async fn a_refused_change_writes_nothing() {
    let mut p = Platform::start().await;
    let owner = p.owner().await;
    for (number, name) in [(1, "Finance"), (2, "Support")] {
        let role = create(&owner, number, name, &["invoices.view"]);
        created(&send(&p.app, role).await);
    }
    let before = written(&mut p).await;

    for request in [
        create(&owner, 1, "Auditor", &["invoices.view"]),
        create(&owner, 1, "Finance", &[]),
    ] {
        id_conflict(&send(&p.app, request).await);
    }
    for request in [
        create(&owner, 3, "FINANCE", &[]),
        create(&owner, 3, "owner", &[]),
        update(&owner, &id(2), json!({"name": "finance"})),
    ] {
        let reply = send(&p.app, request).await;
        assert_error(&reply, StatusCode::CONFLICT, "E-700008", "name");
    }
    // What belongs to the Owner role alone is refused as any name that is not in the list.
    for (permissions, field) in [
        (["invoices.view", "staff.manage"], "permissions.1"),
        (["invoices.edit", "invoices.view"], "permissions.0"),
        (["invoices.view", "invoices.view"], "permissions.1"),
    ] {
        let role = create(&owner, 3, "Auditor", &permissions);
        bad_body(&send(&p.app, role).await, field);
        let list = json!({"permissions": permissions});
        bad_body(&send(&p.app, update(&owner, &id(1), list)).await, field);
    }
    let long = "a".repeat(61);
    bad_body(&send(&p.app, create(&owner, 3, &long, &[])).await, "name");
    let name = json!({"name": long});
    bad_body(&send(&p.app, update(&owner, &id(1), name)).await, "name");
    for request in [
        update(&owner, &id(3), json!({"name": "Auditor"})),
        delete(&owner, &id(3)),
    ] {
        let reply = send(&p.app, request).await;
        assert_error(&reply, StatusCode::NOT_FOUND, "E-700007", "_root");
    }

    assert_eq!(written(&mut p).await, before);
}

// Two Owners open the same role. The second one saves a list that was made from the old permissions.
#[tokio::test]
async fn a_change_made_from_old_permissions_is_refused() {
    let mut p = Platform::start().await;
    let owner = p.owner().await;
    let role = create(&owner, 1, "Finance", &["invoices.view", "audit.view"]);
    created(&send(&p.app, role).await);
    let first = json!({
        "permissions": ["invoices.view"],
        "shownPermissions": ["audit.view", "invoices.view"],
    });
    ok(&send(&p.app, update(&owner, &id(1), first.clone())).await);
    let before = written(&mut p).await;

    // The first change again, as after a lost answer.
    ok(&send(&p.app, update(&owner, &id(1), first)).await);
    for shown in [
        json!(["invoices.view", "audit.view"]),
        json!(["audit.view"]),
        json!([]),
    ] {
        let second = json!({
            "name": "Billing",
            "permissions": ["invoices.view", "invoices.mark-paid", "audit.view"],
            "shownPermissions": shown,
        });
        let reply = send(&p.app, update(&owner, &id(1), second)).await;
        assert_error(&reply, StatusCode::CONFLICT, "E-700018", "shownPermissions");
    }
    assert_eq!(written(&mut p).await, before);

    let again = json!({"permissions": [], "shownPermissions": ["invoices.view"]});
    let reply = send(&p.app, update(&owner, &id(1), again)).await;
    assert_eq!(ok(&reply)["permissions"], json!([]));
}

#[tokio::test]
async fn not_even_an_owner_changes_or_deletes_the_owner_role() {
    let mut p = Platform::start().await;
    let owner = p.owner().await;
    let owner_role = p.owner_role().await.to_string();
    let before = written(&mut p).await;

    for request in [
        update(&owner, &owner_role, json!({"name": "Boss"})),
        update(
            &owner,
            &owner_role,
            json!({"permissions": ["invoices.view"]}),
        ),
        delete(&owner, &owner_role),
    ] {
        let reply = send(&p.app, request).await;
        assert_error(&reply, StatusCode::FORBIDDEN, "E-700010", "_root");
    }

    assert_eq!(written(&mut p).await, before);
}

#[tokio::test]
async fn a_role_that_somebody_has_stays_also_when_they_get_it_during_the_delete() {
    let mut p = Platform::start().await;
    let owner = p.owner().await;
    let staff = p.staff(&[]).await;
    created(&send(&p.app, create(&owner, 1, "Finance", &[])).await);
    let before = written(&mut p).await;

    // Not committed yet, so the delete finds nobody with the role when it starts.
    let mut other = p.db.connect("postgres").await;
    let give = format!(
        "begin; update platform_staff set role_id = '{}' where id = '{}'",
        id(1),
        staff.id
    );
    run(&mut other, &give).await;
    let (during, ()) = tokio::join!(send(&p.app, delete(&owner, &id(1))), async {
        until_waiting(&mut p.superuser, 1).await;
        run(&mut other, "commit").await;
    });
    let after = send(&p.app, delete(&owner, &id(1))).await;

    for reply in [during, after] {
        assert_error(&reply, StatusCode::CONFLICT, "E-700009", "_root");
    }
    assert_eq!(written(&mut p).await, before);
}

#[tokio::test]
async fn an_owner_who_loses_access_while_a_change_waits_changes_nothing() {
    let mut p = Platform::start().await;
    let owner = p.owner().await;
    for (number, name) in [(1, "Finance"), (2, "Support")] {
        created(&send(&p.app, create(&owner, number, name, &[])).await);
    }
    // An app has one connection as the operator, so three requests at once need three apps.
    let apps = [(); 3].map(|()| app_with_console(&p.db));
    let before = written(&mut p).await;

    let removed = "delete from platform_staff where id".to_owned();
    // A new set-up link does this too, to every session of the person.
    let signed_out = "delete from platform_session where staff_id".to_owned();
    // The time of the statement, so the session was still live when the requests began.
    let expired = "update platform_session
         set idle_expires_at = statement_timestamp(), expires_at = statement_timestamp()
         where staff_id"
        .to_owned();
    let lost_the_role = format!("update platform_staff set role_id = '{}' where id", id(2));
    for (change, refused) in [
        (removed, assert_not_signed_in as fn(&Reply)),
        (signed_out, assert_not_signed_in),
        (expired, assert_not_signed_in),
        (lost_the_role, denied),
    ] {
        let owner = p.owner().await;
        let mut other = p.db.connect("postgres").await;
        run(
            &mut other,
            "begin; select from platform_role where is_owner for no key update",
        )
        .await;

        let (create, update, delete, ()) = tokio::join!(
            send(&apps[0], create(&owner, 3, "Auditor", &[])),
            send(&apps[1], update(&owner, &id(1), json!({"name": "Billing"}))),
            send(&apps[2], delete(&owner, &id(1))),
            async {
                until_waiting(&mut p.superuser, 3).await;
                run(&mut other, &format!("{change} = '{}'; commit", owner.id)).await;
            }
        );

        for reply in [create, update, delete] {
            refused(&reply);
        }
    }

    assert_eq!(written(&mut p).await, before);
}

// So no change commits for a session that has ended.
#[tokio::test]
async fn a_sign_out_waits_for_a_change_that_is_under_way() {
    let mut p = Platform::start().await;
    let owner = p.owner().await;
    let other_app = app_with_console(&p.db);
    created(&send(&p.app, create(&owner, 1, "Finance", &[])).await);

    // Holds the change back after it has checked the session.
    let mut held = p.db.connect("postgres").await;
    let hold = format!(
        "begin; select from platform_role where id = '{}' for update",
        id(1)
    );
    run(&mut held, &hold).await;
    let (change, sign_out, ()) = tokio::join!(
        send(&p.app, update(&owner, &id(1), json!({"name": "Billing"}))),
        async {
            until_waiting(&mut p.superuser, 1).await;
            let sign_out = owner.send(Method::POST, "/platform/auth/sign-out", json!({}));
            send(&other_app, sign_out).await
        },
        async {
            let mut watcher = p.db.connect("postgres").await;
            until_waiting(&mut watcher, 2).await;
            run(&mut held, "commit").await;
        }
    );

    ok(&change);
    assert_ok(&sign_out);
    assert_not_signed_in(&send(&p.app, owner.get(ROLES)).await);
}

// The second one must not record the state from before the first.
#[tokio::test]
async fn two_changes_at_once_run_one_after_the_other() {
    let mut p = Platform::start().await;
    let one = p.owner().await;
    let other = p.owner().await;
    let other_app = app_with_console(&p.db);
    created(&send(&p.app, create(&one, 1, "Finance", &[])).await);

    // Holds both back until each has come as far as it can.
    let mut held = p.db.connect("postgres").await;
    let hold = format!(
        "begin; select from platform_role where id = '{}' for update",
        id(1)
    );
    run(&mut held, &hold).await;
    let (a, b, ()) = tokio::join!(
        send(&p.app, update(&one, &id(1), json!({"name": "Billing"}))),
        send(
            &other_app,
            update(&other, &id(1), json!({"name": "Support"}))
        ),
        async {
            until_waiting(&mut p.superuser, 2).await;
            run(&mut held, "commit").await;
        }
    );
    ok(&a);
    ok(&b);

    let list = send(&p.app, one.get(ROLES)).await;
    let last = if column(ok(&list), "name").contains(&"Billing") {
        ["Support", "Billing"]
    } else {
        ["Billing", "Support"]
    };
    let log = send(
        &p.app,
        one.get(&format!("{AUDIT_ENTRIES}?action=role.update")),
    )
    .await;
    let mut steps: Vec<_> = ok(&log)
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| {
            ["before", "after"].map(|side| entry["details"][side]["name"].as_str().unwrap())
        })
        .collect();
    // An entry has the time its transaction began, which is not the order in which they ran.
    steps.sort_by_key(|step| *step == last);
    assert_eq!(steps, [["Finance", last[0]], last]);
}

#[tokio::test]
async fn the_list_is_by_name_and_holds_the_owner_role_with_every_permission() {
    let mut p = Platform::start().await;
    let owner = p.owner().await;
    // How a database of the locale `C.UTF-8` compares, which the test server does not use.
    run(
        &mut p.superuser,
        "alter table platform_role alter column name type display_name collate pg_c_utf8",
    )
    .await;
    for (number, name) in [(1, "support"), (2, "Finance"), (3, "auditor")] {
        created(&send(&p.app, create(&owner, number, name, &[])).await);
    }

    let first = send(&p.app, owner.get(&format!("{ROLES}?pageSize=3"))).await;
    let second = send(&p.app, owner.get(&format!("{ROLES}?page=2&pageSize=3"))).await;

    let roles = ok(&first);
    assert_eq!(column(roles, "name"), ["auditor", "Finance", "Owner"]);
    assert_eq!(column(ok(&second), "name"), ["support"]);
    assert_eq!(second.body["meta"]["total"], 4);
    assert_eq!(roles[1]["isOwner"], false);
    assert_eq!(roles[1]["permissions"], json!([]));
    assert_eq!(roles[2]["isOwner"], true);
    assert_eq!(
        roles[2]["permissions"],
        json!([
            "invoices.view",
            "invoices.mark-paid",
            "tenants.extend",
            "audit.view",
            "tills.view"
        ])
    );
}
