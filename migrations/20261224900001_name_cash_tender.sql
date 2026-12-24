-- Same as the function of the selling settings migration, and the cash tender of a new tenant has its
-- Indonesian name. A tenant that exists keeps the name it has, because it can rename it.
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
    values (v_tenant, uuidv7(), 'cash', 'Tunai');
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
