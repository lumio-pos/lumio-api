-- Why cash moved. Null on every row there is, on a cash refund and on a record of a till that sends none.
alter table cash_movement
    add column reason text,
    add constraint cash_movement_reason_check check (reason in ('stock_purchase', 'expense',
        'bank_deposit', 'owner_withdrawal', 'float_added', 'cash_withdrawal', 'other'));
grant insert (reason) on cash_movement to lumio_app;
