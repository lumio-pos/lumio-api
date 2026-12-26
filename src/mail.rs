use std::{
    fmt,
    sync::Arc,
    time::{Duration, Instant},
};

use reqwest::{Client, ClientBuilder, StatusCode, redirect::Policy};
use serde::Serialize;
use tokio::sync::watch;

use budget::{Admission, MailBudget, Pool};

use crate::{
    WebOrigin,
    identity::{Email, InvitationToken, RegistrationCode, ResetToken, SetupToken},
    platform::{
        email_code::{self, EmailCode},
        setup_link::{self, SETUP_LINK_HOURS},
    },
};

mod budget;

/// Where the real transport sends mail.
pub const RESEND_ENDPOINT: &str = "https://api.resend.com/emails";

// A slow Resend must not pile up tasks on the VM, and nothing is retried.
const SEND_TIMEOUT: Duration = Duration::from_secs(10);

// Shorter than the whole, so a connection that is never made is told from an answer that is late:
// only in the second case the email may have gone out.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

// The lifetimes the identity migrations give the code and the link.
const CODE_MINUTES: u32 = 10;
const LINK_MINUTES: u32 = 30;

/// How long an invitation link works. `createInvitation` sets the expiry from it, so the email and
/// the record say the same.
pub const INVITATION_DAYS: u32 = 7;

/// An email the API sends. It has no `Debug`, so no log line can print the code, the token or the
/// address in it.
pub enum Message {
    RegistrationCode {
        to: Email,
        code: RegistrationCode,
    },
    AccountExists {
        to: Email,
    },
    PasswordReset {
        to: Email,
        token: ResetToken,
    },
    Invitation {
        to: Email,
        token: InvitationToken,
    },
    /// It carries the origin of the console, because the mailer holds the one of the back office.
    PlatformSetup {
        to: Email,
        token: SetupToken,
        console_origin: WebOrigin,
    },
    PlatformSignInCode {
        to: Email,
        code: EmailCode,
    },
}

impl Message {
    fn kind(&self) -> &'static str {
        match self {
            Self::RegistrationCode { .. } => "registration_code",
            Self::AccountExists { .. } => "account_exists",
            Self::PasswordReset { .. } => "password_reset",
            Self::Invitation { .. } => "invitation",
            Self::PlatformSetup { .. } => "platform_setup",
            Self::PlatformSignInCode { .. } => "platform_sign_in_code",
        }
    }

    // None for a set-up link. Its routes refuse one over their limit, because a link dropped here would
    // already have ended the access of a person. None for a sign-in code either: strangers could use a
    // pool up, and each person has a limit in the database.
    fn pool(&self) -> Option<Pool> {
        match self {
            Self::RegistrationCode { .. } => Some(Pool::SignUp),
            Self::AccountExists { .. } | Self::PasswordReset { .. } => Some(Pool::Account),
            Self::Invitation { .. } => Some(Pool::Invitation),
            Self::PlatformSetup { .. } | Self::PlatformSignInCode { .. } => None,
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
                    "Open this link to choose a new password:\n\n{origin}/reset-password#token={}\n\n\
                     The link is valid for {LINK_MINUTES} minutes and works once. If you did not \
                     ask for it, ignore this email.",
                    token.as_str()
                ),
            ),
            Self::Invitation { to, token } => (
                to,
                "You are invited to Lumio",
                format!(
                    "You are invited to sign in to the Lumio back office. Open this link to choose \
                     your password:\n\n{origin}/accept-invitation#token={}\n\n\
                     The link is valid for {INVITATION_DAYS} days and works once. If you did not \
                     expect this invitation, ignore this email.",
                    token.as_str()
                ),
            ),
            Self::PlatformSetup {
                to,
                token,
                console_origin,
            } => (
                to,
                "Set up your access to the Lumio console",
                format!(
                    "Open this link to set up how you sign in to the console:\n\n{}\n\n\
                     The link is valid for {SETUP_LINK_HOURS} hours and works once. If you had \
                     access before, it has ended. If you did not expect this email, do not open \
                     the link and tell an Owner of the console.",
                    setup_link::url(console_origin, token)
                ),
            ),
            Self::PlatformSignInCode { to, code } => (
                to,
                "Your code for the Lumio console",
                format!(
                    "Your code to sign in to the Lumio console is {}.\n\n\
                     It is valid for {} minutes and works once. If you did not ask for it, ignore \
                     this email.",
                    code.shown(),
                    email_code::CODE_MINUTES
                ),
            ),
        };
        Mail {
            kind: self.kind(),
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
        // A connection that was not made in time is both.
        if error.is_connect() {
            Self::Connect
        } else if error.is_timeout() {
            Self::Timeout
        } else {
            Self::Request
        }
    }

    /// Whether Resend cannot have taken the email. After a timeout, a broken connection or a 5xx,
    /// which a proxy can give too, it may have.
    fn is_unsent(&self) -> bool {
        match self {
            Self::Status(status) => status.is_client_error(),
            Self::Connect => true,
            Self::Timeout | Self::Request => false,
        }
    }
}

/// Why the Resend transport could not be built, such as an empty root store. reqwest's own text
/// is only "builder error", so this keeps the reason. The builder never holds the key.
#[derive(Debug, thiserror::Error)]
#[error("the mail client could not be built: {0}")]
pub struct MailClientError(String);

/// How emails leave the API. The log transport only says that a mail would go out and never logs
/// the recipient, the code or the link, which are secrets in a log.
#[derive(Clone)]
pub struct MailTransport {
    kind: Kind,
    // Nothing is sent on it: each send under way holds a receiver, so the receivers are the count.
    // Every clone shares it, so `main` can wait for the sends of the app it gave a clone to.
    under_way: watch::Sender<()>,
}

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
            // A revoked key or a sender domain that is not verified: no code goes out until an
            // operator acts, and the journal check counts ERROR lines only.
            if matches!(status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) {
                tracing::error!(
                    "Resend refused the request, check the API key and the sender domain"
                );
            }
            Err(MailError::Status(status))
        }
    }
}

impl MailTransport {
    fn new(kind: Kind) -> Self {
        Self {
            kind,
            under_way: watch::Sender::new(()),
        }
    }

    pub fn log() -> Self {
        Self::new(Kind::Log)
    }

    // The endpoint is a parameter so a test can point it at a local server.
    pub fn resend(
        endpoint: &str,
        key: ResendApiKey,
        from: MailFrom,
    ) -> Result<Self, MailClientError> {
        let client = build_client(hardened_builder(SEND_TIMEOUT).connect_timeout(CONNECT_TIMEOUT))
            .map_err(MailClientError)?;
        Ok(Self::new(Kind::Resend(Arc::new(Resend {
            client,
            endpoint: endpoint.to_owned(),
            key,
            from,
        }))))
    }

    /// Waits until no email is under way, `limit` at most. A send runs in a task of its own, which
    /// the runtime drops when the service stops, so call this before that. It logs how many emails
    /// the limit left behind.
    pub async fn wait_for_sends(&self, limit: Duration) {
        if tokio::time::timeout(limit, self.under_way.closed())
            .await
            .is_err()
        {
            let count = self.under_way.receiver_count();
            tracing::warn!(count, "emails given up, they were not sent in time");
        }
    }
}

/// The HTTP client of a service that is sent a secret (a key, an assertion or a SAS). A redirect
/// would send the secret to wherever the answer points, and the VM reaches these services
/// directly, so a proxy variable must not reroute it. The error is the reason, because reqwest's
/// own text for a builder failure is only "builder error".
pub(crate) fn hardened_client(timeout: Duration) -> Result<Client, String> {
    build_client(hardened_builder(timeout))
}

fn hardened_builder(timeout: Duration) -> ClientBuilder {
    install_crypto_provider();
    Client::builder()
        // Resend answers 403 to a request without one, and reqwest sends none by itself.
        .user_agent("lumio-api")
        .timeout(timeout)
        .redirect(Policy::none())
        .no_proxy()
}

fn build_client(builder: ClientBuilder) -> Result<Client, String> {
    builder.build().map_err(|error| {
        std::error::Error::source(&error).map_or_else(|| error.to_string(), ToString::to_string)
    })
}

/// Installs ring as the process-wide rustls provider. reqwest, built with `rustls-no-provider`,
/// panics when it builds a client and finds none. `MailTransport::resend` calls this, and so must
/// a test that builds its own client. An error only means a provider is installed already, and
/// ring is the only one this crate enables.
#[expect(
    deprecated,
    reason = "rustls 0.23.48 deprecates its ring provider for lacking post-quantum key exchange, \
              and ring is the only provider this crate builds without aws-lc-rs"
)]
pub fn install_crypto_provider() {
    if rustls::crypto::ring::default_provider()
        .install_default()
        .is_err()
    {
        tracing::debug!("a rustls crypto provider is installed already");
    }
}

/// Sends emails after the answer, so a send never changes the status or the time of a response.
#[derive(Clone)]
pub struct Mailer {
    transport: MailTransport,
    web_origin: WebOrigin,
    budget: Arc<MailBudget>,
}

impl Mailer {
    pub fn new(transport: MailTransport, web_origin: WebOrigin) -> Self {
        Self {
            transport,
            web_origin,
            budget: Arc::new(MailBudget::new(Instant::now())),
        }
    }

    /// Starts the send in its own task and returns at once. A failure is logged with its kind and
    /// never retried. A message over the hourly budget of its pool is not sent and is logged
    /// without the address, at ERROR for the first one of a window and at WARN after it. The
    /// caller answers as if it had gone, so the budget shows nothing about the address. A message
    /// over the in-flight limit waits in its task for a slot.
    pub fn send(&self, message: Message) {
        self.send_or(message, async {});
    }

    /// As `send` for a message in no pool, and runs `unsent` when the email did not go out: Resend
    /// answered with a 4xx, or no connection was made.
    pub(crate) fn send_or(
        &self,
        message: Message,
        unsent: impl Future<Output = ()> + Send + 'static,
    ) {
        if let Some(pool) = message.pool() {
            match self.budget.admit(pool, Instant::now()) {
                Admission::Sent => {}
                // An ERROR line raises an incident: a pool that is spent is a flood or a limit
                // that is too low, and a person has to look. One a window is enough for that.
                Admission::FirstRefusal => {
                    tracing::error!(kind = message.kind(), "email not sent, mail budget spent");
                    return;
                }
                Admission::LaterRefusal => {
                    tracing::warn!(kind = message.kind(), "email not sent, mail budget spent");
                    return;
                }
            }
        }
        let mailer = self.clone();
        let under_way = self.transport.under_way.subscribe();
        tokio::spawn(async move {
            let _under_way = under_way;
            // Waits for a slot instead of dropping the mail: the hourly limits bound how many tasks
            // wait. Held until the send ends, so the in-flight limit counts it.
            let Ok(_permit) = Arc::clone(&mailer.budget.in_flight).acquire_owned().await else {
                tracing::error!(kind = message.kind(), "email not sent, mail slots closed");
                unsent.await;
                return;
            };
            let mail = message.render(&mailer.web_origin);
            if let Err(error) = mailer.deliver(&mail).await {
                tracing::warn!(kind = mail.kind, %error, "email not sent");
                if error.is_unsent() {
                    unsent.await;
                }
            }
        });
    }

    async fn deliver(&self, mail: &Mail) -> Result<(), MailError> {
        match &self.transport.kind {
            Kind::Log => {
                tracing::info!(kind = mail.kind, "email not sent, no sender is set up");
                Ok(())
            }
            Kind::Resend(resend) => resend.send(mail).await,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        io,
        sync::{Arc, Mutex},
    };

    use super::*;

    #[derive(Clone, Default)]
    struct Logs(Arc<Mutex<Vec<u8>>>);

    impl io::Write for Logs {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    // What a mailer whose pools take one message each logs while it sends these.
    async fn logs_of(messages: impl IntoIterator<Item = Message>) -> String {
        let logs = Logs::default();
        let writer = logs.clone();
        let subscriber = tracing_subscriber::fmt()
            .json()
            .with_writer(move || writer.clone())
            .finish();
        let _default = tracing::subscriber::set_default(subscriber);

        let mailer = Mailer {
            transport: MailTransport::log(),
            web_origin: WebOrigin::parse("https://app.lumio.test").unwrap(),
            budget: Arc::new(MailBudget::with_limits(8, 1, 1, 1, Instant::now())),
        };
        for message in messages {
            mailer.send(message);
        }
        tokio::task::yield_now().await;
        String::from_utf8(logs.0.lock().unwrap().clone()).unwrap()
    }

    fn address() -> Email {
        Email::parse("siti@warungsiti.example").unwrap()
    }

    fn dropped(logs: &str) -> Vec<&str> {
        logs.lines()
            .filter(|line| line.contains("email not sent, mail budget spent"))
            .collect()
    }

    #[tokio::test]
    async fn a_message_over_the_budget_is_logged_without_its_address_and_not_sent() {
        let notice = || Message::AccountExists { to: address() };
        let logs = logs_of([notice(), notice(), notice()]).await;

        let dropped = dropped(&logs);
        assert_eq!(dropped.len(), 2, "{logs}");
        assert!(dropped[0].contains(r#""level":"ERROR""#), "{logs}");
        assert!(dropped[1].contains(r#""level":"WARN""#), "{logs}");
        assert!(dropped[0].contains(r#""kind":"account_exists""#), "{logs}");
        assert!(!logs.contains("warungsiti"), "{logs}");
    }

    #[tokio::test]
    async fn no_spent_pool_drops_a_setup_link_or_a_sign_in_code() {
        let invitation = || Message::Invitation {
            to: address(),
            token: InvitationToken::generate().unwrap(),
        };
        let setup = || Message::PlatformSetup {
            to: address(),
            token: SetupToken::generate().unwrap(),
            console_origin: WebOrigin::parse("https://console.lumio.test").unwrap(),
        };
        let code = || Message::PlatformSignInCode {
            to: address(),
            code: EmailCode::generate().unwrap(),
        };
        let logs = logs_of([invitation(), invitation(), setup(), setup(), code(), code()]).await;

        let dropped = dropped(&logs);
        assert_eq!(dropped.len(), 1, "{logs}");
        assert!(dropped[0].contains(r#""kind":"invitation""#), "{logs}");
    }
}
