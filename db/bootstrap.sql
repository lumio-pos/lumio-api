-- Run once per database by a superuser, as README.md describes. Passwords are set with \password,
-- so none is stored here. Roles belong to the cluster, so a second database reuses them.

do $$
begin
    if not exists (select from pg_roles where rolname = 'lumio_owner') then
        create role lumio_owner login nosuperuser nocreatedb nocreaterole noreplication nobypassrls;
    end if;
    if not exists (select from pg_roles where rolname = 'lumio_app') then
        create role lumio_app login nosuperuser nocreatedb nocreaterole noreplication nobypassrls;
    end if;
    -- The role of Lumio staff, for the lumio-admin command and, once the API serves them, the
    -- platform routes. It owns nothing: the migrations grant it the operator functions and the
    -- platform tables, and no table of a tenant.
    if not exists (select from pg_roles where rolname = 'lumio_operator') then
        create role lumio_operator login nosuperuser nocreatedb nocreaterole noreplication nobypassrls;
    end if;
end
$$;

-- The database name differs between machines, so these grants are built from current_database().
do $$
begin
    execute format('revoke all on database %I from public', current_database());
    execute format('grant connect on database %I to lumio_owner, lumio_app, lumio_operator', current_database());
end
$$;

grant create on schema public to lumio_owner;

-- A function the owner creates later, above all a SECURITY DEFINER one, must be granted on purpose.
alter default privileges for role lumio_owner revoke execute on functions from public;

-- Large objects have no row-level security, and lumio_app would own the ones it creates, so they
-- would carry data between tenants.
revoke execute on function lo_creat(integer), lo_create(oid), lo_from_bytea(oid, bytea) from public;
