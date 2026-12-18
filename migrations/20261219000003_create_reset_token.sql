-- Like credential, reset_token sits outside row-level security and has no grant to lumio_app: the app
-- role reaches it only through the identity_* functions below. Only a hash of the token is kept.
create table reset_token (
    id uuid not null default uuidv7(),
    -- Null for a token stored for an email without an account. identity_request_reset stores one, so
    -- that an email with an account and one without cost the same writes. No function accepts it.
    account_id uuid,
    token_hash bytea not null,
    expires_at timestamptz not null,
    used_at timestamptz,
    created_at timestamptz not null default now(),
    constraint reset_token_pkey primary key (id),
    constraint reset_token_token_hash_key unique (token_hash),
    constraint reset_token_account_id_fkey foreign key (account_id)
        references account (id) on delete cascade,
    constraint reset_token_token_hash_check check (length(token_hash) = 32)
);

create index reset_token_account_id_idx on reset_token (account_id);
create index reset_token_expires_at_idx on reset_token (expires_at);

-- Stores the hash of a new token that lives 30 minutes, and drops the unused tokens of the account
-- (auth.md, "requestPasswordReset"). An email without an account gets a token no function accepts, so
-- both answers cost the same writes. Expired tokens of every account go too, which also bounds those
-- tokens. True when the email has an account, and the caller then sends the link. The account row is
-- locked first, the order identity_reset_password takes too, so two requests leave one live token
-- and a request and a reset cannot deadlock.
create function identity_request_reset(p_email text, p_token_hash bytea)
returns boolean
language plpgsql
security definer
set search_path = pg_catalog, public, pg_temp
as $$
declare
    v_account uuid;
begin
    select id into v_account from account where email = p_email for update;
    delete from reset_token
    where expires_at <= now() or (account_id = v_account and used_at is null);
    insert into reset_token (account_id, token_hash, expires_at)
    values (v_account, p_token_hash, now() + interval '30 minutes');
    return v_account is not null;
end
$$;

-- Whether a token could still reset a password. It writes nothing, and the caller hashes the new
-- password only after this says yes. identity_reset_password checks again under the row locks.
create function identity_check_reset_token(p_token_hash bytea)
returns boolean
language sql
security definer
set search_path = pg_catalog, public, pg_temp
as $$
    select exists (
        select from reset_token
        where token_hash = p_token_hash and account_id is not null
          and used_at is null and expires_at > now()
    )
$$;

-- Consumes a token and sets the password in one step. It lifts a lock, clears the count of wrong
-- passwords and ends every session and token of the account. A token that is unknown, used or
-- expired changes nothing and gives false. Of two calls with one token only one gets true: the
-- second waits for the account row and then sees the token used.
create function identity_reset_password(p_token_hash bytea, p_password_hash text)
returns boolean
language plpgsql
security definer
set search_path = pg_catalog, public, pg_temp
as $$
declare
    v_account uuid;
    v_tenant uuid;
    v_token reset_token;
begin
    select account_id into v_account from reset_token where token_hash = p_token_hash;
    if v_account is null then
        return false;
    end if;

    select tenant_id into v_tenant from account where id = v_account for update;
    if not found then
        return false;
    end if;
    select * into v_token from reset_token where token_hash = p_token_hash for update;
    if not found or v_token.used_at is not null or v_token.expires_at <= now() then
        return false;
    end if;

    update reset_token set used_at = now() where id = v_token.id;
    update account
    set password_hash = p_password_hash, failed_sign_ins = 0, locked_until = null
    where id = v_account;
    delete from credential where account_id = v_account;

    -- FORCE row-level security binds the owner too, so the tenant is set before staff is read.
    perform set_config('app.tenant_id', v_tenant::text, true);
    insert into audit_event (tenant_id, actor_staff_id, action, entity_type, entity_id)
    select tenant_id, id, 'account.password_reset', 'account', v_account
    from staff where tenant_id = v_tenant and account_id = v_account;
    perform set_config('app.tenant_id', '', true);
    return true;
end
$$;

-- Counts a wrong current password, or sets the new one after a right one and ends every session
-- of the account but the caller's, and drops its unused reset links. The caller has already checked the password and says the result
-- in p_password_ok. A locked account fails and is neither counted nor extended. Wrong passwords
-- count toward the same five-try lock as sign-in.
create function identity_change_password(
    p_account_id uuid,
    p_checked_hash text,
    p_password_ok boolean,
    p_new_hash text,
    p_keep_token_hash bytea
)
returns boolean
language plpgsql
security definer
set search_path = pg_catalog, public, pg_temp
as $$
declare
    v_account account;
    v_failures integer;
begin
    select * into v_account from account where id = p_account_id for update;
    if not found or coalesce(v_account.locked_until > now(), false) then
        return false;
    end if;

    -- A password checked against a hash that a reset or another change has since replaced counts
    -- as a wrong one.
    if not p_password_ok or v_account.password_hash is distinct from p_checked_hash then
        -- Here locked_until, when set, is already past: a live lock returned above.
        v_failures := case when v_account.locked_until is null then v_account.failed_sign_ins else 0 end + 1;
        update account
        set failed_sign_ins = v_failures,
            locked_until = case when v_failures >= 5 then now() + interval '15 minutes' end
        where id = v_account.id;
        return false;
    end if;

    update account
    set password_hash = p_new_hash, failed_sign_ins = 0, locked_until = null
    where id = v_account.id;
    delete from credential where account_id = v_account.id and token_hash <> p_keep_token_hash;
    -- A link asked for before the change must not undo it.
    delete from reset_token where account_id = v_account.id and used_at is null;

    perform set_config('app.tenant_id', v_account.tenant_id::text, true);
    insert into audit_event (tenant_id, actor_staff_id, action, entity_type, entity_id)
    select tenant_id, id, 'account.password_change', 'account', v_account.id
    from staff where tenant_id = v_account.tenant_id and account_id = v_account.id;
    perform set_config('app.tenant_id', '', true);
    return true;
end
$$;

revoke all on function identity_request_reset(text, bytea) from public;
revoke all on function identity_check_reset_token(bytea) from public;
revoke all on function identity_reset_password(bytea, text) from public;
revoke all on function identity_change_password(uuid, text, boolean, text, bytea) from public;
grant execute on function identity_request_reset(text, bytea) to lumio_app;
grant execute on function identity_check_reset_token(bytea) to lumio_app;
grant execute on function identity_reset_password(bytea, text) to lumio_app;
grant execute on function identity_change_password(uuid, text, boolean, text, bytea) to lumio_app;
