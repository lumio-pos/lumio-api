-- The sales and refunds list of exportReport reads its rows by business date, outlet and time. The
-- existing sale index has the outlet before the date, so it cannot give that order across the
-- outlets of a range, and every chunk would sort every row left in it.
create index sale_tenant_id_business_date_outlet_id_sold_at_id_idx
    on sale (tenant_id, business_date, outlet_id, sold_at, id);
-- The refunds are dated by their own business date, which no index had. They are few, so the
-- index costs little on a write.
create index refund_tenant_id_business_date_outlet_id_created_at_id_idx
    on refund (tenant_id, business_date, outlet_id, created_at, id);
