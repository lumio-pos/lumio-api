use std::{
    ffi::OsString,
    net::{AddrParseError, SocketAddr},
};

use crate::db::DatabaseUrl;

const BIND_ADDR: &str = "LUMIO_BIND_ADDR";
const DATABASE_URL: &str = "LUMIO_DATABASE_URL";

// Caddy on the same VM is the only client, so loopback keeps the API off the network.
const DEFAULT_BIND_ADDR: &str = "127.0.0.1:8080";

#[derive(Debug)]
pub struct Config {
    pub bind_addr: SocketAddr,
    pub database_url: DatabaseUrl,
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("LUMIO_BIND_ADDR must be an IP address and port such as 127.0.0.1:8080, got {value:?}")]
    InvalidBindAddr {
        value: String,
        source: AddrParseError,
    },
    #[error("{name} is not set")]
    MissingDatabaseUrl { name: &'static str },
    #[error("{name} is not valid UTF-8")]
    DatabaseUrlNotUtf8 { name: &'static str },
    // The value is left out: it holds the password.
    #[error("{name} is not a valid PostgreSQL URL: {source}")]
    InvalidDatabaseUrl {
        name: &'static str,
        source: sqlx::Error,
    },
}

pub fn database_url(
    name: &'static str,
    lookup: impl Fn(&str) -> Option<OsString>,
) -> Result<DatabaseUrl, ConfigError> {
    lookup(name)
        .ok_or(ConfigError::MissingDatabaseUrl { name })?
        .into_string()
        .map_err(|_| ConfigError::DatabaseUrlNotUtf8 { name })?
        .parse()
        .map_err(|source| ConfigError::InvalidDatabaseUrl { name, source })
}

impl Config {
    pub fn from_env() -> Result<Self, ConfigError> {
        Self::from_lookup(|name| std::env::var_os(name))
    }

    // Takes the lookup as a function so tests need no process-wide env mutation.
    pub fn from_lookup(lookup: impl Fn(&str) -> Option<OsString>) -> Result<Self, ConfigError> {
        let raw = lookup(BIND_ADDR).unwrap_or_else(|| DEFAULT_BIND_ADDR.into());
        let value = raw.to_string_lossy();
        let bind_addr = value
            .parse()
            .map_err(|source| ConfigError::InvalidBindAddr {
                value: value.into_owned(),
                source,
            })?;
        Ok(Self {
            bind_addr,
            database_url: database_url(DATABASE_URL, lookup)?,
        })
    }
}
