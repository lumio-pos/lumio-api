use std::{fmt, sync::Arc, time::Duration};

use reqwest::{Client, StatusCode, redirect::Policy};
use serde::Serialize;
#[cfg(feature = "test-outbox")]
use tokio::sync::mpsc;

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
    fn kind(&self) -> &'static str {
        match self {
            Self::RegistrationCode { .. } => "registration_code",
            Self::AccountExists { .. } => "account_exists",
            Self::PasswordReset { .. } => "password_reset",
        }
    }

    // The link is built here from the configured origin and nowhere else, so a request header can
    // never point it at another site.
    fn render(&self, web_origin: &WebOrigin) -> Mail {
        let origin = web_origin.as_str();
        let (to, subject, text) = match self {
            Self::RegistrationCode { to, code } => (
                to,
                "Your Lumio sign-up code",
                format!(
                    "Your Lumio sign-up code is {}.\n\nIt is valid for {CODE_MINUTES} minutes. \
                     If you did not ask for it, ignore this email.",
                    code.as_str()
                ),
            ),
            Self::AccountExists { to } => (
                to,
                "You already have a Lumio account",
                format!(
                    "Someone asked to sign up with this address, but it already has a Lumio \
                     account.\n\nSign in at {origin}. If you forgot your password, reset it from \
                     the sign-in page. If you did not ask to sign up, ignore this email."
                ),
            ),
            Self::PasswordReset { to, token } => (
                to,
                "Reset your Lumio password",
                format!(
                    "Open this link to choose a new password:\n\n{origin}/reset-password?token={}\n\n\
                     The link is valid for {LINK_MINUTES} minutes and works once. If you did not \
                     ask for it, ignore this email.",
                    token.as_str()
                ),
            ),
        };
        Mail {
            to: to.as_str().to_owned(),
            subject: subject.to_owned(),
            text,
        }
    }
}

/// The rendered email, as the transport sends it. It has no `Debug`, for the reason `Message` has none.
pub struct Mail {
    pub to: String,
    pub subject: String,
    pub text: String,
}

/// The Resend API key. It has no `Display`, and `Debug` hides it.
pub struct ResendApiKey(String);

impl ResendApiKey {
    pub fn new(key: String) -> Self {
        Self(key)
    }
}

impl fmt::Debug for ResendApiKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ResendApiKey(<hidden>)")
    }
}

/// The sender of every email, such as `Lumio <no-reply@example.com>`.
#[derive(Debug)]
pub struct MailFrom(String);

impl MailFrom {
    pub fn new(from: String) -> Self {
        Self(from)
    }
}

/// Why an email was not sent. It holds a status or a kind and never the request, the response or
/// the `reqwest` error, whose text can name the URL and which carries nothing we would want in a log.
#[derive(Debug, thiserror::Error)]
pub enum MailError {
    #[error("the HTTP client could not be built")]
    Client,
    #[error("Resend answered {0}")]
    Status(StatusCode),
    #[error("the request to Resend timed out")]
    Timeout,
    #[error("the connection to Resend failed")]
    Connect,
    #[error("the request to Resend failed")]
    Request,
    #[cfg(feature = "test-outbox")]
    #[error("the outbox is closed")]
    OutboxClosed,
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
    #[cfg(feature = "test-outbox")]
    Outbox(mpsc::UnboundedSender<Mail>),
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
            subject: &mail.subject,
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
        match response.status() {
            status if status.is_success() => Ok(()),
            status => Err(MailError::Status(status)),
        }
    }
}

impl MailTransport {
    pub fn log() -> Self {
        Self(Kind::Log)
    }

    // The endpoint is a parameter so a test can point it at a local server.
    pub fn resend(endpoint: &str, key: ResendApiKey, from: MailFrom) -> Result<Self, MailError> {
        // A redirect would send the key to wherever the answer points.
        let client = Client::builder()
            .timeout(SEND_TIMEOUT)
            .redirect(Policy::none())
            .build()
            .map_err(|_| MailError::Client)?;
        Ok(Self(Kind::Resend(Arc::new(Resend {
            client,
            endpoint: endpoint.to_owned(),
            key,
            from,
        }))))
    }

    /// For tests only: a transport that hands each email to the returned `Outbox`. It exists only
    /// in a build with the `test-outbox` feature, which only the dev-dependency of this crate turns
    /// on, and no configuration value selects it.
    #[cfg(feature = "test-outbox")]
    pub fn outbox() -> (Self, Outbox) {
        let (sender, receiver) = mpsc::unbounded_channel();
        (Self(Kind::Outbox(sender)), Outbox(receiver))
    }
}

/// The receiving end of the test transport.
#[cfg(feature = "test-outbox")]
pub struct Outbox(mpsc::UnboundedReceiver<Mail>);

#[cfg(feature = "test-outbox")]
impl Outbox {
    /// Waits for the next email, up to a limit, so a test that expects none to arrive late fails
    /// instead of hanging.
    pub async fn next(&mut self, limit: Duration) -> Option<Mail> {
        tokio::time::timeout(limit, self.0.recv()).await.ok()?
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
            let kind = message.kind();
            if let Err(error) = mailer.deliver(message).await {
                tracing::warn!(kind, %error, "email not sent");
            }
        });
    }

    async fn deliver(&self, message: Message) -> Result<(), MailError> {
        match &self.transport.0 {
            Kind::Log => {
                tracing::info!(kind = message.kind(), "email not sent, no sender is set up");
                Ok(())
            }
            Kind::Resend(resend) => resend.send(&message.render(&self.web_origin)).await,
            #[cfg(feature = "test-outbox")]
            Kind::Outbox(sender) => sender
                .send(message.render(&self.web_origin))
                .map_err(|_| MailError::OutboxClosed),
        }
    }
}
