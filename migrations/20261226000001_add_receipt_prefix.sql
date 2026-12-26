-- The front part of the receipt numbers of an outlet (docs/contract/outlets.md, "Outlet"). Null lets
-- the till make it.
alter table outlet
    add column receipt_prefix text,
    add constraint outlet_receipt_prefix_check
        check (char_length(receipt_prefix) <= 12
               and receipt_prefix ~ '^[A-Z0-9]+([-/.][A-Z0-9]+)*$');

grant update (receipt_prefix) on outlet to lumio_app;
