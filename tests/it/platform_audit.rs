use serde_json::{Value, json};

use crate::common::{
    denied,
    fixture::{column, ok},
    platform::{AUDIT_ENTRIES, Platform, Staff},
    run, send,
};

const SHOP: &str = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8c9e";
const OTHER_SHOP: &str = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8c9f";
const COMMAND: &str = "00000000-0000-4000-8000-000000000001";
const BEFORE_THE_CONSOLE: &str = "00000000-0000-4000-8000-000000000002";
const PAYMENT: &str = "00000000-0000-4000-8000-000000000003";
const PAYMENT_OF_OTHER_SHOP: &str = "00000000-0000-4000-8000-000000000004";
const SIGN_IN: &str = "00000000-0000-4000-8000-000000000005";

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
}

// The entry of a payment shows its total, so the log alone is not enough.
#[tokio::test]
async fn the_log_needs_both_permissions_at_every_read() {
    let mut p = Platform::start().await;
    let staff = p.staff(&["invoices.view", "audit.view"]).await;
    ok(&send(&p.app, staff.get(AUDIT_ENTRIES)).await);

    for left in ["audit.view", "invoices.view"] {
        run(
            &mut p.superuser,
            &format!("update platform_role set permissions = '{{{left}}}' where not is_owner"),
        )
        .await;
        denied(&send(&p.app, staff.get(AUDIT_ENTRIES)).await);
    }
}
