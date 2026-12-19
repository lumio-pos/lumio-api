mod api;
mod config;
pub mod db;
mod identity;
mod mail;
mod permission;
mod server;
mod window;

pub use api::{ApiJson, app, openapi_json};
pub use config::{Config, ConfigError, MailConfig, WebOrigin, database_url};
pub use mail::{
    MailClientError, MailFrom, MailTransport, RESEND_ENDPOINT, ResendApiKey,
    install_crypto_provider,
};
pub use server::serve;
