-- The stock of an item in an outlet and the ledger of every change to it
-- (docs/contract/stock.md). A quantity is whole thousandths of the unit of the item, as in the
-- recipes, and a cost is rupiah times 10 000, so the code adds, multiplies and compares exact
-- integers and no decimal crate or NUMERIC column is needed. The tables start empty, and stock
-- reaches no device, so nothing needs a sync stamp.

-- What is on hand of one item in one outlet. A row is made when the item first has a movement or a
-- threshold, and it is never deleted. Every writer locks it with `select ... for update` in
-- ascending order of item, so two writers of the same items never wait on each other in a cycle.
create table stock_level (
    tenant_id uuid not null,
    outlet_id uuid not null,
    item_id uuid not null,
    -- Thousandths of the unit. Negative is allowed: a sale is never refused for stock.
    on_hand_milli bigint not null default 0,
    -- Moving-average cost per unit in ten-thousandths of a rupiah. 0 before the first receipt.
    average_cost_e4 bigint not null default 0,
    -- Thousandths of the unit. Null means no alert level.
    low_stock_threshold_milli bigint,
    -- One definition for the read, the filter and the alert. `stored` is written because
    -- PostgreSQL 18 makes a generated column virtual by default.
    is_negative boolean not null generated always as (on_hand_milli < 0) stored,
    is_low boolean not null generated always as (
        low_stock_threshold_milli is not null and on_hand_milli <= low_stock_threshold_milli
    ) stored,
    updated_at timestamptz not null default now(),
    constraint stock_level_pkey primary key (tenant_id, outlet_id, item_id),
    constraint stock_level_tenant_id_outlet_id_fkey foreign key (tenant_id, outlet_id)
        references outlet (tenant_id, id) on delete restrict,
    constraint stock_level_tenant_id_item_id_fkey foreign key (tenant_id, item_id)
        references item (tenant_id, id) on delete restrict,
    -- 15 digits: the 12 of a single quantity and room for the sum of many of them.
    constraint stock_level_on_hand_milli_check
        check (on_hand_milli between -999999999999999 and 999999999999999),
    constraint stock_level_average_cost_e4_check
        check (average_cost_e4 between 0 and 9999999999999),
    constraint stock_level_low_stock_threshold_milli_check
        check (low_stock_threshold_milli between 0 and 999999999999)
);

-- The list of low and negative items of the tenant reads these rows only.
create index stock_level_tenant_id_outlet_id_alert_idx on stock_level (tenant_id, outlet_id)
    where is_low or is_negative;

-- The condition names the columns because a whole-row comparison is refused on a table with
-- generated columns.
create trigger stock_level_set_updated_at
    before update on stock_level
    for each row
    when (old.on_hand_milli is distinct from new.on_hand_milli
          or old.average_cost_e4 is distinct from new.average_cost_e4
          or old.low_stock_threshold_milli is distinct from new.low_stock_threshold_milli)
    execute function set_updated_at();

alter table stock_level enable row level security;
alter table stock_level force row level security;

create policy tenant_isolation on stock_level
    using (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid)
    with check (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid);

-- A level starts at zero, and the writes that change it name the columns they own. The generated
-- columns follow on their own.
grant select, insert (tenant_id, outlet_id, item_id) on stock_level to lumio_app;
grant update (on_hand_milli, average_cost_e4, low_stock_threshold_milli) on stock_level to lumio_app;

-- One receipt of goods. It is only the anchor of a repeat: the movements carry the reference and
-- the note, so a movement is complete without a join.
create table stock_receipt (
    tenant_id uuid not null,
    -- Made by the client.
    id uuid not null,
    outlet_id uuid not null,
    staff_id uuid not null,
    -- SHA-256 of the fields of the create request, so a repeat of it can be told from a reused id.
    create_hash bytea not null,
    created_at timestamptz not null default now(),
    constraint stock_receipt_pkey primary key (tenant_id, id),
    constraint stock_receipt_tenant_id_outlet_id_fkey foreign key (tenant_id, outlet_id)
        references outlet (tenant_id, id) on delete restrict,
    constraint stock_receipt_tenant_id_staff_id_fkey foreign key (tenant_id, staff_id)
        references staff (tenant_id, id) on delete restrict,
    constraint stock_receipt_create_hash_check check (length(create_hash) = 32)
);

alter table stock_receipt enable row level security;
alter table stock_receipt force row level security;

create policy tenant_isolation on stock_receipt
    using (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid)
    with check (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid);

grant select, insert (tenant_id, id, outlet_id, staff_id, create_hash) on stock_receipt to lumio_app;

-- The ledger. A row is never changed or deleted, so the app role has no update and no delete.
create table stock_movement (
    tenant_id uuid not null,
    -- Made by the server for a goods receipt and a sale, and by the client for an adjustment and a
    -- waste entry.
    id uuid not null default uuidv7(),
    outlet_id uuid not null,
    item_id uuid not null,
    type text not null,
    reason text,
    -- Thousandths of the unit, signed.
    quantity_delta_milli bigint not null,
    -- Only on the waste row that a refund writes: the quantity that was lost.
    wasted_quantity_milli bigint,
    -- Ten-thousandths of a rupiah per unit: the price paid for goods in, the average at the time
    -- for the others.
    unit_cost_e4 bigint not null,
    average_cost_after_e4 bigint not null,
    is_negative_after boolean not null,
    note text,
    reference text,
    -- The receipt, or later the count, that wrote the row.
    document_id uuid,
    -- Written by the sale and the refund that come with their own issues, which add the keys.
    sale_id uuid,
    sale_line_id uuid,
    recipe_version_id uuid,
    refund_id uuid,
    staff_id uuid,
    occurred_at timestamptz not null,
    -- Worked out once from occurred_at, so a later change of the cut-off never moves a row.
    business_date date not null,
    created_at timestamptz not null default now(),
    -- Of an adjustment and a waste entry, so a repeat of the create can be told from a reused id.
    -- A goods receipt keeps its hash on stock_receipt.
    create_hash bytea,
    constraint stock_movement_pkey primary key (tenant_id, id),
    -- A movement always has its level.
    constraint stock_movement_tenant_id_outlet_id_item_id_fkey
        foreign key (tenant_id, outlet_id, item_id)
        references stock_level (tenant_id, outlet_id, item_id) on delete restrict,
    constraint stock_movement_tenant_id_staff_id_fkey foreign key (tenant_id, staff_id)
        references staff (tenant_id, id) on delete restrict,
    constraint stock_movement_type_check
        check (type in ('sale', 'refund_return', 'goods_in', 'adjustment', 'waste', 'count')),
    constraint stock_movement_reason_check
        check (reason in ('expired', 'spoiled', 'damaged', 'mistake', 'staff_meal',
                          'opening_balance', 'correction', 'refund', 'other')),
    -- A reason belongs to an adjustment or a waste entry and to no other type.
    constraint stock_movement_type_reason_check check (
        case type
            when 'adjustment' then reason is not null
                and reason in ('opening_balance', 'correction', 'other')
            when 'waste' then reason is not null
                and reason in ('expired', 'spoiled', 'damaged', 'mistake', 'staff_meal',
                               'refund', 'other')
            else reason is null
        end
    ),
    constraint stock_movement_note_check check (
        reason is distinct from 'other' or (note is not null and btrim(note) <> '')
    ),
    constraint stock_movement_note_length_check check (char_length(note) between 1 and 500),
    constraint stock_movement_reference_check check (char_length(reference) between 1 and 100),
    constraint stock_movement_quantity_delta_milli_check
        check (quantity_delta_milli between -999999999999 and 999999999999),
    -- Only the waste row of a refund moves nothing: the sale took the goods out already.
    constraint stock_movement_delta_check check (
        quantity_delta_milli <> 0 or (type = 'waste' and reason is not distinct from 'refund')
    ),
    constraint stock_movement_goods_in_check check (type <> 'goods_in' or quantity_delta_milli > 0),
    constraint stock_movement_waste_check check (
        type <> 'waste'
        or case when reason = 'refund' then quantity_delta_milli = 0 else quantity_delta_milli < 0 end
    ),
    constraint stock_movement_wasted_quantity_milli_check check (
        (wasted_quantity_milli is not null)
            = (type = 'waste' and reason is not distinct from 'refund')
        and (wasted_quantity_milli is null
             or wasted_quantity_milli between 1 and 999999999999)
    ),
    constraint stock_movement_unit_cost_e4_check
        check (unit_cost_e4 between 0 and 9999999999999),
    constraint stock_movement_average_cost_after_e4_check
        check (average_cost_after_e4 between 0 and 9999999999999),
    constraint stock_movement_create_hash_check check (length(create_hash) = 32)
);

-- The ledger of an outlet in time order, which is the order the list reads, and the ledger of one
-- item.
create index stock_movement_tenant_id_outlet_id_occurred_at_id_idx
    on stock_movement (tenant_id, outlet_id, occurred_at, id);
create index stock_movement_tenant_id_outlet_id_item_id_occurred_at_id_idx
    on stock_movement (tenant_id, outlet_id, item_id, occurred_at, id);
-- The movements of one receipt, for the answer to a repeat.
create index stock_movement_tenant_id_document_id_idx on stock_movement (tenant_id, document_id)
    where document_id is not null;

alter table stock_movement enable row level security;
alter table stock_movement force row level security;

create policy tenant_isolation on stock_movement
    using (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid)
    with check (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid);

grant select, insert (tenant_id, id, outlet_id, item_id, type, reason, quantity_delta_milli,
                      wasted_quantity_milli, unit_cost_e4, average_cost_after_e4,
                      is_negative_after, note, reference, document_id, sale_id, sale_line_id,
                      recipe_version_id, refund_id, staff_id, occurred_at, business_date,
                      create_hash)
    on stock_movement to lumio_app;
