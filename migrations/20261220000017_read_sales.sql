-- The reads of sales (listSales and getSale): what a line shows of its refunds, and the indexes
-- that the list filters walk. The refund columns exist before the refunds do, so a sale is read
-- from its rows and not from a literal. A refund adds the update grant on them and on
-- sale.status, and takes the running amount of a line under the lock of its row.
alter table sale_line
    add column refunded_quantity integer not null default 0,
    add column refunded_amount bigint not null default 0,
    add constraint sale_line_refunded_quantity_check check (refunded_quantity >= 0),
    add constraint sale_line_refunded_amount_check check (refunded_amount >= 0);

-- The newest page of a caller who works in every outlet: no outlet in the filter, so without it
-- the page would sort every sale of the tenant.
create index sale_tenant_id_sold_at_id_idx on sale (tenant_id, sold_at, id);
-- The page of one outlet, which is every page of a till, and the filters that follow the order.
create index sale_tenant_id_outlet_id_sold_at_id_idx on sale (tenant_id, outlet_id, sold_at, id);
-- Serves the day close and the reports, which read one business date of one outlet. A range of
-- dates with the newest page first is served by the index above, which the planner prefers.
create index sale_tenant_id_outlet_id_business_date_idx
    on sale (tenant_id, outlet_id, business_date);
-- The order number ignoring case. The row-level security policy runs before a function that is not
-- leakproof, such as lower, so an index on lower(order_number) is never used. A column that holds
-- the lower case text is compared with a plain equals, which is leakproof, and it lets the index
-- work. An order number is kept up to 1000 characters and a btree entry holds about 2700 bytes, so
-- the column holds the first 64 characters, and the filter compares the whole number after it.
alter table sale
    add column order_number_key text generated always as (lower(left(order_number, 64))) stored;
create index sale_tenant_id_outlet_id_order_number_key_idx
    on sale (tenant_id, outlet_id, order_number_key);
-- A receipt number is held to 64 characters. It names one sale in practice, so the filter needs no
-- outlet in front of it.
create index sale_tenant_id_receipt_number_idx on sale (tenant_id, receipt_number);
