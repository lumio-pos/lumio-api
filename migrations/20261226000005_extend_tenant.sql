-- Lumio staff extend the trial or the grace period of a tenant (docs/contract/billing.md, "Extension
-- and suspension", and docs/contract/platform.md, "extendPlatformTenant").

-- The end that staff gave a grace period. It is before one month after the lapse, and a payment gives
-- a period of at least that month, so it is over before the next grace and nothing has to clear it.
-- lumio_app can read it, as every column of the row.
alter table subscription add column grace_extended_to timestamptz;

alter table platform_audit
    drop constraint platform_audit_action_check,
    add constraint platform_audit_action_check check (action in (
        'invoice.mark_paid', 'tenant.deleted', 'tenant.extend', 'tenant.suspend',
        'tenant.unsuspend',
        'staff.sign_in', 'staff.sign_in_failed', 'staff.sign_out',
        'staff.create', 'staff.update', 'staff.delete',
        'staff.send_setup_link', 'staff.owner_link', 'staff.set_up',
        'role.create', 'role.update', 'role.delete'
    )),
    drop constraint platform_audit_tenant_id_check,
    add constraint platform_audit_tenant_id_check check (
        tenant_id is not null or action not in (
            'invoice.mark_paid', 'tenant.deleted', 'tenant.extend', 'tenant.suspend',
            'tenant.unsuspend')
    );

-- These functions are the twin of `by_dates` in src/api/subscription.rs. Change them together. They
-- have no grant, as those of 20261226000003.

-- When the trial or the paid period ended that ended last. While one runs it means nothing.
create function subscription_lapsed_at(p_sub subscription, p_now timestamptz)
returns timestamptz
language sql
stable
set search_path = pg_catalog, public, pg_temp
as $$
    select case when p_sub.current_period_end <= p_now
                    then greatest(p_sub.current_period_end, p_sub.trial_ends_at)
                else p_sub.trial_ends_at end
$$;

-- When the grace of the latest lapse ends. The 168 hours are GRACE in src/api/subscription.rs.
create or replace function subscription_grace_ends_at(p_sub subscription, p_now timestamptz)
returns timestamptz
language sql
stable
set search_path = pg_catalog, public, pg_temp
as $$
    select greatest(
        subscription_lapsed_at(p_sub, p_now) + interval '168 hours', p_sub.grace_extended_to)
$$;

-- The end of a billing period that starts at p_start: one month or one year later on the calendar of
-- WIB, as the invoice job works it out, and not in the session time zone, which could be any.
create function billing_period_end(p_start timestamptz, p_interval text)
returns timestamptz
language sql
stable
set search_path = pg_catalog, public, pg_temp
as $$
    select ((p_start at time zone 'Asia/Jakarta')
        + case p_interval when 'yearly' then interval '1 year' else interval '1 month' end)
        at time zone 'Asia/Jakarta'
$$;

-- An extended grace has to end before this instant: the end of the period that a monthly payment
-- gives. A payment after it would be refused.
create function subscription_grace_ends_before(p_sub subscription, p_now timestamptz)
returns timestamptz
language sql
stable
set search_path = pg_catalog, public, pg_temp
as $$
    select billing_period_end(subscription_lapsed_at(p_sub, p_now), 'monthly')
$$;

create function subscription_state_by_dates(p_sub subscription, p_now timestamptz)
returns text
language sql
stable
set search_path = pg_catalog, public, pg_temp
as $$
    select case
        when p_sub.current_period_start <= p_now and p_now < p_sub.current_period_end then 'active'
        when p_now < p_sub.trial_ends_at then 'trial'
        when p_now < subscription_grace_ends_at(p_sub, p_now) then 'grace'
        else 'read_only'
    end
$$;

-- The state that the console filters by: what the dates give, or `suspended`.
create or replace function subscription_state(p_sub subscription, p_now timestamptz)
returns text
language sql
stable
set search_path = pg_catalog, public, pg_temp
as $$
    select case when p_sub.suspended_at is not null then 'suspended'
                else subscription_state_by_dates(p_sub, p_now) end
$$;

revoke all on function subscription_lapsed_at(subscription, timestamptz) from public;
revoke all on function billing_period_end(timestamptz, text) from public;
revoke all on function subscription_grace_ends_before(subscription, timestamptz) from public;
revoke all on function subscription_state_by_dates(subscription, timestamptz) from public;

-- The function of 20261226000003 with the delete of tenant_extension.
create or replace function identity_delete_tenant(p_tenant uuid)
returns boolean
language plpgsql
security definer
set search_path = pg_catalog, public, pg_temp
as $$
declare
    v_sub subscription;
    v_at timestamptz;
begin
    perform set_config('app.tenant_id', p_tenant::text, true);
    select s.* into v_sub from subscription s where s.tenant_id = p_tenant for update;
    if found then
        v_at := identity_deletion_at(v_sub, now());
    end if;
    if v_at is null or v_at > now() then
        perform set_config('app.tenant_id', '', true);
        return false;
    end if;

    delete from public.push_outbox t where t.tenant_id = p_tenant;
    delete from public.push_token t where t.tenant_id = p_tenant;
    delete from public.daily_item_sales_rollup t where t.tenant_id = p_tenant;
    delete from public.daily_sales_rollup t where t.tenant_id = p_tenant;
    delete from public.expense t where t.tenant_id = p_tenant;
    delete from public.stock_count_line t where t.tenant_id = p_tenant;
    delete from public.stock_count t where t.tenant_id = p_tenant;
    delete from public.refund_line t where t.tenant_id = p_tenant;
    delete from public.stock_movement t where t.tenant_id = p_tenant;
    delete from public.refund t where t.tenant_id = p_tenant;
    delete from public.sale_line_modifier t where t.tenant_id = p_tenant;
    delete from public.sale_line_discount t where t.tenant_id = p_tenant;
    delete from public.sale_tax t where t.tenant_id = p_tenant;
    delete from public.sale_tender t where t.tenant_id = p_tenant;
    delete from public.sale_line t where t.tenant_id = p_tenant;
    delete from public.sale t where t.tenant_id = p_tenant;
    delete from public.stock_receipt t where t.tenant_id = p_tenant;
    delete from public.stock_level t where t.tenant_id = p_tenant;
    delete from public.cash_movement t where t.tenant_id = p_tenant;
    delete from public.shift_orphan_op t where t.tenant_id = p_tenant;
    delete from public.shift t where t.tenant_id = p_tenant;
    delete from public.photo_blob_deletion t where t.tenant_id = p_tenant;
    delete from public.item_photo t where t.tenant_id = p_tenant;
    -- An item and its current recipe version name each other, and neither key can be deferred.
    update public.item t set current_recipe_version_id = null
    where t.tenant_id = p_tenant and t.current_recipe_version_id is not null;
    delete from public.recipe_line t where t.tenant_id = p_tenant;
    delete from public.recipe_version t where t.tenant_id = p_tenant;
    delete from public.item_modifier_group t where t.tenant_id = p_tenant;
    delete from public.modifier_option_ingredient t where t.tenant_id = p_tenant;
    delete from public.modifier_option t where t.tenant_id = p_tenant;
    delete from public.modifier_group t where t.tenant_id = p_tenant;
    delete from public.item_unavailable_outlet t where t.tenant_id = p_tenant;
    delete from public.item t where t.tenant_id = p_tenant;
    delete from public.category t where t.tenant_id = p_tenant;
    delete from public.device_printer t where t.tenant_id = p_tenant;
    delete from public.receipt_settings t where t.tenant_id = p_tenant;
    delete from public.outlet_bill_settings t where t.tenant_id = p_tenant;
    delete from public.bill_settings t where t.tenant_id = p_tenant;
    delete from public.outlet_tender t where t.tenant_id = p_tenant;
    delete from public.tender t where t.tenant_id = p_tenant;
    delete from public.discount t where t.tenant_id = p_tenant;
    delete from public.sync_quarantine t where t.tenant_id = p_tenant;
    delete from public.sync_operation t where t.tenant_id = p_tenant;
    delete from public.sync_change t where t.tenant_id = p_tenant;
    delete from public.tenant_change_seq t where t.tenant_id = p_tenant;
    delete from public.audit_event t where t.tenant_id = p_tenant;
    delete from public.invitation t where t.tenant_id = p_tenant;
    delete from public.device_enrolment_code t where t.tenant_id = p_tenant;
    -- Every kind of credential: the sessions of the staff and the keys of the devices.
    delete from public.credential t where t.tenant_id = p_tenant;
    delete from public.device_enrolment t where t.tenant_id = p_tenant;
    delete from public.device t where t.tenant_id = p_tenant;
    delete from public.staff_outlet t where t.tenant_id = p_tenant;
    delete from public.staff t where t.tenant_id = p_tenant;
    delete from public.role t where t.tenant_id = p_tenant;
    -- An account belongs to one tenant, and a reset token has no tenant of its own.
    delete from public.reset_token r
    where r.account_id in (select a.id from public.account a where a.tenant_id = p_tenant);
    delete from public.account t where t.tenant_id = p_tenant;
    delete from public.outlet_business_day t where t.tenant_id = p_tenant;
    delete from public.outlet t where t.tenant_id = p_tenant;
    delete from public.legal_entity t where t.tenant_id = p_tenant;
    delete from public.tenant_suspension t where t.tenant_id = p_tenant;
    delete from public.tenant_extension t where t.tenant_id = p_tenant;
    delete from public.subscription t where t.tenant_id = p_tenant;
    delete from public.tenant t where t.id = p_tenant;

    insert into platform_audit (actor, action, tenant_id) values ('system', 'tenant.deleted', p_tenant);

    perform set_config('app.tenant_id', '', true);
    return true;
end
$$;

-- The functions of 20261226000003 with the extended end of the grace.
drop function operator_tenants(uuid, text, text);

create function operator_tenants(p_tenant uuid, p_pattern text, p_state text default null)
returns table (
    name text,
    created_at timestamptz,
    subscription_tenant_id uuid,
    subscription_trial_ends_at timestamptz,
    subscription_current_period_start timestamptz,
    subscription_current_period_end timestamptz,
    subscription_billing_interval text,
    subscription_created_at timestamptz,
    subscription_updated_at timestamptz,
    subscription_suspended_at timestamptz,
    subscription_suspension_ended_at timestamptz,
    subscription_grace_extended_to timestamptz,
    grace_ends_before timestamptz
)
language sql
stable
security definer
set search_path = pg_catalog, public, pg_temp
as $$
    select t.name, t.created_at, s.tenant_id, s.trial_ends_at, s.current_period_start,
        s.current_period_end, s.billing_interval, s.created_at, s.updated_at,
        s.suspended_at, s.suspension_ended_at, s.grace_extended_to,
        -- The clock of this statement, because the transaction may have waited for a lock before it.
        case when subscription_state_by_dates(s, statement_timestamp()) = 'grace'
            then subscription_grace_ends_before(s, statement_timestamp()) end
    from tenant t
    join subscription s on s.tenant_id = t.id
    where (p_tenant is null or t.id = p_tenant)
        and (p_state is null or subscription_state(s, now()) = p_state)
        and (
            p_pattern is null
            or lower(t.name) like (select lower(p_pattern))
            or t.id in (
                select i.tenant_id from invoice i
                where lower(i.number) like (select lower(p_pattern))
            )
        )
$$;

revoke all on function operator_tenants(uuid, text, text) from public;
grant execute on function operator_tenants(uuid, text, text) to lumio_operator;

drop function operator_invoices(uuid, uuid, text, text);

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
    subscription_updated_at timestamptz,
    subscription_suspended_at timestamptz,
    subscription_suspension_ended_at timestamptz,
    subscription_grace_extended_to timestamptz
)
language sql
stable
security definer
set search_path = pg_catalog, public, pg_temp
as $$
    select i.id, i.number, i.status, i.billing_interval, i.period_start, i.period_end, i.issued_at,
        i.due_at, i.paid_at, i.payment_reference, i.buyer_name, t.name,
        s.tenant_id, s.trial_ends_at, s.current_period_start, s.current_period_end,
        s.billing_interval, s.created_at, s.updated_at, s.suspended_at, s.suspension_ended_at,
        s.grace_extended_to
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

-- The function of 20261224700007 with subscription_state_by_dates in place of its own copy.
create or replace function operator_mark_invoice_paid(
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

    -- A suspension changes nothing here. In an extended grace the tenant pays from the lapse.
    v_state := subscription_state_by_dates(v_sub, v_now);
    -- A tenant in trial with a stored period has paid its first invoice. A second payment would
    -- replace that period's start with v_next and lose it. The job issues the next invoice after
    -- the trial ends, so this cannot happen today.
    if v_state = 'trial' and v_sub.current_period_start is not null then
        raise exception 'tenant % pays a second invoice inside its trial', v_tenant;
    end if;

    v_start := v_inv.period_start;
    v_end := v_inv.period_end;
    if v_state = 'read_only' then
        -- A transfer received before the lapse keeps the start the invoice has.
        v_start := greatest(v_next, v_paid_at);
        v_end := billing_period_end(v_start, v_inv.billing_interval);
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

-- The latest extension, or no row.
create function operator_tenant_extension(p_tenant uuid)
returns table (days integer, at text, actor_name text)
language plpgsql
security definer
set search_path = pg_catalog, public, pg_temp
as $$
begin
    perform set_config('app.tenant_id', p_tenant::text, true);
    return query
    select t.days, identity_utc_text(t.extended_at), t.actor::text
    from tenant_extension t
    where t.tenant_id = p_tenant;
    perform set_config('app.tenant_id', '', true);
end
$$;

-- Adds p_days days of 24 hours to the end of the unpaid trial or of the grace period that runs, and
-- answers what happened. The checks run in this order:
--
--   not_found             no tenant has the id
--   suspended             the tenant is suspended
--   nothing_to_extend     neither an unpaid trial nor a grace period runs
--   end_changed           it does not end at p_state_ends_at, compared in milliseconds
--   extended_before       only an Owner extends a tenant again
--   too_many_days         only an Owner gives more than 30 days of trial or 14 of grace
--   past_payment          the grace would end when a payment gives a period that is over
--   extended              the end moved, and the log has its entry
--
-- p_is_owner says whether the person has the Owner role. It locks the subscription first, as the
-- payment, the invoice job and the deletion do, and reads the clock after that lock.
create function operator_extend_tenant(
    p_tenant uuid,
    p_days integer,
    p_state_ends_at timestamptz,
    p_is_owner boolean,
    p_reason text,
    p_staff text,
    p_staff_id uuid
)
returns text
language plpgsql
security definer
set search_path = pg_catalog, public, pg_temp
as $$
declare
    v_now timestamptz;
    v_sub subscription;
    v_state text;
    v_end timestamptz;
    v_new_end timestamptz;
    v_outcome text := 'extended';
begin
    perform set_config('app.tenant_id', p_tenant::text, true);
    select s.* into v_sub from subscription s where s.tenant_id = p_tenant for update;
    if not found then
        perform set_config('app.tenant_id', '', true);
        return 'not_found';
    end if;
    v_now := clock_timestamp();
    v_state := subscription_state(v_sub, v_now);
    v_end := case v_state when 'trial' then v_sub.trial_ends_at
                          else subscription_grace_ends_at(v_sub, v_now) end;
    v_new_end := v_end + p_days * interval '24 hours';
    if v_state = 'suspended' then
        v_outcome := 'suspended';
    -- A trial with a stored period has paid its first invoice, which never changes.
    elsif v_state not in ('trial', 'grace')
            or (v_state = 'trial' and v_sub.current_period_start is not null) then
        v_outcome := 'nothing_to_extend';
    elsif date_trunc('milliseconds', v_end)
            is distinct from date_trunc('milliseconds', p_state_ends_at) then
        v_outcome := 'end_changed';
    elsif not p_is_owner
            and exists (select from tenant_extension t where t.tenant_id = p_tenant) then
        v_outcome := 'extended_before';
    elsif not p_is_owner and p_days > (case v_state when 'trial' then 30 else 14 end) then
        v_outcome := 'too_many_days';
    elsif v_state = 'grace' and v_new_end >= subscription_grace_ends_before(v_sub, v_now) then
        v_outcome := 'past_payment';
    end if;
    if v_outcome <> 'extended' then
        perform set_config('app.tenant_id', '', true);
        return v_outcome;
    end if;

    if v_state = 'trial' then
        -- The first period starts where the trial ends, so its invoice moves along.
        update invoice i
        set period_start = v_new_end, due_at = v_new_end,
            period_end = billing_period_end(v_new_end, i.billing_interval)
        where i.tenant_id = p_tenant and i.status = 'open';
        update subscription s set trial_ends_at = v_new_end where s.tenant_id = p_tenant;
    else
        update subscription s set grace_extended_to = v_new_end where s.tenant_id = p_tenant;
    end if;

    insert into tenant_extension as t (tenant_id, days, extended_at, actor)
    values (p_tenant, p_days, v_now, p_staff)
    on conflict (tenant_id) do update
    set days = excluded.days, extended_at = excluded.extended_at, actor = excluded.actor;
    insert into platform_audit (actor, action, staff_id, tenant_id, tenant_name, details)
    values (
        p_staff, 'tenant.extend', p_staff_id, p_tenant,
        (select t.name from tenant t where t.id = p_tenant),
        jsonb_build_object('state', v_state, 'days', p_days,
            'endsAt', identity_utc_text(v_new_end), 'reason', p_reason)
    );
    perform set_config('app.tenant_id', '', true);
    return v_outcome;
end
$$;

revoke all on function operator_tenant_extension(uuid) from public;
revoke all on function
    operator_extend_tenant(uuid, integer, timestamptz, boolean, text, text, uuid) from public;
grant execute on function operator_tenant_extension(uuid) to lumio_operator;
grant execute on function
    operator_extend_tenant(uuid, integer, timestamptz, boolean, text, text, uuid)
    to lumio_operator;
