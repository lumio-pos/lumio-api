-- Lumio staff mark an invoice paid after the transfer arrives (docs/contract/billing.md, "Mark
-- invoice paid"). It is an operator command, not a route: the command connects as lumio_operator,
-- a role that owns nothing and can execute one function, which works under the tenant of the
-- invoice and writes the audit row in the same transaction. db/bootstrap.sql creates the role, so
-- it has to run again on a database that was set up before this migration.

-- What Lumio staff did, kept out of reach of every tenant: no row-level security and no grant to
-- any role, so only the functions of lumio_owner write or read it. `tenant_id` has no foreign key,
-- so the row outlives the tenant that LUM-71 deletes.
create table platform_audit (
    id uuid not null default uuidv7(),
    at timestamptz not null default now(),
    -- The staff member who ran the command, as the operator typed it.
    actor display_name not null,
    action text not null,
    tenant_id uuid not null,
    invoice_number text,
    constraint platform_audit_pkey primary key (id),
    constraint platform_audit_actor_check check (char_length(actor) between 1 and 100),
    constraint platform_audit_action_check check (action in ('invoice.mark_paid')),
    constraint platform_audit_invoice_number_check check (char_length(invoice_number) between 1 and 32)
);

-- The operator names an invoice by its number, which is unique only inside a tenant (a unique key
-- over tenant_id and number), so the lookup across tenants needs its own index.
create index invoice_number_idx on invoice (number);

-- Marks the open invoice with the number paid and gives the tenant the paid period, in one
-- transaction, and answers with an outcome instead of raising, as the identity functions do:
--
--   paid                  done, with the tenant and the period of the invoice
--   not_found             no invoice has the number
--   not_open              the invoice is paid already
--   paid_on_in_future     the date is after today in WIB
--   paid_on_before_issue  the date is before the WIB date the invoice was issued
--   period_over           the period the payment would start has ended already
--
-- p_paid_on is the date on the bank statement, a WIB date: paid_at is its midnight in WIB. Every
-- time expression names its zone, because a SECURITY DEFINER function may not set timezone.
--
-- The invoice is found through platform_read, which sees every tenant, and then locked and written
-- under the tenant of that row: FORCE row-level security binds the owner too. The subscription is
-- locked before the invoice, as the job and the change of the interval do (src/billing/invoice.rs),
-- so the three never wait on each other in a circle. A second run of the same number waits on the
-- subscription, then sees the invoice paid and answers not_open.
--
-- The new period depends on the state of the subscription now, worked out as `status` in
-- src/api/subscription.rs does. A tenant that is active, in trial or in grace gets the period of
-- the invoice, which starts where the one before ended. A tenant in read_only gets one that starts
-- at the later of that and the payment date, and the invoice moves with it. The state itself is
-- never stored.
create function operator_mark_invoice_paid(
    p_number text,
    p_paid_on date,
    p_reference text,
    p_staff text
)
returns table (outcome text, tenant uuid, period_from text, period_to text)
language plpgsql
security definer
set search_path = pg_catalog, public, pg_temp
as $$
declare
    v_now timestamptz := now();
    v_tenant uuid;
    v_id uuid;
    v_sub subscription;
    v_inv invoice;
    v_outcome text;
    v_paid_at timestamptz;
    v_next timestamptz;
    v_state text;
    v_lapse timestamptz;
    v_start timestamptz;
    v_end timestamptz;
begin
    begin
        select i.tenant_id, i.id into strict v_tenant, v_id
        from invoice i
        where i.number = p_number;
    exception
        when no_data_found then
            return query select 'not_found'::text, null::uuid, null::text, null::text;
            return;
    end;

    perform set_config('app.tenant_id', v_tenant::text, true);
    select s.* into v_sub from subscription s where s.tenant_id = v_tenant for update;
    if not found then
        raise exception 'tenant % has no subscription', v_tenant;
    end if;
    -- A paid invoice is not even locked: paid_is_final filters it out of the select, so no row
    -- also means not open. Read here and not above, because the job may have amended the interval
    -- and the end of the period while this call waited for the lock.
    select i.* into v_inv from invoice i where i.tenant_id = v_tenant and i.id = v_id for update;
    if not found or v_inv.status <> 'open' then
        v_outcome := 'not_open';
    elsif p_paid_on > (v_now at time zone 'Asia/Jakarta')::date then
        v_outcome := 'paid_on_in_future';
    elsif p_paid_on < (v_inv.issued_at at time zone 'Asia/Jakarta')::date then
        v_outcome := 'paid_on_before_issue';
    end if;
    if v_outcome is not null then
        perform set_config('app.tenant_id', '', true);
        return query select v_outcome, v_tenant, null::text, null::text;
        return;
    end if;

    v_paid_at := p_paid_on::timestamp at time zone 'Asia/Jakarta';
    v_next := greatest(v_sub.trial_ends_at, v_sub.current_period_end);
    -- The job never moves the start of the open invoice, and nothing but this function moves the
    -- period of the subscription, so a mismatch is a bug and not a case to pay through.
    if v_inv.period_start <> v_next then
        raise exception 'the open invoice of tenant % does not start at the next period', v_tenant;
    end if;

    -- The state at v_now. The 168 hours are GRACE in src/api/subscription.rs, written as hours
    -- so the answer does not follow the session time zone. Change both together.
    if v_sub.current_period_start <= v_now and v_now < v_sub.current_period_end then
        v_state := 'active';
    elsif v_now < v_sub.trial_ends_at then
        v_state := 'trial';
    else
        v_lapse := case
            when v_sub.current_period_end <= v_now
                then greatest(v_sub.current_period_end, v_sub.trial_ends_at)
            else v_sub.trial_ends_at
        end;
        v_state := case
            when v_now < v_lapse + interval '168 hours' then 'grace'
            else 'read_only'
        end;
    end if;
    -- A tenant in trial with a stored period has paid its first invoice. A second payment would
    -- replace that period's start with v_next and lose it. The job issues the next invoice after
    -- the trial ends, so this cannot happen today.
    if v_state = 'trial' and v_sub.current_period_start is not null then
        raise exception 'tenant % pays a second invoice inside its trial', v_tenant;
    end if;

    v_start := v_inv.period_start;
    v_end := v_inv.period_end;
    if v_state = 'read_only' then
        -- A transfer received before the lapse keeps the start the invoice has. The end is worked
        -- out in UTC, as the job does, because a month added in the session time zone could move
        -- with it.
        v_start := greatest(v_next, v_paid_at);
        v_end := ((v_start at time zone 'UTC')
            + case v_inv.billing_interval when 'yearly' then interval '1 year'
                                          else interval '1 month' end) at time zone 'UTC';
    end if;
    -- A transfer dated long before the lapse of a read_only tenant would pay a period that is over,
    -- and the tenant would stay read_only. Staff settle that with the tenant instead.
    if v_end <= v_now then
        perform set_config('app.tenant_id', '', true);
        return query select 'period_over'::text, v_tenant, null::text, null::text;
        return;
    end if;

    update invoice i
    set status = 'paid', paid_at = v_paid_at, payment_reference = p_reference,
        period_start = v_start, period_end = v_end
    where i.tenant_id = v_tenant and i.id = v_id;

    -- An active tenant keeps the start of its paid run. The interval of a tenant that never chose
    -- one becomes the one it paid for: the job already issued `monthly` for it.
    update subscription s
    set current_period_start = case when v_state = 'active' then s.current_period_start
                                    else v_start end,
        current_period_end = v_end,
        billing_interval = coalesce(s.billing_interval, v_inv.billing_interval)
    where s.tenant_id = v_tenant;

    insert into platform_audit (actor, action, tenant_id, invoice_number)
    values (p_staff, 'invoice.mark_paid', v_tenant, v_inv.number);

    perform set_config('app.tenant_id', '', true);
    return query select 'paid'::text, v_tenant, identity_utc_text(v_start), identity_utc_text(v_end);
end
$$;

revoke all on function operator_mark_invoice_paid(text, date, text, text) from public;
grant execute on function operator_mark_invoice_paid(text, date, text, text) to lumio_operator;
