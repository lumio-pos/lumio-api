-- A refund that a till made offline and pushes (docs/contract/sync.md, "RefundCreatePayload"). It is
-- a fact that already happened, as a sale is, so the database no longer refuses one that names a
-- shift the server does not hold, or that has the reason `other` and no note.
alter table refund
    -- What the server found odd about a pushed refund. A set: a value is there once.
    add column flags text[] not null default '{}',
    add constraint refund_flags_check check (
        flags <@ array['clock_out_of_range', 'quantity_exceeded', 'staff_lacked_permission',
                       'totals_mismatch', 'unknown_reference']
    ),
    drop constraint refund_tenant_id_shift_id_fkey,
    drop constraint refund_note_check;
grant insert (flags) on refund to lumio_app;

-- What the rule pays back for the units that were left on the sale line. A till can have paid back
-- more or less. Null means the whole amount.
alter table refund_line
    add column counted_amount bigint,
    add constraint refund_line_counted_amount_check check (counted_amount >= 0);
grant insert (counted_amount) on refund_line to lumio_app;

-- `shift.open` starts with the cash refunds that reached the server before it.
grant insert (cash_refunds) on shift to lumio_app;

-- A refund whose cash counts but which the server cannot store as a refund, or whose shift it lacks.
alter table shift_orphan_op
    drop constraint shift_orphan_op_op_type_check,
    add constraint shift_orphan_op_op_type_check
        check (op_type in ('shift.close', 'cash_movement.create', 'refund.create'));
