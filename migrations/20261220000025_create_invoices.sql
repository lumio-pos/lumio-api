-- Invoices of the subscription (docs/contract/billing.md, "Invoice"). A background job issues one
-- 14 days before the trial or the paid period ends and amends it in place until it is paid
-- (src/billing/invoice.rs). The owner of the tenant picks the interval through the API. Marking an
-- invoice paid is owner-run (LUM-70) and not reachable through TenantTx.

-- One platform-wide sequence, so a number is unique across tenants and gaps are allowed: an invoice
-- rolled back after its number was taken leaves a hole (C65). The number is not padded, because
-- lpad cuts a value that is longer than the width, which would repeat a number.
create sequence invoice_number_seq start with 100001;
grant usage on sequence invoice_number_seq to lumio_app;

-- The amounts are not stored. The subtotal and the total are the sum of the lines, and today the
-- tax is a constant: the invoice has no PPN while Lumio is not PKP, and there is no buyer tax id on
-- file. A column that holds a constant is added with the first invoice that has another value.
create table invoice (
    tenant_id uuid not null,
    id uuid not null default uuidv7(),
    -- The default is the only way a number is made: the app role has no grant on the column.
    number text not null default ('INV-' || nextval('invoice_number_seq')),
    status text not null default 'open',
    billing_interval text not null,
    period_start timestamptz not null,
    period_end timestamptz not null,
    issued_at timestamptz not null,
    -- The end of the period before, which is the start of this one, unless the paid period moves
    -- the start later.
    due_at timestamptz not null,
    paid_at timestamptz,
    payment_reference text,
    -- The tenant name when the invoice was issued.
    buyer_name display_name not null,
    created_at timestamptz not null default now(),
    updated_at timestamptz not null default now(),
    constraint invoice_pkey primary key (tenant_id, id),
    constraint invoice_tenant_id_fkey foreign key (tenant_id)
        references tenant (id) on delete restrict,
    constraint invoice_tenant_id_number_key unique (tenant_id, number),
    -- One invoice for each period start, paid or not, so a second run issues nothing twice.
    constraint invoice_tenant_id_period_start_key unique (tenant_id, period_start),
    constraint invoice_number_check check (char_length(number) between 1 and 32),
    constraint invoice_status_check check (status in ('open', 'paid')),
    constraint invoice_billing_interval_check check (billing_interval in ('monthly', 'yearly')),
    constraint invoice_buyer_name_check check (char_length(buyer_name) between 1 and 100),
    -- Marking an invoice paid in read_only moves the start forward, never behind the due date.
    constraint invoice_period_check check (period_start < period_end and due_at <= period_start),
    constraint invoice_time_range_check check (
        period_start >= '2026-01-01Z' and period_end <= '3000-01-01Z'
    ),
    constraint invoice_paid_check check ((status = 'paid') = (paid_at is not null)),
    constraint invoice_payment_reference_check check (
        payment_reference is null
        or (status = 'paid' and char_length(payment_reference) between 1 and 64)
    )
);

-- A tenant pays one invoice at a time, and an amendment finds it without a search.
create unique index invoice_tenant_id_open_key on invoice (tenant_id) where status = 'open';

create trigger invoice_set_updated_at
    before update on invoice
    for each row
    when (old *<> new)
    execute function set_updated_at();

alter table invoice enable row level security;
alter table invoice force row level security;

create policy tenant_isolation on invoice
    using (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid)
    with check (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid);
-- identity_billing_due_tenants finds the tenants of the job through the three platform_read
-- policies of this migration.
create policy platform_read on invoice for select to lumio_owner using (true);
-- Paid is final, whoever writes. The policy has no role, so it binds lumio_owner too, as
-- delete_only_pending does. The check is open on purpose: without it the using clause would also
-- apply to the new row, and no role could move an invoice from open to paid.
create policy paid_is_final on invoice as restrictive for update
    using (status = 'open') with check (true);

-- The app role changes the interval and the end of the period that follows from it, and nothing
-- else. It never deletes an invoice.
grant select,
    insert (tenant_id, billing_interval, period_start, period_end, issued_at, due_at, buyer_name),
    update (billing_interval, period_end)
    on invoice to lumio_app;

-- Only the charge for the outlets of the period exists today. The amount of a line is quantity
-- times unit_amount, so it is not stored. The pro rata lines add their own columns with LUM-75.
create table invoice_line (
    tenant_id uuid not null,
    invoice_id uuid not null,
    position smallint not null,
    kind text not null,
    description text not null,
    quantity integer not null,
    unit_amount bigint not null,
    constraint invoice_line_pkey primary key (tenant_id, invoice_id, position),
    constraint invoice_line_tenant_id_invoice_id_fkey foreign key (tenant_id, invoice_id)
        references invoice (tenant_id, id) on delete restrict,
    constraint invoice_line_position_check check (position >= 1),
    constraint invoice_line_kind_check check (kind in ('outlet_period')),
    constraint invoice_line_description_check check (char_length(description) between 1 and 200),
    constraint invoice_line_quantity_check check (quantity >= 1),
    constraint invoice_line_unit_amount_check check (unit_amount >= 0)
);

alter table invoice_line enable row level security;
alter table invoice_line force row level security;

create policy tenant_isolation on invoice_line
    using (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid)
    with check (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid);

-- The lines of a paid invoice never change, whoever writes them. The app role has no update of a
-- line: an amendment deletes the lines of the open invoice and writes them again. The update
-- policy binds lumio_owner, the table owner.
create policy paid_is_final_insert on invoice_line as restrictive for insert
    with check (exists (
        select from invoice i
        where i.tenant_id = invoice_line.tenant_id and i.id = invoice_line.invoice_id
            and i.status = 'open'
    ));
create policy paid_is_final_delete on invoice_line as restrictive for delete
    using (exists (
        select from invoice i
        where i.tenant_id = invoice_line.tenant_id and i.id = invoice_line.invoice_id
            and i.status = 'open'
    ));

create policy paid_is_final_update on invoice_line as restrictive for update
    using (exists (
        select from invoice i
        where i.tenant_id = invoice_line.tenant_id and i.id = invoice_line.invoice_id
            and i.status = 'open'
    ));

grant select, insert (tenant_id, invoice_id, position, kind, description, quantity, unit_amount),
    delete
    on invoice_line to lumio_app;

-- The interval is the only column of the subscription that the tenant sets. The grant also lets the
-- app role lock the row, which the job and the interval change do before they touch an invoice.
grant update (billing_interval) on subscription to lumio_app;

-- identity_billing_due_tenants reads these two of every tenant.
create policy platform_read on subscription for select to lumio_owner using (true);
create policy platform_read on outlet for select to lumio_owner using (true);

-- The tenants the invoice job has work for, at most p_batch (1 to 1000), by id. It lists a tenant
-- that has an active outlet and either an open invoice that started less than a day ago or has not
-- started, whose outlets can still change, or no invoice for its next start and a next start within
-- 14 days (336 hours, so the answer does not follow the session time zone). The day after the
-- start is there so that an outlet changed between the last run before the start and the start is
-- counted: the count is of the outlets at the start, so a later run does not move it again. The
-- next start is the later of the end of the trial and the end of the paid period. A tenant with no
-- active outlet is left out, so a sign-up that never added one costs nothing each hour. The caller works under the policy
-- of each tenant, and the conditions are checked again there. It returns only ids.
create function identity_billing_due_tenants(p_now timestamptz, p_batch integer)
returns table (tenant_id uuid)
language sql
security definer
set search_path = pg_catalog, public, pg_temp
as $$
    select s.tenant_id
    from subscription s
    where exists (
        select from outlet o where o.tenant_id = s.tenant_id and o.archived_at is null
    )
        and (
            exists (
                select from invoice i
                where i.tenant_id = s.tenant_id and i.status = 'open'
                    and i.period_start > p_now - interval '24 hours'
            )
            or (
                p_now >= greatest(s.trial_ends_at, s.current_period_end) - interval '336 hours'
                and not exists (
                    select from invoice i
                    where i.tenant_id = s.tenant_id
                        and i.period_start = greatest(s.trial_ends_at, s.current_period_end)
                )
            )
        )
    order by s.tenant_id
    limit least(greatest(coalesce(p_batch, 1), 1), 1000)
$$;

revoke all on function identity_billing_due_tenants(timestamptz, integer) from public;
grant execute on function identity_billing_due_tenants(timestamptz, integer) to lumio_app;
