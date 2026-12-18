-- Sign-up runs before any tenant exists, so these three tables sit outside row-level security. They
-- have no grant to lumio_app: the app role reaches them only through the identity_* functions below.

create table account (
    id uuid not null default uuidv7(),
    tenant_id uuid not null,
    email text not null,
    password_hash text not null,
    failed_sign_ins integer not null default 0,
    locked_until timestamptz,
    created_at timestamptz not null default now(),
    updated_at timestamptz not null default now(),
    constraint account_pkey primary key (id),
    constraint account_email_key unique (email),
    -- The target of the foreign key from staff, so a staff profile can only link an account of its
    -- own tenant.
    constraint account_tenant_id_id_key unique (tenant_id, id),
    -- One account holds one tenant in release 1.
    constraint account_tenant_id_fkey foreign key (tenant_id)
        references tenant (id) on delete restrict,
    constraint account_email_check check (email = lower(email) and char_length(email) between 3 and 254),
    constraint account_failed_sign_ins_check check (failed_sign_ins >= 0)
);

create trigger account_set_updated_at
    before update on account
    for each row
    when (old *<> new)
    execute function set_updated_at();

-- Only a hash of the code is kept, and no password hash exists before the code is proven.
create table pending_registration (
    email text not null,
    code_hash bytea not null,
    expires_at timestamptz not null,
    created_at timestamptz not null default now(),
    constraint pending_registration_pkey primary key (email),
    constraint pending_registration_code_hash_check check (length(code_hash) = 32)
);

-- Kept apart from pending_registration, so a new code or a deleted pending row does not reset it.
create table registration_failure (
    email text not null,
    wrong_code_count integer not null,
    window_started_at timestamptz not null,
    constraint registration_failure_pkey primary key (email),
    constraint registration_failure_wrong_code_count_check check (wrong_code_count >= 0)
);

create table role (
    tenant_id uuid not null,
    id uuid not null default uuidv7(),
    name display_name not null,
    is_owner boolean not null,
    permissions text[] not null,
    version integer not null default 1,
    created_at timestamptz not null default now(),
    updated_at timestamptz not null default now(),
    constraint role_pkey primary key (tenant_id, id),
    constraint role_tenant_id_fkey foreign key (tenant_id)
        references tenant (id) on delete restrict,
    constraint role_name_check check (char_length(name) between 1 and 60),
    constraint role_permissions_check check (array_position(permissions, null) is null),
    constraint role_version_check check (version >= 1)
);

create unique index role_tenant_id_lower_name_key on role (tenant_id, lower(name));
create unique index role_tenant_id_owner_key on role (tenant_id) where is_owner;

create trigger role_set_updated_at
    before update on role
    for each row
    when (old *<> new)
    execute function set_updated_at();

alter table role enable row level security;
alter table role force row level security;

create policy tenant_isolation on role
    using (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid)
    with check (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid);

-- Roles are written by the sign-up function and later by role routes that do not exist yet.
grant select on role to lumio_app;

create table staff (
    tenant_id uuid not null,
    id uuid not null default uuidv7(),
    name display_name not null,
    role_id uuid not null,
    has_all_outlets boolean not null,
    account_id uuid,
    created_at timestamptz not null default now(),
    updated_at timestamptz not null default now(),
    constraint staff_pkey primary key (tenant_id, id),
    constraint staff_tenant_id_account_id_key unique (tenant_id, account_id),
    constraint staff_tenant_id_fkey foreign key (tenant_id)
        references tenant (id) on delete restrict,
    constraint staff_tenant_id_role_id_fkey foreign key (tenant_id, role_id)
        references role (tenant_id, id) on delete restrict,
    constraint staff_tenant_id_account_id_fkey foreign key (tenant_id, account_id)
        references account (tenant_id, id) on delete restrict,
    constraint staff_name_check check (char_length(name) between 1 and 100)
);

create index staff_tenant_id_role_id_idx on staff (tenant_id, role_id);

create trigger staff_set_updated_at
    before update on staff
    for each row
    when (old *<> new)
    execute function set_updated_at();

alter table staff enable row level security;
alter table staff force row level security;

create policy tenant_isolation on staff
    using (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid)
    with check (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid);

grant select on staff to lumio_app;

-- Written, never edited or deleted: the app role gets no update or delete, and cannot set id or at.
create table audit_event (
    tenant_id uuid not null,
    id uuid not null default uuidv7(),
    at timestamptz not null default now(),
    actor_staff_id uuid,
    actor_device_id uuid,
    action text not null,
    entity_type text not null,
    entity_id uuid not null,
    before jsonb,
    after jsonb,
    constraint audit_event_pkey primary key (tenant_id, id),
    constraint audit_event_tenant_id_fkey foreign key (tenant_id)
        references tenant (id) on delete restrict,
    constraint audit_event_tenant_id_actor_staff_id_fkey foreign key (tenant_id, actor_staff_id)
        references staff (tenant_id, id) on delete restrict,
    constraint audit_event_tenant_id_actor_device_id_fkey foreign key (tenant_id, actor_device_id)
        references device (tenant_id, id) on delete restrict,
    constraint audit_event_actor_check check (num_nonnulls(actor_staff_id, actor_device_id) >= 1),
    constraint audit_event_action_check check (char_length(action) between 1 and 100),
    constraint audit_event_entity_type_check check (char_length(entity_type) between 1 and 100)
);

alter table audit_event enable row level security;
alter table audit_event force row level security;

create policy tenant_isolation on audit_event
    using (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid)
    with check (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid);

grant select, insert (tenant_id, actor_staff_id, actor_device_id, action, entity_type, entity_id, before, after)
    on audit_event to lumio_app;

-- The three functions below are the whole of what an unauthenticated caller can do. They run as
-- lumio_owner with a fixed search_path. They return a status and never raise on a wrong code, because
-- an exception would roll back the count of wrong attempts.

-- The one way a code is hashed. Invoker rights and no grant: only the definer functions call it.
create function identity_code_hash(p_email text, p_code text)
returns bytea
language sql
immutable
parallel safe
as $$ select sha256(convert_to(p_email || ':' || p_code, 'UTF8')) $$;

-- Stores a hash of the code, or tells the caller to send the account-exists notice, or drops the
-- start. A known email is stored too, so the two answers cost the same writes. Its pending row is
-- never usable: identity_confirm_registration refuses an email that has an account.
create function identity_start_registration(p_email text, p_code text)
returns text
language plpgsql
security definer
set search_path = pg_catalog, public, pg_temp
as $$
declare
    v_has_account boolean;
begin
    -- 100 wrong codes in 24 hours: nothing is stored and the answer is the same.
    if exists (
        select from registration_failure
        where email = p_email and wrong_code_count >= 100
          and window_started_at > now() - interval '24 hours'
    ) then
        return 'dropped';
    end if;

    insert into pending_registration (email, code_hash, expires_at)
    values (p_email, identity_code_hash(p_email, p_code), now() + interval '10 minutes')
    on conflict (email) do update
        set code_hash = excluded.code_hash,
            expires_at = excluded.expires_at,
            created_at = now();

    -- Read after the upsert, which waits on the row a running confirm holds, so a confirm that just
    -- created the account is seen.
    v_has_account := exists (select from account where email = p_email);
    return case when v_has_account then 'account_exists' else 'code_stored' end;
end
$$;

-- Checks a code and counts a wrong one, without consuming the code. The caller hashes the password
-- only after this says it is right. The row lock makes counting safe against a concurrent confirm.
create function identity_check_registration_code(p_email text, p_code text)
returns boolean
language plpgsql
security definer
set search_path = pg_catalog, public, pg_temp
as $$
declare
    v_pending pending_registration;
    v_wrong_codes integer;
begin
    select * into v_pending from pending_registration where email = p_email for update;
    if not found then
        return false;
    end if;
    if v_pending.expires_at <= now() then
        delete from pending_registration where email = p_email;
        return false;
    end if;
    -- Both sides are hashes of different inputs, so a timing difference says nothing about the code.
    if v_pending.code_hash = identity_code_hash(p_email, p_code) then
        return true;
    end if;

    insert into registration_failure as f (email, wrong_code_count, window_started_at)
    values (p_email, 1, now())
    on conflict (email) do update
        set wrong_code_count = case
                when f.window_started_at <= now() - interval '24 hours' then 1
                else f.wrong_code_count + 1
            end,
            window_started_at = case
                when f.window_started_at <= now() - interval '24 hours' then now()
                else f.window_started_at
            end
    returning wrong_code_count into v_wrong_codes;
    -- The count survives a new code, so after the fifth wrong code in all, each code gets one try.
    if v_wrong_codes >= 5 then
        delete from pending_registration where email = p_email;
    end if;
    return false;
end
$$;

-- Creates the tenant, its three roles, the owner profile, the account and one audit event, and
-- consumes the code. FORCE row-level security binds the owner too, so the tenant is set first.
create function identity_confirm_registration(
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

revoke all on function identity_code_hash(text, text) from public;
revoke all on function identity_start_registration(text, text) from public;
revoke all on function identity_check_registration_code(text, text) from public;
revoke all on function identity_confirm_registration(text, text, text, text, text[], text[], text[])
    from public;
grant execute on function identity_start_registration(text, text) to lumio_app;
grant execute on function identity_check_registration_code(text, text) to lumio_app;
grant execute on function identity_confirm_registration(text, text, text, text, text[], text[], text[])
    to lumio_app;
