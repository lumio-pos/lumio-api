-- The sales and refunds list of exportReport (docs/contract/reports-owner-app.md). It reads the
-- lines of sales and refunds, not a rollup, in chunks by key: business date, outlet, time, and
-- then the ids. These indexes are in that order, so each chunk is a range scan that stops at its
-- limit. The sale index that has the outlet before the date cannot give that order across the
-- outlets of a range, so every chunk would sort every row left in the range.
create index sale_tenant_id_business_date_outlet_id_sold_at_id_idx
    on sale (tenant_id, business_date, outlet_id, sold_at, id);
-- The refunds are dated by their own business date, which no index had. They are few, so the
-- index costs little on a write.
create index refund_tenant_id_business_date_outlet_id_created_at_id_idx
    on refund (tenant_id, business_date, outlet_id, created_at, id);
