-- The stock count (docs/contract/stock.md). A count is one submit and final: a header and one line
-- per counted item, both written once and never changed, so the app role has no update and no
-- delete on them. The difference of a line is fixed when the count is applied, and a sale that
-- syncs later does not move it. Quantities are thousandths of the unit and costs are
-- ten-thousandths of a rupiah, as in the ledger.

create table stock_count (
    tenant_id uuid not null,
    -- Made by the client.
    id uuid not null,
    outlet_id uuid not null,
    name display_name,
    counted_by uuid not null,
    -- The time of the `count` movements the count wrote, from the clock of the server.
    counted_at timestamptz not null,
    -- Worked out once from counted_at, so a later change of the cut-off never moves a count.
    business_date date not null,
    -- The sum of the rounded difference cost of the lines. Kept, so a list shows it without
    -- reading up to 500 lines of each count.
    total_difference_cost_e4 bigint not null,
    -- Devices that still held unsent operations of the outlet when the count was applied.
    pending_device_count integer not null,
    -- SHA-256 of the fields of the create request, so a repeat of it can be told from a reused id.
    create_hash bytea not null,
    created_at timestamptz not null default now(),
    constraint stock_count_pkey primary key (tenant_id, id),
    constraint stock_count_tenant_id_outlet_id_fkey foreign key (tenant_id, outlet_id)
        references outlet (tenant_id, id) on delete restrict,
    constraint stock_count_tenant_id_counted_by_fkey foreign key (tenant_id, counted_by)
        references staff (tenant_id, id) on delete restrict,
    constraint stock_count_name_check check (char_length(name) between 1 and 100),
    constraint stock_count_pending_device_count_check check (pending_device_count >= 0),
    constraint stock_count_create_hash_check check (length(create_hash) = 32)
);

-- The counts of an outlet newest first, which is the order the list reads.
create index stock_count_tenant_id_outlet_id_counted_at_id_idx
    on stock_count (tenant_id, outlet_id, counted_at, id);

alter table stock_count enable row level security;
alter table stock_count force row level security;

create policy tenant_isolation on stock_count
    using (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid)
    with check (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid);

grant select, insert (tenant_id, id, outlet_id, name, counted_by, counted_at, business_date,
                      total_difference_cost_e4, pending_device_count, create_hash)
    on stock_count to lumio_app;

create table stock_count_line (
    tenant_id uuid not null,
    stock_count_id uuid not null,
    item_id uuid not null,
    -- The name when the count was made: the item can be renamed later.
    item_name display_name not null,
    -- What was on hand when the count was applied, below 0 when more was sold than recorded.
    expected_milli bigint not null,
    counted_milli bigint not null,
    difference_milli bigint not null,
    difference_cost_e4 bigint not null,
    -- The `count` movement of the difference. Null when the difference is 0, which writes none.
    movement_id uuid,
    constraint stock_count_line_pkey primary key (tenant_id, stock_count_id, item_id),
    constraint stock_count_line_tenant_id_stock_count_id_fkey foreign key (tenant_id, stock_count_id)
        references stock_count (tenant_id, id) on delete restrict,
    constraint stock_count_line_tenant_id_item_id_fkey foreign key (tenant_id, item_id)
        references item (tenant_id, id) on delete restrict,
    constraint stock_count_line_tenant_id_movement_id_fkey foreign key (tenant_id, movement_id)
        references stock_movement (tenant_id, id) on delete restrict,
    constraint stock_count_line_item_name_check check (char_length(item_name) between 1 and 120),
    constraint stock_count_line_counted_milli_check
        check (counted_milli between 0 and 999999999999),
    -- The size of a movement, which is what a non-zero difference becomes. With a counted quantity
    -- of at most 12 digits it also bounds what was expected.
    constraint stock_count_line_difference_milli_check check (
        difference_milli = counted_milli - expected_milli
        and difference_milli between -999999999999 and 999999999999
    ),
    constraint stock_count_line_movement_id_check check ((difference_milli = 0) = (movement_id is null))
);

alter table stock_count_line enable row level security;
alter table stock_count_line force row level security;

create policy tenant_isolation on stock_count_line
    using (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid)
    with check (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid);

grant select, insert (tenant_id, stock_count_id, item_id, item_name, expected_milli, counted_milli,
                      difference_milli, difference_cost_e4, movement_id)
    on stock_count_line to lumio_app;

-- A count movement names its count, which `stock_count_line.movement_id` points back at. The
-- other rules of the type, a non-zero change and no reason, are in the checks of the ledger.
alter table stock_movement
    add constraint stock_movement_count_check check (type <> 'count' or document_id is not null);

-- The unsent operations a till reported on its last push. The count reads it to warn that a sale
-- made before the count and synced after it is deducted after it.
alter table device
    add column last_pending_operation_count integer not null default 0,
    add constraint device_last_pending_operation_count_check
        check (last_pending_operation_count >= 0);

grant update (last_pending_operation_count) on device to lumio_app;
