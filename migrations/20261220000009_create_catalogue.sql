-- The categories and items of a tenant (docs/contract/catalogue.md, "Category" and "Item"). The
-- tables start empty, so nothing needs a sync stamp. Modifier groups, recipes and photos add
-- their own columns and tables with their issues.

create table category (
    tenant_id uuid not null,
    id uuid not null,
    name display_name not null,
    sort_order integer not null,
    is_active boolean not null default true,
    -- SHA-256 of the fields of the create request, so a repeat of it can be told from a reused id.
    create_hash bytea not null,
    created_at timestamptz not null default now(),
    updated_at timestamptz not null default now(),
    constraint category_pkey primary key (tenant_id, id),
    constraint category_tenant_id_fkey foreign key (tenant_id)
        references tenant (id) on delete restrict,
    constraint category_name_check check (char_length(name) between 1 and 60),
    constraint category_sort_order_check check (sort_order >= 0),
    constraint category_create_hash_check check (length(create_hash) = 32)
);

-- Two names that differ by letter case only would look the same on the grid. A category that is
-- archived keeps its name, so a manager turns the old one on again instead of making a twin.
create unique index category_tenant_id_lower_name_key on category (tenant_id, lower(name));

create trigger category_set_updated_at
    before update on category
    for each row
    when (old *<> new)
    execute function set_updated_at();

alter table category enable row level security;
alter table category force row level security;

create policy tenant_isolation on category
    using (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid)
    with check (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid);

-- Ids are made by the client, and a row is never deleted: an old sale names its items.
grant select, insert (tenant_id, id, name, sort_order, is_active, create_hash)
    on category to lumio_app;
grant update (name, sort_order, is_active)
    on category to lumio_app;

-- The price is in whole rupiah and is null only for an ingredient, which is never sold by itself.
create table item (
    tenant_id uuid not null,
    id uuid not null,
    category_id uuid,
    name display_name not null,
    barcode text,
    price bigint,
    unit display_name not null,
    is_stocked boolean not null,
    is_ingredient boolean not null default false,
    is_taxed boolean not null default true,
    is_active boolean not null,
    create_hash bytea not null,
    created_at timestamptz not null default now(),
    updated_at timestamptz not null default now(),
    constraint item_pkey primary key (tenant_id, id),
    constraint item_tenant_id_fkey foreign key (tenant_id)
        references tenant (id) on delete restrict,
    -- Foreign key checks ignore row-level security, so tenant_id is part of the link: an item
    -- cannot name a category of another tenant.
    constraint item_tenant_id_category_id_fkey foreign key (tenant_id, category_id)
        references category (tenant_id, id) on delete restrict,
    constraint item_name_check check (char_length(name) between 1 and 120),
    constraint item_unit_check check (char_length(unit) between 1 and 16),
    -- Printable ASCII without a space, which is what a scanner sends. A wider set would let a
    -- look-alike character pass for a digit and slip by the uniqueness of the barcode.
    constraint item_barcode_check check (barcode ~ '^[\x21-\x7e]{1,64}$'),
    constraint item_price_check check (price is null or price >= 0),
    constraint item_price_ingredient_check check (price is not null or is_ingredient),
    constraint item_create_hash_check check (length(create_hash) = 32)
);

-- A barcode names one item that is on sale. An archived item keeps its barcode and does not block
-- a new item that reuses it, and an archived item that is turned on again meets the index again.
create unique index item_tenant_id_barcode_key on item (tenant_id, barcode)
    where is_active and barcode is not null;

-- The foreign key, and the check that an archived category holds no active item.
create index item_tenant_id_category_id_idx on item (tenant_id, category_id);

create trigger item_set_updated_at
    before update on item
    for each row
    when (old *<> new)
    execute function set_updated_at();

alter table item enable row level security;
alter table item force row level security;

create policy tenant_isolation on item
    using (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid)
    with check (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid);

grant select, insert (tenant_id, id, category_id, name, barcode, price, unit, is_stocked, is_ingredient, is_taxed, is_active, create_hash)
    on item to lumio_app;
grant update (category_id, name, barcode, price, unit, is_stocked, is_ingredient, is_taxed, is_active)
    on item to lumio_app;

-- The outlets where an item is not sold. A row is added or removed, never changed.
create table item_unavailable_outlet (
    tenant_id uuid not null,
    item_id uuid not null,
    outlet_id uuid not null,
    constraint item_unavailable_outlet_pkey primary key (tenant_id, item_id, outlet_id),
    constraint item_unavailable_outlet_tenant_id_item_id_fkey foreign key (tenant_id, item_id)
        references item (tenant_id, id) on delete restrict,
    constraint item_unavailable_outlet_tenant_id_outlet_id_fkey foreign key (tenant_id, outlet_id)
        references outlet (tenant_id, id) on delete restrict
);

-- The pull of a till asks which items are off in its outlet.
create index item_unavailable_outlet_tenant_id_outlet_id_idx
    on item_unavailable_outlet (tenant_id, outlet_id);

alter table item_unavailable_outlet enable row level security;
alter table item_unavailable_outlet force row level security;

create policy tenant_isolation on item_unavailable_outlet
    using (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid)
    with check (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid);

grant select, insert, delete on item_unavailable_outlet to lumio_app;

-- Tenant-wide entities: the pull of every device reads them, and the loader decides per outlet.
alter table sync_change
    drop constraint sync_change_entity_check,
    add constraint sync_change_entity_check
        check (entity in ('outlet', 'role', 'staff_profile', 'discount', 'category', 'item'));
