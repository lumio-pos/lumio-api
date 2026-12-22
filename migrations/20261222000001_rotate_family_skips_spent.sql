-- A refresh locked and rewrote every refresh token of the family, the spent ones too, so a family
-- grew a dead row version per old token on each refresh. Now it locks the token that is presented
-- and the tokens that are not spent, and leaves the spent ones (grace_used) as they are.
create or replace function identity_rotate_family(
    p_family uuid,
    p_refresh_kind text,
    p_access_kind text,
    p_refresh_hash bytea
)
returns boolean
language plpgsql
set search_path = pg_catalog, public, pg_temp
as $$
declare
    v_row credential;
    v_token credential;
begin
    -- Unspent rows first, so two replays of spent tokens queue on them before each takes its own row.
    for v_row in
        select * from credential
        where family_id = p_family
          and (not grace_used or (token_hash = p_refresh_hash and kind = p_refresh_kind))
        order by grace_used, id for update
    loop
        if v_row.token_hash = p_refresh_hash and v_row.kind = p_refresh_kind then
            v_token := v_row;
        end if;
    end loop;
    if v_token.id is null then
        return false;
    end if;

    if v_token.rotated_at is not null
       and (v_token.grace_used or now() - v_token.rotated_at > interval '60 seconds') then
        delete from credential where family_id = p_family;
        return false;
    end if;
    if v_token.expires_at <= now() then
        return false;
    end if;

    -- The right side reads the old row, so the second use of a token sets grace_used.
    update credential
    set rotated_at = coalesce(rotated_at, now()), grace_used = rotated_at is not null
    where id = v_token.id;
    -- Only the token used now may still be live or graced. A pair issued before, by the first use
    -- of this token or by an older one, becomes a reuse, so a family never has two live branches.
    update credential set rotated_at = coalesce(rotated_at, now()), grace_used = true
    where family_id = p_family and kind = p_refresh_kind and id <> v_token.id and not grace_used;
    update credential
    set expires_at = least(expires_at, now()), idle_expires_at = least(idle_expires_at, now())
    where family_id = p_family and kind = p_access_kind;
    return true;
end
$$;
