// The receipt settings of an outlet and the printers of a cashier device, and what a till pulls of
// them.

use axum::{
    body::Body,
    http::{Method, Request, StatusCode, header},
};
use serde_json::{Value, json};

mod common;
use common::{
    APP_SIGN_IN, EMAIL, PASSWORD, Reply, SignedIn, assert_error, assert_not_signed_in, bearer,
    denied,
    device::{KEY_A, KEY_B, Till, device_path, revoke_path},
    fixture::{Fixture, column, commit_later, created, id, ok},
    out_of_scope, post_json, request, send,
};

const MANAGER_EMAIL: &str = "dewi@warungsiti.example";
const CASHIER_EMAIL: &str = "agus@warungsiti.example";
const OUTLETS: &str = "/api/outlets";

fn receipt_path(outlet: u32) -> String {
    format!("{OUTLETS}/{}/receipt-settings", id(outlet))
}

fn printers_path(device: &str) -> String {
    format!("{}/printers", device_path(device))
}

fn printer_path(device: &str, number: u32) -> String {
    format!("{}/{}", printers_path(device), id(number))
}

fn archive(number: u32) -> String {
    format!("{OUTLETS}/{}/archive", id(number))
}

// A printer body with the four fields that a create needs.
fn printer(number: u32, name: &str) -> Value {
    json!({
        "id": id(number),
        "name": name,
        "connection": "bluetooth",
        "address": format!("66:22:AA:10:4B:{number:02X}"),
    })
}

fn with(mut base: Value, extra: Value) -> Value {
    for (key, value) in extra.as_object().unwrap() {
        base[key] = value.clone();
    }
    base
}

fn receipt(header: Value, footer: Value, width: &str, ticket: bool) -> Value {
    json!({
        "headerText": header,
        "footerText": footer,
        "paperWidth": width,
        "orderTicketEnabled": ticket,
    })
}

// A request that carries the access token of a till.
async fn as_till(
    f: &Fixture,
    till: &Till,
    method: Method,
    path: &str,
    body: Option<&Value>,
) -> Reply {
    let mut builder = Request::builder()
        .method(method)
        .uri(path)
        .header(header::AUTHORIZATION, format!("Bearer {}", till.access));
    let body = match body {
        Some(body) => {
            builder = builder.header(header::CONTENT_TYPE, "application/json");
            Body::from(body.to_string())
        }
        None => Body::empty(),
    };
    send(&f.app, builder.body(body).unwrap()).await
}

// The names of the default printers of a device, which is one name or none.
async fn default_names(f: &mut Fixture, device: &str) -> String {
    f.scalar(&format!(
        "select coalesce(string_agg(name, ',' order by name), '') from device_printer
         where device_id = '{device}' and is_default"
    ))
    .await
}

async fn printer_count(f: &mut Fixture, device: &str) -> i64 {
    f.scalar(&format!(
        "select count(*) from device_printer where device_id = '{device}'"
    ))
    .await
}

// What the outlet body of a full pull holds, for the till.
async fn outlet_body(f: &Fixture, till: &Till) -> Value {
    let reply = f.pull(till, None, 500).await;
    ok(&reply)["changes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|change| change["entity"] == "outlet")
        .unwrap()["outlet"]
        .clone()
}

// The outlet changes after a cursor, and the cursor after them.
async fn outlet_changes(f: &Fixture, till: &Till, cursor: &str) -> (Vec<Value>, String) {
    let reply = f.pull(till, Some(cursor), 500).await;
    let result = ok(&reply);
    let changes = result["changes"].as_array().unwrap().clone();
    (changes, result["nextCursor"].as_str().unwrap().to_owned())
}

async fn first_cursor(f: &Fixture, till: &Till) -> String {
    let reply = f.pull(till, None, 500).await;
    ok(&reply)["nextCursor"].as_str().unwrap().to_owned()
}

// Two outlets, and two tills in the first one.
struct Shop {
    f: Fixture,
    owner: SignedIn,
    first: Till,
    other: Till,
    second: Till,
}

async fn shop() -> Shop {
    let f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 1, "Kedai 1").await;
    f.add_outlet(&owner, 2, "Kedai 2").await;
    let first = f.till(&owner, 1, &KEY_A).await;
    let other = f.till(&owner, 1, &KEY_B).await;
    let second = f.till(&owner, 2, &KEY_A).await;
    Shop {
        f,
        owner,
        first,
        other,
        second,
    }
}

#[tokio::test]
async fn a_new_outlet_has_receipt_settings_and_a_repeat_adds_nothing() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 1, "Kedai 1").await;

    let first = ok(&f.get(&receipt_path(1), &owner).await).clone();
    assert_eq!(
        first,
        json!({
            "outletId": id(1),
            "headerText": null,
            "footerText": null,
            "paperWidth": "mm58",
            "orderTicketEnabled": true,
            "updatedAt": first["updatedAt"],
        })
    );
    assert_eq!(f.count("receipt_settings").await, 1);

    let body = json!({"id": id(1), "name": "Kedai 1", "timeZone": "Asia/Jakarta"});
    assert_eq!(f.post(OUTLETS, &owner, &body).await.status, StatusCode::OK);
    assert_eq!(f.count("receipt_settings").await, 1);
}

#[tokio::test]
async fn the_receipt_settings_are_replaced_and_a_change_that_changes_nothing_is_not_audited() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 1, "Kedai 1").await;
    let tenant = f.tenant().await;
    let version = f.version(&tenant).await;

    let body = receipt(
        json!("Warung Bu Siti\nJl. Pahlawan No. 12"),
        json!("Terima kasih"),
        "mm80",
        false,
    );
    let put = ok(&f.put(&receipt_path(1), &owner, &body).await).clone();
    assert_eq!(put["headerText"], "Warung Bu Siti\nJl. Pahlawan No. 12");
    assert_eq!(put["footerText"], "Terima kasih");
    assert_eq!(put["paperWidth"], "mm80");
    assert_eq!(put["orderTicketEnabled"], false);
    assert_eq!(ok(&f.get(&receipt_path(1), &owner).await), &put);
    assert_eq!(f.audit_entries("receipt_settings.update").await, 1);
    assert_eq!(
        f.audit_values("receipt_settings.update").await,
        (
            Some(json!({
                "headerText": null,
                "footerText": null,
                "paperWidth": "mm58",
                "orderTicketEnabled": true,
            })),
            Some(json!({
                "headerText": "Warung Bu Siti\nJl. Pahlawan No. 12",
                "footerText": "Terima kasih",
                "paperWidth": "mm80",
                "orderTicketEnabled": false,
            }))
        )
    );
    assert_eq!(f.version(&tenant).await, version + 1);

    // The same body again changes nothing: no entry, no new version, the same time.
    let again = ok(&f.put(&receipt_path(1), &owner, &body).await).clone();
    assert_eq!(again, put);
    assert_eq!(f.audit_entries("receipt_settings.update").await, 1);
    assert_eq!(f.version(&tenant).await, version + 1);

    // Only the field that differs is recorded, and null clears a text.
    ok(&f
        .put(
            &receipt_path(1),
            &owner,
            &receipt(json!(null), json!("Terima kasih"), "mm80", false),
        )
        .await);
    assert_eq!(
        f.audit_values("receipt_settings.update").await,
        (
            Some(json!({"headerText": "Warung Bu Siti\nJl. Pahlawan No. 12"})),
            Some(json!({"headerText": null}))
        )
    );
    assert_eq!(f.version(&tenant).await, version + 2);
}

#[tokio::test]
async fn the_receipt_settings_refuse_what_the_rules_forbid() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 1, "Kedai 1").await;
    let good = receipt(json!("Header"), json!("Footer"), "mm58", true);
    let long = "a".repeat(301);

    for (field, bad) in [
        ("headerText", json!("")),
        ("footerText", json!("")),
        ("headerText", json!(long)),
        ("footerText", json!(long)),
        ("headerText", json!("a\rb")),
        ("footerText", json!("a\tb")),
        ("headerText", json!("a\u{2028}b")),
    ] {
        let reply = f
            .put(
                &receipt_path(1),
                &owner,
                &with(good.clone(), json!({field: bad})),
            )
            .await;
        assert_error(&reply, StatusCode::BAD_REQUEST, "E-100005", field);
    }
    // A text of exactly 300 characters, line breaks and a text of one break are fine.
    for text in ["a".repeat(300), "a\nb".to_owned(), "\n".to_owned()] {
        ok(&f
            .put(
                &receipt_path(1),
                &owner,
                &with(good.clone(), json!({"headerText": text})),
            )
            .await);
    }

    // The schema refuses a missing key, a wrong type and a width that does not exist.
    for bad in [
        json!({"headerText": null, "footerText": null, "paperWidth": "mm58"}),
        json!({"footerText": null, "paperWidth": "mm58", "orderTicketEnabled": true}),
        with(good.clone(), json!({"paperWidth": "mm100"})),
        with(good.clone(), json!({"paperWidth": null})),
        with(good.clone(), json!({"orderTicketEnabled": "yes"})),
        with(good.clone(), json!({"headerText": 5})),
    ] {
        let reply = f.put(&receipt_path(1), &owner, &bad).await;
        assert_error(&reply, StatusCode::BAD_REQUEST, "E-100005", "_root");
    }
    let path = format!("{OUTLETS}/not-a-uuid/receipt-settings");
    assert_error(
        &f.put(&path, &owner, &good).await,
        StatusCode::BAD_REQUEST,
        "E-100008",
        "_root",
    );
    assert_error(
        &f.get(&path, &owner).await,
        StatusCode::BAD_REQUEST,
        "E-100008",
        "_root",
    );
    assert_error(
        &f.put(&receipt_path(9), &owner, &good).await,
        StatusCode::NOT_FOUND,
        "E-180001",
        "_root",
    );
    assert_error(
        &f.get(&receipt_path(9), &owner).await,
        StatusCode::NOT_FOUND,
        "E-180001",
        "_root",
    );
    // The refusals wrote nothing but the three good bodies above, of which two changed it.
    assert_eq!(f.audit_entries("receipt_settings.update").await, 3);
}

#[tokio::test]
async fn the_receipt_operations_check_permission_scope_the_archive_and_the_subscription() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 1, "Kedai 1").await;
    f.add_outlet(&owner, 2, "Kedai 2").await;
    let manager = f
        .add_staff(MANAGER_EMAIL, "Manager", &[id(1).as_str()])
        .await;
    let cashier = f.add_staff(CASHIER_EMAIL, "Cashier", &[]).await;
    let body = receipt(json!("Header"), json!(null), "mm80", true);

    // A cashier can do neither, and the body is not read first.
    denied(&f.get(&receipt_path(1), &cashier).await);
    denied(&f.put(&receipt_path(1), &cashier, &body).await);
    denied(&f.put(&receipt_path(1), &cashier, &json!({})).await);

    // A user of one outlet works on that outlet only.
    ok(&f.get(&receipt_path(1), &manager).await);
    out_of_scope(&f.get(&receipt_path(2), &manager).await);
    out_of_scope(&f.put(&receipt_path(2), &manager, &body).await);
    assert_eq!(
        ok(&f.put(&receipt_path(1), &manager, &body).await)["headerText"],
        "Header"
    );

    // An archived outlet is read and not changed.
    ok(&f.post(&archive(2), &owner, &json!({})).await);
    ok(&f.get(&receipt_path(2), &owner).await);
    assert_error(
        &f.put(&receipt_path(2), &owner, &body).await,
        StatusCode::CONFLICT,
        "E-180004",
        "_root",
    );

    // A tenant in `read_only` reads and writes nothing.
    f.run("update subscription set trial_ends_at = now() - interval '8 days'")
        .await;
    let audit = f.count("audit_event").await;
    ok(&f.get(&receipt_path(1), &owner).await);
    let changed = receipt(json!("Other"), json!(null), "mm80", true);
    assert_error(
        &f.put(&receipt_path(1), &owner, &changed).await,
        StatusCode::FORBIDDEN,
        "E-100010",
        "_root",
    );
    assert_eq!(f.count("audit_event").await, audit);
}

#[tokio::test]
async fn the_receipt_settings_reach_the_pull_of_their_outlet_only() {
    let s = shop().await;
    let (f, owner) = (&s.f, &s.owner);

    // A new outlet pulls the defaults.
    let body = outlet_body(f, &s.first).await;
    assert_eq!(body["headerText"], Value::Null);
    assert_eq!(body["footerText"], Value::Null);
    assert_eq!(body["paperWidth"], "mm58");
    assert_eq!(body["orderTicketEnabled"], true);
    assert_eq!(body["printers"], json!([]));

    let one = first_cursor(f, &s.first).await;
    let two = first_cursor(f, &s.second).await;
    let other = first_cursor(f, &s.other).await;
    ok(&f
        .put(
            &receipt_path(1),
            owner,
            &receipt(json!("Header"), json!("Footer"), "mm80", false),
        )
        .await);

    // Every till of outlet 1 hears of it, and the till of outlet 2 does not.
    for (till, cursor) in [(&s.first, &one), (&s.other, &other)] {
        let (changes, _) = outlet_changes(f, till, cursor).await;
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0]["id"], id(1));
        let outlet = &changes[0]["outlet"];
        assert_eq!(outlet["headerText"], "Header");
        assert_eq!(outlet["footerText"], "Footer");
        assert_eq!(outlet["paperWidth"], "mm80");
        assert_eq!(outlet["orderTicketEnabled"], false);
    }
    let (changes, _) = outlet_changes(f, &s.second, &two).await;
    assert!(changes.is_empty());

    // A full download says the same, and the other outlet keeps its defaults.
    let body = outlet_body(f, &s.first).await;
    assert_eq!(
        (&body["headerText"], &body["orderTicketEnabled"]),
        (&json!("Header"), &json!(false))
    );
    let body = outlet_body(f, &s.second).await;
    assert_eq!(
        (&body["headerText"], &body["orderTicketEnabled"]),
        (&Value::Null, &json!(true))
    );
}

#[tokio::test]
async fn the_first_printer_is_the_default_and_a_later_one_takes_it_only_when_asked() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 1, "Kedai 1").await;
    f.add_devices(1, &["A"]).await;
    let device = f.device_id(1, "A").await;
    let list = printers_path(&device);

    // The first is the default whatever the body says, and a missing `paperWidth` is null.
    let first = created(
        &f.post(
            &list,
            &owner,
            &with(printer(101, "Counter"), json!({"isDefault": false})),
        )
        .await,
    )
    .clone();
    assert_eq!(first["id"], id(101));
    assert_eq!(first["deviceId"], device);
    assert_eq!(first["connection"], "bluetooth");
    assert_eq!(first["paperWidth"], Value::Null);
    assert_eq!(first["isDefault"], true);

    // A later one is not, unless it asks, and it has its own paper width.
    let second = created(
        &f.post(
            &list,
            &owner,
            &with(printer(102, "Kitchen"), json!({"paperWidth": "mm80"})),
        )
        .await,
    )
    .clone();
    assert_eq!(
        (&second["isDefault"], &second["paperWidth"]),
        (&json!(false), &json!("mm80"))
    );
    assert_eq!(default_names(&mut f, &device).await, "Counter");

    let third = created(
        &f.post(
            &list,
            &owner,
            &with(printer(103, "Bar"), json!({"isDefault": true})),
        )
        .await,
    )
    .clone();
    assert_eq!(third["isDefault"], true);
    assert_eq!(default_names(&mut f, &device).await, "Bar");
    assert_eq!(printer_count(&mut f, &device).await, 3);

    // The audit log has each create, and the printer that lost the default is recorded too.
    assert_eq!(f.audit_entries("device_printer.create").await, 3);
    assert_eq!(f.audit_entries("device_printer.update").await, 1);
    assert_eq!(
        f.audit_values("device_printer.update").await,
        (
            Some(json!({"isDefault": true})),
            Some(json!({"isDefault": false}))
        )
    );
    let lost: String = f
        .scalar("select entity_id::text from audit_event where action = 'device_printer.update'")
        .await;
    assert_eq!(lost, id(101));

    // The list is oldest first and pages.
    let reply = f.get(&list, &owner).await;
    assert_eq!(column(ok(&reply), "name"), ["Counter", "Kitchen", "Bar"]);
    assert_eq!(reply.body["meta"]["total"], 3);
    let reply = f.get(&format!("{list}?page=2&pageSize=2"), &owner).await;
    assert_eq!(column(ok(&reply), "name"), ["Bar"]);
    assert_eq!(reply.body["meta"]["total"], 3);
    assert_error(
        &f.get(&format!("{list}?pageSize=0"), &owner).await,
        StatusCode::BAD_REQUEST,
        "E-100008",
        "_root",
    );
}

#[tokio::test]
async fn a_sixth_printer_is_refused_and_a_retry_of_the_fifth_is_not() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 1, "Kedai 1").await;
    f.add_devices(1, &["A", "B"]).await;
    let device = f.device_id(1, "A").await;
    let other = f.device_id(1, "B").await;
    let list = printers_path(&device);

    for number in 101..=105 {
        created(
            &f.post(&list, &owner, &printer(number, &format!("P{number}")))
                .await,
        );
    }
    assert_error(
        &f.post(&list, &owner, &printer(106, "P106")).await,
        StatusCode::CONFLICT,
        "E-140010",
        "_root",
    );
    assert_eq!(printer_count(&mut f, &device).await, 5);

    // The fifth create again is a repeat, so it answers 200 and is not counted as a sixth. The
    // first one repeats although it was made the default, because the body did not say so.
    let before = f.count("audit_event").await;
    for number in [105, 101] {
        let reply = f
            .post(&list, &owner, &printer(number, &format!("P{number}")))
            .await;
        assert_eq!(ok(&reply)["id"], id(number));
    }
    assert_eq!(f.count("audit_event").await, before);
    assert_eq!(printer_count(&mut f, &device).await, 5);

    // The same id with other values, or on another device, is a clash and not a repeat.
    for (path, body) in [
        (&list, printer(105, "Renamed")),
        (
            &list,
            with(printer(105, "P105"), json!({"isDefault": true})),
        ),
        (
            &list,
            with(printer(105, "P105"), json!({"paperWidth": "mm58"})),
        ),
        (&printers_path(&other), printer(105, "P105")),
    ] {
        assert_error(
            &f.post(path, &owner, &body).await,
            StatusCode::CONFLICT,
            "E-100009",
            "_root",
        );
    }
    assert_eq!(printer_count(&mut f, &other).await, 0);

    // Another device has its own five.
    created(
        &f.post(&printers_path(&other), &owner, &printer(111, "Own"))
            .await,
    );

    // A printer that is deleted frees a place.
    ok(&f.delete(&printer_path(&device, 103), &owner).await);
    created(&f.post(&list, &owner, &printer(106, "P106")).await);
}

#[tokio::test]
async fn creates_at_the_same_time_cannot_pass_the_limit() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 1, "Kedai 1").await;
    f.add_devices(1, &["A"]).await;
    let device = f.device_id(1, "A").await;
    let list = printers_path(&device);
    for number in 101..=102 {
        created(
            &f.post(&list, &owner, &printer(number, &format!("P{number}")))
                .await,
        );
    }

    let create = |number: u32| {
        let body = with(
            printer(number, &format!("P{number}")),
            json!({"isDefault": true}),
        );
        let (f, owner, list) = (&f, &owner, &list);
        async move { f.post(list, owner, &body).await }
    };
    let replies = tokio::join!(
        create(103),
        create(104),
        create(105),
        create(106),
        create(107)
    );
    let replies = [replies.0, replies.1, replies.2, replies.3, replies.4];

    let made = replies
        .iter()
        .filter(|reply| reply.status == StatusCode::CREATED)
        .count();
    assert_eq!(made, 3);
    for reply in replies
        .iter()
        .filter(|reply| reply.status != StatusCode::CREATED)
    {
        assert_error(reply, StatusCode::CONFLICT, "E-140010", "_root");
    }
    assert_eq!(printer_count(&mut f, &device).await, 5);
    // Every create asked for the default, so the one that was last holds it, and it is one.
    let defaults: i64 = f
        .scalar(&format!(
            "select count(*) from device_printer where device_id = '{device}' and is_default"
        ))
        .await;
    assert_eq!(defaults, 1);
}

#[tokio::test]
async fn createdeviceprinter_refuses_what_the_schema_does_not_allow() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 1, "Kedai 1").await;
    f.add_devices(1, &["A"]).await;
    let device = f.device_id(1, "A").await;
    let list = printers_path(&device);
    let good = printer(101, "Counter");

    let field = |key: &str, value: Value, name: &str| {
        (with(good.clone(), json!({key: value})), name.to_owned())
    };
    for (body, name) in [
        field("id", json!("not-a-uuid"), "id"),
        field("name", json!(""), "name"),
        field("name", json!(" Counter"), "name"),
        field("name", json!("a".repeat(41)), "name"),
        field("name", json!("Co\nunter"), "name"),
        field("address", json!(""), "address"),
        field("address", json!("a".repeat(101)), "address"),
        field("address", json!("a\tb"), "address"),
    ] {
        assert_error(
            &f.post(&list, &owner, &body).await,
            StatusCode::BAD_REQUEST,
            "E-100005",
            &name,
        );
    }
    for bad in [
        json!({"id": id(101), "name": "Counter", "connection": "bluetooth"}),
        json!({"id": id(101), "name": "Counter", "address": "x"}),
        with(good.clone(), json!({"connection": "serial"})),
        with(good.clone(), json!({"paperWidth": "mm100"})),
        with(good.clone(), json!({"isDefault": "yes"})),
        with(good.clone(), json!({"name": 5})),
    ] {
        assert_error(
            &f.post(&list, &owner, &bad).await,
            StatusCode::BAD_REQUEST,
            "E-100005",
            "_root",
        );
    }
    // The ends are fine, and a null width is the same as none.
    let ends = with(
        good.clone(),
        json!({"name": "a".repeat(40), "address": "a".repeat(100), "paperWidth": null, "isDefault": null}),
    );
    created(&f.post(&list, &owner, &ends).await);
    let usb = with(printer(102, "Cable"), json!({"connection": "usb"}));
    assert_eq!(
        created(&f.post(&list, &owner, &usb).await)["connection"],
        "usb"
    );
    let network = with(printer(103, "Lan"), json!({"connection": "network"}));
    assert_eq!(
        created(&f.post(&list, &owner, &network).await)["connection"],
        "network"
    );
    assert_eq!(printer_count(&mut f, &device).await, 3);

    // A path that is not a UUID, and a device that does not exist.
    assert_error(
        &f.post("/api/devices/not-a-uuid/printers", &owner, &good)
            .await,
        StatusCode::BAD_REQUEST,
        "E-100008",
        "_root",
    );
    assert_error(
        &f.post(&printers_path(&id(900)), &owner, &printer(110, "Lost"))
            .await,
        StatusCode::NOT_FOUND,
        "E-170001",
        "_root",
    );
    assert_error(
        &f.get(&printers_path(&id(900)), &owner).await,
        StatusCode::NOT_FOUND,
        "E-170001",
        "_root",
    );
}

#[tokio::test]
async fn a_printer_is_changed_field_by_field_and_a_change_that_changes_nothing_is_not_audited() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 1, "Kedai 1").await;
    f.add_devices(1, &["A", "B"]).await;
    let device = f.device_id(1, "A").await;
    let other = f.device_id(1, "B").await;
    let tenant = f.tenant().await;
    let list = printers_path(&device);
    created(
        &f.post(
            &list,
            &owner,
            &with(printer(101, "Counter"), json!({"paperWidth": "mm80"})),
        )
        .await,
    );
    created(&f.post(&list, &owner, &printer(102, "Kitchen")).await);
    created(
        &f.post(&printers_path(&other), &owner, &printer(111, "Other"))
            .await,
    );
    let version = f.version(&tenant).await;
    let path = printer_path(&device, 102);

    // Each field changes alone, and the rest stay.
    let changed = ok(&f.patch(&path, &owner, &json!({"name": "Bar"})).await).clone();
    assert_eq!(
        (
            &changed["name"],
            &changed["connection"],
            &changed["paperWidth"]
        ),
        (&json!("Bar"), &json!("bluetooth"), &Value::Null)
    );
    assert_eq!(
        f.audit_values("device_printer.update").await,
        (
            Some(json!({"name": "Kitchen"})),
            Some(json!({"name": "Bar"}))
        )
    );
    assert_eq!(f.version(&tenant).await, version + 1);
    let changed = ok(&f
        .patch(
            &path,
            &owner,
            &json!({"connection": "network", "address": "192.168.1.50:9100"}),
        )
        .await)
    .clone();
    assert_eq!(
        (
            &changed["connection"],
            &changed["address"],
            &changed["name"]
        ),
        (
            &json!("network"),
            &json!("192.168.1.50:9100"),
            &json!("Bar")
        )
    );

    // A null width clears the override and an absent one leaves it.
    let width = |reply: Reply| ok(&reply)["paperWidth"].clone();
    assert_eq!(
        width(f.patch(&path, &owner, &json!({"paperWidth": "mm58"})).await),
        "mm58"
    );
    assert_eq!(
        width(f.patch(&path, &owner, &json!({"name": "Bar 2"})).await),
        "mm58"
    );
    assert_eq!(
        width(f.patch(&path, &owner, &json!({"paperWidth": null})).await),
        Value::Null
    );
    assert_eq!(
        f.audit_values("device_printer.update").await,
        (
            Some(json!({"paperWidth": "mm58"})),
            Some(json!({"paperWidth": null}))
        )
    );

    // A body that changes nothing, an empty body and the same values write no entry and stamp
    // nothing, and the time does not move.
    let entries = f.audit_entries("device_printer.update").await;
    let version = f.version(&tenant).await;
    let stored = ok(&f.get(&list, &owner).await).clone();
    for body in [
        json!({}),
        json!({"name": "Bar 2"}),
        json!({"paperWidth": null, "isDefault": false}),
        json!({"connection": "network", "address": "192.168.1.50:9100"}),
    ] {
        ok(&f.patch(&path, &owner, &body).await);
    }
    assert_eq!(f.audit_entries("device_printer.update").await, entries);
    assert_eq!(f.version(&tenant).await, version);
    assert_eq!(ok(&f.get(&list, &owner).await), &stored);

    // The default moves when a printer asks, each printer is audited, and one default remains.
    let moved = ok(&f.patch(&path, &owner, &json!({"isDefault": true})).await).clone();
    assert_eq!(moved["isDefault"], true);
    assert_eq!(default_names(&mut f, &device).await, "Bar 2");
    assert_eq!(f.audit_entries("device_printer.update").await, entries + 2);
    let record = |action: &'static str, entity: u32, field: bool| {
        format!(
            "select count(*) from audit_event where action = '{action}' and entity_id = '{}'
             and after = '{{\"isDefault\": {field}}}'::jsonb",
            id(entity)
        )
    };
    assert_eq!(
        f.scalar::<i64>(&record("device_printer.update", 101, false))
            .await,
        1
    );
    assert_eq!(
        f.scalar::<i64>(&record("device_printer.update", 102, true))
            .await,
        1
    );
    // The printer of the other device keeps its own default.
    assert_eq!(default_names(&mut f, &other).await, "Other");

    // False on a printer that is not the default changes nothing, and on the default it is refused.
    let entries = f.audit_entries("device_printer.update").await;
    ok(&f
        .patch(
            &printer_path(&device, 101),
            &owner,
            &json!({"isDefault": false}),
        )
        .await);
    assert_eq!(f.audit_entries("device_printer.update").await, entries);
    assert_error(
        &f.patch(&path, &owner, &json!({"isDefault": false})).await,
        StatusCode::BAD_REQUEST,
        "E-100005",
        "isDefault",
    );
    assert_eq!(default_names(&mut f, &device).await, "Bar 2");

    // A null in a field that cannot be null, and a value that breaks a rule, name the field.
    for (field, value) in [
        ("name", json!(null)),
        ("connection", json!(null)),
        ("address", json!(null)),
        ("isDefault", json!(null)),
        ("name", json!("")),
        ("address", json!("a".repeat(101))),
        ("connection", json!("serial")),
        ("paperWidth", json!("mm100")),
    ] {
        let reply = f.patch(&path, &owner, &json!({field: value})).await;
        let named = if matches!(field, "connection" | "paperWidth") && value != json!(null) {
            "_root"
        } else {
            field
        };
        assert_error(&reply, StatusCode::BAD_REQUEST, "E-100005", named);
    }

    // A printer that is not on this device is not found, whatever device it is on.
    for (device, number) in [
        (&device, 111),
        (&device, 999),
        (&other, 102),
        (&id(900), 102),
    ] {
        let code = if device == &id(900) {
            "E-170001"
        } else {
            "E-140011"
        };
        assert_error(
            &f.patch(&printer_path(device, number), &owner, &json!({"name": "X"}))
                .await,
            StatusCode::NOT_FOUND,
            code,
            "_root",
        );
    }
}

#[tokio::test]
async fn deleting_the_default_promotes_the_oldest_printer_left() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 1, "Kedai 1").await;
    f.add_devices(1, &["A"]).await;
    let device = f.device_id(1, "A").await;
    let tenant = f.tenant().await;
    let list = printers_path(&device);
    for (number, name) in [
        (101, "First"),
        (102, "Second"),
        (103, "Third"),
        (104, "Fourth"),
    ] {
        created(&f.post(&list, &owner, &printer(number, name)).await);
    }
    // The newest takes the default, so the oldest printer left is not the default.
    ok(&f
        .patch(
            &printer_path(&device, 104),
            &owner,
            &json!({"isDefault": true}),
        )
        .await);
    assert_eq!(default_names(&mut f, &device).await, "Fourth");

    // A printer that is not the default goes and the default stays.
    let version = f.version(&tenant).await;
    let reply = f.delete(&printer_path(&device, 102), &owner).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert_eq!(reply.body["result"], Value::Null);
    assert_eq!(default_names(&mut f, &device).await, "Fourth");
    assert_eq!(f.version(&tenant).await, version + 1);
    assert_eq!(f.audit_entries("device_printer.delete").await, 1);
    assert_eq!(
        f.audit_values("device_printer.delete").await,
        (
            Some(json!({
                "deviceId": device,
                "name": "Second",
                "connection": "bluetooth",
                "address": "66:22:AA:10:4B:66",
                "paperWidth": null,
                "isDefault": false,
            })),
            None
        )
    );

    // The default goes and the oldest of the rest, which is not the next one by id, takes over.
    let updates = f.audit_entries("device_printer.update").await;
    ok(&f.delete(&printer_path(&device, 104), &owner).await);
    assert_eq!(default_names(&mut f, &device).await, "First");
    assert_eq!(f.audit_entries("device_printer.update").await, updates + 1);
    assert_eq!(
        f.audit_values("device_printer.update").await,
        (
            Some(json!({"isDefault": false})),
            Some(json!({"isDefault": true}))
        )
    );

    ok(&f.delete(&printer_path(&device, 101), &owner).await);
    assert_eq!(default_names(&mut f, &device).await, "Third");
    ok(&f.delete(&printer_path(&device, 103), &owner).await);
    assert_eq!(printer_count(&mut f, &device).await, 0);
    assert_eq!(default_names(&mut f, &device).await, "");

    // A printer that is gone, or never was, is not found, and a new first one is the default.
    assert_error(
        &f.delete(&printer_path(&device, 103), &owner).await,
        StatusCode::NOT_FOUND,
        "E-140011",
        "_root",
    );
    created(&f.post(&list, &owner, &printer(105, "Again")).await);
    assert_eq!(default_names(&mut f, &device).await, "Again");
}

#[tokio::test]
async fn the_printer_operations_check_permission_scope_and_the_subscription() {
    let mut f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 1, "Kedai 1").await;
    f.add_outlet(&owner, 2, "Kedai 2").await;
    f.add_devices(1, &["A"]).await;
    f.add_devices(2, &["A"]).await;
    let near = f.device_id(1, "A").await;
    let far = f.device_id(2, "A").await;
    let manager = f
        .add_staff(MANAGER_EMAIL, "Manager", &[id(1).as_str()])
        .await;
    let cashier = f.add_staff(CASHIER_EMAIL, "Cashier", &[]).await;
    created(
        &f.post(&printers_path(&near), &owner, &printer(101, "Counter"))
            .await,
    );
    created(
        &f.post(&printers_path(&far), &owner, &printer(111, "Far"))
            .await,
    );

    // A cashier can do none of it, and the body and the path are not read first.
    let (list, one) = (printers_path(&near), printer_path(&near, 101));
    denied(&f.get(&list, &cashier).await);
    denied(&f.post(&list, &cashier, &printer(102, "Bar")).await);
    denied(&f.post(&list, &cashier, &json!({})).await);
    denied(
        &f.post("/api/devices/not-a-uuid/printers", &cashier, &json!({}))
            .await,
    );
    denied(&f.patch(&one, &cashier, &json!({"name": "X"})).await);
    denied(&f.patch(&one, &cashier, &json!({"name": ""})).await);
    denied(&f.delete(&one, &cashier).await);

    // A user of one outlet works on the devices of that outlet, and the other is not found.
    assert_eq!(
        column(ok(&f.get(&list, &manager).await), "name"),
        ["Counter"]
    );
    created(&f.post(&list, &manager, &printer(102, "Bar")).await);
    ok(&f.patch(&one, &manager, &json!({"name": "Front"})).await);
    ok(&f.delete(&printer_path(&near, 102), &manager).await);
    let (list, one) = (printers_path(&far), printer_path(&far, 111));
    for reply in [
        f.get(&list, &manager).await,
        f.post(&list, &manager, &printer(103, "Bar")).await,
        f.patch(&one, &manager, &json!({"name": "X"})).await,
        f.delete(&one, &manager).await,
    ] {
        assert_error(&reply, StatusCode::NOT_FOUND, "E-170001", "_root");
    }
    // The staff member is the actor of the entries.
    let actor: String = f
        .scalar(
            "select coalesce(actor_device_id::text, 'none') from audit_event
             where action = 'device_printer.create' order by id desc limit 1",
        )
        .await;
    assert_eq!(actor, "none");

    // A tenant in `read_only` reads and writes nothing.
    f.run("update subscription set trial_ends_at = now() - interval '8 days'")
        .await;
    let audit = f.count("audit_event").await;
    let (list, one) = (printers_path(&near), printer_path(&near, 101));
    assert_eq!(ok(&f.get(&list, &owner).await).as_array().unwrap().len(), 1);
    for reply in [
        f.post(&list, &owner, &printer(103, "Bar")).await,
        f.patch(&one, &owner, &json!({"name": "X"})).await,
        f.patch(&one, &owner, &json!({})).await,
        f.delete(&one, &owner).await,
    ] {
        assert_error(&reply, StatusCode::FORBIDDEN, "E-100010", "_root");
    }
    assert_eq!(f.count("audit_event").await, audit);
}

#[tokio::test]
async fn a_device_manages_its_own_printers_and_nobody_elses() {
    let mut s = shop().await;
    let owner = &s.owner;
    let (own, mate, far) = (
        s.first.device.device.clone(),
        s.other.device.device.clone(),
        s.second.device.device.clone(),
    );
    let (f, first) = (&s.f, &s.first);

    // The device makes, reads, changes and deletes its own printers with its token alone.
    let made = as_till(
        f,
        first,
        Method::POST,
        &printers_path(&own),
        Some(&printer(101, "Counter")),
    )
    .await;
    assert_eq!(created(&made)["isDefault"], true);
    let made = as_till(
        f,
        first,
        Method::POST,
        &printers_path(&own),
        Some(&printer(102, "Kitchen")),
    )
    .await;
    created(&made);
    let listed = as_till(f, first, Method::GET, &printers_path(&own), None).await;
    assert_eq!(column(ok(&listed), "name"), ["Counter", "Kitchen"]);
    let patched = as_till(
        f,
        first,
        Method::PATCH,
        &printer_path(&own, 102),
        Some(&json!({"name": "Bar", "isDefault": true})),
    )
    .await;
    assert_eq!(ok(&patched)["isDefault"], true);
    let repeat = as_till(
        f,
        first,
        Method::POST,
        &printers_path(&own),
        Some(&printer(101, "Counter")),
    )
    .await;
    assert_eq!(ok(&repeat)["id"], id(101));
    let deleted = as_till(f, first, Method::DELETE, &printer_path(&own, 101), None).await;
    assert_eq!(ok(&deleted).clone(), Value::Null);

    // The device is the actor of each entry, and no staff member is.
    let actors: String =
        s.f.scalar(
            "select string_agg(distinct coalesce(actor_device_id::text, 'none') || '/' ||
                     coalesce(actor_staff_id::text, 'none'), ',')
             from audit_event where action like 'device_printer.%'",
        )
        .await;
    assert_eq!(actors, format!("{own}/none"));
    let f = &s.f;

    // A device that names another device, one of its own outlet or of another, is not found, the
    // same as for a device that does not exist.
    for other in [&mate, &far, &id(900)] {
        for reply in [
            as_till(f, first, Method::GET, &printers_path(other), None).await,
            as_till(
                f,
                first,
                Method::POST,
                &printers_path(other),
                Some(&printer(103, "Bar")),
            )
            .await,
            as_till(
                f,
                first,
                Method::PATCH,
                &printer_path(other, 102),
                Some(&json!({"name": "X"})),
            )
            .await,
            as_till(f, first, Method::DELETE, &printer_path(other, 102), None).await,
        ] {
            assert_error(&reply, StatusCode::NOT_FOUND, "E-170001", "_root");
        }
    }
    // The other tills keep what they have, and a printer of another device is not found on this one.
    let made = as_till(
        f,
        &s.other,
        Method::POST,
        &printers_path(&mate),
        Some(&printer(111, "Mate")),
    )
    .await;
    created(&made);
    for reply in [
        as_till(
            f,
            first,
            Method::PATCH,
            &printer_path(&own, 111),
            Some(&json!({"name": "X"})),
        )
        .await,
        as_till(f, first, Method::DELETE, &printer_path(&own, 111), None).await,
    ] {
        assert_error(&reply, StatusCode::NOT_FOUND, "E-140011", "_root");
    }
    assert_eq!(printer_count(&mut s.f, &mate).await, 1);

    // A user sees all of it.
    let all = s.f.get(&printers_path(&own), owner).await;
    assert_eq!(column(ok(&all), "name"), ["Bar"]);
}

#[tokio::test]
async fn the_printer_routes_take_a_session_or_a_device_and_nothing_else() {
    let s = shop().await;
    let (f, owner) = (&s.f, &s.owner);
    let device = s.first.device.device.clone();
    let list = printers_path(&device);
    let body = printer(101, "Counter");

    // No credential at all.
    for method in [Method::GET, Method::POST, Method::PATCH, Method::DELETE] {
        let path = if method == Method::GET || method == Method::POST {
            list.clone()
        } else {
            printer_path(&device, 101)
        };
        assert_not_signed_in(&send(&f.app, request(method, &path, None, None)).await);
    }
    // A cookie with the wrong CSRF token is refused as it is for any user, and does not fall
    // through to the device lookup.
    let reply = send(
        &f.app,
        request(Method::POST, &list, Some(&owner.cookie), Some("wrong")),
    )
    .await;
    assert_error(&reply, StatusCode::FORBIDDEN, "E-110007", "_root");
    let reply = send(
        &f.app,
        request(Method::POST, &list, Some(&owner.cookie), None),
    )
    .await;
    assert_error(&reply, StatusCode::FORBIDDEN, "E-110007", "_root");

    // A cookie that no session holds, and a cookie together with a device token.
    let reply = send(
        &f.app,
        request(
            Method::GET,
            &list,
            Some("__Host-lumio_session=unknown"),
            None,
        ),
    )
    .await;
    assert_not_signed_in(&reply);
    let both = Request::builder()
        .method(Method::GET)
        .uri(&list)
        .header(header::COOKIE, &owner.cookie)
        .header(header::AUTHORIZATION, format!("Bearer {}", s.first.access))
        .body(Body::empty())
        .unwrap();
    assert_not_signed_in(&send(&f.app, both).await);

    // The owner-app token is no user here and no device: the owner app is read-only.
    let reply = post_json(
        &f.app,
        APP_SIGN_IN,
        json!({"email": EMAIL, "password": PASSWORD}),
    )
    .await;
    let app_token = ok(&reply)["accessToken"].as_str().unwrap().to_owned();
    assert_not_signed_in(&send(&f.app, bearer(Method::GET, &list, &app_token)).await);
    // A token that is made up, and a refresh token, are not a device either.
    assert_not_signed_in(&send(&f.app, bearer(Method::GET, &list, &"0".repeat(64))).await);
    assert_not_signed_in(&send(&f.app, bearer(Method::GET, &list, &s.first.device.refresh)).await);

    // The token of the device, and of a signed-in user, are each enough.
    created(&as_till(f, &s.first, Method::POST, &list, Some(&body)).await);
    assert_eq!(ok(&f.get(&list, owner).await).as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn a_revoked_device_is_refused_a_locked_one_is_not_and_a_read_only_tenant_stops_the_writes() {
    let mut s = shop().await;
    let owner = &s.owner;
    let device = s.first.device.device.clone();
    let list = printers_path(&device);
    let (f, first) = (&s.f, &s.first);
    created(
        &as_till(
            f,
            first,
            Method::POST,
            &list,
            Some(&printer(101, "Counter")),
        )
        .await,
    );

    // A locked device reads and writes, and the call is not a contact that unlocks it.
    s.f.run(&format!(
        "update device set last_contact_at = now() - interval '8 days' where id = '{device}'"
    ))
    .await;
    let contact = s.f.last_contact(&device).await;
    let f = &s.f;
    created(
        &as_till(
            f,
            first,
            Method::POST,
            &list,
            Some(&printer(102, "Kitchen")),
        )
        .await,
    );
    ok(&as_till(f, first, Method::GET, &list, None).await);
    ok(&as_till(
        f,
        first,
        Method::PATCH,
        &printer_path(&device, 102),
        Some(&json!({"name": "Bar"})),
    )
    .await);
    assert_eq!(s.f.last_contact(&device).await, contact);

    // A tenant in `read_only` lets the device read and refuses every write.
    s.f.run("update subscription set trial_ends_at = now() - interval '8 days'")
        .await;
    let audit = s.f.count("audit_event").await;
    let f = &s.f;
    ok(&as_till(f, first, Method::GET, &list, None).await);
    for reply in [
        as_till(f, first, Method::POST, &list, Some(&printer(103, "Lan"))).await,
        as_till(
            f,
            first,
            Method::PATCH,
            &printer_path(&device, 101),
            Some(&json!({"name": "X"})),
        )
        .await,
        as_till(f, first, Method::DELETE, &printer_path(&device, 101), None).await,
    ] {
        assert_error(&reply, StatusCode::FORBIDDEN, "E-100010", "_root");
    }
    assert_eq!(s.f.count("audit_event").await, audit);
    s.f.run("update subscription set trial_ends_at = now() + interval '8 days'")
        .await;

    // A revoked device is refused on every printer route, whatever it asks.
    let f = &s.f;
    ok(&f.post(&revoke_path(&device), owner, &json!({})).await);
    for reply in [
        as_till(f, first, Method::GET, &list, None).await,
        as_till(f, first, Method::POST, &list, Some(&printer(103, "Lan"))).await,
        as_till(
            f,
            first,
            Method::PATCH,
            &printer_path(&device, 101),
            Some(&json!({"name": "X"})),
        )
        .await,
        as_till(f, first, Method::DELETE, &printer_path(&device, 101), None).await,
    ] {
        assert_error(&reply, StatusCode::FORBIDDEN, "E-170005", "_root");
    }
    assert_eq!(printer_count(&mut s.f, &device).await, 2);
    // A user can still read what a revoked device holds.
    assert_eq!(
        ok(&s.f.get(&list, owner).await).as_array().unwrap().len(),
        2
    );
}

#[tokio::test]
async fn the_pull_holds_the_printers_of_the_pulling_device_only() {
    let mut s = shop().await;
    let owner = &s.owner;
    let (mine, mate, far) = (
        s.first.device.device.clone(),
        s.other.device.device.clone(),
        s.second.device.device.clone(),
    );
    let f = &s.f;

    // Printers of three devices: two in outlet 1, one in outlet 2.
    created(
        &as_till(
            f,
            &s.first,
            Method::POST,
            &printers_path(&mine),
            Some(&printer(101, "Counter")),
        )
        .await,
    );
    created(
        &as_till(
            f,
            &s.first,
            Method::POST,
            &printers_path(&mine),
            Some(&with(
                printer(102, "Kitchen"),
                json!({"paperWidth": "mm80"}),
            )),
        )
        .await,
    );
    created(
        &f.post(&printers_path(&mate), owner, &printer(111, "Mate"))
            .await,
    );
    created(
        &as_till(
            f,
            &s.second,
            Method::POST,
            &printers_path(&far),
            Some(&printer(121, "Far")),
        )
        .await,
    );

    let names = |body: &Value| -> Vec<String> {
        column(&body["printers"], "name")
            .into_iter()
            .map(str::to_owned)
            .collect()
    };
    let body = outlet_body(f, &s.first).await;
    assert_eq!(names(&body), ["Counter", "Kitchen"]);
    assert_eq!(body["printers"][0]["deviceId"], mine);
    assert_eq!(body["printers"][0]["isDefault"], true);
    assert_eq!(body["printers"][0]["paperWidth"], Value::Null);
    assert_eq!(body["printers"][1]["paperWidth"], "mm80");
    assert_eq!(names(&outlet_body(f, &s.other).await), ["Mate"]);
    assert_eq!(names(&outlet_body(f, &s.second).await), ["Far"]);

    // A write of one device reaches the other tills of its outlet as the outlet again, with the
    // printers they hold, and the till of another outlet hears nothing.
    let mine_cursor = first_cursor(f, &s.first).await;
    let mate_cursor = first_cursor(f, &s.other).await;
    let far_cursor = first_cursor(f, &s.second).await;
    ok(&as_till(
        f,
        &s.first,
        Method::PATCH,
        &printer_path(&mine, 102),
        Some(&json!({"name": "Bar"})),
    )
    .await);
    let (changes, mine_cursor) = outlet_changes(f, &s.first, &mine_cursor).await;
    assert_eq!(names(&changes[0]["outlet"]), ["Counter", "Bar"]);
    let (changes, mate_cursor) = outlet_changes(f, &s.other, &mate_cursor).await;
    assert_eq!(changes.len(), 1);
    assert_eq!(names(&changes[0]["outlet"]), ["Mate"]);
    let (changes, far_cursor) = outlet_changes(f, &s.second, &far_cursor).await;
    assert!(changes.is_empty());

    // A write that changes nothing, a repeat, and a refused write reach nobody.
    ok(&as_till(
        f,
        &s.first,
        Method::PATCH,
        &printer_path(&mine, 102),
        Some(&json!({"name": "Bar"})),
    )
    .await);
    ok(&as_till(
        f,
        &s.first,
        Method::POST,
        &printers_path(&mine),
        Some(&printer(101, "Counter")),
    )
    .await);
    as_till(f, &s.first, Method::DELETE, &printer_path(&mine, 111), None).await;
    for (till, cursor) in [
        (&s.first, &mine_cursor),
        (&s.other, &mate_cursor),
        (&s.second, &far_cursor),
    ] {
        assert!(outlet_changes(f, till, cursor).await.0.is_empty());
    }

    // A delete and a create are heard the same way, and a device with none gets an empty list.
    ok(&as_till(f, &s.other, Method::DELETE, &printer_path(&mate, 111), None).await);
    let (changes, _) = outlet_changes(f, &s.first, &mine_cursor).await;
    assert_eq!(names(&changes[0]["outlet"]), ["Counter", "Bar"]);
    assert_eq!(outlet_body(f, &s.other).await["printers"], json!([]));
    assert_eq!(printer_count(&mut s.f, &mate).await, 0);
}

#[tokio::test]
async fn a_device_that_is_enrolled_again_carries_its_printers_to_the_new_outlet() {
    let mut s = shop().await;
    let owner = &s.owner;
    let device = s.first.device.device.clone();
    let list = printers_path(&device);
    let f = &s.f;
    created(
        &as_till(
            f,
            &s.first,
            Method::POST,
            &list,
            Some(&printer(101, "Counter")),
        )
        .await,
    );
    let tenant = s.f.tenant().await;

    // Enrolled again into outlet 2: the old token is gone, and the new one writes for outlet 2.
    let f = &s.f;
    let moved = f.till_of(owner, 2, &KEY_A, Some(&device)).await;
    assert_error(
        &as_till(f, &s.first, Method::GET, &list, None).await,
        StatusCode::UNAUTHORIZED,
        "E-110006",
        "_root",
    );
    let cursor = first_cursor(f, &s.second).await;
    let version = s.f.version(&tenant).await;
    let f = &s.f;
    created(
        &as_till(
            f,
            &moved,
            Method::POST,
            &list,
            Some(&printer(102, "Kitchen")),
        )
        .await,
    );
    assert_eq!(s.f.version(&tenant).await, version + 1);
    let stamped: String =
        s.f.scalar(&format!(
            "select scope_outlet_id::text from sync_change
             where entity = 'outlet' and version = {}",
            version + 1
        ))
        .await;
    assert_eq!(stamped, id(2));
    let f = &s.f;
    let (changes, _) = outlet_changes(f, &s.second, &cursor).await;
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0]["id"], id(2));

    // The printers follow the device, and the outlet it left does not have them.
    let body = outlet_body(f, &moved).await;
    assert_eq!(column(&body["printers"], "name"), ["Counter", "Kitchen"]);
    assert_eq!(outlet_body(f, &s.other).await["printers"], json!([]));

    // A write waits for the lock of the device row, so one that starts while another holds it is
    // answered after it and is not lost.
    let mut held =
        s.f.hold(&format!(
            "select 1 from device where id = '{device}' for no key update"
        ))
        .await;
    let f = &s.f;
    let path = printer_path(&device, 102);
    let rename = json!({"name": "Bar"});
    let write = as_till(f, &moved, Method::PATCH, &path, Some(&rename));
    let (reply, ()) = tokio::join!(write, commit_later(&mut held));
    assert_eq!(ok(&reply)["name"], "Bar");
}
