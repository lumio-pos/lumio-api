-- The modifier groups and the versioned recipes of the catalogue (docs/contract/catalogue.md,
-- "ModifierGroup" and "RecipeVersion"). Quantities are whole thousandths of the unit of the
-- ingredient, so 1.5 is 1500: the code compares, hashes and echoes them and never computes with
-- them. The tables start empty, so nothing needs a sync stamp.

-- A group is archived and never deleted: an old sale names its options.
create table modifier_group (
    tenant_id uuid not null,
    id uuid not null,
    name display_name not null,
    min_choices integer not null,
    max_choices integer not null,
    is_active boolean not null,
    -- SHA-256 of the fields of the create request, so a repeat of it can be told from a reused id.
    create_hash bytea not null,
    created_at timestamptz not null default now(),
    updated_at timestamptz not null default now(),
    constraint modifier_group_pkey primary key (tenant_id, id),
    constraint modifier_group_tenant_id_fkey foreign key (tenant_id)
        references tenant (id) on delete restrict,
    constraint modifier_group_name_check check (char_length(name) between 1 and 80),
    constraint modifier_group_min_choices_check check (min_choices >= 0),
    constraint modifier_group_max_choices_check check (max_choices >= 1),
    constraint modifier_group_choices_check check (max_choices >= min_choices),
    constraint modifier_group_create_hash_check check (length(create_hash) = 32)
);

create trigger modifier_group_set_updated_at
    before update on modifier_group
    for each row
    when (old *<> new)
    execute function set_updated_at();

alter table modifier_group enable row level security;
alter table modifier_group force row level security;

create policy tenant_isolation on modifier_group
    using (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid)
    with check (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid);

-- Ids are made by the client, and a row is never deleted.
grant select, insert (tenant_id, id, name, min_choices, max_choices, is_active, create_hash)
    on modifier_group to lumio_app;
grant update (name, min_choices, max_choices, is_active) on modifier_group to lumio_app;

-- An option belongs to one group for good. The server makes its id. position is the display order
-- inside the group, counted from 0. It has no unique index: the writer holds the lock of the group,
-- and a unique index would fail halfway through a reorder.
create table modifier_option (
    tenant_id uuid not null,
    id uuid not null default uuidv7(),
    group_id uuid not null,
    name display_name not null,
    price_delta bigint not null,
    is_active boolean not null,
    position integer not null,
    constraint modifier_option_pkey primary key (tenant_id, id),
    constraint modifier_option_tenant_id_group_id_fkey foreign key (tenant_id, group_id)
        references modifier_group (tenant_id, id) on delete restrict,
    constraint modifier_option_name_check check (char_length(name) between 1 and 80),
    constraint modifier_option_position_check check (position >= 0)
);

create index modifier_option_tenant_id_group_id_idx on modifier_option (tenant_id, group_id);

alter table modifier_option enable row level security;
alter table modifier_option force row level security;

create policy tenant_isolation on modifier_option
    using (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid)
    with check (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid);

-- An option keeps its id and its group, and is archived and never deleted.
grant select, insert (tenant_id, group_id, name, price_delta, is_active, position)
    on modifier_option to lumio_app;
grant update (name, price_delta, is_active, position) on modifier_option to lumio_app;

-- What picking an option adds to the recipe, which is negative when it takes an ingredient away.
-- The set of an option is replaced by delete and insert, never updated.
create table modifier_option_ingredient (
    tenant_id uuid not null,
    option_id uuid not null,
    ingredient_id uuid not null,
    quantity_milli bigint not null,
    constraint modifier_option_ingredient_pkey primary key (tenant_id, option_id, ingredient_id),
    constraint modifier_option_ingredient_tenant_id_option_id_fkey foreign key (tenant_id, option_id)
        references modifier_option (tenant_id, id) on delete restrict,
    constraint modifier_option_ingredient_tenant_id_ingredient_id_fkey
        foreign key (tenant_id, ingredient_id) references item (tenant_id, id) on delete restrict,
    constraint modifier_option_ingredient_quantity_milli_check
        check (quantity_milli between -999999999999 and 999999999999)
);

alter table modifier_option_ingredient enable row level security;
alter table modifier_option_ingredient force row level security;

create policy tenant_isolation on modifier_option_ingredient
    using (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid)
    with check (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid);

grant select, insert, delete on modifier_option_ingredient to lumio_app;

-- The groups an item offers. position is the display order, counted from 0, and the list is
-- replaced by delete and insert.
create table item_modifier_group (
    tenant_id uuid not null,
    item_id uuid not null,
    modifier_group_id uuid not null,
    position smallint not null,
    constraint item_modifier_group_pkey primary key (tenant_id, item_id, modifier_group_id),
    constraint item_modifier_group_tenant_id_item_id_position_key
        unique (tenant_id, item_id, position),
    constraint item_modifier_group_tenant_id_item_id_fkey foreign key (tenant_id, item_id)
        references item (tenant_id, id) on delete restrict,
    constraint item_modifier_group_tenant_id_modifier_group_id_fkey
        foreign key (tenant_id, modifier_group_id)
        references modifier_group (tenant_id, id) on delete restrict,
    constraint item_modifier_group_position_check check (position between 0 and 19)
);

create index item_modifier_group_tenant_id_modifier_group_id_idx
    on item_modifier_group (tenant_id, modifier_group_id);

alter table item_modifier_group enable row level security;
alter table item_modifier_group force row level security;

create policy tenant_isolation on item_modifier_group
    using (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid)
    with check (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid);

grant select, insert, delete on item_modifier_group to lumio_app;

-- A recipe version is never changed: a sale line names the version of its time. valid_from is not
-- insertable, so it is always the time of the server.
create table recipe_version (
    tenant_id uuid not null,
    id uuid not null,
    item_id uuid not null,
    version_number integer not null,
    valid_from timestamptz not null default now(),
    create_hash bytea not null,
    constraint recipe_version_pkey primary key (tenant_id, id),
    constraint recipe_version_tenant_id_item_id_version_number_key
        unique (tenant_id, item_id, version_number),
    -- The target of the link from the item, so an item can only point at a version of its own.
    constraint recipe_version_tenant_id_item_id_id_key unique (tenant_id, item_id, id),
    constraint recipe_version_tenant_id_item_id_fkey foreign key (tenant_id, item_id)
        references item (tenant_id, id) on delete restrict,
    constraint recipe_version_version_number_check check (version_number >= 1),
    constraint recipe_version_create_hash_check check (length(create_hash) = 32)
);

alter table recipe_version enable row level security;
alter table recipe_version force row level security;

create policy tenant_isolation on recipe_version
    using (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid)
    with check (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid);

grant select, insert (tenant_id, id, item_id, version_number, create_hash)
    on recipe_version to lumio_app;

-- An empty version has no line and means the item has no recipe.
create table recipe_line (
    tenant_id uuid not null,
    recipe_version_id uuid not null,
    ingredient_id uuid not null,
    quantity_milli bigint not null,
    constraint recipe_line_pkey primary key (tenant_id, recipe_version_id, ingredient_id),
    constraint recipe_line_tenant_id_recipe_version_id_fkey
        foreign key (tenant_id, recipe_version_id)
        references recipe_version (tenant_id, id) on delete restrict,
    constraint recipe_line_tenant_id_ingredient_id_fkey foreign key (tenant_id, ingredient_id)
        references item (tenant_id, id) on delete restrict,
    constraint recipe_line_quantity_milli_check
        check (quantity_milli > 0 and quantity_milli <= 999999999999)
);

alter table recipe_line enable row level security;
alter table recipe_line force row level security;

create policy tenant_isolation on recipe_line
    using (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid)
    with check (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid);

grant select, insert on recipe_line to lumio_app;

-- The recipe that new sales use. The link names the item as well, so it cannot point at the version
-- of another item, and it is not checked while it is null. A version is inserted first and the item
-- is updated after it, so neither link needs to be deferred.
alter table item
    add column current_recipe_version_id uuid,
    add constraint item_current_recipe_version_fkey
        foreign key (tenant_id, id, current_recipe_version_id)
        references recipe_version (tenant_id, item_id, id) on delete restrict;

grant update (current_recipe_version_id) on item to lumio_app;

-- Tenant-wide entities: the pull of every device reads them, and the loader decides per outlet.
alter table sync_change
    drop constraint sync_change_entity_check,
    add constraint sync_change_entity_check
        check (entity in ('outlet', 'role', 'staff_profile', 'discount', 'category', 'item',
                          'modifier_group', 'modifier'));
