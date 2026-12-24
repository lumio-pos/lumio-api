use std::{fmt, sync::Arc, time::Duration};

use reqwest::{Client, StatusCode};
use serde::{Deserialize, Serialize};

use crate::mail::hardened_client;

/// Where a Turnstile token is checked.
pub const TURNSTILE_ENDPOINT: &str = "https://challenges.cloudflare.com/turnstile/v0/siteverify";

// A person is waiting for the answer of the sign-up, and Cloudflare answers in well under a second.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);

// The longest token Cloudflare gives.
const MAX_TOKEN_CHARS: usize = 2048;

// Refused here, because Cloudflare may call a malformed token a bad request, which reads as a fault
// of ours and would let the sign-up through with no challenge.
fn is_well_formed(token: &str) -> bool {
    (1..=MAX_TOKEN_CHARS).contains(&token.len())
        && token.bytes().all(|byte| byte.is_ascii_graphic())
}

// The error codes that say the token is at fault. Every other code is ours or Cloudflare's.
const VISITOR_FAULTS: [&str; 3] = [
    "missing-input-response",
    "invalid-input-response",
    "timeout-or-duplicate",
];

/// The secret key of the Turnstile widget. It has no `Display`, and `Debug` hides it.
pub struct TurnstileSecret(String);

impl TurnstileSecret {
    /// Printable ASCII with no space, so a key pasted with a line break fails at startup and not at
    /// every sign-up.
    pub fn parse(raw: String) -> Option<Self> {
        (!raw.is_empty() && raw.chars().all(|c| c.is_ascii_graphic())).then_some(Self(raw))
    }
}

impl fmt::Debug for TurnstileSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("TurnstileSecret(<hidden>)")
    }
}

/// Why the client of the check could not be built.
#[derive(Debug, thiserror::Error)]
#[error("the Turnstile client could not be built: {0}")]
pub struct TurnstileClientError(String);

// Why a token could not be judged. It holds the error codes of Cloudflare, a status or a kind, and
// never the request or the `reqwest` error, so no log line can hold the secret or the token.
#[derive(Debug, thiserror::Error)]
enum Fault {
    #[error("Cloudflare could not check it: {0:?}")]
    Refused(Vec<String>),
    #[error("Cloudflare answered {0} with no readable body")]
    Unreadable(StatusCode),
    #[error("the request timed out")]
    Timeout,
    #[error("the connection failed")]
    Connect,
    #[error("the request failed")]
    Request,
}

impl Fault {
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

#[derive(Serialize)]
struct VerifyRequest<'a> {
    secret: &'a str,
    response: &'a str,
}

#[derive(Deserialize)]
struct VerifyAnswer {
    success: bool,
    #[serde(default, rename = "error-codes")]
    error_codes: Vec<String>,
}

/// The check of the Cloudflare Turnstile token that a browser sends with a sign-up.
#[derive(Clone)]
pub struct Turnstile(Arc<Inner>);

struct Inner {
    client: Client,
    endpoint: String,
    secret: TurnstileSecret,
}

impl Turnstile {
    // The endpoint is a parameter so a test can point it at a local server.
    pub fn new(endpoint: &str, secret: TurnstileSecret) -> Result<Self, TurnstileClientError> {
        let client = hardened_client(REQUEST_TIMEOUT).map_err(TurnstileClientError)?;
        Ok(Self(Arc::new(Inner {
            client,
            endpoint: endpoint.to_owned(),
            secret,
        })))
    }

    /// Whether a request with this token may go on. A check that cannot be made lets it go on, so
    /// an outage of Cloudflare or a wrong key does not stop every sign-up: the rate limit and the
    /// mail budget still hold, and the `ERROR` line raises an alert.
    pub(crate) async fn admits(&self, token: Option<&str>) -> bool {
        let Some(token) = token.filter(|token| is_well_formed(token)) else {
            return false;
        };
        self.verify(token).await.unwrap_or_else(|fault| {
            tracing::error!(%fault, "Turnstile could not check a sign-up, so it went on unchecked");
            true
        })
    }

    // Cloudflare may send its error codes with a status other than 200, so the body is judged
    // before the status.
    async fn verify(&self, token: &str) -> Result<bool, Fault> {
        let request = VerifyRequest {
            secret: &self.0.secret.0,
            response: token,
        };
        let response = self
            .0
            .client
            .post(&self.0.endpoint)
            .json(&request)
            .send()
            .await
            .map_err(|error| Fault::from_request(&error))?;
        let status = response.status();
        let answer: VerifyAnswer = response.json().await.map_err(|error| {
            if error.is_decode() {
                Fault::Unreadable(status)
            } else {
                Fault::from_request(&error)
            }
        })?;
        if answer.success {
            return Ok(true);
        }
        let visitor_fault = !answer.error_codes.is_empty()
            && answer
                .error_codes
                .iter()
                .all(|code| VISITOR_FAULTS.contains(&code.as_str()));
        if visitor_fault {
            Ok(false)
        } else {
            Err(Fault::Refused(answer.error_codes))
        }
    }
}
