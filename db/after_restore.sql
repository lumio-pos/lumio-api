-- Run after a database restore, before the API starts (docs/runbook.md, "Real restore").
-- A restore sets the change counter of each tenant back, so this moves it and the purge horizon 1,000,000 ahead, and every older till cursor gets a full download.
-- A tenant with no counter row gets one.
insert into tenant_change_seq (tenant_id, v, purged_through)
select t.id, 1000000, 1000000 from tenant t
on conflict (tenant_id) do update
set v = tenant_change_seq.v + 1000000, purged_through = tenant_change_seq.v + 1000000;
-- A number that a tenant already saw must not name the invoice of another, so the numbers jump.
select setval('invoice_number_seq', nextval('invoice_number_seq') + 10000);
-- The sessions and set-up links of Lumio staff come back with a restore, also those of people who
-- were removed since. A new LUMIO_CONSOLE_KEY ends their second factors and recovery codes
-- (docs/runbook.md, "Real restore"). Last in the file: a database from before these tables has none,
-- and then these two fail with nothing left to end.
delete from platform_session;
update platform_setup_link set expires_at = now();
