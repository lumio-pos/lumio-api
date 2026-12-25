// The integration tests are one binary, because each binary links the whole crate and starts a
// PostgreSQL server of its own. A new file goes in this directory and needs a `mod` line below:
// without it the file is not compiled and its tests never run. `tests/capture_logs.rs` stays
// apart, because its regression shows only in a process with one log capture.

#[path = "../common/mod.rs"]
mod common;

mod api;
mod audit;
mod auth;
mod auth_app;
mod auth_logs;
mod billing;
mod browser_errors;
mod browser_errors_logs;
mod catalogue;
mod catalogue_sync;
mod config;
mod database;
mod deletion;
mod device_principal;
mod devices;
mod devices_logs;
mod expenses;
mod invitations;
mod item_import;
mod item_photos;
mod jobs;
mod logs;
mod mail;
mod modifiers_recipes;
mod money_services;
mod operator;
mod outlets;
mod owner_dashboard;
mod password;
mod platform_audit;
mod platform_invoices;
mod platform_logs;
mod platform_roles;
mod platform_session;
mod platform_setup;
mod platform_sign_in;
mod platform_staff;
mod platform_tables;
mod platform_tenants;
mod push;
mod rate_limit;
mod receipts_printers;
mod refunds;
mod refunds_ingest;
mod reports;
mod roles;
mod sales;
mod sales_ingest;
mod selling_settings;
mod server;
mod session;
mod shifts;
mod staff;
mod staff_pin;
mod staff_pin_logs;
mod startup;
mod stock;
mod stock_late;
mod stock_sales;
mod subscription;
mod sync_pull;
mod sync_push;
mod sync_push_logs;
mod sync_stamps;
mod till_catalogue;
mod till_close;
mod till_refunds;
mod till_refunds_logs;
mod till_staff;
mod turnstile;
