-- Shifts and the cash that moves inside them (docs/contract/shifts-till-close.md). A shift belongs
-- to a till and is made by the operations the till pushes. Those operations are facts that already
-- happened, so the tables hold no foreign key on a staff member or a shift and no range check on
-- an amount: the database never refuses a fact the till sends. The server flags the ones that look
-- wrong.

-- The business date of an instant at an outlet: the zone and the cut-off that were in force at that
-- instant, never the current ones. A change of either only starts at a business-day boundary, and
-- the rows of outlet_business_day are never updated, so the date of a past instant never changes.
-- It runs as the caller, so row-level security limits it to the tenant of the transaction.
create function business_date(p_at timestamptz, p_outlet_id uuid)
returns date
language sql
stable
as $$
    select ((p_at at time zone d.time_zone) - d.business_day_cutoff::interval)::date
    from outlet_business_day d
    where d.outlet_id = p_outlet_id and d.effective_from <= p_at
    order by d.effective_from desc
    limit 1
$$;

revoke all on function business_date(timestamptz, uuid) from public;
grant execute on function business_date(timestamptz, uuid) to lumio_app;

-- One shift of one till. Its outlet is the outlet of the enrolment the opening operation was made
-- under, which is not always the outlet of the till now.
create table shift (
    tenant_id uuid not null,
    -- Made on the till.
    id uuid not null,
    outlet_id uuid not null,
    device_id uuid not null,
    status text not null default 'open',
    -- Worked out once from opened_at and kept across the cut-off, so a shift is never split.
    business_date date not null,
    opened_at timestamptz not null,
    open_received_at timestamptz not null default now(),
    opened_by uuid not null,
    opening_float bigint not null,
    -- The parts of the expected cash. A pay-in and a pay-out are added as their operations are
    -- ingested. The two sums that sales and refunds add to come with the issues that write them.
    cash_sales bigint not null default 0,
    cash_refunds bigint not null default 0,
    pay_ins bigint not null default 0,
    pay_outs bigint not null default 0,
    -- PostgreSQL does not let a generated column read another one, so the sum is written out in
    -- both, and `stored` is written because PostgreSQL 18 makes a generated column virtual by
    -- default.
    expected_cash bigint not null generated always as
        (opening_float + cash_sales - cash_refunds + pay_ins - pay_outs) stored,
    closed_at timestamptz,
    close_received_at timestamptz,
    closed_by uuid,
    close_source text,
    counted_cash bigint,
    cash_difference bigint generated always as
        (counted_cash - (opening_float + cash_sales - cash_refunds + pay_ins - pay_outs)) stored,
    -- What the server found odd about the operations of the shift, and the codes behind it. Both
    -- are sets: a value is there once.
    flags text[] not null default '{}',
    flag_reasons text[] not null default '{}',
    -- A manager who closes a shift of a lost till. A later close from the till overwrites the close
    -- columns above and leaves these.
    force_closed_at timestamptz,
    force_closed_by uuid,
    force_counted_cash bigint,
    force_close_note text,
    constraint shift_pkey primary key (tenant_id, id),
    constraint shift_tenant_id_fkey foreign key (tenant_id)
        references tenant (id) on delete restrict,
    constraint shift_tenant_id_outlet_id_fkey foreign key (tenant_id, outlet_id)
        references outlet (tenant_id, id) on delete restrict,
    constraint shift_tenant_id_device_id_fkey foreign key (tenant_id, device_id)
        references device (tenant_id, id) on delete restrict,
    constraint shift_status_check check (status in ('open', 'closed')),
    constraint shift_close_source_check check (close_source in ('device', 'back_office')),
    constraint shift_closed_check check (
        case status
            when 'open' then num_nonnulls(closed_at, close_received_at, closed_by, close_source,
                                          counted_cash) = 0
            else num_nonnulls(closed_at, close_received_at, closed_by, close_source) = 4
        end
    ),
    constraint shift_force_close_check check (
        num_nonnulls(force_closed_at, force_closed_by, force_close_note) in (0, 3)
        and (force_counted_cash is null or force_closed_at is not null)
        and char_length(force_close_note) between 1 and 200
    ),
    constraint shift_flags_check check (
        flags <@ array['second_open_on_device', 'ops_after_close', 'staff_lacked_permission',
                       'clock_out_of_range', 'unknown_reference', 'value_out_of_range']
    ),
    constraint shift_flag_reasons_check check (
        flag_reasons <@ array['E-150010', 'E-150011', 'E-150012']
    )
);

-- The list of shifts of an outlet, by the time they were opened.
create index shift_tenant_id_outlet_id_opened_at_id_idx on shift (tenant_id, outlet_id, opened_at, id);
-- The check for a second open shift on one till.
create index shift_tenant_id_device_id_open_idx on shift (tenant_id, device_id) where status = 'open';

alter table shift enable row level security;
alter table shift force row level security;

create policy tenant_isolation on shift
    using (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid)
    with check (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid);

-- The app never writes the received times and the generated columns. A shift is never deleted.
grant select, insert (tenant_id, id, outlet_id, device_id, business_date, opened_at, opened_by,
                      opening_float, pay_ins, pay_outs, flags, flag_reasons)
    on shift to lumio_app;
grant update (status, closed_at, close_received_at, closed_by, close_source, counted_cash, pay_ins,
              pay_outs, flags, flag_reasons, force_closed_at, force_closed_by, force_counted_cash,
              force_close_note)
    on shift to lumio_app;

-- Cash put in or taken out of a drawer. A movement that names no known shift is stored too, so the
-- cash is counted when the shift arrives.
create table cash_movement (
    tenant_id uuid not null,
    -- Made on the till, or by the server for a cash refund.
    id uuid not null,
    shift_id uuid not null,
    kind text not null,
    -- Always positive when the till is right. The kind gives the direction.
    amount bigint not null,
    -- Null for a cash refund.
    note text,
    created_by uuid not null,
    -- The till clock.
    created_at timestamptz not null,
    received_at timestamptz not null default now(),
    constraint cash_movement_pkey primary key (tenant_id, id),
    constraint cash_movement_tenant_id_fkey foreign key (tenant_id)
        references tenant (id) on delete restrict,
    constraint cash_movement_kind_check check (kind in ('pay_in', 'pay_out', 'cash_refund'))
);

-- The movements of a shift, in the order they were made.
create index cash_movement_tenant_id_shift_id_created_at_id_idx
    on cash_movement (tenant_id, shift_id, created_at, id);

alter table cash_movement enable row level security;
alter table cash_movement force row level security;

create policy tenant_isolation on cash_movement
    using (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid)
    with check (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid);

-- A movement is never changed or deleted.
grant select, insert (tenant_id, id, shift_id, kind, amount, note, created_by, created_at)
    on cash_movement to lumio_app;

-- A close or a movement that names a shift the server does not know, as the till sent it. The shift
-- is not there when its open was set aside, or when the outbox of the till was pushed out of order.
create table shift_orphan_op (
    tenant_id uuid not null,
    id uuid not null default uuidv7(),
    op_id uuid not null,
    device_id uuid not null,
    outlet_id uuid not null,
    shift_id uuid not null,
    op_type text not null,
    -- The payload as the server read it, never the text that was sent.
    payload jsonb not null,
    reason text not null default 'E-150010',
    received_at timestamptz not null default now(),
    constraint shift_orphan_op_pkey primary key (tenant_id, id),
    constraint shift_orphan_op_tenant_id_op_id_key unique (tenant_id, op_id),
    constraint shift_orphan_op_tenant_id_fkey foreign key (tenant_id)
        references tenant (id) on delete restrict,
    constraint shift_orphan_op_tenant_id_device_id_fkey foreign key (tenant_id, device_id)
        references device (tenant_id, id) on delete restrict,
    constraint shift_orphan_op_tenant_id_outlet_id_fkey foreign key (tenant_id, outlet_id)
        references outlet (tenant_id, id) on delete restrict,
    constraint shift_orphan_op_op_type_check check (op_type in ('shift.close', 'cash_movement.create')),
    constraint shift_orphan_op_reason_check check (reason = 'E-150010')
);

-- The open of a shift looks for what arrived before it.
create index shift_orphan_op_tenant_id_shift_id_idx on shift_orphan_op (tenant_id, shift_id);

alter table shift_orphan_op enable row level security;
alter table shift_orphan_op force row level security;

create policy tenant_isolation on shift_orphan_op
    using (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid)
    with check (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid);

grant select, insert (tenant_id, op_id, device_id, outlet_id, shift_id, op_type, payload)
    on shift_orphan_op to lumio_app;
