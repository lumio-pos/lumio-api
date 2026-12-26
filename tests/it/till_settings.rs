// The settings that a person changes on a till, and the reports that they read there
// (`docs/contract/conventions.md`, "Credentials and permissions"): what the audit log says about it,
// whose outlet they reach, and what only the back office changes. What a till needs to act for a
// person at all is in `till_staff.rs`.

use axum::http::StatusCode;
use serde_json::{Value, json};

use crate::common::{
    Reply, assert_error, bad_body, denied,
    device::{KEY_A, KEY_B},
    fixture::{column, id, ok},
    out_of_scope, run,
    sync::{
        Ctx, cash_and_qris, cash_id, changed, first_cursor, outlet_changes, paid_sale, plain_line,
        statuses,
    },
    till::{Call, SUGAR, Shop, done, manager_role, patch, post, put, shop},
};

const MANAGER: u32 = 42;
const USER_EMAIL: &str = "dewi@warungsiti.example";
const TENDERS: &str = "/tenders";
const DISCOUNTS: &str = "/discounts";
const REPORTS: [&str; 5] = [
    "/reports/sales-summary",
    "/reports/item-sales",
    "/reports/item-sales/totals",
    "/reports/cash-summary",
    "/reports/cash-movements",
];

fn of_outlet(outlet: u32, rest: &str) -> String {
    format!("/outlets/{}{rest}", id(outlet))
}

// Every change that a till makes of what applies in every outlet, in an order in which each one
// finds its record. They make the tender `first` and the discount `first + 1`.
fn tenant_writes(first: u32) -> [Call; 4] {
    let tender = json!({"id": id(first), "kind": "edc_card", "name": format!("EDC {first}")});
    let discount = json!({
        "id": id(first + 1), "name": format!("Member {first}"), "kind": "percent",
        "percent": "10", "scope": "order",
    });
    let card = json!({"name": format!("Card {first}"), "sortOrder": 7});
    [
        post(TENDERS.to_owned(), tender, "tender.create"),
        patch(format!("{TENDERS}/{}", id(first)), card, "tender.update"),
        post(DISCOUNTS.to_owned(), discount, "discount.create"),
        patch(
            format!("{DISCOUNTS}/{}", id(first + 1)),
            json!({"percent": "15"}),
            "discount.update",
        ),
    ]
}

// Every change that a till makes of an outlet. It accepts the cash tender alone after them.
fn outlet_writes(outlet: u32, cash: &str) -> [Call; 4] {
    let shop = json!({
        "name": "Kedai Pagi", "address": "Jl. Mawar 1", "phone": "0541 123456",
        "receiptPrefix": "pagi",
    });
    let receipt = json!({
        "headerText": "Selamat pagi", "footerText": null, "paperWidth": "mm80",
        "orderTicketEnabled": false,
    });
    [
        patch(of_outlet(outlet, ""), shop, "outlet.update"),
        patch(
            of_outlet(outlet, "/bill-settings"),
            json!({"pbjtRate": "7.5"}),
            "outlet_bill_settings.update",
        ),
        put(
            of_outlet(outlet, "/receipt-settings"),
            receipt,
            "receipt_settings.update",
        ),
        put(
            of_outlet(outlet, "/tenders"),
            json!({"tenderIds": [cash]}),
            "outlet_tenders.replace",
        ),
    ]
}

// The permission that a write needs.
fn needed(call: &Call) -> &'static str {
    match call.action.unwrap() {
        "outlet.update" => "outlets.manage",
        "outlet_bill_settings.update" => "bill-settings.manage",
        "receipt_settings.update" => "receipt-settings.manage",
        "discount.create" | "discount.update" => "discounts.manage",
        _ => "tenders.manage",
    }
}

// The reads whose path names the outlet.
fn outlet_reads(outlet: u32, date: &str) -> [String; 7] {
    let range = format!("businessDateFrom={date}&businessDateTo={date}");
    [
        String::new(),
        "/bill-settings".to_owned(),
        "/receipt-settings".to_owned(),
        "/tenders".to_owned(),
        format!("/day-close-reports?{range}"),
        format!("/day-close-reports/{date}"),
        format!("/day-close-reports/{date}/non-cash-payments"),
    ]
    .map(|rest| of_outlet(outlet, &rest))
}

fn report(path: &str, date: &str) -> String {
    format!("{path}?businessDateFrom={date}&businessDateTo={date}")
}

fn shift_report(outlet: u32) -> String {
    format!("/shifts/{}/report", id(1000 + outlet))
}

// Every read of the settings and the reports that a till makes, after `a_day` and the
// `tenant_writes(500)`.
fn reads(date: &str) -> Vec<String> {
    let mut paths = outlet_reads(1, date).to_vec();
    paths.extend(REPORTS.map(|path| report(path, date)));
    paths.extend([
        TENDERS.to_owned(),
        DISCOUNTS.to_owned(),
        format!("{DISCOUNTS}/{}", id(501)),
        "/shifts".to_owned(),
        shift_report(1),
    ]);
    paths
}

// The body of an answer without the time at which it was made.
fn settled(reply: &Reply) -> Value {
    ok(reply);
    let mut body = reply.body.clone();
    if let Some(result) = body["result"].as_object_mut() {
        result.remove("dataAsOf");
        result.remove("generatedAt");
    }
    body
}

impl Shop {
    // The Manager template has no `outlets.manage`.
    async fn manager_of_outlets(&mut self) -> String {
        self.f.run(&manager_role("append", "outlets.manage")).await;
        self.profile(MANAGER, "Manager", &[]).await
    }

    // What a write of the settings changes, and the length of the audit log.
    async fn settings(&mut self) -> String {
        let mut settings = String::new();
        for table in [
            "outlet",
            "outlet_bill_settings",
            "receipt_settings",
            "outlet_tender",
            "tender",
            "discount",
        ] {
            let rows = format!("select string_agg(t::text, ' ' order by t::text) from {table} t");
            let rows: Option<String> = self.f.scalar(&rows).await;
            settings += &rows.unwrap_or_default();
        }
        settings + &self.f.count("audit_event").await.to_string()
    }

    // A shift in each of the two outlets, `id(1000 + outlet)`, with a cash record, a cash sale and
    // a QRIS sale of as many bags of sugar as the number of the outlet. Gives the business date.
    async fn a_day(&mut self) -> String {
        self.f.type_cost(&self.owner, SUGAR, "5000").await;
        let far_till = self.f.till(&self.owner, 2, &KEY_B).await;
        let (cash, qris) = cash_and_qris(&mut self.f).await;
        let at = self.f.at("-1 hour").await;
        for (outlet, till) in [(1, &self.till), (2, &far_till)] {
            let ctx = Ctx {
                base: 100 * outlet,
                epoch: till.device.epoch.clone(),
                staff: self.cashier.clone(),
                at: at.clone(),
            };
            let sold = |n, tender: &str, kind| {
                let line = plain_line(5000 + n, 1, SUGAR, i64::from(outlet), 20_000);
                let sale = paid_sale(&ctx, n, vec![line], tender, kind);
                changed(sale, &[("/shiftId", json!(id(1000 + outlet)))])
            };
            let mut ice = ctx.movement(2, outlet, "pay_out", 5_000, "Es batu");
            ice["cashMovementCreate"]["movementId"] = json!(id(2000 + outlet));
            let operations = [
                ctx.open(1, outlet, 100_000),
                ice,
                ctx.sale(3, sold(10 * outlet, &cash, "cash")),
                ctx.sale(4, sold(10 * outlet + 1, &qris, "edc_qris")),
                ctx.close(5, outlet, 115_000),
            ];
            let reply = self.f.push(till, &operations, 0).await;
            assert_eq!(statuses(&reply), ["applied"; 5], "{}", reply.body);
        }
        self.f
            .scalar("select business_date::text from shift limit 1")
            .await
    }
}

// ---- What a person changes on a till ---------------------------------------------------------

#[tokio::test]
async fn a_manager_changes_settings_on_a_till_and_every_record_names_the_person_and_the_till() {
    let mut s = shop().await;
    let manager = s.manager_of_outlets().await;
    let next_till = s.f.till(&s.owner, 1, &KEY_B).await;
    let cursor = first_cursor(&s.f, &next_till).await;
    let proof = s.till.acts_for(&manager, &KEY_A);
    let by_both = (json!(manager), json!(s.till.device.device));
    let cash = cash_id(&mut s.f).await;

    // The outlet accepts the new tender before it goes back to cash alone.
    let both = json!({"tenderIds": [id(500), cash]});
    let accept = put(of_outlet(1, "/tenders"), both, "outlet_tenders.replace");
    let mut calls = Vec::from(tenant_writes(500));
    calls.push(accept);
    calls.extend(outlet_writes(1, &cash));
    for call in &calls {
        let reply = s.by_till(call, Some(&proof)).await;
        assert!(done(&reply), "{} {}", call.path, reply.body);
        let action = call.action.unwrap();
        assert_eq!(s.actors(action).await, by_both, "{action}");
    }

    // The other till of the outlet has it all at its next pull.
    let (pulled, _) = outlet_changes(&s.f, &next_till, &cursor).await;
    let of = |entity: &str| {
        let change = pulled.iter().find(|change| change["entity"] == entity);
        change.unwrap()[entity].clone()
    };
    let outlet = of("outlet");
    assert_eq!(outlet["name"], "Kedai Pagi");
    assert_eq!(outlet["address"], "Jl. Mawar 1");
    assert_eq!(outlet["receiptPrefix"], "PAGI");
    assert_eq!(outlet["pbjtRate"], "7.5");
    assert_eq!(outlet["paperWidth"], "mm80");
    assert_eq!(column(&outlet["tenders"], "id"), [cash.as_str()]);
    assert_eq!(of("discount")["percent"], "15");

    // A till that got no answer sends a call again, and nothing is made or recorded twice.
    let settings = s.settings().await;
    let creates = tenant_writes(500).into_iter().step_by(2);
    for call in creates.chain(outlet_writes(1, &cash)) {
        ok(&s.by_till(&call, Some(&proof)).await);
    }
    assert_eq!(s.settings().await, settings);
}

#[tokio::test]
async fn only_a_person_of_all_outlets_changes_the_tenders_and_the_discounts_on_a_till() {
    let mut s = shop().await;
    s.made_by_owner(&tenant_writes(500)).await;
    let of_one = s.profile(MANAGER, "Manager", &[1]).await;
    // Both outlets by name are not all outlets: a third one would not be among them.
    let of_both = s.profile(43, "Manager", &[1, 2]).await;
    let settings = s.settings().await;
    for staff in [&of_one, &of_both] {
        let proof = s.till.acts_for(staff, &KEY_A);
        for call in tenant_writes(500).iter().chain(&tenant_writes(600)) {
            out_of_scope(&s.by_till(call, Some(&proof)).await);
        }
    }
    assert_eq!(s.settings().await, settings);

    // What is of the outlet alone is theirs. The Manager template cannot rename it.
    let cash = cash_id(&mut s.f).await;
    let proof = s.till.acts_for(&of_one, &KEY_A);
    let [rename, bill, receipt, tenders] = outlet_writes(1, &cash);
    denied(&s.by_till(&rename, Some(&proof)).await);
    for call in [bill, receipt, tenders] {
        ok(&s.by_till(&call, Some(&proof)).await);
    }
}

#[tokio::test]
async fn a_till_is_refused_a_field_that_only_the_back_office_changes() {
    let mut s = shop().await;
    s.made_by_owner(&tenant_writes(500)).await;
    let manager = s.manager_of_outlets().await;
    let proof = s.till.acts_for(&manager, &KEY_A);
    let settings = s.settings().await;
    let (shop, tender) = (of_outlet(1, ""), format!("{TENDERS}/{}", id(500)));
    let refused = [
        (&shop, "legalEntityId", json!(null)),
        (&shop, "legalEntityId", json!(id(700))),
        (&shop, "timeZone", json!(null)),
        (&shop, "timeZone", json!("Asia/Makassar")),
        (&shop, "businessDayCutoff", json!(null)),
        (&shop, "businessDayCutoff", json!("04:00")),
        (&tender, "isActive", json!(true)),
        (&tender, "isActive", json!(false)),
    ];
    for (path, field, value) in &refused {
        let mut body = json!({"name": "Pagi"});
        body[field] = value.clone();
        let call = patch((*path).clone(), body, "");
        bad_body(&s.by_till(&call, Some(&proof)).await, field);
    }
    assert_eq!(s.settings().await, settings);

    // For a tender `null` is as good as left out, and the back office changes all of them as before.
    let empty = patch(
        tender.clone(),
        json!({"name": "Pagi", "isActive": null}),
        "",
    );
    assert_eq!(ok(&s.by_till(&empty, Some(&proof)).await)["name"], "Pagi");
    for (path, field, value) in [&refused[0], &refused[3], &refused[5], &refused[7]] {
        let changed = s.f.patch(path, &s.owner, &json!({*field: value})).await;
        assert_eq!(ok(&changed)[*field], *value, "{field}");
    }
}

// Another connection takes the permission, or moves the person, while the body arrives.
#[tokio::test]
async fn a_person_who_may_no_longer_change_a_setting_when_the_body_is_there_writes_nothing() {
    let mut s = shop().await;
    let manager = s.manager_of_outlets().await;
    let proof = s.till.acts_for(&manager, &KEY_A);
    let cash = cash_id(&mut s.f).await;
    let mut other = s.f.db.connect("postgres").await;
    let to_outlet = |outlet| {
        format!(
            "insert into staff_outlet (tenant_id, staff_id, outlet_id)
                 select tenant_id, id, '{}' from staff where id = '{manager}';
             update staff set has_all_outlets = false where id = '{manager}'",
            id(outlet)
        )
    };
    let to_all = format!(
        "update staff set has_all_outlets = true where id = '{manager}';
         delete from staff_outlet where staff_id = '{manager}'"
    );

    let every_outlet = tenant_writes(500).map(|call| (call, 1, "E-180002"));
    let own_outlet = outlet_writes(1, &cash).map(|call| (call, 2, "E-160007"));
    for (call, outlet, code) in every_outlet.iter().chain(&own_outlet) {
        let settings = s.settings().await;
        let move_away = to_outlet(*outlet);
        let moved = run(&mut other, &move_away);
        let reply = s.by_till_during(call, &proof, moved).await;
        assert_error(&reply, StatusCode::FORBIDDEN, code, "_root");
        run(&mut other, &to_all).await;

        let take = manager_role("remove", needed(call));
        let taken = run(&mut other, &take);
        denied(&s.by_till_during(call, &proof, taken).await);
        run(&mut other, &manager_role("append", needed(call))).await;
        assert_eq!(s.settings().await, settings);

        // The slow body alone refuses nothing, and it makes the record of the next call.
        let reply = s.by_till_during(call, &proof, async {}).await;
        assert!(done(&reply), "{} {}", call.path, reply.body);
    }
}

// ---- What a person reads on a till -----------------------------------------------------------

#[tokio::test]
async fn a_person_on_a_till_reads_settings_and_reports_as_a_user_who_works_only_in_its_outlet() {
    let mut s = shop().await;
    s.made_by_owner(&tenant_writes(500)).await;
    let date = s.a_day().await;
    let user =
        s.f.add_staff(USER_EMAIL, "Manager", &[id(1).as_str()])
            .await;
    let of_one = s.profile(MANAGER, "Manager", &[1]).await;
    let of_all = s.profile(43, "Manager", &[]).await;
    let owner = s.owner_on_till().await;
    let proof = s.till.acts_for(&of_all, &KEY_A);
    for cost in [json!("10000"), Value::Null] {
        for path in reads(&date) {
            let by_user = settled(&s.f.get(&path, &user).await);
            for staff in [&of_one, &of_all] {
                let proof = s.till.acts_for(staff, &KEY_A);
                let by_till = settled(&s.read_by_till(&path, Some(&proof)).await);
                assert_eq!(by_till, by_user, "{path}");
            }
        }
        // The two sales of the outlet, without those of the other one.
        let summary = s
            .read_by_till(&report(REPORTS[0], &date), Some(&proof))
            .await;
        assert_eq!(ok(&summary)["grandTotals"]["totalAmount"], 40_000);
        assert_eq!(ok(&summary)["grandTotals"]["costAmount"], cost);
        s.f.take_from_managers("costs.view").await;
    }

    // The Owner reads one shift on the till and two in the back office.
    let proof = s.till.acts_for(&owner, &KEY_A);
    let on_till = s.read_by_till("/shifts", Some(&proof)).await;
    assert_eq!(column(ok(&on_till), "id"), [id(1001)]);
    let in_office = s.f.get("/shifts", &s.owner).await;
    assert_eq!(ok(&in_office).as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn a_person_on_a_till_reaches_no_other_outlet_whatever_the_profile_says() {
    let mut s = shop().await;
    let date = s.a_day().await;
    let of_both = s.profile(MANAGER, "Manager", &[1, 2]).await;
    let owner = s.owner_on_till().await;
    let cash = cash_id(&mut s.f).await;
    let settings = s.settings().await;
    let mut elsewhere = outlet_reads(2, &date).to_vec();
    elsewhere.extend(REPORTS.map(|path| format!("{}&outletId={}", report(path, &date), id(2))));
    elsewhere.push(format!("/shifts?outletId={}", id(2)));
    for staff in [&of_both, &owner] {
        let proof = s.till.acts_for(staff, &KEY_A);
        for path in &elsewhere {
            out_of_scope(&s.read_by_till(path, Some(&proof)).await);
        }
        let shift = s.read_by_till(&shift_report(2), Some(&proof)).await;
        assert_error(&shift, StatusCode::NOT_FOUND, "E-150001", "_root");
    }
    // The Owner alone may rename an outlet.
    let proof = s.till.acts_for(&owner, &KEY_A);
    for call in outlet_writes(2, &cash) {
        out_of_scope(&s.by_till(&call, Some(&proof)).await);
    }
    assert_eq!(s.settings().await, settings);
}

#[tokio::test]
async fn a_cashier_on_a_till_reads_no_report_and_changes_no_setting() {
    let mut s = shop().await;
    s.made_by_owner(&tenant_writes(500)).await;
    let date = s.a_day().await;
    let cash = cash_id(&mut s.f).await;
    // The outlets of the person open nothing that the role does not.
    let of_all = s.profile(MANAGER, "Cashier", &[]).await;
    let settings = s.settings().await;
    for staff in [&s.cashier, &of_all] {
        let proof = s.till.acts_for(staff, &KEY_A);
        for path in reads(&date) {
            denied(&s.read_by_till(&path, Some(&proof)).await);
        }
        for call in tenant_writes(500).iter().chain(&outlet_writes(1, &cash)) {
            denied(&s.by_till(call, Some(&proof)).await);
        }
    }
    assert_eq!(s.settings().await, settings);
}

#[tokio::test]
async fn a_read_only_tenant_reads_everything_on_a_till_and_changes_no_setting() {
    let mut s = shop().await;
    s.made_by_owner(&tenant_writes(500)).await;
    let date = s.a_day().await;
    let manager = s.manager_of_outlets().await;
    let cash = cash_id(&mut s.f).await;
    s.f.run("update subscription set trial_ends_at = now() - interval '8 days'")
        .await;
    let proof = s.till.acts_for(&manager, &KEY_A);
    for path in reads(&date) {
        ok(&s.read_by_till(&path, Some(&proof)).await);
    }
    for call in tenant_writes(500).iter().chain(&outlet_writes(1, &cash)) {
        let reply = s.by_till(call, Some(&proof)).await;
        assert_error(&reply, StatusCode::FORBIDDEN, "E-100010", "_root");
    }
}
