-- Gross profit (docs/contract/reports-owner-app.md, "Gross profit"). A day stores the income whose
-- cost is known, and a read works out the rest. So a sale from before this migration, or one that
-- an older binary stores after a rollback, shows as uncosted and never as pure profit. No check: a
-- date with only a refund goes below 0. The cost is numeric, because the cost of one line may fill
-- a bigint, and a sum that overflows would quarantine a paid sale.
alter table daily_sales_rollup
    add column costed_amount bigint not null default 0,
    add column cost_e4 numeric not null default 0;
grant update (costed_amount, cost_e4) on daily_sales_rollup to lumio_app;

-- An item row holds no tax to work the rest out from, so it stores the uncosted part too.
alter table daily_item_sales_rollup
    add column costed_amount bigint not null default 0,
    add column uncosted_amount bigint not null default 0,
    add column cost_e4 numeric not null default 0;
grant update (costed_amount, uncosted_amount, cost_e4) on daily_item_sales_rollup to lumio_app;
