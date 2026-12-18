mod api;
mod config;
pub mod db;
mod identity;
mod mail;
mod permission;
mod server;

pub use api::{ApiJson, app, openapi_json};
pub use config::{Config, ConfigError, WebOrigin, database_url};
pub use server::serve;
