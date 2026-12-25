-- A till stays signed in when the answer to a refresh is lost (docs/contract/devices.md,
-- "refreshDeviceToken", LUM-308). The owner app keeps identity_rotate_family.
--
-- A refresh token of a till is in one of three states. A pair is used when its access token opens a
-- call or its refresh token is exchanged.
--   unspent  rotated_at is null. The newest token of its family.
--   spent    rotated_at is set and grace_used is not. A newer pair was issued, and none was used.
--            The answer may be lost, so it is exchanged again, however late.
--   over     grace_used is set, since rotated_at. A newer pair was used.
--
-- An exchange, the first call of an access token and an enrolment lock the row of the device before
-- they write a token. So those of one till run one after the other, and one that waited sees the
-- tokens as the one before it left them:
--   Of the exchange of a spent token and the first call with the pair given before, only one works.
--   After the call the token is over and the exchange is refused. After the exchange the access
--   token is gone and the call gets 401.
--   Two first calls with one access token both work. The second finds nothing left to end.
--   An enrolment deletes the tokens, so what waited for it is refused.
-- The purge of expired tokens and the deletion of a tenant do not take that lock. If one of them
-- and a call of the till wait for each other, the database ends one of the two. The job runs again
-- by itself, and the till repeats its call.

-- Whether the refresh token that a till presents gives a new pair, and the states that follow. The
-- caller has locked the device. It runs with the rights of that definer function, and has no grant
-- to lumio_app.
create function identity_rotate_device_family(p_refresh_hash bytea)
returns boolean
language plpgsql
set search_path = pg_catalog, public, pg_temp
as $$
declare
    v_token credential;
begin
    select * into v_token from credential where token_hash = p_refresh_hash;
    if not found or v_token.expires_at <= now() then
        return false;
    end if;

    -- In the first minute it is a late copy of a request that the till gave up on, and it must not
    -- end the pair that the till works with. After that it is a reuse.
    if v_token.grace_used then
        if now() - v_token.rotated_at > interval '60 seconds' then
            delete from credential where family_id = v_token.family_id;
        end if;
        return false;
    end if;

    -- The id is made under the lock on the device, so it follows the order of issue. A spent token
    -- that came after this one stays spent: the till may have got that pair and not this one.
    update credential set rotated_at = now(), grace_used = true
    where family_id = v_token.family_id and kind = 'device_refresh' and not grace_used
      and id < v_token.id;
    update credential set rotated_at = now()
    where family_id = v_token.family_id and kind = 'device_refresh' and rotated_at is null;
    delete from credential where family_id = v_token.family_id and kind = 'device_access';
    return true;
end
$$;

revoke all on function identity_rotate_device_family(bytea) from public;

-- The function of 20261223000020 with the rotation above, and with FOR NO KEY UPDATE on the device,
-- which a second exchange waits for, in place of FOR SHARE. A revoked device keeps its rule: any
-- token gives a new pair until it expires. CASE, because SQL does not promise the order of OR and
-- the rotation deletes rows.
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
    where tenant_id = v_tenant and id = v_device and epoch = v_epoch for no key update;
    if found then
        if v_row.revoked_at is not null
           and (v_row.drained_at is not null or v_row.revoked_at + interval '7 days' <= now()) then
            v_status := 'revoked';
        elsif (case
            when v_row.revoked_at is null then identity_rotate_device_family(p_refresh_hash)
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

-- The function of 20261220000004, and the first call that an access token opens ends the spent
-- refresh tokens of its family: the till has the new pair. last_used_at equals created_at until
-- that call, because both are the now() of the issue, so a later call writes nothing and waits for
-- no lock. The app runs this as a statement of its own, so the end is kept when the request fails
-- later.
create or replace function identity_find_device_session(p_access_hash bytea)
returns table (
    tenant_id uuid,
    device_id uuid,
    outlet_id uuid,
    epoch uuid,
    revoked_at timestamptz,
    drained_at timestamptz
)
language plpgsql
security definer
set search_path = pg_catalog, public, pg_temp
as $$
declare
    v_token credential;
begin
    select * into v_token from credential c
    where c.token_hash = p_access_hash and c.kind = 'device_access' and c.expires_at > now();
    if not found then
        return;
    end if;

    perform set_config('app.tenant_id', v_token.tenant_id::text, true);
    if v_token.last_used_at = v_token.created_at then
        -- This waits for a push of the till that is running, as an exchange does.
        perform from device d
        where d.tenant_id = v_token.tenant_id and d.id = v_token.device_id for no key update;
        update credential c set last_used_at = now() where c.id = v_token.id;
        -- An exchange, a reuse or an enrolment has deleted the token in the meantime.
        if not found then
            perform set_config('app.tenant_id', '', true);
            return;
        end if;
        update credential c set rotated_at = now(), grace_used = true
        where c.family_id = v_token.family_id and c.kind = 'device_refresh'
          and c.rotated_at is not null and not c.grace_used;
    end if;
    return query select d.tenant_id, d.id, d.outlet_id, d.epoch, d.revoked_at, d.drained_at
        from device d
        where d.tenant_id = v_token.tenant_id and d.id = v_token.device_id
          and d.epoch = v_token.device_epoch;
    perform set_config('app.tenant_id', '', true);
end
$$;
