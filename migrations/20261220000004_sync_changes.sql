-- The change log that a till pulls (docs/contract/sync.md, "pullChanges") and the lookup of a
-- device by its access token.

-- The last version handed out to a tenant. A reference write takes the next version here, in its own
-- transaction, and the row stays locked until that transaction commits. Writes of one tenant
-- therefore commit in the order of their versions, so the committed versions are always a prefix
-- 1..v and a till that has pulled up to a version never misses a later commit. Never use
-- updated_at as a cursor: it is the start of the transaction, which commits in any order.
create table tenant_change_seq (
    tenant_id uuid not null,
    v bigint not null default 0,
    -- The highest version whose tombstone the purge may have removed. A till whose cursor is below
    -- it may have missed a delete and downloads everything again.
    purged_through bigint not null default 0,
    constraint tenant_change_seq_pkey primary key (tenant_id),
    constraint tenant_change_seq_tenant_id_fkey foreign key (tenant_id)
        references tenant (id) on delete restrict,
    constraint tenant_change_seq_v_check check (v >= 0),
    constraint tenant_change_seq_purged_through_check check (purged_through >= 0)
);

alter table tenant_change_seq enable row level security;
alter table tenant_change_seq force row level security;

create policy tenant_isolation on tenant_change_seq
    using (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid)
    with check (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid);

grant select, insert (tenant_id, v), update (v) on tenant_change_seq to lumio_app;

-- One row per record and scope: the version of its latest change. The row is replaced by the next
-- change of the record, so the table holds the latest state of each record and not its history.
create table sync_change (
    tenant_id uuid not null,
    entity text not null,
    record_id uuid not null,
    -- The outlet whose devices get the change, or the nil UUID for every device of the tenant, as
    -- for a role. It has no key to outlet because the nil UUID is no outlet.
    scope_outlet_id uuid not null,
    -- What the writer saw. A tombstone is a 'delete' row. The pull works out the action again from
    -- the current record, because one record can have rows in several scopes.
    action text not null,
    version bigint not null,
    changed_at timestamptz not null default now(),
    constraint sync_change_pkey primary key (tenant_id, entity, record_id, scope_outlet_id),
    constraint sync_change_tenant_id_version_key unique (tenant_id, version),
    constraint sync_change_tenant_id_fkey foreign key (tenant_id)
        references tenant (id) on delete restrict,
    constraint sync_change_entity_check check (entity in ('outlet', 'role', 'staff_profile')),
    constraint sync_change_action_check check (action in ('upsert', 'delete')),
    constraint sync_change_version_check check (version >= 1)
);

-- The pull reads the rows of one outlet and of the nil scope after a version, in version order.
create index sync_change_tenant_id_scope_outlet_id_version_idx
    on sync_change (tenant_id, scope_outlet_id, version);

alter table sync_change enable row level security;
alter table sync_change force row level security;

create policy tenant_isolation on sync_change
    using (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid)
    with check (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid);
create policy platform_read on sync_change for select to lumio_owner using (true);

-- A change replaces the row of its record, so it may update the action, the version and the time.
-- Nothing deletes a row through the app role.
grant select, insert (tenant_id, entity, record_id, scope_outlet_id, action, version)
    on sync_change to lumio_app;
grant update (action, version, changed_at) on sync_change to lumio_app;

-- The device that a live access token belongs to, and its state, before any tenant is known. No row
-- for a token that is unknown or expired, and none when the device has left the epoch of the token,
-- which a new enrolment does and which also deletes the old tokens. A revoked device is returned
-- with revoked_at, so the route decides what it may still do. The row is read under the tenant of
-- the token: FORCE row-level security binds this function too.
create function identity_find_device_session(p_access_hash bytea)
returns table (
    tenant_id uuid,
    device_id uuid,
    outlet_id uuid,
    epoch uuid,
    revoked_at timestamptz,
    drained_at timestamptz
)
language plpgsql
security definer
set search_path = pg_catalog, public, pg_temp
as $$
declare
    v_tenant uuid;
    v_device uuid;
    v_epoch uuid;
begin
    select c.tenant_id, c.device_id, c.device_epoch into v_tenant, v_device, v_epoch
    from credential c
    where c.token_hash = p_access_hash and c.kind = 'device_access' and c.expires_at > now();
    if not found then
        return;
    end if;
    perform set_config('app.tenant_id', v_tenant::text, true);
    return query select d.tenant_id, d.id, d.outlet_id, d.epoch, d.revoked_at, d.drained_at
        from device d
        where d.tenant_id = v_tenant and d.id = v_device and d.epoch = v_epoch;
    perform set_config('app.tenant_id', '', true);
end
$$;

revoke all on function identity_find_device_session(bytea) from public;
grant execute on function identity_find_device_session(bytea) to lumio_app;

-- A tombstone goes 30 days after its change, longer than the 7 days a device may sell offline. The
-- candidates of all tenants are found through platform_read, at most p_batch of them in all, and
-- each tenant's are removed under that tenant's own policy, as in identity_purge_invitation. The
-- counter row is locked first, the order a writer locks in (the counter, then the change row), so
-- the purge and a writer cannot deadlock. The predicate is checked again after the lock, because a
-- writer may have replaced a tombstone since it was picked. A till whose cursor is below
-- purged_through downloads everything again, so no delete is missed.
create function identity_purge_sync_change(p_batch integer)
returns integer
language plpgsql
security definer
set search_path = pg_catalog, public, pg_temp
as $$
declare
    v_tenant uuid;
    v_entities text[];
    v_records uuid[];
    v_scopes uuid[];
    v_max bigint;
    v_deleted integer;
    v_total integer := 0;
begin
    for v_tenant, v_entities, v_records, v_scopes in
        select e.tenant_id, array_agg(e.entity), array_agg(e.record_id), array_agg(e.scope_outlet_id)
        from (
            select c.tenant_id, c.entity, c.record_id, c.scope_outlet_id from sync_change c
            where c.action = 'delete' and c.changed_at <= now() - interval '30 days'
            limit least(greatest(coalesce(p_batch, 1), 1), 1000)
        ) e
        group by e.tenant_id
    loop
        perform set_config('app.tenant_id', v_tenant::text, true);
        perform 1 from tenant_change_seq where tenant_id = v_tenant for update;
        with gone as (
            delete from sync_change c
            using unnest(v_entities, v_records, v_scopes) as k (entity, record_id, scope_outlet_id)
            where c.tenant_id = v_tenant and c.entity = k.entity
                and c.record_id = k.record_id and c.scope_outlet_id = k.scope_outlet_id
                and c.action = 'delete' and c.changed_at <= now() - interval '30 days'
            returning c.version
        )
        select count(*), max(version) into v_deleted, v_max from gone;
        if v_deleted > 0 then
            update tenant_change_seq set purged_through = greatest(purged_through, v_max)
            where tenant_id = v_tenant;
        end if;
        v_total := v_total + v_deleted;
    end loop;
    -- Transaction-local, so a purge called inside a TenantTx would otherwise leave the rest of that
    -- transaction without a tenant, which fails closed.
    perform set_config('app.tenant_id', '', true);
    return v_total;
end
$$;

revoke all on function identity_purge_sync_change(integer) from public;
grant execute on function identity_purge_sync_change(integer) to lumio_app;
