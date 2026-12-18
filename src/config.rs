use std::{
    ffi::OsString,
    net::{AddrParseError, SocketAddr},
    sync::Arc,
};

use axum::http::Uri;

use crate::db::DatabaseUrl;

const BIND_ADDR: &str = "LUMIO_BIND_ADDR";
const DATABASE_URL: &str = "LUMIO_DATABASE_URL";
const WEB_ORIGIN: &str = "LUMIO_WEB_ORIGIN";

// Caddy on the same VM is the only client, so loopback keeps the API off the network.
const DEFAULT_BIND_ADDR: &str = "127.0.0.1:8080";

#[derive(Debug)]
pub struct Config {
    pub bind_addr: SocketAddr,
    pub database_url: DatabaseUrl,
    pub web_origin: WebOrigin,
}

/// The one origin the web back office is served from, as a browser writes it in the `Origin`
/// header: scheme, host and optional port, in lower case.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WebOrigin(Arc<str>);

impl WebOrigin {
    // A trailing slash is accepted and dropped, because an `Origin` header never has one and an
    // exact comparison would otherwise block every browser request.
    pub fn parse(value: &str) -> Option<Self> {
        let uri: Uri = value.parse().ok()?;
        let scheme = uri
            .scheme_str()
            .filter(|scheme| ["http", "https"].contains(scheme))?;
        let authority = uri
            .authority()
            .filter(|authority| !authority.as_str().contains('@'))?;
        // A browser never writes the default port, so it is dropped here too.
        let default_port = if scheme == "https" { 443 } else { 80 };
        let host = authority.host();
        let origin = match uri.port_u16().filter(|port| *port != default_port) {
            Some(port) => format!("{scheme}://{host}:{port}"),
            None => format!("{scheme}://{host}"),
        };
        (uri.query().is_none() && uri.path() == "/")
            .then(|| Self(Arc::from(origin.to_ascii_lowercase())))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("LUMIO_BIND_ADDR must be an IP address and port such as 127.0.0.1:8080, got {value:?}")]
    InvalidBindAddr {
        value: String,
        source: AddrParseError,
    },
    #[error("LUMIO_WEB_ORIGIN is not set")]
    MissingWebOrigin,
    // The value is left out: it may hold credentials.
    #[error(
        "LUMIO_WEB_ORIGIN must be an origin such as https://app.example.com, with no path, query or credentials"
    )]
    InvalidWebOrigin,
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
        let value = lookup(WEB_ORIGIN).ok_or(ConfigError::MissingWebOrigin)?;
        let web_origin =
            WebOrigin::parse(&value.to_string_lossy()).ok_or(ConfigError::InvalidWebOrigin)?;
        Ok(Self {
            bind_addr,
            database_url: database_url(DATABASE_URL, lookup)?,
            web_origin,
        })
    }
}
