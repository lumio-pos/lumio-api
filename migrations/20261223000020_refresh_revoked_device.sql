-- A revoked device refreshes only to push the sales it has not sent. The reuse rule would delete
-- the family of a till that lost the answer to a refresh, and a revoked device has no way to enrol
-- again, so those sales would be lost. A used refresh token of a revoked device still gives a new
-- pair until it expires. CASE, because SQL does not promise the order of OR and the rotation
-- deletes rows.
create or replace function identity_refresh_device_credential(
    p_refresh_hash bytea,
    p_new_access_hash bytea,
    p_new_refresh_hash bytea
)
returns table (status text, access_expires_at text, refresh_expires_at text, refresh_token_id uuid)
language plpgsql
security definer
set search_path = pg_catalog, public, pg_temp
as $$
declare
    v_family uuid;
    v_tenant uuid;
    v_device uuid;
    v_epoch uuid;
    v_row device;
    v_status text := 'refused';
    v_access text;
    v_refresh text;
    v_token uuid;
begin
    select family_id, tenant_id, credential.device_id, device_epoch
    into v_family, v_tenant, v_device, v_epoch
    from credential where token_hash = p_refresh_hash and kind = 'device_refresh';
    if not found then
        return query select v_status, null::text, null::text, null::uuid;
        return;
    end if;

    perform set_config('app.tenant_id', v_tenant::text, true);
    select * into v_row from device
    where tenant_id = v_tenant and id = v_device and epoch = v_epoch for share;
    if found then
        if v_row.revoked_at is not null
           and (v_row.drained_at is not null or v_row.revoked_at + interval '7 days' <= now()) then
            v_status := 'revoked';
        elsif (case
            when v_row.revoked_at is null then
                identity_rotate_family(v_family, 'device_refresh', 'device_access', p_refresh_hash)
            else exists (select 1 from credential
                         where token_hash = p_refresh_hash and expires_at > now())
        end) then
            select p.access_expires_at, p.refresh_expires_at, p.refresh_token_id
            into v_access, v_refresh, v_token
            from identity_issue_device_pair(
                v_tenant, v_device, v_epoch, v_family, p_new_access_hash, p_new_refresh_hash
            ) p;
            v_status := 'refreshed';
        end if;
    end if;
    perform set_config('app.tenant_id', '', true);
    return query select v_status, v_access, v_refresh, v_token;
end
$$;
