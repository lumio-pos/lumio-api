-- A sign-in comes before any tenant is known, and the session cookie names no tenant, so credential
-- sits outside row-level security like the other identity tables. It has no grant to lumio_app: the
-- app role reaches it only through the identity_* functions below. Only a hash of the token is kept.
create table credential (
    id uuid not null default uuidv7(),
    tenant_id uuid not null,
    account_id uuid not null,
    -- Later credentials, such as the owner app's tokens, add their kinds to this check.
    kind text not null,
    token_hash bytea not null,
    csrf_token text not null,
    last_used_at timestamptz not null,
    idle_expires_at timestamptz not null,
    expires_at timestamptz not null,
    created_at timestamptz not null default now(),
    constraint credential_pkey primary key (id),
    constraint credential_token_hash_key unique (token_hash),
    constraint credential_tenant_id_account_id_fkey foreign key (tenant_id, account_id)
        references account (tenant_id, id) on delete cascade,
    constraint credential_kind_check check (kind in ('web_session')),
    constraint credential_token_hash_check check (length(token_hash) = 32),
    constraint credential_csrf_token_check check (length(csrf_token) = 64),
    constraint credential_expiry_check check (idle_expires_at <= expires_at)
);

create index credential_tenant_id_account_id_idx on credential (tenant_id, account_id);

-- The time is the database's own, so no caller can move a session's limits. The 30 minutes idle, 12
-- hours absolute, five tries and 15 minutes lock are auth.md, "createSession" and "Session". The app
-- role learns a password hash and reports the check, because PostgreSQL has no Argon2: a caller
-- holding lumio_app can sign in as anyone, as it can already set app.tenant_id to any tenant.

-- The stored password hash of an email, or null when there is no such account.
create function identity_find_account(p_email text)
returns text
language sql
security definer
set search_path = pg_catalog, public, pg_temp
as $$ select password_hash from account where email = p_email $$;

-- Counts a wrong password, or starts a session after a right one. The caller has already checked
-- the password, with the same work for every email, and says the result in p_password_ok. A locked
-- account, an unknown email and an account without a staff profile fail like a wrong password, and a
-- locked account is neither counted nor extended. A lock that has ended starts the count again, so
-- each lock takes five wrong passwords.
create function identity_complete_sign_in(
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
    v_account account;
    v_failures integer;
    v_has_profile boolean;
begin
    -- A lost failure count or session costs nothing, and without the flush a counted wrong password
    -- answers as fast as an unknown email.
    perform set_config('synchronous_commit', 'off', true);

    select * into v_account from account where email = p_email for update;
    if not found or coalesce(v_account.locked_until > now(), false) then
        return false;
    end if;

    -- A password checked against a hash that a reset has since replaced counts as a wrong one.
    if not p_password_ok or v_account.password_hash is distinct from p_checked_hash then
        -- Here locked_until, when set, is already past: a live lock returned above.
        v_failures := case when v_account.locked_until is null then v_account.failed_sign_ins else 0 end + 1;
        update account
        set failed_sign_ins = v_failures,
            locked_until = case when v_failures >= 5 then now() + interval '15 minutes' end
        where id = v_account.id;
        return false;
    end if;

    -- FORCE row-level security binds the owner too, so the tenant is set before staff is read.
    perform set_config('app.tenant_id', v_account.tenant_id::text, true);
    v_has_profile := exists (
        select from staff where tenant_id = v_account.tenant_id and account_id = v_account.id
    );
    perform set_config('app.tenant_id', '', true);
    if not v_has_profile then
        return false;
    end if;

    update account set failed_sign_ins = 0, locked_until = null
    where id = v_account.id and (failed_sign_ins <> 0 or locked_until is not null);
    insert into credential (tenant_id, account_id, kind, token_hash, csrf_token, last_used_at,
                            idle_expires_at, expires_at)
    values (v_account.tenant_id, v_account.id, 'web_session', p_token_hash, p_csrf_token, now(),
            now() + interval '30 minutes', now() + interval '12 hours');
    return true;
end
$$;

-- The session of a token while both limits hold, else no row. A request moves the idle limit to 30
-- minutes from now, capped at the absolute limit, but writes only when the last write is a minute
-- old, so a burst of requests costs one write. The times come back as text in UTC, ready for the
-- response.
create function identity_find_session(p_token_hash bytea)
returns table (
    account_id uuid,
    tenant_id uuid,
    email text,
    csrf_token text,
    idle_expires_at text,
    expires_at text
)
language plpgsql
security definer
set search_path = pg_catalog, public, pg_temp
as $$
begin
    update credential c
    set last_used_at = now(),
        idle_expires_at = least(now() + interval '30 minutes', c.expires_at)
    where c.token_hash = p_token_hash and c.kind = 'web_session'
      and c.idle_expires_at > now() and c.expires_at > now()
      and c.last_used_at <= now() - interval '1 minute';

    return query
    select c.account_id, c.tenant_id, a.email, c.csrf_token,
           to_char(c.idle_expires_at at time zone 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.MS"Z"'),
           to_char(c.expires_at at time zone 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.MS"Z"')
    from credential c
    join account a on a.tenant_id = c.tenant_id and a.id = c.account_id
    where c.token_hash = p_token_hash and c.kind = 'web_session'
      and c.idle_expires_at > now() and c.expires_at > now();
end
$$;

-- Ends the session of a token. True when there was one.
create function identity_delete_session(p_token_hash bytea)
returns boolean
language sql
security definer
set search_path = pg_catalog, public, pg_temp
as $$
    with deleted as (delete from credential where token_hash = p_token_hash returning 1)
    select exists (select from deleted)
$$;

revoke all on function identity_find_account(text) from public;
revoke all on function identity_complete_sign_in(text, text, boolean, bytea, text) from public;
revoke all on function identity_find_session(bytea) from public;
revoke all on function identity_delete_session(bytea) from public;
grant execute on function identity_find_account(text) to lumio_app;
grant execute on function identity_complete_sign_in(text, text, boolean, bytea, text)
    to lumio_app;
grant execute on function identity_find_session(bytea) to lumio_app;
grant execute on function identity_delete_session(bytea) to lumio_app;
