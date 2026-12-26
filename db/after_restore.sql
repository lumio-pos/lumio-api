-- Run after a database restore, before the API starts (docs/runbook.md, "Real restore").
-- A restore sets the change counter of each tenant back, so this moves it and the purge horizon 1,000,000 ahead, and every older till cursor gets a full download.
-- A tenant with no counter row gets one.
insert into tenant_change_seq (tenant_id, v, purged_through)
select t.id, 1000000, 1000000 from tenant t
on conflict (tenant_id) do update
set v = tenant_change_seq.v + 1000000, purged_through = tenant_change_seq.v + 1000000;
-- A number that a tenant already saw must not name the invoice of another, so the numbers jump.
select setval('invoice_number_seq', nextval('invoice_number_seq') + 10000);
-- A restore brings back the Lumio staff who were removed since, with everything that gave them
-- access. The database cannot tell who they are, so nobody keeps access, and
-- `lumio-admin owner-link` starts again with one Owner. A database from before the migration that
-- makes these tables has nothing to end.
do $$
begin
    if to_regclass('public.platform_staff') is not null then
        delete from platform_session;
        delete from platform_setup_link;
        delete from platform_recovery_code;
        update platform_staff
        set password_hash = null, totp_seed = null, totp_last_step = null, failed_sign_ins = 0,
            locked_until = null;
    end if;
    -- These two came in a later migration.
    if to_regclass('public.platform_email_code') is not null then
        delete from platform_email_code;
    end if;
    if to_regclass('public.platform_pending_sign_in') is not null then
        delete from platform_pending_sign_in;
    end if;
end
$$;
