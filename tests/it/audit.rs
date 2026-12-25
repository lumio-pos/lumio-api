use axum::http::{Method, StatusCode};
use serde_json::{Value, json};

use crate::common::{
    BUSINESS, DEVICE_KEY_A, EMAIL, Reply, assert_error, assert_not_signed_in,
    fixture::{Fixture, column, created, id, ok},
    query_refused, request, send, sign_up,
};

const MANAGER_EMAIL: &str = "dewi@warungsiti.example";
const CASHIER_EMAIL: &str = "agus@warungsiti.example";
const OTHER_EMAIL: &str = "budi@kopibudi.example";
const AUDIT: &str = "/audit-events";
const OUTLETS: &str = "/outlets";
const ROLES: &str = "/roles";

fn invalid_cursor(reply: &Reply) {
    assert_error(reply, StatusCode::BAD_REQUEST, "E-100011", "cursor");
}

impl Fixture {
    // Five entries written by one statement, so they share one `at`, which is what a transaction
    // that records several entries gives.
    async fn add_five_entries_with_one_time(&mut self) {
        self.run(
            "insert into audit_event (tenant_id, actor_staff_id, action, entity_type, entity_id)
             select s.tenant_id, s.id, 'test.five', 'test', gen_random_uuid()
             from staff s, generate_series(1, 5)",
        )
        .await;
    }
}

#[tokio::test]
async fn five_entries_with_one_time_page_through_at_limit_2_with_no_gap_and_no_repeat() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_five_entries_with_one_time().await;
    let distinct_times: i64 = f
        .scalar("select count(distinct at) from audit_event where action = 'test.five'")
        .await;
    assert_eq!(distinct_times, 1);
    let newest_first: Vec<String> = sqlx::query_scalar(
        "select id::text from audit_event where action = 'test.five' order by at desc, id desc",
    )
    .fetch_all(&mut f.superuser)
    .await
    .unwrap();

    let mut seen: Vec<String> = Vec::new();
    let mut cursor: Option<String> = None;
    let mut pages = 0;
    loop {
        let query = match &cursor {
            Some(cursor) => format!("{AUDIT}?action=test.five&limit=2&cursor={cursor}"),
            None => format!("{AUDIT}?action=test.five&limit=2"),
        };
        let page = f.get(&query, &owner).await;
        seen.extend(column(ok(&page), "id").into_iter().map(str::to_owned));
        pages += 1;
        let meta = &page.body["meta"];
        if meta["hasMore"] == true {
            assert_eq!(column(ok(&page), "id").len(), 2);
            cursor = Some(meta["nextCursor"].as_str().unwrap().to_owned());
        } else {
            // The last page says there is no more and has no cursor.
            assert_eq!(meta, &json!({"hasMore": false}));
            break;
        }
    }
    assert_eq!(pages, 3);
    assert_eq!(seen, newest_first);

    // A page that ends exactly at the end has no next page.
    let exact = f
        .get(&format!("{AUDIT}?action=test.five&limit=5"), &owner)
        .await;
    assert_eq!(exact.body["meta"], json!({"hasMore": false}));
    assert_eq!(column(ok(&exact), "id").len(), 5);
}

#[tokio::test]
async fn a_forged_cursor_gets_invalid_cursor_and_names_no_row_of_another_tenant() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_five_entries_with_one_time().await;
    let id = id(1);
    for cursor in ["abc".to_owned(), format!("1797674400000000~{id}~{id}")] {
        invalid_cursor(&f.get(&format!("{AUDIT}?cursor={cursor}"), &owner).await);
    }
    invalid_cursor(&f.get(&format!("{AUDIT}?cursor="), &owner).await);
    // PostgreSQL holds no instant before 4714 BC, so such a time is malformed, not a database error.
    invalid_cursor(
        &f.get(&format!("{AUDIT}?cursor=-210866803200000001~{id}"), &owner)
            .await,
    );
    let first = f
        .get(&format!("{AUDIT}?cursor=-210866803200000000~{id}"), &owner)
        .await;
    ok(&first);

    // A cursor is a place in the order and nothing else: with the place of another tenant's row
    // the list is still this tenant's rows only.
    let page = f.get(&format!("{AUDIT}?limit=1"), &owner).await;
    assert_eq!(ok(&page).as_array().unwrap().len(), 1);
    sign_up(&f.app, &mut f.inbox, OTHER_EMAIL).await;
    let other_cursor: String = sqlx::query_scalar(
        "select (extract(epoch from at) * 1000000)::bigint::text || '~' || id::text
         from audit_event
         where tenant_id = (select tenant_id from account where email = $1)",
    )
    .bind(OTHER_EMAIL)
    .fetch_one(&mut f.superuser)
    .await
    .unwrap();
    let after_other = f
        .get(&format!("{AUDIT}?cursor={other_cursor}&limit=200"), &owner)
        .await;
    let other_ids: Vec<String> = sqlx::query_scalar(
        "select id::text from audit_event
         where tenant_id = (select tenant_id from account where email = $1)",
    )
    .bind(OTHER_EMAIL)
    .fetch_all(&mut f.superuser)
    .await
    .unwrap();
    // Nothing of the other tenant shows, after its cursor or in the whole list.
    let all = f.get(&format!("{AUDIT}?limit=200"), &owner).await;
    for page in [&after_other, &all] {
        for id in column(ok(page), "id") {
            assert!(!other_ids.iter().any(|other| other == id));
        }
    }
}

#[tokio::test]
async fn limit_and_filters_are_checked_before_the_log_is_read() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_five_entries_with_one_time().await;

    // A limit that is not a number cannot be read as a whole, so it is on `_root`.
    for (query, field) in [
        ("limit=0", "limit"),
        ("limit=201", "limit"),
        ("limit=-1", "_root"),
        ("limit=many", "_root"),
        ("entityId=1", "entityId"),
        ("actorStaffId=not-a-uuid", "actorStaffId"),
        ("actorDeviceId=1", "actorDeviceId"),
        ("from=2026-12-19", "from"),
        ("from=2026-12-19T09:00:00", "from"),
        ("from=now", "from"),
        ("to=2026-12-19%2009:00:00Z", "to"),
        ("to=2026-13-45T00:00:00Z", "to"),
        ("from=2026-02-30T00:00:00Z", "from"),
        ("from=2026-02-30T00:00:00Z&to=2026-13-45T00:00:00Z", "from"),
        // PostgreSQL cannot hold a NUL in a text.
        ("entityType=%00", "entityType"),
        ("action=a%00b", "action"),
        ("excludeAction=a%00b", "excludeAction"),
        ("entityType=", "entityType"),
        ("entityType=role,,staff", "entityType"),
        ("entityType=role,", "entityType"),
        ("entityType=a,b,c,d,e,f,g,h,i,j,k", "entityType"),
    ] {
        query_refused(&f.get(&format!("{AUDIT}?{query}"), &owner).await, field);
    }
    // PostgreSQL reads the end of a day as an instant, so the database decides what exists.
    let page = f
        .get(&format!("{AUDIT}?to=2026-12-19T24:00:00Z"), &owner)
        .await;
    assert_eq!(page.status, StatusCode::OK, "{}", page.body);
    let page = f.get(&format!("{AUDIT}?limit=200"), &owner).await;
    assert_eq!(column(ok(&page), "id").len(), 6);
}

#[tokio::test]
async fn each_filter_is_an_exact_match_and_from_is_inclusive_and_to_exclusive() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    let staff: String = f.scalar("select id::text from staff").await;
    let device: String = f
        .scalar(&format!(
            "with o as (insert into outlet (tenant_id, name, time_zone)
                        select tenant_id, 'Kedai', 'Asia/Jakarta' from staff returning tenant_id, id)
             insert into device (tenant_id, outlet_id, name, public_key, device_letter)
             select tenant_id, id, 'Kasir 1', decode('{}', 'base64'), 'A' from o returning id::text",
            DEVICE_KEY_A.trim()
        ))
        .await;
    f.run(&format!(
        "insert into audit_event
             (tenant_id, at, actor_staff_id, actor_device_id, action, entity_type, entity_id)
         select s.tenant_id, v.at::timestamptz, v.staff, v.device, v.action, v.entity_type,
                v.entity_id::uuid
         from staff s, (values
             ('2026-11-01T00:00:00Z', '{staff}'::uuid, null::uuid, 'sale.create', 'sale', '{}'),
             ('2026-11-02T00:00:00Z', null, '{device}'::uuid, 'sale.create', 'sale', '{}'),
             ('2026-11-03T00:00:00Z', '{staff}'::uuid, null, 'shift.open', 'shift', '{}')
         ) as v(at, staff, device, action, entity_type, entity_id)",
        id(1),
        id(2),
        id(3)
    ))
    .await;
    let list = async |query: &str| {
        let reply = f.get(&format!("{AUDIT}?{query}"), &owner).await;
        column(ok(&reply), "entityId")
            .into_iter()
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };

    assert_eq!(list("entityType=sale").await, [id(2), id(1)]);
    assert_eq!(list("entityType=sal").await, Vec::<String>::new());
    assert_eq!(list("action=shift.open").await, [id(3)]);
    assert_eq!(list("entityType=shift,sale").await, [id(3), id(2), id(1)]);
    assert_eq!(
        list("entityType=shift,sale&excludeAction=sale.create").await,
        [id(3)]
    );
    assert_eq!(
        list("action=sale.create&excludeAction=sale.create").await,
        Vec::<String>::new()
    );
    assert_eq!(list(&format!("entityId={}", id(2))).await, [id(2)]);
    assert_eq!(
        list(&format!("actorStaffId={staff}&entityType=sale")).await,
        [id(1)]
    );
    assert_eq!(list(&format!("actorDeviceId={device}")).await, [id(2)]);
    // The filters combine with and.
    assert_eq!(
        list(&format!("actorDeviceId={device}&action=shift.open")).await,
        Vec::<String>::new()
    );
    // The instant of an entry is in `from` and not in `to`.
    assert_eq!(
        list("from=2026-11-02T00:00:00Z&to=2026-11-03T00:00:00Z").await,
        [id(2)]
    );
    assert_eq!(
        list("from=2026-11-02T00:00:00Z&entityType=sale").await,
        [id(2)]
    );
    assert_eq!(
        list("to=2026-11-02T00:00:00Z&entityType=sale").await,
        [id(1)]
    );
    // The same instant in another zone.
    assert_eq!(
        list("from=2026-11-02T07:00:00%2B07:00&to=2026-11-03T07:00:00.000%2B07:00").await,
        [id(2)]
    );
}

#[tokio::test]
async fn an_audit_entry_shows_who_changed_what_with_the_changed_fields_only() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    let staff: String = f.scalar("select id::text from staff").await;
    let cashier_role = f.role_id("Cashier").await;
    created(
        &f.post(
            ROLES,
            &owner,
            &json!({"id": id(1), "name": "Temp", "sourceRoleId": cashier_role}),
        )
        .await,
    );
    ok(&f
        .patch(
            &format!("{ROLES}/{}", id(1)),
            &owner,
            &json!({"name": "Kasir"}),
        )
        .await);

    let page = f
        .get(
            &format!("{AUDIT}?entityType=role&entityId={}", id(1)),
            &owner,
        )
        .await;
    let rows = ok(&page).as_array().unwrap();
    assert_eq!(rows.len(), 2);
    let update = &rows[0];
    assert_eq!(update["action"], "role.update");
    assert_eq!(update["actorStaffId"], staff);
    assert_eq!(update["actorDeviceId"], Value::Null);
    assert_eq!(update["entityType"], "role");
    assert_eq!(update["before"], json!({"name": "Temp"}));
    assert_eq!(update["after"], json!({"name": "Kasir"}));
    assert!(update["at"].as_str().unwrap().ends_with('Z'));
    let create = &rows[1];
    assert_eq!(create["action"], "role.create");
    assert_eq!(create["before"], Value::Null);
    assert_eq!(create["after"]["name"], "Temp");
    assert_eq!(update.as_object().unwrap().len(), 9);

    ok(&f.delete(&format!("{ROLES}/{}", id(1)), &owner).await);
    let page = f.get(&format!("{AUDIT}?action=role.delete"), &owner).await;
    let delete = &ok(&page)[0];
    assert_eq!(delete["after"], Value::Null);
    assert_eq!(delete["before"]["name"], "Kasir");

    // The sign-up wrote the first entry of the log, with no `before`.
    let first = f
        .get(&format!("{AUDIT}?action=tenant.create"), &owner)
        .await;
    assert_eq!(ok(&first)[0]["after"], json!({"name": BUSINESS}));
}

#[tokio::test]
async fn a_manager_template_user_reads_the_entries_of_every_outlet_and_a_cashier_none() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    for number in [1, 2] {
        created(
            &f.post(
                OUTLETS,
                &owner,
                &json!({"id": id(number), "name": format!("Kedai {number}"), "timeZone": "Asia/Jakarta"}),
            )
            .await,
        );
    }
    // The manager works in the first outlet only.
    let manager = f
        .add_staff(MANAGER_EMAIL, "Manager", &[id(1).as_str()])
        .await;
    let cashier = f.add_staff(CASHIER_EMAIL, "Cashier", &[]).await;

    let outlets = f.get(OUTLETS, &manager).await;
    assert_eq!(ok(&outlets).as_array().unwrap().len(), 1);
    let entries = f
        .get(&format!("{AUDIT}?action=outlet.create"), &manager)
        .await;
    let mut entity_ids = column(ok(&entries), "entityId");
    entity_ids.sort_unstable();
    assert_eq!(entity_ids, [id(1), id(2)]);

    assert_error(
        &f.get(AUDIT, &cashier).await,
        StatusCode::FORBIDDEN,
        "E-110011",
        "_root",
    );
}

#[tokio::test]
async fn the_log_is_read_in_a_read_only_tenant_and_needs_a_session() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.run("update subscription set trial_ends_at = now() - interval '8 days'")
        .await;
    assert_eq!(ok(&f.get(AUDIT, &owner).await).as_array().unwrap().len(), 1);

    let reply = send(&f.app, request(Method::GET, AUDIT, None, None)).await;
    assert_not_signed_in(&reply);
}
