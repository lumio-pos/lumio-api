-- The tenant of a live web session, for the log line of a browser error report
-- (docs/contract/reports-owner-app.md, "createBrowserError"). identity_find_session writes the
-- credential row and slides the idle limit, so a tab that reports errors in a loop would keep its
-- session alive. This read writes nothing and returns only the tenant.
create function identity_session_tenant(p_token_hash bytea)
returns uuid
language sql
stable
security definer
set search_path = pg_catalog, public, pg_temp
as $$
    select tenant_id from credential
    where token_hash = p_token_hash and kind = 'web_session'
      and idle_expires_at > now() and expires_at > now()
$$;

revoke all on function identity_session_tenant(bytea) from public;
grant execute on function identity_session_tenant(bytea) to lumio_app;
