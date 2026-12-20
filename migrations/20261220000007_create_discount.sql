-- The preset discounts of a tenant that a cashier picks (docs/contract/selling-settings.md,
-- "Discount"). No backfill: FORCE row-level security hides every row from the migration role, and
-- no deployed tenant exists before the first release.

-- percent_bp is the percent in hundredths, so 1050 is 10.5 percent and 10000 is 100 percent.
create table discount (
    tenant_id uuid not null,
    id uuid not null,
    name display_name not null,
    kind text not null,
    percent_bp smallint,
    amount bigint,
    scope text not null,
    requires_beneficiary boolean not null default false,
    is_active boolean not null default true,
    -- SHA-256 of the fields of the create request, so a repeat of it can be told from a reused id.
    create_hash bytea not null,
    created_at timestamptz not null default now(),
    updated_at timestamptz not null default now(),
    constraint discount_pkey primary key (tenant_id, id),
    constraint discount_tenant_id_fkey foreign key (tenant_id)
        references tenant (id) on delete restrict,
    constraint discount_name_check check (char_length(name) between 1 and 60),
    constraint discount_kind_check check (kind in ('percent', 'amount')),
    constraint discount_scope_check check (scope in ('line', 'order')),
    -- The value of the kind is set and the other one is null, so the table holds no discount that
    -- a till could not read, whatever wrote it. The `is not null` tests are needed: a check that
    -- is unknown passes, so a null value would otherwise pass the range.
    constraint discount_value_check check (
        (kind = 'percent' and percent_bp is not null and percent_bp between 1 and 10000
            and amount is null)
        or (kind = 'amount' and amount is not null and amount >= 1 and percent_bp is null)
    ),
    constraint discount_create_hash_check check (length(create_hash) = 32)
);

-- Two names that differ by letter case only would look the same to a cashier. A discount that is
-- off keeps its name, so a manager turns the old one on again instead of making a twin.
create unique index discount_tenant_id_lower_name_key on discount (tenant_id, lower(name));

create trigger discount_set_updated_at
    before update on discount
    for each row
    when (old *<> new)
    execute function set_updated_at();

alter table discount enable row level security;
alter table discount force row level security;

create policy tenant_isolation on discount
    using (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid)
    with check (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid);

-- The kind never changes. Ids are made by the client, and a row is never deleted: an old sale
-- names its discount.
grant select, insert (tenant_id, id, name, kind, percent_bp, amount, scope, requires_beneficiary, is_active, create_hash)
    on discount to lumio_app;
grant update (name, percent_bp, amount, scope, requires_beneficiary, is_active)
    on discount to lumio_app;

-- A tenant-wide entity: the pull of every device reads it.
alter table sync_change
    drop constraint sync_change_entity_check,
    add constraint sync_change_entity_check
        check (entity in ('outlet', 'role', 'staff_profile', 'discount'));
