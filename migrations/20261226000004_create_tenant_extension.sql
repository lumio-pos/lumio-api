-- The latest extension of the trial or the grace period of a tenant, by Lumio staff
-- (docs/contract/platform.md, "extendPlatformTenant"). A tenant with a row was extended before. It is
-- apart from the log, which is purged after 3 years, and without a grant, because no operation of a
-- tenant returns it. It has a file of its own for the reason in 20261226000002.
create table tenant_extension (
    tenant_id uuid not null,
    days integer not null,
    extended_at timestamptz not null,
    actor display_name not null,
    constraint tenant_extension_pkey primary key (tenant_id),
    constraint tenant_extension_tenant_id_fkey foreign key (tenant_id)
        references tenant (id) on delete restrict,
    constraint tenant_extension_days_check check (days between 1 and 365),
    constraint tenant_extension_actor_check check (char_length(actor) between 1 and 100)
);

alter table tenant_extension enable row level security;
alter table tenant_extension force row level security;
create policy tenant_isolation on tenant_extension
    using (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid)
    with check (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid);
