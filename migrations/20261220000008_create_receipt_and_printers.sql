-- The receipt settings of each outlet and the printers of each cashier device
-- (docs/contract/selling-settings.md, "ReceiptSettings" and "DevicePrinter"). No backfill: FORCE
-- row-level security hides every row from the migration role, and no deployed tenant exists
-- before the first release.

-- One row per outlet, made with the outlet. A null text prints nothing.
create table receipt_settings (
    tenant_id uuid not null,
    outlet_id uuid not null,
    header_text text,
    footer_text text,
    paper_width text not null default 'mm58',
    order_ticket_enabled boolean not null default true,
    updated_at timestamptz not null default now(),
    constraint receipt_settings_pkey primary key (tenant_id, outlet_id),
    constraint receipt_settings_tenant_id_outlet_id_fkey foreign key (tenant_id, outlet_id)
        references outlet (tenant_id, id) on delete restrict,
    -- An empty text is stored as null, so there is one way to print nothing.
    constraint receipt_settings_header_text_check
        check (char_length(header_text) between 1 and 300),
    constraint receipt_settings_footer_text_check
        check (char_length(footer_text) between 1 and 300),
    constraint receipt_settings_paper_width_check check (paper_width in ('mm58', 'mm80'))
);

create trigger receipt_settings_set_updated_at
    before update on receipt_settings
    for each row
    when (old *<> new)
    execute function set_updated_at();

alter table receipt_settings enable row level security;
alter table receipt_settings force row level security;

create policy tenant_isolation on receipt_settings
    using (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid)
    with check (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid);

grant select, insert (tenant_id, outlet_id),
    update (header_text, footer_text, paper_width, order_ticket_enabled)
    on receipt_settings to lumio_app;

-- A printer a cashier device prints to. A device holds at most 5, which the code keeps under the
-- lock of the device row. The database keeps at most one default per device: that there is one
-- while any printer exists is the code's rule too.
create table device_printer (
    tenant_id uuid not null,
    id uuid not null,
    device_id uuid not null,
    name display_name not null,
    connection text not null,
    address display_name not null,
    -- Null uses the paper width of the outlet.
    paper_width text,
    is_default boolean not null default false,
    -- SHA-256 of the fields of the create request, so a repeat of it can be told from a reused id.
    create_hash bytea not null,
    created_at timestamptz not null default now(),
    updated_at timestamptz not null default now(),
    constraint device_printer_pkey primary key (tenant_id, id),
    constraint device_printer_tenant_id_device_id_fkey foreign key (tenant_id, device_id)
        references device (tenant_id, id) on delete restrict,
    constraint device_printer_name_check check (char_length(name) between 1 and 40),
    constraint device_printer_connection_check
        check (connection in ('bluetooth', 'usb', 'network')),
    constraint device_printer_address_check check (char_length(address) between 1 and 100),
    constraint device_printer_paper_width_check check (paper_width in ('mm58', 'mm80')),
    constraint device_printer_create_hash_check check (length(create_hash) = 32)
);

create unique index device_printer_tenant_id_device_id_default_key
    on device_printer (tenant_id, device_id) where is_default;

-- The list, the count and the promotion of the oldest printer of a device.
create index device_printer_tenant_id_device_id_created_at_idx
    on device_printer (tenant_id, device_id, created_at, id);

create trigger device_printer_set_updated_at
    before update on device_printer
    for each row
    when (old *<> new)
    execute function set_updated_at();

alter table device_printer enable row level security;
alter table device_printer force row level security;

create policy tenant_isolation on device_printer
    using (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid)
    with check (tenant_id = nullif(current_setting('app.tenant_id', true), '')::uuid);

-- Ids are made by the client, and the device and the key of a printer never change. No sale names
-- a printer, so a record is really deleted.
grant select, insert (tenant_id, id, device_id, name, connection, address, paper_width, is_default, create_hash),
    update (name, connection, address, paper_width, is_default),
    delete
    on device_printer to lumio_app;
