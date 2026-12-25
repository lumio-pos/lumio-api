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

// FCM's own spelling of the answers that say the token itself is dead.
const UNREGISTERED: &str = "UNREGISTERED";
const SENDER_ID_MISMATCH: &str = "SENDER_ID_MISMATCH";
const INVALID_ARGUMENT: &str = "INVALID_ARGUMENT";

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
    /// FCM or the token endpoint could not answer now, or FCM answered in a way no rule covers,
    /// such as a 404 that is not `UNREGISTERED`. The delay is the least FCM asked for. A message
    /// that nobody can place waits and backs off, so it never holds up the messages behind it.
    Retry {
        after: Option<Duration>,
        detail: SendDetail,
    },
    /// The key or the setup is at fault, not the message: nothing will go until it is fixed. The
    /// token exchange was refused, or FCM answered 401 or 403.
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
            Err(outcome) => return outcome,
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
        let (error_code, error_status) = error_code(response).await;
        let detail = SendDetail {
            status: Some(status),
            error_code: error_code.clone().or(error_status),
            kind: "FCM refused the message",
        };
        match (status.as_u16(), error_code.as_deref()) {
            (404, Some(UNREGISTERED))
            | (400, Some(INVALID_ARGUMENT))
            | (403, Some(SENDER_ID_MISMATCH)) => Outcome::TokenGone,
            (400, _) => Outcome::Rejected(detail),
            (401 | 403, None) => {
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
    async fn access_token(&self) -> Result<AccessToken, Outcome> {
        let mut cached = self.0.token.lock().await;
        if let Some(token) = cached.as_ref().filter(|t| t.renew_at > Instant::now()) {
            return Ok(token.token.clone());
        }
        let fetched = self.exchange().await?;
        let token = fetched.token.clone();
        *cached = Some(fetched);
        Ok(token)
    }

    async fn exchange(&self) -> Result<CachedToken, Outcome> {
        let failed = |kind| {
            Outcome::Fault(SendDetail {
                status: None,
                error_code: None,
                kind,
            })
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
            .map_err(|error| Outcome::Retry {
                after: None,
                detail: no_answer(&error),
            })?;
        let status = response.status();
        if !status.is_success() {
            let after = retry_after(&response);
            let detail = SendDetail {
                status: Some(status),
                error_code: None,
                kind: "the token endpoint answered with an error",
            };
            return Err(match status.as_u16() {
                429 | 500..=599 => Outcome::Retry { after, detail },
                _ => Outcome::Fault(detail),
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

// The `errorCode` of the FCM detail in an error body, and the canonical `status`. A body that names
// a wrong field is about our message, so it has no code: `INVALID_ARGUMENT` stands for both and
// means a dead token only when the message is right
// (https://firebase.google.com/docs/cloud-messaging/error-codes). The text of the error is not
// read, because it can quote the token.
async fn error_code(response: reqwest::Response) -> (Option<String>, Option<String>) {
    let body: Value = response.json().await.unwrap_or_default();
    let error = &body["error"];
    let details = error["details"].as_array().map_or(&[][..], Vec::as_slice);
    let code = details
        .iter()
        .find_map(|detail| detail["errorCode"].as_str())
        .filter(|_| {
            !details
                .iter()
                .any(|detail| detail["fieldViolations"].is_array())
        });
    (
        code.map(str::to_owned),
        error["status"].as_str().map(str::to_owned),
    )
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[tokio::test]
    async fn an_error_that_names_a_wrong_field_has_no_fcm_code() {
        let fcm = json!({"errorCode": INVALID_ARGUMENT});
        let field = json!({"fieldViolations": [{"field": "message.android.ttl"}]});
        for (details, code) in [
            (json!([fcm]), Some(INVALID_ARGUMENT)),
            (json!([field]), None),
            (json!([fcm, field]), None),
        ] {
            let body = json!({"error": {"status": INVALID_ARGUMENT, "details": details}});
            let response = axum::http::Response::new(body.to_string());
            let (found, status) = error_code(response.into()).await;
            assert_eq!(found.as_deref(), code, "{body}");
            assert_eq!(status.as_deref(), Some(INVALID_ARGUMENT));
        }
    }
}
