use crate::identity::{Email, RegistrationCode};

/// An email the API sends.
#[expect(
    dead_code,
    reason = "the log transport reads neither field, the sender of LUM-14 reads both"
)]
pub enum Message {
    RegistrationCode { to: Email, code: RegistrationCode },
    AccountExists { to: Email },
}

impl Message {
    fn kind(&self) -> &'static str {
        match self {
            Self::RegistrationCode { .. } => "registration_code",
            Self::AccountExists { .. } => "account_exists",
        }
    }
}

/// Where emails go. Until a sender exists, the one transport only logs that a mail would go out. It
/// never logs the recipient or the code, which are secrets in a log.
#[derive(Clone)]
pub enum Mailer {
    Log,
}

impl Mailer {
    pub async fn send(&self, message: Message) {
        match self {
            Self::Log => {
                tracing::info!(kind = message.kind(), "email not sent, no sender is set up")
            }
        }
    }
}
