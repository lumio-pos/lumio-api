use std::{
    ffi::OsString,
    net::{AddrParseError, SocketAddr},
};

const BIND_ADDR: &str = "LUMIO_BIND_ADDR";

// Caddy on the same VM is the only client, so loopback keeps the API off the network.
const DEFAULT_BIND_ADDR: &str = "127.0.0.1:8080";

#[derive(Debug)]
pub struct Config {
    pub bind_addr: SocketAddr,
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("LUMIO_BIND_ADDR must be an IP address and port such as 127.0.0.1:8080, got {value:?}")]
    InvalidBindAddr {
        value: String,
        source: AddrParseError,
    },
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
        Ok(Self { bind_addr })
    }
}
