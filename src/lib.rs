mod api;
mod audit;
mod config;
pub mod db;
mod display_name;
mod identity;
mod mail;
mod permission;
mod server;
mod window;

pub use api::{ApiJson, DevicePrincipal, DeviceState, app, openapi_json};
pub use config::{Config, ConfigError, MailConfig, WebOrigin, database_url};
pub use identity::PinIterations;
pub use mail::{
    MailClientError, MailFrom, MailTransport, RESEND_ENDPOINT, ResendApiKey,
    install_crypto_provider,
};
pub use server::serve;
