-- The rollups behind the sales reports (docs/contract/reports-owner-app.md). A sale adds itself to
-- the row of its outlet and business date when the server stores it, and a refund adds itself to
-- the row of its own business date, so a report reads a few rows and never scans the sales. The
-- tables start empty: nothing was deployed before they existed, so there is nothing to backfill.
--
-- Each table is written by one statement per sale, and a sale never changes, so a row only grows.
-- The leftover room in each page lets that update stay in the page.

-- One row for an outlet and a business date. A refund is counted on its own date, so a date with a
-- refund and no sale has a row with a count of 0.
create table daily_sales_rollup (
    tenant_id uuid not null,
    business_date date not null,
    outlet_id uuid not null,
    sales_count bigint not null default 0,
    -- Rupiah, the sums of the stored sales as the tills sent them. A flagged sale can hold a
    -- negative amount, so these have no check.
    items_amount bigint not null default 0,
    discount_amount bigint not null default 0,
    tax_amount bigint not null default 0,
    total_amount bigint not null default 0,
    -- Rupiah paid back, and the tax inside it. A refund is never negative.
    refund_amount bigint not null default 0,
    refund_tax_amount bigint not null default 0,
    -- The order of the key is the order of the report, so a range of dates is one index scan.
    constraint daily_sales_rollup_pkey primary key (tenant_id, business_date, outlet_id),
    constraint daily_sales_rollup_tenant_id_fkey foreign key (tenant_id)
        references tenant (id) on delete restrict,
    constraint daily_sales_rollup_tenant_id_outlet_id_fkey foreign key (tenant_id, outlet_id)
        references outlet (tenant_id, id) on delete restrict,
    constraint daily_sales_rollup_sales_count_check check (sales_count >= 0),
    constraint daily_sales_rollup_refund_amount_check check (refund_amount >= 0),
    constraint daily_sales_rollup_refund_tax_amount_check check (refund_tax_amount >= 0)
) with (fillfactor = 70);

alter table daily_sales_rollup enable row level security;
alter table daily_sales_rollup force row level security;

create policy tenant_isolation on daily_sales_rollup
    using (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid)
    with check (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid);

-- No delete: a row is the sum of sales that are never deleted.
grant select, insert on daily_sales_rollup to lumio_app;
grant update (sales_count, items_amount, discount_amount, tax_amount, total_amount,
              refund_amount, refund_tax_amount)
    on daily_sales_rollup to lumio_app;

-- One row for an item, an outlet and a business date. The sale lines carry no key on the item, so
-- neither does this table: a sale of an item that the catalogue does not know is still counted.
create table daily_item_sales_rollup (
    tenant_id uuid not null,
    business_date date not null,
    outlet_id uuid not null,
    item_id uuid not null,
    -- As the till sent it on the latest sale stored that day, so a rename shows from its day on.
    item_name text not null,
    -- Units sold. A flagged sale can hold a quantity of 0 or less.
    quantity bigint not null default 0,
    -- Rupiah before discounts, and the discounts, with the sums of the sale lines.
    items_amount bigint not null default 0,
    discount_amount bigint not null default 0,
    constraint daily_item_sales_rollup_pkey
        primary key (tenant_id, business_date, outlet_id, item_id),
    constraint daily_item_sales_rollup_tenant_id_fkey foreign key (tenant_id)
        references tenant (id) on delete restrict,
    constraint daily_item_sales_rollup_tenant_id_outlet_id_fkey foreign key (tenant_id, outlet_id)
        references outlet (tenant_id, id) on delete restrict
) with (fillfactor = 70);

alter table daily_item_sales_rollup enable row level security;
alter table daily_item_sales_rollup force row level security;

create policy tenant_isolation on daily_item_sales_rollup
    using (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid)
    with check (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid);

grant select, insert on daily_item_sales_rollup to lumio_app;
grant update (item_name, quantity, items_amount, discount_amount)
    on daily_item_sales_rollup to lumio_app;
