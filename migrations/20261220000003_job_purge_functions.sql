-- What the periodic purge jobs delete (src/jobs/purge.rs). Each function deletes at most p_batch
-- rows and returns how many it deleted, so a job repeats it until a batch is short and no
-- statement runs long. The batch is bounded to 1 to 1000 here, whatever the caller passes. They use
-- the database clock, the one the live checks use, so no caller can move what counts as expired.
--
-- A purge never touches a row a live check still reads: a credential goes at its own expires_at,
-- so a rotated refresh row stays for the reuse check, and a registration failure goes only when
-- its 24-hour window has ended, so an address inside its window keeps its count.

create function identity_purge_credential(p_batch integer)
returns integer
language sql
security definer
set search_path = pg_catalog, public, pg_temp
as $$
    with gone as (
        delete from credential
        where id in (
            select id from credential where expires_at <= now()
            limit least(greatest(coalesce(p_batch, 1), 1), 1000)
        )
        returning 1
    )
    select count(*)::integer from gone
$$;

create function identity_purge_pending_registration(p_batch integer)
returns integer
language sql
security definer
set search_path = pg_catalog, public, pg_temp
as $$
    with gone as (
        delete from pending_registration
        where email in (
            select email from pending_registration where expires_at <= now()
            limit least(greatest(coalesce(p_batch, 1), 1), 1000)
        )
        returning 1
    )
    select count(*)::integer from gone
$$;

create function identity_purge_registration_failure(p_batch integer)
returns integer
language sql
security definer
set search_path = pg_catalog, public, pg_temp
as $$
    with gone as (
        delete from registration_failure
        where email in (
            select email from registration_failure
            where window_started_at <= now() - interval '24 hours'
            limit least(greatest(coalesce(p_batch, 1), 1), 1000)
        )
        returning 1
    )
    select count(*)::integer from gone
$$;

-- The two tenant tables below have no delete grant for lumio_app and are forced to row-level
-- security. These two functions find the expired rows through platform_read, which sees every
-- tenant, and then delete each tenant's rows under that tenant's own tenant_isolation policy, so no
-- policy and no grant is added. The tenant setting is cleared before the function returns.

-- An invitation that was never accepted goes 30 days after it expired, so the back office still
-- lists a recently expired or cancelled one. An accepted invitation stays.
create function identity_purge_invitation(p_batch integer)
returns integer
language plpgsql
security definer
set search_path = pg_catalog, public, pg_temp
as $$
declare
    v_tenant uuid;
    v_ids uuid[];
    v_deleted integer;
    v_total integer := 0;
begin
    for v_tenant, v_ids in
        select e.tenant_id, array_agg(e.id)
        from (
            select i.tenant_id, i.id from invitation i
            where i.accepted_at is null and i.expires_at <= now() - interval '30 days'
            limit least(greatest(coalesce(p_batch, 1), 1), 1000)
        ) e
        group by e.tenant_id
    loop
        perform set_config('app.tenant_id', v_tenant::text, true);
        delete from invitation i where i.tenant_id = v_tenant and i.id = any (v_ids);
        get diagnostics v_deleted = row_count;
        v_total := v_total + v_deleted;
    end loop;
    -- Transaction-local, so a purge called inside a TenantTx would otherwise leave the rest of that
    -- transaction without a tenant, which fails closed.
    perform set_config('app.tenant_id', '', true);
    return v_total;
end
$$;

-- Every code expires 10 minutes after it is made, whether it was used, ended, ran out of attempts or
-- was never used, so one day after that all of them are dead.
create function identity_purge_enrolment_code(p_batch integer)
returns integer
language plpgsql
security definer
set search_path = pg_catalog, public, pg_temp
as $$
declare
    v_tenant uuid;
    v_ids uuid[];
    v_deleted integer;
    v_total integer := 0;
begin
    for v_tenant, v_ids in
        select e.tenant_id, array_agg(e.id)
        from (
            select c.tenant_id, c.id from device_enrolment_code c
            where c.expires_at <= now() - interval '1 day'
            limit least(greatest(coalesce(p_batch, 1), 1), 1000)
        ) e
        group by e.tenant_id
    loop
        perform set_config('app.tenant_id', v_tenant::text, true);
        delete from device_enrolment_code c where c.tenant_id = v_tenant and c.id = any (v_ids);
        get diagnostics v_deleted = row_count;
        v_total := v_total + v_deleted;
    end loop;
    -- Transaction-local, so a purge called inside a TenantTx would otherwise leave the rest of that
    -- transaction without a tenant, which fails closed.
    perform set_config('app.tenant_id', '', true);
    return v_total;
end
$$;

revoke all on function identity_purge_credential(integer) from public;
revoke all on function identity_purge_pending_registration(integer) from public;
revoke all on function identity_purge_registration_failure(integer) from public;
revoke all on function identity_purge_invitation(integer) from public;
revoke all on function identity_purge_enrolment_code(integer) from public;
grant execute on function identity_purge_credential(integer) to lumio_app;
grant execute on function identity_purge_pending_registration(integer) to lumio_app;
grant execute on function identity_purge_registration_failure(integer) to lumio_app;
grant execute on function identity_purge_invitation(integer) to lumio_app;
grant execute on function identity_purge_enrolment_code(integer) to lumio_app;
