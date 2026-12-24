-- Every cashier refunds and records stock (LUM-289). A role that sells gets what it lacks of the
-- three, and an owner can take it away again. The Owner role needs no row: it holds every
-- permission by its flag. FORCE is lifted because a migration sees no tenant rows with it
-- (README.md, "Database"). No stamp: the three names are old, so the fingerprint of a cursor stays,
-- but the release that brings this also moves the cursor prefix past the one of v0.1.0, so each
-- till downloads its roles again.
alter table role no force row level security;
update role
set permissions = permissions || array(
        select added
        from unnest(array['sales.refund', 'stock.view', 'stock.manage']) as added
        where not added = any (role.permissions)
    ),
    version = version + 1
where not is_owner
    and 'sales.sell' = any (permissions)
    and not permissions @> array['sales.refund', 'stock.view', 'stock.manage'];
alter table role force row level security;
