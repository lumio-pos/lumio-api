-- Who suspended the tenant and why, while the suspension runs. A table of its own without a grant,
-- because lumio_app reads the whole subscription and no operation of a tenant may return these. The
-- row goes when the suspension ends, and the log keeps both.
--
-- It has a file, and so a transaction, of its own: the key locks tenant, the next file locks
-- subscription, and the running release takes the two in either order.
create table tenant_suspension (
    tenant_id uuid not null,
    actor display_name not null,
    reason display_name not null,
    constraint tenant_suspension_pkey primary key (tenant_id),
    constraint tenant_suspension_tenant_id_fkey foreign key (tenant_id)
        references tenant (id) on delete restrict,
    constraint tenant_suspension_actor_check check (char_length(actor) between 1 and 100),
    constraint tenant_suspension_reason_check check (char_length(reason) between 1 and 200)
);

alter table tenant_suspension enable row level security;
alter table tenant_suspension force row level security;
create policy tenant_isolation on tenant_suspension
    using (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid)
    with check (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid);
