use sea_orm::prelude::TimeDateTimeWithTimeZone;

use super::{Identity, IdentityError, InvitationToken, Password};

impl Identity {
    /// Makes the account of an invitation and links it to the staff profile. The password is hashed
    /// before the token is looked at, so a token that will fail costs the same Argon2 work as one
    /// that works, and the time of the answer says nothing about the token. The function checks the
    /// token under row locks, so of two accepts of one token only one succeeds.
    pub async fn accept_invitation(
        &self,
        token: &InvitationToken,
        password: Password,
    ) -> Result<(), IdentityError> {
        let password_hash = self.hasher.hash(password).await?;
        let status: String = self
            .call(
                "select identity_accept_invitation($1, $2, $3)",
                [
                    token.hash().into(),
                    password_hash.into(),
                    TimeDateTimeWithTimeZone::now_utc().into(),
                ],
            )
            .await?;
        match status.as_str() {
            "accepted" => Ok(()),
            "invalid" => Err(IdentityError::InvitationRefused),
            "account_exists" => Err(IdentityError::AccountExists),
            _ => Err(IdentityError::UnknownStatus(status)),
        }
    }
}
