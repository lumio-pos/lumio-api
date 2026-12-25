use axum::http::StatusCode;
use serde_json::{Value, json};

use crate::common::{
    denied,
    fixture::{column, ok},
    platform::{AUDIT_ACTORS, AUDIT_ENTRIES, Platform, Staff},
    run, send,
};

const SHOP: &str = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8c9e";
const OTHER_SHOP: &str = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8c9f";
const COMMAND: &str = "00000000-0000-4000-8000-000000000001";
const BEFORE_THE_CONSOLE: &str = "00000000-0000-4000-8000-000000000002";
const PAYMENT: &str = "00000000-0000-4000-8000-000000000003";
const PAYMENT_OF_OTHER_SHOP: &str = "00000000-0000-4000-8000-000000000004";
const SIGN_IN: &str = "00000000-0000-4000-8000-000000000005";
const SIGN_OUT: &str = "00000000-0000-4000-8000-000000000006";
const SIGN_IN_FAILED: &str = "00000000-0000-4000-8000-000000000007";

// One page of the log, with the ids of its entries.
async fn page(p: &Platform, staff: &Staff, query: &str) -> (Vec<String>, Value) {
    let reply = send(&p.app, staff.get(&format!("{AUDIT_ENTRIES}?{query}"))).await;
    let ids = column(ok(&reply), "id")
        .into_iter()
        .map(str::to_owned)
        .collect();
    (ids, reply.body)
}

#[tokio::test]
async fn the_log_is_newest_first_and_each_filter_is_exact() {
    let mut p = Platform::start().await;
    let owner = p.owner().await;
    let person = p.staff(&[]).await;
    // The last three are of one instant, so only the id orders them.
    run(
        &mut p.superuser,
        &format!(
            "insert into platform_audit
                 (id, at, actor, staff_id, action, tenant_id, tenant_name, invoice_number, details)
             values
                 ('{COMMAND}', '2026-12-20T00:00:00Z', 'Dewi', null, 'staff.owner_link',
                     null, null, null, '{{\"name\": \"Rina\"}}'),
                 ('{BEFORE_THE_CONSOLE}', '2026-12-19T00:00:00Z', 'Rina', null, 'invoice.mark_paid',
                     '{SHOP}', null, 'INV-100001', null),
                 ('{PAYMENT}', '2027-01-20T03:12:00Z', 'Rina', '{0}', 'invoice.mark_paid',
                     '{SHOP}', 'Warung Bu Siti', 'INV-100002', '{{\"total\": 100000}}'),
                 ('{PAYMENT_OF_OTHER_SHOP}', '2027-01-20T03:12:00Z', 'Rina', '{0}',
                     'invoice.mark_paid', '{OTHER_SHOP}', 'Kopi Budi', 'INV-100003', null),
                 ('{SIGN_IN}', '2027-01-20T03:12:00Z', 'Rina', '{0}', 'staff.sign_in',
                     null, null, null, null)",
            person.id
        ),
    )
    .await;
    let newest_first = [
        SIGN_IN,
        PAYMENT_OF_OTHER_SHOP,
        PAYMENT,
        COMMAND,
        BEFORE_THE_CONSOLE,
    ];

    let (first, body) = page(&p, &owner, "limit=2").await;
    let cursor = body["meta"]["nextCursor"].as_str().unwrap();
    let (second, body) = page(&p, &owner, &format!("limit=3&cursor={cursor}")).await;
    assert_eq!([first, second].concat(), newest_first);
    assert_eq!(body["meta"], json!({"hasMore": false}));

    // A command has a typed name and no account, and an entry from before the console no shop name.
    let [payment, command, before] = body["result"].as_array().unwrap().as_slice() else {
        panic!("{body}");
    };
    assert_eq!(payment["at"], "2027-01-20T03:12:00.000Z");
    assert_eq!(payment["actorStaffId"], person.id.to_string());
    assert_eq!(payment["tenantName"], "Warung Bu Siti");
    assert_eq!(payment["details"], json!({"total": 100_000}));
    assert_eq!(command["actorName"], "Dewi");
    assert_eq!(command["actorStaffId"], Value::Null);
    assert_eq!(command["tenantId"], Value::Null);
    assert_eq!(before["tenantId"], SHOP);
    assert_eq!(before["tenantName"], Value::Null);
    assert_eq!(before["invoiceNumber"], "INV-100001");
    assert_eq!(before["details"], Value::Null);

    let of_person = format!("actorStaffId={}", person.id);
    for (query, expected) in [
        (of_person.clone(), &newest_first[..3]),
        // `from` is in the range and `to` is not.
        (
            "from=2026-12-19T00:00:00Z&to=2027-01-20T03:12:00Z".to_owned(),
            &newest_first[3..],
        ),
        (
            "from=2026-12-20T08:00:00%2B08:00".to_owned(),
            &newest_first[..4],
        ),
        (
            format!("tenantId={SHOP}"),
            &[PAYMENT, BEFORE_THE_CONSOLE][..],
        ),
        ("action=staff.sign_in".to_owned(), &[SIGN_IN][..]),
        ("action=staff.sign".to_owned(), &[][..]),
        (
            format!("{of_person}&tenantId={SHOP}&action=invoice.mark_paid"),
            &[PAYMENT][..],
        ),
    ] {
        assert_eq!(page(&p, &owner, &query).await.0, expected, "{query}");
    }
    for (query, field) in [
        ("from=2026-12-19", "from"),
        ("to=2026-02-30T00:00:00Z", "to"),
    ] {
        let reply = send(&p.app, owner.get(&format!("{AUDIT_ENTRIES}?{query}"))).await;
        assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{query}");
        assert_eq!(reply.body["errors"][0]["field"], field, "{query}");
    }
}

// A guess at a password with a wrong code always leaves this entry when the password is right, and
// not always when it is wrong. So whoever sees that there is an entry can test a guess.
#[tokio::test]
async fn a_failed_sign_in_is_in_the_log_for_an_owner_only() {
    let mut p = Platform::start().await;
    let owner = p.owner().await;
    let reader = p.staff(&["invoices.view", "audit.view"]).await;
    run(
        &mut p.superuser,
        &format!(
            "insert into platform_audit (id, at, actor, staff_id, action)
             values
                 ('{SIGN_IN_FAILED}', '2027-01-18T00:00:00Z', 'Rina', '{0}',
                     'staff.sign_in_failed'),
                 ('{SIGN_IN}', '2027-01-19T00:00:00Z', 'Rina', '{0}', 'staff.sign_in')",
            owner.id
        ),
    )
    .await;

    for (query, of_owner, of_reader) in [
        ("", &[SIGN_IN, SIGN_IN_FAILED][..], &[SIGN_IN][..]),
        (
            "action=staff.sign_in_failed",
            &[SIGN_IN_FAILED][..],
            &[][..],
        ),
    ] {
        assert_eq!(page(&p, &owner, query).await.0, of_owner, "{query}");
        assert_eq!(page(&p, &reader, query).await.0, of_reader, "{query}");
    }
    // Only the failed sign-in is older than this page, and `meta` must not say that one follows.
    let (_, body) = page(&p, &reader, "limit=1").await;
    assert_eq!(body["meta"], json!({"hasMore": false}));
}

// The filter by person offers everybody who ever acted, each under one name.
#[tokio::test]
async fn the_actors_are_each_account_of_the_log_once_and_a_removed_one_is_marked() {
    let mut p = Platform::start().await;
    let owner = p.owner().await;
    let renamed = p.staff(&[]).await.id;
    let removed = p.staff(&[]).await.id;
    run(
        &mut p.superuser,
        &format!(
            "insert into platform_audit (id, at, actor, staff_id, action)
             values
                 ('{SIGN_IN}', '2027-01-18T00:00:00Z', 'Aulia', '{removed}', 'staff.sign_in'),
                 ('{SIGN_OUT}', '2027-01-19T00:00:00Z', 'budi', '{removed}', 'staff.sign_out'),
                 (uuidv7(), '2027-01-18T00:00:00Z', 'Rina', '{renamed}', 'staff.sign_in'),
                 (uuidv7(), '2027-01-19T00:00:00Z', 'Zaki', '{renamed}', 'staff.sign_out'),
                 (uuidv7(), '2027-01-20T00:00:00Z', 'Dewi', null, 'staff.owner_link');
             update platform_staff set name = 'Citra' where id = '{renamed}';
             delete from platform_staff where id = '{removed}'"
        ),
    )
    .await;

    // The owner has no entry, and Dewi ran a command and has no account.
    assert_eq!(
        ok(&send(&p.app, owner.get(AUDIT_ACTORS)).await),
        &json!([
            {"staffId": removed.to_string(), "name": "budi", "isRemoved": true},
            {"staffId": renamed.to_string(), "name": "Citra", "isRemoved": false},
        ])
    );
    let second = send(
        &p.app,
        owner.get(&format!("{AUDIT_ACTORS}?page=2&pageSize=1")),
    )
    .await;
    assert_eq!(column(ok(&second), "name"), ["Citra"]);
    assert_eq!(
        second.body["meta"],
        json!({"page": 2, "pageSize": 1, "total": 2})
    );

    let (entries, _) = page(&p, &owner, &format!("actorStaffId={removed}")).await;
    assert_eq!(entries, [SIGN_OUT, SIGN_IN]);
}

// The entry of a payment shows its total, so the log alone is not enough.
#[tokio::test]
async fn the_log_and_its_actors_need_both_permissions_at_every_read() {
    let mut p = Platform::start().await;
    let staff = p.staff(&["invoices.view", "audit.view"]).await;
    let paths = [AUDIT_ENTRIES, AUDIT_ACTORS];
    for path in paths {
        ok(&send(&p.app, staff.get(path)).await);
    }

    for left in ["audit.view", "invoices.view"] {
        run(
            &mut p.superuser,
            &format!("update platform_role set permissions = '{{{left}}}' where not is_owner"),
        )
        .await;
        for path in paths {
            denied(&send(&p.app, staff.get(path)).await);
        }
    }
}
