use std::{collections::BTreeMap, num::NonZeroU32, time::Duration};

use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use lumio_api::db::{
    self, Database, TenantTx,
    entity::{device, legal_entity, outlet, subscription, tenant},
};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DbBackend, DbErr, EntityTrait, QueryFilter,
    QueryResult, RuntimeErr, Set, Statement,
    prelude::{Expr, Uuid},
};
use sqlx::{PgConnection, PgPool, Row, error::DatabaseError};
use tower::ServiceExt;

use crate::common::{DEVICE_KEY_A, KEPT_TABLES, TestDb, app_parts, key_der, run, scalar};

const NAMED_TABLES: [&str; 14] = [
    "tenant",
    "legal_entity",
    "outlet",
    "device",
    "role",
    "staff",
    "tender",
    "discount",
    "device_printer",
    "category",
    "item",
    "modifier_group",
    "modifier_option",
    "stock_count",
];
const TABLES: [&str; 57] = [
    "tenant",
    "legal_entity",
    "outlet",
    "device",
    "role",
    "staff",
    "audit_event",
    "subscription",
    "outlet_business_day",
    "staff_outlet",
    "invitation",
    "device_enrolment_code",
    "device_enrolment",
    "tenant_change_seq",
    "sync_change",
    "sync_operation",
    "tender",
    "discount",
    "outlet_tender",
    "bill_settings",
    "outlet_bill_settings",
    "receipt_settings",
    "device_printer",
    "category",
    "item",
    "item_unavailable_outlet",
    "modifier_group",
    "modifier_option",
    "modifier_option_ingredient",
    "item_modifier_group",
    "recipe_version",
    "recipe_line",
    "item_photo",
    "photo_blob_deletion",
    "shift",
    "cash_movement",
    "shift_orphan_op",
    "stock_level",
    "stock_movement",
    "stock_receipt",
    "stock_count",
    "stock_count_line",
    "sale",
    "sale_line",
    "sale_line_modifier",
    "sale_line_discount",
    "sale_tax",
    "sale_tender",
    "refund",
    "refund_line",
    "daily_sales_rollup",
    "daily_item_sales_rollup",
    "push_token",
    "push_outbox",
    "invoice",
    "invoice_line",
    "expense",
];
// The app role inserts into these and cannot read the rows back. `sync_quarantine` has column
// grants for the day-close counts, the repeat check and the budget, which never reach the
// operation.
const INSERT_ONLY_TABLES: [&str; 1] = ["sync_quarantine"];
// Sign-up runs before a tenant exists, and Lumio staff and their log belong to no tenant, so these
// sit outside row-level security. The app role has no grant on them and reaches them only through
// the identity_* functions. lumio_operator reaches the platform_* ones.
const IDENTITY_TABLES: [&str; 11] = [
    "account",
    "credential",
    "pending_registration",
    "platform_audit",
    "platform_recovery_code",
    "platform_role",
    "platform_session",
    "platform_setup_link",
    "platform_staff",
    "registration_failure",
    "reset_token",
];
// What Lumio staff do with the data of tenants, which only lumio_operator may execute.
const OPERATOR_FUNCTIONS: [&str; 14] = [
    "operator_extend_tenant",
    "operator_invoice_total",
    "operator_invoices",
    "operator_mark_invoice_paid",
    "operator_suspend_tenant",
    "operator_tenant_extension",
    "operator_tenant_has_till",
    "operator_tenant_outlets",
    "operator_tenant_owners",
    "operator_tenant_suspension",
    "operator_tenant_tills",
    "operator_tenants",
    "operator_till_failed_operations",
    "operator_unsuspend_tenant",
];
const IDENTITY_FUNCTIONS: [&str; 41] = [
    "identity_accept_invitation",
    "identity_billing_due_tenants",
    "identity_change_password",
    "identity_check_enrolment_code",
    "identity_check_registration_code",
    "identity_check_reset_token",
    "identity_claim_enrolment_handle",
    "identity_claim_item_photo",
    "identity_complete_app_sign_in",
    "identity_complete_sign_in",
    "identity_confirm_registration",
    "identity_delete_session",
    "identity_delete_tenant",
    "identity_due_photo_blob_deletions",
    "identity_due_pushes",
    "identity_find_account",
    "identity_find_app_session",
    "identity_find_device_refresh",
    "identity_find_device_session",
    "identity_find_session",
    "identity_forget_photo_blob_deletion",
    "identity_issue_device_credentials",
    "identity_purge_credential",
    "identity_purge_enrolment_code",
    "identity_purge_invitation",
    "identity_purge_pending_registration",
    "identity_purge_platform_audit",
    "identity_purge_push",
    "identity_purge_registration_failure",
    "identity_purge_sync_change",
    "identity_refresh_credential",
    "identity_refresh_device_credential",
    "identity_request_reset",
    "identity_reset_password",
    "identity_revoke_family",
    "identity_revoke_staff_credentials",
    "identity_session_tenant",
    "identity_silent_devices",
    "identity_solve_quarantined",
    "identity_start_registration",
    "identity_tenants_due_for_deletion",
];

struct Hierarchy {
    tenant: Uuid,
    legal_entity: Uuid,
    outlet: Uuid,
    device: Uuid,
    role: Uuid,
    staff: Uuid,
    audit_event: Uuid,
    tender: Uuid,
    discount: Uuid,
    printer: Uuid,
    category: Uuid,
    item: Uuid,
    modifier_group: Uuid,
    modifier_option: Uuid,
    recipe_version: Uuid,
    shift: Uuid,
    cash_movement: Uuid,
    shift_orphan_op: Uuid,
    stock_movement: Uuid,
    stock_receipt: Uuid,
    stock_count: Uuid,
    sale: Uuid,
    sale_line: Uuid,
    sale_tender: Uuid,
    refund: Uuid,
    push_token: Uuid,
    invoice: Uuid,
    expense: Uuid,
}

impl TestDb {
    // As the superuser, which bypasses row-level security: seeding is not the code under test.
    async fn seed(&self, name: &str) -> Hierarchy {
        let row = sqlx::query(
            "with t as (insert into tenant (name) values ($1) returning id),
                  l as (insert into legal_entity (tenant_id, name)
                        select id, 'PT ' || $1 from t returning tenant_id, id),
                  o as (insert into outlet (tenant_id, legal_entity_id, name, time_zone)
                        select tenant_id, id, $1 || ' Pusat', 'Asia/Jakarta' from l
                        returning tenant_id, id),
                  d as (insert into device (tenant_id, outlet_id, name, public_key, device_letter)
                        select tenant_id, id, 'Kasir 1', decode($2, 'base64'), 'A' from o
                        returning tenant_id, id, outlet_id, epoch, public_key),
                  de as (insert into device_enrolment
                             (tenant_id, device_id, epoch, outlet_id, public_key)
                         select tenant_id, id, epoch, outlet_id, public_key from d
                         returning tenant_id),
                  r as (insert into role (tenant_id, name, is_owner, permissions)
                        select id, 'Owner', true, '{sales.sell}' from t returning tenant_id, id),
                  s as (insert into staff (tenant_id, name, role_id, has_all_outlets)
                        select tenant_id, 'Pemilik ' || $1, id, true from r
                        returning tenant_id, id),
                  a as (insert into audit_event
                            (tenant_id, actor_staff_id, action, entity_type, entity_id)
                        select tenant_id, id, 'tenant.create', 'tenant', tenant_id from s
                        returning id),
                  sub as (insert into subscription (tenant_id, trial_ends_at)
                          select id, now() + interval '30 days' from t returning tenant_id),
                  bd as (insert into outlet_business_day
                             (tenant_id, outlet_id, effective_from, time_zone, business_day_cutoff)
                         select tenant_id, id, '-infinity', 'Asia/Jakarta', '00:00' from o
                         returning tenant_id),
                  so as (insert into staff_outlet (tenant_id, staff_id, outlet_id)
                         select s.tenant_id, s.id, o.id from s, o returning tenant_id),
                  cs as (insert into tenant_change_seq (tenant_id, v)
                         select id, 1 from t returning tenant_id),
                  sc as (insert into sync_change
                             (tenant_id, entity, record_id, scope_outlet_id, action, version)
                         select tenant_id, 'outlet', id, id, 'upsert', 1 from o
                         returning tenant_id),
                  sop as (insert into sync_operation
                              (tenant_id, device_id, created_epoch, sequence, op_id, op_type,
                               op_version, payload_hash, outcome)
                          select tenant_id, id, epoch, 1, gen_random_uuid(), 'staff_lock.report', 1,
                                 decode(repeat('00', 32), 'hex'), 'applied'
                          from d returning tenant_id),
                  te as (insert into tender (tenant_id, kind, name)
                         select id, 'cash', 'Tunai' from t returning tenant_id, id),
                  di as (insert into discount
                             (tenant_id, id, name, kind, percent_bp, scope, create_hash)
                         select id, gen_random_uuid(), 'Member', 'percent', 1000, 'order',
                                decode(repeat('00', 32), 'hex')
                         from t returning tenant_id, id),
                  ot as (insert into outlet_tender (tenant_id, outlet_id, tender_id, position)
                         select o.tenant_id, o.id, te.id, 0 from o, te returning tenant_id),
                  bs as (insert into bill_settings (tenant_id)
                         select id from t returning tenant_id),
                  obs as (insert into outlet_bill_settings (tenant_id, outlet_id)
                          select tenant_id, id from o returning tenant_id),
                  rs as (insert into receipt_settings (tenant_id, outlet_id)
                         select tenant_id, id from o returning tenant_id),
                  dp as (insert into device_printer
                             (tenant_id, id, device_id, name, connection, address, is_default,
                              create_hash)
                         select tenant_id, gen_random_uuid(), id, 'Kasir', 'bluetooth',
                                '66:22:AA:10:4B:07', true, decode(repeat('00', 32), 'hex')
                         from d returning tenant_id, id),
                  ca as (insert into category (tenant_id, id, name, sort_order, create_hash)
                         select id, gen_random_uuid(), 'Minuman', 0, decode(repeat('00', 32), 'hex')
                         from t returning tenant_id, id),
                  it as (insert into item
                             (tenant_id, id, category_id, name, barcode, price, unit, is_stocked,
                              is_active, create_hash)
                         select tenant_id, gen_random_uuid(), id, 'Es teh', '8991234567890', 5000,
                                'gelas', false, true, decode(repeat('00', 32), 'hex')
                         from ca returning tenant_id, id),
                  iuo as (insert into item_unavailable_outlet (tenant_id, item_id, outlet_id)
                          select it.tenant_id, it.id, o.id from it, o returning tenant_id),
                  mg as (insert into modifier_group
                             (tenant_id, id, name, min_choices, max_choices, is_active, create_hash)
                         select tenant_id, gen_random_uuid(), 'Ukuran', 1, 1, true,
                                decode(repeat('00', 32), 'hex')
                         from it returning tenant_id, id),
                  mo as (insert into modifier_option
                             (tenant_id, group_id, name, price_delta, is_active, position)
                         select tenant_id, id, 'Besar', 2000, true, 0
                         from mg returning tenant_id, id),
                  -- No rule of the schema says an ingredient is an ingredient, so the item stands in.
                  moi as (insert into modifier_option_ingredient
                              (tenant_id, option_id, ingredient_id, quantity_milli)
                          select mo.tenant_id, mo.id, it.id, 5000 from mo, it
                          returning tenant_id),
                  img as (insert into item_modifier_group
                              (tenant_id, item_id, modifier_group_id, position)
                          select it.tenant_id, it.id, mg.id, 0 from it, mg returning tenant_id),
                  rv as (insert into recipe_version
                             (tenant_id, id, item_id, version_number, create_hash)
                         select tenant_id, gen_random_uuid(), id, 1, decode(repeat('00', 32), 'hex')
                         from it returning tenant_id, id),
                  rl as (insert into recipe_line
                             (tenant_id, recipe_version_id, ingredient_id, quantity_milli)
                         select rv.tenant_id, rv.id, it.id, 250 from rv, it returning tenant_id),
                  ip as (insert into item_photo (tenant_id, item_id, upload_id, content_type)
                         select tenant_id, id, gen_random_uuid(), 'image/png' from it
                         returning tenant_id),
                  pd as (insert into photo_blob_deletion (tenant_id, item_id, upload_id)
                         select tenant_id, id, gen_random_uuid() from it returning tenant_id),
                  sh as (insert into shift
                             (tenant_id, id, outlet_id, device_id, business_date, opened_at,
                              opened_by, opening_float)
                         select d.tenant_id, gen_random_uuid(), d.outlet_id, d.id,
                                date '2026-12-20', now(), s.id, 100000
                         from d, s returning tenant_id, id),
                  cm as (insert into cash_movement
                             (tenant_id, id, shift_id, kind, amount, note, created_by, created_at)
                         select sh.tenant_id, gen_random_uuid(), sh.id, 'pay_in', 5000, 'Kembalian',
                                s.id, now()
                         from sh, s returning tenant_id, id),
                  soo as (insert into shift_orphan_op
                              (tenant_id, op_id, device_id, outlet_id, shift_id, op_type, payload)
                          select tenant_id, gen_random_uuid(), id, outlet_id, gen_random_uuid(),
                                 'shift.close', '{}'
                          from d returning tenant_id, id),
                  sa as (insert into sale
                             (tenant_id, id, outlet_id, device_id, shift_id, staff_id, sold_at,
                              business_date, order_number, receipt_number, is_tax_inclusive,
                              items_amount, discount_amount, tax_amount, total_amount,
                              change_amount, payload_hash)
                         select sh.tenant_id, gen_random_uuid(), d.outlet_id, d.id, sh.id, s.id,
                                now(), date '2026-12-20', 'A-001', 'R-001', false, 5000, 0, 0, 5000,
                                0, decode(repeat('00', 32), 'hex')
                         from sh, d, s returning tenant_id, id),
                  sal as (insert into sale_line
                              (tenant_id, sale_id, id, position, item_id, item_name, quantity,
                               list_unit_price, line_amount, net_amount, total_amount)
                          select sa.tenant_id, sa.id, gen_random_uuid(), 1, it.id, 'Es teh', 1,
                                 5000, 5000, 5000, 5000
                          from sa, it returning tenant_id, id),
                  salm as (insert into sale_line_modifier
                               (tenant_id, sale_id, sale_line_id, ordinal, modifier_id,
                                modifier_group_id, name, price_delta, ingredient_deltas)
                           select sa.tenant_id, sa.id, sal.id, 0, mo.id, mg.id, 'Besar', 0, '[]'
                           from sa, sal, mo, mg returning tenant_id),
                  sald as (insert into sale_line_discount
                               (tenant_id, sale_id, sale_line_id, ordinal, application_id, name,
                                kind, scope, origin, amount)
                           select sa.tenant_id, sa.id, sal.id, 0, gen_random_uuid(), 'Member',
                                  'amount', 'line', 'preset', 0
                           from sa, sal returning tenant_id),
                  sat as (insert into sale_tax
                              (tenant_id, sale_id, ordinal, tax_type, rate_bp, base_amount, amount)
                          select tenant_id, id, 0, 'pbjt', 1000, 5000, 500
                          from sa returning tenant_id),
                  sate as (insert into sale_tender
                               (tenant_id, sale_id, id, position, tender_id, kind, name, amount)
                           select sa.tenant_id, sa.id, gen_random_uuid(), 0, te.id, 'cash',
                                  'Tunai', 5000
                           from sa, te returning tenant_id, id),
                  rf as (insert into refund
                             (tenant_id, id, sale_id, outlet_id, business_date, created_at, reason,
                              tender_id, kind, total_amount, tax_amount, staff_id, staff_name,
                              shift_id, create_hash)
                         select sa.tenant_id, gen_random_uuid(), sa.id, d.outlet_id,
                                date '2026-12-20', now(), 'wrong_item', te.id, 'cash', 5000, 500,
                                s.id, 'Dewi', sh.id, decode(repeat('00', 32), 'hex')
                         from sa, d, te, s, sh returning tenant_id, id, sale_id),
                  rfl as (insert into refund_line
                              (tenant_id, refund_id, sale_id, sale_line_id, quantity, amount,
                               tax_amount, stock_action)
                          select rf.tenant_id, rf.id, rf.sale_id, sal.id, 1, 5000, 500,
                                 'return_to_stock'
                          from rf, sal returning tenant_id),
                  dsr as (insert into daily_sales_rollup
                              (tenant_id, business_date, outlet_id, sales_count, items_amount,
                               total_amount)
                          select tenant_id, date '2026-12-20', id, 1, 5000, 5000
                          from o returning tenant_id),
                  disr as (insert into daily_item_sales_rollup
                               (tenant_id, business_date, outlet_id, item_id, item_name, quantity,
                                items_amount)
                           select it.tenant_id, date '2026-12-20', o.id, it.id, 'Es teh', 1, 5000
                           from it, o returning tenant_id),
                  sl as (insert into stock_level
                             (tenant_id, outlet_id, item_id, on_hand_milli, average_cost_e4)
                         select it.tenant_id, o.id, it.id, 5000, 12000 from it, o
                         returning tenant_id, outlet_id, item_id),
                  sr as (insert into stock_receipt (tenant_id, id, outlet_id, staff_id, create_hash)
                         select o.tenant_id, gen_random_uuid(), o.id, s.id,
                                decode(repeat('00', 32), 'hex')
                         from o, s returning tenant_id, id),
                  sm as (insert into stock_movement
                             (tenant_id, outlet_id, item_id, type, quantity_delta_milli,
                              unit_cost_e4, average_cost_after_e4, is_negative_after, document_id,
                              staff_id, occurred_at, business_date)
                         select sl.tenant_id, sl.outlet_id, sl.item_id, 'goods_in', 5000, 12000,
                                12000, false, sr.id, s.id, now(), date '2026-12-20'
                         from sl, sr, s returning tenant_id, id),
                  cnt as (insert into stock_count
                             (tenant_id, id, outlet_id, counted_by, counted_at, business_date,
                              total_difference_cost_e4, pending_device_count, create_hash)
                         select o.tenant_id, gen_random_uuid(), o.id, s.id, now(),
                                date '2026-12-20', 0, 0, decode(repeat('00', 32), 'hex')
                         from o, s returning tenant_id, id),
                  cntl as (insert into stock_count_line
                              (tenant_id, stock_count_id, item_id, item_name, expected_milli,
                               counted_milli, difference_milli, difference_cost_e4)
                          select cnt.tenant_id, cnt.id, sl.item_id, 'Item', 5000, 5000, 0, 0
                          from cnt, sl returning tenant_id),
                  pt as (insert into push_token (tenant_id, id, family_id, staff_id, token)
                         select tenant_id, gen_random_uuid(), gen_random_uuid(), id, 'fcm-token'
                         from s returning tenant_id, id),
                  po as (insert into push_outbox (tenant_id, push_token_id, alert_type)
                         select tenant_id, id, 'shift_closed' from pt returning tenant_id),
                  inv as (insert into invoice
                              (tenant_id, billing_interval, period_start, period_end, issued_at,
                               due_at, buyer_name)
                          select id, 'monthly', now() + interval '30 days',
                                 now() + interval '60 days', now(), now() + interval '30 days', $1
                          from t returning tenant_id, id),
                  invl as (insert into invoice_line
                               (tenant_id, invoice_id, position, kind, description, quantity,
                                unit_amount)
                           select tenant_id, id, 1, 'outlet_period', '1 outlet, monthly', 1, 10000
                           from inv returning tenant_id),
                  sq as (insert into sync_quarantine
                             (tenant_id, device_id, created_epoch, sequence, op_id, code, outlet_id,
                              operation)
                         select tenant_id, id, epoch::text, 2, gen_random_uuid(), 'E-200002',
                                outlet_id, '{}'
                         from d returning tenant_id),
                  ex as (insert into expense
                             (tenant_id, id, outlet_id, business_date, kind, amount, create_hash)
                         select tenant_id, gen_random_uuid(), id, date '2026-12-20', 'rent', 5000,
                                decode(repeat('00', 32), 'hex')
                         from o returning tenant_id, id)
             select t.id as tenant, l.id as legal_entity, o.id as outlet, d.id as device,
                    r.id as role, s.id as staff, a.id as audit_event, te.id as tender,
                    di.id as discount, dp.id as printer, ca.id as category, it.id as item,
                    mg.id as modifier_group, mo.id as modifier_option, rv.id as recipe_version,
                    sh.id as shift, cm.id as cash_movement, soo.id as shift_orphan_op,
                    sm.id as stock_movement, sr.id as stock_receipt, cnt.id as stock_count,
                    sa.id as sale, sal.id as sale_line, sate.id as sale_tender, rf.id as refund,
                    pt.id as push_token, inv.id as invoice,
                    ex.id as expense
             from t, l, o, d, de, r, s, a, sub, bd, so, cs, sc, sop, te, di, ot, bs, obs, rs, dp,
                  ca, it, iuo, mg, mo, moi, img, rv, rl, ip, pd, sh, cm, soo, sa, sal, salm, sald, sat,
                  sate, rf, rfl, dsr, disr, sl, sr, sm, cnt, cntl, pt, po, inv, invl, sq, ex",
        )
        .bind(name)
        .bind(DEVICE_KEY_A.trim())
        .fetch_one(&mut self.connect("postgres").await)
        .await
        .unwrap();
        Hierarchy {
            tenant: row.get("tenant"),
            legal_entity: row.get("legal_entity"),
            outlet: row.get("outlet"),
            device: row.get("device"),
            role: row.get("role"),
            staff: row.get("staff"),
            audit_event: row.get("audit_event"),
            tender: row.get("tender"),
            discount: row.get("discount"),
            printer: row.get("printer"),
            category: row.get("category"),
            item: row.get("item"),
            modifier_group: row.get("modifier_group"),
            modifier_option: row.get("modifier_option"),
            recipe_version: row.get("recipe_version"),
            shift: row.get("shift"),
            cash_movement: row.get("cash_movement"),
            shift_orphan_op: row.get("shift_orphan_op"),
            stock_movement: row.get("stock_movement"),
            stock_receipt: row.get("stock_receipt"),
            stock_count: row.get("stock_count"),
            sale: row.get("sale"),
            sale_line: row.get("sale_line"),
            sale_tender: row.get("sale_tender"),
            refund: row.get("refund"),
            push_token: row.get("push_token"),
            invoice: row.get("invoice"),
            expense: row.get("expense"),
        }
    }
}

fn database_error(error: &sqlx::Error) -> &dyn DatabaseError {
    error
        .as_database_error()
        .unwrap_or_else(|| panic!("not a database error: {error}"))
}

fn assert_sqlstate(error: &sqlx::Error, sqlstate: &str) {
    assert_eq!(
        database_error(error).code().as_deref(),
        Some(sqlstate),
        "{error}"
    );
}

fn driver_error(error: &DbErr) -> &sqlx::Error {
    match error {
        DbErr::Exec(RuntimeErr::SqlxError(error)) | DbErr::Query(RuntimeErr::SqlxError(error)) => {
            error
        }
        _ => panic!("not a driver error: {error}"),
    }
}

fn assert_denied(error: DbErr) {
    assert_sqlstate(driver_error(&error), "42501");
}

fn raw(sql: &str, values: impl IntoIterator<Item = sea_orm::Value>) -> Statement {
    Statement::from_sql_and_values(DbBackend::Postgres, sql, values)
}

fn uuids(rows: &[QueryResult]) -> Vec<Uuid> {
    rows.iter()
        .map(|row| row.try_get("", "id").unwrap())
        .collect()
}

fn model_ids<M>(rows: &[M], id: impl Fn(&M) -> Uuid) -> Vec<Uuid> {
    rows.iter().map(id).collect()
}

// On the connection the TenantTx used: its tenant setting is gone and the table reads empty.
// An account of the tenant with a known password hash, which the tests of the identity functions
// check against.
async fn seed_account(superuser: &mut PgConnection, tenant: Uuid) -> Uuid {
    sqlx::query_scalar(
        "insert into account (tenant_id, email, password_hash)
         values ($1, 'siti@example.test', 'current-hash') returning id",
    )
    .bind(tenant)
    .fetch_one(superuser)
    .await
    .unwrap()
}

async fn assert_session_after_release(pool: &PgPool, tx_pid: i32, context: &str) {
    let after = sqlx::query(
        "select pg_backend_pid() as pid,
                current_setting('app.tenant_id', true) as setting,
                (select count(*) from outlet) as outlets,
                (select count(*) from pg_locks
                 where locktype = 'advisory' and pid = pg_backend_pid()) as advisory_locks,
                (select count(*) from pg_listening_channels()) as channels,
                current_setting('statement_timeout') as statement_timeout,
                current_setting('idle_in_transaction_session_timeout') as idle_timeout",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(after.get::<i32, _>("pid"), tx_pid, "{context}");
    // '' is the value that makes a bare ''::uuid cast fail, so the count proves nullif works.
    assert_eq!(
        after.get::<Option<String>, _>("setting").as_deref(),
        Some(""),
        "{context}"
    );
    assert_eq!(after.get::<i64, _>("outlets"), 0, "{context}");
    assert_eq!(after.get::<i64, _>("advisory_locks"), 0, "{context}");
    assert_eq!(after.get::<i64, _>("channels"), 0, "{context}");
    // The pool's timeouts survive the reset on release.
    assert_eq!(
        after.get::<String, _>("statement_timeout"),
        "5s",
        "{context}"
    );
    assert_eq!(after.get::<String, _>("idle_timeout"), "10s", "{context}");
}

async fn backend_pid(tx: &TenantTx) -> i32 {
    tx.query_one_raw(raw("select pg_backend_pid() as pid", []))
        .await
        .unwrap()
        .unwrap()
        .try_get("", "pid")
        .unwrap()
}

#[tokio::test]
async fn migrations_rerun_as_a_no_op() {
    let test_db = TestDb::start().await;
    db::migrate(&test_db.url("lumio_owner")).await.unwrap();
}

#[tokio::test]
async fn every_table_is_tenant_scoped_with_forced_rls() {
    let test_db = TestDb::start().await;
    let mut superuser = test_db.connect("postgres").await;

    // A view or foreign table would escape row-level security, so every relation is listed.
    let tables = sqlx::query(
        "select c.relname::text as name,
                c.relkind in ('r', 'p') as is_table,
                c.relrowsecurity as enabled,
                c.relforcerowsecurity as forced,
                c.relname = 'tenant' or exists (
                    select 1 from pg_attribute a
                    where a.attrelid = c.oid and a.attname = 'tenant_id'
                      and a.atttypid = 'uuid'::regtype and a.attnotnull and not a.attisdropped
                ) as has_tenant_id,
                (select count(*) from pg_policy p
                 where p.polrelid = c.oid and p.polpermissive and p.polroles = '{0}')
                    as permissive_policies,
                (select count(*) from pg_policy p
                 where p.polrelid = c.oid and p.polroles <> '{0}'
                   and not (c.relname in ('invitation', 'device_enrolment_code', 'sync_change',
                                          'item_photo', 'photo_blob_deletion', 'device',
                                          'push_token', 'push_outbox', 'subscription',
                                          'invoice', 'invoice_line', 'outlet', 'tenant')
                            and p.polname = 'platform_read' and p.polcmd = 'r' and p.polpermissive
                            and p.polroles = array['lumio_owner'::regrole::oid]
                            and pg_get_expr(p.polqual, p.polrelid) = 'true'
                            and p.polwithcheck is null))
                    as other_policies,
                exists (
                    select 1 from pg_policy p
                    cross join lateral (select format(
                        '(%s = (NULLIF(current_setting(''app.tenant_id''::text, true), ''''::text))::uuid)',
                        case when c.relname = 'tenant' then 'id' else 'tenant_id' end
                    ) as expr) e
                    where p.polrelid = c.oid and p.polname = 'tenant_isolation' and p.polpermissive
                      and p.polcmd = '*' and p.polroles = '{0}'
                      and pg_get_expr(p.polqual, p.polrelid) = e.expr
                      and pg_get_expr(p.polwithcheck, p.polrelid) = e.expr
                ) as has_tenant_policy,
                c.relname = 'tenant' or not exists (
                    select 1 from pg_index i
                    where i.indrelid = c.oid and i.indisunique
                      and i.indkey[0] is distinct from (
                          select a.attnum from pg_attribute a
                          where a.attrelid = c.oid and a.attname = 'tenant_id' and not a.attisdropped
                      )
                ) as unique_keys_lead_with_tenant_id,
                has_table_privilege('lumio_app', c.oid, 'TRUNCATE, REFERENCES, TRIGGER')
                    as app_has_dangerous_privilege,
                c.relname::text = any($1) as is_identity,
                has_table_privilege('lumio_app', c.oid, 'SELECT, INSERT, UPDATE, DELETE')
                    or has_any_column_privilege('lumio_app', c.oid, 'SELECT, INSERT, UPDATE')
                    as app_has_any_privilege
         from pg_class c
         where c.relnamespace = 'public'::regnamespace
           and c.relkind in ('r', 'p', 'v', 'm', 'f')
           and c.relname <> '_sqlx_migrations'
         order by 1",
    )
    .bind(IDENTITY_TABLES.as_slice())
    .fetch_all(&mut superuser)
    .await
    .unwrap();

    let names: Vec<String> = tables.iter().map(|table| table.get("name")).collect();
    assert!(names.iter().any(|name| name == "tenant"), "{names:?}");
    let identity_tables = tables
        .iter()
        .filter(|table| table.get::<bool, _>("is_identity"))
        .count();
    assert_eq!(identity_tables, IDENTITY_TABLES.len(), "{names:?}");
    let mut problems = Vec::new();
    for table in &tables {
        let name: String = table.get("name");
        let mut fail = |broken: bool, what: &str| {
            if broken {
                problems.push(format!("{name}: {what}"));
            }
        };
        fail(
            !table.get::<bool, _>("is_table"),
            "not a plain or partitioned table",
        );
        // Closed to the app role altogether, which row-level security would not add.
        if table.get::<bool, _>("is_identity") {
            fail(
                table.get::<bool, _>("app_has_any_privilege")
                    || table.get::<bool, _>("app_has_dangerous_privilege"),
                "lumio_app has a privilege on it",
            );
            continue;
        }
        fail(
            !table.get::<bool, _>("enabled"),
            "row-level security not enabled",
        );
        fail(
            !table.get::<bool, _>("forced"),
            "row-level security not forced",
        );
        fail(
            !table.get::<bool, _>("has_tenant_id"),
            "no tenant_id uuid not null column",
        );
        // Permissive policies are OR-ed, so a second one would open the table. The one allowed
        // exceptions are the reads of the platform role on `invitation` and `device_enrolment_code`, which the app
        // role never uses.
        fail(
            table.get::<i64, _>("permissive_policies") != 1,
            "not exactly one permissive policy",
        );
        fail(
            table.get::<i64, _>("other_policies") != 0,
            "a policy for a role that is not a platform read of invitation or device_enrolment_code",
        );
        fail(
            !table.get::<bool, _>("has_tenant_policy"),
            "no canonical tenant_isolation policy",
        );
        // A unique key on id alone would allow a foreign key that ignores the tenant.
        fail(
            !table.get::<bool, _>("unique_keys_lead_with_tenant_id"),
            "a unique index does not start with tenant_id",
        );
        // TRUNCATE ignores row-level security.
        fail(
            table.get::<bool, _>("app_has_dangerous_privilege"),
            "lumio_app has TRUNCATE, REFERENCES or TRIGGER",
        );
    }
    assert!(problems.is_empty(), "{problems:#?}");

    let app_touches_migrations: bool = sqlx::query_scalar(
        "select has_table_privilege('lumio_app', '_sqlx_migrations', 'select, insert, update, delete, truncate')",
    )
    .fetch_one(&mut superuser)
    .await
    .unwrap();
    assert!(!app_touches_migrations);

    // Column grants keep the keys, the timestamps and the create hashes out of
    // the app's hands. A table-wide grant would pass the cross-tenant tests, because WITH CHECK also raises 42501.
    let writable_protected_columns: Vec<String> = sqlx::query_scalar(
        "select c.relname || '.' || a.attname || ' ' || p.privilege
         from pg_class c
         join pg_attribute a on a.attrelid = c.oid and a.attnum > 0 and not a.attisdropped
         cross join (values ('INSERT'), ('UPDATE')) p (privilege)
         where c.relnamespace = 'public'::regnamespace
           and c.relkind in ('r', 'p')
           and c.relname <> '_sqlx_migrations'
           and has_column_privilege('lumio_app', c.oid, a.attnum, p.privilege)
           and ((a.attname in ('created_at', 'updated_at')
                 -- The movement time is the till clock, a refund takes the server clock once its locks are held or the till clock, and `received_at` is the server's.
                 and not (c.relname in ('cash_movement', 'refund') and a.attname = 'created_at'
                          and p.privilege = 'INSERT'))
                -- Outlets, legal entities and roles get the id the client made.
                or (a.attname = 'id'
                    and not (p.privilege = 'INSERT'
                             and c.relname in ('outlet', 'legal_entity', 'role', 'staff', 'invitation', 'tender', 'discount', 'device_printer', 'category', 'item', 'modifier_group', 'modifier_option', 'recipe_version', 'shift', 'cash_movement', 'stock_movement', 'stock_receipt', 'stock_count', 'sale', 'sale_line', 'sale_tender', 'refund', 'expense')))
                -- A generated column would refuse the write anyway, and a grant on it is a mistake.
                or a.attgenerated <> ''
                or (p.privilege = 'UPDATE' and a.attname in ('tenant_id', 'create_hash')))
         order by 1",
    )
    .fetch_all(&mut superuser)
    .await
    .unwrap();
    assert!(
        writable_protected_columns.is_empty(),
        "{writable_protected_columns:#?}"
    );

    // The checks above read only the public schema, so no other schema may be open to the app.
    let other_schemas: Vec<String> = sqlx::query_scalar(
        "select nspname::text from pg_namespace
         where has_schema_privilege('lumio_app', oid, 'usage')
           and nspname not in ('public', 'pg_catalog', 'information_schema')
         order by 1",
    )
    .fetch_all(&mut superuser)
    .await
    .unwrap();
    assert!(other_schemas.is_empty(), "{other_schemas:?}");

    // A SECURITY DEFINER or app-callable function owned by lumio_owner could lift FORCE or read
    // across tenants. Only the identity_* functions may be either, and they pin their search_path.
    // The operator_* functions are definers too, but the app role cannot execute them.
    let functions = sqlx::query(
        "select p.proname::text as name, p.prosecdef as security_definer,
                has_function_privilege('lumio_app', p.oid, 'execute') as app_can_execute,
                coalesce(p.proconfig, '{}') as config,
                p.proowner::regrole::text as owner
         from pg_proc p
         where p.pronamespace = 'public'::regnamespace
         order by 1",
    )
    .fetch_all(&mut superuser)
    .await
    .unwrap();
    let names: Vec<String> = functions
        .iter()
        .map(|function| function.get("name"))
        .collect();
    assert!(
        names.iter().any(|name| name == "set_updated_at"),
        "{names:?}"
    );
    let definers: Vec<&str> = functions
        .iter()
        .filter(|function| function.get::<bool, _>("security_definer"))
        .map(|function| function.get("name"))
        .collect();
    // The query sorts by name, and `identity_` sorts before `operator_`.
    let expected: Vec<&str> = IDENTITY_FUNCTIONS
        .into_iter()
        .chain(OPERATOR_FUNCTIONS)
        .collect();
    assert_eq!(definers, expected);
    for function in &functions {
        let name: String = function.get("name");
        let is_identity = IDENTITY_FUNCTIONS.contains(&name.as_str());
        let is_definer = is_identity || OPERATOR_FUNCTIONS.contains(&name.as_str());
        assert_eq!(
            function.get::<bool, _>("security_definer"),
            is_definer,
            "{name}"
        );
        // `business_date` only reads the business day of an outlet, as the caller, so it stays
        // under row-level security.
        assert_eq!(
            function.get::<bool, _>("app_can_execute"),
            is_identity || name == "business_date",
            "{name}"
        );
        if is_definer {
            let config: Vec<String> = function.get("config");
            assert_eq!(
                config,
                ["search_path=pg_catalog, public, pg_temp"],
                "{name}"
            );
            assert_eq!(function.get::<String, _>("owner"), "lumio_owner", "{name}");
        }
    }
}

#[tokio::test]
async fn app_role_cannot_disable_or_unforce_rls() {
    let test_db = TestDb::start().await;
    let mut app = test_db.connect("lumio_app").await;
    for table in TABLES.into_iter().chain(INSERT_ONLY_TABLES) {
        for change in ["disable", "no force"] {
            let error = sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
                "alter table {table} {change} row level security"
            )))
            .execute(&mut app)
            .await
            .unwrap_err();
            assert_sqlstate(&error, "42501");
        }
    }
}

#[tokio::test]
async fn app_role_cannot_read_with_row_security_off() {
    let test_db = TestDb::start().await;
    test_db.seed("A").await;
    let mut app = test_db.connect("lumio_app").await;
    sqlx::raw_sql("set row_security = off")
        .execute(&mut app)
        .await
        .unwrap();
    let error = sqlx::raw_sql("select count(*) from outlet")
        .execute(&mut app)
        .await
        .unwrap_err();
    assert_sqlstate(&error, "42501");
}

#[tokio::test]
async fn app_role_cannot_become_the_owner() {
    let test_db = TestDb::start().await;
    let mut app = test_db.connect("lumio_app").await;
    for sql in [
        "set role lumio_owner",
        "set session authorization lumio_owner",
    ] {
        let error = sqlx::raw_sql(sql).execute(&mut app).await.unwrap_err();
        assert_sqlstate(&error, "42501");
    }
    let role = sqlx::query(
        "select rolsuper, rolbypassrls,
                exists (select 1 from pg_auth_members where member = current_user::regrole)
                    as is_member
         from pg_roles where rolname = current_user",
    )
    .fetch_one(&mut app)
    .await
    .unwrap();
    assert!(!role.get::<bool, _>("rolsuper"));
    assert!(!role.get::<bool, _>("rolbypassrls"));
    assert!(!role.get::<bool, _>("is_member"));
}

#[tokio::test]
async fn app_role_owns_nothing_and_cannot_create() {
    let test_db = TestDb::start().await;
    let mut app = test_db.connect("lumio_app").await;
    let owned: i64 = sqlx::query_scalar(
        "select count(*) from pg_shdepend where refobjid = current_user::regrole and deptype = 'o'",
    )
    .fetch_one(&mut app)
    .await
    .unwrap();
    assert_eq!(owned, 0);
    for sql in [
        "create table public.x (a int)",
        "create temp table t (a int)",
        "select lo_create(0)",
    ] {
        let error = sqlx::raw_sql(sql).execute(&mut app).await.unwrap_err();
        assert_sqlstate(&error, "42501");
    }
}

#[tokio::test]
async fn names_must_be_trimmed_printable_and_bounded() {
    let test_db = TestDb::start().await;
    let a = test_db.seed("A").await;
    // As the superuser: a CHECK constraint binds every role.
    let mut superuser = test_db.connect("postgres").await;
    let mut insert = async |table: &str, name: &str| {
        // An outlet must also say its zone, or the name check is never reached.
        let (zone_column, zone) = if table == "outlet" {
            (", time_zone", ", 'Asia/Jakarta'")
        } else {
            ("", "")
        };
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "insert into {table} (tenant_id, name{zone_column}) values ($1, $2{zone})"
        )))
        .bind(a.tenant)
        .bind(name)
        .execute(&mut superuser)
        .await
    };

    let too_long = "a".repeat(101);
    let rejected: [(&str, &[&str]); 2] = [
        (
            "display_name_check",
            &[
                " Pusat",
                "Pusat ",
                "Pu\nsat",
                "Pu\tsat",
                "\u{a0}",
                "\u{a0}Pusat",
                "Pusat\u{a0}",
                "\u{200b}",
                "Pu\u{2028}sat",
                "Pu\u{7f}sat",
                "Pu\u{85}sat",
                "Pu\u{9b}sat",
            ],
        ),
        ("outlet_name_check", &["", &too_long]),
    ];
    for (constraint, names) in rejected {
        for name in names {
            let error = insert("outlet", name).await.unwrap_err();
            assert_sqlstate(&error, "23514");
            assert_eq!(
                database_error(&error).constraint(),
                Some(constraint),
                "{name:?}"
            );
        }
    }
    for name in [
        &"a".repeat(100),
        "Warung Bu Siti, Cabang 2",
        "Toko\u{a0}Baru",
    ] {
        insert("outlet", name).await.unwrap();
    }

    let error = insert("legal_entity", &"a".repeat(201)).await.unwrap_err();
    assert_sqlstate(&error, "23514");
    assert_eq!(
        database_error(&error).constraint(),
        Some("legal_entity_name_check")
    );
    insert("legal_entity", &"a".repeat(200)).await.unwrap();
}

#[tokio::test]
async fn every_name_column_is_a_display_name_the_app_role_may_use() {
    let test_db = TestDb::start().await;
    let row = sqlx::query(
        "select (select count(*)
                 from pg_attribute a
                 join pg_class c on c.oid = a.attrelid
                 where c.relnamespace = 'public'::regnamespace and c.relname::text = any($1)
                   and a.attname = 'name' and a.atttypid = 'display_name'::regtype
                   and not a.attisdropped) as columns,
                has_type_privilege('lumio_app', 'display_name', 'usage') as app_can_use",
    )
    .bind(NAMED_TABLES.as_slice())
    .fetch_one(&mut test_db.connect("lumio_app").await)
    .await
    .unwrap();
    assert_eq!(row.get::<i64, _>("columns"), NAMED_TABLES.len() as i64);
    assert!(row.get::<bool, _>("app_can_use"));
}

#[tokio::test]
async fn parent_link_cannot_cross_tenants() {
    let test_db = TestDb::start().await;
    let a = test_db.seed("A").await;
    let b = test_db.seed("B").await;
    let database = test_db.database();
    let assert_rejected = |error: DbErr, constraint: &str| {
        let error = driver_error(&error);
        assert_sqlstate(error, "23503");
        assert_eq!(database_error(error).constraint(), Some(constraint));
    };

    // An error aborts the transaction, so each attempt gets its own.
    let tx = TenantTx::begin(&database, a.tenant).await.unwrap();
    let error = outlet::ActiveModel {
        tenant_id: Set(a.tenant),
        legal_entity_id: Set(Some(b.legal_entity)),
        name: Set("A Cabang".to_owned()),
        time_zone: Set("Asia/Jakarta".to_owned()),
        ..Default::default()
    }
    .insert(&tx)
    .await
    .unwrap_err();
    assert_rejected(error, "outlet_tenant_id_legal_entity_id_fkey");
    drop(tx);

    let tx = TenantTx::begin(&database, a.tenant).await.unwrap();
    let error = device::ActiveModel {
        tenant_id: Set(a.tenant),
        outlet_id: Set(b.outlet),
        name: Set("Kasir 2".to_owned()),
        public_key: Set(key_der(DEVICE_KEY_A)),
        device_letter: Set("B".to_owned()),
        ..Default::default()
    }
    .insert(&tx)
    .await
    .unwrap_err();
    assert_rejected(error, "device_tenant_id_outlet_id_fkey");
    drop(tx);

    let tx = TenantTx::begin(&database, a.tenant).await.unwrap();
    let mut a_outlet: outlet::ActiveModel = outlet::Entity::find_by_id((a.tenant, a.outlet))
        .one(&tx)
        .await
        .unwrap()
        .unwrap()
        .into();
    a_outlet.legal_entity_id = Set(Some(b.legal_entity));
    let error = a_outlet.update(&tx).await.unwrap_err();
    assert_rejected(error, "outlet_tenant_id_legal_entity_id_fkey");
    drop(tx);

    // As the superuser, which bypasses row-level security: the schema alone holds the link.
    let error = sqlx::query(
        "insert into device (tenant_id, outlet_id, name, public_key, device_letter)
         values ($1, $2, 'x', decode($3, 'base64'), 'B')",
    )
    .bind(a.tenant)
    .bind(b.outlet)
    .bind(DEVICE_KEY_A.trim())
    .execute(&mut test_db.connect("postgres").await)
    .await
    .unwrap_err();
    assert_sqlstate(&error, "23503");
    assert_eq!(
        database_error(&error).constraint(),
        Some("device_tenant_id_outlet_id_fkey")
    );
}

#[tokio::test]
async fn query_outside_tenant_tx_sees_no_rows() {
    let test_db = TestDb::start().await;
    let a = test_db.seed("A").await;
    test_db.seed("B").await;
    let mut app = test_db.connect("lumio_app").await;
    for table in TABLES {
        let count: i64 =
            sqlx::query_scalar(sqlx::AssertSqlSafe(format!("select count(*) from {table}")))
                .fetch_one(&mut app)
                .await
                .unwrap();
        assert_eq!(count, 0, "{table}");
    }
    let error = sqlx::query(
        "insert into outlet (tenant_id, name, time_zone) values ($1, 'x', 'Asia/Jakarta')",
    )
    .bind(a.tenant)
    .execute(&mut app)
    .await
    .unwrap_err();
    assert_sqlstate(&error, "42501");
}

#[tokio::test]
async fn seaorm_reads_see_only_the_current_tenant() {
    let test_db = TestDb::start().await;
    let a = test_db.seed("A").await;
    let b = test_db.seed("B").await;
    let database = test_db.database();

    let tx = TenantTx::begin(&database, a.tenant).await.unwrap();
    let tenants = tenant::Entity::find().all(&tx).await.unwrap();
    assert_eq!(model_ids(&tenants, |row| row.id), [a.tenant]);
    let legal_entities = legal_entity::Entity::find().all(&tx).await.unwrap();
    assert_eq!(model_ids(&legal_entities, |row| row.id), [a.legal_entity]);
    let outlets = outlet::Entity::find().all(&tx).await.unwrap();
    assert_eq!(model_ids(&outlets, |row| row.id), [a.outlet]);
    let devices = device::Entity::find().all(&tx).await.unwrap();
    assert_eq!(model_ids(&devices, |row| row.id), [a.device]);
    let subscriptions = subscription::Entity::find().all(&tx).await.unwrap();
    assert_eq!(model_ids(&subscriptions, |row| row.tenant_id), [a.tenant]);

    let b_outlets = outlet::Entity::find()
        .filter(outlet::Column::TenantId.eq(b.tenant))
        .all(&tx)
        .await
        .unwrap();
    assert!(b_outlets.is_empty());
    let b_outlet = outlet::Entity::find_by_id((b.tenant, b.outlet))
        .one(&tx)
        .await
        .unwrap();
    assert!(b_outlet.is_none());
    let b_tenant = tenant::Entity::find_by_id(b.tenant).one(&tx).await.unwrap();
    assert!(b_tenant.is_none());
    let a_outlet = outlet::Entity::find_by_id((a.tenant, a.outlet))
        .one(&tx)
        .await
        .unwrap();
    assert!(a_outlet.is_some());
}

// Exact equality throughout: a lost tenant setting returns zero rows, which must fail the test.
#[tokio::test]
async fn raw_sql_reads_see_only_the_current_tenant() {
    let test_db = TestDb::start().await;
    let a = test_db.seed("A").await;
    let b = test_db.seed("B").await;
    let database = test_db.database();

    let tx = TenantTx::begin(&database, a.tenant).await.unwrap();
    let outlets = tx
        .query_all_raw(raw("select id from outlet", []))
        .await
        .unwrap();
    assert_eq!(uuids(&outlets), [a.outlet]);
    let devices = tx
        .query_all_raw(raw(
            "select d.id from device d
             join outlet o on o.tenant_id = d.tenant_id and o.id = d.outlet_id",
            [],
        ))
        .await
        .unwrap();
    assert_eq!(uuids(&devices), [a.device]);
    let subscriptions = tx
        .query_all_raw(raw("select tenant_id as id from subscription", []))
        .await
        .unwrap();
    assert_eq!(uuids(&subscriptions), [a.tenant]);
    let b_subscriptions = tx
        .query_all_raw(raw(
            "select tenant_id as id from subscription where tenant_id = $1",
            [b.tenant.into()],
        ))
        .await
        .unwrap();
    assert!(b_subscriptions.is_empty());
    let b_legal_entities = tx
        .query_all_raw(raw(
            "select id from legal_entity where tenant_id = $1",
            [b.tenant.into()],
        ))
        .await
        .unwrap();
    assert!(b_legal_entities.is_empty());

    for (table, own) in [
        ("role", a.role),
        ("staff", a.staff),
        ("audit_event", a.audit_event),
        ("tender", a.tender),
        ("discount", a.discount),
        ("device_printer", a.printer),
        ("category", a.category),
        ("item", a.item),
        ("modifier_group", a.modifier_group),
        ("modifier_option", a.modifier_option),
        ("recipe_version", a.recipe_version),
        ("shift", a.shift),
        ("cash_movement", a.cash_movement),
        ("shift_orphan_op", a.shift_orphan_op),
        ("stock_movement", a.stock_movement),
        ("stock_receipt", a.stock_receipt),
        ("stock_count", a.stock_count),
        ("sale", a.sale),
        ("sale_line", a.sale_line),
        ("sale_tender", a.sale_tender),
        ("refund", a.refund),
        ("push_token", a.push_token),
        ("invoice", a.invoice),
        ("expense", a.expense),
    ] {
        let rows = tx
            .query_all_raw(raw(&format!("select id from {table}"), []))
            .await
            .unwrap();
        assert_eq!(uuids(&rows), [own], "{table}");
        let others = tx
            .query_all_raw(raw(
                &format!("select id from {table} where tenant_id = $1"),
                [b.tenant.into()],
            ))
            .await
            .unwrap();
        assert!(others.is_empty(), "{table}");
    }

    // These have no id of their own, so each names the column that holds one.
    for (table, column, own) in [
        ("outlet_business_day", "outlet_id", a.outlet),
        ("staff_outlet", "staff_id", a.staff),
        ("tenant_change_seq", "tenant_id", a.tenant),
        ("sync_change", "record_id", a.outlet),
        ("sync_operation", "device_id", a.device),
        ("outlet_tender", "tender_id", a.tender),
        ("bill_settings", "tenant_id", a.tenant),
        ("outlet_bill_settings", "outlet_id", a.outlet),
        ("receipt_settings", "outlet_id", a.outlet),
        ("item_unavailable_outlet", "item_id", a.item),
        ("modifier_option_ingredient", "option_id", a.modifier_option),
        ("item_modifier_group", "item_id", a.item),
        ("recipe_line", "recipe_version_id", a.recipe_version),
        ("stock_level", "item_id", a.item),
        ("stock_count_line", "stock_count_id", a.stock_count),
        ("sale_line_modifier", "sale_line_id", a.sale_line),
        ("sale_line_discount", "sale_line_id", a.sale_line),
        ("sale_tax", "sale_id", a.sale),
        ("refund_line", "refund_id", a.refund),
        ("daily_sales_rollup", "outlet_id", a.outlet),
        ("daily_item_sales_rollup", "item_id", a.item),
        ("push_outbox", "push_token_id", a.push_token),
        ("invoice_line", "invoice_id", a.invoice),
    ] {
        let rows = tx
            .query_all_raw(raw(&format!("select {column} as id from {table}"), []))
            .await
            .unwrap();
        assert_eq!(uuids(&rows), [own], "{table}");
        let others = tx
            .query_all_raw(raw(
                &format!("select {column} as id from {table} where tenant_id = $1"),
                [b.tenant.into()],
            ))
            .await
            .unwrap();
        assert!(others.is_empty(), "{table}");
    }
}

#[tokio::test]
async fn a_snapshot_transaction_reads_one_state_and_writes_nothing() {
    let test_db = TestDb::start().await;
    let a = test_db.seed("A").await;
    let database = test_db.database();
    let mut superuser = test_db.connect("postgres").await;
    let tenders = || raw("select count(*) as id from tender", []);
    let count = |rows: Vec<QueryResult>| rows[0].try_get::<i64>("", "id").unwrap();

    let snapshot = TenantTx::begin_snapshot(&database, a.tenant).await.unwrap();
    let before = count(snapshot.query_all_raw(tenders()).await.unwrap());
    // Another connection commits a tender after the first read of the snapshot.
    sqlx::query("insert into tender (tenant_id, kind, name) values ($1, 'edc_card', 'EDC')")
        .bind(a.tenant)
        .execute(&mut superuser)
        .await
        .unwrap();
    assert_eq!(
        count(snapshot.query_all_raw(tenders()).await.unwrap()),
        before
    );
    // The transaction is read only, whatever the role may write.
    let error = snapshot
        .execute_raw(raw("delete from tender", []))
        .await
        .unwrap_err();
    assert_sqlstate(driver_error(&error), "25006");
    drop(snapshot);

    let tx = TenantTx::begin(&database, a.tenant).await.unwrap();
    assert_eq!(
        count(tx.query_all_raw(tenders()).await.unwrap()),
        before + 1
    );
}

#[tokio::test]
async fn the_quarantine_keys_are_readable_for_the_current_tenant_and_the_operation_is_not() {
    let test_db = TestDb::start().await;
    let a = test_db.seed("A").await;
    test_db.seed("B").await;
    let database = test_db.database();

    let tx = TenantTx::begin(&database, a.tenant).await.unwrap();
    let rows = tx
        .query_all_raw(raw(
            "select tenant_id as id, outlet_id, op_created_at, received_at, device_id, created_epoch,
                    sequence, op_id, payload_hash, stored_bytes
             from sync_quarantine",
            [],
        ))
        .await
        .unwrap();
    assert_eq!(uuids(&rows), [a.tenant]);
    assert_eq!(
        rows[0].try_get::<Option<Uuid>>("", "outlet_id").unwrap(),
        Some(a.outlet)
    );
    // The seed names no hash, as a binary from before the column does, and still counts.
    assert_eq!(
        rows[0]
            .try_get::<Option<Vec<u8>>>("", "payload_hash")
            .unwrap(),
        None
    );
    assert_eq!(rows[0].try_get::<i32>("", "stored_bytes").unwrap(), 1024);
    drop(tx);

    for sql in [
        "select operation from sync_quarantine",
        "select code from sync_quarantine",
        "select field from sync_quarantine",
        "select op_type from sync_quarantine",
        "select record_id from sync_quarantine",
        "select solved_at from sync_quarantine",
        "select * from sync_quarantine",
    ] {
        let tx = TenantTx::begin(&database, a.tenant).await.unwrap();
        assert_denied(tx.query_all_raw(raw(sql, [])).await.unwrap_err());
    }
}

#[tokio::test]
async fn inserts_for_another_tenant_are_rejected() {
    let test_db = TestDb::start().await;
    let a = test_db.seed("A").await;
    let b = test_db.seed("B").await;
    let database = test_db.database();

    // An error aborts the transaction, so each attempt gets its own.
    let tx = TenantTx::begin(&database, a.tenant).await.unwrap();
    let legal_entity = legal_entity::ActiveModel {
        tenant_id: Set(b.tenant),
        name: Set("PT Lain".to_owned()),
        ..Default::default()
    };
    assert_denied(legal_entity.insert(&tx).await.unwrap_err());
    drop(tx);

    let tx = TenantTx::begin(&database, a.tenant).await.unwrap();
    let outlet = outlet::ActiveModel {
        tenant_id: Set(b.tenant),
        name: Set("B Cabang".to_owned()),
        time_zone: Set("Asia/Jakarta".to_owned()),
        ..Default::default()
    };
    assert_denied(outlet.insert(&tx).await.unwrap_err());
    drop(tx);

    let tx = TenantTx::begin(&database, a.tenant).await.unwrap();
    let device = device::ActiveModel {
        tenant_id: Set(b.tenant),
        outlet_id: Set(b.outlet),
        name: Set("Kasir 2".to_owned()),
        public_key: Set(key_der(DEVICE_KEY_A)),
        device_letter: Set("B".to_owned()),
        ..Default::default()
    };
    assert_denied(device.insert(&tx).await.unwrap_err());
    drop(tx);

    let audit_event = "insert into audit_event
            (tenant_id, actor_staff_id, action, entity_type, entity_id)
         values ($1, $2, 'tenant.update', 'tenant', $1)";
    let tx = TenantTx::begin(&database, a.tenant).await.unwrap();
    let error = tx
        .execute_raw(raw(audit_event, [b.tenant.into(), b.staff.into()]))
        .await
        .unwrap_err();
    assert_denied(error);
    drop(tx);

    for sql in [
        "insert into outlet_business_day
             (tenant_id, outlet_id, effective_from, time_zone, business_day_cutoff)
         values ($1, $2, now(), 'Asia/Jakarta', '00:00')",
        "insert into staff_outlet (tenant_id, staff_id, outlet_id) values ($1, $3, $2)",
        "insert into tenant_change_seq (tenant_id, v) values ($1, 1)",
        "insert into sync_change (tenant_id, entity, record_id, scope_outlet_id, action, version)
         values ($1, 'outlet', $2, $2, 'upsert', 2)",
        "insert into sync_operation
             (tenant_id, device_id, created_epoch, sequence, op_id, payload_hash, outcome)
         values ($1, gen_random_uuid(), gen_random_uuid(), 1, gen_random_uuid(),
                 decode(repeat('00', 32), 'hex'), 'applied')",
        "insert into sync_quarantine
             (tenant_id, device_id, created_epoch, sequence, op_id, code, operation)
         values ($1, gen_random_uuid(), 'x', 1, gen_random_uuid(), 'E-200003', '{}')",
        "insert into tender (tenant_id, kind, name) values ($1, 'edc_card', 'EDC')",
        "insert into discount (tenant_id, id, name, kind, percent_bp, scope, create_hash)
         values ($1, gen_random_uuid(), 'Staff', 'percent', 1000, 'line',
                 decode(repeat('00', 32), 'hex'))",
        "insert into outlet_tender (tenant_id, outlet_id, tender_id, position)
         values ($1, $2, gen_random_uuid(), 1)",
        "insert into outlet_bill_settings (tenant_id, outlet_id) values ($1, $2)",
        "insert into receipt_settings (tenant_id, outlet_id) values ($1, $2)",
        "insert into device_printer
             (tenant_id, id, device_id, name, connection, address, create_hash)
         values ($1, gen_random_uuid(), gen_random_uuid(), 'Kasir', 'usb', 'usb-1',
                 decode(repeat('00', 32), 'hex'))",
        "insert into category (tenant_id, id, name, sort_order, create_hash)
         values ($1, gen_random_uuid(), 'Makanan', 1, decode(repeat('00', 32), 'hex'))",
        "insert into item (tenant_id, id, name, price, unit, is_stocked, is_active, create_hash)
         values ($1, gen_random_uuid(), 'Roti', 8000, 'pcs', true, true,
                 decode(repeat('00', 32), 'hex'))",
        "insert into item_unavailable_outlet (tenant_id, item_id, outlet_id)
         values ($1, gen_random_uuid(), $2)",
        "insert into modifier_group
             (tenant_id, id, name, min_choices, max_choices, is_active, create_hash)
         values ($1, gen_random_uuid(), 'Gula', 0, 1, true, decode(repeat('00', 32), 'hex'))",
        "insert into modifier_option (tenant_id, group_id, name, price_delta, is_active, position)
         values ($1, gen_random_uuid(), 'Kecil', 0, true, 0)",
        "insert into modifier_option_ingredient (tenant_id, option_id, ingredient_id, quantity_milli)
         values ($1, gen_random_uuid(), gen_random_uuid(), 1)",
        "insert into item_modifier_group (tenant_id, item_id, modifier_group_id, position)
         values ($1, gen_random_uuid(), gen_random_uuid(), 0)",
        "insert into recipe_version (tenant_id, id, item_id, version_number, create_hash)
         values ($1, gen_random_uuid(), gen_random_uuid(), 1, decode(repeat('00', 32), 'hex'))",
        "insert into recipe_line (tenant_id, recipe_version_id, ingredient_id, quantity_milli)
         values ($1, gen_random_uuid(), gen_random_uuid(), 1)",
        "insert into shift
             (tenant_id, id, outlet_id, device_id, business_date, opened_at, opened_by, opening_float)
         values ($1, gen_random_uuid(), $2, gen_random_uuid(), date '2026-12-20', now(), $3, 0)",
        "insert into cash_movement (tenant_id, id, shift_id, kind, amount, created_by, created_at)
         values ($1, gen_random_uuid(), gen_random_uuid(), 'pay_in', 1, $3, now())",
        "insert into shift_orphan_op
             (tenant_id, op_id, device_id, outlet_id, shift_id, op_type, payload)
         values ($1, gen_random_uuid(), gen_random_uuid(), $2, gen_random_uuid(), 'shift.close',
                 '{}')",
        "insert into stock_level (tenant_id, outlet_id, item_id)
         values ($1, $2, gen_random_uuid())",
        "insert into stock_receipt (tenant_id, id, outlet_id, staff_id, create_hash)
         values ($1, gen_random_uuid(), $2, $3, decode(repeat('00', 32), 'hex'))",
        "insert into stock_movement
             (tenant_id, outlet_id, item_id, type, quantity_delta_milli, unit_cost_e4,
              average_cost_after_e4, is_negative_after, occurred_at, business_date)
         values ($1, $2, gen_random_uuid(), 'goods_in', 1, 0, 0, false, now(), date '2026-12-20')",
        "insert into stock_count
             (tenant_id, id, outlet_id, counted_by, counted_at, business_date,
              total_difference_cost_e4, pending_device_count, create_hash)
         values ($1, gen_random_uuid(), $2, $3, now(), date '2026-12-20', 0, 0,
                 decode(repeat('00', 32), 'hex'))",
        "insert into stock_count_line
             (tenant_id, stock_count_id, item_id, item_name, expected_milli, counted_milli,
              difference_milli, difference_cost_e4)
         values ($1, gen_random_uuid(), gen_random_uuid(), 'Item', 0, 0, 0, 0)",
        "insert into sale
             (tenant_id, id, outlet_id, device_id, shift_id, staff_id, sold_at, business_date,
              order_number, receipt_number, is_tax_inclusive, items_amount, discount_amount,
              tax_amount, total_amount, change_amount, payload_hash)
         values ($1, gen_random_uuid(), $2, gen_random_uuid(), gen_random_uuid(), $3, now(),
                 date '2026-12-20', 'A-001', 'R-001', false, 0, 0, 0, 0, 0,
                 decode(repeat('00', 32), 'hex'))",
        "insert into sale_line
             (tenant_id, sale_id, id, position, item_id, item_name, quantity, list_unit_price,
              line_amount, net_amount, total_amount)
         values ($1, gen_random_uuid(), gen_random_uuid(), 1, gen_random_uuid(), 'Item', 1, 0, 0,
                 0, 0)",
        "insert into sale_line_modifier
             (tenant_id, sale_id, sale_line_id, ordinal, modifier_id, modifier_group_id, name,
              price_delta, ingredient_deltas)
         values ($1, gen_random_uuid(), gen_random_uuid(), 0, gen_random_uuid(),
                 gen_random_uuid(), 'Besar', 0, '[]')",
        "insert into sale_line_discount
             (tenant_id, sale_id, sale_line_id, ordinal, application_id, name, kind, scope,
              origin, amount)
         values ($1, gen_random_uuid(), gen_random_uuid(), 0, gen_random_uuid(), 'Member',
                 'amount', 'line', 'preset', 0)",
        "insert into sale_tax (tenant_id, sale_id, ordinal, tax_type, rate_bp, base_amount, amount)
         values ($1, gen_random_uuid(), 0, 'pbjt', 1000, 0, 0)",
        "insert into sale_tender
             (tenant_id, sale_id, id, position, tender_id, kind, name, amount)
         values ($1, gen_random_uuid(), gen_random_uuid(), 0, gen_random_uuid(), 'cash', 'Tunai',
                 0)",
        "insert into refund
             (tenant_id, id, sale_id, outlet_id, business_date, created_at, reason, tender_id, kind,
              total_amount, tax_amount, staff_id, staff_name, create_hash)
         values ($1, gen_random_uuid(), gen_random_uuid(), $2, date '2026-12-20', now(),
                 'wrong_item', gen_random_uuid(), 'bank_transfer', 0, 0, $3, 'Dewi',
                 decode(repeat('00', 32), 'hex'))",
        "insert into refund_line
             (tenant_id, refund_id, sale_id, sale_line_id, quantity, amount, tax_amount,
              stock_action)
         values ($1, gen_random_uuid(), gen_random_uuid(), gen_random_uuid(), 1, 0, 0, 'waste')",
        "insert into expense
             (tenant_id, id, outlet_id, business_date, kind, amount, create_hash)
         values ($1, gen_random_uuid(), $2, date '2026-12-20', 'rent', 1,
                 decode(repeat('00', 32), 'hex'))",
    ] {
        let tx = TenantTx::begin(&database, a.tenant).await.unwrap();
        let error = tx
            .execute_raw(raw(sql, [b.tenant.into(), b.outlet.into(), b.staff.into()]))
            .await
            .unwrap_err();
        assert_denied(error);
    }

    // execute_unprepared takes no parameters, so the id is part of the SQL.
    let tx = TenantTx::begin(&database, a.tenant).await.unwrap();
    let error = tx
        .execute_unprepared(&format!(
            "insert into legal_entity (tenant_id, name) values ('{}', 'PT Lain')",
            b.tenant
        ))
        .await
        .unwrap_err();
    assert_denied(error);
    drop(tx);

    let tx = TenantTx::begin(&database, a.tenant).await.unwrap();
    let inserted = legal_entity::ActiveModel {
        tenant_id: Set(a.tenant),
        name: Set("PT A Dua".to_owned()),
        ..Default::default()
    }
    .insert(&tx)
    .await
    .unwrap();
    tx.execute_raw(raw(audit_event, [a.tenant.into(), a.staff.into()]))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(inserted.id.get_version_num(), 7);
    assert_eq!(inserted.created_at, inserted.updated_at);
}

// A role and a staff profile are written by their routes within the columns they own, and the
// audit log is append only, so the app role has no more than a read and an insert there.
#[tokio::test]
async fn the_app_role_cannot_write_beyond_its_columns_or_edit_the_audit_log() {
    let test_db = TestDb::start().await;
    let a = test_db.seed("A").await;
    let database = test_db.database();

    for sql in [
        // The Owner flag is written by the sign-up function only.
        "insert into role (tenant_id, name, is_owner, permissions) values ($1, 'X', false, '{}')",
        "update role set is_owner = false",
        "update role set id = gen_random_uuid()",
        "update role set tenant_id = tenant_id",
        "update role set create_hash = null",
        "update role set created_at = now()",
        // A profile is linked to an account by a function, never by a route.
        "insert into staff (tenant_id, name, role_id, has_all_outlets, account_id)
         values ($1, 'X', $2, true, null)",
        "update staff set account_id = null",
        "update staff set id = gen_random_uuid()",
        "update staff set tenant_id = tenant_id",
        "update staff set create_hash = null",
        "update staff set created_at = now()",
        "truncate role",
        "update audit_event set action = 'x'",
        "delete from audit_event",
        "truncate audit_event",
        // The change log is written by the stamp of a route: it keeps its rows, and a record keeps
        // its key and its entity.
        "delete from sync_change",
        "truncate sync_change",
        "update sync_change set tenant_id = tenant_id",
        "update sync_change set entity = 'role'",
        "update sync_change set record_id = record_id",
        "update sync_change set scope_outlet_id = scope_outlet_id",
        "delete from tenant_change_seq",
        "truncate tenant_change_seq",
        "update tenant_change_seq set tenant_id = tenant_id",
        // Only the purge moves the horizon, and it runs as the definer.
        "update tenant_change_seq set purged_through = 1",
        // A processed operation is never changed or removed, and a quarantined one is never read
        // back by the app: it is read through the logs.
        "delete from sync_operation",
        "truncate sync_operation",
        "update sync_operation set outcome = 'applied'",
        "update sync_operation set op_id = op_id",
        "update sync_operation set received_at = now()",
        "insert into sync_operation (tenant_id, device_id, created_epoch, sequence, op_id,
             payload_hash, outcome, received_at)
         select tenant_id, device_id, created_epoch, 9, gen_random_uuid(), payload_hash, 'applied',
                now()
         from sync_operation",
        "select * from sync_quarantine",
        "update sync_quarantine set code = 'E-200003'",
        "update sync_quarantine set solved_at = now()",
        "insert into sync_quarantine
             (tenant_id, device_id, created_epoch, sequence, op_id, code, operation, solved_at)
         select tenant_id, id, 'x', 1, gen_random_uuid(), 'E-200003', '{}', now() from device",
        "delete from sync_quarantine",
        "truncate sync_quarantine",
        "insert into sync_quarantine
             (tenant_id, id, device_id, created_epoch, sequence, op_id, code, operation)
         select tenant_id, gen_random_uuid(), id, 'x', 1, gen_random_uuid(), 'E-200003', '{}'
         from device",
        // The cash tender and the bill settings are made by sign-up. A tender keeps its kind, its
        // key and its hash, and is never deleted, because an old sale names it.
        "insert into bill_settings (tenant_id) values ($1)",
        "delete from bill_settings",
        "truncate bill_settings",
        "update bill_settings set tenant_id = tenant_id",
        "update bill_settings set updated_at = now()",
        "update tender set kind = 'cash'",
        "update tender set id = gen_random_uuid()",
        "update tender set tenant_id = tenant_id",
        "update tender set create_hash = null",
        "update tender set created_at = now()",
        "delete from tender",
        "truncate tender",
        // A discount keeps its kind, its key and its hash, and is never deleted, because an old
        // sale names it.
        "update discount set kind = 'amount'",
        "update discount set id = gen_random_uuid()",
        "update discount set tenant_id = tenant_id",
        "update discount set create_hash = decode(repeat('01', 32), 'hex')",
        "update discount set created_at = now()",
        "delete from discount",
        "truncate discount",
        // A category and an item keep their key and their hash and are never deleted, because an
        // old sale names its items. The set of outlets of an item is replaced by delete and insert.
        "update category set id = gen_random_uuid()",
        "update category set tenant_id = tenant_id",
        "update category set create_hash = decode(repeat('01', 32), 'hex')",
        "update category set created_at = now()",
        "delete from category",
        "truncate category",
        "update item set id = gen_random_uuid()",
        "update item set tenant_id = tenant_id",
        "update item set create_hash = decode(repeat('01', 32), 'hex')",
        "update item set created_at = now()",
        "delete from item",
        "truncate item",
        "update item_unavailable_outlet set outlet_id = outlet_id",
        "truncate item_unavailable_outlet",
        // A group keeps its key and its hash and is never deleted, and an option keeps its id and
        // its group and is archived and never deleted, because an old sale names them. The deltas of
        // an option and the groups of an item are replaced by delete and insert.
        "update modifier_group set id = gen_random_uuid()",
        "update modifier_group set tenant_id = tenant_id",
        "update modifier_group set create_hash = decode(repeat('01', 32), 'hex')",
        "update modifier_group set created_at = now()",
        "delete from modifier_group",
        "truncate modifier_group",
        "update modifier_option set id = gen_random_uuid()",
        "update modifier_option set tenant_id = tenant_id",
        "update modifier_option set group_id = group_id",
        "delete from modifier_option",
        "truncate modifier_option",
        "update modifier_option_ingredient set quantity_milli = 1",
        "update modifier_option_ingredient set ingredient_id = ingredient_id",
        "truncate modifier_option_ingredient",
        "update item_modifier_group set position = 1",
        "update item_modifier_group set modifier_group_id = modifier_group_id",
        "truncate item_modifier_group",
        // A recipe version and its lines are never changed or deleted, because a sale line names the
        // version of its time. The time of the version is the server's.
        "update recipe_version set version_number = 9",
        "update recipe_version set valid_from = now()",
        "update recipe_version set item_id = item_id",
        "update recipe_version set id = gen_random_uuid()",
        "update recipe_version set tenant_id = tenant_id",
        "update recipe_version set create_hash = decode(repeat('01', 32), 'hex')",
        "delete from recipe_version",
        "truncate recipe_version",
        "insert into recipe_version
             (tenant_id, id, item_id, version_number, valid_from, create_hash)
         select tenant_id, gen_random_uuid(), item_id, 5, now(), create_hash from recipe_version",
        "update recipe_line set quantity_milli = 1",
        "update recipe_line set ingredient_id = ingredient_id",
        "delete from recipe_line",
        "truncate recipe_line",
        // The server sets the upload, the time and the try count of a photo, and only the job
        // that makes the thumbnails writes the status and the size. A cleanup row keeps its time.
        "update item_photo set attempts = 0",
        "update item_photo set next_attempt_at = now()",
        "update item_photo set upload_id = gen_random_uuid()",
        "update item_photo set uploaded_at = now()",
        "update item_photo set content_type = 'image/jpeg'",
        "update item_photo set item_id = item_id",
        "update item_photo set tenant_id = tenant_id",
        "insert into item_photo (tenant_id, item_id, upload_id, content_type, status)
         select tenant_id, id, gen_random_uuid(), 'image/png', 'ready' from item",
        "insert into item_photo (tenant_id, item_id, upload_id, content_type, attempts)
         select tenant_id, id, gen_random_uuid(), 'image/png', 9 from item",
        "truncate item_photo",
        "update photo_blob_deletion set due_at = now()",
        "update photo_blob_deletion set upload_id = gen_random_uuid()",
        "update photo_blob_deletion set item_id = item_id",
        "insert into photo_blob_deletion (tenant_id, item_id, upload_id, due_at)
         select tenant_id, id, gen_random_uuid(), now() from item",
        "truncate photo_blob_deletion",
        // A token keeps its key and its family, and the server sets the time it was stored. An
        // alert keeps its token and its kind, and only the sender moves its retry.
        "update push_token set family_id = family_id",
        "update push_token set id = gen_random_uuid()",
        "update push_token set tenant_id = tenant_id",
        "insert into push_token (tenant_id, family_id, staff_id, token, registered_at)
         select tenant_id, gen_random_uuid(), staff_id, 'x', now() from push_token",
        "truncate push_token",
        "update push_outbox set created_at = now()",
        "update push_outbox set alert_type = 'low_stock'",
        "update push_outbox set push_token_id = push_token_id",
        "update push_outbox set id = gen_random_uuid()",
        "insert into push_outbox (tenant_id, push_token_id, alert_type, attempts)
         select tenant_id, push_token_id, 'low_stock', 9 from push_outbox",
        "insert into push_outbox (tenant_id, push_token_id, alert_type, next_attempt_at)
         select tenant_id, push_token_id, 'low_stock', now() + interval '1 day' from push_outbox",
        "truncate push_outbox",
        // A shift keeps its key, its till, its day and its opening, and a till never deletes one.
        "update shift set id = gen_random_uuid()",
        "update shift set tenant_id = tenant_id",
        "update shift set outlet_id = outlet_id",
        "update shift set device_id = device_id",
        "update shift set business_date = business_date",
        "update shift set opened_at = now()",
        "update shift set open_received_at = now()",
        "update shift set opened_by = opened_by",
        "update shift set opening_float = 1",
        "delete from shift",
        "truncate shift",
        // A movement is never changed or deleted, and the server sets the time it arrived.
        "update cash_movement set amount = 1",
        "update cash_movement set reason = reason",
        "update cash_movement set shift_id = shift_id",
        "update cash_movement set received_at = now()",
        "delete from cash_movement",
        "truncate cash_movement",
        "insert into cash_movement
             (tenant_id, id, shift_id, kind, amount, created_by, created_at, received_at)
         select tenant_id, gen_random_uuid(), id, 'pay_in', 1, $3, now(), now() from shift",
        // A kept operation is never changed, and the server sets its id.
        "update shift_orphan_op set payload = '{}'",
        "update shift_orphan_op set shift_id = shift_id",
        "delete from shift_orphan_op",
        "truncate shift_orphan_op",
        "insert into shift_orphan_op
             (tenant_id, id, op_id, device_id, outlet_id, shift_id, op_type, payload)
         select tenant_id, gen_random_uuid(), gen_random_uuid(), id, outlet_id, gen_random_uuid(),
                'shift.close', '{}'
         from device",
        // A sale and its parts are written once and never deleted. The server sets the time it
        // arrived, and only a refund moves its status after it is stored. The fee of a payment is
        // zero.
        "update sale set total_amount = 1",
        "update sale set payload_hash = payload_hash",
        "update sale set received_at = now()",
        "update sale set shift_id = shift_id",
        "update sale set id = gen_random_uuid()",
        "update sale set tenant_id = tenant_id",
        "delete from sale",
        "truncate sale",
        "insert into sale
             (tenant_id, id, outlet_id, device_id, shift_id, staff_id, sold_at, business_date,
              order_number, receipt_number, is_tax_inclusive, items_amount, discount_amount,
              tax_amount, total_amount, change_amount, payload_hash, status)
         select tenant_id, gen_random_uuid(), outlet_id, device_id, shift_id, staff_id, sold_at,
                business_date, 'x', 'y', false, 0, 0, 0, 0, 0, payload_hash, 'refunded'
         from sale",
        "insert into sale
             (tenant_id, id, outlet_id, device_id, shift_id, staff_id, sold_at, business_date,
              received_at, order_number, receipt_number, is_tax_inclusive, items_amount,
              discount_amount, tax_amount, total_amount, change_amount, payload_hash)
         select tenant_id, gen_random_uuid(), outlet_id, device_id, shift_id, staff_id, sold_at,
                business_date, now(), 'x', 'y', false, 0, 0, 0, 0, 0, payload_hash
         from sale",
        "update sale_line set quantity = 9",
        "update sale_line set cost_e4 = 1",
        "update sale_line set is_pass_through = true",
        "delete from sale_line",
        "truncate sale_line",
        "update sale_line_modifier set price_delta = 1",
        "delete from sale_line_modifier",
        "truncate sale_line_modifier",
        "update sale_line_discount set amount = 1",
        "delete from sale_line_discount",
        "truncate sale_line_discount",
        "update sale_tax set amount = 1",
        "delete from sale_tax",
        "truncate sale_tax",
        // A refund is written once, with its lines, and the sale and shift counters are the only
        // rows that follow it.
        "update refund set total_amount = 1",
        "update refund set note = 'x'",
        "update refund set created_at = now()",
        "update refund set flags = '{}'",
        "delete from refund",
        "truncate refund",
        "update refund_line set amount = 1",
        "update refund_line set stock_action = 'waste'",
        "update refund_line set counted_amount = 0",
        "delete from refund_line",
        "truncate refund_line",
        "update sale_line set refunded_amount = 1, total_amount = 1",
        "update shift set cash_refunds = 1, opening_float = 1",
        "update sale_tender set amount = 1",
        "delete from sale_tender",
        "truncate sale_tender",
        "insert into sale_tender
             (tenant_id, sale_id, id, position, tender_id, kind, name, amount, fee_amount)
         select tenant_id, sale_id, gen_random_uuid(), 1, tender_id, kind, name, amount, 5
         from sale_tender",
        // A selection is replaced as a whole, and an override row is made with its outlet.
        "update outlet_tender set position = 1",
        "update outlet_tender set outlet_id = outlet_id",
        "truncate outlet_tender",
        "insert into outlet_bill_settings (tenant_id, outlet_id, pbjt_rate_bp)
         select tenant_id, id, 100 from outlet",
        "update outlet_bill_settings set outlet_id = outlet_id",
        "update outlet_bill_settings set updated_at = now()",
        "delete from outlet_bill_settings",
        "truncate outlet_bill_settings",
        // A receipt settings row is made with its outlet and keeps it, and the time is the server's.
        "insert into receipt_settings (tenant_id, outlet_id, paper_width)
         select tenant_id, id, 'mm80' from outlet",
        "update receipt_settings set outlet_id = outlet_id",
        "update receipt_settings set tenant_id = tenant_id",
        "update receipt_settings set updated_at = now()",
        "delete from receipt_settings",
        "truncate receipt_settings",
        // A printer keeps its key, its device and its hash, and the time is the server's.
        "update device_printer set id = gen_random_uuid()",
        "update device_printer set tenant_id = tenant_id",
        "update device_printer set device_id = device_id",
        "update device_printer set create_hash = decode(repeat('01', 32), 'hex')",
        "update device_printer set created_at = now()",
        "update device_printer set updated_at = now()",
        "truncate device_printer",
        // A level starts at zero and its writers name the columns they own, a movement is never
        // changed or deleted, and the server sets the time. The generated columns follow the
        // level on their own.
        "update stock_level set updated_at = now()",
        "update stock_level set tenant_id = tenant_id",
        "update stock_level set outlet_id = outlet_id",
        "update stock_level set item_id = item_id",
        "insert into stock_level (tenant_id, outlet_id, item_id, on_hand_milli)
         select tenant_id, outlet_id, gen_random_uuid(), 5 from stock_level",
        "insert into stock_level (tenant_id, outlet_id, item_id, low_stock_threshold_milli)
         select tenant_id, outlet_id, gen_random_uuid(), 5 from stock_level",
        "delete from stock_level",
        "truncate stock_level",
        "update stock_movement set quantity_delta_milli = 1",
        "update stock_movement set note = 'x'",
        "update stock_movement set id = id",
        "delete from stock_movement",
        "truncate stock_movement",
        "insert into stock_movement
             (tenant_id, outlet_id, item_id, type, quantity_delta_milli, unit_cost_e4,
              average_cost_after_e4, is_negative_after, occurred_at, business_date, created_at)
         select tenant_id, outlet_id, item_id, 'goods_in', 1, 0, 0, false, now(),
                date '2026-12-20', now()
         from stock_level",
        "update stock_receipt set outlet_id = outlet_id",
        "update stock_receipt set create_hash = decode(repeat('01', 32), 'hex')",
        "delete from stock_receipt",
        "truncate stock_receipt",
        "insert into stock_receipt (tenant_id, id, outlet_id, staff_id, create_hash, created_at)
         select tenant_id, gen_random_uuid(), outlet_id, staff_id, create_hash, now()
         from stock_receipt",
        // A count and its lines are final: they are never changed or deleted, and the server sets
        // the time of the header.
        "update stock_count set name = 'x'",
        "update stock_count set total_difference_cost_e4 = 1",
        "update stock_count set pending_device_count = 1",
        "update stock_count set create_hash = decode(repeat('01', 32), 'hex')",
        "delete from stock_count",
        "truncate stock_count",
        "insert into stock_count
             (tenant_id, id, outlet_id, counted_by, counted_at, business_date,
              total_difference_cost_e4, pending_device_count, create_hash, created_at)
         select tenant_id, gen_random_uuid(), outlet_id, counted_by, counted_at, business_date, 0, 0,
                create_hash, now()
         from stock_count",
        "update stock_count_line set counted_milli = 1",
        "update stock_count_line set item_name = 'x'",
        "delete from stock_count_line",
        "truncate stock_count_line",
        // The server sets the id and the time.
        "insert into audit_event (tenant_id, id, actor_staff_id, action, entity_type, entity_id)
         values ($1, gen_random_uuid(), $3, 'x', 'tenant', $1)",
        "insert into audit_event (tenant_id, at, actor_staff_id, action, entity_type, entity_id)
         values ($1, now(), $3, 'x', 'tenant', $1)",
    ] {
        let tx = TenantTx::begin(&database, a.tenant).await.unwrap();
        let error = tx
            .execute_raw(raw(sql, [a.tenant.into(), a.role.into(), a.staff.into()]))
            .await
            .unwrap_err();
        assert_denied(error);
    }

    // The flags are the one thing of a sale that changes after it is stored: the stock step of the
    // ingest sets them when the ledger cannot hold the deduction. Only the sale of the tenant of
    // the transaction is reached.
    test_db.seed("B").await;
    let tx = TenantTx::begin(&database, a.tenant).await.unwrap();
    let updated = tx
        .execute_raw(raw(
            "update sale set flags = '{totals_mismatch}', flag_reasons = '{E-400014}'",
            [],
        ))
        .await
        .unwrap()
        .rows_affected();
    assert_eq!(updated, 1);
}

// The Owner role is never written through a route, so a route cannot hand out a second one: the
// flag is not a column the app role may name, and a new role gets the default.
#[tokio::test]
async fn a_role_the_app_role_inserts_is_not_an_owner_and_starts_at_version_1() {
    let test_db = TestDb::start().await;
    let a = test_db.seed("A").await;
    let database = test_db.database();

    let tx = TenantTx::begin(&database, a.tenant).await.unwrap();
    let row = tx
        .query_one_raw(raw(
            "insert into role (tenant_id, name, permissions) values ($1, 'Kasir', '{sales.sell}')
             returning is_owner, version",
            [a.tenant.into()],
        ))
        .await
        .unwrap()
        .unwrap();
    assert!(!row.try_get::<bool>("", "is_owner").unwrap());
    assert_eq!(row.try_get::<i32>("", "version").unwrap(), 1);
    // The unique index on the lowercase name refuses the same name in other letters.
    let error = tx
        .execute_raw(raw(
            "insert into role (tenant_id, name, permissions) values ($1, 'kasir', '{}')",
            [a.tenant.into()],
        ))
        .await
        .unwrap_err();
    assert!(matches!(
        error.sql_err(),
        Some(sea_orm::SqlErr::UniqueConstraintViolation(_))
    ));
}

// The row is written by the sign-up function, and later by billing paths that do not go through
// TenantTx, so the app role has no more than a read.
#[tokio::test]
async fn the_app_role_can_only_read_the_subscription_and_choose_its_interval() {
    let test_db = TestDb::start().await;
    let a = test_db.seed("A").await;
    let database = test_db.database();

    for sql in [
        "insert into subscription (tenant_id, trial_ends_at) values ($1, now())",
        "update subscription set trial_ends_at = now() + interval '1 year'",
        "update subscription set current_period_start = now(), current_period_end = now() + interval '1 day'",
        "update subscription set suspended_at = now()",
        "update subscription set suspended_at = null",
        "update subscription set suspension_ended_at = now()",
        "update subscription set grace_extended_to = now() + interval '1 day'",
        "delete from subscription",
        // The tenant learns when it was suspended, and not why or by whom.
        "select reason from tenant_suspension",
        "select actor from tenant_extension",
    ] {
        let tx = TenantTx::begin(&database, a.tenant).await.unwrap();
        let error = tx
            .execute_raw(raw(sql, [a.tenant.into()]))
            .await
            .unwrap_err();
        assert_denied(error);
    }
    // The interval is the one column a tenant chooses. Its values are checked.
    let tx = TenantTx::begin(&database, a.tenant).await.unwrap();
    tx.execute_raw(raw(
        "update subscription set billing_interval = 'yearly'",
        [],
    ))
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let tx = TenantTx::begin(&database, a.tenant).await.unwrap();
    let error = tx
        .execute_raw(raw(
            "update subscription set billing_interval = 'weekly'",
            [],
        ))
        .await
        .unwrap_err();
    assert_sqlstate(driver_error(&error), "23514");
    let tx = TenantTx::begin(&database, a.tenant).await.unwrap();
    let rows = subscription::Entity::find().all(&tx).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].billing_interval.as_deref(), Some("yearly"));
}

#[tokio::test]
async fn the_schema_refuses_a_cash_reason_it_does_not_know() {
    let test_db = TestDb::start().await;
    test_db.seed("A").await;
    // As the superuser: a CHECK constraint binds every role.
    let mut superuser = test_db.connect("postgres").await;
    let error = sqlx::query("update cash_movement set reason = 'x'")
        .execute(&mut superuser)
        .await
        .unwrap_err();
    assert_sqlstate(&error, "23514");
    assert_eq!(
        database_error(&error).constraint(),
        Some("cash_movement_reason_check")
    );
}

// The rules that no route may break, so the schema holds them whatever a route does.
#[tokio::test]
async fn the_schema_holds_the_rules_of_tenders_and_bill_settings() {
    let test_db = TestDb::start().await;
    let a = test_db.seed("A").await;
    let b = test_db.seed("B").await;
    let mut superuser = test_db.connect("postgres").await;
    let card: Uuid = sqlx::query_scalar(
        "insert into tender (tenant_id, kind, name) values ($1, 'edc_card', 'BCA EDC') returning id",
    )
    .bind(a.tenant)
    .fetch_one(&mut superuser)
    .await
    .unwrap();
    sqlx::query(
        "insert into outlet_tender (tenant_id, outlet_id, tender_id, position) values ($1, $2, $3, 1)",
    )
    .bind(a.tenant)
    .bind(a.outlet)
    .bind(card)
    .execute(&mut superuser)
    .await
    .unwrap();

    // $1 is the tenant, $2 its outlet, $3 the card tender selected in it and $4 a tender of the
    // other tenant.
    for (sql, state, constraint) in [
        (
            "insert into tender (tenant_id, kind, name) values ($1, 'cash', 'Tunai Dua')",
            "23505",
            "tender_tenant_id_cash_key",
        ),
        // Names are compared ignoring letter case, inside one tenant.
        (
            "insert into tender (tenant_id, kind, name) values ($1, 'edc_qris', 'bca edc')",
            "23505",
            "tender_tenant_id_lower_name_key",
        ),
        (
            "insert into tender (tenant_id, kind, name) values ($1, 'gateway', 'Gerbang')",
            "23514",
            "tender_kind_check",
        ),
        (
            "insert into tender (tenant_id, kind, name) values ($1, 'edc_qris', '')",
            "23514",
            "tender_name_check",
        ),
        (
            "insert into tender (tenant_id, kind, name) values ($1, 'edc_qris', repeat('a', 41))",
            "23514",
            "tender_name_check",
        ),
        (
            "insert into tender (tenant_id, kind, name, sort_order) values ($1, 'edc_qris', 'QRIS', -1)",
            "23514",
            "tender_sort_order_check",
        ),
        (
            "insert into tender (tenant_id, kind, name, create_hash)
             values ($1, 'edc_qris', 'QRIS', decode('00', 'hex'))",
            "23514",
            "tender_create_hash_check",
        ),
        (
            "update tender set is_active = false where tenant_id = $1 and kind = 'cash'",
            "23514",
            "tender_cash_is_active_check",
        ),
        (
            "update bill_settings set pbjt_rate_bp = 1001 where tenant_id = $1",
            "23514",
            "bill_settings_pbjt_rate_bp_check",
        ),
        (
            "update bill_settings set pbjt_rate_bp = -1 where tenant_id = $1",
            "23514",
            "bill_settings_pbjt_rate_bp_check",
        ),
        (
            "update outlet_bill_settings set pbjt_rate_bp = 1001 where tenant_id = $1",
            "23514",
            "outlet_bill_settings_pbjt_rate_bp_check",
        ),
        (
            "with t as (
                 insert into tender (tenant_id, kind, name) values ($1, 'edc_qris', 'QRIS')
                 returning id)
             insert into outlet_tender (tenant_id, outlet_id, tender_id, position)
             select $1, $2, id, 1 from t",
            "23505",
            "outlet_tender_tenant_id_outlet_id_position_key",
        ),
        (
            "update outlet_tender set position = 20 where tender_id = $3",
            "23514",
            "outlet_tender_position_check",
        ),
        // A link cannot name a tender of another tenant, even for a role that skips row-level security.
        (
            "insert into outlet_tender (tenant_id, outlet_id, tender_id, position)
             values ($1, $2, $4, 2)",
            "23503",
            "outlet_tender_tenant_id_tender_id_fkey",
        ),
        // A tender that an outlet holds is not deleted.
        (
            "delete from tender where id = $3",
            "23001",
            "outlet_tender_tenant_id_tender_id_fkey",
        ),
    ] {
        let error = sqlx::query(sql)
            .bind(a.tenant)
            .bind(a.outlet)
            .bind(card)
            .bind(b.tender)
            .execute(&mut superuser)
            .await
            .unwrap_err();
        assert_sqlstate(&error, state);
        assert_eq!(
            database_error(&error).constraint(),
            Some(constraint),
            "{sql}"
        );
    }

    // The same name is free in another tenant, and the rate takes its ends.
    sqlx::query("insert into tender (tenant_id, kind, name) values ($1, 'edc_card', 'BCA EDC')")
        .bind(b.tenant)
        .execute(&mut superuser)
        .await
        .unwrap();
    sqlx::query("update bill_settings set pbjt_rate_bp = 1000 where tenant_id = $1")
        .bind(a.tenant)
        .execute(&mut superuser)
        .await
        .unwrap();
    sqlx::query("update outlet_bill_settings set pbjt_rate_bp = 0 where tenant_id = $1")
        .bind(a.tenant)
        .execute(&mut superuser)
        .await
        .unwrap();
}

// The rules that no route may break, so the schema holds them whatever a route does.
#[tokio::test]
async fn the_schema_holds_the_rules_of_discounts() {
    let test_db = TestDb::start().await;
    let a = test_db.seed("A").await;
    let b = test_db.seed("B").await;
    let mut superuser = test_db.connect("postgres").await;

    // $1 is the tenant. The seed made the percent discount `Member` of 10 percent in each tenant.
    for (sql, state, constraint) in [
        // A value that does not fit the kind is refused, whatever wrote it.
        (
            "insert into discount (tenant_id, id, name, kind, percent_bp, amount, scope, create_hash)
             values ($1, gen_random_uuid(), 'Both', 'percent', 1000, 5000, 'order', decode(repeat('00', 32), 'hex'))",
            "23514",
            "discount_value_check",
        ),
        (
            "insert into discount (tenant_id, id, name, kind, scope, create_hash)
             values ($1, gen_random_uuid(), 'Neither', 'percent', 'order', decode(repeat('00', 32), 'hex'))",
            "23514",
            "discount_value_check",
        ),
        (
            "insert into discount (tenant_id, id, name, kind, percent_bp, scope, create_hash)
             values ($1, gen_random_uuid(), 'Zero', 'percent', 0, 'order', decode(repeat('00', 32), 'hex'))",
            "23514",
            "discount_value_check",
        ),
        (
            "insert into discount (tenant_id, id, name, kind, percent_bp, scope, create_hash)
             values ($1, gen_random_uuid(), 'Over', 'percent', 10001, 'order', decode(repeat('00', 32), 'hex'))",
            "23514",
            "discount_value_check",
        ),
        (
            "insert into discount (tenant_id, id, name, kind, percent_bp, amount, scope, create_hash)
             values ($1, gen_random_uuid(), 'Both', 'amount', 1000, 5000, 'order', decode(repeat('00', 32), 'hex'))",
            "23514",
            "discount_value_check",
        ),
        (
            "insert into discount (tenant_id, id, name, kind, scope, create_hash)
             values ($1, gen_random_uuid(), 'Neither', 'amount', 'order', decode(repeat('00', 32), 'hex'))",
            "23514",
            "discount_value_check",
        ),
        (
            "insert into discount (tenant_id, id, name, kind, amount, scope, create_hash)
             values ($1, gen_random_uuid(), 'Zero', 'amount', 0, 'order', decode(repeat('00', 32), 'hex'))",
            "23514",
            "discount_value_check",
        ),
        (
            "update discount set amount = 5000 where tenant_id = $1",
            "23514",
            "discount_value_check",
        ),
        (
            "update discount set percent_bp = null where tenant_id = $1",
            "23514",
            "discount_value_check",
        ),
        (
            "insert into discount (tenant_id, id, name, kind, amount, scope, create_hash)
             values ($1, gen_random_uuid(), 'Ratio', 'ratio', 5000, 'order', decode(repeat('00', 32), 'hex'))",
            "23514",
            "discount_kind_check",
        ),
        (
            "insert into discount (tenant_id, id, name, kind, amount, scope, create_hash)
             values ($1, gen_random_uuid(), 'Outlet', 'amount', 5000, 'outlet', decode(repeat('00', 32), 'hex'))",
            "23514",
            "discount_scope_check",
        ),
        (
            "insert into discount (tenant_id, id, name, kind, amount, scope, create_hash)
             values ($1, gen_random_uuid(), '', 'amount', 5000, 'line', decode(repeat('00', 32), 'hex'))",
            "23514",
            "discount_name_check",
        ),
        (
            "insert into discount (tenant_id, id, name, kind, amount, scope, create_hash)
             values ($1, gen_random_uuid(), repeat('a', 61), 'amount', 5000, 'line', decode(repeat('00', 32), 'hex'))",
            "23514",
            "discount_name_check",
        ),
        (
            "insert into discount (tenant_id, id, name, kind, amount, scope, create_hash)
             values ($1, gen_random_uuid(), 'Short', 'amount', 5000, 'line', decode('00', 'hex'))",
            "23514",
            "discount_create_hash_check",
        ),
        (
            "update discount set starts_on = '2026-12-24', ends_on = '2026-12-23' where tenant_id = $1",
            "23514",
            "discount_period_check",
        ),
        (
            "insert into discount (tenant_id, id, name, kind, scope, buy_quantity, get_quantity, create_hash)
             values ($1, gen_random_uuid(), 'No items', 'buy_get', 'line', 2, 1, decode(repeat('00', 32), 'hex'))",
            "23514",
            "discount_value_check",
        ),
        (
            "insert into discount (tenant_id, id, name, kind, scope, buy_quantity, get_quantity, item_ids, create_hash)
             values ($1, gen_random_uuid(), 'Empty', 'buy_get', 'line', 2, 1, '{}', decode(repeat('00', 32), 'hex'))",
            "23514",
            "discount_value_check",
        ),
        (
            "insert into discount (tenant_id, id, name, kind, scope, buy_quantity, get_quantity, item_ids, create_hash)
             values ($1, gen_random_uuid(), 'None free', 'buy_get', 'line', 2, 0, array[gen_random_uuid()], decode(repeat('00', 32), 'hex'))",
            "23514",
            "discount_value_check",
        ),
        (
            "insert into discount (tenant_id, id, name, kind, scope, buy_quantity, get_quantity, item_ids, create_hash)
             values ($1, gen_random_uuid(), 'Whole order', 'buy_get', 'order', 2, 1, array[gen_random_uuid()], decode(repeat('00', 32), 'hex'))",
            "23514",
            "discount_buy_get_check",
        ),
        (
            "update discount set buy_quantity = 2 where tenant_id = $1",
            "23514",
            "discount_value_check",
        ),
        // Names are compared ignoring letter case, inside one tenant.
        (
            "insert into discount (tenant_id, id, name, kind, amount, scope, create_hash)
             values ($1, gen_random_uuid(), 'member', 'amount', 5000, 'line', decode(repeat('00', 32), 'hex'))",
            "23505",
            "discount_tenant_id_lower_name_key",
        ),
    ] {
        let error = sqlx::query(sql)
            .bind(a.tenant)
            .execute(&mut superuser)
            .await
            .expect_err(sql);
        assert_sqlstate(&error, state);
        assert_eq!(
            database_error(&error).constraint(),
            Some(constraint),
            "{sql}"
        );
    }

    // The same name is free in another tenant, and the ends of the percent and the amount are valid.
    for sql in [
        "insert into discount (tenant_id, id, name, kind, percent_bp, scope, create_hash)
         values ($1, gen_random_uuid(), 'Full', 'percent', 10000, 'order', decode(repeat('00', 32), 'hex'))",
        "insert into discount (tenant_id, id, name, kind, percent_bp, scope, create_hash)
         values ($1, gen_random_uuid(), 'Tiny', 'percent', 1, 'line', decode(repeat('00', 32), 'hex'))",
        "insert into discount (tenant_id, id, name, kind, amount, scope, create_hash)
         values ($1, gen_random_uuid(), 'Large', 'amount', 9223372036854775807, 'line', decode(repeat('00', 32), 'hex'))",
    ] {
        sqlx::query(sql)
            .bind(a.tenant)
            .execute(&mut superuser)
            .await
            .unwrap();
    }
    sqlx::query(
        "insert into discount (tenant_id, id, name, kind, percent_bp, scope, create_hash)
         values ($1, gen_random_uuid(), 'Full', 'percent', 10000, 'order', decode(repeat('00', 32), 'hex'))",
    )
    .bind(b.tenant)
    .execute(&mut superuser)
    .await
    .unwrap();
}

// The rules that no route may break, so the schema holds them whatever a route does.
#[tokio::test]
async fn the_schema_holds_the_rules_of_expenses() {
    let test_db = TestDb::start().await;
    let a = test_db.seed("A").await;
    let mut superuser = test_db.connect("postgres").await;
    let insert = |kind: &str, amount: i64, note: &str, hash: &str| {
        format!(
            "insert into expense (tenant_id, id, business_date, kind, amount, note, create_hash)
             values ($1, gen_random_uuid(), date '2026-12-20', '{kind}', {amount}, {note},
                     decode({hash}, 'hex'))"
        )
    };
    let hash = "repeat('00', 32)";

    for (sql, constraint) in [
        (insert("tax", 1, "null", hash), "expense_kind_check"),
        (insert("rent", 0, "null", hash), "expense_amount_check"),
        (
            insert("rent", 10_000_000_000_001, "null", hash),
            "expense_amount_check",
        ),
        (insert("other", 1, "null", hash), "expense_note_check"),
        (insert("rent", 1, "''", hash), "expense_note_length_check"),
        (
            insert("rent", 1, "repeat('a', 201)", hash),
            "expense_note_length_check",
        ),
        (
            insert("rent", 1, "null", "'00'"),
            "expense_create_hash_check",
        ),
    ] {
        let error = sqlx::query(sqlx::AssertSqlSafe(sql.clone()))
            .bind(a.tenant)
            .execute(&mut superuser)
            .await
            .expect_err(&sql);
        assert_sqlstate(&error, "23514");
        assert_eq!(
            database_error(&error).constraint(),
            Some(constraint),
            "{sql}"
        );
    }
    // The ends of the amount and of the note are valid.
    for sql in [
        insert("other", 1, "'a'", hash),
        insert("wages", 10_000_000_000_000, "repeat('a', 200)", hash),
        insert("utilities", 1, "null", hash),
    ] {
        sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(a.tenant)
            .execute(&mut superuser)
            .await
            .unwrap();
    }

    // A cost is never edited.
    let tx = TenantTx::begin(&test_db.database(), a.tenant)
        .await
        .unwrap();
    assert_denied(
        tx.execute_raw(raw("update expense set amount = 1", []))
            .await
            .unwrap_err(),
    );
}

// The rules that no route may break, so the schema holds them whatever a route does.
#[tokio::test]
async fn the_schema_holds_the_rules_of_categories_and_items() {
    let test_db = TestDb::start().await;
    let a = test_db.seed("A").await;
    let b = test_db.seed("B").await;
    let mut superuser = test_db.connect("postgres").await;

    // $1 is tenant A, $2 the category of tenant B and $3 the outlet of tenant B. The seed made the
    // category `Minuman` and the active item `Es teh` with the barcode 8991234567890 in each tenant.
    for (sql, state, constraint) in [
        (
            "insert into category (tenant_id, id, name, sort_order, create_hash)
             values ($1, gen_random_uuid(), 'minuman', 1, decode(repeat('00', 32), 'hex'))",
            "23505",
            "category_tenant_id_lower_name_key",
        ),
        (
            "insert into category (tenant_id, id, name, sort_order, create_hash)
             values ($1, gen_random_uuid(), '', 1, decode(repeat('00', 32), 'hex'))",
            "23514",
            "category_name_check",
        ),
        (
            "insert into category (tenant_id, id, name, sort_order, create_hash)
             values ($1, gen_random_uuid(), repeat('a', 61), 1, decode(repeat('00', 32), 'hex'))",
            "23514",
            "category_name_check",
        ),
        (
            "insert into category (tenant_id, id, name, sort_order, create_hash)
             values ($1, gen_random_uuid(), 'Negative', -1, decode(repeat('00', 32), 'hex'))",
            "23514",
            "category_sort_order_check",
        ),
        (
            "insert into category (tenant_id, id, name, sort_order, create_hash)
             values ($1, gen_random_uuid(), 'Short', 1, decode('00', 'hex'))",
            "23514",
            "category_create_hash_check",
        ),
        // An item names a category of its own tenant only, with the key and not just the id.
        (
            "insert into item (tenant_id, id, category_id, name, price, unit, is_stocked, is_active, create_hash)
             values ($1, gen_random_uuid(), $2, 'Stray', 1000, 'pcs', false, true, decode(repeat('00', 32), 'hex'))",
            "23503",
            "item_tenant_id_category_id_fkey",
        ),
        (
            "insert into item (tenant_id, id, name, price, unit, is_stocked, is_active, create_hash)
             values ($1, gen_random_uuid(), '', 1000, 'pcs', false, true, decode(repeat('00', 32), 'hex'))",
            "23514",
            "item_name_check",
        ),
        (
            "insert into item (tenant_id, id, name, price, unit, is_stocked, is_active, create_hash)
             values ($1, gen_random_uuid(), repeat('a', 121), 1000, 'pcs', false, true, decode(repeat('00', 32), 'hex'))",
            "23514",
            "item_name_check",
        ),
        (
            "insert into item (tenant_id, id, name, price, unit, is_stocked, is_active, create_hash)
             values ($1, gen_random_uuid(), 'Unitless', 1000, '', false, true, decode(repeat('00', 32), 'hex'))",
            "23514",
            "item_unit_check",
        ),
        (
            "insert into item (tenant_id, id, name, price, unit, is_stocked, is_active, create_hash)
             values ($1, gen_random_uuid(), 'Long unit', 1000, repeat('u', 17), false, true, decode(repeat('00', 32), 'hex'))",
            "23514",
            "item_unit_check",
        ),
        // A price is whole rupiah of 0 or more, and null only for an ingredient.
        (
            "insert into item (tenant_id, id, name, price, unit, is_stocked, is_active, create_hash)
             values ($1, gen_random_uuid(), 'Negative', -1, 'pcs', false, true, decode(repeat('00', 32), 'hex'))",
            "23514",
            "item_price_check",
        ),
        (
            "insert into item (tenant_id, id, name, price, unit, is_stocked, is_active, create_hash)
             values ($1, gen_random_uuid(), 'Free', null, 'pcs', false, true, decode(repeat('00', 32), 'hex'))",
            "23514",
            "item_price_ingredient_check",
        ),
        (
            "insert into item (tenant_id, id, name, price, unit, is_stocked, is_active, create_hash)
             values ($1, gen_random_uuid(), 'Short', 1000, 'pcs', false, true, decode('00', 'hex'))",
            "23514",
            "item_create_hash_check",
        ),
        (
            "insert into item (tenant_id, id, name, price, unit, is_stocked, is_active, sale_kind, create_hash)
             values ($1, gen_random_uuid(), 'Unknown', 1000, 'pcs', false, true, 'x', decode(repeat('00', 32), 'hex'))",
            "23514",
            "item_sale_kind_check",
        ),
        // A service hands money on, and `is_taxed` is true by default.
        (
            "insert into item (tenant_id, id, name, price, unit, is_stocked, is_active, sale_kind, create_hash)
             values ($1, gen_random_uuid(), 'Top-up', 1000, 'pcs', false, true, 'pass_through', decode(repeat('00', 32), 'hex'))",
            "23514",
            "item_sale_kind_service_check",
        ),
        // A cost is not negative and has 13 digits at most.
        (
            "update item set cost_e4 = -1 where tenant_id = $1",
            "23514",
            "item_cost_e4_check",
        ),
        (
            "update item set cost_e4 = 10000000000000 where tenant_id = $1",
            "23514",
            "item_cost_e4_check",
        ),
        // A barcode is 1 to 64 printable ASCII characters without a space.
        (
            "insert into item (tenant_id, id, name, barcode, price, unit, is_stocked, is_active, create_hash)
             values ($1, gen_random_uuid(), 'Blank', '', 1000, 'pcs', false, false, decode(repeat('00', 32), 'hex'))",
            "23514",
            "item_barcode_check",
        ),
        (
            "insert into item (tenant_id, id, name, barcode, price, unit, is_stocked, is_active, create_hash)
             values ($1, gen_random_uuid(), 'Spaced', '8991 234', 1000, 'pcs', false, false, decode(repeat('00', 32), 'hex'))",
            "23514",
            "item_barcode_check",
        ),
        (
            "insert into item (tenant_id, id, name, barcode, price, unit, is_stocked, is_active, create_hash)
             values ($1, gen_random_uuid(), 'Wide', U&'\\FF18\\FF19\\FF19', 1000, 'pcs', false, false, decode(repeat('00', 32), 'hex'))",
            "23514",
            "item_barcode_check",
        ),
        (
            "insert into item (tenant_id, id, name, barcode, price, unit, is_stocked, is_active, create_hash)
             values ($1, gen_random_uuid(), 'Newline', E'8991\\n', 1000, 'pcs', false, false, decode(repeat('00', 32), 'hex'))",
            "23514",
            "item_barcode_check",
        ),
        (
            "insert into item (tenant_id, id, name, barcode, price, unit, is_stocked, is_active, create_hash)
             values ($1, gen_random_uuid(), 'Long', repeat('9', 65), 1000, 'pcs', false, false, decode(repeat('00', 32), 'hex'))",
            "23514",
            "item_barcode_check",
        ),
        // A barcode belongs to one active item of the tenant.
        (
            "insert into item (tenant_id, id, name, barcode, price, unit, is_stocked, is_active, create_hash)
             values ($1, gen_random_uuid(), 'Twin', '8991234567890', 1000, 'pcs', false, true, decode(repeat('00', 32), 'hex'))",
            "23505",
            "item_tenant_id_barcode_key",
        ),
        // An item is not made unavailable in an outlet of another tenant.
        (
            "insert into item_unavailable_outlet (tenant_id, item_id, outlet_id)
             select $1, id, $3 from item where tenant_id = $1",
            "23503",
            "item_unavailable_outlet_tenant_id_outlet_id_fkey",
        ),
        (
            "insert into item_unavailable_outlet (tenant_id, item_id, outlet_id)
             select $1, gen_random_uuid(), id from outlet where tenant_id = $1",
            "23503",
            "item_unavailable_outlet_tenant_id_item_id_fkey",
        ),
        (
            "insert into item_unavailable_outlet (tenant_id, item_id, outlet_id)
             select $1, item_id, outlet_id from item_unavailable_outlet where tenant_id = $1",
            "23505",
            "item_unavailable_outlet_pkey",
        ),
        // A category that holds an item is not deleted.
        (
            "delete from category where tenant_id = $1",
            "23001",
            "item_tenant_id_category_id_fkey",
        ),
    ] {
        let error = sqlx::query(sql)
            .bind(a.tenant)
            .bind(b.category)
            .bind(b.outlet)
            .execute(&mut superuser)
            .await
            .expect_err(sql);
        assert_sqlstate(&error, state);
        assert_eq!(
            database_error(&error).constraint(),
            Some(constraint),
            "{sql}"
        );
    }

    // The same name and barcode are free in another tenant (the seed did it). The ends of the
    // ranges are valid, an archived item shares a barcode with an active one and with another
    // archived one, an ingredient has no price, and an item without a barcode repeats.
    for sql in [
        "insert into item (tenant_id, id, name, barcode, price, unit, is_stocked, is_active, create_hash)
         values ($1, gen_random_uuid(), 'Free', null, 0, 'pcs', false, true, decode(repeat('00', 32), 'hex'))",
        "insert into item (tenant_id, id, name, barcode, price, unit, is_stocked, is_active, create_hash)
         values ($1, gen_random_uuid(), 'Big', null, 9223372036854775807, repeat('u', 16), false, true, decode(repeat('00', 32), 'hex'))",
        "insert into item (tenant_id, id, name, barcode, price, unit, is_stocked, is_active, create_hash)
         values ($1, gen_random_uuid(), repeat('a', 120), repeat('~', 64), 1, 'pcs', false, true, decode(repeat('00', 32), 'hex'))",
        "insert into item (tenant_id, id, name, barcode, price, unit, is_stocked, is_active, create_hash)
         values ($1, gen_random_uuid(), 'Archived', '8991234567890', 1000, 'pcs', false, false, decode(repeat('00', 32), 'hex'))",
        "insert into item (tenant_id, id, name, barcode, price, unit, is_stocked, is_active, create_hash)
         values ($1, gen_random_uuid(), 'Archived twice', '8991234567890', 1000, 'pcs', false, false, decode(repeat('00', 32), 'hex'))",
        "insert into item (tenant_id, id, name, barcode, price, unit, is_stocked, is_active, create_hash)
         values ($1, '0196a3f0-7b3c-7d2e-9c1a-000000000001', 'Old', '8991234567890', 1000, 'pcs', false, false, decode(repeat('00', 32), 'hex'))",
        "insert into item (tenant_id, id, name, price, unit, is_stocked, is_ingredient, is_active, create_hash)
         values ($1, gen_random_uuid(), 'Gula', null, 'kg', true, true, true, decode(repeat('00', 32), 'hex'))",
    ] {
        sqlx::query(sql)
            .bind(a.tenant)
            .execute(&mut superuser)
            .await
            .expect(sql);
    }

    // An archived item that is turned on again meets the index of the barcode again.
    let error = sqlx::query(
        "update item set is_active = true where id = '0196a3f0-7b3c-7d2e-9c1a-000000000001'",
    )
    .execute(&mut superuser)
    .await
    .unwrap_err();
    assert_sqlstate(&error, "23505");
    assert_eq!(
        database_error(&error).constraint(),
        Some("item_tenant_id_barcode_key")
    );
}

// The rules that no route may break, so the schema holds them whatever a route does.
#[tokio::test]
async fn the_schema_holds_the_rules_of_modifier_groups_and_recipes() {
    let test_db = TestDb::start().await;
    let a = test_db.seed("A").await;
    let b = test_db.seed("B").await;
    let mut superuser = test_db.connect("postgres").await;

    // $1 is tenant A, $2 the modifier group, $3 the item and $4 the recipe version of tenant B. The
    // seed made the group `Ukuran` with the option `Besar`, a link of the item to the group, and
    // the version 1 of the item with one line, in each tenant.
    let group = "insert into modifier_group
             (tenant_id, id, name, min_choices, max_choices, is_active, create_hash)";
    let hash = "decode(repeat('00', 32), 'hex')";
    let mut cases: Vec<(String, &str, &str)> = Vec::new();
    for (values, constraint) in [
        (
            "'', 0, 1, true, ".to_owned() + hash,
            "modifier_group_name_check",
        ),
        (
            "repeat('a', 81), 0, 1, true, ".to_owned() + hash,
            "modifier_group_name_check",
        ),
        (
            "'Ok', -1, 1, true, ".to_owned() + hash,
            "modifier_group_min_choices_check",
        ),
        (
            "'Ok', 0, 0, true, ".to_owned() + hash,
            "modifier_group_max_choices_check",
        ),
        (
            "'Ok', 3, 2, true, ".to_owned() + hash,
            "modifier_group_choices_check",
        ),
        (
            "'Ok', 0, 1, true, decode('00', 'hex')".to_owned(),
            "modifier_group_create_hash_check",
        ),
    ] {
        cases.push((
            format!("{group} values ($1, gen_random_uuid(), {values})"),
            "23514",
            constraint,
        ));
    }
    let option =
        "insert into modifier_option (tenant_id, group_id, name, price_delta, is_active, position)";
    for (sql, state, constraint) in [
        (
            format!(
                "{option} select $1, id, '', 0, true, 0 from modifier_group where tenant_id = $1"
            ),
            "23514",
            "modifier_option_name_check",
        ),
        (
            format!(
                "{option} select $1, id, repeat('a', 81), 0, true, 0 from modifier_group where tenant_id = $1"
            ),
            "23514",
            "modifier_option_name_check",
        ),
        (
            format!(
                "{option} select $1, id, 'Ok', 0, true, -1 from modifier_group where tenant_id = $1"
            ),
            "23514",
            "modifier_option_position_check",
        ),
        // An option is not put in the group of another tenant.
        (
            format!("{option} values ($1, $2, 'Ok', 0, true, 0)"),
            "23503",
            "modifier_option_tenant_id_group_id_fkey",
        ),
    ] {
        cases.push((sql, state, constraint));
    }
    for (sql, state, constraint) in [
        (
            "insert into modifier_option_ingredient (tenant_id, option_id, ingredient_id, quantity_milli)
             select $1, id, (select id from item where tenant_id = $1), 1000000000000
             from modifier_option where tenant_id = $1",
            "23514",
            "modifier_option_ingredient_quantity_milli_check",
        ),
        (
            "insert into modifier_option_ingredient (tenant_id, option_id, ingredient_id, quantity_milli)
             select $1, id, (select id from item where tenant_id = $1), -1000000000000
             from modifier_option where tenant_id = $1",
            "23514",
            "modifier_option_ingredient_quantity_milli_check",
        ),
        // The ingredient is an item of the tenant, and an ingredient is named once by an option.
        (
            "insert into modifier_option_ingredient (tenant_id, option_id, ingredient_id, quantity_milli)
             select $1, id, $3, 1 from modifier_option where tenant_id = $1",
            "23503",
            "modifier_option_ingredient_tenant_id_ingredient_id_fkey",
        ),
        (
            "insert into modifier_option_ingredient (tenant_id, option_id, ingredient_id, quantity_milli)
             select tenant_id, option_id, ingredient_id, 1 from modifier_option_ingredient
             where tenant_id = $1",
            "23505",
            "modifier_option_ingredient_pkey",
        ),
        // An item is not linked to the group of another tenant, a position is used once, and the
        // list holds at most 20 groups.
        (
            "insert into item_modifier_group (tenant_id, item_id, modifier_group_id, position)
             select $1, id, $2, 1 from item where tenant_id = $1",
            "23503",
            "item_modifier_group_tenant_id_modifier_group_id_fkey",
        ),
        (
            "with g as (insert into modifier_group
                            (tenant_id, id, name, min_choices, max_choices, is_active, create_hash)
                        values ($1, gen_random_uuid(), 'Es', 0, 1, true, decode(repeat('00', 32), 'hex'))
                        returning id)
             insert into item_modifier_group (tenant_id, item_id, modifier_group_id, position)
             select $1, (select id from item where tenant_id = $1), g.id, 0 from g",
            "23505",
            "item_modifier_group_tenant_id_item_id_position_key",
        ),
        (
            "insert into item_modifier_group (tenant_id, item_id, modifier_group_id, position)
             select $1, item_id, gen_random_uuid(), 1 from item_modifier_group where tenant_id = $1",
            "23503",
            "item_modifier_group_tenant_id_modifier_group_id_fkey",
        ),
        (
            "update item_modifier_group set position = 20 where tenant_id = $1",
            "23514",
            "item_modifier_group_position_check",
        ),
        // A version names an item of its tenant, numbers an item once and counts from 1.
        (
            "insert into recipe_version (tenant_id, id, item_id, version_number, create_hash)
             values ($1, gen_random_uuid(), $3, 1, decode(repeat('00', 32), 'hex'))",
            "23503",
            "recipe_version_tenant_id_item_id_fkey",
        ),
        (
            "insert into recipe_version (tenant_id, id, item_id, version_number, create_hash)
             select $1, gen_random_uuid(), item_id, 1, decode(repeat('00', 32), 'hex')
             from recipe_version where tenant_id = $1",
            "23505",
            "recipe_version_tenant_id_item_id_version_number_key",
        ),
        (
            "insert into recipe_version (tenant_id, id, item_id, version_number, create_hash)
             select $1, gen_random_uuid(), item_id, 0, decode(repeat('00', 32), 'hex')
             from recipe_version where tenant_id = $1",
            "23514",
            "recipe_version_version_number_check",
        ),
        (
            "insert into recipe_version (tenant_id, id, item_id, version_number, create_hash)
             select $1, gen_random_uuid(), item_id, 2, decode('00', 'hex')
             from recipe_version where tenant_id = $1",
            "23514",
            "recipe_version_create_hash_check",
        ),
        // A line has a quantity above 0, names an ingredient and a version of its tenant, and an
        // ingredient once.
        (
            "insert into recipe_line (tenant_id, recipe_version_id, ingredient_id, quantity_milli)
             select $1, id, (select id from item where tenant_id = $1), 0
             from recipe_version where tenant_id = $1",
            "23514",
            "recipe_line_quantity_milli_check",
        ),
        (
            "insert into recipe_line (tenant_id, recipe_version_id, ingredient_id, quantity_milli)
             select $1, id, (select id from item where tenant_id = $1), -1
             from recipe_version where tenant_id = $1",
            "23514",
            "recipe_line_quantity_milli_check",
        ),
        (
            "insert into recipe_line (tenant_id, recipe_version_id, ingredient_id, quantity_milli)
             select $1, id, (select id from item where tenant_id = $1), 1000000000000
             from recipe_version where tenant_id = $1",
            "23514",
            "recipe_line_quantity_milli_check",
        ),
        (
            "insert into recipe_line (tenant_id, recipe_version_id, ingredient_id, quantity_milli)
             select $1, id, $3, 1 from recipe_version where tenant_id = $1",
            "23503",
            "recipe_line_tenant_id_ingredient_id_fkey",
        ),
        (
            "insert into recipe_line (tenant_id, recipe_version_id, ingredient_id, quantity_milli)
             select $1, $4, id, 1 from item where tenant_id = $1",
            "23503",
            "recipe_line_tenant_id_recipe_version_id_fkey",
        ),
        (
            "insert into recipe_line (tenant_id, recipe_version_id, ingredient_id, quantity_milli)
             select tenant_id, recipe_version_id, ingredient_id, 1 from recipe_line
             where tenant_id = $1",
            "23505",
            "recipe_line_pkey",
        ),
        // An item points at a version of its own and of its tenant only.
        (
            "update item set current_recipe_version_id = $4 where tenant_id = $1",
            "23503",
            "item_current_recipe_version_fkey",
        ),
        (
            "insert into item (tenant_id, id, name, price, unit, is_stocked, is_active,
                               current_recipe_version_id, create_hash)
             select $1, gen_random_uuid(), 'Roti', 8000, 'pcs', true, true, id,
                    decode(repeat('00', 32), 'hex')
             from recipe_version where tenant_id = $1",
            "23503",
            "item_current_recipe_version_fkey",
        ),
        // A version with a line is not deleted.
        (
            "delete from recipe_version where tenant_id = $1",
            "23001",
            "recipe_line_tenant_id_recipe_version_id_fkey",
        ),
    ] {
        cases.push((sql.to_owned(), state, constraint));
    }
    for (sql, state, constraint) in &cases {
        let error = sqlx::query(sqlx::AssertSqlSafe(sql.clone()))
            .bind(a.tenant)
            .bind(b.modifier_group)
            .bind(b.item)
            .bind(b.recipe_version)
            .execute(&mut superuser)
            .await
            .expect_err(sql);
        assert_sqlstate(&error, state);
        assert_eq!(
            database_error(&error).constraint(),
            Some(*constraint),
            "{sql}"
        );
    }

    // The ends of the ranges are valid, a name is not unique, two options of a group may share a
    // position, and an item that points at a version of its own is valid and keeps it.
    for sql in [
        "insert into modifier_group
             (tenant_id, id, name, min_choices, max_choices, is_active, create_hash)
         values ($1, gen_random_uuid(), repeat('a', 80), 0, 2147483647, false, decode(repeat('00', 32), 'hex')),
                ($1, gen_random_uuid(), 'Ukuran', 2, 2, true, decode(repeat('00', 32), 'hex'))",
        "insert into modifier_option (tenant_id, group_id, name, price_delta, is_active, position)
         select $1, id, repeat('a', 80), -9223372036854775808, false, 0
         from modifier_group where tenant_id = $1 and name = 'Ukuran' and min_choices = 1",
        "insert into item (tenant_id, id, name, price, unit, is_stocked, is_ingredient, is_active, create_hash)
         select $1, gen_random_uuid(), n, null, 'kg', true, true, true, decode(repeat('00', 32), 'hex')
         from unnest(array['Gula', 'Susu']) n",
        "insert into modifier_option_ingredient (tenant_id, option_id, ingredient_id, quantity_milli)
         select $1, (select id from modifier_option where tenant_id = $1 order by position, name limit 1),
                i.id, case i.name when 'Gula' then 999999999999 else -999999999999 end
         from item i where i.tenant_id = $1 and i.name in ('Gula', 'Susu')",
        "insert into recipe_line (tenant_id, recipe_version_id, ingredient_id, quantity_milli)
         select $1, v.id, i.id, case i.name when 'Gula' then 999999999999 else 1 end
         from recipe_version v, item i where v.tenant_id = $1 and i.tenant_id = $1 and i.name in ('Gula', 'Susu')",
        "insert into recipe_version (tenant_id, id, item_id, version_number, create_hash)
         select $1, gen_random_uuid(), item_id, 2, decode(repeat('00', 32), 'hex')
         from recipe_version where tenant_id = $1",
        "update item set current_recipe_version_id =
             (select id from recipe_version where tenant_id = $1 and version_number = 2)
         where tenant_id = $1 and name = 'Es teh'",
    ] {
        sqlx::query(sqlx::AssertSqlSafe(sql.to_owned()))
            .bind(a.tenant)
            .execute(&mut superuser)
            .await
            .expect(sql);
    }

    // A version that an item points at is not deleted, and neither is one that has lines.
    let error =
        sqlx::query("delete from recipe_version where tenant_id = $1 and version_number = 2")
            .bind(a.tenant)
            .execute(&mut superuser)
            .await
            .unwrap_err();
    assert_sqlstate(&error, "23001");
    assert_eq!(
        database_error(&error).constraint(),
        Some("item_current_recipe_version_fkey")
    );
}

// The stock tables keep their numbers in the ranges the code works in, give a reason only to the
// two types that take one, and tie a movement to its level and to the people and places of its
// own tenant.
#[tokio::test]
async fn the_schema_holds_the_rules_of_stock() {
    let test_db = TestDb::start().await;
    let a = test_db.seed("A").await;
    let b = test_db.seed("B").await;
    let mut superuser = test_db.connect("postgres").await;

    // $1 is tenant A, $2 the outlet, $3 the item and $4 the staff profile of tenant B. The seed
    // made one level with one receipt and one movement in each tenant.
    let hash = "decode(repeat('00', 32), 'hex')";
    // A movement on the level of tenant A. The values are, in order: the type, the reason, the
    // quantity delta, the wasted quantity, the unit cost, the average after, the note and the
    // reference.
    //
    // The return and the waste row of a refund name the refund and its line, so the seed's refund
    // line is joined to those rows.
    let of_refund = |values: &str| {
        values.starts_with("'refund_return'") || values.starts_with("'waste', 'refund'")
    };
    let movement = |values: &str| {
        let (links, picked, from) = if of_refund(values) {
            (
                ", refund_id, sale_id, sale_line_id",
                ", r.refund_id, r.sale_id, r.sale_line_id",
                "stock_level l, refund_line r where l.tenant_id = $1 and r.tenant_id = $1",
            )
        } else {
            ("", "", "stock_level l where l.tenant_id = $1")
        };
        format!(
            "insert into stock_movement
                 (tenant_id, outlet_id, item_id, occurred_at, business_date, is_negative_after,
                  type, reason, quantity_delta_milli, wasted_quantity_milli, unit_cost_e4,
                  average_cost_after_e4, note, reference, document_id{links})
             select $1, l.outlet_id, l.item_id, now(), date '2026-12-20', false, {values},
                    gen_random_uuid(){picked}
             from {from}"
        )
    };
    let mut cases: Vec<(String, &str, &str)> = Vec::new();
    for (values, constraint) in [
        (
            "'bogus', null, 1, null, 0, 0, null, null",
            "stock_movement_type_check",
        ),
        (
            "'waste', 'bogus', -1, null, 0, 0, null, null",
            "stock_movement_reason_check",
        ),
        // A reason belongs to an adjustment or a waste entry, and one that does not fit is refused.
        (
            "'adjustment', 'expired', 1, null, 0, 0, null, null",
            "stock_movement_type_reason_check",
        ),
        (
            "'adjustment', null, 1, null, 0, 0, null, null",
            "stock_movement_type_reason_check",
        ),
        (
            "'adjustment', 'refund', 1, null, 0, 0, null, null",
            "stock_movement_type_reason_check",
        ),
        (
            "'waste', 'correction', -1, null, 0, 0, null, null",
            "stock_movement_type_reason_check",
        ),
        (
            "'waste', null, -1, null, 0, 0, null, null",
            "stock_movement_type_reason_check",
        ),
        (
            "'goods_in', 'other', 1, null, 0, 0, 'x', null",
            "stock_movement_type_reason_check",
        ),
        (
            "'count', 'correction', 1, null, 0, 0, null, null",
            "stock_movement_type_reason_check",
        ),
        // `other` needs a note that is not blank.
        (
            "'adjustment', 'other', 1, null, 0, 0, null, null",
            "stock_movement_note_check",
        ),
        (
            "'waste', 'other', -1, null, 0, 0, '  ', null",
            "stock_movement_note_check",
        ),
        (
            "'adjustment', 'correction', 1, null, 0, 0, '', null",
            "stock_movement_note_length_check",
        ),
        (
            "'adjustment', 'correction', 1, null, 0, 0, repeat('a', 501), null",
            "stock_movement_note_length_check",
        ),
        (
            "'goods_in', null, 1, null, 0, 0, null, ''",
            "stock_movement_reference_check",
        ),
        (
            "'goods_in', null, 1, null, 0, 0, null, repeat('a', 101)",
            "stock_movement_reference_check",
        ),
        // The quantity is in 12 digits, and only the waste row of a refund moves nothing.
        (
            "'goods_in', null, 1000000000000, null, 0, 0, null, null",
            "stock_movement_quantity_delta_milli_check",
        ),
        (
            "'adjustment', 'correction', -1000000000000, null, 0, 0, null, null",
            "stock_movement_quantity_delta_milli_check",
        ),
        (
            "'adjustment', 'correction', 0, null, 0, 0, null, null",
            "stock_movement_delta_check",
        ),
        (
            "'count', null, 0, null, 0, 0, null, null",
            "stock_movement_delta_check",
        ),
        (
            "'goods_in', null, -1, null, 0, 0, null, null",
            "stock_movement_goods_in_check",
        ),
        (
            "'waste', 'expired', 1, null, 0, 0, null, null",
            "stock_movement_waste_check",
        ),
        (
            "'waste', 'refund', -1, 5, 0, 0, null, null",
            "stock_movement_waste_check",
        ),
        // The wasted quantity is on the waste row of a refund and nowhere else.
        (
            "'waste', 'expired', -1, 5, 0, 0, null, null",
            "stock_movement_wasted_quantity_milli_check",
        ),
        (
            "'waste', 'refund', 0, null, 0, 0, null, null",
            "stock_movement_wasted_quantity_milli_check",
        ),
        (
            "'waste', 'refund', 0, 0, 0, 0, null, null",
            "stock_movement_wasted_quantity_milli_check",
        ),
        (
            "'waste', 'refund', 0, 1000000000000, 0, 0, null, null",
            "stock_movement_wasted_quantity_milli_check",
        ),
        // A cost is not negative and has 13 digits at most.
        (
            "'goods_in', null, 1, null, -1, 0, null, null",
            "stock_movement_unit_cost_e4_check",
        ),
        (
            "'goods_in', null, 1, null, 10000000000000, 0, null, null",
            "stock_movement_unit_cost_e4_check",
        ),
        (
            "'goods_in', null, 1, null, 0, -1, null, null",
            "stock_movement_average_cost_after_e4_check",
        ),
        (
            "'goods_in', null, 1, null, 0, 10000000000000, null, null",
            "stock_movement_average_cost_after_e4_check",
        ),
    ] {
        cases.push((movement(values), "23514", constraint));
    }
    // A movement names a refund exactly when it is the return or the waste row of one, and it
    // names the line too. A return puts goods back.
    for (sql, constraint) in [
        (
            "insert into stock_movement
                 (tenant_id, outlet_id, item_id, occurred_at, business_date, is_negative_after,
                  type, reason, quantity_delta_milli, wasted_quantity_milli, unit_cost_e4,
                  average_cost_after_e4)
             select $1, outlet_id, item_id, now(), date '2026-12-20', false, 'refund_return', null,
                    1, null, 0, 0
             from stock_level where tenant_id = $1",
            "stock_movement_refund_check",
        ),
        (
            "insert into stock_movement
                 (tenant_id, outlet_id, item_id, occurred_at, business_date, is_negative_after,
                  type, reason, quantity_delta_milli, wasted_quantity_milli, unit_cost_e4,
                  average_cost_after_e4)
             select $1, outlet_id, item_id, now(), date '2026-12-20', false, 'waste', 'refund',
                    0, 5, 0, 0
             from stock_level where tenant_id = $1",
            "stock_movement_refund_check",
        ),
        (
            "insert into stock_movement
                 (tenant_id, outlet_id, item_id, occurred_at, business_date, is_negative_after,
                  type, reason, quantity_delta_milli, unit_cost_e4, average_cost_after_e4,
                  refund_id, sale_id, sale_line_id)
             select $1, l.outlet_id, l.item_id, now(), date '2026-12-20', false, 'goods_in', null,
                    1, 0, 0, r.refund_id, r.sale_id, r.sale_line_id
             from stock_level l, refund_line r where l.tenant_id = $1 and r.tenant_id = $1",
            "stock_movement_refund_check",
        ),
        (
            "insert into stock_movement
                 (tenant_id, outlet_id, item_id, occurred_at, business_date, is_negative_after,
                  type, reason, quantity_delta_milli, wasted_quantity_milli, unit_cost_e4,
                  average_cost_after_e4, refund_id)
             select $1, l.outlet_id, l.item_id, now(), date '2026-12-20', false, 'waste', 'refund',
                    0, 5, 0, 0, r.refund_id
             from stock_level l, refund_line r where l.tenant_id = $1 and r.tenant_id = $1",
            "stock_movement_refund_sale_line_check",
        ),
        (
            "insert into stock_movement
                 (tenant_id, outlet_id, item_id, occurred_at, business_date, is_negative_after,
                  type, reason, quantity_delta_milli, wasted_quantity_milli, unit_cost_e4,
                  average_cost_after_e4, refund_id, sale_id, sale_line_id)
             select $1, l.outlet_id, l.item_id, now(), date '2026-12-20', false, 'refund_return',
                    null, -1, null, 0, 0, r.refund_id, r.sale_id, r.sale_line_id
             from stock_level l, refund_line r where l.tenant_id = $1 and r.tenant_id = $1",
            "stock_movement_refund_return_check",
        ),
    ] {
        cases.push((sql.to_owned(), "23514", constraint));
    }
    let level = "insert into stock_level (tenant_id, outlet_id, item_id)";
    let stamped = "insert into stock_movement
             (tenant_id, outlet_id, item_id, type, quantity_delta_milli, unit_cost_e4,
              average_cost_after_e4, is_negative_after, occurred_at, business_date";
    for (sql, state, constraint) in [
        (
            "update stock_level set on_hand_milli = 1000000000000000".to_owned(),
            "23514",
            "stock_level_on_hand_milli_check",
        ),
        (
            "update stock_level set on_hand_milli = -1000000000000000".to_owned(),
            "23514",
            "stock_level_on_hand_milli_check",
        ),
        (
            "update stock_level set average_cost_e4 = -1".to_owned(),
            "23514",
            "stock_level_average_cost_e4_check",
        ),
        (
            "update stock_level set average_cost_e4 = 10000000000000".to_owned(),
            "23514",
            "stock_level_average_cost_e4_check",
        ),
        (
            "update stock_level set low_stock_threshold_milli = -1".to_owned(),
            "23514",
            "stock_level_low_stock_threshold_milli_check",
        ),
        (
            "update stock_level set low_stock_threshold_milli = 1000000000000".to_owned(),
            "23514",
            "stock_level_low_stock_threshold_milli_check",
        ),
        // A level names an outlet and an item of its own tenant, once.
        (
            format!("{level} select $1, $2, id from item where tenant_id = $1"),
            "23503",
            "stock_level_tenant_id_outlet_id_fkey",
        ),
        (
            format!("{level} select $1, id, $3 from outlet where tenant_id = $1"),
            "23503",
            "stock_level_tenant_id_item_id_fkey",
        ),
        (
            format!("{level} select tenant_id, outlet_id, item_id from stock_level where tenant_id = $1"),
            "23505",
            "stock_level_pkey",
        ),
        // A count movement names its count.
        (
            format!("{stamped}) select $1, outlet_id, item_id, 'count', 1, 0, 0, false, now(), date '2026-12-20' from stock_level where tenant_id = $1"),
            "23514",
            "stock_movement_count_check",
        ),
        // A movement has its level, and names a staff member of its tenant.
        (
            format!("{stamped}) select $1, outlet_id, gen_random_uuid(), 'goods_in', 1, 0, 0, false, now(), date '2026-12-20' from stock_level where tenant_id = $1"),
            "23503",
            "stock_movement_tenant_id_outlet_id_item_id_fkey",
        ),
        (
            format!("{stamped}, staff_id) select $1, outlet_id, item_id, 'goods_in', 1, 0, 0, false, now(), date '2026-12-20', $4 from stock_level where tenant_id = $1"),
            "23503",
            "stock_movement_tenant_id_staff_id_fkey",
        ),
        (
            format!("{stamped}, create_hash) select $1, outlet_id, item_id, 'goods_in', 1, 0, 0, false, now(), date '2026-12-20', decode('00', 'hex') from stock_level where tenant_id = $1"),
            "23514",
            "stock_movement_create_hash_check",
        ),
        (
            "insert into stock_movement (tenant_id, id, outlet_id, item_id, type, quantity_delta_milli,
                 unit_cost_e4, average_cost_after_e4, is_negative_after, occurred_at, business_date)
             select tenant_id, id, outlet_id, item_id, type, quantity_delta_milli, unit_cost_e4,
                    average_cost_after_e4, is_negative_after, occurred_at, business_date
             from stock_movement where tenant_id = $1"
                .to_owned(),
            "23505",
            "stock_movement_pkey",
        ),
        // A sale movement names its sale and its line, and takes stock out.
        (
            format!("{stamped}) select $1, outlet_id, item_id, 'sale', -1, 0, 0, false, now(), date '2026-12-20' from stock_level where tenant_id = $1"),
            "23514",
            "stock_movement_sale_check",
        ),
        (
            format!("{stamped}, sale_id) select $1, outlet_id, item_id, 'sale', -1, 0, 0, false, now(), date '2026-12-20', gen_random_uuid() from stock_level where tenant_id = $1"),
            "23514",
            "stock_movement_sale_check",
        ),
        (
            format!("{stamped}, sale_id, sale_line_id) select $1, l.outlet_id, l.item_id, 'sale', 1, 0, 0, false, now(), date '2026-12-20', s.sale_id, s.id from stock_level l, sale_line s where l.tenant_id = $1 and s.tenant_id = $1"),
            "23514",
            "stock_movement_sale_check",
        ),
        // The sale and the line belong to the tenant, and the line to that sale.
        (
            format!("{stamped}, sale_id) select $1, outlet_id, item_id, 'goods_in', 1, 0, 0, false, now(), date '2026-12-20', gen_random_uuid() from stock_level where tenant_id = $1"),
            "23503",
            "stock_movement_tenant_id_sale_id_fkey",
        ),
        (
            format!("{stamped}, sale_id, sale_line_id) select $1, l.outlet_id, l.item_id, 'sale', -1, 0, 0, false, now(), date '2026-12-20', s.sale_id, gen_random_uuid() from stock_level l, sale_line s where l.tenant_id = $1 and s.tenant_id = $1"),
            "23503",
            "stock_movement_tenant_id_sale_id_sale_line_id_fkey",
        ),
        // A line takes an item out of stock once.
        (
            format!("{stamped}, sale_id, sale_line_id) select $1, l.outlet_id, l.item_id, 'sale', -1, 0, 0, false, now(), date '2026-12-20', s.sale_id, s.id from stock_level l, sale_line s, generate_series(1, 2) where l.tenant_id = $1 and s.tenant_id = $1"),
            "23505",
            "stock_movement_tenant_id_sale_id_sale_line_id_item_id_key",
        ),
        // The cost of a line is not negative, and a flag reason is a code of the contract.
        (
            "update sale_line set cost_e4 = -1 where tenant_id = $1".to_owned(),
            "23514",
            "sale_line_cost_e4_check",
        ),
        (
            "update sale set flag_reasons = array['E-400015'] where tenant_id = $1".to_owned(),
            "23514",
            "sale_flag_reasons_check",
        ),
        // A level that has movements is not deleted.
        (
            "delete from stock_level where tenant_id = $1".to_owned(),
            "23001",
            "stock_movement_tenant_id_outlet_id_item_id_fkey",
        ),
        // A receipt names an outlet and a staff member of its tenant, and keeps a whole hash.
        (
            format!("insert into stock_receipt (tenant_id, id, outlet_id, staff_id, create_hash) select $1, gen_random_uuid(), $2, staff_id, {hash} from stock_receipt where tenant_id = $1"),
            "23503",
            "stock_receipt_tenant_id_outlet_id_fkey",
        ),
        (
            format!("insert into stock_receipt (tenant_id, id, outlet_id, staff_id, create_hash) select $1, gen_random_uuid(), outlet_id, $4, {hash} from stock_receipt where tenant_id = $1"),
            "23503",
            "stock_receipt_tenant_id_staff_id_fkey",
        ),
        (
            "insert into stock_receipt (tenant_id, id, outlet_id, staff_id, create_hash)
             select $1, gen_random_uuid(), outlet_id, staff_id, decode('00', 'hex')
             from stock_receipt where tenant_id = $1"
                .to_owned(),
            "23514",
            "stock_receipt_create_hash_check",
        ),
        (
            format!("insert into stock_receipt (tenant_id, id, outlet_id, staff_id, create_hash) select tenant_id, id, outlet_id, staff_id, {hash} from stock_receipt where tenant_id = $1"),
            "23505",
            "stock_receipt_pkey",
        ),
        // A count names an outlet and a staff member of its tenant, has a whole hash, a name of 1 to
        // 100 characters and no negative number of devices.
        (
            "insert into stock_count (tenant_id, id, outlet_id, counted_by, counted_at, business_date, total_difference_cost_e4, pending_device_count, create_hash, name) select $1, gen_random_uuid(), $2, counted_by, now(), business_date, 0, 0, create_hash, null from stock_count where tenant_id = $1".to_owned(),
            "23503",
            "stock_count_tenant_id_outlet_id_fkey",
        ),
        (
            "insert into stock_count (tenant_id, id, outlet_id, counted_by, counted_at, business_date, total_difference_cost_e4, pending_device_count, create_hash, name) select $1, gen_random_uuid(), outlet_id, $4, now(), business_date, 0, 0, create_hash, null from stock_count where tenant_id = $1".to_owned(),
            "23503",
            "stock_count_tenant_id_counted_by_fkey",
        ),
        (
            "insert into stock_count (tenant_id, id, outlet_id, counted_by, counted_at, business_date, total_difference_cost_e4, pending_device_count, create_hash, name) select $1, gen_random_uuid(), outlet_id, counted_by, now(), business_date, 0, 0, create_hash, '' from stock_count where tenant_id = $1".to_owned(),
            "23514",
            "stock_count_name_check",
        ),
        (
            "insert into stock_count (tenant_id, id, outlet_id, counted_by, counted_at, business_date, total_difference_cost_e4, pending_device_count, create_hash, name) select $1, gen_random_uuid(), outlet_id, counted_by, now(), business_date, 0, 0, create_hash, repeat('a', 101) from stock_count where tenant_id = $1".to_owned(),
            "23514",
            "stock_count_name_check",
        ),
        (
            "insert into stock_count (tenant_id, id, outlet_id, counted_by, counted_at, business_date, total_difference_cost_e4, pending_device_count, create_hash, name) select $1, gen_random_uuid(), outlet_id, counted_by, now(), business_date, 0, -1, create_hash, null from stock_count where tenant_id = $1".to_owned(),
            "23514",
            "stock_count_pending_device_count_check",
        ),
        (
            "insert into stock_count (tenant_id, id, outlet_id, counted_by, counted_at, business_date, total_difference_cost_e4, pending_device_count, create_hash, name) select $1, gen_random_uuid(), outlet_id, counted_by, now(), business_date, 0, 0, decode('00', 'hex'), null from stock_count where tenant_id = $1".to_owned(),
            "23514",
            "stock_count_create_hash_check",
        ),
        (
            "insert into stock_count (tenant_id, id, outlet_id, counted_by, counted_at, business_date, total_difference_cost_e4, pending_device_count, create_hash, name) select tenant_id, id, outlet_id, counted_by, now(), business_date, 0, 0, create_hash, null from stock_count where tenant_id = $1".to_owned(),
            "23505",
            "stock_count_pkey",
        ),
        // A line names a count and an item of its tenant, once. Its numbers agree and a movement
        // belongs to a difference.
        (
            "insert into stock_count_line (tenant_id, stock_count_id, item_id, item_name, expected_milli, counted_milli, difference_milli, difference_cost_e4, movement_id) select tenant_id, gen_random_uuid(), item_id, 'Item', 5000, 5000, 0, 0, null from stock_count_line where tenant_id = $1".to_owned(),
            "23503",
            "stock_count_line_tenant_id_stock_count_id_fkey",
        ),
        (
            "insert into stock_count_line (tenant_id, stock_count_id, item_id, item_name, expected_milli, counted_milli, difference_milli, difference_cost_e4, movement_id) select tenant_id, stock_count_id, $3, 'Item', 5000, 5000, 0, 0, null from stock_count_line where tenant_id = $1".to_owned(),
            "23503",
            "stock_count_line_tenant_id_item_id_fkey",
        ),
        (
            "insert into stock_count_line (tenant_id, stock_count_id, item_id, item_name, expected_milli, counted_milli, difference_milli, difference_cost_e4, movement_id) select tenant_id, stock_count_id, item_id, 'Item', 5000, 5000, 0, 0, null from stock_count_line where tenant_id = $1".to_owned(),
            "23505",
            "stock_count_line_pkey",
        ),
        (
            "insert into stock_count_line (tenant_id, stock_count_id, item_id, item_name, expected_milli, counted_milli, difference_milli, difference_cost_e4, movement_id) select tenant_id, stock_count_id, gen_random_uuid(), '', 5000, 5000, 0, 0, null from stock_count_line where tenant_id = $1".to_owned(),
            "23514",
            "stock_count_line_item_name_check",
        ),
        (
            "insert into stock_count_line (tenant_id, stock_count_id, item_id, item_name, expected_milli, counted_milli, difference_milli, difference_cost_e4, movement_id) select tenant_id, stock_count_id, gen_random_uuid(), repeat('a', 121), 5000, 5000, 0, 0, null from stock_count_line where tenant_id = $1".to_owned(),
            "23514",
            "stock_count_line_item_name_check",
        ),
        (
            "insert into stock_count_line (tenant_id, stock_count_id, item_id, item_name, expected_milli, counted_milli, difference_milli, difference_cost_e4, movement_id) select tenant_id, stock_count_id, gen_random_uuid(), 'Item', 0, -1, -1, 0, null from stock_count_line where tenant_id = $1".to_owned(),
            "23514",
            "stock_count_line_counted_milli_check",
        ),
        (
            "insert into stock_count_line (tenant_id, stock_count_id, item_id, item_name, expected_milli, counted_milli, difference_milli, difference_cost_e4, movement_id) select tenant_id, stock_count_id, gen_random_uuid(), 'Item', 1000000000000, 1000000000001, 1, 0, gen_random_uuid() from stock_count_line where tenant_id = $1".to_owned(),
            "23514",
            "stock_count_line_counted_milli_check",
        ),
        (
            "insert into stock_count_line (tenant_id, stock_count_id, item_id, item_name, expected_milli, counted_milli, difference_milli, difference_cost_e4, movement_id) select tenant_id, stock_count_id, gen_random_uuid(), 'Item', 5000, 5000, 1, 0, gen_random_uuid() from stock_count_line where tenant_id = $1".to_owned(),
            "23514",
            "stock_count_line_difference_milli_check",
        ),
        (
            "insert into stock_count_line (tenant_id, stock_count_id, item_id, item_name, expected_milli, counted_milli, difference_milli, difference_cost_e4, movement_id) select tenant_id, stock_count_id, gen_random_uuid(), 'Item', 1000000000001, 0, -1000000000001, 0, gen_random_uuid() from stock_count_line where tenant_id = $1".to_owned(),
            "23514",
            "stock_count_line_difference_milli_check",
        ),
        (
            "insert into stock_count_line (tenant_id, stock_count_id, item_id, item_name, expected_milli, counted_milli, difference_milli, difference_cost_e4, movement_id) select tenant_id, stock_count_id, gen_random_uuid(), 'Item', 5000, 5000, 0, 0, gen_random_uuid() from stock_count_line where tenant_id = $1".to_owned(),
            "23514",
            "stock_count_line_movement_id_check",
        ),
        // The count of a till is never negative.
        (
            "update device set last_pending_operation_count = -1 where tenant_id = $1".to_owned(),
            "23514",
            "device_last_pending_operation_count_check",
        ),
    ] {
        cases.push((sql, state, constraint));
    }
    for (sql, state, constraint) in &cases {
        let error = sqlx::query(sqlx::AssertSqlSafe(sql.clone()))
            .bind(a.tenant)
            .bind(b.outlet)
            .bind(b.item)
            .bind(b.staff)
            .execute(&mut superuser)
            .await
            .expect_err(sql);
        assert_sqlstate(&error, state);
        assert_eq!(
            database_error(&error).constraint(),
            Some(*constraint),
            "{sql}"
        );
    }

    // The ends of the ranges are valid, and the waste row of a refund moves nothing and names the
    // quantity that was lost.
    for values in [
        "'goods_in', null, 999999999999, null, 9999999999999, 9999999999999, null, repeat('a', 100)",
        "'adjustment', 'other', -999999999999, null, 0, 0, repeat('a', 500), null",
        "'waste', 'refund', 0, 999999999999, 12000, 12000, null, null",
        "'waste', 'staff_meal', -1, null, 0, 0, null, null",
        "'count', null, -1, null, 0, 0, null, null",
        "'refund_return', null, 1, null, 0, 0, null, null",
    ] {
        sqlx::query(sqlx::AssertSqlSafe(movement(values)))
            .bind(a.tenant)
            .execute(&mut superuser)
            .await
            .expect(values);
        // A refund names one row for each item of a line, so the next refund row would collide.
        if of_refund(values) {
            sqlx::query(
                "delete from stock_movement where tenant_id = $1 and refund_id is not null",
            )
            .bind(a.tenant)
            .execute(&mut superuser)
            .await
            .unwrap();
        }
    }
    // A movement of a sale, with the cost of its line, and the flag reason of a deduction that the
    // ledger cannot hold.
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "{stamped}, sale_id, sale_line_id)
         select $1, l.outlet_id, l.item_id, 'sale', -1, 0, 0, true, now(), date '2026-12-20',
                s.sale_id, s.id
         from stock_level l, sale_line s where l.tenant_id = $1 and s.tenant_id = $1"
    )))
    .bind(a.tenant)
    .execute(&mut superuser)
    .await
    .unwrap();
    sqlx::query(
        "update sale set flags = '{totals_mismatch}', flag_reasons = '{E-400014}'
         where tenant_id = $1",
    )
    .bind(a.tenant)
    .execute(&mut superuser)
    .await
    .unwrap();
    sqlx::query("update sale_line set cost_e4 = 0 where tenant_id = $1")
        .bind(a.tenant)
        .execute(&mut superuser)
        .await
        .unwrap();

    // The two flags follow the level: negative below 0, low at or below a threshold that is set.
    for (on_hand, threshold, negative, low) in [
        (-1_i64, None, true, false),
        (0, None, false, false),
        (0, Some(0_i64), false, true),
        (5000, Some(4999), false, false),
        (5000, Some(5000), false, true),
        (-1, Some(0), true, true),
        (999_999_999_999_999, Some(999_999_999_999), false, false),
        (-999_999_999_999_999, Some(0), true, true),
    ] {
        let (is_negative, is_low): (bool, bool) = sqlx::query_as(
            "update stock_level set on_hand_milli = $2, low_stock_threshold_milli = $3
             where tenant_id = $1 returning is_negative, is_low",
        )
        .bind(a.tenant)
        .bind(on_hand)
        .bind(threshold)
        .fetch_one(&mut superuser)
        .await
        .unwrap();
        assert_eq!(
            (is_negative, is_low),
            (negative, low),
            "{on_hand} {threshold:?}"
        );
    }
}

// The change log takes every entity that a till pulls, and refuses a name it does not know.
#[tokio::test]
async fn the_change_log_takes_each_pulled_entity_and_refuses_another() {
    let test_db = TestDb::start().await;
    let a = test_db.seed("A").await;
    let mut superuser = test_db.connect("postgres").await;
    let insert = "insert into sync_change (tenant_id, entity, record_id, scope_outlet_id, action, version)
                  values ($1, $2, gen_random_uuid(), '00000000-0000-0000-0000-000000000000', 'upsert', $3)";

    for (version, entity) in [
        "outlet",
        "role",
        "staff_profile",
        "discount",
        "category",
        "item",
        "modifier_group",
        "modifier",
        "cash_refund",
        "ingredient",
        "sale_refund",
    ]
    .into_iter()
    .enumerate()
    {
        sqlx::query(insert)
            .bind(a.tenant)
            .bind(entity)
            .bind(1000 + i64::try_from(version).unwrap())
            .execute(&mut superuser)
            .await
            .expect(entity);
    }
    let error = sqlx::query(insert)
        .bind(a.tenant)
        .bind("sale")
        .bind(2000_i64)
        .execute(&mut superuser)
        .await
        .unwrap_err();
    assert_sqlstate(&error, "23514");
    assert_eq!(
        database_error(&error).constraint(),
        Some("sync_change_entity_check")
    );
}

// The rules that no route may break, so the schema holds them whatever a route does.
#[tokio::test]
async fn the_schema_holds_the_rules_of_receipt_settings_and_printers() {
    let test_db = TestDb::start().await;
    let a = test_db.seed("A").await;
    let b = test_db.seed("B").await;
    let mut superuser = test_db.connect("postgres").await;

    // $1 is tenant A, $2 its device and $3 the device of tenant B. The seed made one default
    // printer on the device of A.
    for (sql, state, constraint) in [
        (
            "update receipt_settings set header_text = '' where tenant_id = $1",
            "23514",
            "receipt_settings_header_text_check",
        ),
        (
            "update receipt_settings set header_text = repeat('a', 301) where tenant_id = $1",
            "23514",
            "receipt_settings_header_text_check",
        ),
        (
            "update receipt_settings set footer_text = '' where tenant_id = $1",
            "23514",
            "receipt_settings_footer_text_check",
        ),
        (
            "update receipt_settings set footer_text = repeat('a', 301) where tenant_id = $1",
            "23514",
            "receipt_settings_footer_text_check",
        ),
        (
            "update receipt_settings set paper_width = 'mm100' where tenant_id = $1",
            "23514",
            "receipt_settings_paper_width_check",
        ),
        (
            "update receipt_settings set paper_width = null where tenant_id = $1",
            "23502",
            "",
        ),
        (
            "insert into device_printer (tenant_id, id, device_id, name, connection, address, create_hash)
             values ($1, gen_random_uuid(), $2, repeat('a', 41), 'usb', 'usb-2', decode(repeat('00', 32), 'hex'))",
            "23514",
            "device_printer_name_check",
        ),
        (
            "insert into device_printer (tenant_id, id, device_id, name, connection, address, create_hash)
             values ($1, gen_random_uuid(), $2, 'Dapur', 'usb', repeat('a', 101), decode(repeat('00', 32), 'hex'))",
            "23514",
            "device_printer_address_check",
        ),
        (
            "insert into device_printer (tenant_id, id, device_id, name, connection, address, create_hash)
             values ($1, gen_random_uuid(), $2, 'Dapur', 'serial', 'com1', decode(repeat('00', 32), 'hex'))",
            "23514",
            "device_printer_connection_check",
        ),
        (
            "insert into device_printer
                 (tenant_id, id, device_id, name, connection, address, paper_width, create_hash)
             values ($1, gen_random_uuid(), $2, 'Dapur', 'usb', 'usb-2', 'mm100', decode(repeat('00', 32), 'hex'))",
            "23514",
            "device_printer_paper_width_check",
        ),
        (
            "insert into device_printer (tenant_id, id, device_id, name, connection, address, create_hash)
             values ($1, gen_random_uuid(), $2, 'Dapur', 'usb', 'usb-2', decode(repeat('00', 31), 'hex'))",
            "23514",
            "device_printer_create_hash_check",
        ),
        // A device has one default printer at most, and a printer cannot sit on a device of
        // another tenant.
        (
            "insert into device_printer
                 (tenant_id, id, device_id, name, connection, address, is_default, create_hash)
             values ($1, gen_random_uuid(), $2, 'Dapur', 'usb', 'usb-2', true, decode(repeat('00', 32), 'hex'))",
            "23505",
            "device_printer_tenant_id_device_id_default_key",
        ),
        (
            "insert into device_printer (tenant_id, id, device_id, name, connection, address, create_hash)
             values ($1, gen_random_uuid(), $3, 'Dapur', 'usb', 'usb-2', decode(repeat('00', 32), 'hex'))",
            "23503",
            "device_printer_tenant_id_device_id_fkey",
        ),
    ] {
        let error = sqlx::query(sql)
            .bind(a.tenant)
            .bind(a.device)
            .bind(b.device)
            .execute(&mut superuser)
            .await
            .expect_err(sql);
        assert_sqlstate(&error, state);
        if !constraint.is_empty() {
            assert_eq!(
                database_error(&error).constraint(),
                Some(constraint),
                "{sql}"
            );
        }
    }

    // The ends are valid: a text of 300 characters, a name of 40, an override of the paper width,
    // and any number of printers that are not the default. Another tenant has its own default.
    for sql in [
        "update receipt_settings set header_text = repeat('a', 300), footer_text = E'a\\nb', paper_width = 'mm80'
         where tenant_id = $1",
        "insert into device_printer
             (tenant_id, id, device_id, name, connection, address, paper_width, create_hash)
         values ($1, gen_random_uuid(), $2, repeat('a', 40), 'network', repeat('a', 100), 'mm80',
                 decode(repeat('00', 32), 'hex'))",
        "insert into device_printer
             (tenant_id, id, device_id, name, connection, address, create_hash)
         values ($1, gen_random_uuid(), $2, 'Dapur', 'bluetooth', 'aa:bb', decode(repeat('00', 32), 'hex'))",
    ] {
        sqlx::query(sql)
            .bind(a.tenant)
            .bind(a.device)
            .execute(&mut superuser)
            .await
            .unwrap();
    }
    let defaults: i64 = sqlx::query_scalar(
        "select count(*) from device_printer where tenant_id = $1 and is_default",
    )
    .bind(a.tenant)
    .fetch_one(&mut superuser)
    .await
    .unwrap();
    assert_eq!(defaults, 1);
}

// A change of the business day schedule deletes the rows that have not started and adds one, so
// no row is ever edited. A staff assignment is added or removed the same way.
#[tokio::test]
async fn the_app_role_cannot_edit_a_schedule_row_or_an_assignment() {
    let test_db = TestDb::start().await;
    let a = test_db.seed("A").await;
    let database = test_db.database();

    for sql in [
        "update outlet_business_day set time_zone = 'Asia/Makassar'",
        "update outlet_business_day set effective_from = now()",
        "update staff_outlet set outlet_id = outlet_id",
        "update staff_outlet set staff_id = staff_id",
    ] {
        let tx = TenantTx::begin(&database, a.tenant).await.unwrap();
        let error = tx.execute_raw(raw(sql, [])).await.unwrap_err();
        assert_denied(error);
    }
}

// A stored business date never changes, so a row that has started is never deleted, even by the
// code that deletes the rows of a change that has not started.
#[tokio::test]
async fn the_app_role_deletes_only_schedule_rows_that_have_not_started() {
    let test_db = TestDb::start().await;
    let a = test_db.seed("A").await;
    let database = test_db.database();

    let tx = TenantTx::begin(&database, a.tenant).await.unwrap();
    let started = tx
        .execute_raw(raw(
            "delete from outlet_business_day where effective_from = '-infinity'",
            [],
        ))
        .await
        .unwrap();
    assert_eq!(started.rows_affected(), 0);
    tx.execute_raw(raw(
        "insert into outlet_business_day
             (tenant_id, outlet_id, effective_from, time_zone, business_day_cutoff)
         values ($1, $2, now() + interval '1 day', 'Asia/Jakarta', '04:00')",
        [a.tenant.into(), a.outlet.into()],
    ))
    .await
    .unwrap();
    let pending = tx
        .execute_raw(raw(
            "delete from outlet_business_day where effective_from > now()",
            [],
        ))
        .await
        .unwrap();
    assert_eq!(pending.rows_affected(), 1);
}

#[tokio::test]
async fn an_outlet_keeps_its_create_hash_and_takes_only_known_zones_and_whole_minute_cutoffs() {
    let test_db = TestDb::start().await;
    let a = test_db.seed("A").await;
    let database = test_db.database();
    let mut superuser = test_db.connect("postgres").await;

    let tx = TenantTx::begin(&database, a.tenant).await.unwrap();
    let error = tx
        .execute_raw(raw("update outlet set create_hash = null", []))
        .await
        .unwrap_err();
    assert_denied(error);
    drop(tx);

    for sql in [
        "update outlet set time_zone = 'Asia/Tokyo'",
        "update outlet set business_day_cutoff = '04:00:30'",
        "update outlet set create_hash = '\\x00'",
        "update outlet set address = ''",
        "update outlet set phone = ' 0541'",
        "update outlet_business_day set time_zone = 'UTC'",
        "update outlet_business_day set business_day_cutoff = '04:00:30'",
    ] {
        let error = sqlx::raw_sql(sqlx::AssertSqlSafe(sql.to_owned()))
            .execute(&mut superuser)
            .await
            .unwrap_err();
        assert_sqlstate(&error, "23514");
    }
}

#[tokio::test]
async fn a_subscription_period_has_both_ends_in_order_and_a_known_interval() {
    let test_db = TestDb::start().await;
    test_db.seed("A").await;
    let mut superuser = test_db.connect("postgres").await;
    for sql in [
        "update subscription set current_period_start = now()",
        "update subscription set current_period_end = now()",
        "update subscription set current_period_start = now(), current_period_end = now()",
        "update subscription set billing_interval = 'weekly'",
        "update subscription set trial_ends_at = 'infinity'",
    ] {
        let error = sqlx::raw_sql(sqlx::AssertSqlSafe(sql.to_owned()))
            .execute(&mut superuser)
            .await
            .unwrap_err();
        assert_sqlstate(&error, "23514");
    }
    sqlx::raw_sql(
        "update subscription set billing_interval = 'yearly',
            current_period_start = now(), current_period_end = now() + interval '1 year'",
    )
    .execute(&mut superuser)
    .await
    .unwrap();
}

#[tokio::test]
async fn the_identity_tables_are_closed_to_the_app_role() {
    let test_db = TestDb::start().await;
    let mut app = test_db.connect("lumio_app").await;
    for table in IDENTITY_TABLES {
        for sql in [
            format!("select * from {table}"),
            format!("select count(*) from {table}"),
            format!("delete from {table}"),
        ] {
            let error = sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
                .execute(&mut app)
                .await
                .unwrap_err();
            assert_sqlstate(&error, "42501");
        }
    }
    // Only a call of an identity function gets through.
    let status: String =
        sqlx::query_scalar("select identity_start_registration('siti@example.test', '123456')")
            .fetch_one(&mut app)
            .await
            .unwrap();
    assert_eq!(status, "code_stored");
}

// The API checks a password against the hash it read, then completes the sign-in. A reset that
// replaces the hash in between must not leave the checked password a session.
#[tokio::test]
async fn a_password_checked_against_a_replaced_hash_starts_no_session() {
    let test_db = TestDb::start().await;
    let a = test_db.seed("A").await;
    let mut superuser = test_db.connect("postgres").await;
    let account = seed_account(&mut superuser, a.tenant).await;
    sqlx::query("update staff set account_id = $1 where id = $2")
        .bind(account)
        .bind(a.staff)
        .execute(&mut superuser)
        .await
        .unwrap();

    let mut app = test_db.connect("lumio_app").await;
    let mut complete = async |checked_hash: Option<&str>, token: &str| -> bool {
        sqlx::query_scalar(
            "select identity_complete_sign_in('siti@example.test', $1, true, sha256($2), repeat('a', 64))",
        )
        .bind(checked_hash)
        .bind(token.as_bytes())
        .fetch_one(&mut app)
        .await
        .unwrap()
    };
    assert!(!complete(Some("replaced-hash"), "first").await);
    assert!(!complete(None, "second").await);
    let credentials: i64 = sqlx::query_scalar("select count(*) from credential")
        .fetch_one(&mut superuser)
        .await
        .unwrap();
    assert_eq!(credentials, 0);

    assert!(complete(Some("current-hash"), "third").await);
}

// The function that a deactivation calls takes the profile id from the caller, so it must read the
// account under the tenant of the caller's transaction and reach no other tenant's.
#[tokio::test]
async fn revoking_a_staff_profile_reaches_only_the_tenant_of_the_transaction() {
    let test_db = TestDb::start().await;
    let a = test_db.seed("A").await;
    let b = test_db.seed("B").await;
    let mut superuser = test_db.connect("postgres").await;
    for (tenant, staff, email) in [
        (a.tenant, a.staff, "siti@example.test"),
        (b.tenant, b.staff, "budi@example.test"),
    ] {
        sqlx::query(
            "with a as (insert into account (tenant_id, email, password_hash)
                        values ($1, $3, 'hash') returning id),
                  s as (update staff set account_id = (select id from a) where id = $2),
                  c as (insert into credential (tenant_id, account_id, kind, token_hash, csrf_token,
                                                last_used_at, idle_expires_at, expires_at)
                        select $1, id, 'web_session', sha256(convert_to($3, 'UTF8')), repeat('a', 64), now(),
                               now() + interval '1 hour', now() + interval '2 hours'
                        from a)
             select 1",
        )
        .bind(tenant)
        .bind(staff)
        .bind(email)
        .execute(&mut superuser)
        .await
        .unwrap();
    }
    let database = test_db.database();
    let revoke = async |tenant: Uuid, staff: Uuid| -> bool {
        let tx = TenantTx::begin(&database, tenant).await.unwrap();
        let row = tx
            .query_one_raw(raw(
                "select identity_revoke_staff_credentials($1) as revoked",
                [staff.into()],
            ))
            .await
            .unwrap()
            .unwrap();
        tx.commit().await.unwrap();
        row.try_get("", "revoked").unwrap()
    };
    let credentials = async |superuser: &mut PgConnection, tenant: Uuid| -> i64 {
        sqlx::query_scalar("select count(*) from credential where tenant_id = $1")
            .bind(tenant)
            .fetch_one(superuser)
            .await
            .unwrap()
    };

    assert!(!revoke(a.tenant, b.staff).await);
    assert_eq!(credentials(&mut superuser, b.tenant).await, 1);
    assert!(!revoke(b.tenant, Uuid::nil()).await);

    // Outside any transaction there is no tenant, so there is no account to reach.
    let mut app = test_db.connect("lumio_app").await;
    let outside: bool = sqlx::query_scalar("select identity_revoke_staff_credentials($1)")
        .bind(a.staff)
        .fetch_one(&mut app)
        .await
        .unwrap();
    assert!(!outside);
    assert_eq!(credentials(&mut superuser, a.tenant).await, 1);

    assert!(revoke(a.tenant, a.staff).await);
    assert_eq!(credentials(&mut superuser, a.tenant).await, 0);
    assert_eq!(credentials(&mut superuser, b.tenant).await, 1);
}

// A change checks the current password against the hash it read, then writes. A reset or another
// change that replaces the hash in between must make the write fail and count as a wrong password.
#[tokio::test]
async fn a_change_checked_against_a_replaced_hash_changes_nothing() {
    let test_db = TestDb::start().await;
    let a = test_db.seed("A").await;
    let mut superuser = test_db.connect("postgres").await;
    let account = seed_account(&mut superuser, a.tenant).await;

    let mut app = test_db.connect("lumio_app").await;
    let mut change = async |checked_hash: &str| -> bool {
        sqlx::query_scalar(
            "select identity_change_password($1, $2, true, 'new-hash', sha256('keep'))",
        )
        .bind(account)
        .bind(checked_hash)
        .fetch_one(&mut app)
        .await
        .unwrap()
    };
    assert!(!change("replaced-hash").await);
    let (hash, failures): (String, i32) =
        sqlx::query_as("select password_hash, failed_sign_ins from account")
            .fetch_one(&mut superuser)
            .await
            .unwrap();
    assert_eq!((hash.as_str(), failures), ("current-hash", 1));

    assert!(change("current-hash").await);
    let hash: String = sqlx::query_scalar("select password_hash from account")
        .fetch_one(&mut superuser)
        .await
        .unwrap();
    assert_eq!(hash, "new-hash");
}

// A token that is used, expired or made for no account resets nothing, whoever calls it.
#[tokio::test]
async fn a_reset_token_works_once_and_only_for_an_account() {
    let test_db = TestDb::start().await;
    let a = test_db.seed("A").await;
    let mut superuser = test_db.connect("postgres").await;
    let account = seed_account(&mut superuser, a.tenant).await;
    for (name, account_id, expires) in [
        ("live", Some(account), "now() + interval '1 minute'"),
        ("expired", Some(account), "now() - interval '1 second'"),
        ("decoy", None, "now() + interval '1 minute'"),
    ] {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "insert into reset_token (account_id, token_hash, expires_at)
             values ($1, sha256($2), {expires})"
        )))
        .bind(account_id)
        .bind(name.as_bytes())
        .execute(&mut superuser)
        .await
        .unwrap();
    }

    let mut app = test_db.connect("lumio_app").await;
    let mut reset = async |name: &str| -> bool {
        sqlx::query_scalar("select identity_reset_password(sha256($1), 'new-hash')")
            .bind(name.as_bytes())
            .fetch_one(&mut app)
            .await
            .unwrap()
    };
    assert!(!reset("expired").await);
    assert!(!reset("decoy").await);
    assert!(!reset("unknown").await);
    assert!(reset("live").await);
    assert!(!reset("live").await);
}

// The function reads an invitation before it knows the tenant, so the policy that lets it is read
// only and for the platform role. Everything else about the table stays with the tenant.
#[tokio::test]
async fn an_invitation_is_read_and_written_only_within_its_tenant_and_accepted_once() {
    let test_db = TestDb::start().await;
    let a = test_db.seed("A").await;
    let b = test_db.seed("B").await;
    let mut superuser = test_db.connect("postgres").await;
    let profile_of = async |superuser: &mut PgConnection, tenant: Uuid| -> Uuid {
        sqlx::query_scalar(
            "insert into staff (tenant_id, name, role_id, has_all_outlets)
             select tenant_id, 'Dewi', id, false from role where tenant_id = $1 returning id",
        )
        .bind(tenant)
        .fetch_one(superuser)
        .await
        .unwrap()
    };
    let profile_a = profile_of(&mut superuser, a.tenant).await;
    let profile_b = profile_of(&mut superuser, b.tenant).await;
    for (tenant, creator, profile, token, email) in [
        (a.tenant, a.staff, profile_a, "token-a", "dewi@example.test"),
        (b.tenant, b.staff, profile_b, "token-b", "budi@example.test"),
    ] {
        sqlx::query(
            "insert into invitation
                 (tenant_id, id, staff_id, email, token_hash, expires_at, created_by, create_hash)
             values ($1, gen_random_uuid(), $2, $3, sha256($4), now() + interval '7 days', $5,
                     sha256('create'))",
        )
        .bind(tenant)
        .bind(profile)
        .bind(email)
        .bind(token.as_bytes())
        .bind(creator)
        .execute(&mut superuser)
        .await
        .unwrap();
    }
    let database = test_db.database();

    // The app role sees its own tenant's row, and none outside a tenant transaction.
    let tx = TenantTx::begin(&database, a.tenant).await.unwrap();
    let rows = tx
        .query_all_raw(raw("select email from invitation", []))
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0].try_get::<String>("", "email").unwrap(),
        "dewi@example.test"
    );
    // Only the cancel and the replace are the app role's to write.
    for sql in [
        "update invitation set accepted_at = now()",
        "update invitation set token_hash = sha256('other')",
        "update invitation set email = 'x@example.test'",
        "update invitation set expires_at = now()",
        "delete from invitation",
    ] {
        let tx = TenantTx::begin(&database, a.tenant).await.unwrap();
        assert_denied(tx.execute_raw(raw(sql, [])).await.unwrap_err());
    }
    let cancelled = tx
        .execute_raw(raw("update invitation set cancelled_at = now()", []))
        .await
        .unwrap();
    assert_eq!(cancelled.rows_affected(), 1);
    drop(tx);
    let mut app = test_db.connect("lumio_app").await;
    let outside: i64 = sqlx::query_scalar("select count(*) from invitation")
        .fetch_one(&mut app)
        .await
        .unwrap();
    assert_eq!(outside, 0);

    // The platform policy lets the function read, and nothing else: no write and no other role.
    let platform_reads: i64 = sqlx::query_scalar(
        "select count(*) from pg_policy p where p.polrelid = 'invitation'::regclass
           and p.polname = 'platform_read' and p.polcmd = 'r'
           and p.polroles = array['lumio_owner'::regrole::oid]",
    )
    .fetch_one(&mut superuser)
    .await
    .unwrap();
    assert_eq!(platform_reads, 1);

    let accept = async |app: &mut PgConnection, token: &str| -> String {
        sqlx::query_scalar("select identity_accept_invitation(sha256($1), 'new-hash', now())")
            .bind(token.as_bytes())
            .fetch_one(app)
            .await
            .unwrap()
    };
    assert_eq!(accept(&mut app, "unknown").await, "invalid");
    assert_eq!(accept(&mut app, "token-a").await, "accepted");
    assert_eq!(accept(&mut app, "token-a").await, "invalid");
    // The tenant setting the function made does not outlive the call on the connection.
    let leftover: Option<String> =
        sqlx::query_scalar("select current_setting('app.tenant_id', true)")
            .fetch_one(&mut app)
            .await
            .unwrap();
    assert!(
        leftover.as_ref().is_none_or(|value| value.is_empty()),
        "{leftover:?}"
    );
    let accounts: Vec<(Uuid, String)> =
        sqlx::query_as("select tenant_id, email from account order by email")
            .fetch_all(&mut superuser)
            .await
            .unwrap();
    assert_eq!(accounts, [(a.tenant, "dewi@example.test".to_owned())]);
    let linked: Uuid = sqlx::query_scalar("select account_id from staff where id = $1")
        .bind(profile_a)
        .fetch_one(&mut superuser)
        .await
        .unwrap();
    let same: Uuid = sqlx::query_scalar("select id from account")
        .fetch_one(&mut superuser)
        .await
        .unwrap();
    assert_eq!(linked, same);
    let entries: i64 = sqlx::query_scalar(
        "select count(*) from audit_event where action = 'invitation.accept' and tenant_id = $1",
    )
    .bind(a.tenant)
    .fetch_one(&mut superuser)
    .await
    .unwrap();
    assert_eq!(entries, 1);

    // An email that already has an account, here the one just made, accepts nothing.
    sqlx::query("update invitation set email = 'dewi@example.test' where tenant_id = $1")
        .bind(b.tenant)
        .execute(&mut superuser)
        .await
        .unwrap();
    assert_eq!(accept(&mut app, "token-b").await, "account_exists");
    let pending: i64 = sqlx::query_scalar(
        "select count(*) from invitation where tenant_id = $1 and accepted_at is null",
    )
    .bind(b.tenant)
    .fetch_one(&mut superuser)
    .await
    .unwrap();
    assert_eq!(pending, 1);
}

#[tokio::test]
async fn tenant_tx_cannot_create_or_delete_a_tenant() {
    let test_db = TestDb::start().await;
    let a = test_db.seed("A").await;
    let database = test_db.database();

    // No tenant has this id, so the policy would admit the row: only the missing INSERT privilege
    // stops a TenantTx from creating a tenant.
    let c = Uuid::from_u128(0xcc);
    let tx = TenantTx::begin(&database, c).await.unwrap();
    let error = tx
        .execute_raw(raw(
            "insert into tenant (id, name) values ($1, 'C')",
            [c.into()],
        ))
        .await
        .unwrap_err();
    assert_denied(error);
    drop(tx);

    // With a DELETE privilege the restrict foreign keys would raise 23503 instead.
    let tx = TenantTx::begin(&database, a.tenant).await.unwrap();
    let error = tx
        .execute_raw(raw("delete from tenant where id = $1", [a.tenant.into()]))
        .await
        .unwrap_err();
    assert_denied(error);
}

#[tokio::test]
async fn updates_and_deletes_cannot_touch_another_tenant() {
    let test_db = TestDb::start().await;
    let a = test_db.seed("A").await;
    let b = test_db.seed("B").await;
    let database = test_db.database();

    let tx = TenantTx::begin(&database, a.tenant).await.unwrap();
    let renamed = outlet::Entity::update_many()
        .col_expr(outlet::Column::Name, Expr::value("taken"))
        .filter(outlet::Column::Id.eq(b.outlet))
        .exec(&tx)
        .await
        .unwrap();
    assert_eq!(renamed.rows_affected, 0);
    let deleted = device::Entity::delete_many()
        .filter(device::Column::TenantId.eq(b.tenant))
        .exec(&tx)
        .await
        .unwrap();
    assert_eq!(deleted.rows_affected, 0);
    let renamed = tx
        .execute_raw(raw(
            "update tenant set name = 'taken' where id = $1",
            [b.tenant.into()],
        ))
        .await
        .unwrap();
    assert_eq!(renamed.rows_affected(), 0);
    let deleted = tx
        .execute_raw(raw(
            "delete from legal_entity where tenant_id = $1",
            [b.tenant.into()],
        ))
        .await
        .unwrap();
    assert_eq!(deleted.rows_affected(), 0);
    let renamed = tx
        .execute_unprepared(&format!(
            "update outlet set name = 'taken' where tenant_id = '{}'",
            b.tenant
        ))
        .await
        .unwrap();
    assert_eq!(renamed.rows_affected(), 0);
    let deleted = tx
        .execute_unprepared(&format!(
            "delete from device where tenant_id = '{}'",
            b.tenant
        ))
        .await
        .unwrap();
    assert_eq!(deleted.rows_affected(), 0);
    for table in ["outlet_business_day", "staff_outlet", "outlet_tender"] {
        let deleted = tx
            .execute_raw(raw(
                &format!("delete from {table} where tenant_id = $1"),
                [b.tenant.into()],
            ))
            .await
            .unwrap();
        assert_eq!(deleted.rows_affected(), 0, "{table}");
    }
    for sql in [
        "update tender set name = 'taken' where tenant_id = $1",
        "update discount set name = 'taken' where tenant_id = $1",
        "update bill_settings set is_tax_inclusive = true where tenant_id = $1",
        "update outlet_bill_settings set pbjt_rate_bp = 100 where tenant_id = $1",
    ] {
        let updated = tx.execute_raw(raw(sql, [b.tenant.into()])).await.unwrap();
        assert_eq!(updated.rows_affected(), 0, "{sql}");
    }
    tx.commit().await.unwrap();

    let tx = TenantTx::begin(&database, a.tenant).await.unwrap();
    let error = tx
        .execute_raw(raw("update outlet set tenant_id = $1", [b.tenant.into()]))
        .await
        .unwrap_err();
    assert_sqlstate(driver_error(&error), "42501");
    drop(tx);

    let tx = TenantTx::begin(&database, b.tenant).await.unwrap();
    let b_outlet = outlet::Entity::find_by_id((b.tenant, b.outlet))
        .one(&tx)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(b_outlet.name, "B Pusat");
    let devices = device::Entity::find().all(&tx).await.unwrap();
    assert_eq!(model_ids(&devices, |row| row.id), [b.device]);
    let b_legal_entity = legal_entity::Entity::find_by_id((b.tenant, b.legal_entity))
        .one(&tx)
        .await
        .unwrap();
    assert!(b_legal_entity.is_some());
}

#[tokio::test]
async fn dropping_a_tenant_tx_discards_its_writes() {
    let test_db = TestDb::start().await;
    let a = test_db.seed("A").await;
    // One connection, so the second TenantTx reuses the connection the dropped one held.
    let database = Database::new(test_db.app_pool(1));

    let tx = TenantTx::begin(&database, a.tenant).await.unwrap();
    legal_entity::ActiveModel {
        tenant_id: Set(a.tenant),
        name: Set("PT A Dua".to_owned()),
        ..Default::default()
    }
    .insert(&tx)
    .await
    .unwrap();
    drop(tx);

    let tx = TenantTx::begin(&database, a.tenant).await.unwrap();
    let legal_entities = legal_entity::Entity::find().all(&tx).await.unwrap();
    assert_eq!(model_ids(&legal_entities, |row| row.id), [a.legal_entity]);
}

// A client that disconnects drops its TenantTx while a statement is still running.
#[tokio::test]
async fn dropping_a_tenant_tx_mid_statement_releases_a_clean_connection() {
    let test_db = TestDb::start().await;
    let a = test_db.seed("A").await;
    let b = test_db.seed("B").await;
    // One connection, so the reads below run on the connection the dropped TenantTx used.
    let pool = test_db.app_pool(1);
    let database = Database::new(pool.clone());

    let tx = TenantTx::begin(&database, a.tenant).await.unwrap();
    let tx_pid = backend_pid(&tx).await;
    let slow = tx.query_all_raw(raw("select pg_sleep(1), id from outlet", []));
    assert!(
        tokio::time::timeout(Duration::from_millis(100), slow)
            .await
            .is_err()
    );
    drop(tx);

    assert_session_after_release(&pool, tx_pid, "dropped mid-statement").await;
    let tx = TenantTx::begin(&database, b.tenant).await.unwrap();
    let outlets = tx
        .query_all_raw(raw("select id from outlet", []))
        .await
        .unwrap();
    assert_eq!(uuids(&outlets), [b.outlet]);
}

#[tokio::test]
async fn a_pool_for_a_role_that_bypasses_rls_cannot_connect() {
    let test_db = TestDb::start().await;
    let a = test_db.seed("A").await;
    sqlx::raw_sql(
        "create role bypasser login nosuperuser bypassrls;
         do $$ begin
             execute format('grant connect on database %I to bypasser', current_database());
         end $$",
    )
    .execute(&mut test_db.connect("postgres").await)
    .await
    .unwrap();
    for role in ["postgres", "lumio_owner", "bypasser"] {
        let database = Database::new(db::pool(&test_db.url(role), NonZeroU32::MIN));
        let error = database.connect_once().await.unwrap().unwrap_err();
        assert!(
            matches!(&error, sqlx::Error::Configuration(message)
                if message.to_string().contains("bypass row-level security")),
            "{role}: {error:?}"
        );
        // The pool keeps retrying until its acquire timeout, so this takes 5 s.
        assert!(
            TenantTx::begin(&database, a.tenant).await.is_err(),
            "{role}"
        );
    }
}

#[tokio::test]
async fn renaming_bumps_updated_at_and_nothing_else() {
    let test_db = TestDb::start().await;
    let a = test_db.seed("A").await;
    let database = test_db.database();

    let tx = TenantTx::begin(&database, a.tenant).await.unwrap();
    let seeded = outlet::Entity::find_by_id((a.tenant, a.outlet))
        .one(&tx)
        .await
        .unwrap()
        .unwrap();
    let mut rename: outlet::ActiveModel = seeded.clone().into();
    rename.name = Set("A Baru".to_owned());
    let renamed = rename.update(&tx).await.unwrap();
    tx.commit().await.unwrap();
    assert!(renamed.updated_at > seeded.updated_at, "{renamed:?}");
    assert_eq!(
        (renamed.tenant_id, renamed.id, renamed.created_at),
        (seeded.tenant_id, seeded.id, seeded.created_at)
    );

    // A new transaction, so now() differs: only the unchanged row keeps updated_at as it was.
    let tx = TenantTx::begin(&database, a.tenant).await.unwrap();
    let same_name = outlet::Entity::update_many()
        .col_expr(outlet::Column::Name, Expr::value("A Baru"))
        .filter(outlet::Column::Id.eq(a.outlet))
        .exec(&tx)
        .await
        .unwrap();
    assert_eq!(same_name.rows_affected, 1);
    let reread = outlet::Entity::find_by_id((a.tenant, a.outlet))
        .one(&tx)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(reread.updated_at, renamed.updated_at);
}

#[tokio::test]
async fn no_tenant_context_after_tenant_tx_ends() {
    let test_db = TestDb::start().await;
    let a = test_db.seed("A").await;
    // One connection, so the query after the TenantTx runs on the connection it used.
    let pool = test_db.app_pool(1);
    let database = Database::new(pool.clone());

    for commit in [true, false] {
        let tx = TenantTx::begin(&database, a.tenant).await.unwrap();
        let tx_pid = backend_pid(&tx).await;
        let outlets = tx
            .query_all_raw(raw("select id from outlet", []))
            .await
            .unwrap();
        assert_eq!(uuids(&outlets), [a.outlet]);
        if commit {
            tx.commit().await.unwrap();
        } else {
            drop(tx);
        }

        assert_session_after_release(&pool, tx_pid, &format!("commit: {commit}")).await;
    }
}

#[tokio::test]
async fn session_state_set_in_a_tenant_tx_does_not_reach_the_next_borrower() {
    let test_db = TestDb::start().await;
    let a = test_db.seed("A").await;
    let b = test_db.seed("B").await;
    // One connection, so every borrow below gets the connection the first TenantTx used.
    let pool = test_db.app_pool(1);
    let database = Database::new(pool.clone());

    let tx = TenantTx::begin(&database, a.tenant).await.unwrap();
    let tx_pid = backend_pid(&tx).await;
    tx.execute_unprepared(&format!("set app.tenant_id = '{}'", a.tenant))
        .await
        .unwrap();
    tx.execute_unprepared("declare c cursor with hold for select id from outlet")
        .await
        .unwrap();
    tx.execute_unprepared("listen tenant_events; select pg_advisory_lock(1)")
        .await
        .unwrap();
    tx.commit().await.unwrap();

    assert_session_after_release(&pool, tx_pid, "commit").await;

    let tx = TenantTx::begin(&database, b.tenant).await.unwrap();
    assert_eq!(backend_pid(&tx).await, tx_pid);
    let error = tx.execute_unprepared("fetch all from c").await.unwrap_err();
    assert_sqlstate(driver_error(&error), "34000");
}

// Settles whether a SeaORM transaction keeps one pooled connection for its whole life. A
// connection swapped underneath would carry no tenant setting and return zero rows, not an
// error, so the reads assert exact rows.
#[tokio::test]
async fn tenant_tx_holds_one_connection_for_its_whole_life() {
    let test_db = TestDb::start().await;
    let a = test_db.seed("A").await;
    let b = test_db.seed("B").await;
    let database = Database::new(test_db.app_pool(3));
    let tenant_ids = async |tx: &TenantTx| {
        uuids(
            &tx.query_all_raw(raw("select id from tenant", []))
                .await
                .unwrap(),
        )
    };

    let a_tx = TenantTx::begin(&database, a.tenant).await.unwrap();
    let a_pid = backend_pid(&a_tx).await;
    for _ in 0..5 {
        let b_tx = TenantTx::begin(&database, b.tenant).await.unwrap();
        let b_pid = backend_pid(&b_tx).await;
        assert_eq!(tenant_ids(&b_tx).await, [b.tenant]);
        b_tx.commit().await.unwrap();
        assert_ne!(b_pid, a_pid);
        assert_eq!(backend_pid(&a_tx).await, a_pid);
        assert_eq!(tenant_ids(&a_tx).await, [a.tenant]);
    }
    a_tx.commit().await.unwrap();
}

#[tokio::test]
async fn readiness_answers_the_documented_200_when_the_database_answers() {
    let test_db = TestDb::start().await;
    let app = lumio_api::app(app_parts(test_db.database()));
    let response = app
        .oneshot(Request::get("/health/ready").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let document: serde_json::Value = serde_json::from_str(&lumio_api::openapi_json()).unwrap();
    assert_eq!(
        body,
        document["paths"]["/health/ready"]["get"]["responses"]["200"]["content"]["application/json"]
            ["example"]
    );
}

// Readiness probes that all time out at once open one direct connection between them.
#[tokio::test]
async fn only_one_cause_check_connects_at_a_time() {
    let test_db = TestDb::start().await;
    let database = test_db.database();
    let (first, second) = tokio::join!(database.connect_once(), database.connect_once());
    assert!(matches!(first, Some(Ok(()))), "{first:?}");
    assert!(second.is_none(), "{second:?}");
    let third = database.connect_once().await;
    assert!(matches!(third, Some(Ok(()))), "{third:?}");
}

// The audit list reads a tenant's log newest first and pages with a row comparison. Without an
// index on that order each page reads and sorts the rows of every tenant. The planner may still
// choose a scan on a small table, so the scan is switched off to see which index it can use.
#[tokio::test]
async fn the_audit_list_query_uses_the_index_of_its_order() {
    let test_db = TestDb::start().await;
    let a = test_db.seed("A").await;
    let database = Database::new(test_db.app_pool(1));

    let tx = TenantTx::begin(&database, a.tenant).await.unwrap();
    tx.execute_unprepared("set local enable_seqscan = off")
        .await
        .unwrap();
    let plan = tx
        .query_all_raw(raw(
            "explain select id, at, action from audit_event
             where (at, id) < (now(), $1)
             order by at desc, id desc limit 51",
            [a.audit_event.into()],
        ))
        .await
        .unwrap()
        .iter()
        .map(|line| line.try_get_by_index::<String>(0).unwrap())
        .collect::<Vec<_>>()
        .join("\n");
    tx.commit().await.unwrap();

    assert!(plan.contains("audit_event_tenant_id_at_id_idx"), "{plan}");
}

// A refund and its lines keep their numbers in the ranges the code works in, and a refund of cash
// names the shift it leaves from. The counters of a sale line never pass what the line sold.
#[tokio::test]
async fn the_schema_holds_the_rules_of_refunds() {
    let test_db = TestDb::start().await;
    let a = test_db.seed("A").await;
    let mut superuser = test_db.connect("postgres").await;

    // A refund of tenant A, with the values that the case changes and the rest from the seed.
    let refund = |kind: &str, reason: &str, note: &str, shift: &str, total: i64, tax: i64| {
        format!(
            "insert into refund
                 (tenant_id, id, sale_id, outlet_id, business_date, created_at, reason, note,
                  tender_id, kind, total_amount, tax_amount, staff_id, staff_name, shift_id,
                  create_hash)
             select tenant_id, gen_random_uuid(), sale_id, outlet_id, business_date, created_at,
                    '{reason}', {note}, tender_id, '{kind}', {total}, {tax}, staff_id, staff_name,
                    {shift}, create_hash
             from refund where tenant_id = $1"
        )
    };
    let line = |quantity: i32, amount: i64, tax: i64| {
        format!(
            "insert into refund_line
                 (tenant_id, refund_id, sale_id, sale_line_id, quantity, amount, tax_amount,
                  stock_action)
             select tenant_id, refund_id, sale_id, gen_random_uuid(), {quantity}, {amount}, {tax},
                    'waste'
             from refund_line where tenant_id = $1"
        )
    };
    for (sql, constraint) in [
        // Cash leaves a shift, and another tender needs none.
        (
            refund("cash", "wrong_item", "null", "null", 0, 0),
            "refund_cash_shift_check",
        ),
        (
            "update refund set flags = '{value_out_of_range}' where tenant_id = $1".to_owned(),
            "refund_flags_check",
        ),
        // The tax is inside the amount.
        (
            refund("bank_transfer", "wrong_item", "null", "null", 100, 101),
            "refund_tax_amount_check",
        ),
        (
            refund("bank_transfer", "wrong_item", "null", "null", 100, -1),
            "refund_tax_amount_check",
        ),
        (line(1, 10, 11), "refund_line_tax_amount_check"),
        (line(0, 10, 1), "refund_line_quantity_check"),
        (line(1, -1, 0), "refund_line_amount_check"),
        (
            "update refund_line set counted_amount = -1 where tenant_id = $1".to_owned(),
            "refund_line_counted_amount_check",
        ),
        // A line never refunds more than it sold.
        (
            "update sale_line set refunded_quantity = quantity + 1 where tenant_id = $1".to_owned(),
            "sale_line_refunded_quantity_limit_check",
        ),
        (
            "update sale_line set refunded_amount = total_amount + 1 where tenant_id = $1"
                .to_owned(),
            "sale_line_refunded_amount_limit_check",
        ),
    ] {
        let error = sqlx::query(sqlx::AssertSqlSafe(sql.clone()))
            .bind(a.tenant)
            .execute(&mut superuser)
            .await
            .expect_err(&sql);
        assert_sqlstate(&error, "23514");
        assert_eq!(
            database_error(&error).constraint(),
            Some(constraint),
            "{sql}"
        );
    }

    // The ends of the ranges are valid: a refund of nothing, a non-cash refund with no shift, and a
    // line that refunds all it sold. So are the reason `other` with no note and a shift that is not
    // there, which a till can push.
    for sql in [
        refund("bank_transfer", "wrong_item", "null", "null", 0, 0),
        refund("bank_transfer", "other", "'Wrong size'", "null", 100, 100),
        refund("cash", "other", "null", "gen_random_uuid()", 100, 100),
        "update sale_line set refunded_quantity = quantity, refunded_amount = total_amount
         where tenant_id = $1"
            .to_owned(),
    ] {
        sqlx::query(sqlx::AssertSqlSafe(sql.clone()))
            .bind(a.tenant)
            .execute(&mut superuser)
            .await
            .expect(&sql);
    }
}

// Paid is final and the app role never touches what Lumio staff own: the status, the number, the
// payment and the start of a period.
#[tokio::test]
async fn the_app_role_cannot_pay_renumber_or_delete_an_invoice_and_a_paid_one_never_changes() {
    let test_db = TestDb::start().await;
    let a = test_db.seed("A").await;
    let database = test_db.database();

    for sql in [
        "update invoice set status = 'paid', paid_at = now()",
        "update invoice set number = 'INV-1'",
        "update invoice set paid_at = now()",
        "update invoice set payment_reference = 'TRF-1'",
        "update invoice set period_start = period_start + interval '1 day'",
        "update invoice set buyer_name = 'Lain'",
        "delete from invoice",
    ] {
        let tx = TenantTx::begin(&database, a.tenant).await.unwrap();
        let error = tx.execute_raw(raw(sql, [])).await.unwrap_err();
        assert_denied(error);
    }
    // The two columns an amendment changes are open to the app while the invoice is open.
    let tx = TenantTx::begin(&database, a.tenant).await.unwrap();
    let changed = tx
        .execute_raw(raw(
            "update invoice set billing_interval = 'yearly', period_end = period_end + interval '1 year'",
            [],
        ))
        .await
        .unwrap();
    assert_eq!(changed.rows_affected(), 1);
    tx.commit().await.unwrap();

    let mut superuser = test_db.connect("postgres").await;
    sqlx::query("update invoice set status = 'paid', paid_at = now()")
        .execute(&mut superuser)
        .await
        .unwrap();

    // A paid invoice matches no update and no delete of its lines, and takes no new line.
    let tx = TenantTx::begin(&database, a.tenant).await.unwrap();
    let paid = tx
        .execute_raw(raw("update invoice set billing_interval = 'monthly'", []))
        .await
        .unwrap();
    assert_eq!(paid.rows_affected(), 0);
    let deleted = tx
        .execute_raw(raw("delete from invoice_line", []))
        .await
        .unwrap();
    assert_eq!(deleted.rows_affected(), 0);
    let error = tx
        .execute_raw(raw(
            "insert into invoice_line
                 (tenant_id, invoice_id, position, kind, description, quantity, unit_amount)
             select tenant_id, id, 2, 'outlet_period', 'One more', 1, 1 from invoice",
            [],
        ))
        .await
        .unwrap_err();
    assert_denied(error);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("select count(*) from invoice_line")
            .fetch_one(&mut superuser)
            .await
            .unwrap(),
        1
    );
}

// A pro rata line bills one outlet for a paid period that ended before its own invoice starts, once.
// The restrictive policy decides what it may cover and the check decides its shape, and the foreign
// keys keep it to the outlets and invoices of its own tenant.
#[tokio::test]
async fn a_pro_rata_line_covers_a_paid_period_that_ended_and_names_one_outlet_once() {
    let test_db = TestDb::start().await;
    let a = test_db.seed("A").await;
    let b = test_db.seed("B").await;
    let database = test_db.database();
    let mut superuser = test_db.connect("postgres").await;
    // The seeded invoice is open and starts in 30 days. `ended` is paid and ends where it starts.
    // `running` is paid and ends 10 days after the open invoice starts.
    sqlx::query(
        "insert into invoice (tenant_id, billing_interval, period_start, period_end, issued_at,
                              due_at, buyer_name, status, paid_at)
         select tenant_id, 'monthly', period_start - interval '30 days', period_start, issued_at,
                period_start - interval '30 days', buyer_name, 'paid', now()
         from invoice where tenant_id = $1 and status = 'open'",
    )
    .bind(a.tenant)
    .execute(&mut superuser)
    .await
    .unwrap();
    sqlx::query(
        "insert into invoice (tenant_id, billing_interval, period_start, period_end, issued_at,
                              due_at, buyer_name, status, paid_at)
         select tenant_id, 'monthly', period_start - interval '20 days',
                period_start + interval '10 days', issued_at, period_start - interval '20 days',
                buyer_name, 'paid', now()
         from invoice where tenant_id = $1 and status = 'open'",
    )
    .bind(a.tenant)
    .execute(&mut superuser)
    .await
    .unwrap();
    let tenant = a.tenant;
    let open_start = format!(
        "(select period_start from invoice where tenant_id = '{tenant}' and status = 'open')"
    );
    let ended = format!(
        "(select id from invoice where tenant_id = '{tenant}' and status = 'paid'
              and period_end = {open_start})"
    );
    let running = format!(
        "(select id from invoice where tenant_id = '{tenant}' and status = 'paid'
              and period_end > {open_start})"
    );
    let open = format!("(select id from invoice where tenant_id = '{tenant}' and status = 'open')");
    let (ended, running, open) = (ended.as_str(), running.as_str(), open.as_str());
    // One line for the outlet of tenant A. Each argument is an SQL expression.
    let insert = |invoice: &str,
                  position: &str,
                  kind: &str,
                  quantity: &str,
                  covered: &str,
                  from: &str,
                  to: &str,
                  outlet: &str| {
        format!(
            "insert into invoice_line
                 (tenant_id, invoice_id, position, kind, description, quantity, unit_amount,
                  outlet_id, covered_invoice_id, covered_from, covered_to)
             select tenant_id, {invoice}, {position}, '{kind}', 'Outlet, 1 of 30 days', {quantity},
                    100, {outlet}, {covered}, {from}, {to}
             from invoice where tenant_id = '{tenant}' and status = 'open'"
        )
    };
    let day_from = "now()";
    let day_to = "now() + interval '1 day'";
    let outlet = format!("'{}'::uuid", a.outlet);
    let valid = insert(
        open,
        "2",
        "outlet_pro_rata",
        "1",
        ended,
        day_from,
        day_to,
        &outlet,
    );

    // The policy refuses a line that covers an open invoice, one that has not ended before the line's
    // invoice starts, and one that sits on a paid invoice.
    for sql in [
        insert(
            open,
            "2",
            "outlet_pro_rata",
            "1",
            open,
            day_from,
            day_to,
            &outlet,
        ),
        insert(
            open,
            "2",
            "outlet_pro_rata",
            "1",
            running,
            day_from,
            day_to,
            &outlet,
        ),
        insert(
            ended,
            "2",
            "outlet_pro_rata",
            "1",
            ended,
            day_from,
            day_to,
            &outlet,
        ),
    ] {
        let tx = TenantTx::begin(&database, a.tenant).await.unwrap();
        assert_denied(tx.execute_raw(raw(&sql, [])).await.unwrap_err());
    }
    // The check keeps the outlet_period line first and a pro rata line to one outlet and whole days.
    for sql in [
        insert(
            open,
            "2",
            "outlet_period",
            "1",
            ended,
            day_from,
            day_to,
            &outlet,
        ),
        insert(
            open,
            "2",
            "outlet_period",
            "1",
            "null",
            "null",
            "null",
            &outlet,
        ),
        insert(
            open,
            "1",
            "outlet_pro_rata",
            "1",
            ended,
            day_from,
            day_to,
            &outlet,
        ),
        insert(
            open,
            "2",
            "outlet_pro_rata",
            "2",
            ended,
            day_from,
            day_to,
            &outlet,
        ),
        insert(
            open,
            "2",
            "outlet_pro_rata",
            "1",
            ended,
            day_to,
            day_from,
            &outlet,
        ),
        insert(
            open,
            "2",
            "outlet_pro_rata",
            "1",
            ended,
            day_from,
            day_from,
            &outlet,
        ),
        insert(
            open,
            "2",
            "outlet_pro_rata",
            "1",
            ended,
            day_from,
            day_to,
            "null",
        ),
        insert(
            open,
            "2",
            "outlet_pro_rata",
            "1",
            "null",
            day_from,
            day_to,
            &outlet,
        ),
    ] {
        let tx = TenantTx::begin(&database, a.tenant).await.unwrap();
        let error = tx.execute_raw(raw(&sql, [])).await.unwrap_err();
        let driver = driver_error(&error);
        assert_sqlstate(driver, "23514");
        assert_eq!(
            database_error(driver).constraint(),
            Some("invoice_line_pro_rata_check"),
            "{sql}"
        );
    }

    // A valid line goes in once. A second one for the same outlet and paid period is refused, on
    // any invoice.
    let tx = TenantTx::begin(&database, a.tenant).await.unwrap();
    tx.execute_raw(raw(&valid, [])).await.unwrap();
    let error = tx
        .execute_raw(raw(
            &insert(
                open,
                "3",
                "outlet_pro_rata",
                "1",
                ended,
                day_from,
                day_to,
                &outlet,
            ),
            [],
        ))
        .await
        .unwrap_err();
    let driver = driver_error(&error);
    assert_sqlstate(driver, "23505");
    assert_eq!(
        database_error(driver).constraint(),
        Some("invoice_line_tenant_id_covered_invoice_id_outlet_id_key")
    );
    drop(tx);

    // The app role writes the new columns and updates none of the columns of a line.
    for column in [
        "tenant_id",
        "invoice_id",
        "position",
        "kind",
        "description",
        "quantity",
        "unit_amount",
        "outlet_id",
        "covered_invoice_id",
        "covered_from",
        "covered_to",
    ] {
        let tx = TenantTx::begin(&database, a.tenant).await.unwrap();
        let error = tx
            .execute_raw(raw(
                &format!("update invoice_line set {column} = {column}"),
                [],
            ))
            .await
            .unwrap_err();
        assert_denied(error);
    }

    // A line of tenant A cannot name a paid invoice or an outlet of tenant B. The policy refuses
    // the invoice for the app role, and the foreign key refuses it for any role. The outlet has no
    // foreign key any more, because a kept line names an outlet that the deletion of its tenant
    // removed. A policy on insert refuses a foreign outlet instead.
    let tx = TenantTx::begin(&database, a.tenant).await.unwrap();
    let foreign_invoice = format!("'{}'::uuid", b.invoice);
    let error = tx
        .execute_raw(raw(
            &insert(
                open,
                "2",
                "outlet_pro_rata",
                "1",
                &foreign_invoice,
                day_from,
                day_to,
                &outlet,
            ),
            [],
        ))
        .await
        .unwrap_err();
    assert_denied(error);
    let error = sqlx::raw_sql(sqlx::AssertSqlSafe(insert(
        open,
        "2",
        "outlet_pro_rata",
        "1",
        &foreign_invoice,
        day_from,
        day_to,
        &outlet,
    )))
    .execute(&mut superuser)
    .await
    .unwrap_err();
    assert_sqlstate(&error, "23503");

    let tx = TenantTx::begin(&database, a.tenant).await.unwrap();
    let foreign_outlet = format!("'{}'::uuid", b.outlet);
    let error = tx
        .execute_raw(raw(
            &insert(
                open,
                "2",
                "outlet_pro_rata",
                "1",
                ended,
                day_from,
                day_to,
                &foreign_outlet,
            ),
            [],
        ))
        .await
        .unwrap_err();
    assert_denied(error);
}

// Platform staff mark invoices paid as lumio_owner, with the tenant set. The restrictive policy
// lets the open to paid update through, and stops any later one.
#[tokio::test]
async fn the_owner_role_can_mark_an_open_invoice_paid_once() {
    let test_db = TestDb::start().await;
    let a = test_db.seed("A").await;
    let mut owner = test_db.connect("lumio_owner").await;
    sqlx::query("select set_config('app.tenant_id', $1, false)")
        .bind(a.tenant.to_string())
        .execute(&mut owner)
        .await
        .unwrap();

    // While the invoice is open its line can be rewritten, and after it is paid it cannot.
    let open_line = sqlx::query("update invoice_line set unit_amount = 20000")
        .execute(&mut owner)
        .await
        .unwrap();
    assert_eq!(open_line.rows_affected(), 1);
    let paid = sqlx::query(
        "update invoice set status = 'paid', paid_at = now(), payment_reference = 'TRF-1'",
    )
    .execute(&mut owner)
    .await
    .unwrap();
    assert_eq!(paid.rows_affected(), 1);
    let again = sqlx::query("update invoice set payment_reference = 'TRF-2'")
        .execute(&mut owner)
        .await
        .unwrap();
    assert_eq!(again.rows_affected(), 0);
    let paid_line = sqlx::query("update invoice_line set unit_amount = 1")
        .execute(&mut owner)
        .await
        .unwrap();
    assert_eq!(paid_line.rows_affected(), 0);
    let reference: String = sqlx::query_scalar("select payment_reference from invoice")
        .fetch_one(&mut owner)
        .await
        .unwrap();
    assert_eq!(reference, "TRF-1");
}

#[tokio::test]
async fn a_tenant_has_one_open_invoice_at_a_time() {
    let test_db = TestDb::start().await;
    let a = test_db.seed("A").await;
    let mut superuser = test_db.connect("postgres").await;
    let error = sqlx::query(
        "insert into invoice (tenant_id, billing_interval, period_start, period_end, issued_at,
                              due_at, buyer_name)
         select tenant_id, 'monthly', period_end, period_end + interval '1 month', now(),
                period_end, buyer_name
         from invoice where tenant_id = $1",
    )
    .bind(a.tenant)
    .execute(&mut superuser)
    .await
    .unwrap_err();
    assert_sqlstate(&error, "23505");
    assert_eq!(
        database_error(&error).constraint(),
        Some("invoice_tenant_id_open_key")
    );
}

#[tokio::test]
async fn the_billing_list_function_answers_the_app_role_with_tenant_ids_of_every_tenant() {
    let test_db = TestDb::start().await;
    let a = test_db.seed("A").await;
    let b = test_db.seed("B").await;
    let mut app = test_db.connect("lumio_app").await;
    let rows = sqlx::query("select * from identity_billing_due_tenants(now(), 1000)")
        .fetch_all(&mut app)
        .await
        .unwrap();
    assert_eq!(rows[0].columns().len(), 1);
    let mut tenants: Vec<Uuid> = rows.iter().map(|row| row.get("tenant_id")).collect();
    tenants.sort();
    let mut expected = [a.tenant, b.tenant];
    expected.sort();
    assert_eq!(tenants, expected);
}

// The tenants the function lists and the ones it leaves out, one condition at a time.
#[tokio::test]
async fn the_billing_list_function_leaves_out_what_the_job_has_no_work_for() {
    let test_db = TestDb::start().await;
    let a = test_db.seed("A").await;
    let mut superuser = test_db.connect("postgres").await;
    let mut app = test_db.connect("lumio_app").await;

    // The offsets are intervals from the real now, bound as text.
    async fn listed(app: &mut PgConnection, tenant: Uuid, now: &str) -> bool {
        sqlx::query_scalar::<_, Uuid>(
            "select tenant_id from identity_billing_due_tenants(now() + $1::interval, 1000)",
        )
        .bind(now)
        .fetch_all(app)
        .await
        .unwrap()
        .contains(&tenant)
    }

    // An open invoice that has not started: listed. One that started less than a day ago: listed,
    // so a change between the last run before the start and the start is counted. Two days ago:
    // left out.
    assert!(listed(&mut app, a.tenant, "0 seconds").await);
    for (start, expected) in [("-12 hours", true), ("-2 days", false)] {
        sqlx::query(
            "update invoice set period_start = now() + $1::interval,
                 due_at = now() + $1::interval,
                 period_end = now() + $1::interval + interval '1 month'",
        )
        .bind(start)
        .execute(&mut superuser)
        .await
        .unwrap();
        assert_eq!(
            listed(&mut app, a.tenant, "0 seconds").await,
            expected,
            "{start}"
        );
    }

    // No invoice: listed only when the next start is within 14 days.
    sqlx::query("delete from invoice_line")
        .execute(&mut superuser)
        .await
        .unwrap();
    sqlx::query("delete from invoice")
        .execute(&mut superuser)
        .await
        .unwrap();
    sqlx::query("update subscription set trial_ends_at = now() + interval '20 days'")
        .execute(&mut superuser)
        .await
        .unwrap();
    assert!(!listed(&mut app, a.tenant, "0 seconds").await);
    assert!(!listed(&mut app, a.tenant, "5 days").await);
    assert!(listed(&mut app, a.tenant, "6 days").await);

    // No active outlet: left out, whatever else is due.
    sqlx::query("update outlet set archived_at = now()")
        .execute(&mut superuser)
        .await
        .unwrap();
    assert!(!listed(&mut app, a.tenant, "6 days").await);
}

// Parents with a few rows for each tenant, whose foreign keys need no index of their own: a delete
// checks a key once for each deleted parent row.
const SMALL_PARENTS: [&str; 8] = [
    "tenant",
    "legal_entity",
    "outlet",
    "device",
    "role",
    "staff",
    "tender",
    "account",
];

// Tables with a row for each event, refund or stock movement, that have a key to `staff`. Only
// `staff` is checked among the small parents, because only it has keys from large tables, and
// `deleteStaff` reads them for each profile it deletes.
const LARGE_CHILDREN: [&str; 3] = ["audit_event", "refund", "stock_movement"];

// Every table `identity_delete_tenant` has to delete from: the ones with a tenant_id and the tenant,
// except the kept ones. A reset token has no tenant of its own and goes with its account.
async fn deleted_tables(superuser: &mut PgConnection) -> Vec<String> {
    sqlx::query_scalar(
        "select c.relname::text from pg_class c
         where c.relnamespace = 'public'::regnamespace and c.relkind in ('r', 'p')
           and c.relname <> '_sqlx_migrations' and c.relname <> all($1)
           and (c.relname in ('tenant', 'reset_token') or exists (
               select from pg_attribute a
               where a.attrelid = c.oid and a.attname = 'tenant_id' and not a.attisdropped))
         order by 1",
    )
    .bind(KEPT_TABLES.as_slice())
    .fetch_all(superuser)
    .await
    .unwrap()
}

struct ForeignKey {
    name: String,
    child: String,
    parent: String,
    // The columns of the child, in the order of the key.
    columns: Vec<String>,
    cascades: bool,
    references_itself: bool,
}

async fn foreign_keys(connection: &mut PgConnection) -> Vec<ForeignKey> {
    sqlx::query(
        "select c.conname::text as name, child.relname::text as child, parent.relname::text as parent,
                (select array_agg(a.attname::text order by k.position)
                 from unnest(c.conkey) with ordinality k(attnum, position)
                 join pg_attribute a on a.attrelid = c.conrelid and a.attnum = k.attnum) as columns,
                c.confdeltype = 'c' as cascades, c.conrelid = c.confrelid as references_itself
         from pg_constraint c
         join pg_class child on child.oid = c.conrelid
         join pg_class parent on parent.oid = c.confrelid
         where c.contype = 'f' and child.relnamespace = 'public'::regnamespace
         order by 1",
    )
    .fetch_all(connection)
    .await
    .unwrap()
    .iter()
    .map(|key| ForeignKey {
        name: key.get("name"),
        child: key.get("child"),
        parent: key.get("parent"),
        columns: key.get("columns"),
        cascades: key.get("cascades"),
        references_itself: key.get("references_itself"),
    })
    .collect()
}

async fn delete_function_body(superuser: &mut PgConnection) -> String {
    sqlx::query_scalar("select pg_get_functiondef('identity_delete_tenant'::regproc)")
        .fetch_one(superuser)
        .await
        .unwrap()
}

// Where the body of the function deletes from the table. The trailing space tells `sale` from
// `sale_line`. A table that is deleted from twice would be a mistake too.
fn delete_position(body: &str, table: &str) -> Option<usize> {
    let pattern = format!("delete from public.{table} ");
    let mut found = body.match_indices(&pattern);
    let first = found.next()?.0;
    assert!(found.next().is_none(), "{table} is deleted from twice");
    Some(first)
}

#[tokio::test]
async fn the_tenant_delete_names_every_table_of_the_tenant_and_each_child_before_its_parent() {
    let test_db = TestDb::start().await;
    let mut superuser = test_db.connect("postgres").await;
    let tables = deleted_tables(&mut superuser).await;
    assert!(tables.len() > 50, "{tables:?}");
    let body = delete_function_body(&mut superuser).await;

    let missing: Vec<&String> = tables
        .iter()
        .filter(|table| delete_position(&body, table).is_none())
        .collect();
    assert!(missing.is_empty(), "not deleted from: {missing:?}");
    for kept in KEPT_TABLES {
        assert!(
            !body.contains(&format!("delete from public.{kept}"))
                && !body.contains(&format!("delete from {kept}")),
            "{kept} must stay"
        );
    }

    // A restrict key stops the delete of a parent that still has a child. A cascade key is
    // deleted by name as well, but its order does not matter.
    let mut checked = 0;
    for key in foreign_keys(&mut superuser).await {
        let ForeignKey {
            name,
            child,
            parent,
            cascades,
            references_itself,
            ..
        } = key;
        // The two tables name each other, so one side is cleared first, below.
        if cascades
            || references_itself
            || name == "item_current_recipe_version_fkey"
            || !tables.contains(&child)
            || !tables.contains(&parent)
        {
            continue;
        }
        let (child_at, parent_at) = (
            delete_position(&body, &child).unwrap(),
            delete_position(&body, &parent).unwrap(),
        );
        assert!(
            child_at < parent_at,
            "{name}: {child} is deleted after {parent}"
        );
        checked += 1;
    }
    assert!(checked > 80, "{checked}");
    let cleared = body.find("update public.item ").unwrap();
    assert!(cleared < delete_position(&body, "recipe_version").unwrap());
}

#[tokio::test]
async fn every_key_to_or_from_a_large_table_has_an_index_that_leads_with_its_columns() {
    let test_db = TestDb::start().await;
    let mut superuser = test_db.connect("postgres").await;
    let tables = deleted_tables(&mut superuser).await;
    let indexes = sqlx::query(
        "select t.relname::text as table_name, i.indisunique as is_unique,
                pg_get_expr(i.indpred, i.indrelid) as predicate,
                (select array_agg(a.attname::text order by k.position)
                 from unnest(string_to_array(i.indkey::text, ' ')::int2[]) with ordinality k(attnum, position)
                 join pg_attribute a on a.attrelid = i.indrelid and a.attnum = k.attnum) as columns
         from pg_index i join pg_class t on t.oid = i.indrelid
         where t.relnamespace = 'public'::regnamespace and i.indisvalid",
    )
    .fetch_all(&mut superuser)
    .await
    .unwrap();

    let mut unindexed = Vec::new();
    let mut checked = 0;
    for key in foreign_keys(&mut superuser).await {
        let ForeignKey {
            name,
            child,
            parent,
            columns,
            ..
        } = key;
        let small = SMALL_PARENTS.contains(&parent.as_str())
            && !(parent == "staff" && LARGE_CHILDREN.contains(&child.as_str()));
        if small || !tables.contains(&parent) {
            continue;
        }
        checked += 1;
        let covered = indexes.iter().any(|index| {
            if index.get::<String, _>("table_name") != child {
                return false;
            }
            let index_columns: Vec<String> = index.get("columns");
            let predicate: Option<String> = index.get("predicate");
            // A partial index serves the lookup only when the predicate holds for every row the
            // lookup can match: a key column that is not null.
            let usable = predicate.is_none_or(|predicate| {
                columns
                    .iter()
                    .any(|column| predicate == format!("({column} IS NOT NULL)"))
            });
            let leads = index_columns.len() >= columns.len()
                && index_columns[..columns.len()]
                    .iter()
                    .all(|column| columns.contains(column));
            // A unique index on some of the columns finds the one row that the others filter.
            let unique = index.get::<bool, _>("is_unique")
                && index.get::<Option<String>, _>("predicate").is_none()
                && index_columns.iter().all(|column| columns.contains(column));
            usable && (leads || unique)
        });
        if !covered {
            unindexed.push(format!("{name} ({child} -> {parent})"));
        }
    }
    assert!(checked > 25, "{checked}");
    assert!(unindexed.is_empty(), "no index leads with: {unindexed:#?}");
}

#[tokio::test]
async fn kept_records_reference_nothing_that_the_deletion_removes() {
    let test_db = TestDb::start().await;
    let mut superuser = test_db.connect("postgres").await;
    let keys: Vec<ForeignKey> = foreign_keys(&mut superuser)
        .await
        .into_iter()
        .filter(|key| KEPT_TABLES.contains(&key.child.as_str()))
        .collect();
    // A line names its invoice, and a pro rata line names the paid invoice it covers.
    assert!(!keys.is_empty());
    for key in keys {
        assert_eq!(
            (key.child.as_str(), key.parent.as_str()),
            ("invoice_line", "invoice")
        );
    }
}

// The rows of a tenant in each table, for a comparison before and after a deletion.
async fn tenant_rows(
    connection: &mut PgConnection,
    tables: &[String],
    tenant: Uuid,
) -> BTreeMap<String, i64> {
    let mut rows = BTreeMap::new();
    for table in tables.iter().map(String::as_str).chain(KEPT_TABLES) {
        let filter = match table {
            "tenant" => "id = $1",
            "reset_token" => "account_id in (select id from account where tenant_id = $1)",
            _ => "tenant_id = $1",
        };
        let count = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "select count(*) from {table} where {filter}"
        )))
        .bind(tenant)
        .fetch_one(&mut *connection)
        .await
        .unwrap();
        rows.insert(table.to_owned(), count);
    }
    rows
}

// The rows of the tables a seed does not fill: an account with a sign-in and a reset token, an
// invitation, an enrolment code, and an item that points at its current recipe.
async fn seed_identity_rows(superuser: &mut PgConnection, h: &Hierarchy) {
    let account = seed_account(superuser, h.tenant).await;
    for sql in [
        "insert into credential (tenant_id, account_id, kind, token_hash, csrf_token,
             last_used_at, idle_expires_at, expires_at)
         values ($1, $2, 'web_session', sha256('c'::bytea), repeat('a', 64), now(),
                 now() + interval '1 hour', now() + interval '2 hours')",
        "insert into reset_token (account_id, token_hash, expires_at)
         select $2, sha256('r'::bytea), now() + interval '1 hour' where $1 is not null",
        "insert into invitation (tenant_id, id, staff_id, email, token_hash, expires_at, created_by,
             create_hash)
         select $1, uuidv7(), s.id, 'dewi@example.test', sha256('i'::bytea),
                now() + interval '1 day', s.id, sha256('h'::bytea)
         from staff s where s.tenant_id = $1",
        "insert into device_enrolment_code (tenant_id, outlet_id, handle, secret_hash, expires_at,
             created_by)
         select $1, o.id, '7K3M', sha256('e'::bytea), now() + interval '1 day', s.id
         from outlet o, staff s where o.tenant_id = $1 and s.tenant_id = $1",
        "update item set current_recipe_version_id = (
             select id from recipe_version where tenant_id = $1) where tenant_id = $1",
        "insert into tenant_suspension (tenant_id, actor, reason) values ($1, 'Rina', 'Made up')",
        "insert into tenant_extension (tenant_id, days, extended_at, actor)
         values ($1, 7, now(), 'Rina')",
    ] {
        sqlx::query(sql)
            .bind(h.tenant)
            .bind(account)
            .execute(&mut *superuser)
            .await
            .unwrap();
    }
}

// Makes the deletion of the tenant fall `micros` microseconds after now(), in the transaction that
// is open. No stored row can be due before 8 January 2027, so the caller lifted the floor on the
// dates first. Asserts the arithmetic, so a day that 12 months cannot invert fails here.
async fn set_deletion_in(superuser: &mut PgConnection, tenant: Uuid, micros: i64) {
    sqlx::query(
        "update subscription set
             trial_ends_at = (((now() + $2 * interval '1 microsecond') at time zone 'UTC'
                               - interval '12 months') at time zone 'UTC') - interval '168 hours',
             current_period_start = null, current_period_end = null
         where tenant_id = $1",
    )
    .bind(tenant)
    .bind(micros as f64)
    .execute(&mut *superuser)
    .await
    .unwrap();
    let exact: bool = sqlx::query_scalar(
        "select identity_deletion_at(s, now()) = now() + $2 * interval '1 microsecond'
         from subscription s where tenant_id = $1",
    )
    .bind(tenant)
    .bind(micros as f64)
    .fetch_one(&mut *superuser)
    .await
    .unwrap();
    assert!(exact);
}

#[tokio::test]
async fn a_tenant_is_deleted_at_its_instant_and_a_microsecond_before_nothing_changes() {
    let test_db = TestDb::start().await;
    let a = test_db.seed("A").await;
    let b = test_db.seed("B").await;
    let mut superuser = test_db.connect("postgres").await;
    seed_identity_rows(&mut superuser, &a).await;
    test_db.lift_subscription_date_floor().await;
    let tables = deleted_tables(&mut superuser).await;
    let before_a = tenant_rows(&mut superuser, &tables, a.tenant).await;
    let before_b = tenant_rows(&mut superuser, &tables, b.tenant).await;
    // Every table holds a row of the tenant, but the log of Lumio staff, which has none yet.
    for (table, count) in &before_a {
        assert_eq!(*count == 0, table == "platform_audit", "{table}");
    }

    for (micros, due) in [(1, false), (0, true)] {
        run(&mut superuser, "begin").await;
        set_deletion_in(&mut superuser, a.tenant, micros).await;
        run(&mut superuser, "set local role lumio_app").await;
        let listed: Vec<Uuid> =
            sqlx::query_scalar("select tenant_id from identity_tenants_due_for_deletion(100)")
                .fetch_all(&mut superuser)
                .await
                .unwrap();
        assert_eq!(listed, if due { vec![a.tenant] } else { vec![] });
        let deleted: bool = sqlx::query_scalar("select identity_delete_tenant($1)")
            .bind(a.tenant)
            .fetch_one(&mut superuser)
            .await
            .unwrap();
        assert_eq!(deleted, due);
        run(&mut superuser, "reset role").await;

        let after_a = tenant_rows(&mut superuser, &tables, a.tenant).await;
        let audited: i64 = scalar(
            &mut superuser,
            &format!("select count(*) from platform_audit where tenant_id = '{}' and action = 'tenant.deleted' and actor = 'system'", a.tenant),
        )
        .await;
        if due {
            for (table, count) in after_a
                .iter()
                .filter(|(table, _)| *table != "platform_audit")
            {
                let kept = KEPT_TABLES.contains(&table.as_str());
                assert_eq!(*count, if kept { before_a[table] } else { 0 }, "{table}");
            }
            assert_eq!(audited, 1);
        } else {
            assert_eq!(after_a, before_a);
            assert_eq!(audited, 0);
        }
        assert_eq!(
            tenant_rows(&mut superuser, &tables, b.tenant).await,
            before_b
        );
        run(&mut superuser, "rollback").await;
    }
}

#[tokio::test]
async fn only_a_tenant_that_was_read_only_for_12_months_is_deleted() {
    let test_db = TestDb::start().await;
    let a = test_db.seed("A").await;
    let mut superuser = test_db.connect("postgres").await;
    test_db.lift_subscription_date_floor().await;
    // One tenant for each state that the instant table of
    // `the_state_and_the_deletion_instant_of_the_database_are_those_of_the_api` covers in full: the
    // trial, the start and the end of the paid period, and whether the tenant is due.
    for (trial, start, end, due) in [
        // A paid period that runs, long after the trial.
        (
            "now() - interval '14 months'",
            "now() - interval '1 day'",
            "now() + interval '29 days'",
            false,
        ),
        // read_only for 8 months.
        ("now() - interval '8 months'", "null", "null", false),
        // read_only for over 12 months.
        ("now() - interval '14 months'", "null", "null", true),
    ] {
        run(
            &mut superuser,
            &format!(
                "update subscription set trial_ends_at = {trial},
                     current_period_start = {start}, current_period_end = {end}
                 where tenant_id = '{}'",
                a.tenant
            ),
        )
        .await;
        run(&mut superuser, "begin").await;
        run(&mut superuser, "set local role lumio_app").await;
        let deleted: bool = sqlx::query_scalar("select identity_delete_tenant($1)")
            .bind(a.tenant)
            .fetch_one(&mut superuser)
            .await
            .unwrap();
        assert_eq!(deleted, due, "{trial} {start} {end}");
        run(&mut superuser, "rollback").await;
    }
}

#[tokio::test]
async fn an_extended_grace_ends_before_one_month_after_the_lapse_in_wib() {
    let test_db = TestDb::start().await;
    let mut superuser = test_db.connect("postgres").await;
    for (lapse, before) in [
        ("2027-01-18T09:00:00Z", "2027-02-18T09:00:00.000Z"),
        // 31 January in WIB and 30 January in UTC, before a February of 28 and one of 29 days.
        ("2027-01-30T18:00:00Z", "2027-02-27T18:00:00.000Z"),
        ("2028-01-30T18:00:00Z", "2028-02-28T18:00:00.000Z"),
    ] {
        let answer: String = scalar(
            &mut superuser,
            &format!(
                "select identity_utc_text(subscription_grace_ends_before(s, '{lapse}'))
                 from jsonb_populate_record(
                     null::subscription, jsonb_build_object('trial_ends_at', '{lapse}')) s"
            ),
        )
        .await;
        assert_eq!(answer, before);
    }
}

// The rules are the twin of src/api/subscription.rs, so each case is one of its unit tests.
#[tokio::test]
async fn the_state_and_the_deletion_instant_of_the_database_are_those_of_the_api() {
    const TRIAL: &str = r#""trial_ends_at": "2027-01-18T09:00:00Z""#;
    const PAID: &str = r#""trial_ends_at": "2027-01-18T09:00:00Z",
        "current_period_start": "2027-01-18T09:00:00Z",
        "current_period_end": "2027-02-18T09:00:00Z""#;
    // A period that ended before the trial did leaves the trial end as the lapse.
    const EARLY: &str = r#""trial_ends_at": "2027-03-01T00:00:00Z",
        "current_period_start": "2027-01-01T00:00:00Z",
        "current_period_end": "2027-02-01T00:00:00Z""#;
    // A period that has not started covers nothing, so it does not extend the grace.
    const LATER: &str = r#""trial_ends_at": "2027-01-18T09:00:00Z",
        "current_period_start": "2027-06-01T00:00:00Z",
        "current_period_end": "2027-07-01T00:00:00Z""#;
    // 2029 has no 29 February, so the last day of the month stands in, as in the API.
    const LEAP: &str = r#""trial_ends_at": "2028-02-22T10:00:00Z""#;
    const SUSPENDED: &str = r#""trial_ends_at": "2027-01-18T09:00:00Z",
        "suspended_at": "2027-01-10T00:00:00Z""#;
    // 30 days after the end of the suspension is a millisecond after the 12 months.
    const ENDED: &str = r#""trial_ends_at": "2027-01-18T09:00:00Z",
        "suspension_ended_at": "2027-12-26T09:00:00.001Z""#;
    const ENDED_EARLY: &str = r#""trial_ends_at": "2027-01-18T09:00:00Z",
        "suspension_ended_at": "2027-01-10T00:00:00Z""#;

    // The grace after the trial was extended to 10 February.
    const EXTENDED: &str = r#""trial_ends_at": "2027-01-18T09:00:00Z",
        "grace_extended_to": "2027-02-10T09:00:00Z""#;
    // It was paid in that grace, so the next one is 7 days again.
    const EXTENDED_PAID: &str = r#""trial_ends_at": "2027-01-18T09:00:00Z",
        "current_period_start": "2027-01-18T09:00:00Z",
        "current_period_end": "2027-02-18T09:00:00Z",
        "grace_extended_to": "2027-02-10T09:00:00Z""#;

    let test_db = TestDb::start().await;
    let mut superuser = test_db.connect("postgres").await;
    // The dates, now, the state, the deletion instant or null.
    let cases = [
        (TRIAL, "2027-01-18T08:59:59.999999Z", "trial", None),
        (TRIAL, "2027-01-18T09:00:00Z", "grace", None),
        (TRIAL, "2027-01-25T08:59:59.999999Z", "grace", None),
        (
            TRIAL,
            "2027-01-25T09:00:00Z",
            "read_only",
            Some("2028-01-25T09:00:00.000Z"),
        ),
        (
            TRIAL,
            "2040-01-01T00:00:00Z",
            "read_only",
            Some("2028-01-25T09:00:00.000Z"),
        ),
        (PAID, "2027-01-18T08:59:59.999999Z", "trial", None),
        (PAID, "2027-01-18T09:00:00Z", "active", None),
        (PAID, "2027-02-18T08:59:59.999999Z", "active", None),
        (PAID, "2027-02-18T09:00:00Z", "grace", None),
        (PAID, "2027-02-25T08:59:59.999999Z", "grace", None),
        (
            PAID,
            "2027-02-25T09:00:00Z",
            "read_only",
            Some("2028-02-25T09:00:00.000Z"),
        ),
        (EARLY, "2027-02-15T00:00:00Z", "trial", None),
        (EARLY, "2027-03-01T00:00:00Z", "grace", None),
        (
            EARLY,
            "2027-03-08T00:00:00Z",
            "read_only",
            Some("2028-03-08T00:00:00.000Z"),
        ),
        (LATER, "2027-01-25T08:59:59.999999Z", "grace", None),
        (
            LATER,
            "2027-01-25T09:00:00Z",
            "read_only",
            Some("2028-01-25T09:00:00.000Z"),
        ),
        (LATER, "2027-06-01T00:00:00Z", "active", None),
        (
            LEAP,
            "2028-02-29T10:00:00Z",
            "read_only",
            Some("2029-02-28T10:00:00.000Z"),
        ),
        (EXTENDED, "2027-01-18T09:00:00Z", "grace", None),
        (EXTENDED, "2027-02-10T08:59:59.999999Z", "grace", None),
        (
            EXTENDED,
            "2027-02-10T09:00:00Z",
            "read_only",
            Some("2028-02-10T09:00:00.000Z"),
        ),
        (EXTENDED_PAID, "2027-02-11T09:00:00Z", "active", None),
        (EXTENDED_PAID, "2027-02-25T08:59:59.999999Z", "grace", None),
        (
            EXTENDED_PAID,
            "2027-02-25T09:00:00Z",
            "read_only",
            Some("2028-02-25T09:00:00.000Z"),
        ),
        (SUSPENDED, "2027-01-11T00:00:00Z", "suspended", None),
        (SUSPENDED, "2027-01-20T00:00:00Z", "suspended", None),
        (SUSPENDED, "2040-01-01T00:00:00Z", "suspended", None),
        (ENDED_EARLY, "2027-01-11T00:00:00Z", "trial", None),
        (
            ENDED_EARLY,
            "2027-01-25T09:00:00Z",
            "read_only",
            Some("2028-01-25T09:00:00.000Z"),
        ),
        (
            ENDED,
            "2027-12-27T00:00:00Z",
            "read_only",
            Some("2028-01-25T09:00:00.001Z"),
        ),
    ];
    // The answer does not follow the session time zone.
    for zone in ["UTC", "Asia/Jayapura"] {
        run(&mut superuser, &format!("set timezone = '{zone}'")).await;
        for (dates, now, state, deletion) in cases {
            let answer: (String, Option<String>) = sqlx::query_as(
                "select subscription_state(s, $2::timestamptz),
                        identity_utc_text(identity_deletion_at(s, $2::timestamptz))
                 from jsonb_populate_record(null::subscription, $1::jsonb) s",
            )
            .bind(format!("{{{dates}}}"))
            .bind(now)
            .fetch_one(&mut superuser)
            .await
            .unwrap();
            assert_eq!(
                (answer.0.as_str(), answer.1.as_deref()),
                (state, deletion),
                "{dates} at {now} in {zone}"
            );
        }
    }
}

#[tokio::test]
async fn only_the_owner_inside_the_tenant_delete_removes_a_started_business_day() {
    let test_db = TestDb::start().await;
    let a = test_db.seed("A").await;
    let mut superuser = test_db.connect("postgres").await;
    for (role, removed) in [("lumio_app", 0), ("lumio_owner", 1)] {
        run(&mut superuser, "begin").await;
        run(&mut superuser, &format!("set local role {role}")).await;
        run(
            &mut superuser,
            &format!("select set_config('app.tenant_id', '{}', true)", a.tenant),
        )
        .await;
        let deleted =
            sqlx::query("delete from outlet_business_day where effective_from = '-infinity'")
                .execute(&mut superuser)
                .await
                .unwrap();
        assert_eq!(deleted.rows_affected(), removed, "{role}");
        run(&mut superuser, "rollback").await;
    }
}

#[tokio::test]
async fn the_price_permission_goes_to_the_roles_that_hold_the_discount_one() {
    let test_db = TestDb::migrated_to(20261223000020).await;
    let mut superuser = test_db.connect("postgres").await;
    run(
        &mut superuser,
        "with t as (insert into tenant (name) values ('A') returning id),
              i as (insert into item (tenant_id, id, name, price, unit, is_stocked, is_active, create_hash)
                    select id, gen_random_uuid(), 'Es teh', 8000, 'pcs', false, true,
                           decode(repeat('00', 32), 'hex')
                    from t)
         insert into role (tenant_id, name, is_owner, permissions)
         select t.id, r.name, r.is_owner, r.permissions::text[]
         from t, (values ('Owner', true, '{shifts.open,sales.manual-discount}'),
                         ('Manager', false, '{shifts.open,sales.manual-discount}'),
                         ('Cashier', false, '{shifts.open}')) as r (name, is_owner, permissions)",
    )
    .await;

    db::migrate(&test_db.url("lumio_owner")).await.unwrap();

    let kind: String = scalar(&mut superuser, "select sale_kind from item").await;
    assert_eq!(kind, "goods");
    let roles: Vec<(String, Vec<String>, i32)> =
        sqlx::query_as("select name, permissions, version from role order by name")
            .fetch_all(&mut superuser)
            .await
            .unwrap();
    let role = |name: &str, permissions: &[&str], version: i32| {
        let permissions = permissions.iter().map(|&held| held.to_owned()).collect();
        (name.to_owned(), permissions, version)
    };
    assert_eq!(
        roles,
        [
            role("Cashier", &["shifts.open"], 1),
            role(
                "Manager",
                &["shifts.open", "sales.manual-discount", "sales.manual-price"],
                2
            ),
            role("Owner", &["shifts.open", "sales.manual-discount"], 1),
        ]
    );
    let forced: bool = scalar(
        &mut superuser,
        "select relforcerowsecurity from pg_class where oid = 'role'::regclass",
    )
    .await;
    assert!(forced);
}

#[tokio::test]
async fn the_roles_that_sell_get_refunds_and_stock() {
    let test_db = TestDb::migrated_to(20261224900001).await;
    let mut superuser = test_db.connect("postgres").await;
    run(
        &mut superuser,
        "with t as (insert into tenant (name) values ('A') returning id)
         insert into role (tenant_id, name, is_owner, permissions)
         select t.id, r.name, r.is_owner, r.permissions::text[]
         from t, (values ('Owner', true, '{sales.sell}'),
                         ('Cashier', false, '{sales.sell}'),
                         ('Senior', false, '{stock.view,sales.sell}'),
                         ('Full', false, '{sales.sell,sales.refund,stock.view,stock.manage}'),
                         ('Storekeeper', false, '{catalogue.view}')) as r (name, is_owner, permissions)",
    )
    .await;

    db::migrate(&test_db.url("lumio_owner")).await.unwrap();

    let roles: Vec<(String, Vec<String>, i32)> =
        sqlx::query_as("select name, permissions, version from role order by name")
            .fetch_all(&mut superuser)
            .await
            .unwrap();
    let role = |name: &str, permissions: &[&str], version: i32| {
        let permissions = permissions.iter().map(|&held| held.to_owned()).collect();
        (name.to_owned(), permissions, version)
    };
    let all = ["sales.sell", "sales.refund", "stock.view", "stock.manage"];
    assert_eq!(
        roles,
        [
            role("Cashier", &all, 2),
            role("Full", &all, 1),
            role("Owner", &["sales.sell"], 1),
            role(
                "Senior",
                &["stock.view", "sales.sell", "sales.refund", "stock.manage"],
                2
            ),
            role("Storekeeper", &["catalogue.view"], 1),
        ]
    );
    let forced: bool = scalar(
        &mut superuser,
        "select relforcerowsecurity from pg_class where oid = 'role'::regclass",
    )
    .await;
    assert!(forced);
}

#[tokio::test]
async fn a_stored_cost_of_nothing_known_becomes_null() {
    let test_db = TestDb::migrated_to(20261223000030).await;
    let mut superuser = test_db.connect("postgres").await;
    // Without the foreign keys no other row is needed. `seed` writes the newest schema, which this
    // database does not have yet.
    sqlx::query("set session_replication_role = replica")
        .execute(&mut superuser)
        .await
        .unwrap();
    // The line 2 took out one item at 0, the line 3 that item and one at 100, and the line 4 one at
    // 1250. Each has a refund.
    sqlx::query(
        "with milk as (insert into item (tenant_id, id, name, unit, is_stocked, is_ingredient,
                                         is_active, create_hash)
                       values ($1, gen_random_uuid(), 'Susu', 'ml', true, true, true,
                               decode(repeat('00', 32), 'hex'))
                       returning id),
              level as (insert into stock_level (tenant_id, outlet_id, item_id)
                        select $1, $2, id from milk),
              line as (insert into sale_line (tenant_id, sale_id, id, position, item_id, item_name,
                                              quantity, list_unit_price, line_amount, net_amount,
                                              total_amount, cost_e4)
                       select $1, $3, gen_random_uuid(), v.position, $4, 'Es teh', 1, 0, 0, 0, 0,
                              v.cost_e4
                       from (values (2, 0), (3, 1000000), (4, 12500000)) as v (position, cost_e4)
                       returning id, position, cost_e4),
              refunded as (insert into refund_line (tenant_id, refund_id, sale_id, sale_line_id,
                                                    quantity, amount, tax_amount, stock_action,
                                                    cost_e4)
                           select $1, $5, $3, id, 1, 0, 0, 'waste', cost_e4 from line)
         insert into stock_movement (tenant_id, outlet_id, item_id, type, quantity_delta_milli,
                                     unit_cost_e4, average_cost_after_e4, is_negative_after,
                                     sale_id, sale_line_id, occurred_at, business_date)
         select $1, $2, case when v.is_milk then milk.id else $4 end, 'sale', -1000, v.cost_e4,
                v.cost_e4, false, $3, line.id, now(), date '2026-12-20'
         from (values (2, false, 0), (3, false, 0), (3, true, 1000000), (4, false, 12500000))
                  as v (position, is_milk, cost_e4)
         join line using (position)
         cross join milk",
    )
    .bind(Uuid::from_u128(1))
    .bind(Uuid::from_u128(2))
    .bind(Uuid::from_u128(3))
    .bind(Uuid::from_u128(4))
    .bind(Uuid::from_u128(5))
    .execute(&mut superuser)
    .await
    .unwrap();

    db::migrate(&test_db.url("lumio_owner")).await.unwrap();

    let costs: Vec<(i32, Option<i64>, Option<i64>)> = sqlx::query_as(
        "select l.position, l.cost_e4, r.cost_e4
         from sale_line l join refund_line r on r.sale_line_id = l.id
         order by l.position",
    )
    .fetch_all(&mut superuser)
    .await
    .unwrap();
    assert_eq!(
        costs,
        [
            (2, None, None),
            (3, None, None),
            (4, Some(12_500_000), Some(12_500_000))
        ]
    );
    let forced: i64 = scalar(
        &mut superuser,
        "select count(*) from pg_class
         where relforcerowsecurity
             and oid in ('sale_line'::regclass, 'refund_line'::regclass, 'stock_movement'::regclass)",
    )
    .await;
    assert_eq!(forced, 3);
}
