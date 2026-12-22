-- A month or a year of a period is added on the calendar of WIB, the calendar of the payment
-- date, so a period that starts on the 1st in WIB ends on the 1st. Everything else is as in
-- migrations/20261220000028_delete_lapsed_tenants.sql, and the grant stays with it.
create or replace function operator_mark_invoice_paid(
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
        perform set_config('app.tenant_id', '', true);
        return query select 'not_found'::text, null::uuid, null::text, null::text;
        return;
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
        -- out in WIB, as the job does, and not in the session time zone, which could be any.
        v_start := greatest(v_next, v_paid_at);
        v_end := ((v_start at time zone 'Asia/Jakarta')
            + case v_inv.billing_interval when 'yearly' then interval '1 year'
                                          else interval '1 month' end) at time zone 'Asia/Jakarta';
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
