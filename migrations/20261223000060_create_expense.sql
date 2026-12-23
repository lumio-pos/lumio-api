-- A cost of the shop that was not paid from the drawer. Settled by the session on 23 December 2026
-- (LUM-136): a cost is never edited.
create table expense (
    tenant_id uuid not null,
    id uuid not null,
    -- Null is a cost of the whole business.
    outlet_id uuid,
    business_date date not null,
    kind text not null,
    amount bigint not null,
    note text,
    create_hash bytea not null,
    created_at timestamptz not null default now(),
    constraint expense_pkey primary key (tenant_id, id),
    constraint expense_tenant_id_fkey foreign key (tenant_id)
        references tenant (id) on delete restrict,
    constraint expense_tenant_id_outlet_id_fkey foreign key (tenant_id, outlet_id)
        references outlet (tenant_id, id) on delete restrict,
    constraint expense_kind_check check (kind in ('rent', 'wages', 'utilities', 'other')),
    constraint expense_amount_check check (amount between 1 and 10000000000000),
    constraint expense_note_check check (kind <> 'other' or note is not null),
    constraint expense_note_length_check check (char_length(note) between 1 and 200),
    constraint expense_create_hash_check check (length(create_hash) = 32)
);

alter table expense enable row level security;
alter table expense force row level security;
create policy tenant_isolation on expense
    using (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid)
    with check (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid);
-- No update: a wrong cost is deleted and entered again.
grant select, insert (tenant_id, id, outlet_id, business_date, kind, amount, note, create_hash),
      delete on expense to lumio_app;

-- The function of 20261220000028 with the delete of expense.
create or replace function identity_delete_tenant(p_tenant uuid)
returns boolean
language plpgsql
security definer
set search_path = pg_catalog, public, pg_temp
as $$
declare
    v_sub subscription;
    v_at timestamptz;
begin
    perform set_config('app.tenant_id', p_tenant::text, true);
    select s.* into v_sub from subscription s where s.tenant_id = p_tenant for update;
    if found then
        v_at := identity_deletion_at(
            v_sub.trial_ends_at, v_sub.current_period_start, v_sub.current_period_end, now());
    end if;
    if v_at is null or v_at > now() then
        perform set_config('app.tenant_id', '', true);
        return false;
    end if;

    delete from public.push_outbox t where t.tenant_id = p_tenant;
    delete from public.push_token t where t.tenant_id = p_tenant;
    delete from public.daily_item_sales_rollup t where t.tenant_id = p_tenant;
    delete from public.daily_sales_rollup t where t.tenant_id = p_tenant;
    delete from public.expense t where t.tenant_id = p_tenant;
    delete from public.stock_count_line t where t.tenant_id = p_tenant;
    delete from public.stock_count t where t.tenant_id = p_tenant;
    delete from public.refund_line t where t.tenant_id = p_tenant;
    delete from public.stock_movement t where t.tenant_id = p_tenant;
    delete from public.refund t where t.tenant_id = p_tenant;
    delete from public.sale_line_modifier t where t.tenant_id = p_tenant;
    delete from public.sale_line_discount t where t.tenant_id = p_tenant;
    delete from public.sale_tax t where t.tenant_id = p_tenant;
    delete from public.sale_tender t where t.tenant_id = p_tenant;
    delete from public.sale_line t where t.tenant_id = p_tenant;
    delete from public.sale t where t.tenant_id = p_tenant;
    delete from public.stock_receipt t where t.tenant_id = p_tenant;
    delete from public.stock_level t where t.tenant_id = p_tenant;
    delete from public.cash_movement t where t.tenant_id = p_tenant;
    delete from public.shift_orphan_op t where t.tenant_id = p_tenant;
    delete from public.shift t where t.tenant_id = p_tenant;
    delete from public.photo_blob_deletion t where t.tenant_id = p_tenant;
    delete from public.item_photo t where t.tenant_id = p_tenant;
    -- An item and its current recipe version name each other, and neither key can be deferred.
    update public.item t set current_recipe_version_id = null
    where t.tenant_id = p_tenant and t.current_recipe_version_id is not null;
    delete from public.recipe_line t where t.tenant_id = p_tenant;
    delete from public.recipe_version t where t.tenant_id = p_tenant;
    delete from public.item_modifier_group t where t.tenant_id = p_tenant;
    delete from public.modifier_option_ingredient t where t.tenant_id = p_tenant;
    delete from public.modifier_option t where t.tenant_id = p_tenant;
    delete from public.modifier_group t where t.tenant_id = p_tenant;
    delete from public.item_unavailable_outlet t where t.tenant_id = p_tenant;
    delete from public.item t where t.tenant_id = p_tenant;
    delete from public.category t where t.tenant_id = p_tenant;
    delete from public.device_printer t where t.tenant_id = p_tenant;
    delete from public.receipt_settings t where t.tenant_id = p_tenant;
    delete from public.outlet_bill_settings t where t.tenant_id = p_tenant;
    delete from public.bill_settings t where t.tenant_id = p_tenant;
    delete from public.outlet_tender t where t.tenant_id = p_tenant;
    delete from public.tender t where t.tenant_id = p_tenant;
    delete from public.discount t where t.tenant_id = p_tenant;
    delete from public.sync_quarantine t where t.tenant_id = p_tenant;
    delete from public.sync_operation t where t.tenant_id = p_tenant;
    delete from public.sync_change t where t.tenant_id = p_tenant;
    delete from public.tenant_change_seq t where t.tenant_id = p_tenant;
    delete from public.audit_event t where t.tenant_id = p_tenant;
    delete from public.invitation t where t.tenant_id = p_tenant;
    delete from public.device_enrolment_code t where t.tenant_id = p_tenant;
    -- Every kind of credential: the sessions of the staff and the keys of the devices.
    delete from public.credential t where t.tenant_id = p_tenant;
    delete from public.device_enrolment t where t.tenant_id = p_tenant;
    delete from public.device t where t.tenant_id = p_tenant;
    delete from public.staff_outlet t where t.tenant_id = p_tenant;
    delete from public.staff t where t.tenant_id = p_tenant;
    delete from public.role t where t.tenant_id = p_tenant;
    -- An account belongs to one tenant, and a reset token has no tenant of its own.
    delete from public.reset_token r
    where r.account_id in (select a.id from public.account a where a.tenant_id = p_tenant);
    delete from public.account t where t.tenant_id = p_tenant;
    delete from public.outlet_business_day t where t.tenant_id = p_tenant;
    delete from public.outlet t where t.tenant_id = p_tenant;
    delete from public.legal_entity t where t.tenant_id = p_tenant;
    delete from public.subscription t where t.tenant_id = p_tenant;
    delete from public.tenant t where t.id = p_tenant;

    insert into platform_audit (actor, action, tenant_id) values ('system', 'tenant.deleted', p_tenant);

    perform set_config('app.tenant_id', '', true);
    return true;
end
$$;
