-- The owner app's tokens are rows of credential too, so a password reset or change, which delete
-- every row of an account, end them with the web sessions. One sign-in makes one family: a short
-- access token and a rotating refresh token that share family_id. An app token has no CSRF token,
-- and a web session has no family.
alter table credential
    add column family_id uuid,
    add column rotated_at timestamptz,
    add column grace_used boolean not null default false,
    alter column csrf_token drop not null,
    drop constraint credential_kind_check,
    add constraint credential_kind_check check (kind in ('web_session', 'app_access', 'app_refresh')),
    add constraint credential_family_check check (
        (kind = 'web_session') = (family_id is null) and (kind = 'web_session') = (csrf_token is not null)
    ),
    -- Only a refresh token rotates, and only a rotated one can have used its grace.
    add constraint credential_rotation_check check (
        (kind = 'app_refresh' or (rotated_at is null and not grace_used))
        and (not grace_used or rotated_at is not null)
    );

create index credential_family_id_idx on credential (family_id);

-- Shared by the functions below, which run it with their own rights: it has no grant to lumio_app.
-- The time as text in UTC, ready for the response.
create function identity_utc_text(p_time timestamptz)
returns text
language sql
immutable
set search_path = pg_catalog, public, pg_temp
as $$ select to_char(p_time at time zone 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.MS"Z"') $$;

-- Whether the account has a staff profile in its tenant. FORCE row-level security binds the owner
-- too, so the tenant is set before staff is read and cleared after. It runs with the rights of the
-- definer function that calls it, and has no grant to lumio_app.
create function identity_has_staff_profile(p_tenant uuid, p_account uuid)
returns boolean
language plpgsql
set search_path = pg_catalog, public, pg_temp
as $$
declare
    v_has_profile boolean;
begin
    perform set_config('app.tenant_id', p_tenant::text, true);
    v_has_profile := exists (select from staff where tenant_id = p_tenant and account_id = p_account);
    perform set_config('app.tenant_id', '', true);
    return v_has_profile;
end
$$;

-- The two tokens of a family, issued at sign-in and at each refresh: an access token that lives 15
-- minutes and a refresh token that lives 30 days, and neither outlives 90 days after the sign-in
-- that started the family. family_id is a uuidv7 made at sign-in, so its time is when the family
-- began. An app token has no idle limit, so both limits are its expiry. Gives the two expiry times.
-- It runs with the rights of the definer function that calls it, and has no grant to lumio_app.
create function identity_issue_app_pair(
    p_tenant uuid,
    p_account uuid,
    p_family uuid,
    p_access_hash bytea,
    p_refresh_hash bytea
)
returns table (access_expires_at text, refresh_expires_at text)
language plpgsql
set search_path = pg_catalog, public, pg_temp
as $$
declare
    v_refresh_expires timestamptz :=
        least(now() + interval '30 days', uuid_extract_timestamp(p_family) + interval '90 days');
    v_access_expires timestamptz := least(now() + interval '15 minutes', v_refresh_expires);
begin
    insert into credential (tenant_id, account_id, kind, token_hash, family_id, last_used_at,
                            idle_expires_at, expires_at)
    values (p_tenant, p_account, 'app_access', p_access_hash, p_family, now(),
            v_access_expires, v_access_expires),
           (p_tenant, p_account, 'app_refresh', p_refresh_hash, p_family, now(),
            v_refresh_expires, v_refresh_expires);
    return query select identity_utc_text(v_access_expires), identity_utc_text(v_refresh_expires);
end
$$;

-- The password check of every sign-in, so the web and the owner app count wrong passwords toward
-- one lock. The caller has already checked the password, with the same work for every email, and
-- says the result in p_password_ok. It gives the account of a right password, and a row of nulls
-- for a locked account, an unknown email, a wrong password and an account without a staff profile.
-- A locked account is neither counted nor extended. A lock that has ended starts the count again,
-- so each lock takes five wrong passwords. A right password clears the count.
create function identity_verify_sign_in(p_email text, p_checked_hash text, p_password_ok boolean)
returns account
language plpgsql
set search_path = pg_catalog, public, pg_temp
as $$
declare
    v_account account;
    v_failures integer;
begin
    -- A lost failure count or session costs nothing, and without the flush a counted wrong password
    -- answers as fast as an unknown email.
    perform set_config('synchronous_commit', 'off', true);

    select * into v_account from account where email = p_email for update;
    if not found or coalesce(v_account.locked_until > now(), false) then
        return null;
    end if;

    -- A password checked against a hash that a reset has since replaced counts as a wrong one.
    if not p_password_ok or v_account.password_hash is distinct from p_checked_hash then
        -- Here locked_until, when set, is already past: a live lock returned above.
        v_failures := case when v_account.locked_until is null then v_account.failed_sign_ins else 0 end + 1;
        update account
        set failed_sign_ins = v_failures,
            locked_until = case when v_failures >= 5 then now() + interval '15 minutes' end
        where id = v_account.id;
        return null;
    end if;

    if not identity_has_staff_profile(v_account.tenant_id, v_account.id) then
        return null;
    end if;

    update account set failed_sign_ins = 0, locked_until = null
    where id = v_account.id and (failed_sign_ins <> 0 or locked_until is not null);
    return v_account;
end
$$;

-- The web sign-in. It shares the password check with the app sign-in through identity_verify_sign_in.
create or replace function identity_complete_sign_in(
    p_email text,
    p_checked_hash text,
    p_password_ok boolean,
    p_token_hash bytea,
    p_csrf_token text
)
returns boolean
language plpgsql
security definer
set search_path = pg_catalog, public, pg_temp
as $$
declare
    v_account account := identity_verify_sign_in(p_email, p_checked_hash, p_password_ok);
begin
    if v_account.id is null then
        return false;
    end if;
    insert into credential (tenant_id, account_id, kind, token_hash, csrf_token, last_used_at,
                            idle_expires_at, expires_at)
    values (v_account.tenant_id, v_account.id, 'web_session', p_token_hash, p_csrf_token, now(),
            now() + interval '30 minutes', now() + interval '12 hours');
    return true;
end
$$;

-- Starts a family after the same check as the web sign-in (auth.md, "AppTokens"). Gives the two
-- expiry times, or no row when the sign-in fails.
create function identity_complete_app_sign_in(
    p_email text,
    p_checked_hash text,
    p_password_ok boolean,
    p_access_hash bytea,
    p_refresh_hash bytea
)
returns table (access_expires_at text, refresh_expires_at text)
language plpgsql
security definer
set search_path = pg_catalog, public, pg_temp
as $$
declare
    v_account account := identity_verify_sign_in(p_email, p_checked_hash, p_password_ok);
begin
    if v_account.id is null then
        return;
    end if;
    return query select * from identity_issue_app_pair(
        v_account.tenant_id, v_account.id, uuidv7(), p_access_hash, p_refresh_hash
    );
end
$$;

-- The session of an access token while it lives, else no row, with the columns of
-- identity_find_session. It writes nothing: an access token is short and has no idle limit, so its
-- idle limit is its expiry and it has no CSRF token.
create function identity_find_app_session(p_token_hash bytea)
returns table (
    account_id uuid,
    tenant_id uuid,
    email text,
    csrf_token text,
    idle_expires_at text,
    expires_at text
)
language sql
security definer
set search_path = pg_catalog, public, pg_temp
as $$
    select c.account_id, c.tenant_id, a.email, null::text,
           identity_utc_text(c.expires_at), identity_utc_text(c.expires_at)
    from credential c
    join account a on a.tenant_id = c.tenant_id and a.id = c.account_id
    where c.token_hash = p_token_hash and c.kind = 'app_access' and c.expires_at > now()
$$;

-- Swaps a refresh token for a new pair of its family. It gives one row of the two expiry times
-- when it rotated, and no row for a token that is unknown, expired, of an account without a staff
-- profile, or reused. A reuse deletes the family first, and the function returns instead of
-- raising so the deletion commits. It takes a share lock on the account, then a lock on every row
-- of the family in id order, so two calls cannot deadlock. It reads its token from the locked
-- rows, so of two calls with one token the second sees what the first did:
-- - A token not yet used is marked rotated.
-- - A token rotated no more than 60 seconds ago, whose grace is unused, gives one more pair and
--   uses its grace, and the pair of the first use then counts as reused. A third use is a reuse,
--   whatever the time.
-- - Any other use of a rotated token is a reuse, even after its expiry. It deletes the family,
--   access tokens included. A token that was never used and has expired is only refused.
-- - Every swap spends every other refresh token of the family and ends the access token, so a
--   family has one live refresh token and one live access token. The ended access token stays,
--   dead, so identity_revoke_family can still find the family.
create function identity_refresh_credential(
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
    v_row credential;
    v_token credential;
begin
    select family_id, tenant_id, account_id into v_family, v_tenant, v_account from credential
    where token_hash = p_refresh_hash and kind = 'app_refresh';
    if v_family is null then
        return;
    end if;

    -- A password change or reset locks this row and then deletes every credential of the account.
    -- Waiting for it here, before the family, means that delete also sees the pair made below.
    perform from account where tenant_id = v_tenant and id = v_account for share;

    for v_row in select * from credential where family_id = v_family order by id for update loop
        if v_row.token_hash = p_refresh_hash and v_row.kind = 'app_refresh' then
            v_token := v_row;
        end if;
    end loop;
    if v_token.id is null or not identity_has_staff_profile(v_tenant, v_account) then
        return;
    end if;

    if v_token.rotated_at is not null
       and (v_token.grace_used or now() - v_token.rotated_at > interval '60 seconds') then
        delete from credential where family_id = v_family;
        return;
    end if;
    if v_token.expires_at <= now() then
        return;
    end if;

    -- The right side reads the old row, so the second use of a token sets grace_used.
    update credential
    set rotated_at = coalesce(rotated_at, now()), grace_used = rotated_at is not null
    where id = v_token.id;
    -- Only the token used now may still be live or graced. A pair issued before, by the first use
    -- of this token or by an older one, becomes a reuse, so a family never has two live branches.
    update credential set rotated_at = coalesce(rotated_at, now()), grace_used = true
    where family_id = v_family and kind = 'app_refresh' and id <> v_token.id;
    update credential
    set expires_at = least(expires_at, now()), idle_expires_at = least(idle_expires_at, now())
    where family_id = v_family and kind = 'app_access';
    return query select * from identity_issue_app_pair(
        v_tenant, v_account, v_family, p_new_access_hash, p_new_refresh_hash
    );
end
$$;

-- Ends the family of an access token: its access and refresh tokens and every token issued from
-- them. True when there was one. It takes the locks of identity_refresh_credential first, so a
-- refresh running at the same time cannot leave a new pair behind.
create function identity_revoke_family(p_access_hash bytea)
returns boolean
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
    where token_hash = p_access_hash and kind = 'app_access';
    if v_family is null then
        return false;
    end if;
    perform from account where tenant_id = v_tenant and id = v_account for share;
    perform from credential where family_id = v_family order by id for update;
    delete from credential where family_id = v_family;
    return true;
end
$$;

-- Now that app tokens share the table, a web sign-out deletes only a web session.
create or replace function identity_delete_session(p_token_hash bytea)
returns boolean
language sql
security definer
set search_path = pg_catalog, public, pg_temp
as $$
    with deleted as (
        delete from credential where token_hash = p_token_hash and kind = 'web_session' returning 1
    )
    select exists (select from deleted)
$$;

revoke all on function identity_utc_text(timestamptz) from public;
revoke all on function identity_has_staff_profile(uuid, uuid) from public;
revoke all on function identity_issue_app_pair(uuid, uuid, uuid, bytea, bytea) from public;
revoke all on function identity_verify_sign_in(text, text, boolean) from public;
revoke all on function identity_complete_app_sign_in(text, text, boolean, bytea, bytea) from public;
revoke all on function identity_find_app_session(bytea) from public;
revoke all on function identity_refresh_credential(bytea, bytea, bytea) from public;
revoke all on function identity_revoke_family(bytea) from public;
grant execute on function identity_complete_app_sign_in(text, text, boolean, bytea, bytea)
    to lumio_app;
grant execute on function identity_find_app_session(bytea) to lumio_app;
grant execute on function identity_refresh_credential(bytea, bytea, bytea) to lumio_app;
grant execute on function identity_revoke_family(bytea) to lumio_app;
