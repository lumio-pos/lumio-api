use rand::rngs::SysError;

use crate::identity::enrolment_code::{normalise, random_symbols};

const SHOWN_GROUP: usize = 5;

/// A code that stands in for the authenticator app once. A person types it by hand like an
/// enrolment code, so it has the same 10 symbols and is read the same way. Only its hash under the
/// server key is stored (`ConsoleKey::recovery_hash`). It has no `Debug`, so no log line can print
/// it.
pub(crate) struct RecoveryCode(String);

impl RecoveryCode {
    pub(crate) fn generate() -> Result<Self, SysError> {
        random_symbols().map(Self)
    }

    /// The code a person typed, or none when it cannot be one of ours.
    pub(crate) fn parse(typed: &str) -> Option<Self> {
        normalise(typed).map(Self)
    }

    /// The 10 symbols without the hyphen, which is the form that is hashed.
    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }

    /// `XXXXX-XXXXX`, as the person sees it once.
    pub(crate) fn shown(&self) -> String {
        let (first, second) = self.0.split_at(SHOWN_GROUP);
        format!("{first}-{second}")
    }
}
