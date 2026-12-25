-- An offer such as buy 2 get 1 free, for the items it names (docs/contract/selling-settings.md,
-- "Discount"). An item is archived and never deleted, so the list needs no key to `item`.
alter table discount
    add column buy_quantity smallint,
    add column get_quantity smallint,
    add column item_ids uuid[],
    drop constraint discount_kind_check,
    add constraint discount_kind_check check (kind in ('percent', 'amount', 'buy_get')),
    drop constraint discount_value_check,
    -- The `is not null` tests are needed: a check that is unknown passes.
    add constraint discount_value_check check (
        (kind = 'percent' and percent_bp is not null and percent_bp between 1 and 10000
            and num_nonnulls(amount, buy_quantity, get_quantity, item_ids) = 0)
        or (kind = 'amount' and amount is not null and amount >= 1
            and num_nonnulls(percent_bp, buy_quantity, get_quantity, item_ids) = 0)
        or (kind = 'buy_get' and num_nonnulls(buy_quantity, get_quantity, item_ids) = 3
            and buy_quantity between 1 and 99 and get_quantity between 1 and 99
            and cardinality(item_ids) between 1 and 200
            and num_nonnulls(percent_bp, amount) = 0)
    ),
    -- The till gives the offer by itself on the lines of its items, so there is no order to spread
    -- it over and nobody to name as the one who gets it.
    add constraint discount_buy_get_check
        check (kind <> 'buy_get' or (scope = 'line' and not requires_beneficiary));

grant insert (buy_quantity, get_quantity, item_ids), update (buy_quantity, get_quantity, item_ids)
    on discount to lumio_app;
