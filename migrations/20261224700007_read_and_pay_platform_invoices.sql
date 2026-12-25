-- The invoices of every tenant for the console (docs/contract/platform.md, "listPlatformInvoices"),
-- and marking one paid from there.

-- What a tenant transfers for an invoice: the sum of its lines, as `total` in src/api/billing.rs.
-- Change both together. The console shows this total, and a payment is checked against it. The
-- coalesce is for that check, which a null would pass.
create function operator_invoice_total(p_tenant uuid, p_invoice uuid)
returns bigint
language sql
stable
security definer
set search_path = pg_catalog, public, pg_temp
as $$
    select coalesce(sum(l.quantity * l.unit_amount), 0)::bigint
    from invoice_line l
    where l.tenant_id = p_tenant and l.invoice_id = p_invoice
$$;

revoke all on function operator_invoice_total(uuid, uuid) from public;
grant execute on function operator_invoice_total(uuid, uuid) to lumio_operator;

-- A null argument is no filter, and p_pattern is a like pattern for any letter case. The columns with
-- the prefix are the row of the subscription, from which the API works out the state of the tenant. An
-- invoice of a deleted tenant is not listed: it can no longer be paid, and the tenant has no name any more.
-- The total is not a column, because every row that the filters match is made to count and to order
-- them, and only the rows of the page need one.
--
-- The pattern is lowered once. ilike lowers it again for each number and each name, so a long text
-- would hold the one connection of the console until the statement times out.
create function operator_invoices(p_invoice uuid, p_tenant uuid, p_status text, p_pattern text)
returns table (
    id uuid,
    number text,
    status text,
    billing_interval text,
    period_start timestamptz,
    period_end timestamptz,
    issued_at timestamptz,
    due_at timestamptz,
    paid_at timestamptz,
    payment_reference text,
    buyer_name text,
    tenant_name text,
    subscription_tenant_id uuid,
    subscription_trial_ends_at timestamptz,
    subscription_current_period_start timestamptz,
    subscription_current_period_end timestamptz,
    subscription_billing_interval text,
    subscription_created_at timestamptz,
    subscription_updated_at timestamptz
)
language sql
stable
security definer
set search_path = pg_catalog, public, pg_temp
as $$
    select i.id, i.number, i.status, i.billing_interval, i.period_start, i.period_end, i.issued_at,
        i.due_at, i.paid_at, i.payment_reference, i.buyer_name, t.name,
        s.tenant_id, s.trial_ends_at, s.current_period_start, s.current_period_end,
        s.billing_interval, s.created_at, s.updated_at
    from invoice i
    join tenant t on t.id = i.tenant_id
    join subscription s on s.tenant_id = i.tenant_id
    where (p_invoice is null or i.id = p_invoice)
        and (p_tenant is null or i.tenant_id = p_tenant)
        and (p_status is null or i.status = p_status)
        and (
            p_pattern is null
            or lower(i.number) like (select lower(p_pattern))
            or lower(t.name) like (select lower(p_pattern))
            or lower(i.buyer_name) like (select lower(p_pattern))
        )
$$;

revoke all on function operator_invoices(uuid, uuid, text, text) from public;
grant execute on function operator_invoices(uuid, uuid, text, text) to lumio_operator;

-- The function of migrations/20261223000010_add_invoice_months_in_wib.sql with two more arguments
-- for the console: the total it showed to the person who confirms, and the account of that person.
-- Both have a default, so the released lumio-admin, which sends four arguments, goes on working and
-- checks no total. The log entry also holds the name of the tenant and what was paid. One more
-- outcome:
--
--   total_changed         the total of the invoice is not p_total
--
-- The arguments of a function cannot change, so it is dropped and made again.
drop function operator_mark_invoice_paid(text, date, text, text);

create function operator_mark_invoice_paid(
    p_number text,
    p_paid_on date,
    p_reference text,
    p_staff text,
    p_total bigint default null,
    p_staff_id uuid default null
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
    v_total bigint;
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
    -- Every amendment of the lines locks the subscription first, so the total cannot change now.
    v_total := operator_invoice_total(v_tenant, v_id);
    -- A paid invoice is not even locked: paid_is_final filters it out of the select, so no row
    -- also means not open. Read here and not above, because the job may have amended the interval
    -- and the end of the period while this call waited for the lock.
    select i.* into v_inv from invoice i where i.tenant_id = v_tenant and i.id = v_id for update;
    if not found or v_inv.status <> 'open' then
        v_outcome := 'not_open';
    elsif p_total <> v_total then
        v_outcome := 'total_changed';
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

    insert into platform_audit
        (actor, action, staff_id, tenant_id, tenant_name, invoice_number, details)
    values (
        p_staff, 'invoice.mark_paid', p_staff_id, v_tenant,
        (select t.name from tenant t where t.id = v_tenant), v_inv.number,
        jsonb_build_object('total', v_total, 'paidOn', p_paid_on, 'reference', p_reference)
    );

    perform set_config('app.tenant_id', '', true);
    return query select 'paid'::text, v_tenant, identity_utc_text(v_start), identity_utc_text(v_end);
end
$$;

revoke all on function operator_mark_invoice_paid(text, date, text, text, bigint, uuid) from public;
grant execute on function operator_mark_invoice_paid(text, date, text, text, bigint, uuid)
    to lumio_operator;
