-- The first and the last day of a discount, both included, as business dates of the outlet that
-- sells. A null has no limit on that side (docs/contract/selling-settings.md, "Discount").
alter table discount
    add column starts_on date,
    add column ends_on date,
    -- A check that is unknown passes, so one date alone is never refused.
    add constraint discount_period_check check (ends_on >= starts_on);

grant insert (starts_on, ends_on), update (starts_on, ends_on) on discount to lumio_app;
