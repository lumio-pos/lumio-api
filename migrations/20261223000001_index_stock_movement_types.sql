-- The ledger filtered by a type other than a sale. Almost every row is a sale, so without this a
-- type with few rows reads the whole ledger of the outlet.
create index stock_movement_tenant_id_outlet_id_type_occurred_at_id_idx
    on stock_movement (tenant_id, outlet_id, type, occurred_at, id)
    where type <> 'sale';
