-- The tenants for the console (docs/contract/platform.md, "listPlatformTenants" and
-- "getPlatformTenant"). Each function returns fixed columns and no sales figure, so a bug in a
-- platform route reaches these columns and nothing else of a tenant.

-- A null argument is no filter, and p_pattern is a like pattern for any letter case. It matches a
-- tenant by its name or by the number of one of its invoices. The columns with the prefix are the
-- row of the subscription, from which the API works out the state of the tenant.
--
-- The pattern is lowered once. ilike lowers it again for each name and each number, so a long text
-- would hold the one connection of the console until the statement times out.
create function operator_tenants(p_tenant uuid, p_pattern text)
returns table (
    name text,
    created_at timestamptz,
    subscription_tenant_id uuid,
    subscription_trial_ends_at timestamptz,
    subscription_current_period_start timestamptz,
    subscription_current_period_end timestamptz,
    subscription_billing_interval text,
    subscription_created_at timestamptz,
    subscription_updated_at timestamptz
)
language sql
stable
security definer
set search_path = pg_catalog, public, pg_temp
as $$
    select t.name, t.created_at, s.tenant_id, s.trial_ends_at, s.current_period_start,
        s.current_period_end, s.billing_interval, s.created_at, s.updated_at
    from tenant t
    join subscription s on s.tenant_id = t.id
    where (p_tenant is null or t.id = p_tenant)
        and (
            p_pattern is null
            or lower(t.name) like (select lower(p_pattern))
            or t.id in (
                select i.tenant_id from invoice i
                where lower(i.number) like (select lower(p_pattern))
            )
        )
$$;

create function operator_tenant_outlets(p_tenant uuid)
returns table (id uuid, name text, is_active boolean)
language sql
stable
security definer
set search_path = pg_catalog, public, pg_temp
as $$
    select o.id, o.name, o.archived_at is null from outlet o where o.tenant_id = p_tenant
$$;

-- The people to contact: the active Owner profiles that can sign in. staff and role have no
-- platform_read, so they are read under the policy of this one tenant.
create function operator_tenant_owners(p_tenant uuid)
returns table (name text, email text)
language plpgsql
security definer
set search_path = pg_catalog, public, pg_temp
as $$
begin
    perform set_config('app.tenant_id', p_tenant::text, true);
    return query
    select s.name::text, a.email
    from staff s
    join role r on r.tenant_id = s.tenant_id and r.id = s.role_id
    join account a on a.tenant_id = s.tenant_id and a.id = s.account_id
    where s.tenant_id = p_tenant and r.is_owner and s.deactivated_at is null;
    perform set_config('app.tenant_id', '', true);
end
$$;

revoke all on function operator_tenants(uuid, text) from public;
revoke all on function operator_tenant_outlets(uuid) from public;
revoke all on function operator_tenant_owners(uuid) from public;
grant execute on function operator_tenants(uuid, text) to lumio_operator;
grant execute on function operator_tenant_outlets(uuid) to lumio_operator;
grant execute on function operator_tenant_owners(uuid) to lumio_operator;
