-- Device enrolment and the device credential (docs/contract/devices.md). A till enrols with a short
-- code that a manager made for one outlet, and then keeps a rotating token pair fresh with a proof
-- signed by its own key.

alter table device
    -- The X.509 SubjectPublicKeyInfo of the till's EC P-256 key: the fixed 26-byte prefix and the
    -- 65-byte uncompressed point. The API checks that the point is on the curve before it stores it.
    add column public_key bytea not null,
    -- Changes with every enrolment. The till sends it with every sync request, so an operation it
    -- queued under an old epoch is still booked to the outlet of that epoch.
    add column epoch uuid not null default uuidv7(),
    add column enrolled_at timestamptz not null default now(),
    -- The last call to a sync route, which the sync routes write at most once a minute. It starts
    -- at enrolled_at: both come from now() of the enrolling transaction.
    add column last_contact_at timestamptz not null default now(),
    -- Written by revokeDevice, the drain by pushOperations. The app role gets no grant on them yet.
    add column revoked_at timestamptz,
    add column drained_at timestamptz,
    -- The last push that left nothing unsent. Written by pushOperations.
    add column last_sync_at timestamptz,
    add column device_letter char(1) not null,
    add constraint device_public_key_check check (
        length(public_key) = 91
        and substring(public_key from 1 for 26) = '\x3059301306072a8648ce3d020106082a8648ce3d030107034200'::bytea
        and get_byte(public_key, 26) = 4
    ),
    add constraint device_device_letter_check check (device_letter ~ '^[A-Z]$'),
    add constraint device_drained_at_check check (drained_at is null or revoked_at is not null);

-- A revoked device frees its letter. The enrolment takes a lock that orders two enrolments of one
-- outlet, so this index only stops one that the lock did not order.
create unique index device_outlet_letter_key on device (tenant_id, outlet_id, device_letter)
    where revoked_at is null;

-- An enrolment writes the key and the letter of a new device. A new enrolment of a device moves
-- it to the outlet of its code and writes the key, the epoch and the times again.
grant insert (public_key, device_letter) on device to lumio_app;
grant update (outlet_id, public_key, epoch, enrolled_at, last_contact_at, device_letter)
    on device to lumio_app;

-- The code a manager made for an outlet. Only the SHA-256 of the handle and the secret together is
-- kept, so the code cannot be read back. The handle is 4 of the 10 characters and finds the row
-- before any tenant is known.
create table device_enrolment_code (
    tenant_id uuid not null,
    id uuid not null default uuidv7(),
    outlet_id uuid not null,
    -- The device the code enrols again, or null for a new device.
    device_id uuid,
    handle text not null,
    secret_hash bytea not null,
    expires_at timestamptz not null,
    -- Wrong secrets for this handle. The fifth ends the code.
    attempts smallint not null default 0,
    used_at timestamptz,
    -- Set when a newer code for the same device replaces this one.
    ended_at timestamptz,
    created_by uuid not null,
    created_at timestamptz not null default now(),
    constraint device_enrolment_code_pkey primary key (tenant_id, id),
    constraint device_enrolment_code_tenant_id_outlet_id_fkey foreign key (tenant_id, outlet_id)
        references outlet (tenant_id, id) on delete restrict,
    constraint device_enrolment_code_tenant_id_device_id_fkey foreign key (tenant_id, device_id)
        references device (tenant_id, id) on delete cascade,
    constraint device_enrolment_code_tenant_id_created_by_fkey foreign key (tenant_id, created_by)
        references staff (tenant_id, id) on delete restrict,
    -- Crockford base32: the digits and the letters without I, L, O and U.
    constraint device_enrolment_code_handle_check check (handle ~ '^[0-9A-HJKMNP-TV-Z]{4}$'),
    constraint device_enrolment_code_secret_hash_check check (length(secret_hash) = 32),
    constraint device_enrolment_code_attempts_check check (attempts between 0 and 5)
);

-- identity_check_enrolment_code finds a row by its handle before it knows the tenant.
create index device_enrolment_code_handle_idx on device_enrolment_code (handle)
    where used_at is null and ended_at is null;
create index device_enrolment_code_tenant_id_device_id_idx
    on device_enrolment_code (tenant_id, device_id) where device_id is not null;
create index device_enrolment_code_tenant_id_outlet_id_idx on device_enrolment_code (tenant_id, outlet_id);

alter table device_enrolment_code enable row level security;
alter table device_enrolment_code force row level security;

create policy tenant_isolation on device_enrolment_code
    using (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid)
    with check (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid);

-- Lets identity_check_enrolment_code and identity_claim_enrolment_handle, which run as lumio_owner,
-- read a row without a tenant. It reads only, and only lumio_owner has it.
create policy platform_read on device_enrolment_code for select to lumio_owner using (true);

-- The count of wrong secrets is written by identity_check_enrolment_code alone. A route sets
-- used_at when the enrolment succeeds, and ended_at when a newer code replaces the row.
grant select on device_enrolment_code to lumio_app;
grant insert (tenant_id, outlet_id, device_id, handle, secret_hash, expires_at, created_by)
    on device_enrolment_code to lumio_app;
grant update (used_at, ended_at) on device_enrolment_code to lumio_app;

-- Every enrolment of a device, kept when the device enrols again. The outlet is the one the
-- operations queued under the epoch are booked to.
create table device_enrolment (
    tenant_id uuid not null,
    id uuid not null default uuidv7(),
    device_id uuid not null,
    epoch uuid not null,
    outlet_id uuid not null,
    public_key bytea not null,
    enrolled_at timestamptz not null default now(),
    constraint device_enrolment_pkey primary key (tenant_id, id),
    constraint device_enrolment_tenant_id_device_id_epoch_key unique (tenant_id, device_id, epoch),
    constraint device_enrolment_tenant_id_device_id_fkey foreign key (tenant_id, device_id)
        references device (tenant_id, id) on delete cascade,
    constraint device_enrolment_tenant_id_outlet_id_fkey foreign key (tenant_id, outlet_id)
        references outlet (tenant_id, id) on delete restrict
);

create index device_enrolment_tenant_id_outlet_id_idx on device_enrolment (tenant_id, outlet_id);

alter table device_enrolment enable row level security;
alter table device_enrolment force row level security;

create policy tenant_isolation on device_enrolment
    using (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid)
    with check (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid);

grant select, insert (tenant_id, device_id, epoch, outlet_id, public_key) on device_enrolment
    to lumio_app;

-- The device credential is two more kinds of credential: an access token that lives 15 minutes and
-- a refresh token that lives 30 days. They rotate as the owner app's tokens do, so a family is one
-- enrolment's chain of pairs. A device token belongs to a device, not to an account.
alter table credential
    add column device_id uuid,
    add column device_epoch uuid,
    -- Set on the tokens issued to a revoked device while it may still push.
    add column push_only boolean not null default false,
    alter column account_id drop not null,
    drop constraint credential_kind_check,
    add constraint credential_kind_check check (
        kind in ('web_session', 'app_access', 'app_refresh', 'device_access', 'device_refresh')
    ),
    drop constraint credential_rotation_check,
    add constraint credential_rotation_check check (
        (kind in ('app_refresh', 'device_refresh') or (rotated_at is null and not grace_used))
        and (not grace_used or rotated_at is not null)
    ),
    add constraint credential_subject_check check (
        (kind in ('device_access', 'device_refresh')) = (device_id is not null)
        and (device_id is null) = (device_epoch is null)
        and (device_id is null) = (account_id is not null)
        and (device_id is not null or not push_only)
    ),
    add constraint credential_tenant_id_device_id_fkey foreign key (tenant_id, device_id)
        references device (tenant_id, id) on delete cascade;

create index credential_tenant_id_device_id_idx on credential (tenant_id, device_id)
    where device_id is not null;

-- The part of a refresh that the owner app and the device share, moved out of
-- identity_refresh_credential so both rotate the same way. It takes the locks of the family, in id
-- order, and decides. It gives true when the caller may issue a new pair, after it has marked the
-- token rotated, spent the other refresh tokens of the family and ended its access tokens. It gives
-- false, and changes nothing, for a token that is unknown or that p_allowed refuses, and for an
-- unused token that has expired. It gives false after it has deleted the family when the token was
-- already used: a reuse. It returns instead of raising so the deletion commits. With p_allowed
-- false the family is left alone, so a refresh that is refused for another reason never revokes.
-- A token rotated no more than 60 seconds ago, whose grace is unused, gives one more pair and uses
-- its grace, and the pair of the first use then counts as reused. It runs with the rights of the
-- definer function that calls it, and has no grant to lumio_app.
create function identity_rotate_family(
    p_family uuid,
    p_refresh_kind text,
    p_access_kind text,
    p_refresh_hash bytea,
    p_allowed boolean
)
returns boolean
language plpgsql
set search_path = pg_catalog, public, pg_temp
as $$
declare
    v_row credential;
    v_token credential;
begin
    for v_row in select * from credential where family_id = p_family order by id for update loop
        if v_row.token_hash = p_refresh_hash and v_row.kind = p_refresh_kind then
            v_token := v_row;
        end if;
    end loop;
    if v_token.id is null or not p_allowed then
        return false;
    end if;

    if v_token.rotated_at is not null
       and (v_token.grace_used or now() - v_token.rotated_at > interval '60 seconds') then
        delete from credential where family_id = p_family;
        return false;
    end if;
    if v_token.expires_at <= now() then
        return false;
    end if;

    -- The right side reads the old row, so the second use of a token sets grace_used.
    update credential
    set rotated_at = coalesce(rotated_at, now()), grace_used = rotated_at is not null
    where id = v_token.id;
    -- Only the token used now may still be live or graced. A pair issued before, by the first use
    -- of this token or by an older one, becomes a reuse, so a family never has two live branches.
    update credential set rotated_at = coalesce(rotated_at, now()), grace_used = true
    where family_id = p_family and kind = p_refresh_kind and id <> v_token.id;
    update credential
    set expires_at = least(expires_at, now()), idle_expires_at = least(idle_expires_at, now())
    where family_id = p_family and kind = p_access_kind;
    return true;
end
$$;

-- The refresh of the owner app, as before, on the shared rotation. The staff profile is read before
-- the family is locked: a profile that is gone refuses the token and revokes nothing.
create or replace function identity_refresh_credential(
    p_refresh_hash bytea,
    p_new_access_hash bytea,
    p_new_refresh_hash bytea
)
returns table (access_expires_at text, refresh_expires_at text)
language plpgsql
security definer
set search_path = pg_catalog, public, pg_temp
as $$
declare
    v_family uuid;
    v_tenant uuid;
    v_account uuid;
begin
    select family_id, tenant_id, account_id into v_family, v_tenant, v_account from credential
    where token_hash = p_refresh_hash and kind = 'app_refresh';
    if v_family is null then
        return;
    end if;

    -- A password change or reset locks this row and then deletes every credential of the account.
    -- Waiting for it here, before the family, means that delete also sees the pair made below.
    perform from account where tenant_id = v_tenant and id = v_account for share;

    if identity_rotate_family(
        v_family, 'app_refresh', 'app_access', p_refresh_hash,
        identity_has_staff_profile(v_tenant, v_account)
    ) then
        return query select * from identity_issue_app_pair(
            v_tenant, v_account, v_family, p_new_access_hash, p_new_refresh_hash
        );
    end if;
end
$$;

-- The two tokens of a device family. Gives their expiry times and the id of the refresh token,
-- which goes into the device proof. A token has no idle limit, so its expiry is both. It runs with
-- the rights of the definer function that calls it, and has no grant to lumio_app.
create function identity_issue_device_pair(
    p_tenant uuid,
    p_device uuid,
    p_epoch uuid,
    p_family uuid,
    p_access_hash bytea,
    p_refresh_hash bytea,
    p_push_only boolean
)
returns table (access_expires_at text, refresh_expires_at text, refresh_token_id uuid)
language plpgsql
set search_path = pg_catalog, public, pg_temp
as $$
declare
    v_access_expires timestamptz := now() + interval '15 minutes';
    v_refresh_expires timestamptz := now() + interval '30 days';
    v_refresh_id uuid := uuidv7();
begin
    insert into credential (id, tenant_id, device_id, device_epoch, kind, token_hash, family_id,
                            push_only, last_used_at, idle_expires_at, expires_at)
    values (uuidv7(), p_tenant, p_device, p_epoch, 'device_access', p_access_hash, p_family,
            p_push_only, now(), v_access_expires, v_access_expires),
           (v_refresh_id, p_tenant, p_device, p_epoch, 'device_refresh', p_refresh_hash, p_family,
            p_push_only, now(), v_refresh_expires, v_refresh_expires);
    return query select identity_utc_text(v_access_expires), identity_utc_text(v_refresh_expires),
                        v_refresh_id;
end
$$;

-- Makes the first pair of an enrolment, in the transaction of the enrolment, and deletes every
-- earlier credential of the device, so the old tokens stop at once. It runs in the tenant
-- transaction of the caller and reads the tenant from it: FORCE row-level security binds this
-- function too, so a device that is not in that tenant, or that holds another epoch, gives no row.
create function identity_issue_device_credentials(
    p_device uuid,
    p_epoch uuid,
    p_access_hash bytea,
    p_refresh_hash bytea
)
returns table (access_expires_at text, refresh_expires_at text, refresh_token_id uuid)
language plpgsql
security definer
set search_path = pg_catalog, public, pg_temp
as $$
declare
    v_tenant uuid := nullif(current_setting('app.tenant_id', true), '')::uuid;
begin
    perform from device where tenant_id = v_tenant and id = p_device and epoch = p_epoch;
    if not found then
        return;
    end if;
    delete from credential where tenant_id = v_tenant and device_id = p_device;
    return query select * from identity_issue_device_pair(
        v_tenant, p_device, p_epoch, uuidv7(), p_access_hash, p_refresh_hash, false
    );
end
$$;

-- The device, the key and the token id of a device refresh token, whatever the state of the token,
-- so a valid proof can be told from a bad one before anything is spent. No row for an unknown token
-- or one of an epoch the device has left.
create function identity_find_device_refresh(p_refresh_hash bytea)
returns table (device_id uuid, refresh_token_id uuid, public_key bytea)
language plpgsql
security definer
set search_path = pg_catalog, public, pg_temp
as $$
declare
    v_tenant uuid;
    v_device uuid;
    v_epoch uuid;
    v_token uuid;
begin
    select tenant_id, credential.device_id, device_epoch, id into v_tenant, v_device, v_epoch, v_token
    from credential where token_hash = p_refresh_hash and kind = 'device_refresh';
    if not found then
        return;
    end if;
    perform set_config('app.tenant_id', v_tenant::text, true);
    return query select d.id, v_token, d.public_key from device d
        where d.tenant_id = v_tenant and d.id = v_device and d.epoch = v_epoch;
    perform set_config('app.tenant_id', '', true);
end
$$;

-- Swaps a refresh token for a new pair, after the API has checked the proof. The status is
-- 'refreshed' with the new expiry times and token id, 'refused' for a token that is unknown,
-- expired, reused or of another device, and 'revoked' when the device is revoked and has drained,
-- or 7 days have passed since it was revoked. A reuse deletes the family first, and the function
-- returns instead of raising so the deletion commits. A device that is revoked inside the window
-- gets push-only tokens. The device row is locked first, so a new enrolment, which writes the row
-- before it deletes the credentials, and a refresh run one after the other.
create function identity_refresh_device_credential(
    p_refresh_hash bytea,
    p_device uuid,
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
    if not found or v_device <> p_device then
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
        elsif identity_rotate_family(
            v_family, 'device_refresh', 'device_access', p_refresh_hash, true
        ) then
            select p.access_expires_at, p.refresh_expires_at, p.refresh_token_id
            into v_access, v_refresh, v_token
            from identity_issue_device_pair(
                v_tenant, v_device, v_epoch, v_family, p_new_access_hash, p_new_refresh_hash,
                v_row.revoked_at is not null
            ) p;
            v_status := 'refreshed';
        end if;
    end if;
    perform set_config('app.tenant_id', '', true);
    return query select v_status, v_access, v_refresh, v_token;
end
$$;

-- The device of a live access token, with what the API needs to work out its state, else no row.
-- Only a device access token is found: an owner-app or web token gives nothing here, and a device
-- token gives nothing to the functions that look for those. A revoked device keeps its token, which
-- the API refuses on every route but a push.
create function identity_find_device_session(p_token_hash bytea)
returns table (
    tenant_id uuid,
    device_id uuid,
    outlet_id uuid,
    device_epoch uuid,
    last_contact_at timestamptz,
    revoked_at timestamptz,
    push_only boolean
)
language plpgsql
security definer
set search_path = pg_catalog, public, pg_temp
as $$
declare
    v_tenant uuid;
    v_device uuid;
    v_epoch uuid;
    v_push_only boolean;
begin
    select credential.tenant_id, credential.device_id, credential.device_epoch, credential.push_only
    into v_tenant, v_device, v_epoch, v_push_only
    from credential
    where token_hash = p_token_hash and kind = 'device_access' and expires_at > now();
    if not found then
        return;
    end if;
    perform set_config('app.tenant_id', v_tenant::text, true);
    return query select v_tenant, d.id, d.outlet_id, d.epoch, d.last_contact_at, d.revoked_at,
                        v_push_only
        from device d where d.tenant_id = v_tenant and d.id = v_device and d.epoch = v_epoch;
    perform set_config('app.tenant_id', '', true);
end
$$;

-- Finds a live enrolment code by its handle and checks the secret, with no tenant known yet. It
-- gives the code, its tenant, outlet and device when the secret is right, and no row for an unknown
-- handle, a wrong secret, and an expired, used, replaced or exhausted code, so the five are not told
-- apart. A wrong secret for a live code adds 1 to its count, and the call commits on its own, so
-- the count stays although the enrolment that carried it fails. It spends nothing: the enrolment
-- spends the code in its own transaction, after the checks that must leave the code usable.
--
-- The row is found through platform_read, which sees every tenant, and then locked and written
-- under the tenant of that row: FORCE row-level security binds the owner too.
create function identity_check_enrolment_code(p_handle text, p_secret_hash bytea, p_now timestamptz)
returns table (tenant_id uuid, code_id uuid, outlet_id uuid, device_id uuid)
language plpgsql
security definer
set search_path = pg_catalog, public, pg_temp
as $$
declare
    v_tenant uuid;
    v_id uuid;
    v_code device_enrolment_code;
begin
    select c.tenant_id, c.id into v_tenant, v_id
    from device_enrolment_code c
    where c.handle = p_handle and c.used_at is null and c.ended_at is null
      and c.expires_at > p_now and c.attempts < 5
    limit 1;
    if not found then
        return;
    end if;

    perform set_config('app.tenant_id', v_tenant::text, true);
    select * into v_code from device_enrolment_code c where c.tenant_id = v_tenant and c.id = v_id
    for update;
    -- Checked on the locked row, so what a concurrent check or enrolment did is seen.
    if v_code.used_at is null and v_code.ended_at is null
       and v_code.expires_at > p_now and v_code.attempts < 5 then
        if v_code.secret_hash = p_secret_hash then
            return query select v_code.tenant_id, v_code.id, v_code.outlet_id, v_code.device_id;
        else
            update device_enrolment_code c set attempts = c.attempts + 1
            where c.tenant_id = v_tenant and c.id = v_id;
        end if;
    end if;
    perform set_config('app.tenant_id', '', true);
end
$$;

-- Whether no live code of any tenant holds the handle, so a handle finds one code. It takes a lock
-- on the handle that lasts until the end of the caller's transaction, so two creates of one handle
-- run one after the other, and the second sees the code of the first. It reads through
-- platform_read, which sees every tenant: a unique index cannot, because every unique key of a
-- tenant table starts with tenant_id.
create function identity_claim_enrolment_handle(p_handle text, p_now timestamptz)
returns boolean
language plpgsql
security definer
set search_path = pg_catalog, public, pg_temp
as $$
begin
    perform pg_advisory_xact_lock(hashtextextended('device_enrolment_handle:' || p_handle, 0));
    return not exists (
        select from device_enrolment_code c
        where c.handle = p_handle and c.used_at is null and c.ended_at is null
          and c.expires_at > p_now and c.attempts < 5
    );
end
$$;

revoke all on function identity_rotate_family(uuid, text, text, bytea, boolean) from public;
revoke all on function identity_issue_device_pair(uuid, uuid, uuid, uuid, bytea, bytea, boolean)
    from public;
revoke all on function identity_issue_device_credentials(uuid, uuid, bytea, bytea) from public;
revoke all on function identity_find_device_refresh(bytea) from public;
revoke all on function identity_refresh_device_credential(bytea, uuid, bytea, bytea) from public;
revoke all on function identity_find_device_session(bytea) from public;
revoke all on function identity_check_enrolment_code(text, bytea, timestamptz) from public;
revoke all on function identity_claim_enrolment_handle(text, timestamptz) from public;
grant execute on function identity_issue_device_credentials(uuid, uuid, bytea, bytea) to lumio_app;
grant execute on function identity_find_device_refresh(bytea) to lumio_app;
grant execute on function identity_refresh_device_credential(bytea, uuid, bytea, bytea)
    to lumio_app;
grant execute on function identity_find_device_session(bytea) to lumio_app;
grant execute on function identity_check_enrolment_code(text, bytea, timestamptz) to lumio_app;
grant execute on function identity_claim_enrolment_handle(text, timestamptz) to lumio_app;
