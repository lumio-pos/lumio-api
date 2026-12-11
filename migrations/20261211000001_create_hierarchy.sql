create function set_updated_at() returns trigger
language plpgsql
as $$
begin
    new.updated_at := now();
    return new;
end
$$;

-- Plain btrim strips only U+0020, and regex classes such as [[:cntrl:]] follow the cluster locale,
-- so the blanks and the control characters (C0, DEL, C1, U+2028, U+2029) are listed as code points.
create domain display_name as text
    constraint display_name_check check (
        value = btrim(value, U&' \00A0\1680\2000\2001\2002\2003\2004\2005\2006\2007\2008\2009\200A\200B\202F\205F\3000\FEFF')
        and value !~ U&'[\0001-\001F\007F-\009F\2028\2029]'
    );

create table tenant (
    id uuid not null default uuidv7(),
    name display_name not null,
    created_at timestamptz not null default now(),
    updated_at timestamptz not null default now(),
    constraint tenant_pkey primary key (id),
    constraint tenant_name_check check (char_length(name) between 1 and 100)
);

create trigger tenant_set_updated_at
    before update on tenant
    for each row
    when (old *<> new)
    execute function set_updated_at();

alter table tenant enable row level security;
alter table tenant force row level security;

-- current_setting(.., true) is NULL on a session that never ran a TenantTx and '' on one whose
-- TenantTx has ended. nullif turns both into NULL, so no tenant context means no rows.
create policy tenant_isolation on tenant
    using (id = nullif(current_setting('app.tenant_id', true), '')::uuid)
    with check (id = nullif(current_setting('app.tenant_id', true), '')::uuid);

-- Tenants are created and removed by provisioning, never through TenantTx.
grant select, update (name) on tenant to lumio_app;

create table legal_entity (
    tenant_id uuid not null,
    id uuid not null default uuidv7(),
    name display_name not null,
    created_at timestamptz not null default now(),
    updated_at timestamptz not null default now(),
    constraint legal_entity_pkey primary key (tenant_id, id),
    constraint legal_entity_tenant_id_fkey foreign key (tenant_id)
        references tenant (id) on delete restrict,
    constraint legal_entity_name_check check (char_length(name) between 1 and 200)
);

create trigger legal_entity_set_updated_at
    before update on legal_entity
    for each row
    when (old *<> new)
    execute function set_updated_at();

alter table legal_entity enable row level security;
alter table legal_entity force row level security;

create policy tenant_isolation on legal_entity
    using (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid)
    with check (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid);

grant select, insert (tenant_id, name), update (name), delete on legal_entity to lumio_app;

create table outlet (
    tenant_id uuid not null,
    id uuid not null default uuidv7(),
    legal_entity_id uuid,
    name display_name not null,
    created_at timestamptz not null default now(),
    updated_at timestamptz not null default now(),
    constraint outlet_pkey primary key (tenant_id, id),
    constraint outlet_tenant_id_fkey foreign key (tenant_id)
        references tenant (id) on delete restrict,
    -- Foreign key checks ignore row-level security, so tenant_id is part of the link: an outlet
    -- can only point at a legal entity of its own tenant.
    constraint outlet_tenant_id_legal_entity_id_fkey foreign key (tenant_id, legal_entity_id)
        references legal_entity (tenant_id, id) on delete restrict,
    constraint outlet_name_check check (char_length(name) between 1 and 100)
);

create index outlet_tenant_id_legal_entity_id_idx on outlet (tenant_id, legal_entity_id);

create trigger outlet_set_updated_at
    before update on outlet
    for each row
    when (old *<> new)
    execute function set_updated_at();

alter table outlet enable row level security;
alter table outlet force row level security;

create policy tenant_isolation on outlet
    using (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid)
    with check (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid);

grant select, insert (tenant_id, legal_entity_id, name), update (legal_entity_id, name), delete
    on outlet to lumio_app;

create table device (
    tenant_id uuid not null,
    id uuid not null default uuidv7(),
    outlet_id uuid not null,
    name display_name not null,
    created_at timestamptz not null default now(),
    updated_at timestamptz not null default now(),
    constraint device_pkey primary key (tenant_id, id),
    constraint device_tenant_id_outlet_id_fkey foreign key (tenant_id, outlet_id)
        references outlet (tenant_id, id) on delete restrict,
    constraint device_name_check check (char_length(name) between 1 and 100)
);

create index device_tenant_id_outlet_id_idx on device (tenant_id, outlet_id);

create trigger device_set_updated_at
    before update on device
    for each row
    when (old *<> new)
    execute function set_updated_at();

alter table device enable row level security;
alter table device force row level security;

create policy tenant_isolation on device
    using (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid)
    with check (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid);

-- No decided flow moves a device between outlets, so outlet_id is not writable until one exists.
grant select, insert (tenant_id, outlet_id, name), update (name), delete on device to lumio_app;
