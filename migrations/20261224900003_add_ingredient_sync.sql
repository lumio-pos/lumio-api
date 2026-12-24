-- The desktop cashier pulls the active ingredients (docs/contract/sync.md, "pullChanges"). No stamp:
-- the desktop downloads everything again with its new cursor, and Android gets no ingredient.
alter table sync_change
    drop constraint sync_change_entity_check,
    add constraint sync_change_entity_check
        check (entity in ('outlet', 'role', 'staff_profile', 'discount', 'category', 'item',
                          'modifier_group', 'modifier', 'cash_refund', 'ingredient'));
