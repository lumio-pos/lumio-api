-- What a cashier device pushes (docs/contract/sync.md, "pushOperations"): the record of each
-- operation the server has processed, and the operations it could not read.

-- One row per processed operation, applied or quarantined. The highest sequence of an epoch is the
-- sequence the server has acknowledged, so the data and the acknowledgement commit together, and a
-- row is written only for the next sequence, so the rows of an epoch are always 1..n with no gap.
-- An operation of an epoch that is no enrolment of the device has no row: it is not acknowledged.
create table sync_operation (
    tenant_id uuid not null,
    device_id uuid not null,
    -- The enrolment the device created the operation under, which also says the outlet it is
    -- booked to.
    created_epoch uuid not null,
    sequence bigint not null,
    op_id uuid not null,
    -- What the device sent, kept only when it is short and clean text, so a broken client cannot
    -- make an insert fail. A quarantined operation is kept whole in sync_quarantine.
    op_type text,
    op_version integer,
    -- SHA-256 of the canonical form of the operation (src/api/sync/canonical.rs). The same keys
    -- with the same hash is a replay.
    payload_hash bytea not null,
    outcome text not null,
    -- Why a quarantined operation was set aside, so a replay answers the same without reading
    -- sync_quarantine.
    code text,
    received_at timestamptz not null default now(),
    constraint sync_operation_pkey primary key (tenant_id, device_id, created_epoch, sequence),
    constraint sync_operation_tenant_id_device_id_created_epoch_fkey
        foreign key (tenant_id, device_id, created_epoch)
        references device_enrolment (tenant_id, device_id, epoch) on delete restrict,
    constraint sync_operation_sequence_check check (sequence >= 1),
    constraint sync_operation_op_type_check check (char_length(op_type) <= 64),
    constraint sync_operation_payload_hash_check check (length(payload_hash) = 32),
    constraint sync_operation_outcome_check check (outcome in ('applied', 'quarantined')),
    constraint sync_operation_code_check check (
        (outcome = 'quarantined') = (code is not null)
        and (code is null or code in ('E-200002', 'E-200003', 'E-200004'))
    )
);

-- An operation id is applied once in a tenant. A quarantined operation does not hold its id, so
-- the device may send the same id again in a form the server can read.
create unique index sync_operation_tenant_id_op_id_key on sync_operation (tenant_id, op_id)
    where outcome = 'applied';

alter table sync_operation enable row level security;
alter table sync_operation force row level security;

create policy tenant_isolation on sync_operation
    using (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid)
    with check (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid);

-- A row is never changed or removed. The purge of old rows is another issue.
grant select, insert (tenant_id, device_id, created_epoch, sequence, op_id, op_type, op_version,
                      payload_hash, outcome, code)
    on sync_operation to lumio_app;

-- An operation the server could not read, or that clashed with one it holds, as the device sent
-- it. Lumio staff read it through the alert and the logs, and the app role cannot read it back.
create table sync_quarantine (
    tenant_id uuid not null,
    id uuid not null default uuidv7(),
    device_id uuid not null,
    -- As sent: an epoch that is no enrolment of the device is quarantined too.
    created_epoch text not null,
    sequence bigint not null,
    op_id uuid not null,
    code text not null,
    -- The outlet of the enrolment of created_epoch, null when the device has no such enrolment.
    -- The count of quarantined operations of an outlet reads it.
    outlet_id uuid,
    -- The device clock of the operation, null when it was not a valid instant.
    op_created_at timestamptz,
    operation jsonb not null,
    received_at timestamptz not null default now(),
    constraint sync_quarantine_pkey primary key (tenant_id, id),
    constraint sync_quarantine_tenant_id_device_id_fkey foreign key (tenant_id, device_id)
        references device (tenant_id, id) on delete restrict,
    constraint sync_quarantine_tenant_id_outlet_id_fkey foreign key (tenant_id, outlet_id)
        references outlet (tenant_id, id) on delete restrict,
    constraint sync_quarantine_created_epoch_check check (char_length(created_epoch) between 1 and 64),
    constraint sync_quarantine_sequence_check check (sequence >= 1),
    constraint sync_quarantine_code_check check (code in ('E-200002', 'E-200003', 'E-200004'))
);

create index sync_quarantine_tenant_id_device_id_idx on sync_quarantine (tenant_id, device_id);
create index sync_quarantine_tenant_id_outlet_id_idx on sync_quarantine (tenant_id, outlet_id)
    where outlet_id is not null;

alter table sync_quarantine enable row level security;
alter table sync_quarantine force row level security;

create policy tenant_isolation on sync_quarantine
    using (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid)
    with check (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid);

-- Insert only: no select, update or delete.
grant insert (tenant_id, device_id, created_epoch, sequence, op_id, code, outlet_id, op_created_at,
              operation)
    on sync_quarantine to lumio_app;

-- pushOperations writes the time of the last push that left nothing unsent, and the drain of a
-- revoked device. revokeDevice has written revoked_at only since LUM-46, and nothing sets it back
-- to null.
grant update (last_sync_at, drained_at) on device to lumio_app;
