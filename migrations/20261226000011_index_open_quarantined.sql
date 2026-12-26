-- The two lookups of identity_solve_quarantined, over the open rows that it can solve. Only these are
-- in the indexes, so a till that sends one id again and again as a clash slows no push. While they
-- are built, a push that sets an operation aside waits, and every other push goes on.
create index sync_quarantine_open_record_idx on sync_quarantine (tenant_id, record_id)
    where solved_at is null and outlet_id is not null and code <> 'E-200004'
        and record_id is not null;
create index sync_quarantine_open_op_idx on sync_quarantine (tenant_id, op_id)
    where solved_at is null and outlet_id is not null and code <> 'E-200004';

alter table sync_quarantine validate constraint sync_quarantine_op_type_check;
