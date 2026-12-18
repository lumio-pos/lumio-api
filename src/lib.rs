mod api;
mod config;
pub mod db;
mod identity;
mod mail;
mod permission;
mod server;

pub use api::{ApiJson, app, openapi_json};
pub use config::{Config, ConfigError, MailConfig, WebOrigin, database_url};
#[cfg(feature = "test-outbox")]
pub use mail::{Mail, Outbox};
pub use mail::{MailError, MailFrom, MailTransport, RESEND_ENDPOINT, ResendApiKey};
pub use server::serve;
