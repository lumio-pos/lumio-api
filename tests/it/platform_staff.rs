// The staff of Lumio (`docs/contract/platform.md`): that only an Owner gives and takes access, that
// it ends at once, that the last Owner keeps it, and that a set-up link reaches its mailbox and
// nobody else.

use axum::{
    body::Body,
    http::{Method, Request, StatusCode},
};
use serde_json::{Value, json};

use crate::common::{
    Inbox, PASSWORD, Reply, SignedIn, assert_error, assert_not_signed_in, assert_ok, bad_body,
    denied,
    fixture::{column, created, id, ok},
    id_conflict, link_in,
    platform::{
        AUDIT_ENTRIES, COMPLETE_SETUP, CONSOLE_ORIGIN, GET_PLATFORM_SESSION, Invited,
        PLATFORM_SIGN_IN, Platform, Staff, app_with_console, read_session,
    },
    run, scalar, send, until_waiting,
};
use crate::platform_tables::access;

const STAFF: &str = "/platform/staff";

// A new person with an id of its own and the email `rina-<number>@lumio.test`.
fn invite(who: &Staff, number: u32, role: &str) -> Request<Body> {
    let email = format!("rina-{number}@lumio.test");
    invite_as(who, number, "Rina", &email, role)
}

fn invite_as(who: &Staff, number: u32, name: &str, email: &str, role: &str) -> Request<Body> {
    let body = json!({"id": id(number), "name": name, "email": email, "roleId": role});
    who.send(Method::POST, STAFF, body)
}

fn update(who: &Staff, person: &str, body: Value) -> Request<Body> {
    who.send(Method::PATCH, &format!("{STAFF}/{person}"), body)
}

fn remove(who: &Staff, person: &str) -> Request<Body> {
    who.send(Method::DELETE, &format!("{STAFF}/{person}"), json!({}))
}

fn send_link(who: &Staff, person: &str) -> Request<Body> {
    let path = format!("{STAFF}/{person}/setup-link");
    who.send(Method::POST, &path, json!({}))
}

fn last_owner(reply: &Reply) {
    assert_error(reply, StatusCode::CONFLICT, "E-700005", "_root");
}

async fn new_role(p: &mut Platform, name: &str) -> String {
    let sql = format!(
        "insert into platform_role (name, permissions) values ('{name}', '{{}}') returning id::text"
    );
    scalar(&mut p.superuser, &sql).await
}

// Every person with what lets them in, and the whole log, as text, so a refusal can show that it
// wrote nothing.
async fn written(p: &mut Platform) -> String {
    scalar(
        &mut p.superuser,
        "select jsonb_build_object(
             'staff', (select jsonb_agg(to_jsonb(s) order by s.id) from platform_staff s),
             'links', (select jsonb_agg(to_jsonb(l) order by l.staff_id) from platform_setup_link l),
             'sessions', (select jsonb_agg(to_jsonb(c) order by c.token_hash) from platform_session c),
             'log', (select jsonb_agg(to_jsonb(a) order by a.id) from platform_audit a)
         )::text",
    )
    .await
}

// The token of the next email, which must be a set-up link for `to` that works.
async fn token_for(p: &mut Platform, inbox: &mut Inbox, to: &str) -> String {
    let mail = inbox.mail().await;
    assert_eq!(mail.to, to);
    assert!(mail.text.contains("24 hours"), "{}", mail.text);
    // The person may have had access until now, so an email they did not expect is not harmless.
    assert!(mail.text.contains("tell an Owner"), "{}", mail.text);
    let link = link_in(&mail.text);
    let token = link
        .strip_prefix(&format!("{CONSOLE_ORIGIN}/setup#token="))
        .expect("the link leads to the console")
        .to_owned();
    let works: bool = sqlx::query_scalar(
        "select exists (
             select from platform_setup_link l join platform_staff s on s.id = l.staff_id
             where s.email = $1 and l.token_hash = sha256(convert_to($2, 'UTF8'))
         )",
    )
    .bind(to)
    .bind(&token)
    .fetch_one(&mut p.superuser)
    .await
    .unwrap();
    assert!(works, "the link in the email is not the one that is stored");
    token
}

// Each write is wrong in another way too, so only a check that runs before all others gives 403.
#[tokio::test]
async fn every_route_refuses_a_role_that_is_not_owner() {
    let mut p = Platform::start().await;
    let staff = p
        .staff(&["invoices.view", "invoices.mark-paid", "audit.view"])
        .await;

    for request in [
        staff.get(STAFF),
        invite(&staff, 1, "x"),
        update(&staff, "x", json!({"roleId": "x"})),
        remove(&staff, "x"),
        send_link(&staff, "x"),
    ] {
        denied(&send(&p.app, request).await);
    }
}

#[tokio::test]
async fn the_link_goes_to_the_mailbox_once_and_nowhere_else() {
    let mut p = Platform::start().await;
    let mut inbox = p.inbox().await;
    let owner = p.owner().await;
    let role = new_role(&mut p, "Finance").await;

    let request = invite_as(&owner, 1, "Rina", " Rina@Lumio.test", &role);
    let invited = send(&p.app, request).await;
    let person = created(&invited);
    assert_eq!(person["email"], "rina@lumio.test");
    assert_eq!(person["hasAccess"], false);
    assert!(person["setupLinkExpiresAt"].is_string(), "{person}");
    let first = token_for(&mut p, &mut inbox, "rina@lumio.test").await;

    let repeat = send(
        &p.app,
        invite_as(&owner, 1, "Rina", "rina@lumio.test", &role),
    )
    .await;
    assert_eq!(ok(&repeat), person);
    inbox.assert_empty().await;

    let again = send(&p.app, send_link(&owner, &id(1))).await;
    ok(&again);
    let second = token_for(&mut p, &mut inbox, "rina@lumio.test").await;

    let stored = written(&mut p).await;
    for token in [first, second] {
        for text in [&stored, &invited.body.to_string(), &again.body.to_string()] {
            assert!(!text.contains(&token), "the token is in {text}");
        }
    }
}

#[tokio::test]
async fn an_invitation_leads_over_the_set_up_to_a_session_with_the_invited_role() {
    let mut p = Platform::start().await;
    let mut inbox = p.inbox().await;
    let owner = p.owner().await;
    let role = p.role(&["audit.view"]).await;

    let person = created(&send(&p.app, invite(&owner, 1, &role.to_string())).await).clone();
    let email = person["email"].as_str().unwrap().to_owned();
    let invited = Invited {
        id: id(1).parse().unwrap(),
        name: "Rina".to_owned(),
        token: token_for(&mut p, &mut inbox, &email).await,
        email: email.clone(),
    };
    let phone = p.open(&invited).await;
    let body = invited.finish(PASSWORD, &phone.code(0));
    ok(&p.post(COMPLETE_SETUP, body).await);

    // The code of the set-up counts as used, so this is the next one.
    let body = json!({"email": email, "password": PASSWORD, "code": phone.code(1)});
    let signed_in = SignedIn::of(&p.post(PLATFORM_SIGN_IN, body).await);
    let reply = send(&p.app, read_session(&signed_in.cookie)).await;
    let session = ok(&reply);
    assert_eq!(session["staffId"], id(1));
    assert_eq!(session["role"]["id"], role.to_string());
    assert_eq!(session["role"]["isOwner"], false);
    assert_eq!(session["permissions"], json!(["audit.view"]));

    let list = send(&p.app, owner.get(&format!("{STAFF}?roleId={role}"))).await;
    assert_eq!(ok(&list)[0]["hasAccess"], true);
    assert_eq!(ok(&list)[0]["setupLinkExpiresAt"], Value::Null);
}

#[tokio::test]
async fn each_change_leaves_one_entry_that_says_what_changed() {
    let mut p = Platform::start().await;
    let owner = p.owner().await;
    let finance = new_role(&mut p, "Finance").await;
    let support = new_role(&mut p, "Support").await;

    let invited = send(&p.app, invite(&owner, 1, &finance)).await;
    let person = created(&invited);
    let same = json!({"name": "Rina", "roleId": finance});
    assert_eq!(
        ok(&send(&p.app, update(&owner, &id(1), same)).await),
        person
    );
    let other = json!({"name": "Rina Dewi", "roleId": support});
    let reply = send(&p.app, update(&owner, &id(1), other)).await;
    let mut now = person.clone();
    now["name"] = json!("Rina Dewi");
    now["role"] = json!({"id": support, "name": "Support", "isOwner": false});
    assert_eq!(ok(&reply), &now);
    let list = send(&p.app, owner.get(&format!("{STAFF}?roleId={support}"))).await;
    assert_eq!(ok(&list), &json!([now]));
    ok(&send(&p.app, send_link(&owner, &id(1))).await);
    assert_ok(&send(&p.app, remove(&owner, &id(1))).await);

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
            json!(["staff.delete", {
                "staffId": id(1),
                "name": "Rina Dewi",
                "email": "rina-1@lumio.test",
                "roleId": support,
                "roleName": "Support",
            }]),
            json!(["staff.send_setup_link", {
                "staffId": id(1),
                "name": "Rina Dewi",
                "email": "rina-1@lumio.test",
            }]),
            json!(["staff.update", {
                "staffId": id(1),
                "name": "Rina",
                "before": {"name": "Rina", "roleId": finance, "roleName": "Finance"},
                "after": {"name": "Rina Dewi", "roleId": support, "roleName": "Support"},
            }]),
            json!(["staff.create", {
                "staffId": id(1),
                "name": "Rina",
                "email": "rina-1@lumio.test",
                "roleId": finance,
                "roleName": "Finance",
            }]),
        ]
    );
}

#[tokio::test]
async fn a_change_does_not_stand_without_its_entry() {
    let mut p = Platform::start().await;
    let mut inbox = p.inbox().await;
    let owner = p.owner().await;
    let staff = p.staff(&[]).await.id.to_string();
    let role = p.owner_role().await.to_string();
    let before = written(&mut p).await;
    run(
        &mut p.superuser,
        "revoke insert on platform_audit from lumio_operator",
    )
    .await;

    for request in [
        invite(&owner, 1, &role),
        update(&owner, &staff, json!({"name": "Rina"})),
        remove(&owner, &staff),
        send_link(&owner, &staff),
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
    inbox.assert_empty().await;
}

#[tokio::test]
async fn a_refused_change_writes_nothing_and_sends_nothing() {
    let mut p = Platform::start().await;
    let owner = p.owner().await;
    let role = new_role(&mut p, "Finance").await;
    created(&send(&p.app, invite(&owner, 1, &role)).await);
    created(&send(&p.app, invite(&owner, 3, &role)).await);
    assert_ok(&send(&p.app, remove(&owner, &id(3))).await);
    let mut inbox = p.inbox().await;
    let owner_role = p.owner_role().await.to_string();
    let before = written(&mut p).await;

    for request in [
        invite(&owner, 1, &owner_role),
        invite_as(&owner, 1, "Rina", "other@lumio.test", &role),
        invite_as(&owner, 1, "Dewi", "rina-1@lumio.test", &role),
        // A late repeat of the invitation of a person who was removed since.
        invite(&owner, 3, &role),
    ] {
        id_conflict(&send(&p.app, request).await);
    }
    // The answer says that the email is in use and nothing about who has it.
    let taken = invite_as(&owner, 2, "Dewi", "RINA-1@lumio.test", &role);
    let reply = send(&p.app, taken).await;
    assert_error(&reply, StatusCode::CONFLICT, "E-700006", "email");
    let answer = reply.body.to_string().to_lowercase();
    for known in ["rina", &id(1), "finance"] {
        assert!(!answer.contains(known), "{answer}");
    }

    let reply = send(&p.app, invite_as(&owner, 2, "Dewi", "dewi@lumio", &role)).await;
    assert_error(&reply, StatusCode::BAD_REQUEST, "E-110001", "email");
    bad_body(&send(&p.app, invite(&owner, 2, &id(9))).await, "roleId");
    let unknown_role = json!({"name": "Dewi", "roleId": id(9)});
    let reply = send(&p.app, update(&owner, &id(1), unknown_role)).await;
    bad_body(&reply, "roleId");
    let long = "a".repeat(101);
    let too_long = invite_as(&owner, 2, &long, "dewi@lumio.test", &role);
    bad_body(&send(&p.app, too_long).await, "name");
    let too_long = update(&owner, &id(1), json!({"name": long}));
    bad_body(&send(&p.app, too_long).await, "name");
    for request in [
        update(&owner, &id(2), json!({"name": "Dewi"})),
        remove(&owner, &id(2)),
        send_link(&owner, &id(2)),
    ] {
        let reply = send(&p.app, request).await;
        assert_error(&reply, StatusCode::NOT_FOUND, "E-700004", "_root");
    }

    assert_eq!(written(&mut p).await, before);
    inbox.assert_empty().await;
}

#[tokio::test]
async fn a_link_over_the_30_of_an_hour_is_refused_before_it_ends_an_access() {
    let mut p = Platform::start().await;
    let mut inbox = p.inbox().await;
    let owner = p.owner().await;
    let staff = p.staff(&[]).await;
    let person = staff.id.to_string();
    let role = new_role(&mut p, "Finance").await;
    created(&send(&p.app, invite(&owner, 1, &role)).await);
    token_for(&mut p, &mut inbox, "rina-1@lumio.test").await;
    // With the invitation above 30 in this hour. The first leaves the hour in 5 minutes.
    run(
        &mut p.superuser,
        "insert into platform_audit (actor, action, at)
         select 'Budi', (array['staff.create', 'staff.send_setup_link'])[n % 2 + 1],
             now() - make_interval(mins => case n when 1 then 55 else 10 end)
         from generate_series(1, 29) n",
    )
    .await;
    let before = written(&mut p).await;

    for request in [invite(&owner, 2, &role), send_link(&owner, &person)] {
        let reply = send(&p.app, request).await;
        assert_error(&reply, StatusCode::TOO_MANY_REQUESTS, "E-100007", "_root");
        let wait = reply.body["meta"]["retryAfterSeconds"].as_u64().unwrap();
        assert!((290..=300).contains(&wait), "{wait}");
    }
    // A repeat sends nothing, so it is not refused.
    ok(&send(&p.app, invite(&owner, 1, &role)).await);
    assert_eq!(written(&mut p).await, before);
    inbox.assert_empty().await;

    run(
        &mut p.superuser,
        "update platform_audit set at = now() - interval '61 minutes'
         where at < now() - interval '50 minutes'",
    )
    .await;
    ok(&send(&p.app, send_link(&owner, &person)).await);
    let email = format!("{}@lumio.test", staff.name.to_lowercase().replace(' ', "-"));
    token_for(&mut p, &mut inbox, &email).await;
}

#[tokio::test]
async fn a_new_role_and_a_removal_apply_at_the_next_request() {
    let mut p = Platform::start().await;
    let owner = p.owner().await;
    let staff = p.staff(&["invoices.view", "audit.view"]).await;
    let nothing = new_role(&mut p, "Support").await;
    ok(&send(&p.app, staff.get(AUDIT_ENTRIES)).await);

    let person = staff.id.to_string();
    let less = json!({"roleId": nothing});
    ok(&send(&p.app, update(&owner, &person, less)).await);
    denied(&send(&p.app, staff.get(AUDIT_ENTRIES)).await);

    assert_ok(&send(&p.app, remove(&owner, &person)).await);
    assert_not_signed_in(&send(&p.app, staff.get(GET_PLATFORM_SESSION)).await);

    // The same email is then a new account, which the old session does not open.
    let email = format!("{}@lumio.test", staff.name.replace(' ', "-"));
    let again = invite_as(&owner, 1, &staff.name, &email, &nothing);
    created(&send(&p.app, again).await);
    assert_not_signed_in(&send(&p.app, staff.get(GET_PLATFORM_SESSION)).await);
}

#[tokio::test]
async fn a_new_link_ends_every_access_also_of_a_sign_in_that_is_under_way() {
    let mut p = Platform::start().await;
    let mut inbox = p.inbox().await;
    let owner = p.owner().await;
    let staff = p.staff(&[]).await;
    let person = staff.id.to_string();
    let email: String = scalar(
        &mut p.superuser,
        &format!("select email from platform_staff where id = '{person}'"),
    )
    .await;
    run(
        &mut p.superuser,
        &format!(
            "update platform_staff set failed_sign_ins = 5, locked_until = now() + interval '1 hour'
             where id = '{person}';
             insert into platform_recovery_code (staff_id, code_hash)
             values ('{person}', sha256('code'))"
        ),
    )
    .await;

    // What a sign-in does: it locks the person and leaves a session.
    let mut sign_in = p.db.connect("postgres").await;
    let under_way = format!(
        "begin; select from platform_staff where id = '{person}' for no key update;
         insert into platform_session (token_hash, staff_id, csrf_token, idle_expires_at, expires_at)
         values (sha256('token'), '{person}', repeat('a', 64), now() + interval '30 minutes',
             now() + interval '8 hours')"
    );
    run(&mut sign_in, &under_way).await;
    let (reply, ()) = tokio::join!(send(&p.app, send_link(&owner, &person)), async {
        until_waiting(&mut p.superuser, 1).await;
        run(&mut sign_in, "commit").await;
    });

    assert_eq!(ok(&reply)["hasAccess"], false);
    assert!(reply.body["result"]["setupLinkExpiresAt"].is_string());
    assert_eq!(access(&mut p.superuser, &email).await, ["link"]);
    assert_not_signed_in(&send(&p.app, staff.get(GET_PLATFORM_SESSION)).await);

    // A person has one link, so the next one, which `token_for` finds stored, ends this one.
    let first = token_for(&mut p, &mut inbox, &email).await;
    ok(&send(&p.app, send_link(&owner, &person)).await);
    let second = token_for(&mut p, &mut inbox, &email).await;
    assert_ne!(first, second);
    assert_eq!(access(&mut p.superuser, &email).await, ["link"]);
}

#[tokio::test]
async fn the_last_owner_with_access_keeps_it() {
    let mut p = Platform::start().await;
    let owner = p.owner().await;
    let own = owner.id.to_string();
    let less = new_role(&mut p, "Finance").await;
    // An Owner who has not finished the set-up cannot let anybody in.
    let role = p.owner_role().await.to_string();
    created(&send(&p.app, invite(&owner, 1, &role)).await);
    let before = written(&mut p).await;

    for request in [
        remove(&owner, &own),
        update(&owner, &own, json!({"roleId": less})),
        send_link(&owner, &own),
    ] {
        last_owner(&send(&p.app, request).await);
    }

    assert_eq!(written(&mut p).await, before);
    // A change that takes neither the role nor the access from them is not refused.
    let own_name = json!({"name": "Dewi", "roleId": role});
    ok(&send(&p.app, update(&owner, &own, own_name)).await);
}

#[tokio::test]
async fn of_two_owners_who_give_up_their_access_at_once_one_is_refused() {
    let mut p = Platform::start().await;
    let less = new_role(&mut p, "Finance").await;
    let other_app = app_with_console(&p.db);
    let demote = |who: &Staff, own: &str| update(who, own, json!({"roleId": less}));

    for give_up in [&remove as &dyn Fn(&Staff, &str) -> _, &demote, &send_link] {
        run(&mut p.superuser, "delete from platform_staff").await;
        let one = p.owner().await;
        let other = p.owner().await;
        let mut held = p.db.connect("postgres").await;
        let hold = "begin; select from platform_role where is_owner for no key update";
        run(&mut held, hold).await;

        let (a, b, ()) = tokio::join!(
            send(&p.app, give_up(&one, &one.id.to_string())),
            send(&other_app, give_up(&other, &other.id.to_string())),
            async {
                until_waiting(&mut p.superuser, 2).await;
                run(&mut held, "commit").await;
            }
        );

        let (passed, refused) = if a.status == StatusCode::OK {
            (a, b)
        } else {
            (b, a)
        };
        assert_eq!(passed.status, StatusCode::OK, "{}", passed.body);
        last_owner(&refused);
        let owners =
            "select count(*) from platform_staff s join platform_role r on r.id = s.role_id
             where r.is_owner and s.password_hash is not null";
        assert_eq!(scalar::<i64>(&mut p.superuser, owners).await, 1);
    }
}

#[tokio::test]
async fn an_owner_who_is_removed_while_a_change_waits_changes_nothing() {
    let mut p = Platform::start().await;
    let mut inbox = p.inbox().await;
    let other = p.owner().await;
    let other_app = app_with_console(&p.db);
    let person = p.staff(&[]).await.id.to_string();
    let role = p.owner_role().await.to_string();

    for change in 0..4 {
        let owner = p.owner().await;
        let waits = match change {
            0 => invite(&owner, 1, &role),
            1 => update(&owner, &person, json!({"roleId": role})),
            2 => remove(&owner, &person),
            _ => send_link(&owner, &person),
        };
        let before =
            format!("select to_jsonb(s)::text from platform_staff s where id = '{person}'");
        let before: String = scalar(&mut p.superuser, &before).await;

        // The removal waits first, so it runs first.
        let mut held = p.db.connect("postgres").await;
        let hold = "begin; select from platform_role where is_owner for no key update";
        run(&mut held, hold).await;
        let (removal, reply, ()) = tokio::join!(
            send(&other_app, remove(&other, &owner.id.to_string())),
            async {
                let mut watch = p.db.connect("postgres").await;
                until_waiting(&mut watch, 1).await;
                send(&p.app, waits).await
            },
            async {
                until_waiting(&mut p.superuser, 2).await;
                run(&mut held, "commit").await;
            }
        );

        assert_ok(&removal);
        assert_not_signed_in(&reply);
        let after: Vec<(String, String)> = sqlx::query_as(
            "select s.id::text, to_jsonb(s)::text from platform_staff s where id <> $1",
        )
        .bind(other.id)
        .fetch_all(&mut p.superuser)
        .await
        .unwrap();
        assert_eq!(after, [(person.clone(), before)]);
    }
    let theirs = format!(
        "select count(*) from platform_audit where staff_id <> '{}'",
        other.id
    );
    assert_eq!(scalar::<i64>(&mut p.superuser, &theirs).await, 0);
    inbox.assert_empty().await;
}

#[tokio::test]
async fn the_list_is_by_name_and_says_who_has_access_and_who_has_a_role() {
    let mut p = Platform::start().await;
    let owner = p.owner().await;
    let role = new_role(&mut p, "Finance").await;
    // How a database of the locale `C.UTF-8` compares, which the test server does not use.
    run(
        &mut p.superuser,
        "alter table platform_staff alter column name type display_name collate pg_c_utf8",
    )
    .await;
    for (number, name) in [(1, "tono"), (2, "Rina"), (3, "ani")] {
        let email = format!("{name}@lumio.test");
        created(&send(&p.app, invite_as(&owner, number, name, &email, &role)).await);
    }
    // What a restore of the database leaves: no access and no link.
    let restored = format!(
        "delete from platform_setup_link where staff_id = '{}'",
        id(3)
    );
    run(&mut p.superuser, &restored).await;

    let first = send(&p.app, owner.get(&format!("{STAFF}?pageSize=3"))).await;
    let second = send(&p.app, owner.get(&format!("{STAFF}?page=2&pageSize=3"))).await;
    let people = ok(&first);
    assert_eq!(column(people, "name"), ["ani", "Rina", &owner.name]);
    assert_eq!(column(ok(&second), "name"), ["tono"]);
    assert_eq!(second.body["meta"]["total"], 4);
    let access: Vec<_> = people
        .as_array()
        .unwrap()
        .iter()
        .map(|person| {
            (
                &person["hasAccess"],
                person["setupLinkExpiresAt"].is_string(),
            )
        })
        .collect();
    assert_eq!(
        access,
        [
            (&json!(false), false),
            (&json!(false), true),
            (&json!(true), false)
        ]
    );

    let with_role = send(&p.app, owner.get(&format!("{STAFF}?roleId={role}"))).await;
    assert_eq!(column(ok(&with_role), "name"), ["ani", "Rina", "tono"]);
    assert_eq!(with_role.body["meta"]["total"], 3);
    let unknown = send(&p.app, owner.get(&format!("{STAFF}?roleId={}", id(9)))).await;
    assert_eq!(ok(&unknown), &json!([]));
}
