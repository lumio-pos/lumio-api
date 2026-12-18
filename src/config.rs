use std::{
    ffi::OsString,
    net::{AddrParseError, SocketAddr},
    sync::Arc,
};

use axum::http::Uri;

use crate::{
    db::DatabaseUrl,
    mail::{MailFrom, ResendApiKey},
};

const BIND_ADDR: &str = "LUMIO_BIND_ADDR";
const DATABASE_URL: &str = "LUMIO_DATABASE_URL";
const WEB_ORIGIN: &str = "LUMIO_WEB_ORIGIN";
const ENVIRONMENT: &str = "LUMIO_ENV";
const RESEND_API_KEY: &str = "LUMIO_RESEND_API_KEY";
const MAIL_FROM: &str = "LUMIO_MAIL_FROM";

// Caddy on the same VM is the only client, so loopback keeps the API off the network.
const DEFAULT_BIND_ADDR: &str = "127.0.0.1:8080";

#[derive(Debug)]
pub struct Config {
    pub bind_addr: SocketAddr,
    pub database_url: DatabaseUrl,
    pub web_origin: WebOrigin,
    pub mail: MailConfig,
}

/// How the API sends email. The log transport sends nothing, so only a development setup may use it.
#[derive(Debug)]
pub enum MailConfig {
    Log,
    Resend {
        api_key: ResendApiKey,
        from: MailFrom,
    },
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
    #[error("LUMIO_ENV must be development or production")]
    InvalidEnvironment,
    #[error("LUMIO_RESEND_API_KEY is not set, and production has no other way to send email")]
    MissingResendApiKey,
    #[error("LUMIO_MAIL_FROM is not set, and sending email needs a sender")]
    MissingMailFrom,
    // The value is left out: for the key it is the secret.
    #[error("{name} is not valid UTF-8")]
    MailSettingNotUtf8 { name: &'static str },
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

// A variable that is set but empty counts as unset, as a blank line in an env file is meant.
fn mail_setting(
    name: &'static str,
    lookup: &impl Fn(&str) -> Option<OsString>,
) -> Result<Option<String>, ConfigError> {
    lookup(name)
        .map(|value| {
            value
                .into_string()
                .map_err(|_| ConfigError::MailSettingNotUtf8 { name })
        })
        .transpose()
        .map(|value| value.filter(|value| !value.is_empty()))
}

// Production is the default, so a deployment that forgets the variable fails to start instead of
// running with a transport that sends nothing.
fn mail_config(lookup: &impl Fn(&str) -> Option<OsString>) -> Result<MailConfig, ConfigError> {
    let development = match lookup(ENVIRONMENT)
        .as_deref()
        .and_then(|value| value.to_str())
    {
        None | Some("production") => false,
        Some("development") => true,
        Some(_) => return Err(ConfigError::InvalidEnvironment),
    };
    match (mail_setting(RESEND_API_KEY, lookup)?, development) {
        (Some(api_key), _) => Ok(MailConfig::Resend {
            api_key: ResendApiKey::new(api_key),
            from: MailFrom::new(
                mail_setting(MAIL_FROM, lookup)?.ok_or(ConfigError::MissingMailFrom)?,
            ),
        }),
        (None, true) => Ok(MailConfig::Log),
        (None, false) => Err(ConfigError::MissingResendApiKey),
    }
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
        let mail = mail_config(&lookup)?;
        Ok(Self {
            bind_addr,
            database_url: database_url(DATABASE_URL, lookup)?,
            web_origin,
            mail,
        })
    }
}
