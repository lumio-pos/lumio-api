-- Lumio staff suspend a tenant and end the suspension (docs/contract/billing.md, "Extension and
-- suspension", and docs/contract/platform.md). A suspension lies over the dates and changes none of
-- them.

-- Who suspended the tenant and why, while the suspension runs. A table of its own without a grant,
-- because lumio_app reads the whole subscription and no operation of a tenant may return these. The
-- row goes when the suspension ends, and the log keeps both. It comes before the change of
-- subscription: its key locks tenant, and a sign-up locks tenant first and subscription second too.
create table tenant_suspension (
    tenant_id uuid not null,
    actor display_name not null,
    reason display_name not null,
    constraint tenant_suspension_pkey primary key (tenant_id),
    constraint tenant_suspension_tenant_id_fkey foreign key (tenant_id)
        references tenant (id) on delete restrict,
    constraint tenant_suspension_actor_check check (char_length(actor) between 1 and 100),
    constraint tenant_suspension_reason_check check (char_length(reason) between 1 and 200)
);

alter table tenant_suspension enable row level security;
alter table tenant_suspension force row level security;
create policy tenant_isolation on tenant_suspension
    using (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid)
    with check (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid);

-- lumio_app can read both, as every column of the row: the tenant learns when it was suspended.
alter table subscription
    add column suspended_at timestamptz,
    -- The end of the latest suspension, from which the tenant has 30 days before a deletion.
    add column suspension_ended_at timestamptz,
    add constraint subscription_suspension_check
        check (num_nonnulls(suspended_at, suspension_ended_at) <= 1);

alter table platform_audit
    drop constraint platform_audit_action_check,
    add constraint platform_audit_action_check check (action in (
        'invoice.mark_paid', 'tenant.deleted', 'tenant.suspend', 'tenant.unsuspend',
        'staff.sign_in', 'staff.sign_in_failed', 'staff.sign_out',
        'staff.create', 'staff.update', 'staff.delete',
        'staff.send_setup_link', 'staff.owner_link', 'staff.set_up',
        'role.create', 'role.update', 'role.delete'
    )),
    drop constraint platform_audit_tenant_id_check,
    add constraint platform_audit_tenant_id_check check (
        tenant_id is not null or action not in (
            'invoice.mark_paid', 'tenant.deleted', 'tenant.suspend', 'tenant.unsuspend')
    );

-- The three functions below are the twin of `by_dates` in src/api/subscription.rs. Change them
-- together. They take the whole row, so a new column changes no caller, and they have no grant: the
-- functions of the console and of the deletion use them.

-- When the grace of the latest lapse ends. While a trial or a paid period runs it means nothing.
create function subscription_grace_ends_at(p_sub subscription, p_now timestamptz)
returns timestamptz
language sql
stable
set search_path = pg_catalog, public, pg_temp
as $$
    -- The 168 hours are GRACE in src/api/subscription.rs and are in operator_mark_invoice_paid too.
    select (case when p_sub.current_period_end <= p_now
                     then greatest(p_sub.current_period_end, p_sub.trial_ends_at)
                 else p_sub.trial_ends_at end)
           + interval '168 hours'
$$;

-- The state that the console filters by: what the dates give, or `suspended`.
create function subscription_state(p_sub subscription, p_now timestamptz)
returns text
language sql
stable
set search_path = pg_catalog, public, pg_temp
as $$
    select case
        when p_sub.suspended_at is not null then 'suspended'
        when p_sub.current_period_start <= p_now and p_now < p_sub.current_period_end then 'active'
        when p_now < p_sub.trial_ends_at then 'trial'
        when p_now < subscription_grace_ends_at(p_sub, p_now) then 'grace'
        else 'read_only'
    end
$$;

-- The instant the data of a tenant is deleted: 12 months, counted in UTC, after read_only starts,
-- and not before 30 days after a suspension ended. Null in every other state and during a
-- suspension.
drop function identity_deletion_at(timestamptz, timestamptz, timestamptz, timestamptz);

create function identity_deletion_at(p_sub subscription, p_now timestamptz)
returns timestamptz
language sql
stable
set search_path = pg_catalog, public, pg_temp
as $$
    select case when subscription_state(p_sub, p_now) = 'read_only' then greatest(
        ((subscription_grace_ends_at(p_sub, p_now) at time zone 'UTC') + interval '12 months')
            at time zone 'UTC',
        p_sub.suspension_ended_at + interval '720 hours'
    ) end
$$;

revoke all on function subscription_grace_ends_at(subscription, timestamptz) from public;
revoke all on function subscription_state(subscription, timestamptz) from public;
revoke all on function identity_deletion_at(subscription, timestamptz) from public;

-- The function of 20261220000028 with the new identity_deletion_at.
create or replace function identity_tenants_due_for_deletion(p_batch integer)
returns table (tenant_id uuid)
language sql
stable
security definer
set search_path = pg_catalog, public, pg_temp
as $$
    select s.tenant_id
    from subscription s
    where identity_deletion_at(s, now()) <= now()
    order by md5(s.tenant_id::text || ((now() at time zone 'UTC')::date)::text), s.tenant_id
    limit least(greatest(coalesce(p_batch, 1), 1), 100)
$$;

-- The function of 20261223000060 with the new identity_deletion_at and the delete of
-- tenant_suspension.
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
    delete from public.subscription t where t.tenant_id = p_tenant;
    delete from public.tenant t where t.id = p_tenant;

    insert into platform_audit (actor, action, tenant_id) values ('system', 'tenant.deleted', p_tenant);

    perform set_config('app.tenant_id', '', true);
    return true;
end
$$;

-- The functions of 20261224700006 and 20261224700007 with the columns of the suspension, and the
-- shops with a filter by state. Its default keeps the release before this one working.
drop function operator_tenants(uuid, text);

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
    subscription_suspension_ended_at timestamptz
)
language sql
stable
security definer
set search_path = pg_catalog, public, pg_temp
as $$
    select t.name, t.created_at, s.tenant_id, s.trial_ends_at, s.current_period_start,
        s.current_period_end, s.billing_interval, s.created_at, s.updated_at,
        s.suspended_at, s.suspension_ended_at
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
    subscription_suspension_ended_at timestamptz
)
language sql
stable
security definer
set search_path = pg_catalog, public, pg_temp
as $$
    select i.id, i.number, i.status, i.billing_interval, i.period_start, i.period_end, i.issued_at,
        i.due_at, i.paid_at, i.payment_reference, i.buyer_name, t.name,
        s.tenant_id, s.trial_ends_at, s.current_period_start, s.current_period_end,
        s.billing_interval, s.created_at, s.updated_at, s.suspended_at, s.suspension_ended_at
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

-- The suspension that runs now, or no row.
create function operator_tenant_suspension(p_tenant uuid)
returns table (at text, actor_name text, reason text)
language plpgsql
security definer
set search_path = pg_catalog, public, pg_temp
as $$
begin
    perform set_config('app.tenant_id', p_tenant::text, true);
    return query
    select identity_utc_text(s.suspended_at), t.actor::text, t.reason::text
    from subscription s
    join tenant_suspension t on t.tenant_id = s.tenant_id
    where s.tenant_id = p_tenant;
    perform set_config('app.tenant_id', '', true);
end
$$;

-- Suspends the tenant and answers what happened:
--
--   suspended             the suspension runs, and the log has its entry
--   not_found             no tenant has the id
--   already_suspended     a suspension runs already, and nothing changed
--
-- It locks the subscription first, as the payment, the invoice job and the deletion do. The time is
-- the clock after that lock and not now(), which is from before the wait and could be earlier than
-- the end of the suspension before.
create function operator_suspend_tenant(
    p_tenant uuid,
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
    v_sub subscription;
    v_outcome text := 'suspended';
begin
    perform set_config('app.tenant_id', p_tenant::text, true);
    select s.* into v_sub from subscription s where s.tenant_id = p_tenant for update;
    if not found then
        v_outcome := 'not_found';
    elsif v_sub.suspended_at is not null then
        v_outcome := 'already_suspended';
    else
        update subscription s
        set suspended_at = clock_timestamp(), suspension_ended_at = null
        where s.tenant_id = p_tenant;
        insert into tenant_suspension (tenant_id, actor, reason)
        values (p_tenant, p_staff, p_reason);
        insert into platform_audit (actor, action, staff_id, tenant_id, tenant_name, details)
        values (
            p_staff, 'tenant.suspend', p_staff_id, p_tenant,
            (select t.name from tenant t where t.id = p_tenant),
            jsonb_build_object('reason', p_reason)
        );
    end if;
    perform set_config('app.tenant_id', '', true);
    return v_outcome;
end
$$;

-- Ends the suspension that started at p_suspended_at, which is compared in milliseconds, as the API
-- writes it. It answers `ended`, `not_found`, or `not_suspended` when none runs or another one does.
create function operator_unsuspend_tenant(
    p_tenant uuid,
    p_suspended_at timestamptz,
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
    v_sub subscription;
    v_outcome text := 'ended';
begin
    perform set_config('app.tenant_id', p_tenant::text, true);
    select s.* into v_sub from subscription s where s.tenant_id = p_tenant for update;
    if not found then
        v_outcome := 'not_found';
    elsif date_trunc('milliseconds', v_sub.suspended_at)
            is distinct from date_trunc('milliseconds', p_suspended_at) then
        v_outcome := 'not_suspended';
    else
        update subscription s
        set suspended_at = null, suspension_ended_at = clock_timestamp()
        where s.tenant_id = p_tenant;
        delete from tenant_suspension t where t.tenant_id = p_tenant;
        insert into platform_audit (actor, action, staff_id, tenant_id, tenant_name, details)
        values (
            p_staff, 'tenant.unsuspend', p_staff_id, p_tenant,
            (select t.name from tenant t where t.id = p_tenant),
            jsonb_build_object('reason', p_reason)
        );
    end if;
    perform set_config('app.tenant_id', '', true);
    return v_outcome;
end
$$;

revoke all on function operator_tenant_suspension(uuid) from public;
revoke all on function operator_suspend_tenant(uuid, text, text, uuid) from public;
revoke all on function operator_unsuspend_tenant(uuid, timestamptz, text, text, uuid) from public;
grant execute on function operator_tenant_suspension(uuid) to lumio_operator;
grant execute on function operator_suspend_tenant(uuid, text, text, uuid) to lumio_operator;
grant execute on function operator_unsuspend_tenant(uuid, timestamptz, text, text, uuid)
    to lumio_operator;
