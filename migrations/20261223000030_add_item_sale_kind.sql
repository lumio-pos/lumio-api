-- How a till sells an item (docs/contract/catalogue.md, "ItemSaleKind"). The server keeps it for the
-- till and works out no amount from it.
alter table item
    add column sale_kind text not null default 'goods',
    add constraint item_sale_kind_check
        check (sale_kind in ('goods', 'open_price', 'pass_through', 'cash_withdrawal')),
    -- A service hands money on: no tax, no stock and no use as an ingredient.
    add constraint item_sale_kind_service_check check (
        sale_kind not in ('pass_through', 'cash_withdrawal')
        or not (is_taxed or is_stocked or is_ingredient)
    );

grant insert (sale_kind), update (sale_kind) on item to lumio_app;

-- Whoever may type a discount can already set any price of a line, because a discount has no ceiling,
-- so nobody gains power here. The Owner role needs no row: it holds every permission by its flag.
-- FORCE is lifted because a migration sees no tenant rows with it (README.md, "Database"). No stamp:
-- the new permission name changes the fingerprint of every cursor, so each till downloads again.
alter table role no force row level security;
update role
set permissions = array_append(permissions, 'sales.manual-price'), version = version + 1
where not is_owner
    and 'sales.manual-discount' = any (permissions)
    and not 'sales.manual-price' = any (permissions);
alter table role force row level security;
