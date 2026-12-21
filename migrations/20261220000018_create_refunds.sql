-- Refunds made in the back office (docs/contract/sales-refunds.md, "createRefund"). A refund is
-- written once and never changed or deleted, and it moves the refund counters of the sale lines,
-- the status of the sale, the stock ledger and, for cash, the shift. A refund is made online, so
-- unlike a sale it holds foreign keys and checks: the database refuses a refund that the code
-- should never write.

create table refund (
    tenant_id uuid not null,
    -- Made by the client.
    id uuid not null,
    sale_id uuid not null,
    -- The outlet of the sale.
    outlet_id uuid not null,
    -- Of the refund, not of the sale. Worked out from the server clock when the refund is made.
    business_date date not null,
    created_at timestamptz not null,
    reason text not null,
    note text,
    tender_id uuid not null,
    -- The kind of the tender at the refund. A kind never changes, so this never goes stale.
    kind text not null,
    reference_number text,
    -- Rupiah. A refund of free lines pays back 0.
    total_amount bigint not null,
    -- The tax inside total_amount.
    tax_amount bigint not null,
    staff_id uuid not null,
    staff_name text not null,
    shift_id uuid,
    -- Null until a cashier device can refund.
    device_id uuid,
    create_hash bytea not null,
    constraint refund_pkey primary key (tenant_id, id),
    constraint refund_tenant_id_fkey foreign key (tenant_id)
        references tenant (id) on delete restrict,
    constraint refund_tenant_id_sale_id_fkey foreign key (tenant_id, sale_id)
        references sale (tenant_id, id) on delete restrict,
    constraint refund_tenant_id_outlet_id_fkey foreign key (tenant_id, outlet_id)
        references outlet (tenant_id, id) on delete restrict,
    constraint refund_tenant_id_tender_id_fkey foreign key (tenant_id, tender_id)
        references tender (tenant_id, id) on delete restrict,
    constraint refund_tenant_id_staff_id_fkey foreign key (tenant_id, staff_id)
        references staff (tenant_id, id) on delete restrict,
    constraint refund_tenant_id_shift_id_fkey foreign key (tenant_id, shift_id)
        references shift (tenant_id, id) on delete restrict,
    constraint refund_tenant_id_device_id_fkey foreign key (tenant_id, device_id)
        references device (tenant_id, id) on delete restrict,
    constraint refund_reason_check check (
        reason in ('customer_returned', 'wrong_item', 'quality_issue', 'cashier_error', 'other')
    ),
    constraint refund_note_check check (reason <> 'other' or note is not null),
    constraint refund_note_length_check check (char_length(note) between 1 and 500),
    constraint refund_reference_number_check check (char_length(reference_number) between 1 and 64),
    constraint refund_kind_check
        check (kind in ('cash', 'edc_card', 'edc_qris', 'static_qris', 'bank_transfer')),
    -- The cash leaves a shift.
    constraint refund_cash_shift_check check (kind <> 'cash' or shift_id is not null),
    constraint refund_total_amount_check check (total_amount >= 0),
    constraint refund_tax_amount_check check (tax_amount between 0 and total_amount),
    constraint refund_create_hash_check check (length(create_hash) = 32)
);

-- The list of refunds of an outlet, and the page of a caller who works in every outlet, which has
-- no outlet in the filter.
create index refund_tenant_id_outlet_id_created_at_id_idx
    on refund (tenant_id, outlet_id, created_at, id);
create index refund_tenant_id_created_at_id_idx on refund (tenant_id, created_at, id);
-- The refunds of a sale, which getSale shows and the list filters on.
create index refund_tenant_id_sale_id_idx on refund (tenant_id, sale_id);
-- The refunds of a shift, for the totals of its tenders.
create index refund_tenant_id_shift_id_idx on refund (tenant_id, shift_id) where shift_id is not null;

alter table refund enable row level security;
alter table refund force row level security;

create policy tenant_isolation on refund
    using (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid)
    with check (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid);

grant select, insert (tenant_id, id, sale_id, outlet_id, business_date, created_at, reason, note,
                      tender_id, kind, reference_number, total_amount, tax_amount, staff_id,
                      staff_name, shift_id, device_id, create_hash)
    on refund to lumio_app;

-- One row for each sale line a refund names. The item name is not copied: it is read from the
-- sale line, which never changes.
create table refund_line (
    tenant_id uuid not null,
    refund_id uuid not null,
    sale_id uuid not null,
    sale_line_id uuid not null,
    quantity integer not null,
    amount bigint not null,
    -- The tax inside amount.
    tax_amount bigint not null,
    stock_action text not null,
    -- Ten-thousandths of a rupiah, the sum of the cost of the stock rows of the line. Null when
    -- the sale line moved no stock.
    cost_e4 bigint,
    constraint refund_line_pkey primary key (tenant_id, refund_id, sale_line_id),
    constraint refund_line_tenant_id_refund_id_fkey foreign key (tenant_id, refund_id)
        references refund (tenant_id, id) on delete restrict,
    constraint refund_line_tenant_id_sale_id_sale_line_id_fkey
        foreign key (tenant_id, sale_id, sale_line_id)
        references sale_line (tenant_id, sale_id, id) on delete restrict,
    constraint refund_line_quantity_check check (quantity >= 1),
    constraint refund_line_amount_check check (amount >= 0),
    constraint refund_line_tax_amount_check check (tax_amount between 0 and amount),
    constraint refund_line_stock_action_check check (stock_action in ('return_to_stock', 'waste')),
    constraint refund_line_cost_e4_check check (cost_e4 >= 0)
);

alter table refund_line enable row level security;
alter table refund_line force row level security;

create policy tenant_isolation on refund_line
    using (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid)
    with check (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid);

grant select, insert (tenant_id, refund_id, sale_id, sale_line_id, quantity, amount, tax_amount,
                      stock_action, cost_e4)
    on refund_line to lumio_app;

-- What a refund adds to a sale: the refunded quantity and amount of a line never pass what the
-- line sold, and the status of the sale follows them.
alter table sale_line
    add constraint sale_line_refunded_quantity_limit_check
        check (refunded_quantity <= greatest(quantity, 0)),
    add constraint sale_line_refunded_amount_limit_check
        check (refunded_amount <= greatest(total_amount, 0));

grant update (refunded_quantity, refunded_amount) on sale_line to lumio_app;
grant update (status) on sale to lumio_app;

-- A cash refund pays out of the open shift that the refund names, as a pay-out does.
grant update (cash_refunds) on shift to lumio_app;

-- The rows of the stock ledger that a refund writes name it. A refund returns an item once for each
-- line, as a sale takes it out once, so a bug that writes a row twice fails here.
alter table stock_movement
    add constraint stock_movement_tenant_id_refund_id_fkey foreign key (tenant_id, refund_id)
        references refund (tenant_id, id) on delete restrict,
    add constraint stock_movement_refund_check check (
        (refund_id is not null)
            = (type = 'refund_return' or (type = 'waste' and reason is not distinct from 'refund'))
    ),
    add constraint stock_movement_refund_sale_line_check check (
        refund_id is null or (sale_id is not null and sale_line_id is not null)
    ),
    add constraint stock_movement_refund_return_check check (
        type <> 'refund_return' or quantity_delta_milli > 0
    );

create unique index stock_movement_tenant_id_refund_id_sale_line_id_item_id_key
    on stock_movement (tenant_id, refund_id, sale_line_id, item_id)
    where refund_id is not null;
