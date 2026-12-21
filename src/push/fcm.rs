// The client of Firebase Cloud Messaging, HTTP v1. It signs an assertion with the service-account
// key, swaps it for an access token at the token endpoint of Google, and sends data messages with
// that token. The token is kept until shortly before it ends.
//
// The key, the assertion, the access token and the device token are never logged, and no error
// holds them: a failure is kept as a status, an FCM error code and a kind.

use std::{
    fmt,
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use reqwest::{Client, StatusCode};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::Mutex;

use super::{PushAlertPayload, PushAlertType, key::FcmServiceAccount};
use crate::mail::hardened_client;

/// Where the real client sends messages.
pub const FCM_ENDPOINT: &str = "https://fcm.googleapis.com";

// A slow Google must not hold a job run for long.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

// A token with less than this left is exchanged again, so it never ends in a request in flight.
const TOKEN_MARGIN: Duration = Duration::from_secs(300);

// Google issues an hour. A larger answer is capped, because `Instant + Duration` panics on a huge
// one, and a panic in a job ends the runner.
const MAX_TOKEN_LIFETIME_SECS: u64 = 3600;

// A message the phone could not take in a day is of no use any more: the outbox drops its rows
// after the same time.
const MESSAGE_TTL: &str = "86400s";

// FCM's own spelling of the two answers that say the token itself is dead.
const UNREGISTERED: &str = "UNREGISTERED";
const SENDER_ID_MISMATCH: &str = "SENDER_ID_MISMATCH";

/// Why the FCM client could not be built, such as an empty root store. reqwest's own text is only
/// "builder error", so this keeps the reason. The builder never holds the key.
#[derive(Debug, thiserror::Error)]
#[error("the FCM client could not be built: {0}")]
pub struct FcmClientError(String);

/// What FCM answered, or why there was no answer, for a log line. It never holds a token or a
/// message of FCM, which can quote one.
#[derive(Debug)]
pub struct SendDetail {
    status: Option<StatusCode>,
    error_code: Option<String>,
    kind: &'static str,
}

impl fmt::Display for SendDetail {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.kind)?;
        if let Some(status) = self.status {
            write!(f, ", status {status}")?;
        }
        if let Some(code) = &self.error_code {
            write!(f, ", error code {code}")?;
        }
        Ok(())
    }
}

/// The result of one message, which tells the sender what to do with the rows.
#[derive(Debug)]
pub(crate) enum Outcome {
    /// FCM took the message.
    Delivered,
    /// The token is dead: the install is gone, or the token belongs to another sender.
    TokenGone,
    /// FCM refused this message and a repeat would be refused too.
    Rejected(SendDetail),
    /// FCM could not take the message now, or answered in a way no rule covers, such as a 404 that
    /// is not `UNREGISTERED`. The delay is the least FCM asked for. A message that nobody can
    /// place waits and backs off, so it never holds up the messages behind it.
    Retry {
        after: Option<Duration>,
        detail: SendDetail,
    },
    /// The key or the setup is at fault, not the message: nothing will go until it is fixed. The
    /// token exchange failed, or FCM answered 401.
    Fault(SendDetail),
}

#[derive(Clone)]
struct AccessToken(String);

impl fmt::Debug for AccessToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("AccessToken(<hidden>)")
    }
}

struct CachedToken {
    token: AccessToken,
    renew_at: Instant,
}

struct Inner {
    http: Client,
    endpoint: String,
    account: FcmServiceAccount,
    token: Mutex<Option<CachedToken>>,
}

/// Sends the push messages. Cloning is cheap, and the clones share one access token.
#[derive(Clone)]
pub struct FcmClient(Arc<Inner>);

#[derive(Deserialize)]
struct TokenAnswer {
    access_token: String,
    expires_in: u64,
}

impl FcmClient {
    /// `endpoint` is the base URL of FCM, which a test points at a local server. The token
    /// endpoint is the `token_uri` of the key file.
    pub fn new(endpoint: &str, account: FcmServiceAccount) -> Result<Self, FcmClientError> {
        let http = hardened_client(REQUEST_TIMEOUT).map_err(FcmClientError)?;
        Ok(Self(Arc::new(Inner {
            http,
            endpoint: endpoint.trim_end_matches('/').to_owned(),
            account,
            token: Mutex::new(None),
        })))
    }

    /// Sends the alert to the token, as a high-priority data message that holds only the kind.
    /// The kind is also the collapse key, so a phone that was offline gets one message of each kind.
    pub(crate) async fn send(&self, device_token: &str, alert: PushAlertType) -> Outcome {
        let access = match self.access_token().await {
            Ok(access) => access,
            Err(detail) => return Outcome::Fault(detail),
        };
        let url = format!(
            "{}/v1/projects/{}/messages:send",
            self.0.endpoint, self.0.account.project_id
        );
        let body = json!({
            "message": {
                "token": device_token,
                "data": PushAlertPayload::of(alert),
                "android": {
                    "priority": "HIGH",
                    "collapse_key": alert.name(),
                    "ttl": MESSAGE_TTL,
                },
            },
        });
        let response = match self
            .0
            .http
            .post(url)
            .bearer_auth(&access.0)
            .json(&body)
            .send()
            .await
        {
            Ok(response) => response,
            Err(error) => {
                return Outcome::Retry {
                    after: None,
                    detail: no_answer(&error),
                };
            }
        };
        let status = response.status();
        if status.is_success() {
            return Outcome::Delivered;
        }
        let after = retry_after(&response);
        let detail = SendDetail {
            status: Some(status),
            error_code: error_code(response).await,
            kind: "FCM refused the message",
        };
        match (status.as_u16(), detail.error_code.as_deref()) {
            (404, Some(UNREGISTERED)) | (403, Some(SENDER_ID_MISMATCH)) => Outcome::TokenGone,
            (400, _) => Outcome::Rejected(detail),
            (401, _) => {
                // The token may have been revoked, so the next run asks for a new one.
                *self.0.token.lock().await = None;
                Outcome::Fault(detail)
            }
            (429 | 500..=599, _) => Outcome::Retry { after, detail },
            _ => Outcome::Retry {
                after: None,
                detail,
            },
        }
    }

    // The cached token, or a new one. The lock is held over the exchange, so two sends never
    // exchange at once.
    async fn access_token(&self) -> Result<AccessToken, SendDetail> {
        let mut cached = self.0.token.lock().await;
        if let Some(token) = cached.as_ref().filter(|t| t.renew_at > Instant::now()) {
            return Ok(token.token.clone());
        }
        let fetched = self.exchange().await?;
        let token = fetched.token.clone();
        *cached = Some(fetched);
        Ok(token)
    }

    async fn exchange(&self) -> Result<CachedToken, SendDetail> {
        let failed = |kind| SendDetail {
            status: None,
            error_code: None,
            kind,
        };
        let issued_at = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| failed("the system clock is before 1970"))?
            .as_secs();
        let assertion = self
            .0
            .account
            .assertion(issued_at)
            .map_err(|_| failed("the assertion could not be signed"))?;
        // A JWT is base64url and dots, which a form needs no escape for.
        let body = format!(
            "grant_type=urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Ajwt-bearer&assertion={assertion}"
        );
        let response = self
            .0
            .http
            .post(&self.0.account.token_uri)
            .header(
                reqwest::header::CONTENT_TYPE,
                "application/x-www-form-urlencoded",
            )
            .body(body)
            .send()
            .await
            .map_err(|error| no_answer(&error))?;
        let status = response.status();
        if !status.is_success() {
            return Err(SendDetail {
                status: Some(status),
                error_code: None,
                kind: "the token endpoint refused the assertion",
            });
        }
        let answer: TokenAnswer = response
            .json()
            .await
            .map_err(|_| failed("the token endpoint answered with an unreadable body"))?;
        let lifetime = Duration::from_secs(answer.expires_in.min(MAX_TOKEN_LIFETIME_SECS))
            .saturating_sub(TOKEN_MARGIN);
        Ok(CachedToken {
            token: AccessToken(answer.access_token),
            renew_at: Instant::now() + lifetime,
        })
    }
}

fn no_answer(error: &reqwest::Error) -> SendDetail {
    SendDetail {
        status: None,
        error_code: None,
        kind: if error.is_timeout() {
            "the request timed out"
        } else if error.is_connect() {
            "the connection failed"
        } else {
            "the request failed"
        },
    }
}

// Only a number of seconds: an HTTP date would need a clock to work out, and FCM sends seconds.
fn retry_after(response: &reqwest::Response) -> Option<Duration> {
    response
        .headers()
        .get(reqwest::header::RETRY_AFTER)?
        .to_str()
        .ok()?
        .trim()
        .parse()
        .ok()
        .map(Duration::from_secs)
}

// The FCM error code of an error body: the `errorCode` of the FCM detail, else the canonical
// `status`. The message is not read, because it can quote the token.
async fn error_code(response: reqwest::Response) -> Option<String> {
    let body: Value = response.json().await.ok()?;
    let error = body.get("error")?;
    error
        .get("details")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .find_map(|detail| detail.get("errorCode")?.as_str())
        .or_else(|| error.get("status")?.as_str())
        .map(str::to_owned)
}
