-- No backfill of outlet_business_day: no route could create an outlet before this migration, and
-- FORCE row-level security would hide the rows from the migration role anyway.

alter table outlet
    add column address display_name,
    add column phone display_name,
    -- Existing rows get a zone only so the column can be not null. A new outlet always names its own.
    add column time_zone text not null default 'Asia/Jakarta',
    add column business_day_cutoff time not null default '00:00',
    add column archived_at timestamptz,
    -- SHA-256 of the fields of the create request, so a repeat of it can be told from a reused id.
    add column create_hash bytea,
    add constraint outlet_address_check check (char_length(address) between 1 and 300),
    add constraint outlet_phone_check check (char_length(phone) between 1 and 32),
    add constraint outlet_time_zone_check
        check (time_zone in ('Asia/Jakarta', 'Asia/Makassar', 'Asia/Jayapura')),
    add constraint outlet_business_day_cutoff_check
        check (extract(second from business_day_cutoff) = 0),
    add constraint outlet_create_hash_check check (length(create_hash) = 32);

alter table outlet alter column time_zone drop default;

alter table legal_entity
    add column create_hash bytea,
    add constraint legal_entity_create_hash_check check (length(create_hash) = 32);

-- The zone and cut-off that business dates are worked out with, from effective_from on. A change
-- deletes the rows that have not started and adds one, so rows are never updated. The first row of
-- an outlet starts at -infinity.
create table outlet_business_day (
    tenant_id uuid not null,
    outlet_id uuid not null,
    effective_from timestamptz not null,
    time_zone text not null,
    business_day_cutoff time not null,
    constraint outlet_business_day_pkey primary key (tenant_id, outlet_id, effective_from),
    constraint outlet_business_day_tenant_id_outlet_id_fkey foreign key (tenant_id, outlet_id)
        references outlet (tenant_id, id) on delete restrict,
    constraint outlet_business_day_time_zone_check
        check (time_zone in ('Asia/Jakarta', 'Asia/Makassar', 'Asia/Jayapura')),
    constraint outlet_business_day_cutoff_check
        check (extract(second from business_day_cutoff) = 0)
);

alter table outlet_business_day enable row level security;
alter table outlet_business_day force row level security;

create policy tenant_isolation on outlet_business_day
    using (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid)
    with check (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid);

-- A stored business date never changes, so only a change that has not started can be deleted.
create policy delete_only_pending on outlet_business_day as restrictive for delete
    using (effective_from > now());

grant select, insert, delete on outlet_business_day to lumio_app;

-- The outlets a staff profile works in when it does not work in all of them. The assignment stays
-- when an outlet is archived.
create table staff_outlet (
    tenant_id uuid not null,
    staff_id uuid not null,
    outlet_id uuid not null,
    constraint staff_outlet_pkey primary key (tenant_id, staff_id, outlet_id),
    constraint staff_outlet_tenant_id_staff_id_fkey foreign key (tenant_id, staff_id)
        references staff (tenant_id, id) on delete cascade,
    constraint staff_outlet_tenant_id_outlet_id_fkey foreign key (tenant_id, outlet_id)
        references outlet (tenant_id, id) on delete restrict
);

create index staff_outlet_tenant_id_outlet_id_idx on staff_outlet (tenant_id, outlet_id);

alter table staff_outlet enable row level security;
alter table staff_outlet force row level security;

create policy tenant_isolation on staff_outlet
    using (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid)
    with check (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid);

grant select, insert, delete on staff_outlet to lumio_app;

-- Ids of outlets and legal entities are made by the client, so id is insertable here. It is never
-- updatable, and create_hash is never updatable either.
grant insert (id, address, phone, time_zone, business_day_cutoff, create_hash) on outlet to lumio_app;
grant update (address, phone, time_zone, business_day_cutoff, archived_at) on outlet to lumio_app;
grant insert (id, create_hash) on legal_entity to lumio_app;
