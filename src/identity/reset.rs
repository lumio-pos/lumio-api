use super::{Email, Identity, IdentityError, Password, ResetToken};

impl Identity {
    /// Stores a reset token for the email and returns it when a link must be sent: the email has an
    /// account and no link of it was made in the last 2 minutes. A token is made and stored on every
    /// path, so an email with an account and one without cost the same work and both store one row.
    /// In the other cases the stored token is unusable and the made one is dropped here.
    pub async fn request_password_reset(
        &self,
        email: &Email,
    ) -> Result<Option<ResetToken>, IdentityError> {
        let token = ResetToken::generate()?;
        let send_link: bool = self
            .call(
                "select identity_request_reset($1, $2)",
                [email.as_str().into(), token.hash().into()],
            )
            .await?;
        Ok(send_link.then_some(token))
    }

    /// Checks the token first and hashes the password only when it could still work, so a made-up
    /// token costs no Argon2 work. The resetting function checks the token again under a row lock, so
    /// of two concurrent resets with one token only one succeeds.
    pub async fn reset_password(
        &self,
        token: &ResetToken,
        password: Password,
    ) -> Result<(), IdentityError> {
        let token_is_live: bool = self
            .call(
                "select identity_check_reset_token($1)",
                [token.hash().into()],
            )
            .await?;
        if !token_is_live {
            return Err(IdentityError::ResetTokenRefused);
        }

        let password_hash = self.hasher.hash(password).await?;
        let reset: bool = self
            .call(
                "select identity_reset_password($1, $2)",
                [token.hash().into(), password_hash.into()],
            )
            .await?;
        if reset {
            Ok(())
        } else {
            Err(IdentityError::ResetTokenRefused)
        }
    }
}
