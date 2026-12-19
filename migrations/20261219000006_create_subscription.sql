-- One row per tenant. The state a client sees (trial, active, grace, read_only) is derived from these
-- columns and the clock, never stored, so no job can fall behind. lumio_app can only read it: the row
-- is written by identity_confirm_registration below, and later by the billing paths that mark an
-- invoice paid, which are owner-run and not reachable through TenantTx.
create table subscription (
    tenant_id uuid not null,
    trial_ends_at timestamptz not null,
    -- Null before the first payment. Both or neither, and the end is after the start.
    current_period_start timestamptz,
    current_period_end timestamptz,
    -- Null during a trial that no one has converted.
    billing_interval text,
    created_at timestamptz not null default now(),
    updated_at timestamptz not null default now(),
    constraint subscription_pkey primary key (tenant_id),
    constraint subscription_tenant_id_fkey foreign key (tenant_id)
        references tenant (id) on delete restrict,
    constraint subscription_billing_interval_check
        check (billing_interval in ('monthly', 'yearly')),
    constraint subscription_period_check check (
        (current_period_start is null) = (current_period_end is null)
        and current_period_start < current_period_end
    ),
    constraint subscription_time_range_check check (
        trial_ends_at between '2026-01-01Z' and '3000-01-01Z'
        and current_period_end <= '3000-01-01Z'
        and current_period_start >= '2026-01-01Z'
    )
);

create trigger subscription_set_updated_at
    before update on subscription
    for each row
    when (old *<> new)
    execute function set_updated_at();

alter table subscription enable row level security;
alter table subscription force row level security;

create policy tenant_isolation on subscription
    using (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid)
    with check (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid);

grant select on subscription to lumio_app;

-- Same as the function of the identity migration, and it also stores the subscription of the new
-- tenant: a 30-day trial counted from the database's own clock, in the same transaction.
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
