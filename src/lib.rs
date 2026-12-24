mod api;
mod audit;
mod billing;
mod client_version;
mod config;
pub mod db;
mod display_name;
mod identity;
mod jobs;
mod mail;
mod permission;
mod photos;
mod platform;
mod push;
mod server;
mod turnstile;
mod window;

pub use api::{ApiJson, AppParts, app, openapi_json};
pub use billing::{BankAccount, BankDetail, BillingConfig, PlanPriceField, PlanPrices};
pub use client_version::{ClientVersion, MinVersions};
pub use config::{Config, ConfigError, MailConfig, WebOrigin, console_origin, database_url};
pub use identity::PinIterations;
pub use jobs::{Job, JobError, JobFuture, JobOutcome, JobReport, Runner, sync_invoices};
pub use mail::{
    MailClientError, MailFrom, MailTransport, RESEND_ENDPOINT, ResendApiKey,
    install_crypto_provider,
};
pub use photos::{
    PhotoClientError, PhotoConfig, PhotoContainerUrl, PhotoSas, PhotoStorage, PhotoStorageError,
};
pub use platform::{
    Console, ConsoleKey, CreatedOwnerLink, InvalidOwnerLink, OwnerLink, OwnerLinkError,
    create_owner_link,
};
pub use push::{FCM_ENDPOINT, FcmClient, FcmServiceAccount, ServiceAccountError};
pub use server::serve;
pub use turnstile::{TURNSTILE_ENDPOINT, Turnstile, TurnstileClientError, TurnstileSecret};
