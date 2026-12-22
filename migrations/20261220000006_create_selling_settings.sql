-- The tenders of a tenant, the tenders each outlet offers, and the PBJT settings of a bill
-- (docs/contract/selling-settings.md). No backfill: FORCE row-level security hides every row from
-- the migration role, and no deployed tenant exists before the first release.

create table tender (
    tenant_id uuid not null,
    id uuid not null default uuidv7(),
    kind text not null,
    name display_name not null,
    is_active boolean not null default true,
    sort_order integer not null default 0,
    -- SHA-256 of the fields of the create request, so a repeat of it can be told from a reused id.
    -- Null for the cash tender, which sign-up makes, so no create can ever repeat it.
    create_hash bytea,
    created_at timestamptz not null default now(),
    updated_at timestamptz not null default now(),
    constraint tender_pkey primary key (tenant_id, id),
    constraint tender_tenant_id_fkey foreign key (tenant_id)
        references tenant (id) on delete restrict,
    constraint tender_kind_check
        check (kind in ('cash', 'edc_card', 'edc_qris', 'static_qris', 'bank_transfer')),
    constraint tender_name_check check (char_length(name) between 1 and 40),
    constraint tender_sort_order_check check (sort_order >= 0),
    constraint tender_create_hash_check check (length(create_hash) = 32),
    -- A cashier must always be able to take cash.
    constraint tender_cash_is_active_check check (kind <> 'cash' or is_active)
);

-- Two names that differ by letter case only would look the same to a cashier.
create unique index tender_tenant_id_lower_name_key on tender (tenant_id, lower(name));
create unique index tender_tenant_id_cash_key on tender (tenant_id) where kind = 'cash';

create trigger tender_set_updated_at
    before update on tender
    for each row
    when (old *<> new)
    execute function set_updated_at();

alter table tender enable row level security;
alter table tender force row level security;

create policy tenant_isolation on tender
    using (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid)
    with check (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid);

-- The kind never changes. Ids are made by the client, and a row is never deleted: an old sale
-- names its tender.
grant select, insert (tenant_id, id, kind, name, is_active, sort_order, create_hash)
    on tender to lumio_app;
grant update (name, is_active, sort_order) on tender to lumio_app;

-- The tenders an outlet accepts. position is the cashier order, counted from 0.
create table outlet_tender (
    tenant_id uuid not null,
    outlet_id uuid not null,
    tender_id uuid not null,
    position smallint not null,
    constraint outlet_tender_pkey primary key (tenant_id, outlet_id, tender_id),
    constraint outlet_tender_tenant_id_outlet_id_position_key
        unique (tenant_id, outlet_id, position),
    constraint outlet_tender_tenant_id_outlet_id_fkey foreign key (tenant_id, outlet_id)
        references outlet (tenant_id, id) on delete restrict,
    constraint outlet_tender_tenant_id_tender_id_fkey foreign key (tenant_id, tender_id)
        references tender (tenant_id, id) on delete restrict,
    constraint outlet_tender_position_check check (position between 0 and 19)
);

-- A tender that is turned off leaves the outlets that hold it.
create index outlet_tender_tenant_id_tender_id_idx on outlet_tender (tenant_id, tender_id);

alter table outlet_tender enable row level security;
alter table outlet_tender force row level security;

create policy tenant_isolation on outlet_tender
    using (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid)
    with check (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid);

-- A selection is replaced as a whole, so a row is never updated.
grant select, insert, delete on outlet_tender to lumio_app;

-- One row per tenant. The rate is in hundredths of a percent, so 1050 is 10.5 percent. The ceiling
-- of 10 percent is the statutory maximum.
create table bill_settings (
    tenant_id uuid not null,
    pbjt_rate_bp smallint not null default 0,
    is_tax_inclusive boolean not null default false,
    updated_at timestamptz not null default now(),
    constraint bill_settings_pkey primary key (tenant_id),
    constraint bill_settings_tenant_id_fkey foreign key (tenant_id)
        references tenant (id) on delete restrict,
    constraint bill_settings_pbjt_rate_bp_check check (pbjt_rate_bp between 0 and 1000)
);

create trigger bill_settings_set_updated_at
    before update on bill_settings
    for each row
    when (old *<> new)
    execute function set_updated_at();

alter table bill_settings enable row level security;
alter table bill_settings force row level security;

create policy tenant_isolation on bill_settings
    using (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid)
    with check (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid);

-- The row is made by identity_confirm_registration below, like the subscription.
grant select, update (pbjt_rate_bp, is_tax_inclusive) on bill_settings to lumio_app;

-- The overrides of one outlet. A null column means the tenant value.
create table outlet_bill_settings (
    tenant_id uuid not null,
    outlet_id uuid not null,
    pbjt_rate_bp smallint,
    updated_at timestamptz not null default now(),
    constraint outlet_bill_settings_pkey primary key (tenant_id, outlet_id),
    constraint outlet_bill_settings_tenant_id_outlet_id_fkey foreign key (tenant_id, outlet_id)
        references outlet (tenant_id, id) on delete restrict,
    constraint outlet_bill_settings_pbjt_rate_bp_check check (pbjt_rate_bp between 0 and 1000)
);

create trigger outlet_bill_settings_set_updated_at
    before update on outlet_bill_settings
    for each row
    when (old *<> new)
    execute function set_updated_at();

alter table outlet_bill_settings enable row level security;
alter table outlet_bill_settings force row level security;

create policy tenant_isolation on outlet_bill_settings
    using (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid)
    with check (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid);

grant select, insert (tenant_id, outlet_id), update (pbjt_rate_bp)
    on outlet_bill_settings to lumio_app;

-- Same as the function of the subscription migration, and it also makes the cash tender and the
-- bill settings of the new tenant, in the same transaction.
create or replace function identity_confirm_registration(
    p_email text,
    p_code text,
    p_password_hash text,
    p_business_name text,
    p_owner_permissions text[],
    p_manager_permissions text[],
    p_cashier_permissions text[]
)
returns text
language plpgsql
security definer
set search_path = pg_catalog, public, pg_temp
as $$
declare
    v_tenant uuid := uuidv7();
    v_owner_role uuid := uuidv7();
    v_account uuid := uuidv7();
    v_staff uuid := uuidv7();
begin
    if not identity_check_registration_code(p_email, p_code) then
        return 'wrong_code';
    end if;
    if exists (select from account where email = p_email) then
        delete from pending_registration where email = p_email;
        return 'wrong_code';
    end if;

    perform set_config('app.tenant_id', v_tenant::text, true);
    insert into tenant (id, name) values (v_tenant, p_business_name);
    insert into subscription (tenant_id, trial_ends_at)
    values (v_tenant, now() + interval '30 days');
    insert into tender (tenant_id, id, kind, name)
    values (v_tenant, uuidv7(), 'cash', 'Cash');
    insert into bill_settings (tenant_id) values (v_tenant);
    insert into role (tenant_id, id, name, is_owner, permissions) values
        (v_tenant, v_owner_role, 'Owner', true, p_owner_permissions),
        (v_tenant, uuidv7(), 'Manager', false, p_manager_permissions),
        (v_tenant, uuidv7(), 'Cashier', false, p_cashier_permissions);
    insert into account (id, tenant_id, email, password_hash)
    values (v_account, v_tenant, p_email, p_password_hash);
    insert into staff (tenant_id, id, name, role_id, has_all_outlets, account_id)
    values (v_tenant, v_staff, p_business_name, v_owner_role, true, v_account);
    insert into audit_event (tenant_id, actor_staff_id, action, entity_type, entity_id, after)
    values (v_tenant, v_staff, 'tenant.create', 'tenant', v_tenant,
            jsonb_build_object('name', p_business_name));
    perform set_config('app.tenant_id', '', true);

    delete from pending_registration where email = p_email;
    delete from registration_failure where email = p_email;
    return 'created';
end
$$;

revoke all on function identity_confirm_registration(text, text, text, text, text[], text[], text[])
    from public;
grant execute on function identity_confirm_registration(text, text, text, text, text[], text[], text[])
    to lumio_app;
