-- Stock at payment: a sale that a till pushes takes its goods out of stock in the transaction that
-- stores it (docs/contract/stock.md, "Sale deduction at payment").

-- The cost of the whole line in ten-thousandths of a rupiah, the sum of the rounded costs of its
-- movements. Null when the line moved no stock, and 0 when it moved stock whose average cost is 0.
-- It is written with the line, so the sale lines stay closed to an update.
alter table sale_line
    add column cost_e4 bigint,
    add constraint sale_line_cost_e4_check check (cost_e4 >= 0);

grant insert (cost_e4) on sale_line to lumio_app;

-- A movement of a sale names its sale and its line. A line id is unique only inside its sale, so
-- the key of the line has the sale in it.
alter table stock_movement
    add constraint stock_movement_tenant_id_sale_id_fkey foreign key (tenant_id, sale_id)
        references sale (tenant_id, id) on delete restrict,
    add constraint stock_movement_tenant_id_sale_id_sale_line_id_fkey
        foreign key (tenant_id, sale_id, sale_line_id)
        references sale_line (tenant_id, sale_id, id) on delete restrict,
    add constraint stock_movement_sale_check check (
        type <> 'sale'
        or (sale_id is not null and sale_line_id is not null and quantity_delta_milli < 0)
    );

-- A line takes an item out once, so a bug that writes a line twice fails here and parks the sale
-- with an alert, and never takes the goods out twice. The key has the sale in it for the reason
-- above. The same index serves the refund, which reads the movements of a sale.
create unique index stock_movement_tenant_id_sale_id_sale_line_id_item_id_key
    on stock_movement (tenant_id, sale_id, sale_line_id, item_id)
    where type = 'sale';

-- A sale that the ledger cannot hold the deduction of is flagged after the stock step, so the flags
-- are the one thing of a sale that changes after it is stored.
grant update (flags, flag_reasons) on sale to lumio_app;

alter table sale drop constraint sale_flag_reasons_check;
alter table sale add constraint sale_flag_reasons_check check (
    flag_reasons <@ array['E-150010', 'E-400009', 'E-400010', 'E-400011', 'E-400012', 'E-400013',
                          'E-400014']
);
