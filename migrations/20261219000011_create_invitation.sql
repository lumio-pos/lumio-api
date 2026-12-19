-- The invitation of a staff profile to the back office (docs/contract/auth.md, "createInvitation").
-- Only a hash of the token in the email link is kept. The role and the outlets of the invited person
-- come from the profile, so the invitation holds neither.
create table invitation (
    tenant_id uuid not null,
    id uuid not null,
    staff_id uuid not null,
    email text not null,
    -- SHA-256 of 32 random bytes. It cannot be turned back into the token, so the column is readable
    -- by the app role like the rest of the row.
    token_hash bytea not null,
    expires_at timestamptz not null,
    accepted_at timestamptz,
    cancelled_at timestamptz,
    -- Set when a newer invitation of the profile is made after this one expired. It frees the
    -- profile in invitation_staff_live_key, because an index cannot say "not expired yet", and it
    -- does not change what the invitation reads as: expired.
    replaced_at timestamptz,
    created_by uuid not null,
    -- SHA-256 of the fields of the create request, so a repeat of it can be told from a reused id.
    create_hash bytea not null,
    created_at timestamptz not null default now(),
    updated_at timestamptz not null default now(),
    constraint invitation_pkey primary key (tenant_id, id),
    constraint invitation_tenant_id_token_hash_key unique (tenant_id, token_hash),
    -- The invitation goes with a profile that was never used, so an invitation that was cancelled or
    -- has expired cannot make such a profile undeletable.
    constraint invitation_tenant_id_staff_id_fkey foreign key (tenant_id, staff_id)
        references staff (tenant_id, id) on delete cascade,
    constraint invitation_tenant_id_created_by_fkey foreign key (tenant_id, created_by)
        references staff (tenant_id, id) on delete restrict,
    constraint invitation_email_check check (email = lower(email) and char_length(email) between 3 and 254),
    constraint invitation_token_hash_check check (length(token_hash) = 32),
    constraint invitation_create_hash_check check (length(create_hash) = 32),
    constraint invitation_outcome_check check (accepted_at is null or cancelled_at is null)
);

-- identity_accept_invitation finds a row by its token before it knows the tenant.
create index invitation_token_hash_idx on invitation (token_hash);
create index invitation_tenant_id_staff_id_idx on invitation (tenant_id, staff_id);

-- One live invitation per profile. A create checks for one under the lock of the profile, so this
-- index only stops two creates that the lock did not order.
create unique index invitation_staff_live_key on invitation (tenant_id, staff_id)
    where accepted_at is null and cancelled_at is null and replaced_at is null;

create trigger invitation_set_updated_at
    before update on invitation
    for each row
    when (old *<> new)
    execute function set_updated_at();

alter table invitation enable row level security;
alter table invitation force row level security;

create policy tenant_isolation on invitation
    using (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid)
    with check (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid);

-- Lets identity_accept_invitation, which runs as lumio_owner, read a row without a tenant. It reads
-- only, and only lumio_owner has it: lumio_app is not a member of that role.
create policy platform_read on invitation for select to lumio_owner using (true);

-- Ids are made by the client, so id is insertable. It is never updatable, and neither are
-- token_hash, email, expires_at, created_by, create_hash and the dates. accepted_at is written by
-- identity_accept_invitation alone. A row is never deleted by the app: it goes with its profile.
grant select on invitation to lumio_app;
grant insert (tenant_id, id, staff_id, email, token_hash, expires_at, created_by, create_hash)
    on invitation to lumio_app;
grant update (cancelled_at, replaced_at) on invitation to lumio_app;

-- Makes the account of an invitation, links it to the staff profile and marks the invitation
-- accepted, in one step. An invitation that is unknown, used, cancelled or expired, or whose profile
-- is deactivated or has an account, changes nothing and gives 'invalid', so the five are not told
-- apart. An email that already has an account, in any tenant, gives 'account_exists' and the
-- invitation stays. The caller hashes the password first and passes the time, so the work of an
-- answer does not depend on the token.
--
-- The row is found through platform_read, which sees every tenant, and then everything is read and
-- written under the tenant of that row: FORCE row-level security binds the owner too. The profile is
-- locked before the invitation, the order of every route that writes a profile, so an accept cannot
-- deadlock with a deactivation or a cancel. The locks make two accepts of one token run one after
-- the other, and the second sees the invitation used.
create function identity_accept_invitation(p_token_hash bytea, p_password_hash text, p_now timestamptz)
returns text
language plpgsql
security definer
set search_path = pg_catalog, public, pg_temp
as $$
declare
    v_tenant uuid;
    v_staff_id uuid;
    v_invitation_id uuid;
    v_staff staff;
    v_invitation invitation;
    v_account uuid := uuidv7();
    v_status text := 'invalid';
begin
    select tenant_id, staff_id, id into v_tenant, v_staff_id, v_invitation_id
    from invitation where token_hash = p_token_hash limit 1;
    if not found then
        return v_status;
    end if;

    perform set_config('app.tenant_id', v_tenant::text, true);
    select * into v_staff
    from staff where tenant_id = v_tenant and id = v_staff_id for no key update;
    select * into v_invitation
    from invitation where tenant_id = v_tenant and id = v_invitation_id for update;

    -- Checked on the locked rows, so what a concurrent accept, cancel or deactivation did is seen.
    if v_staff.id is not null and v_invitation.id is not null
       and v_invitation.accepted_at is null
       and v_invitation.cancelled_at is null
       and v_invitation.replaced_at is null
       and v_invitation.expires_at > p_now
       and v_staff.deactivated_at is null
       and v_staff.account_id is null
    then
        if exists (select from account where email = v_invitation.email) then
            v_status := 'account_exists';
        else
            begin
                insert into account (id, tenant_id, email, password_hash)
                values (v_account, v_tenant, v_invitation.email, p_password_hash);
                update staff set account_id = v_account
                where tenant_id = v_tenant and id = v_staff_id;
                update invitation set accepted_at = p_now
                where tenant_id = v_tenant and id = v_invitation_id;
                insert into audit_event
                    (tenant_id, actor_staff_id, action, entity_type, entity_id, before, after)
                values (v_tenant, v_staff_id, 'invitation.accept', 'invitation', v_invitation_id,
                        jsonb_build_object('status', 'pending'),
                        jsonb_build_object('status', 'accepted'));
                v_status := 'accepted';
            exception when unique_violation then
                -- Another accept made an account for the same email after the check above. The
                -- account insert is the first write of the block, so nothing else is undone.
                v_status := 'account_exists';
            end;
        end if;
    end if;

    perform set_config('app.tenant_id', '', true);
    return v_status;
end
$$;

revoke all on function identity_accept_invitation(bytea, text, timestamptz) from public;
grant execute on function identity_accept_invitation(bytea, text, timestamptz) to lumio_app;
