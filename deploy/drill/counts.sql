-- Row counts to compare before the wipe and after the restore. Run as the superuser, which no
-- row-level security applies to. For each table of the public schema: one line per tenant when it
-- has a tenant_id column, one per id for tenant, the total for any other. A new table needs no
-- change here.
select string_agg(
    case
        when t.table_name = 'tenant' then
            format('select %L as relation, id::text as tenant, count(*) as rows from public.%I group by id',
                   t.table_name, t.table_name)
        when exists (
            select from information_schema.columns c
            where c.table_schema = 'public' and c.table_name = t.table_name and c.column_name = 'tenant_id'
        ) then
            format('select %L, tenant_id::text, count(*) from public.%I group by tenant_id',
                   t.table_name, t.table_name)
        else
            format('select %L, null::text, count(*) from public.%I', t.table_name, t.table_name)
    end,
    ' union all ' order by t.table_name
) || ' order by 1, 2'
from information_schema.tables t
where t.table_schema = 'public' and t.table_type = 'BASE TABLE'
\gexec
