/// An email the API sends.
pub enum Message {
    RegistrationCode,
    AccountExists,
    PasswordReset,
}

impl Message {
    fn kind(&self) -> &'static str {
        match self {
            Self::RegistrationCode => "registration_code",
            Self::AccountExists => "account_exists",
            Self::PasswordReset => "password_reset",
        }
    }
}

/// Where emails go. Until a sender exists, the one transport only logs that a mail would go out. It
/// never logs the recipient, the code or the link, which are secrets in a log.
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
