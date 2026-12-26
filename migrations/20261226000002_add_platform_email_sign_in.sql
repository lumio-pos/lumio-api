-- The sign-in of Lumio staff with a code by email and then the authenticator app
-- (docs/contract/platform.md, "Email code"). As with the other tables of Lumio staff, lumio_app gets
-- no privilege on them.

-- A set-up needs no password any more. A password without the authenticator app stays impossible,
-- because the release before this one reads both together.
alter table platform_staff
    drop constraint platform_staff_set_up_check,
    add constraint platform_staff_set_up_check check (
        num_nulls(totp_seed, totp_last_step) in (0, 2)
        and (password_hash is null or totp_seed is not null)
    );

-- A code that was used stays for 24 hours, because the rows are the count of the emails.
create table platform_email_code (
    id uuid not null default uuidv7(),
    staff_id uuid not null,
    -- A hash under the key of the server (src/platform/key.rs).
    code_hash bytea not null,
    created_at timestamptz not null default now(),
    expires_at timestamptz not null,
    ended_at timestamptz,
    -- The provider refused the email or was not reached. Such a row does not count as an email.
    is_unsent boolean not null default false,
    constraint platform_email_code_pkey primary key (id),
    constraint platform_email_code_staff_id_fkey foreign key (staff_id)
        references platform_staff (id) on delete cascade,
    constraint platform_email_code_code_hash_check check (length(code_hash) = 32),
    constraint platform_email_code_expiry_check check (expires_at > created_at),
    constraint platform_email_code_unsent_check check (not is_unsent or ended_at is not null)
);

create index platform_email_code_staff_id_idx on platform_email_code (staff_id, created_at);

grant select, insert (staff_id, code_hash, expires_at), update (ended_at, is_unsent), delete
    on platform_email_code to lumio_operator;

-- A sign-in that has its first step and waits for the second one. Only a hash of the cookie is kept.
create table platform_pending_sign_in (
    token_hash bytea not null,
    staff_id uuid not null,
    first_step text not null,
    expires_at timestamptz not null,
    constraint platform_pending_sign_in_pkey primary key (token_hash),
    constraint platform_pending_sign_in_staff_id_fkey foreign key (staff_id)
        references platform_staff (id) on delete cascade,
    constraint platform_pending_sign_in_token_hash_check check (length(token_hash) = 32),
    constraint platform_pending_sign_in_first_step_check check (first_step in ('email'))
);

create index platform_pending_sign_in_staff_id_idx on platform_pending_sign_in (staff_id);

grant select, insert, delete on platform_pending_sign_in to lumio_operator;

-- A new set-up link ends every access. The database does it for these tables, because after a
-- rollback the older release makes links too and does not know them. An opening of the link writes
-- only the seed, so it ends nothing.
create function end_platform_sign_ins() returns trigger
language plpgsql
set search_path = pg_catalog, public, pg_temp
as $$
begin
    delete from platform_email_code where staff_id = new.staff_id;
    delete from platform_pending_sign_in where staff_id = new.staff_id;
    return null;
end
$$;

revoke all on function end_platform_sign_ins() from public;

create trigger platform_setup_link_end_sign_ins
    after insert or update of token_hash on platform_setup_link
    for each row execute function end_platform_sign_ins();

-- As the purge functions of migrations/20261220000003_job_purge_functions.sql.
create function identity_purge_platform_email_code(p_batch integer)
returns integer
language sql
security definer
set search_path = pg_catalog, public, pg_temp
as $$
    with gone as (
        delete from platform_email_code
        where id in (
            select id from platform_email_code
            where created_at <= now() - interval '24 hours'
            limit least(greatest(coalesce(p_batch, 1), 1), 1000)
        )
        returning 1
    )
    select count(*)::integer from gone
$$;

create function identity_purge_platform_pending_sign_in(p_batch integer)
returns integer
language sql
security definer
set search_path = pg_catalog, public, pg_temp
as $$
    with gone as (
        delete from platform_pending_sign_in
        where token_hash in (
            select token_hash from platform_pending_sign_in
            where expires_at <= now()
            limit least(greatest(coalesce(p_batch, 1), 1), 1000)
        )
        returning 1
    )
    select count(*)::integer from gone
$$;

revoke all on function identity_purge_platform_email_code(integer) from public;
revoke all on function identity_purge_platform_pending_sign_in(integer) from public;
grant execute on function identity_purge_platform_email_code(integer) to lumio_app;
grant execute on function identity_purge_platform_pending_sign_in(integer) to lumio_app;
