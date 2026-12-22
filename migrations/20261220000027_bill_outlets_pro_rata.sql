-- Pro rata invoice lines (docs/contract/billing.md, "InvoiceLine"). An outlet that a paid invoice did
-- not charge for gets a line of its own on the next open invoice (src/billing/invoice.rs). The
-- line names the outlet, the paid invoice whose period it covers and the days it covers.

alter table invoice_line
    add column outlet_id uuid,
    add column covered_invoice_id uuid,
    add column covered_from timestamptz,
    add column covered_to timestamptz;

-- The foreign keys include the tenant, like every other one, so a line never names the outlet or
-- the invoice of another tenant.
alter table invoice_line
    add constraint invoice_line_tenant_id_outlet_id_fkey foreign key (tenant_id, outlet_id)
        references outlet (tenant_id, id) on delete restrict,
    add constraint invoice_line_tenant_id_covered_invoice_id_fkey
        foreign key (tenant_id, covered_invoice_id)
        references invoice (tenant_id, id) on delete restrict;

alter table invoice_line drop constraint invoice_line_kind_check;
alter table invoice_line add constraint invoice_line_kind_check
    check (kind in ('outlet_period', 'outlet_pro_rata'));

-- Position 1 is always the outlet_period line, which an amendment reads for the count and the
-- price (src/billing/invoice.rs). A pro rata line is for one outlet and covers whole days.
alter table invoice_line add constraint invoice_line_pro_rata_check check (
    (kind = 'outlet_period' and position = 1
        and num_nonnulls(outlet_id, covered_invoice_id, covered_from, covered_to) = 0)
    or (kind = 'outlet_pro_rata' and position >= 2
        and num_nulls(outlet_id, covered_invoice_id, covered_from, covered_to) = 0
        and quantity = 1 and covered_from < covered_to)
);

-- An outlet is billed once for a paid period, on whichever invoice carries the line. The lines of
-- outlet_period have nulls here and never collide. The index also serves the lookup of the lines
-- that cover a paid invoice and the foreign key.
create unique index invoice_line_tenant_id_covered_invoice_id_outlet_id_key
    on invoice_line (tenant_id, covered_invoice_id, outlet_id);

-- A line covers an invoice that is paid and ended before the invoice of the line starts. Paid is
-- final, so the check stays true afterwards. The policy has no role, so it binds lumio_owner too,
-- as paid_is_final_insert does.
create policy pro_rata_covers_a_paid_period on invoice_line as restrictive for insert
    with check (
        covered_invoice_id is null
        or exists (
            select from invoice c
            join invoice i on i.tenant_id = c.tenant_id
            where c.tenant_id = invoice_line.tenant_id and c.id = invoice_line.covered_invoice_id
                and c.status = 'paid' and i.id = invoice_line.invoice_id
                and c.period_end <= i.period_start
        )
    );

-- Still no update: an amendment deletes the lines of the open invoice and writes them again.
grant insert (outlet_id, covered_invoice_id, covered_from, covered_to) on invoice_line to lumio_app;
