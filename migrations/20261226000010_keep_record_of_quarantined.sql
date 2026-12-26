-- What the list of failed operations needs beside the operation itself (docs/contract/platform.md,
-- "Failed operations"). A row from before this file has none of it.
--
-- The three files 10 to 12 have a transaction each, because this one locks sync_quarantine against
-- everything. It reads no row, so it holds that lock for an instant.
alter table sync_quarantine
    -- The path of the field that the server could not take, null when it is the whole operation.
    add column field text,
    -- The type as sent, kept only when it is short and clean text.
    add column op_type text,
    -- The id of the sale, shift, movement or refund that the operation names, null when it names
    -- none or the id cannot be read.
    add column record_id uuid,
    -- When the server applied the same operation or record after all.
    add column solved_at timestamptz,
    -- The next file checks the rows that exist, under a lock that lets a push insert.
    add constraint sync_quarantine_op_type_check check (char_length(op_type) <= 64) not valid;

-- Not solved_at, which only identity_solve_quarantined writes.
grant insert (field, op_type, record_id) on sync_quarantine to lumio_app;
