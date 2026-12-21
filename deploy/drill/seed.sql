-- Two tenants made through the functions the sign-up route calls, as lumio_app, so no identity row
-- is written by hand. Run as the superuser, which switches to lumio_app for the calls and back for
-- the catalogue rows.
set role lumio_app;

do $$
declare
    suffix text;
begin
    foreach suffix in array array['a', 'b'] loop
        perform identity_start_registration('drill-' || suffix || '@example.test', '111111');
        if identity_confirm_registration(
            'drill-' || suffix || '@example.test', '111111', 'drill-hash', 'Drill ' || upper(suffix),
            '{}', '{}', '{}'
        ) <> 'created' then
            raise exception 'the drill tenant % was not created', suffix;
        end if;
    end loop;
end
$$;

reset role;

-- Different counts for the two tenants, so a mix-up between them shows in the comparison.
insert into category (tenant_id, id, name, sort_order, create_hash)
select t.id, uuidv7(), 'Category ' || n, n, sha256(convert_to(t.id::text || n, 'UTF8'))
from tenant t, generate_series(1, 3) as n
where t.name = 'Drill A';

insert into category (tenant_id, id, name, sort_order, create_hash)
select t.id, uuidv7(), 'Category ' || n, n, sha256(convert_to(t.id::text || n, 'UTF8'))
from tenant t, generate_series(1, 5) as n
where t.name = 'Drill B';
