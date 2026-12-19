use std::{fmt, sync::Arc, time::Duration};

use reqwest::{Client, StatusCode, redirect::Policy};
use serde::Serialize;

use crate::{
    WebOrigin,
    identity::{Email, RegistrationCode, ResetToken},
};

/// Where the real transport sends mail.
pub const RESEND_ENDPOINT: &str = "https://api.resend.com/emails";

// A slow Resend must not pile up tasks on the 1 GB VM, and nothing is retried.
const SEND_TIMEOUT: Duration = Duration::from_secs(10);

// The lifetimes the identity migrations give the code and the link.
const CODE_MINUTES: u32 = 10;
const LINK_MINUTES: u32 = 30;

/// An email the API sends. It has no `Debug`, so no log line can print the code, the token or the
/// address in it.
pub enum Message {
    RegistrationCode { to: Email, code: RegistrationCode },
    AccountExists { to: Email },
    PasswordReset { to: Email, token: ResetToken },
}

impl Message {
    // The link is built here from the configured origin and nowhere else, so a request header can
    // never point it at another site.
    fn render(&self, web_origin: &WebOrigin) -> Mail {
        let origin = web_origin.as_str();
        let (kind, to, subject, text) = match self {
            Self::RegistrationCode { to, code } => (
                "registration_code",
                to,
                "Your Lumio sign-up code",
                format!(
                    "Your Lumio sign-up code is {}.\n\nIt is valid for {CODE_MINUTES} minutes. \
                     If you did not ask for it, ignore this email.",
                    code.as_str()
                ),
            ),
            Self::AccountExists { to } => (
                "account_exists",
                to,
                "You already have a Lumio account",
                format!(
                    "Someone asked to sign up with this address, but it already has a Lumio \
                     account.\n\nSign in at {origin}. If you forgot your password, reset it from \
                     the sign-in page. If you did not ask to sign up, ignore this email."
                ),
            ),
            Self::PasswordReset { to, token } => (
                "password_reset",
                to,
                "Reset your Lumio password",
                format!(
                    "Open this link to choose a new password:\n\n{origin}/reset-password#token={}\n\n\
                     The link is valid for {LINK_MINUTES} minutes and works once. If you did not \
                     ask for it, ignore this email.",
                    token.as_str()
                ),
            ),
        };
        Mail {
            kind,
            to: to.as_str().to_owned(),
            subject,
            text,
        }
    }
}

/// The rendered email, as the transport sends it. It has no `Debug`, for the reason `Message` has none.
struct Mail {
    kind: &'static str,
    to: String,
    subject: &'static str,
    text: String,
}

/// The Resend API key. It has no `Display`, and `Debug` hides it.
pub struct ResendApiKey(String);

impl ResendApiKey {
    /// Printable ASCII with no space, so the key always makes a valid header.
    pub fn parse(raw: String) -> Option<Self> {
        (!raw.is_empty() && raw.chars().all(|c| c.is_ascii_graphic())).then_some(Self(raw))
    }
}

impl fmt::Debug for ResendApiKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ResendApiKey(<hidden>)")
    }
}

/// The sender of every email: an address, or a name and an address in angle brackets, such as
/// `Lumio <no-reply@example.com>`.
#[derive(Debug)]
pub struct MailFrom(String);

impl MailFrom {
    /// Keeps `raw` as it is. A sender Resend would refuse is turned away here, so it fails at
    /// startup and not at every send.
    pub fn parse(raw: &str) -> Option<Self> {
        let (name, address) = match raw.strip_suffix('>').and_then(|rest| rest.rsplit_once('<')) {
            Some((name, address)) => (name.trim(), address),
            None => ("", raw),
        };
        let name_ok = !name
            .chars()
            .any(|c| c.is_control() || matches!(c, '"' | '<' | '>'));
        let address_ok =
            Email::parse(address).is_some_and(|email| email.as_str().eq_ignore_ascii_case(address));
        (name_ok && address_ok).then(|| Self(raw.to_owned()))
    }
}

/// Why an email was not sent. It holds a status or a kind and never the request, the response or
/// the `reqwest` error, whose text can name the URL and which carries nothing we would want in a log.
#[derive(Debug, thiserror::Error)]
enum MailError {
    #[error("Resend answered {0}")]
    Status(StatusCode),
    #[error("the request to Resend timed out")]
    Timeout,
    #[error("the connection to Resend failed")]
    Connect,
    #[error("the request to Resend failed")]
    Request,
}

impl MailError {
    fn from_request(error: &reqwest::Error) -> Self {
        if error.is_timeout() {
            Self::Timeout
        } else if error.is_connect() {
            Self::Connect
        } else {
            Self::Request
        }
    }
}

/// How emails leave the API. The log transport only says that a mail would go out and never logs
/// the recipient, the code or the link, which are secrets in a log.
#[derive(Clone)]
pub struct MailTransport(Kind);

#[derive(Clone)]
enum Kind {
    Log,
    Resend(Arc<Resend>),
}

struct Resend {
    client: Client,
    endpoint: String,
    key: ResendApiKey,
    from: MailFrom,
}

#[derive(Serialize)]
struct ResendRequest<'a> {
    from: &'a str,
    to: [&'a str; 1],
    subject: &'a str,
    text: &'a str,
}

impl Resend {
    async fn send(&self, mail: &Mail) -> Result<(), MailError> {
        let body = ResendRequest {
            from: &self.from.0,
            to: [&mail.to],
            subject: mail.subject,
            text: &mail.text,
        };
        let response = self
            .client
            .post(&self.endpoint)
            .bearer_auth(&self.key.0)
            .json(&body)
            .send()
            .await
            .map_err(|error| MailError::from_request(&error))?;
        let status = response.status();
        if status.is_success() {
            Ok(())
        } else {
            Err(MailError::Status(status))
        }
    }
}

impl MailTransport {
    pub fn log() -> Self {
        Self(Kind::Log)
    }

    // The endpoint is a parameter so a test can point it at a local server. The error of a failed
    // build is kept: it names no URL or request, and it says why, such as an empty root store.
    pub fn resend(
        endpoint: &str,
        key: ResendApiKey,
        from: MailFrom,
    ) -> Result<Self, reqwest::Error> {
        let client = Client::builder()
            .timeout(SEND_TIMEOUT)
            // A redirect would send the key to wherever the answer points.
            .redirect(Policy::none())
            // The VM reaches Resend directly, so a proxy variable must not reroute the key.
            .no_proxy()
            .build()?;
        Ok(Self(Kind::Resend(Arc::new(Resend {
            client,
            endpoint: endpoint.to_owned(),
            key,
            from,
        }))))
    }
}

/// Sends emails after the answer, so a send never changes the status or the time of a response.
#[derive(Clone)]
pub struct Mailer {
    transport: MailTransport,
    web_origin: WebOrigin,
}

impl Mailer {
    pub fn new(transport: MailTransport, web_origin: WebOrigin) -> Self {
        Self {
            transport,
            web_origin,
        }
    }

    /// Starts the send in its own task and returns at once. A failure is logged with its kind and
    /// never retried.
    pub fn send(&self, message: Message) {
        let mailer = self.clone();
        tokio::spawn(async move {
            let mail = message.render(&mailer.web_origin);
            if let Err(error) = mailer.deliver(&mail).await {
                tracing::warn!(kind = mail.kind, %error, "email not sent");
            }
        });
    }

    async fn deliver(&self, mail: &Mail) -> Result<(), MailError> {
        match &self.transport.0 {
            Kind::Log => {
                tracing::info!(kind = mail.kind, "email not sent, no sender is set up");
                Ok(())
            }
            Kind::Resend(resend) => resend.send(mail).await,
        }
    }
}
