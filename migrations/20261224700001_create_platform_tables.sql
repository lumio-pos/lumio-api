-- The staff of Lumio: their roles, sign-ins and set-up links, and the log of what they do
-- (docs/contract/platform.md). None of it belongs to a tenant, so no table here has a tenant_id or
-- row-level security. lumio_app, the role of every tenant request, gets no privilege on any of them.
-- lumio_operator, the role of the platform routes and of lumio-admin, gets the columns it writes.

create table platform_role (
    id uuid not null default uuidv7(),
    name display_name not null,
    is_owner boolean not null default false,
    -- Empty for the Owner role, which holds every permission by its flag.
    permissions text[] not null,
    -- SHA-256 of the fields of the create request, so a repeat of it can be told from a reused id.
    create_hash bytea,
    created_at timestamptz not null default now(),
    constraint platform_role_pkey primary key (id),
    constraint platform_role_name_check check (char_length(name) between 1 and 60),
    constraint platform_role_permissions_check check (array_position(permissions, null) is null),
    constraint platform_role_create_hash_check check (length(create_hash) = 32)
);

create unique index platform_role_lower_name_key on platform_role (lower(name));
create unique index platform_role_owner_key on platform_role (is_owner) where is_owner;

insert into platform_role (name, is_owner, permissions) values ('Owner', true, '{}');

-- is_owner has no grant, so no route can make a second Owner role or turn the first one off.
grant select, insert (id, name, permissions, create_hash), update (name, permissions), delete
    on platform_role to lumio_operator;

create table platform_staff (
    id uuid not null default uuidv7(),
    email text not null,
    name display_name not null,
    role_id uuid not null,
    password_hash text,
    -- The second factor. The secret itself is in no table: the API works it out from this seed and
    -- a key that only its environment holds (src/platform/key.rs).
    totp_seed bytea,
    -- The 30-second step of the last code that was accepted. A step at or before it is refused.
    totp_last_step bigint,
    failed_sign_ins integer not null default 0,
    locked_until timestamptz,
    create_hash bytea,
    created_at timestamptz not null default now(),
    constraint platform_staff_pkey primary key (id),
    constraint platform_staff_email_key unique (email),
    constraint platform_staff_role_id_fkey foreign key (role_id)
        references platform_role (id) on delete restrict,
    constraint platform_staff_email_check check (
        email = lower(email) and char_length(email) between 3 and 254
    ),
    constraint platform_staff_name_check check (char_length(name) between 1 and 100),
    -- A password alone never signs anybody in, so the two factors are set and cleared together.
    constraint platform_staff_set_up_check check (
        num_nulls(password_hash, totp_seed, totp_last_step) in (0, 3)
    ),
    constraint platform_staff_totp_seed_check check (length(totp_seed) = 32),
    constraint platform_staff_failed_sign_ins_check check (failed_sign_ins >= 0),
    constraint platform_staff_create_hash_check check (length(create_hash) = 32)
);

create index platform_staff_role_id_idx on platform_staff (role_id);

-- The email is how a person is known in the log, so nobody changes it: a new address is a new person.
grant select,
    insert (id, email, name, role_id, create_hash),
    update (name, role_id, password_hash, totp_seed, totp_last_step, failed_sign_ins, locked_until),
    delete
    on platform_staff to lumio_operator;

-- Only a hash of the cookie is kept. The three tables below go with the staff member.
create table platform_session (
    token_hash bytea not null,
    staff_id uuid not null,
    csrf_token text not null,
    idle_expires_at timestamptz not null,
    expires_at timestamptz not null,
    constraint platform_session_pkey primary key (token_hash),
    constraint platform_session_staff_id_fkey foreign key (staff_id)
        references platform_staff (id) on delete cascade,
    constraint platform_session_token_hash_check check (length(token_hash) = 32),
    constraint platform_session_csrf_token_check check (length(csrf_token) = 64),
    constraint platform_session_expiry_check check (idle_expires_at <= expires_at)
);

create index platform_session_staff_id_idx on platform_session (staff_id);

grant select, insert, update (idle_expires_at), delete on platform_session to lumio_operator;

-- A code that was used is deleted, so there is no used state to get wrong.
create table platform_recovery_code (
    staff_id uuid not null,
    code_hash bytea not null,
    constraint platform_recovery_code_pkey primary key (staff_id, code_hash),
    constraint platform_recovery_code_staff_id_fkey foreign key (staff_id)
        references platform_staff (id) on delete cascade,
    constraint platform_recovery_code_code_hash_check check (length(code_hash) = 32)
);

grant select, insert, delete on platform_recovery_code to lumio_operator;

-- One link for each person at most. A new one replaces the row, which ends the link before it.
create table platform_setup_link (
    staff_id uuid not null,
    token_hash bytea not null,
    -- The seed of the second factor that the link sets up. Every opening of the link writes a new
    -- one, so a secret that was shown before is worth nothing.
    totp_seed bytea not null,
    expires_at timestamptz not null,
    constraint platform_setup_link_pkey primary key (staff_id),
    constraint platform_setup_link_staff_id_fkey foreign key (staff_id)
        references platform_staff (id) on delete cascade,
    constraint platform_setup_link_token_hash_key unique (token_hash),
    constraint platform_setup_link_token_hash_check check (length(token_hash) = 32),
    constraint platform_setup_link_totp_seed_check check (length(totp_seed) = 32)
);

grant select, insert, update (token_hash, totp_seed, expires_at), delete
    on platform_setup_link to lumio_operator;

-- The log held payments and tenant deletions. It now holds every action of a staff member, most of
-- which name no tenant. A row written before this migration keeps its typed name and has no staff_id.
alter table platform_audit
    alter column tenant_id drop not null,
    -- The account behind the entry. No foreign key, so the row outlives the account, and `actor`
    -- keeps the name the person had.
    add column staff_id uuid,
    -- The name of the tenant at that time, which outlives the tenant as well.
    add column tenant_name display_name,
    add column details jsonb,
    drop constraint platform_audit_action_check,
    add constraint platform_audit_action_check check (action in (
        'invoice.mark_paid', 'tenant.deleted',
        'staff.sign_in', 'staff.sign_in_failed', 'staff.sign_out',
        'staff.create', 'staff.update', 'staff.delete',
        'staff.send_setup_link', 'staff.owner_link', 'staff.set_up',
        'role.create', 'role.update', 'role.delete'
    )),
    add constraint platform_audit_tenant_id_check check (
        tenant_id is not null or action not in ('invoice.mark_paid', 'tenant.deleted')
    ),
    add constraint platform_audit_tenant_name_check check (char_length(tenant_name) between 1 and 100),
    add constraint platform_audit_details_check check (jsonb_typeof(details) = 'object');

-- The list reads newest first by at and id, and the row comparison of its cursor uses it.
create index platform_audit_at_id_idx on platform_audit (at desc, id desc);

-- No update and no delete for anybody, and id and at cannot be set. The rows about a tenant are
-- written by the functions of lumio_owner.
grant select, insert (actor, action, staff_id, details) on platform_audit to lumio_operator;

-- Deletes the entries older than 3 years (owner decision of 23 December 2026), as the purge
-- functions of migrations/20261220000003_job_purge_functions.sql do. The years are counted in UTC,
-- so the answer does not follow the session time zone.
create function identity_purge_platform_audit(p_batch integer)
returns integer
language sql
security definer
set search_path = pg_catalog, public, pg_temp
as $$
    with gone as (
        delete from platform_audit
        where id in (
            select id from platform_audit
            where at < (now() at time zone 'UTC' - interval '3 years') at time zone 'UTC'
            limit least(greatest(coalesce(p_batch, 1), 1), 1000)
        )
        returning 1
    )
    select count(*)::integer from gone
$$;

revoke all on function identity_purge_platform_audit(integer) from public;
grant execute on function identity_purge_platform_audit(integer) to lumio_app;

-- The functions of the shop list and of the invoice list read every tenant.
create policy platform_read on tenant for select to lumio_owner using (true);
create policy platform_read on invoice_line for select to lumio_owner using (true);
