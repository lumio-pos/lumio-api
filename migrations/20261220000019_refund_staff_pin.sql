-- The PIN check of a refund made on a cashier device (docs/contract/staff.md, "Wrong PINs and
-- locks", and docs/contract/sales-refunds.md, "createRefund"), and the cash refund that the till
-- that owns the shift pulls (docs/contract/sync.md).

alter table staff
    -- Wrong PINs in a row on the server, kept apart from the counts of the tills.
    add column failed_pin_count integer not null default 0,
    -- The timed lock after the fifth wrong PIN. It lives on the server only and no pull carries it.
    add column pin_locked_until timestamptz,
    add constraint staff_failed_pin_count_check check (failed_pin_count between 0 and 10);

-- `setStaffPin` releases the count and the timed lock with the hard lock. The refund check counts
-- and locks, and sets the hard lock at the tenth wrong PIN (`lock_state` and `locked_at` are granted
-- already).
grant update (failed_pin_count, pin_locked_until) on staff to lumio_app;

-- A cash refund of a shift is pulled by the device that owns the shift.
alter table sync_change
    drop constraint sync_change_entity_check,
    add constraint sync_change_entity_check
        check (entity in ('outlet', 'role', 'staff_profile', 'discount', 'category', 'item',
                          'modifier_group', 'modifier', 'cash_refund'));
