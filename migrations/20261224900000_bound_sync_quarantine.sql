-- What the ingest reads to keep a repeated operation once and to hold a tenant to a budget of
-- quarantined operations (docs/contract/sync.md, "pushOperations", Quarantine budget).
alter table sync_quarantine
    -- The hash of sync_operation.payload_hash. Null for a row written before this column existed, or
    -- by the binary before it after a rollback, and such a row matches no repeat.
    add column payload_hash bytea,
    -- What the row counts for in the budget: the size of the operation before compression, and
    -- 1 KiB for the rest of the row and its index entries. The app measures the jsonb and never its
    -- text, which writes a number such as 1e300 out in full. The default is for the rows that the
    -- binary before this column writes.
    add column stored_bytes integer not null default 1024,
    add constraint sync_quarantine_payload_hash_check check (length(payload_hash) = 32),
    add constraint sync_quarantine_stored_bytes_check check (stored_bytes >= 1024);

-- The repeat of an operation. All of its key is in the index, so a lookup reads no other row. It
-- leads with the columns of the index it replaces, which served the foreign key to device.
create index sync_quarantine_repeat_idx
    on sync_quarantine (tenant_id, device_id, op_id, sequence, payload_hash, created_epoch);
drop index sync_quarantine_tenant_id_device_id_idx;

-- The bytes of the last 24 hours, read from the index alone.
create index sync_quarantine_tenant_id_received_at_idx
    on sync_quarantine (tenant_id, received_at) include (stored_bytes);

-- The operation itself and its code stay unreadable for the app.
grant select (device_id, created_epoch, sequence, op_id, payload_hash, stored_bytes)
    on sync_quarantine to lumio_app;
grant insert (payload_hash, stored_bytes) on sync_quarantine to lumio_app;
