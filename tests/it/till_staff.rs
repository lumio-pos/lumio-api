// A cashier device that acts for the staff member who is signed in on it
// (`docs/contract/devices.md`, "The signed person"): what the signature is bound to, what the
// person may do and where, and the stock operations that take it. Also the stock levels that a till
// reads for itself. The operations of the catalogue are in `till_catalogue.rs`.

use std::convert::Infallible;

use axum::{
    body::Body,
    http::{Method, Request, StatusCode, header},
};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;

use crate::{
    api::{fill_path_parameters, operations},
    common::{
        EMAIL, Reply, SignedIn, assert_error, assert_not_signed_in, denied,
        device::{KEY_A, KEY_B, Till, refresh_proof, staff_claims, staff_proof},
        fixture::{Fixture, ITEMS, column, created, id, item, ok},
        out_of_scope, run, send,
        sync::till_shop,
    },
};

const MANAGER_EMAIL: &str = "dewi@warungsiti.example";
const PIN: &str = "482916";
const SUGAR: u32 = 101;
const CASHIER: u32 = 41;
const ALERTS: &str = "/stock-alerts";

fn levels(outlet: u32) -> String {
    format!("/outlets/{}/stock-levels", id(outlet))
}

fn level(outlet: u32) -> String {
    format!("{}/{}", levels(outlet), id(SUGAR))
}

// An operation that a till calls for its staff member, with the action of its audit entry.
pub struct Call {
    pub method: Method,
    pub path: String,
    pub body: Option<Value>,
    pub action: Option<&'static str>,
}

// Those of the stock, in the outlet. The ids of the writes start at `first`.
fn calls(outlet: u32, first: u32) -> Vec<Call> {
    let post = |name: &str, body: Value, action| Call {
        method: Method::POST,
        path: format!("/outlets/{}/{name}", id(outlet)),
        body: Some(body),
        action: Some(action),
    };
    vec![
        post(
            "stock-receipts",
            json!({
                "id": id(first),
                "lines": [{"itemId": id(SUGAR), "quantity": "10", "unitCostAmount": "1000"}],
            }),
            "stock_receipt.create",
        ),
        post(
            "stock-adjustments",
            json!({
                "id": id(first + 1), "itemId": id(SUGAR), "quantityDelta": "2",
                "reason": "correction",
            }),
            "stock_adjustment.create",
        ),
        post(
            "waste-entries",
            json!({
                "id": id(first + 2), "itemId": id(SUGAR), "quantity": "1", "reason": "expired",
            }),
            "waste_entry.create",
        ),
        post(
            "stock-counts",
            json!({
                "id": id(first + 3),
                "lines": [{"itemId": id(SUGAR), "countedQuantity": "8"}],
            }),
            "stock_count.create",
        ),
        Call {
            method: Method::PUT,
            path: format!("{}/low-stock-threshold", level(outlet)),
            body: Some(json!({"lowStockThreshold": first.to_string()})),
            action: Some("stock_level.update"),
        },
        Call {
            method: Method::GET,
            path: ALERTS.to_owned(),
            body: None,
            action: None,
        },
    ]
}

pub struct Shop {
    pub f: Fixture,
    pub owner: SignedIn,
    // Enrolled in the first outlet with the key `KEY_A`.
    pub till: Till,
    // Of the first outlet, with a PIN. The Cashier template records stock and sees no cost.
    cashier: String,
}

pub async fn shop() -> Shop {
    let (f, owner, till, _) = till_shop(&["Kedai 1", "Kedai 2"]).await;
    let mut sugar = item(SUGAR, "Sugar");
    sugar["isStocked"] = json!(true);
    created(&f.post(ITEMS, &owner, &sugar).await);
    let mut s = Shop {
        f,
        owner,
        till,
        cashier: id(CASHIER),
    };
    s.profile(CASHIER, "Cashier", &[1]).await;
    s
}

impl Shop {
    // A profile with a PIN that works in the outlets named, or in all of them.
    pub async fn profile(&mut self, number: u32, role: &str, outlets: &[u32]) -> String {
        let role = self.f.role_id(role).await;
        self.f
            .create_profile(&self.owner, number, &role, outlets)
            .await;
        self.set_pin(&id(number)).await;
        id(number)
    }

    async fn set_pin(&self, staff: &str) {
        let path = format!("/staff/{staff}/pin");
        ok(&self.f.put(&path, &self.owner, &json!({"pin": PIN})).await);
    }

    pub async fn by_till(&self, call: &Call, proof: Option<&str>) -> Reply {
        self.f
            .call_with_token(
                call.method.clone(),
                &call.path,
                &self.till.access,
                proof,
                call.body.as_ref(),
            )
            .await
    }

    // A write whose body arrives when `change` is done. `change` starts when the API has checked who
    // calls and waits for the body.
    pub async fn by_till_during(
        &self,
        call: &Call,
        proof: &str,
        change: impl Future<Output = ()>,
    ) -> Reply {
        let (pieces, body) = mpsc::channel(1);
        let request = Request::builder()
            .method(call.method.clone())
            .uri(&call.path)
            .header(
                header::AUTHORIZATION,
                format!("Bearer {}", self.till.access),
            )
            .header("x-lumio-staff", proof)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from_stream(ReceiverStream::new(body)))
            .unwrap();
        let text = call.body.as_ref().unwrap().to_string();
        let arrive = async move {
            // The channel holds one piece, so there is room for the second when the API has read
            // the first.
            for _ in 0..2 {
                pieces
                    .send(Ok::<_, Infallible>(" ".to_owned()))
                    .await
                    .unwrap();
            }
            change.await;
            pieces.send(Ok(text)).await.unwrap();
        };
        let (reply, ()) = tokio::join!(send(&self.f.app, request), arrive);
        reply
    }

    async fn wrote_nothing(&mut self) {
        for table in [
            "stock_receipt",
            "stock_movement",
            "stock_count",
            "stock_level",
        ] {
            assert_eq!(self.f.count(table).await, 0, "{table}");
        }
        for action in calls(1, 500).iter().filter_map(|call| call.action) {
            assert_eq!(self.f.audit_entries(action).await, 0, "{action}");
        }
    }

    pub async fn read_by_till(&self, path: &str, proof: Option<&str>) -> Reply {
        let access = &self.till.access;
        self.f
            .call_with_token(Method::GET, path, access, proof, None)
            .await
    }

    // The staff member and the device of the latest entry of the action.
    pub async fn actors(&self, action: &str) -> (Value, Value) {
        let path = format!("/audit-events?limit=1&action={action}");
        let log = self.f.get(&path, &self.owner).await;
        let entry = &ok(&log)[0];
        (
            entry["actorStaffId"].clone(),
            entry["actorDeviceId"].clone(),
        )
    }
}

pub fn done(reply: &Reply) -> bool {
    matches!(reply.status, StatusCode::OK | StatusCode::CREATED)
}

// Whether a cost field of the answer holds a cost. Every answer that is asked has one.
fn shows_costs(reply: &Reply) -> bool {
    let text = reply.body.to_string();
    let shown = text.contains("CostAmount\":\"");
    assert_ne!(shown, text.contains("CostAmount\":null"), "{text}");
    shown
}

fn not_on_this_till(reply: &Reply) {
    assert_error(reply, StatusCode::FORBIDDEN, "E-160007", "_root");
}

fn revoked(reply: &Reply) {
    assert_error(reply, StatusCode::FORBIDDEN, "E-170005", "_root");
}

// ---- What a person does on a till ------------------------------------------------------------

#[tokio::test]
async fn a_person_on_a_till_records_stock_and_every_record_names_the_person_and_the_till() {
    let mut s = shop().await;
    let manager = s.profile(42, "Manager", &[1]).await;
    let device = json!(s.till.device.device);

    // The costs follow the role of the person.
    for (staff, first, sees_costs) in [(s.cashier.clone(), 500, false), (manager, 600, true)] {
        let proof = s.till.acts_for(&staff, &KEY_A);
        for call in calls(1, first) {
            let reply = s.by_till(&call, Some(&proof)).await;
            assert!(done(&reply), "{} {}", call.path, reply.body);
            let Some(action) = call.action else {
                assert_eq!(column(ok(&reply), "itemName"), ["Sugar"]);
                continue;
            };
            assert_eq!(shows_costs(&reply), sees_costs, "{}", reply.body);
            assert_eq!(
                s.actors(action).await,
                (json!(staff), device.clone()),
                "{action}"
            );
        }

        // Goods in, the adjustment, the waste and the difference of the count.
        let count = format!("/outlets/{}/stock-counts/{}", id(1), id(first + 3));
        assert_eq!(ok(&s.f.get(&count, &s.owner).await)["countedBy"], staff);
        let ledger = format!("/outlets/{}/stock-movements?limit=4", id(1));
        let rows = s.f.get(&ledger, &s.owner).await;
        assert_eq!(column(ok(&rows), "staffId"), [staff.as_str(); 4]);
    }

    // A repeat answers with what is stored.
    let proof = s.till.acts_for(&s.cashier, &KEY_A);
    let receipt = &calls(1, 500)[0];
    ok(&s.by_till(receipt, Some(&proof)).await);
}

#[tokio::test]
async fn a_person_acts_only_in_the_outlet_of_the_till_whatever_the_profile_says() {
    let s = shop().await;
    // The Owner works in all outlets.
    let owner = s.owner.result["staffId"].as_str().unwrap().to_owned();
    s.set_pin(&owner).await;
    let proof = s.till.acts_for(&owner, &KEY_A);
    for outlet in [1, 2] {
        for call in &calls(outlet, outlet * 100)[..5] {
            let reply =
                s.f.call(
                    call.method.clone(),
                    &call.path,
                    &s.owner,
                    call.body.as_ref(),
                )
                .await;
            assert!(done(&reply), "{}", reply.body);
        }
    }

    for call in &calls(2, 700)[..5] {
        out_of_scope(&s.by_till(call, Some(&proof)).await);
    }
    for call in calls(1, 700) {
        let reply = s.by_till(&call, Some(&proof)).await;
        assert!(done(&reply), "{}", reply.body);
    }

    // Both outlets have an alert, and the till shows its own.
    let all = s.f.get(ALERTS, &s.owner).await;
    assert_eq!(column(ok(&all), "outletId"), [id(1), id(2)]);
    let own = s.read_by_till(ALERTS, Some(&proof)).await;
    assert_eq!(column(ok(&own), "outletId"), [id(1)]);
    let named = |outlet| format!("{ALERTS}?outletId={}", id(outlet));
    ok(&s.read_by_till(&named(1), Some(&proof)).await);
    out_of_scope(&s.read_by_till(&named(2), Some(&proof)).await);
}

#[tokio::test]
async fn the_state_of_the_tenant_and_of_the_till_counts_as_for_everyone() {
    let mut s = shop().await;
    let proof = s.till.acts_for(&s.cashier, &KEY_A);
    let calls = calls(1, 500);

    // The till that counts holds operations itself, so the count can be off by them.
    ok(&s.f.push(&s.till, &[], 3).await);
    let count = s.by_till(&calls[3], Some(&proof)).await;
    assert_eq!(created(&count)["pendingDeviceCount"], 1);

    s.f.run("update subscription set trial_ends_at = now() - interval '8 days'")
        .await;
    for call in &calls {
        let reply = s.by_till(call, Some(&proof)).await;
        if call.body.is_some() {
            assert_error(&reply, StatusCode::FORBIDDEN, "E-100010", "_root");
        } else {
            ok(&reply);
        }
    }
    ok(&s.read_by_till(&levels(1), None).await);
}

// ---- What the signature is bound to ----------------------------------------------------------

#[tokio::test]
async fn a_header_that_is_not_of_this_till_and_this_token_opens_nothing() {
    let s = shop().await;
    let (device, access) = (&s.till.device.device, &s.till.access);
    let second = s.f.till(&s.owner, 1, &KEY_B).await;
    let claims = staff_claims(device, &s.cashier, access);
    let with = |member: &str, value: Value| {
        let mut claims = claims.clone();
        claims[member] = value;
        Some(staff_proof(&KEY_A, &claims))
    };
    let mut without_time = claims.clone();
    without_time.as_object_mut().unwrap().remove("iat");
    let right = staff_proof(&KEY_A, &claims);
    let (unsigned, _) = right.rsplit_once('.').unwrap();

    let refused = [
        ("no header", None),
        ("a staff id alone", Some(s.cashier.clone())),
        ("no signature", Some(format!("{unsigned}."))),
        ("another key", Some(staff_proof(&KEY_B, &claims))),
        ("another till", Some(second.acts_for(&s.cashier, &KEY_B))),
        (
            "another device",
            with("deviceId", json!(second.device.device)),
        ),
        (
            "another access token",
            Some(staff_proof(
                &KEY_A,
                &staff_claims(device, &s.cashier, &second.access),
            )),
        ),
        ("the access token itself", with("tokenHash", json!(access))),
        ("a fifth member", with("role", json!("Owner"))),
        ("three members", Some(staff_proof(&KEY_A, &without_time))),
        (
            "the proof of a refresh",
            Some(refresh_proof(&KEY_A, device, &s.till.device.refresh_id)),
        ),
    ];
    for call in calls(1, 500) {
        for (what, proof) in &refused {
            let reply = s.by_till(&call, proof.as_deref()).await;
            assert_eq!(
                reply.body["errors"][0]["code"], "E-110006",
                "{} with {what}: {}",
                call.path, reply.body
            );
            assert_not_signed_in(&reply);
        }
    }
    ok(&s.read_by_till(ALERTS, Some(&right)).await);
    assert_eq!(
        s.actors("stock_receipt.create").await,
        (Value::Null, Value::Null)
    );
}

#[tokio::test]
async fn a_signature_ends_with_its_access_token() {
    let mut s = shop().await;
    let old = s.till.acts_for(&s.cashier, &KEY_A);
    ok(&s.read_by_till(ALERTS, Some(&old)).await);

    let pair = ok(&s.f.refresh_with(&KEY_A, &s.till.device).await).clone();
    // The refresh ended the old token, and with it the pair that somebody may have copied.
    assert_not_signed_in(&s.read_by_till(ALERTS, Some(&old)).await);
    s.till.access = pair["accessToken"].as_str().unwrap().to_owned();
    assert_not_signed_in(&s.read_by_till(ALERTS, Some(&old)).await);
    let new = s.till.acts_for(&s.cashier, &KEY_A);
    ok(&s.read_by_till(ALERTS, Some(&new)).await);

    // A new enrolment has a new key, so the old one signs for nobody.
    let device = s.till.device.device.clone();
    s.till = s.f.till_of(&s.owner, 1, &KEY_B, Some(&device)).await;
    let by_old_key = s.till.acts_for(&s.cashier, &KEY_A);
    assert_not_signed_in(&s.read_by_till(ALERTS, Some(&by_old_key)).await);
    let by_new_key = s.till.acts_for(&s.cashier, &KEY_B);
    ok(&s.read_by_till(ALERTS, Some(&by_new_key)).await);
}

// ---- Who the person is -----------------------------------------------------------------------

#[tokio::test]
async fn the_profile_is_read_again_on_every_call() {
    let mut s = shop().await;
    // One proof for the whole test: only the profile changes.
    let proof = s.till.acts_for(&s.cashier, &KEY_A);
    let cashier = s.cashier.clone();
    ok(&s.read_by_till(ALERTS, Some(&proof)).await);

    for (change, undo, code) in [
        (
            "deactivated_at = now()",
            "deactivated_at = null",
            "E-160007",
        ),
        (
            "lock_state = 'hard', locked_at = now()",
            "lock_state = 'none', locked_at = null",
            "E-160006",
        ),
        (
            "pin_locked_until = now() + interval '1 minute'",
            "pin_locked_until = null",
            "E-160006",
        ),
    ] {
        s.f.run(&format!("update staff set {change} where id = '{cashier}'"))
            .await;
        for call in calls(1, 500) {
            let reply = s.by_till(&call, Some(&proof)).await;
            assert_error(&reply, StatusCode::FORBIDDEN, code, "_root");
        }
        s.f.run(&format!("update staff set {undo} where id = '{cashier}'"))
            .await;
        ok(&s.read_by_till(ALERTS, Some(&proof)).await);
    }

    s.f.run("update role set permissions = '{sales.sell}' where name = 'Cashier'")
        .await;
    for call in calls(1, 500) {
        denied(&s.by_till(&call, Some(&proof)).await);
    }
    s.f.run("update role set permissions = '{stock.view}' where name = 'Cashier'")
        .await;
    ok(&s.read_by_till(ALERTS, Some(&proof)).await);

    let path = format!("/staff/{cashier}");
    let moved = json!({"outletIds": [id(2)]});
    ok(&s.f.patch(&path, &s.owner, &moved).await);
    not_on_this_till(&s.read_by_till(ALERTS, Some(&proof)).await);
    assert_eq!(s.f.audit_entries("stock_receipt.create").await, 0);
}

#[tokio::test]
async fn a_till_is_not_told_why_a_person_cannot_act_on_it() {
    let mut s = shop().await;
    let far = s.profile(42, "Manager", &[2]).await;
    let far_and_locked = s.profile(43, "Manager", &[2]).await;
    s.f.run(&format!(
        "update staff set lock_state = 'hard', locked_at = now() where id = '{far_and_locked}'"
    ))
    .await;
    let role = s.f.role_id("Manager").await;
    s.f.create_profile(&s.owner, 44, &role, &[1]).await;

    let mut answers = Vec::new();
    for staff in [far, far_and_locked, id(44), id(99)] {
        let proof = s.till.acts_for(&staff, &KEY_A);
        let reply = s.read_by_till(ALERTS, Some(&proof)).await;
        not_on_this_till(&reply);
        answers.push(reply.body);
    }
    assert!(answers.iter().all(|answer| *answer == answers[0]));
}

#[tokio::test]
async fn a_revoked_till_acts_for_nobody_and_reads_no_level() {
    let s = shop().await;
    let proof = s.till.acts_for(&s.cashier, &KEY_A);
    ok(&s.f.revoke(&s.till.device.device, &s.owner).await);
    for call in calls(1, 500) {
        revoked(&s.by_till(&call, Some(&proof)).await);
        revoked(&s.by_till(&call, None).await);
    }
    revoked(&s.read_by_till(&levels(1), None).await);
    revoked(&s.read_by_till(&level(1), None).await);
}

// ---- What changes while a request runs -------------------------------------------------------

#[tokio::test]
async fn a_till_that_is_revoked_or_enrolled_elsewhere_while_a_body_arrives_writes_nothing() {
    let mut s = shop().await;
    for call in &calls(1, 500)[..5] {
        let device = s.till.device.device.clone();
        let proof = s.till.acts_for(&s.cashier, &KEY_A);
        let moved = async {
            s.f.till_of(&s.owner, 2, &KEY_A, Some(&device)).await;
        };
        assert_not_signed_in(&s.by_till_during(call, &proof, moved).await);

        s.till = s.f.till_of(&s.owner, 1, &KEY_A, Some(&device)).await;
        let proof = s.till.acts_for(&s.cashier, &KEY_A);
        let revoke = async {
            ok(&s.f.revoke(&device, &s.owner).await);
        };
        revoked(&s.by_till_during(call, &proof, revoke).await);
        s.till = s.f.till(&s.owner, 1, &KEY_A).await;
    }
    s.wrote_nothing().await;
}

#[tokio::test]
async fn a_person_who_may_no_longer_act_when_the_body_is_there_writes_nothing() {
    let mut s = shop().await;
    let proof = s.till.acts_for(&s.cashier, &KEY_A);
    let mut other = s.f.db.connect("postgres").await;
    let staff = |set: &str| format!("update staff set {set} where id = '{}'", s.cashier);
    let works_in = |outlet| {
        let (cashier, outlet) = (&s.cashier, id(outlet));
        format!("update staff_outlet set outlet_id = '{outlet}' where staff_id = '{cashier}'")
    };
    let role =
        |change: &str| format!("update role set permissions = {change} where name = 'Cashier'");
    let changes = [
        (
            staff("deactivated_at = now()"),
            staff("deactivated_at = null"),
            "E-160007",
        ),
        (works_in(2), works_in(1), "E-160007"),
        (
            staff("lock_state = 'hard', locked_at = now()"),
            staff("lock_state = 'none', locked_at = null"),
            "E-160006",
        ),
        (
            role("array_remove(permissions, 'stock.manage')"),
            role("array_append(permissions, 'stock.manage')"),
            "E-110011",
        ),
    ];
    for (change, undo, code) in &changes {
        for call in &calls(1, 500)[..5] {
            let reply = s
                .by_till_during(call, &proof, run(&mut other, change))
                .await;
            assert_error(&reply, StatusCode::FORBIDDEN, code, "_root");
            run(&mut other, undo).await;
        }
    }
    s.wrote_nothing().await;

    // The slow body alone refuses nothing.
    for call in &calls(1, 500)[..5] {
        let reply = s.by_till_during(call, &proof, async {}).await;
        assert!(done(&reply), "{}", reply.body);
    }
}

// The revoke commits after the token was looked up and before the person is.
#[tokio::test]
async fn a_revoke_that_the_lookup_of_the_token_did_not_see_counts_too() {
    let mut s = shop().await;
    let proof = s.till.acts_for(&s.cashier, &KEY_A);
    s.f.run(
        "alter function identity_find_device_session(bytea) rename to find_before_the_revoke;
         create function identity_find_device_session(p_hash bytea)
         returns table (tenant_id uuid, device_id uuid, outlet_id uuid, epoch uuid,
                        revoked_at timestamptz, drained_at timestamptz)
         language plpgsql security definer as
         $$ begin
             return query select * from find_before_the_revoke(p_hash);
             update device set revoked_at = now();
         end $$",
    )
    .await;
    for call in calls(1, 500) {
        revoked(&s.by_till(&call, Some(&proof)).await);
        s.f.run("update device set revoked_at = null").await;
    }
    s.wrote_nothing().await;
}

// ---- Every other route and every other caller ------------------------------------------------

// Every operation that needs a credential is called with the token of the till, without the header
// and, when the document does not name it, with the header of the Owner too.
#[tokio::test]
async fn a_route_that_does_not_name_the_header_refuses_a_till_and_one_that_does_needs_it() {
    let s = shop().await;
    let owner = s.owner.result["staffId"].as_str().unwrap().to_owned();
    s.set_pin(&owner).await;
    let of_owner = s.till.acts_for(&owner, &KEY_A);
    let document: Value = serde_json::from_str(&lumio_api::openapi_json()).unwrap();

    let mut opened = Vec::new();
    for (path, method, operation) in operations(&document) {
        let takes = |scheme: &str| {
            let schemes = operation["security"].as_array();
            schemes.is_some_and(|all| all.iter().any(|one| one.get(scheme).is_some()))
        };
        let parameters = operation["parameters"].as_array().unwrap();
        let mut proofs = vec![None];
        if parameters.iter().any(|one| one["name"] == "x-lumio-staff") {
            assert!(takes("device"), "{method} {path}");
            opened.push(operation["operationId"].as_str().unwrap());
        } else if !takes("device") && (takes("session") || takes("bearer")) {
            proofs.push(Some(of_owner.as_str()));
        } else {
            continue;
        }
        let method = Method::from_bytes(method.to_uppercase().as_bytes()).unwrap();
        let path = fill_path_parameters(path);
        for proof in proofs {
            let access = &s.till.access;
            let reply =
                s.f.call_with_token(method.clone(), &path, access, proof, None)
                    .await;
            // Billing tells a till that it is for the web only.
            let code = reply.body["errors"][0]["code"].as_str();
            assert!(
                matches!(code, Some("E-110006" | "E-120001")),
                "{method} {path}: {}",
                reply.body
            );
        }
    }
    opened.sort_unstable();
    assert_eq!(
        opened,
        [
            "createCategory",
            "createItem",
            "createModifierGroup",
            "createRecipeVersion",
            "createStockAdjustment",
            "createStockCount",
            "createStockReceipt",
            "createWasteEntry",
            "getItem",
            "getModifierGroup",
            "listCategories",
            "listItems",
            "listModifierGroups",
            "listStockAlerts",
            "setLowStockThreshold",
            "updateCategory",
            "updateItem",
            "updateModifierGroup",
        ]
    );
}

#[tokio::test]
async fn the_header_changes_nothing_for_a_user() {
    let mut s = shop().await;
    let proof = s.till.acts_for(&s.cashier, &KEY_A);
    let manager =
        s.f.add_staff(MANAGER_EMAIL, "Manager", &[id(1).as_str()])
            .await;
    let by_cookie = |call: &Call, csrf: Option<&str>, authorization: Option<&str>| {
        let mut builder = Request::builder()
            .method(call.method.clone())
            .uri(&call.path)
            .header(header::COOKIE, &manager.cookie)
            .header(header::CONTENT_TYPE, "application/json")
            .header("x-lumio-staff", &proof);
        if let Some(csrf) = csrf {
            builder = builder.header("x-csrf-token", csrf);
        }
        if let Some(value) = authorization {
            builder = builder.header(header::AUTHORIZATION, value);
        }
        let body = call.body.as_ref().map(Value::to_string).unwrap_or_default();
        send(&s.f.app, builder.body(Body::from(body)).unwrap())
    };

    let csrf = Some(manager.csrf.as_str());
    let bearer = format!("Bearer {}", s.till.access);
    for call in calls(1, 500) {
        // A cookie next to the token of the till is two claims to who calls.
        assert_not_signed_in(&by_cookie(&call, csrf, Some(&bearer)).await);
        if call.body.is_some() {
            let reply = by_cookie(&call, None, None).await;
            assert_error(&reply, StatusCode::FORBIDDEN, "E-110007", "_root");
        }
        // The user of the cookie acts, and not the staff member of the header.
        let reply = by_cookie(&call, csrf, None).await;
        assert!(done(&reply), "{}", reply.body);
        if let Some(action) = call.action {
            let user = manager.result["staffId"].clone();
            assert_eq!(s.actors(action).await, (user, Value::Null), "{action}");
        }
    }

    // The owner app reads the alerts of every outlet of the user and still writes nothing.
    let threshold = &calls(2, 700)[4];
    let body = threshold.body.as_ref().unwrap();
    ok(&s.f.put(&threshold.path, &s.owner, body).await);
    let app = s.f.sign_in_app(EMAIL).await;
    for call in calls(1, 600) {
        for proof in [None, Some(proof.as_str())] {
            let (method, body) = (call.method.clone(), call.body.as_ref());
            let reply =
                s.f.call_with_token(method, &call.path, &app.access, proof, body)
                    .await;
            if call.body.is_some() {
                assert_not_signed_in(&reply);
            } else {
                assert_eq!(column(ok(&reply), "outletId"), [id(1), id(2)]);
            }
        }
    }
}

// ---- The levels a till reads itself ----------------------------------------------------------

#[tokio::test]
async fn a_till_reads_the_levels_of_its_own_outlet_with_their_costs() {
    let s = shop().await;
    for outlet in [1, 2] {
        let receipt = &calls(outlet, outlet * 100)[0];
        let body = receipt.body.as_ref().unwrap();
        created(&s.f.post(&receipt.path, &s.owner, body).await);
    }
    // The role of the cashier shows no cost, and the header is not read here.
    let proof = s.till.acts_for(&s.cashier, &KEY_A);
    for proof in [None, Some(proof.as_str())] {
        let list = s.read_by_till(&levels(1), proof).await;
        let by_owner = s.f.get(&levels(1), &s.owner).await;
        assert_eq!(ok(&list), ok(&by_owner));
        assert_eq!(ok(&list)[0]["averageCostAmount"], "1000");
        let one = s.read_by_till(&level(1), proof).await;
        assert_eq!(ok(&one), &ok(&list)[0]);

        // Another outlet of the tenant and one that is not there are told alike.
        for outlet in [2, 99] {
            out_of_scope(&s.read_by_till(&levels(outlet), proof).await);
            out_of_scope(&s.read_by_till(&level(outlet), proof).await);
        }
    }
}
