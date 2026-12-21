-- Push alerts of the owner app (docs/contract/reports-owner-app.md, "registerPushToken"). The app
-- registers one FCM token per sign-in session. An event (a shift closed on a device, an item that
-- fell to its threshold, a device that went silent) writes one outbox row per recipient token in
-- the transaction of the event, so a rolled-back event sends nothing. A background job sends the
-- rows after the commit (src/jobs/push.rs).

-- The token family of an app access token, so a request can say which sign-in session it is. The
-- columns of the function change, so it is dropped and made again.
drop function identity_find_app_session(bytea);

create function identity_find_app_session(p_token_hash bytea)
returns table (
    account_id uuid,
    tenant_id uuid,
    email text,
    csrf_token text,
    idle_expires_at text,
    expires_at text,
    family_id uuid
)
language sql
security definer
set search_path = pg_catalog, public, pg_temp
as $$
    select c.account_id, c.tenant_id, a.email, null::text,
           identity_utc_text(c.expires_at), identity_utc_text(c.expires_at), c.family_id
    from credential c
    join account a on a.tenant_id = c.tenant_id and a.id = c.account_id
    where c.token_hash = p_token_hash and c.kind = 'app_access' and c.expires_at > now()
$$;

revoke all on function identity_find_app_session(bytea) from public;
grant execute on function identity_find_app_session(bytea) to lumio_app;

-- The FCM token of one sign-in session. family_id is the token family of the session. It names no
-- credential row: those rows belong to the identity functions and go with the session, and the
-- purge below drops a token whose family has ended. A token of a staff profile goes with it.
create table push_token (
    tenant_id uuid not null,
    id uuid not null default uuidv7(),
    family_id uuid not null,
    staff_id uuid not null,
    -- Opaque: an FCM registration token or an installation id, whichever the app sends.
    token text not null,
    registered_at timestamptz not null default now(),
    constraint push_token_pkey primary key (tenant_id, id),
    constraint push_token_tenant_id_family_id_key unique (tenant_id, family_id),
    constraint push_token_tenant_id_fkey foreign key (tenant_id)
        references tenant (id) on delete restrict,
    constraint push_token_tenant_id_staff_id_fkey foreign key (tenant_id, staff_id)
        references staff (tenant_id, id) on delete cascade,
    constraint push_token_token_check check (char_length(token) between 1 and 4096)
);

-- A phone that signs in again moves its token, which finds the old row by the token.
create index push_token_tenant_id_token_idx on push_token (tenant_id, token);
-- The foreign key to staff.
create index push_token_tenant_id_staff_id_idx on push_token (tenant_id, staff_id);

alter table push_token enable row level security;
alter table push_token force row level security;

create policy tenant_isolation on push_token
    using (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid)
    with check (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid);
-- The job functions below find the work of every tenant, then write under the policy above.
create policy platform_read on push_token for select to lumio_owner using (true);

grant select, insert (tenant_id, family_id, staff_id, token), delete on push_token to lumio_app;
grant update (staff_id, token, registered_at) on push_token to lumio_app;

-- One alert for one token. There is no unique key: two events that raise the same alert in one
-- minute would make their transactions wait on each other. The sender merges the rows of a token
-- and a type at send time, so they give one push.
create table push_outbox (
    tenant_id uuid not null,
    id uuid not null default uuidv7(),
    push_token_id uuid not null,
    alert_type text not null,
    created_at timestamptz not null default now(),
    attempts smallint not null default 0,
    next_attempt_at timestamptz not null default now(),
    constraint push_outbox_pkey primary key (tenant_id, id),
    constraint push_outbox_tenant_id_push_token_id_fkey foreign key (tenant_id, push_token_id)
        references push_token (tenant_id, id) on delete cascade,
    constraint push_outbox_alert_type_check
        check (alert_type in ('shift_closed', 'low_stock', 'device_silent')),
    constraint push_outbox_attempts_check check (attempts >= 0)
);

-- The foreign key, and the grouping of the sender.
create index push_outbox_tenant_id_push_token_id_alert_type_idx
    on push_outbox (tenant_id, push_token_id, alert_type);

alter table push_outbox enable row level security;
alter table push_outbox force row level security;

create policy tenant_isolation on push_outbox
    using (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid)
    with check (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid);
create policy platform_read on push_outbox for select to lumio_owner using (true);

-- The app never writes the times of a row: the defaults do, and the sender moves the retry.
grant select, insert (tenant_id, push_token_id, alert_type), delete on push_outbox to lumio_app;
grant update (attempts, next_attempt_at) on push_outbox to lumio_app;

-- When the silent-device alert of a device was raised, so a device that stays silent alerts once.
-- A new contact makes last_contact_at later than this, which arms the alert again.
alter table device add column silent_alerted_at timestamptz;
grant update (silent_alerted_at) on device to lumio_app;
-- identity_silent_devices finds the devices of every tenant.
create policy platform_read on device for select to lumio_owner using (true);

-- The tokens whose family has ended, deleted with their outbox rows by the cascade, and then the
-- outbox rows that are 24 hours old. A family ends by sign-out, by the reuse of a refresh token,
-- by a password change or reset, by the deactivation of the staff profile, or by its expiry, and
-- the credential rows of all five are gone or past their expiry. A family is live while it has a
-- refresh token that was not swapped and has not expired. Found through platform_read and deleted
-- under the policy of each tenant, as in identity_purge_invitation. At most p_batch rows, 1 to
-- 1000, of each kind.
create function identity_purge_push(p_batch integer)
returns integer
language plpgsql
security definer
set search_path = pg_catalog, public, pg_temp
as $$
declare
    v_batch integer := least(greatest(coalesce(p_batch, 1), 1), 1000);
    v_tenant uuid;
    v_ids uuid[];
    v_deleted integer;
    v_total integer := 0;
begin
    for v_tenant, v_ids in
        select e.tenant_id, array_agg(e.id)
        from (
            select t.tenant_id, t.id from push_token t
            where not exists (
                select from credential c
                where c.tenant_id = t.tenant_id and c.family_id = t.family_id
                    and c.kind = 'app_refresh' and c.rotated_at is null and c.expires_at > now()
            )
            limit v_batch
        ) e
        group by e.tenant_id
    loop
        perform set_config('app.tenant_id', v_tenant::text, true);
        delete from push_token t where t.tenant_id = v_tenant and t.id = any (v_ids);
        get diagnostics v_deleted = row_count;
        v_total := v_total + v_deleted;
    end loop;
    for v_tenant, v_ids in
        select e.tenant_id, array_agg(e.id)
        from (
            select o.tenant_id, o.id from push_outbox o
            where o.created_at <= now() - interval '24 hours'
            limit v_batch
        ) e
        group by e.tenant_id
    loop
        perform set_config('app.tenant_id', v_tenant::text, true);
        delete from push_outbox o where o.tenant_id = v_tenant and o.id = any (v_ids);
        get diagnostics v_deleted = row_count;
        v_total := v_total + v_deleted;
    end loop;
    -- Transaction-local, so a purge called inside a TenantTx would otherwise leave the rest of that
    -- transaction without a tenant, which fails closed.
    perform set_config('app.tenant_id', '', true);
    return v_total;
end
$$;

-- The alerts that are due, one row for each token and type, oldest first, at most p_batch (1 to
-- 100). A group is due when all its rows are due, so a new row does not skip the wait that an
-- earlier failure set. last_id is the newest row of the group: the sender deletes the rows up to
-- it, and a row made while it sends stays for the next run (ids are uuidv7). Only tokens of a live
-- family are returned, so a signed-out phone gets nothing even before the purge drops its token,
-- and rows 24 hours old are left out, so an alert that old is never sent before the purge drops it.
-- It returns the push tokens of every tenant, which only the sender job reads.
create function identity_due_pushes(p_batch integer)
returns table (
    tenant_id uuid,
    push_token_id uuid,
    token text,
    alert_type text,
    last_id uuid,
    attempts smallint
)
language sql
security definer
set search_path = pg_catalog, public, pg_temp
as $$
    select o.tenant_id, o.push_token_id, t.token, o.alert_type,
           (array_agg(o.id order by o.id desc))[1], max(o.attempts)
    from push_outbox o
    join push_token t on t.tenant_id = o.tenant_id and t.id = o.push_token_id
    where exists (
        select from credential c
        where c.tenant_id = t.tenant_id and c.family_id = t.family_id
            and c.kind = 'app_refresh' and c.rotated_at is null and c.expires_at > now()
    )
        and o.created_at > now() - interval '24 hours'
    group by o.tenant_id, o.push_token_id, t.token, o.alert_type
    having bool_and(o.next_attempt_at <= now())
    order by min(o.created_at), o.tenant_id, o.push_token_id, o.alert_type
    limit least(greatest(coalesce(p_batch, 1), 1), 100)
$$;

-- The devices that were silent for 24 hours and have not raised the alert since their last contact,
-- at most p_batch (1 to 1000). The caller flags them under the policy of their tenant, which
-- checks the conditions again.
create function identity_silent_devices(p_batch integer)
returns table (tenant_id uuid, device_id uuid)
language sql
security definer
set search_path = pg_catalog, public, pg_temp
as $$
    select d.tenant_id, d.id
    from device d
    where d.revoked_at is null
        and d.last_contact_at <= now() - interval '24 hours'
        and (d.silent_alerted_at is null or d.silent_alerted_at < d.last_contact_at)
    order by d.last_contact_at, d.tenant_id, d.id
    limit least(greatest(coalesce(p_batch, 1), 1), 1000)
$$;

revoke all on function identity_purge_push(integer) from public;
revoke all on function identity_due_pushes(integer) from public;
revoke all on function identity_silent_devices(integer) from public;
grant execute on function identity_purge_push(integer) to lumio_app;
grant execute on function identity_due_pushes(integer) to lumio_app;
grant execute on function identity_silent_devices(integer) to lumio_app;
