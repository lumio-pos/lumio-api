-- The tills of a tenant and their failed operations for the console (docs/contract/platform.md,
-- "listPlatformTills" and "Failed operations").

-- Marks the failed operations that the operation p_op solves, which the push has just applied: those
-- with its id, and those of its type for the same record. One with E-200004 stays open, because its
-- id or its sequence belongs to another operation, and so does one of an enrolment that the server
-- does not know. The tenant is the one of the transaction, by the policy of the table.
--
-- Two statements, so that each uses its index. Their conditions repeat those of the indexes.
create function identity_solve_quarantined(p_type text, p_record uuid, p_op uuid)
returns void
language plpgsql
security definer
set search_path = pg_catalog, public, pg_temp
as $$
begin
    update sync_quarantine q set solved_at = now()
    where q.op_id = p_op
        and q.solved_at is null and q.outlet_id is not null and q.code <> 'E-200004';
    if p_record is not null then
        update sync_quarantine q set solved_at = now()
        where q.record_id = p_record and q.op_type = p_type
            and q.solved_at is null and q.outlet_id is not null and q.code <> 'E-200004';
    end if;
end
$$;

revoke all on function identity_solve_quarantined(text, uuid, uuid) from public;
grant execute on function identity_solve_quarantined(text, uuid, uuid) to lumio_app;

-- The functions below read sync_quarantine, which has no platform_read, under the policy of the one
-- tenant. device and outlet have that policy, so they name the tenant as well.

-- The tills that are not removed, each with how many failed operations it has.
create function operator_tenant_tills(p_tenant uuid)
returns table (
    id uuid,
    name text,
    outlet_id uuid,
    outlet_name text,
    last_contact_at timestamptz,
    failed_operations integer
)
language plpgsql
security definer
set search_path = pg_catalog, public, pg_temp
as $$
begin
    perform set_config('app.tenant_id', p_tenant::text, true);
    return query
    select d.id, d.name::text, d.outlet_id, o.name::text, d.last_contact_at,
        coalesce(f.open, 0)::integer
    from device d
    join outlet o on o.tenant_id = d.tenant_id and o.id = d.outlet_id
    left join (
        select q.device_id, count(*) as open from sync_quarantine q
        where q.tenant_id = p_tenant and q.solved_at is null
        group by q.device_id
    ) f on f.device_id = d.id
    where d.tenant_id = p_tenant and d.revoked_at is null;
    perform set_config('app.tenant_id', '', true);
end
$$;

-- One page of the failed operations of a till, newest first, after the place that p_at and p_id
-- name. It returns nothing of the operation, not even its type.
create function operator_till_failed_operations(
    p_tenant uuid, p_device uuid, p_at timestamptz, p_id uuid, p_limit bigint
)
returns table (
    id uuid,
    device_id uuid,
    device_name text,
    outlet_id uuid,
    outlet_name text,
    failed_at timestamptz,
    code text
)
language plpgsql
security definer
set search_path = pg_catalog, public, pg_temp
as $$
begin
    perform set_config('app.tenant_id', p_tenant::text, true);
    return query
    select q.id, q.device_id, d.name::text, q.outlet_id, o.name::text, q.received_at, q.code
    from sync_quarantine q
    join device d on d.tenant_id = q.tenant_id and d.id = q.device_id
    left join outlet o on o.tenant_id = q.tenant_id and o.id = q.outlet_id
    where q.tenant_id = p_tenant and q.device_id = p_device and q.solved_at is null
        and (p_at is null or (q.received_at, q.id) < (p_at, p_id))
    order by q.received_at desc, q.id desc
    limit p_limit;
    perform set_config('app.tenant_id', '', true);
end
$$;

revoke all on function operator_tenant_tills(uuid) from public;
revoke all on function operator_till_failed_operations(uuid, uuid, timestamptz, uuid, bigint)
    from public;
grant execute on function operator_tenant_tills(uuid) to lumio_operator;
grant execute on function operator_till_failed_operations(uuid, uuid, timestamptz, uuid, bigint)
    to lumio_operator;
