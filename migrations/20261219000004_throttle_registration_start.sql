-- A start for an address with a code issued less than 2 minutes ago keeps that code and tells the
-- caller to send nothing, so nobody can flood an address with mail. The wait is counted from
-- pending_registration.created_at, which every new code sets. The row stored for an address that
-- already has an account is throttled the same way, so the notice mail is too. The throttled call
-- still writes the row, only with the values it already has, so it costs the same as the others.
-- The check runs on the conflicting row, which the upsert locks, so two starts at once cannot both
-- issue a code.
create or replace function identity_start_registration(p_email text, p_code text)
returns text
language plpgsql
security definer
set search_path = pg_catalog, public, pg_temp
as $$
declare
    v_has_account boolean;
    v_stored boolean;
begin
    -- 100 wrong codes in 24 hours: nothing is stored and the answer is the same.
    if exists (
        select from registration_failure
        where email = p_email and wrong_code_count >= 100
          and window_started_at > now() - interval '24 hours'
    ) then
        return 'dropped';
    end if;

    insert into pending_registration as p (email, code_hash, expires_at)
    values (p_email, identity_code_hash(p_email, p_code), now() + interval '10 minutes')
    on conflict (email) do update
        set code_hash = case
                when p.expires_at > now() and p.created_at > now() - interval '2 minutes'
                    then p.code_hash
                else excluded.code_hash
            end,
            expires_at = case
                when p.expires_at > now() and p.created_at > now() - interval '2 minutes'
                    then p.expires_at
                else excluded.expires_at
            end,
            created_at = case
                when p.expires_at > now() and p.created_at > now() - interval '2 minutes'
                    then p.created_at
                else now()
            end
    returning p.code_hash = identity_code_hash(p_email, p_code) into v_stored;

    -- Read after the upsert, which waits on the row a running confirm holds, so a confirm that just
    -- created the account is seen.
    v_has_account := exists (select from account where email = p_email);
    return case
        when not v_stored then 'throttled'
        when v_has_account then 'account_exists'
        else 'code_stored'
    end;
end
$$;

revoke all on function identity_start_registration(text, text) from public;
grant execute on function identity_start_registration(text, text) to lumio_app;
