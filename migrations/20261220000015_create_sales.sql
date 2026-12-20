-- Paid sales as the cashier devices push them (docs/contract/sync.md, "SaleCreatePayload"). A sale
-- is a fact that already happened, so these tables hold no foreign key on an item, a tender, a
-- staff member, a shift, a modifier, a discount or a recipe version, and no check on an amount or
-- a text: the catalogue moves on after the till sold, and the database never refuses a sale the
-- till sends. The server flags the ones that look wrong. Rows are written once and never changed,
-- so the app role has no update and no delete here, except for the cash that a sale adds to its
-- shift. A refund later changes the status of a sale and adds that one grant.

create table sale (
    tenant_id uuid not null,
    -- Made on the till.
    id uuid not null,
    -- The outlet of the enrolment the sale was made under, which is not always the outlet of the
    -- till now.
    outlet_id uuid not null,
    device_id uuid not null,
    shift_id uuid not null,
    staff_id uuid not null,
    -- The till clock.
    sold_at timestamptz not null,
    -- Worked out once from sold_at, so a later change of the cut-off never moves a sale.
    business_date date not null,
    received_at timestamptz not null default now(),
    order_number text not null,
    receipt_number text not null,
    order_note text,
    is_tax_inclusive boolean not null,
    -- Rupiah, as the till sent them.
    items_amount bigint not null,
    discount_amount bigint not null,
    tax_amount bigint not null,
    total_amount bigint not null,
    change_amount bigint not null,
    status text not null default 'paid',
    -- What the server found odd about the sale, and the codes behind it. Both are sets: a value
    -- is there once.
    flags text[] not null default '{}',
    flag_reasons text[] not null default '{}',
    -- The hash of the operation, so a sale that is pushed again under another operation id can be
    -- told from a sale id that is reused for other content.
    payload_hash bytea not null,
    constraint sale_pkey primary key (tenant_id, id),
    constraint sale_tenant_id_fkey foreign key (tenant_id)
        references tenant (id) on delete restrict,
    constraint sale_tenant_id_outlet_id_fkey foreign key (tenant_id, outlet_id)
        references outlet (tenant_id, id) on delete restrict,
    constraint sale_tenant_id_device_id_fkey foreign key (tenant_id, device_id)
        references device (tenant_id, id) on delete restrict,
    constraint sale_status_check check (status in ('paid', 'partially_refunded', 'refunded')),
    constraint sale_flags_check check (
        flags <@ array['unknown_reference', 'receipt_number_reused', 'totals_mismatch',
                       'staff_lacked_permission', 'clock_out_of_range']
    ),
    constraint sale_flag_reasons_check check (
        flag_reasons <@ array['E-150010', 'E-400009', 'E-400010', 'E-400011', 'E-400012', 'E-400013']
    ),
    constraint sale_payload_hash_check check (length(payload_hash) = 32)
);

-- The check for a receipt number that the same till used before. The read of a sale keeps the
-- number to 64 characters, so an entry is far below the size limit of a btree entry.
create index sale_tenant_id_device_id_receipt_number_idx
    on sale (tenant_id, device_id, receipt_number);
-- The sales of a shift: the open of a shift adds the cash of the sales that came before it.
create index sale_tenant_id_shift_id_idx on sale (tenant_id, shift_id);

alter table sale enable row level security;
alter table sale force row level security;

create policy tenant_isolation on sale
    using (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid)
    with check (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid);

-- The server sets the time it arrived and the status.
grant select, insert (tenant_id, id, outlet_id, device_id, shift_id, staff_id, sold_at,
                      business_date, order_number, receipt_number, order_note, is_tax_inclusive,
                      items_amount, discount_amount, tax_amount, total_amount, change_amount,
                      flags, flag_reasons, payload_hash)
    on sale to lumio_app;

-- A line id is unique inside its sale and no further, because a cloned till sends the ids of the
-- lines it made before.
create table sale_line (
    tenant_id uuid not null,
    sale_id uuid not null,
    id uuid not null,
    -- Order of the line on the receipt, as the till sent it.
    position integer not null,
    item_id uuid not null,
    -- The name, the barcode and the price at the time of sale.
    item_name text not null,
    barcode text,
    recipe_version_id uuid,
    quantity integer not null,
    list_unit_price bigint not null,
    note text,
    -- Hundredths of a percent. Null when the item carried no tax at the time of sale.
    tax_rate_bp smallint,
    line_amount bigint not null,
    net_amount bigint not null,
    total_amount bigint not null,
    constraint sale_line_pkey primary key (tenant_id, sale_id, id),
    constraint sale_line_tenant_id_sale_id_fkey foreign key (tenant_id, sale_id)
        references sale (tenant_id, id) on delete restrict
);

alter table sale_line enable row level security;
alter table sale_line force row level security;

create policy tenant_isolation on sale_line
    using (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid)
    with check (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid);

grant select, insert (tenant_id, sale_id, id, position, item_id, item_name, barcode,
                      recipe_version_id, quantity, list_unit_price, note, tax_rate_bp,
                      line_amount, net_amount, total_amount)
    on sale_line to lumio_app;

create table sale_line_modifier (
    tenant_id uuid not null,
    sale_id uuid not null,
    sale_line_id uuid not null,
    -- Place in the list of the line, which is the key, because a till can pick one option twice.
    ordinal smallint not null,
    modifier_id uuid not null,
    modifier_group_id uuid not null,
    name text not null,
    price_delta bigint not null,
    -- The deltas the till held at the sale, as [{"ingredientId", "quantity"}] with the quantity
    -- written as the API writes it. The stock area reads these and never the catalogue.
    ingredient_deltas jsonb not null,
    constraint sale_line_modifier_pkey primary key (tenant_id, sale_id, sale_line_id, ordinal),
    constraint sale_line_modifier_tenant_id_sale_id_sale_line_id_fkey
        foreign key (tenant_id, sale_id, sale_line_id)
        references sale_line (tenant_id, sale_id, id) on delete restrict
);

alter table sale_line_modifier enable row level security;
alter table sale_line_modifier force row level security;

create policy tenant_isolation on sale_line_modifier
    using (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid)
    with check (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid);

grant select, insert (tenant_id, sale_id, sale_line_id, ordinal, modifier_id, modifier_group_id,
                      name, price_delta, ingredient_deltas)
    on sale_line_modifier to lumio_app;

create table sale_line_discount (
    tenant_id uuid not null,
    sale_id uuid not null,
    sale_line_id uuid not null,
    ordinal smallint not null,
    -- Shared by the lines that carry a share of one order discount.
    application_id uuid not null,
    -- The preset a manager created, null for a manual discount.
    discount_id uuid,
    name text not null,
    kind text not null,
    scope text not null,
    origin text not null,
    -- Hundredths of a percent, up to 999.99, which is more than a smallint holds.
    percent_bp integer,
    amount bigint not null,
    reason text,
    beneficiary_staff_id uuid,
    constraint sale_line_discount_pkey primary key (tenant_id, sale_id, sale_line_id, ordinal),
    constraint sale_line_discount_tenant_id_sale_id_sale_line_id_fkey
        foreign key (tenant_id, sale_id, sale_line_id)
        references sale_line (tenant_id, sale_id, id) on delete restrict,
    constraint sale_line_discount_kind_check check (kind in ('percent', 'amount')),
    constraint sale_line_discount_scope_check check (scope in ('line', 'order')),
    constraint sale_line_discount_origin_check check (origin in ('preset', 'manual'))
);

alter table sale_line_discount enable row level security;
alter table sale_line_discount force row level security;

create policy tenant_isolation on sale_line_discount
    using (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid)
    with check (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid);

grant select, insert (tenant_id, sale_id, sale_line_id, ordinal, application_id, discount_id, name,
                      kind, scope, origin, percent_bp, amount, reason, beneficiary_staff_id)
    on sale_line_discount to lumio_app;

create table sale_tax (
    tenant_id uuid not null,
    sale_id uuid not null,
    ordinal smallint not null,
    tax_type text not null,
    -- Hundredths of a percent.
    rate_bp smallint not null,
    base_amount bigint not null,
    amount bigint not null,
    constraint sale_tax_pkey primary key (tenant_id, sale_id, ordinal),
    constraint sale_tax_tenant_id_sale_id_fkey foreign key (tenant_id, sale_id)
        references sale (tenant_id, id) on delete restrict,
    constraint sale_tax_tax_type_check check (tax_type in ('pbjt'))
);

alter table sale_tax enable row level security;
alter table sale_tax force row level security;

create policy tenant_isolation on sale_tax
    using (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid)
    with check (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid);

grant select, insert (tenant_id, sale_id, ordinal, tax_type, rate_bp, base_amount, amount)
    on sale_tax to lumio_app;

create table sale_tender (
    tenant_id uuid not null,
    sale_id uuid not null,
    -- Payment row id made on the till, unique inside its sale like a line id.
    id uuid not null,
    -- Place in the list of the sale.
    position smallint not null,
    tender_id uuid not null,
    -- The kind and the name at the time of sale.
    kind text not null,
    name text not null,
    amount bigint not null,
    tendered_amount bigint,
    reference_number text,
    -- Zero in release 1, and not in the payload.
    fee_amount bigint not null default 0,
    constraint sale_tender_pkey primary key (tenant_id, sale_id, id),
    constraint sale_tender_tenant_id_sale_id_fkey foreign key (tenant_id, sale_id)
        references sale (tenant_id, id) on delete restrict,
    constraint sale_tender_kind_check
        check (kind in ('cash', 'edc_card', 'edc_qris', 'static_qris', 'bank_transfer'))
);

alter table sale_tender enable row level security;
alter table sale_tender force row level security;

create policy tenant_isolation on sale_tender
    using (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid)
    with check (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid);

grant select, insert (tenant_id, sale_id, id, position, tender_id, kind, name, amount,
                      tendered_amount, reference_number)
    on sale_tender to lumio_app;

-- A sale adds its cash to the shift, and the open of a shift starts with the cash of the sales that
-- came before it.
grant insert (cash_sales) on shift to lumio_app;
grant update (cash_sales) on shift to lumio_app;
