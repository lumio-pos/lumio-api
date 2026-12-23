-- The money of a service that the shop only hands on. Only the fee is sales. No stored sale has a
-- mark, so false and 0 are right for every row there is.
alter table sale_line add column is_pass_through boolean not null default false;
grant insert (is_pass_through) on sale_line to lumio_app;

-- Money handed on, less what came back. Signed and with no check: a date that only got money back
-- goes below 0.
alter table daily_sales_rollup add column pass_through_amount bigint not null default 0;
grant update (pass_through_amount) on daily_sales_rollup to lumio_app;
alter table daily_item_sales_rollup add column pass_through_amount bigint not null default 0;
grant update (pass_through_amount) on daily_item_sales_rollup to lumio_app;
