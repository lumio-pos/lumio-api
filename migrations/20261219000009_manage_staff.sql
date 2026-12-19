alter table staff
    -- A deactivated profile keeps its role, outlets and account link, and cannot sign in anywhere.
    add column deactivated_at timestamptz,
    -- SHA-256 of the fields of the create request, so a repeat of it can be told from a reused id.
    add column create_hash bytea,
    add constraint staff_create_hash_check check (length(create_hash) = 32);

-- Ids of staff profiles are made by the client, so id is insertable. It is never updatable, and
-- neither are account_id (a profile is linked to an account by a function, not by a route),
-- create_hash and the dates (the trigger sets updated_at).
grant insert (tenant_id, id, name, role_id, has_all_outlets, create_hash) on staff to lumio_app;
grant update (name, role_id, has_all_outlets, deactivated_at) on staff to lumio_app;

-- A change of the outlets of a profile is a change of the profile, but it only writes staff_outlet.
-- The app touches the row by setting a column to its own value, which the row-image test of the
-- trigger of migration 1 does not see, so the trigger fires on every update. Every route that
-- updates a profile does so only when something changed.
drop trigger staff_set_updated_at on staff;
create trigger staff_set_updated_at
    before update on staff
    for each row
    execute function set_updated_at();
grant delete on staff to lumio_app;

-- A deactivated profile fails every sign-in and every token refresh like a wrong password, because
-- both callers (identity_verify_sign_in and identity_refresh_credential) ask this one question.
create or replace function identity_has_staff_profile(p_tenant uuid, p_account uuid)
returns boolean
language plpgsql
set search_path = pg_catalog, public, pg_temp
as $$
declare
    v_has_profile boolean;
begin
    perform set_config('app.tenant_id', p_tenant::text, true);
    v_has_profile := exists (
        select from staff
        where tenant_id = p_tenant and account_id = p_account and deactivated_at is null
    );
    perform set_config('app.tenant_id', '', true);
    return v_has_profile;
end
$$;

-- Ends every session and token of the account linked to a staff profile: web sessions, access
-- tokens and refresh tokens. True when the profile has an account. The account is read under the
-- tenant that the caller's transaction has set, so a profile id of another tenant finds nothing.
-- It locks the account row first, as a password change does, and identity_refresh_credential waits
-- for that lock before it issues a pair, so a refresh running at the same time cannot leave a new
-- pair behind. It never touches app.tenant_id, which the caller's transaction owns.
create function identity_revoke_staff_credentials(p_staff uuid)
returns boolean
language plpgsql
security definer
set search_path = pg_catalog, public, pg_temp
as $$
declare
    v_tenant uuid := nullif(current_setting('app.tenant_id', true), '')::uuid;
    v_account uuid;
begin
    select account_id into v_account from staff where tenant_id = v_tenant and id = p_staff;
    if v_account is null then
        return false;
    end if;
    perform from account where tenant_id = v_tenant and id = v_account for update;
    delete from credential where tenant_id = v_tenant and account_id = v_account;
    return true;
end
$$;

revoke all on function identity_has_staff_profile(uuid, uuid) from public;
revoke all on function identity_revoke_staff_credentials(uuid) from public;
grant execute on function identity_revoke_staff_credentials(uuid) to lumio_app;
