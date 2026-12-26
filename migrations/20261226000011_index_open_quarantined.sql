-- While the indexes are built, a push that sets an operation aside waits, and every other push goes
-- on.

-- The two lookups of identity_solve_quarantined, over the open rows that it can solve. Only these are
-- in the indexes, so a till that sends one id again and again as a clash slows no push.
-- The one on the record is made last: on a table that was empty at its last analyze both cost the
-- same for that lookup, and PostgreSQL then takes the newest.
create index sync_quarantine_open_op_idx on sync_quarantine (tenant_id, op_id)
    where solved_at is null and outlet_id is not null and code <> 'E-200004';
create index sync_quarantine_open_record_idx on sync_quarantine (tenant_id, record_id, op_type)
    where solved_at is null and outlet_id is not null and code <> 'E-200004'
        and record_id is not null;

-- The count and the pages of the failed operations of a till on the console.
create index sync_quarantine_open_device_idx
    on sync_quarantine (tenant_id, device_id, received_at desc, id desc)
    where solved_at is null;

alter table sync_quarantine validate constraint sync_quarantine_op_type_check;
