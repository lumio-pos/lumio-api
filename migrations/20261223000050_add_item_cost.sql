-- The cost a person types for one unit, in ten-thousandths of a rupiah. It counts until goods are
-- received in the outlet (docs/contract/stock.md, "Cost of a unit"). Null is unknown and 0 is free.
alter table item
    add column cost_e4 bigint,
    add constraint item_cost_e4_check check (cost_e4 between 0 and 9999999999999);

grant insert (cost_e4), update (cost_e4) on item to lumio_app;

-- From now on a cost of 0 is known and null is unknown. Until now an ingredient or an item with no
-- goods received cost 0, so a line with such a row has no known cost, and neither has its refund.
-- FORCE is lifted because a migration sees no tenant rows with it (README.md, "Database").
alter table sale_line no force row level security;
alter table refund_line no force row level security;
alter table stock_movement no force row level security;

update sale_line l set cost_e4 = null
where l.cost_e4 is not null and exists (
    select from stock_movement m
    where m.tenant_id = l.tenant_id and m.sale_id = l.sale_id and m.sale_line_id = l.id
        and m.type = 'sale' and m.unit_cost_e4 = 0
);
update refund_line r set cost_e4 = null
from sale_line l
where l.tenant_id = r.tenant_id and l.sale_id = r.sale_id and l.id = r.sale_line_id
    and l.cost_e4 is null and r.cost_e4 is not null;

alter table sale_line force row level security;
alter table refund_line force row level security;
alter table stock_movement force row level security;

comment on column sale_line.cost_e4 is
    'Ten-thousandths of a rupiah for the whole line. Null is unknown, 0 is known to cost nothing.';
