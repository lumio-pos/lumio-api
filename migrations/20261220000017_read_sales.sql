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
create index sale_tenant_id_outlet_id_business_date_idx
    on sale (tenant_id, outlet_id, business_date);
-- A receipt number is held to 64 characters. It names one sale in practice, so the filter needs no
-- outlet in front of it.
create index sale_tenant_id_receipt_number_idx on sale (tenant_id, receipt_number);
