use std::{
    ffi::OsString,
    net::{AddrParseError, SocketAddr},
    sync::Arc,
};

use axum::http::Uri;

use crate::{
    billing::{BankAccount, BankDetail, BillingConfig, PlanPriceField, PlanPrices, parse_rupiah},
    client_version::{ClientVersion, MinVersions},
    db::DatabaseUrl,
    identity::PinIterations,
    mail::{MailFrom, ResendApiKey},
    photos::{PhotoConfig, PhotoContainerUrl, PhotoSas},
    platform::ConsoleKey,
    push::{FcmServiceAccount, ServiceAccountError},
    turnstile::TurnstileSecret,
};

const BIND_ADDR: &str = "LUMIO_BIND_ADDR";
const DATABASE_URL: &str = "LUMIO_DATABASE_URL";
const WEB_ORIGIN: &str = "LUMIO_WEB_ORIGIN";
const ENVIRONMENT: &str = "LUMIO_ENV";
const RESEND_API_KEY: &str = "LUMIO_RESEND_API_KEY";
const MAIL_FROM: &str = "LUMIO_MAIL_FROM";
const PHOTO_CONTAINER_URL: &str = "LUMIO_PHOTO_CONTAINER_URL";
const PHOTO_CONTAINER_SAS: &str = "LUMIO_PHOTO_CONTAINER_SAS";
const FCM_SERVICE_ACCOUNT_FILE: &str = "LUMIO_FCM_SERVICE_ACCOUNT_FILE";
const PIN_ITERATIONS: &str = "LUMIO_PIN_ITERATIONS";
const MIN_VERSION_CASHIER_ANDROID: &str = "LUMIO_MIN_VERSION_CASHIER_ANDROID";
const MIN_VERSION_CASHIER_DESKTOP: &str = "LUMIO_MIN_VERSION_CASHIER_DESKTOP";
const PLAN_MONTHLY_PER_OUTLET: &str = "LUMIO_PLAN_MONTHLY_PER_OUTLET";
const PLAN_YEARLY_PER_OUTLET: &str = "LUMIO_PLAN_YEARLY_PER_OUTLET";
const BANK_NAME: &str = "LUMIO_BANK_NAME";
const BANK_ACCOUNT_NUMBER: &str = "LUMIO_BANK_ACCOUNT_NUMBER";
const BANK_ACCOUNT_HOLDER: &str = "LUMIO_BANK_ACCOUNT_HOLDER";
const CONSOLE_ORIGIN: &str = "LUMIO_CONSOLE_ORIGIN";
const OPERATOR_DATABASE_URL: &str = "LUMIO_OPERATOR_DATABASE_URL";
const CONSOLE_KEY: &str = "LUMIO_CONSOLE_KEY";
const TURNSTILE_SECRET_KEY: &str = "LUMIO_TURNSTILE_SECRET_KEY";

// Caddy on the same VM is the only client, so loopback keeps the API off the network.
const DEFAULT_BIND_ADDR: &str = "127.0.0.1:8080";

#[derive(Debug)]
pub struct Config {
    pub development: bool,
    pub bind_addr: SocketAddr,
    pub database_url: DatabaseUrl,
    pub web_origin: WebOrigin,
    pub mail: MailConfig,
    /// None when no secret key is set: `startRegistration` then has no challenge.
    pub turnstile: Option<TurnstileSecret>,
    /// None only in development: item photos are off, and `uploadItemPhoto` answers 503.
    pub photos: Option<PhotoConfig>,
    /// None when no key file is set: push alerts are off in any environment, and the API says so
    /// when it starts.
    pub fcm: Option<FcmServiceAccount>,
    pub pin_iterations: PinIterations,
    pub min_versions: MinVersions,
    /// The prices and the bank account of the subscription. They have no default in any environment.
    pub billing: BillingConfig,
    /// None when no setting of the console of Lumio staff is set. A mistake in one of them switches
    /// the console off and must not stop the API that the shops use, so it is kept here and is no
    /// error of `from_lookup`.
    pub console: Result<Option<ConsoleConfig>, ConfigError>,
}

/// What the console of Lumio staff needs (`docs/contract/platform.md`).
#[derive(Debug)]
pub struct ConsoleConfig {
    pub origin: WebOrigin,
    /// The URL of the `lumio_operator` role.
    pub operator_database_url: DatabaseUrl,
    pub key: ConsoleKey,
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

    /// What a browser sends in `Host` for this origin: the text after `://`.
    pub(crate) fn authority(&self) -> &str {
        self.0
            .split_once("://")
            .map_or(&self.0, |(_, authority)| authority)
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
    #[error(
        "LUMIO_MAIL_FROM must be an address such as no-reply@example.com or Lumio <no-reply@example.com>"
    )]
    InvalidMailFrom,
    // The value is left out: it is the secret.
    #[error("LUMIO_RESEND_API_KEY must be printable ASCII with no spaces")]
    InvalidResendApiKey,
    // The value is left out: it is the secret.
    #[error("LUMIO_TURNSTILE_SECRET_KEY must be printable ASCII with no spaces")]
    InvalidTurnstileSecret,
    #[error(
        "LUMIO_PHOTO_CONTAINER_URL and LUMIO_PHOTO_CONTAINER_SAS are not set, and production has no other way to store item photos"
    )]
    MissingPhotoStorage,
    #[error(
        "{name} is not set, and item photos need both LUMIO_PHOTO_CONTAINER_URL and LUMIO_PHOTO_CONTAINER_SAS"
    )]
    IncompletePhotoStorage { name: &'static str },
    // The value is left out: it may hold credentials.
    #[error(
        "LUMIO_PHOTO_CONTAINER_URL must be a container URL such as https://account.blob.core.windows.net/photos, with a path and no query or credentials"
    )]
    InvalidPhotoContainerUrl,
    #[error("LUMIO_PHOTO_CONTAINER_URL must use https in production")]
    InsecurePhotoContainerUrl,
    // The value is left out: it is the secret.
    #[error(
        "LUMIO_PHOTO_CONTAINER_SAS must be the query string of a container SAS: printable ASCII with no spaces and no leading ?, with sr=c, a sig, and sp holding r, c, w and d"
    )]
    InvalidPhotoSas,
    // The file is left out of both: it holds the key.
    #[error("LUMIO_FCM_SERVICE_ACCOUNT_FILE cannot be read: {0}")]
    UnreadableFcmServiceAccountFile(std::io::ErrorKind),
    #[error("LUMIO_FCM_SERVICE_ACCOUNT_FILE is not a usable service account key: {0}")]
    InvalidFcmServiceAccount(ServiceAccountError),
    #[error("LUMIO_PIN_ITERATIONS must be a whole number from 1 to 2147483647")]
    InvalidPinIterations,
    #[error("{name} must be a version of 1 to 4 numbers separated by dots, such as 1.4.2")]
    InvalidMinVersion { name: &'static str },
    #[error("LUMIO_WEB_ORIGIN must use https in production")]
    InsecureWebOrigin,
    #[error("LUMIO_CONSOLE_ORIGIN is not set")]
    MissingConsoleOrigin,
    // The value is left out: it may hold credentials.
    #[error(
        "LUMIO_CONSOLE_ORIGIN must be an origin such as https://console.example.com, with no path, query or credentials"
    )]
    InvalidConsoleOrigin,
    #[error("LUMIO_CONSOLE_ORIGIN must use https in production")]
    InsecureConsoleOrigin,
    #[error("{name} is not set")]
    MissingDatabaseUrl { name: &'static str },
    #[error("{name} is not set, and the subscription has no default for it")]
    MissingSetting { name: &'static str },
    // The value is left out of all three: the bank details are not for a log.
    #[error("{name} must be a whole number of rupiah from 1 to 1000000000, in digits only")]
    InvalidPlanPrice { name: &'static str },
    #[error(
        "{name} is not valid: a bank name and a holder are 1 to 100 printable characters, and an account number is up to 40 digits, spaces and dashes with at least one digit"
    )]
    InvalidBankDetail { name: &'static str },
    // The value is left out: it may hold a password or the key.
    #[error("{name} is not valid UTF-8")]
    NotUtf8 { name: &'static str },
    // The value is left out: it holds the password.
    #[error("{name} is not a valid PostgreSQL URL: {source}")]
    InvalidDatabaseUrl {
        name: &'static str,
        source: sqlx::Error,
    },
    #[error(
        "{name} is not set, and the console needs LUMIO_CONSOLE_ORIGIN, LUMIO_OPERATOR_DATABASE_URL and LUMIO_CONSOLE_KEY"
    )]
    IncompleteConsole { name: &'static str },
    #[error("LUMIO_CONSOLE_ORIGIN must be another origin than LUMIO_WEB_ORIGIN")]
    SharedConsoleOrigin,
    // The value is left out: it is the secret.
    #[error("LUMIO_CONSOLE_KEY must be 64 hex characters, such as openssl rand -hex 32 prints")]
    InvalidConsoleKey,
}

pub fn database_url(
    name: &'static str,
    lookup: impl Fn(&str) -> Option<OsString>,
) -> Result<DatabaseUrl, ConfigError> {
    lookup(name)
        .ok_or(ConfigError::MissingDatabaseUrl { name })?
        .into_string()
        .map_err(|_| ConfigError::NotUtf8 { name })?
        .parse()
        .map_err(|source| ConfigError::InvalidDatabaseUrl { name, source })
}

/// The origin of the console of Lumio staff, where a set-up link leads. The link is a credential, so
/// only development may send it over plain http.
pub fn console_origin(lookup: impl Fn(&str) -> Option<OsString>) -> Result<WebOrigin, ConfigError> {
    let value =
        optional_setting(CONSOLE_ORIGIN, &lookup)?.ok_or(ConfigError::MissingConsoleOrigin)?;
    parse_console_origin(&value, development(&lookup)?)
}

fn parse_console_origin(value: &str, development: bool) -> Result<WebOrigin, ConfigError> {
    let origin = WebOrigin::parse(value).ok_or(ConfigError::InvalidConsoleOrigin)?;
    if !development && !origin.as_str().starts_with("https://") {
        return Err(ConfigError::InsecureConsoleOrigin);
    }
    Ok(origin)
}

// A variable that is set but empty counts as unset, as a blank line in an env file is meant.
fn optional_setting(
    name: &'static str,
    lookup: &impl Fn(&str) -> Option<OsString>,
) -> Result<Option<String>, ConfigError> {
    lookup(name)
        .map(|value| {
            value
                .into_string()
                .map_err(|_| ConfigError::NotUtf8 { name })
        })
        .transpose()
        .map(|value| value.filter(|value| !value.is_empty()))
}

// Production is the default, so a deployment that forgets the variable fails to start instead of
// running with a transport that sends nothing.
fn development(lookup: &impl Fn(&str) -> Option<OsString>) -> Result<bool, ConfigError> {
    match optional_setting(ENVIRONMENT, lookup)?.as_deref() {
        None | Some("production") => Ok(false),
        Some("development") => Ok(true),
        Some(_) => Err(ConfigError::InvalidEnvironment),
    }
}

fn mail_config(
    development: bool,
    lookup: &impl Fn(&str) -> Option<OsString>,
) -> Result<MailConfig, ConfigError> {
    match (optional_setting(RESEND_API_KEY, lookup)?, development) {
        (Some(api_key), _) => {
            let from = optional_setting(MAIL_FROM, lookup)?.ok_or(ConfigError::MissingMailFrom)?;
            Ok(MailConfig::Resend {
                api_key: ResendApiKey::parse(api_key).ok_or(ConfigError::InvalidResendApiKey)?,
                from: MailFrom::parse(&from).ok_or(ConfigError::InvalidMailFrom)?,
            })
        }
        (None, true) => Ok(MailConfig::Log),
        (None, false) => Err(ConfigError::MissingResendApiKey),
    }
}

fn turnstile_config(
    lookup: &impl Fn(&str) -> Option<OsString>,
) -> Result<Option<TurnstileSecret>, ConfigError> {
    optional_setting(TURNSTILE_SECRET_KEY, lookup)?
        .map(|key| TurnstileSecret::parse(key).ok_or(ConfigError::InvalidTurnstileSecret))
        .transpose()
}

// Both or neither: one without the other cannot work, so it fails at startup in every
// environment. Neither means photos are off, which only development allows.
fn photo_config(
    development: bool,
    lookup: &impl Fn(&str) -> Option<OsString>,
) -> Result<Option<PhotoConfig>, ConfigError> {
    let (url, sas) = match (
        optional_setting(PHOTO_CONTAINER_URL, lookup)?,
        optional_setting(PHOTO_CONTAINER_SAS, lookup)?,
    ) {
        (Some(url), Some(sas)) => (url, sas),
        (None, None) if development => return Ok(None),
        (None, None) => return Err(ConfigError::MissingPhotoStorage),
        (None, Some(_)) => {
            return Err(ConfigError::IncompletePhotoStorage {
                name: PHOTO_CONTAINER_URL,
            });
        }
        (Some(_), None) => {
            return Err(ConfigError::IncompletePhotoStorage {
                name: PHOTO_CONTAINER_SAS,
            });
        }
    };
    let container_url =
        PhotoContainerUrl::parse(&url).ok_or(ConfigError::InvalidPhotoContainerUrl)?;
    // The photo URLs are public and the SAS travels in the API's own requests, so production
    // keeps both off plain http. The stand-in of a test and a local emulator run on http.
    if !development && !container_url.is_https() {
        return Err(ConfigError::InsecurePhotoContainerUrl);
    }
    let sas = PhotoSas::parse(sas).ok_or(ConfigError::InvalidPhotoSas)?;
    Ok(Some(PhotoConfig { container_url, sas }))
}

// The path of the key file that Google gives for a service account. Unset means no push alerts,
// which every environment may run without until the Firebase project exists.
fn fcm_config(
    development: bool,
    lookup: &impl Fn(&str) -> Option<OsString>,
) -> Result<Option<FcmServiceAccount>, ConfigError> {
    let Some(path) = optional_setting(FCM_SERVICE_ACCOUNT_FILE, lookup)? else {
        return Ok(None);
    };
    let json = std::fs::read_to_string(path)
        .map_err(|error| ConfigError::UnreadableFcmServiceAccountFile(error.kind()))?;
    FcmServiceAccount::parse(&json, development)
        .map(Some)
        .map_err(ConfigError::InvalidFcmServiceAccount)
}

// A setting that has no default: unset or empty fails startup in every environment.
fn required_setting(
    name: &'static str,
    lookup: &impl Fn(&str) -> Option<OsString>,
) -> Result<String, ConfigError> {
    optional_setting(name, lookup)?.ok_or(ConfigError::MissingSetting { name })
}

fn plan_price(
    name: &'static str,
    lookup: &impl Fn(&str) -> Option<OsString>,
) -> Result<i64, ConfigError> {
    parse_rupiah(&required_setting(name, lookup)?).ok_or(ConfigError::InvalidPlanPrice { name })
}

fn billing_config(
    lookup: &impl Fn(&str) -> Option<OsString>,
) -> Result<BillingConfig, ConfigError> {
    let monthly = plan_price(PLAN_MONTHLY_PER_OUTLET, lookup)?;
    let yearly = plan_price(PLAN_YEARLY_PER_OUTLET, lookup)?;
    let prices =
        PlanPrices::new(monthly, yearly).map_err(|field| ConfigError::InvalidPlanPrice {
            name: match field {
                PlanPriceField::Monthly => PLAN_MONTHLY_PER_OUTLET,
                PlanPriceField::Yearly => PLAN_YEARLY_PER_OUTLET,
            },
        })?;
    let bank_name = required_setting(BANK_NAME, lookup)?;
    let account_number = required_setting(BANK_ACCOUNT_NUMBER, lookup)?;
    let account_holder = required_setting(BANK_ACCOUNT_HOLDER, lookup)?;
    let bank =
        BankAccount::new(&bank_name, &account_number, &account_holder).map_err(|detail| {
            ConfigError::InvalidBankDetail {
                name: match detail {
                    BankDetail::Name => BANK_NAME,
                    BankDetail::AccountNumber => BANK_ACCOUNT_NUMBER,
                    BankDetail::AccountHolder => BANK_ACCOUNT_HOLDER,
                },
            }
        })?;
    Ok(BillingConfig { prices, bank })
}

// All three or none: one without the others cannot work.
fn console_config(
    development: bool,
    web_origin: &WebOrigin,
    lookup: &impl Fn(&str) -> Option<OsString>,
) -> Result<Option<ConsoleConfig>, ConfigError> {
    let origin = optional_setting(CONSOLE_ORIGIN, lookup)?;
    let operator_url = optional_setting(OPERATOR_DATABASE_URL, lookup)?;
    let key = optional_setting(CONSOLE_KEY, lookup)?;
    if origin.is_none() && operator_url.is_none() && key.is_none() {
        return Ok(None);
    }
    let required =
        |setting: Option<String>, name| setting.ok_or(ConfigError::IncompleteConsole { name });
    let origin = required(origin, CONSOLE_ORIGIN)?;
    required(operator_url, OPERATOR_DATABASE_URL)?;
    let key = required(key, CONSOLE_KEY)?;

    let origin = parse_console_origin(&origin, development)?;
    if origin == *web_origin {
        return Err(ConfigError::SharedConsoleOrigin);
    }
    let operator_database_url = database_url(OPERATOR_DATABASE_URL, lookup)?;
    let key = ConsoleKey::parse(&key).ok_or(ConfigError::InvalidConsoleKey)?;
    Ok(Some(ConsoleConfig {
        origin,
        operator_database_url,
        key,
    }))
}

fn pin_iterations(
    lookup: &impl Fn(&str) -> Option<OsString>,
) -> Result<PinIterations, ConfigError> {
    optional_setting(PIN_ITERATIONS, lookup)?.map_or(Ok(PinIterations::DEFAULT), |value| {
        value
            .parse()
            .ok()
            .and_then(PinIterations::new)
            .ok_or(ConfigError::InvalidPinIterations)
    })
}

// Unset means no minimum, so no app is asked to update.
fn min_version(
    name: &'static str,
    lookup: &impl Fn(&str) -> Option<OsString>,
) -> Result<ClientVersion, ConfigError> {
    optional_setting(name, lookup)?.map_or(Ok(ClientVersion::default()), |value| {
        ClientVersion::parse(&value).ok_or(ConfigError::InvalidMinVersion { name })
    })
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
        // The `__Host-` session cookie and the reset link both need https, so production never
        // accepts a plain http origin.
        let development = development(&lookup)?;
        if !development && !web_origin.as_str().starts_with("https://") {
            return Err(ConfigError::InsecureWebOrigin);
        }
        let mail = mail_config(development, &lookup)?;
        let turnstile = turnstile_config(&lookup)?;
        let photos = photo_config(development, &lookup)?;
        let fcm = fcm_config(development, &lookup)?;
        let pin_iterations = pin_iterations(&lookup)?;
        let billing = billing_config(&lookup)?;
        let min_versions = MinVersions {
            cashier_android: min_version(MIN_VERSION_CASHIER_ANDROID, &lookup)?,
            cashier_desktop: min_version(MIN_VERSION_CASHIER_DESKTOP, &lookup)?,
        };
        let console = console_config(development, &web_origin, &lookup);
        Ok(Self {
            development,
            bind_addr,
            database_url: database_url(DATABASE_URL, lookup)?,
            web_origin,
            mail,
            turnstile,
            photos,
            fcm,
            pin_iterations,
            min_versions,
            billing,
            console,
        })
    }
}
