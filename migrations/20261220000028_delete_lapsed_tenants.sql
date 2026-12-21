-- Deletes the data of a tenant 12 months after it became read_only (docs/contract/billing.md,
-- "Data retention"). The job in src/jobs/deletion.rs lists the tenants that are due and calls
-- identity_delete_tenant for each, one transaction per tenant.
--
-- Invoices, their lines and the platform audit rows are kept: they are Lumio's own sales records,
-- and nothing under tenant_id owns them. So the foreign keys from invoice to tenant and from
-- invoice_line to outlet go, and a kept row names a tenant or an outlet that no longer exists.

alter table invoice drop constraint invoice_tenant_id_fkey;
alter table invoice_line drop constraint invoice_line_tenant_id_outlet_id_fkey;

-- The policy replaces the foreign key that migration 27 made for the outlet, whose comment says a
-- line never names the outlet of another tenant: that is true of every new line again. It checks
-- inserts only, so the kept lines of a deleted tenant are not affected. It has no role, so it binds
-- lumio_owner too, as pro_rata_covers_a_paid_period does, and outlet row-level security hides the
-- outlets of other tenants from the app role.
create policy line_names_an_outlet_of_its_tenant on invoice_line as restrictive for insert
    with check (
        outlet_id is null
        or exists (
            select from outlet o
            where o.tenant_id = invoice_line.tenant_id and o.id = invoice_line.outlet_id
        )
    );

alter table platform_audit drop constraint platform_audit_action_check;
alter table platform_audit add constraint platform_audit_action_check
    check (action in ('invoice.mark_paid', 'tenant.deleted'));

-- A started business day cannot be deleted, so that no stored business date ever changes. A tenant
-- that is deleted has no business date left to keep, and the delete of its outlets would fail on the
-- rows the policy hides. Inside a SECURITY DEFINER function current_user is lumio_owner, and
-- lumio_app is never a member of that role (refuse_rls_bypass in src/db.rs), so the app keeps the
-- old rule. The policy stays restrictive and has no role, as before.
alter policy delete_only_pending on outlet_business_day
    using (effective_from > now() or current_user = 'lumio_owner');

-- A foreign key with on delete restrict checks the child table once for every deleted parent row.
-- Where the child has no index that starts with the key columns, each check reads every entry of
-- the tenant, and the deleted rows stay in the index until vacuum, so the delete of a busy tenant
-- would take hours. These eight cover the keys whose parent is a large table. The keys to tenant,
-- legal_entity, outlet, device, role, staff, tender and account have few parent rows each.
create index stock_movement_tenant_id_sale_id_sale_line_id_idx
    on stock_movement (tenant_id, sale_id, sale_line_id) where sale_id is not null;
create index stock_count_line_tenant_id_movement_id_idx
    on stock_count_line (tenant_id, movement_id) where movement_id is not null;
create index stock_count_line_tenant_id_item_id_idx on stock_count_line (tenant_id, item_id);
create index refund_line_tenant_id_sale_id_sale_line_id_idx
    on refund_line (tenant_id, sale_id, sale_line_id);
create index stock_level_tenant_id_item_id_idx on stock_level (tenant_id, item_id);
create index recipe_line_tenant_id_ingredient_id_idx on recipe_line (tenant_id, ingredient_id);
create index modifier_option_ingredient_tenant_id_ingredient_id_idx
    on modifier_option_ingredient (tenant_id, ingredient_id);
create index photo_blob_deletion_tenant_id_item_id_idx on photo_blob_deletion (tenant_id, item_id);

-- The instant the data of a tenant is deleted: 12 months, counted in UTC, after read_only starts.
-- Null while the tenant is in trial, active or in grace. The twin of `status` in
-- src/api/subscription.rs, and the 168 hours are its GRACE. Change them together. A tenant in trial
-- has no branch of its own here: the grace ends at least 168 hours after the end of the trial, so
-- the test of the grace answers it.
-- A month added to a date that does not exist in the later month, 29 February, lands on the last
-- day of that month, which is what src/api/subscription.rs does too.
--
-- It is not a SECURITY DEFINER function and has no grant: the two functions below use it, as
-- identity_utc_text is used. It is stable and not immutable, because adding an interval to a
-- timestamptz follows the session time zone, although 168 hours does not.
create function identity_deletion_at(
    p_trial_ends_at timestamptz,
    p_period_start timestamptz,
    p_period_end timestamptz,
    p_now timestamptz
)
returns timestamptz
language sql
stable
set search_path = pg_catalog, public, pg_temp
as $$
    select case
        when p_period_start <= p_now and p_now < p_period_end then null
        when p_now < g.grace_ends_at then null
        else ((g.grace_ends_at at time zone 'UTC') + interval '12 months') at time zone 'UTC'
    end
    from (
        select (case when p_period_end <= p_now then greatest(p_period_end, p_trial_ends_at)
                     else p_trial_ends_at end)
               + interval '168 hours' as grace_ends_at
    ) g
$$;

revoke all on function identity_deletion_at(timestamptz, timestamptz, timestamptz, timestamptz)
    from public;

-- The tenants whose data is due for deletion, at most p_batch (1 to 100). It uses the database
-- clock, as the purge functions do, so no caller can move what counts as due. The caller checks
-- again under the lock in identity_delete_tenant. It returns only ids.
--
-- The order changes with each UTC day. A tenant whose delete fails slowly, on the statement timeout
-- or a lock, would otherwise be first every day and use up the run before any other is started.
create function identity_tenants_due_for_deletion(p_batch integer)
returns table (tenant_id uuid)
language sql
stable
security definer
set search_path = pg_catalog, public, pg_temp
as $$
    select d.tenant_id
    from (
        select s.tenant_id, identity_deletion_at(
            s.trial_ends_at, s.current_period_start, s.current_period_end, now()) as due_at
        from subscription s
    ) d
    where d.due_at <= now()
    order by md5(d.tenant_id::text || ((now() at time zone 'UTC')::date)::text), d.tenant_id
    limit least(greatest(coalesce(p_batch, 1), 1), 100)
$$;

revoke all on function identity_tenants_due_for_deletion(integer) from public;
grant execute on function identity_tenants_due_for_deletion(integer) to lumio_app;

-- Deletes every row of the tenant, its accounts and their sessions included, and answers whether it
-- did. It answers false and changes nothing when the tenant has no subscription or is not due at
-- the database clock now: a payment may have moved it out of read_only since the job listed it. The
-- subscription is locked first, as the invoice job and operator_mark_invoice_paid lock it, so a
-- payment and a deletion never wait on each other in a circle.
--
-- Invoices, invoice lines and platform_audit are not touched. The delete runs in the caller's
-- transaction, so any error rolls back the whole tenant. Each delete names the table and filters
-- on the tenant itself, besides the policy, and tests/database.rs checks that every table with a
-- tenant_id is named here and that every child comes before its parent. The order follows the
-- foreign keys, which are all on delete restrict except those of credential, reset_token,
-- staff_outlet, invitation, device_enrolment_code, device_enrolment, push_token and push_outbox,
-- and those are deleted by name anyway.
create function identity_delete_tenant(p_tenant uuid)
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
        v_at := identity_deletion_at(
            v_sub.trial_ends_at, v_sub.current_period_start, v_sub.current_period_end, now());
    end if;
    if v_at is null or v_at > now() then
        perform set_config('app.tenant_id', '', true);
        return false;
    end if;

    delete from public.push_outbox t where t.tenant_id = p_tenant;
    delete from public.push_token t where t.tenant_id = p_tenant;
    delete from public.daily_item_sales_rollup t where t.tenant_id = p_tenant;
    delete from public.daily_sales_rollup t where t.tenant_id = p_tenant;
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
    delete from public.subscription t where t.tenant_id = p_tenant;
    delete from public.tenant t where t.id = p_tenant;

    insert into platform_audit (actor, action, tenant_id) values ('system', 'tenant.deleted', p_tenant);

    perform set_config('app.tenant_id', '', true);
    return true;
end
$$;

revoke all on function identity_delete_tenant(uuid) from public;
grant execute on function identity_delete_tenant(uuid) to lumio_app;

-- The command of LUM-70 answers not_found for an invoice of a deleted tenant, which has no
-- subscription any more, instead of raising: the invoice stays, and it is not payable. Everything
-- else is as in migrations/20261220000026_mark_invoice_paid.sql, and the grant stays with it.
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
