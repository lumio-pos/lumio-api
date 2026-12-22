-- `deleteStaff` checks every key that points at the profile. These three had no index, so each
-- delete read every row of the tenant in the table.
create index stock_movement_tenant_id_staff_id_idx on stock_movement (tenant_id, staff_id)
    where staff_id is not null;
create index refund_tenant_id_staff_id_idx on refund (tenant_id, staff_id);
create index audit_event_tenant_id_actor_staff_id_idx on audit_event (tenant_id, actor_staff_id)
    where actor_staff_id is not null;
