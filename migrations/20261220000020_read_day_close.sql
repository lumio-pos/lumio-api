-- The reads of the shift report and the day close (docs/contract/shifts-till-close.md). Every day
-- close read starts from the shifts of one outlet and one business date, and the 93-day list
-- repeats it for each day, so the shifts get the index of that key.
create index shift_tenant_id_outlet_id_business_date_idx
    on shift (tenant_id, outlet_id, business_date);

-- The day close counts the operations of an outlet that the server set aside. The app reads the
-- counts, never the operation: the column of the operation stays out of the grant, so a read of
-- the whole row is still refused.
grant select (tenant_id, outlet_id, op_created_at, received_at) on sync_quarantine to lumio_app;
