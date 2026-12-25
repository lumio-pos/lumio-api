-- A till pulls the refunds of its own sales (docs/contract/sync.md, "pullChanges"). No stamp: every
-- cursor of an older build starts a full download.
alter table sync_change
    drop constraint sync_change_entity_check,
    add constraint sync_change_entity_check
        check (entity in ('outlet', 'role', 'staff_profile', 'discount', 'category', 'item',
                          'modifier_group', 'modifier', 'cash_refund', 'ingredient',
                          'sale_refund'));
