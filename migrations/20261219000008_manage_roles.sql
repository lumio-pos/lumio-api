alter table role
    -- SHA-256 of the fields of the create request, so a repeat of it can be told from a reused id.
    add column create_hash bytea,
    add constraint role_create_hash_check check (length(create_hash) = 32);

-- The app role never writes is_owner, so a route cannot make a second Owner role or turn one off.
-- The sign-up function writes it as the migration role.
alter table role alter column is_owner set default false;

-- Ids of roles are made by the client, so id is insertable. It is never updatable, and neither are
-- is_owner, create_hash and the dates (the trigger sets updated_at).
grant insert (tenant_id, id, name, permissions, create_hash) on role to lumio_app;
grant update (name, permissions, version) on role to lumio_app;
grant delete on role to lumio_app;

-- listAuditEvents reads newest first by at and id, and the row comparison of its cursor uses it.
create index audit_event_tenant_id_at_id_idx on audit_event (tenant_id, at desc, id desc);
