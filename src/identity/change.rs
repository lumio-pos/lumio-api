use super::{Identity, IdentityError, Password, Session, SessionToken};

impl Identity {
    /// Sets a new password for the signed-in account after checking the current one, and ends every
    /// session of the account but the caller's. A wrong current password is counted toward the
    /// lock of sign-in, and a locked account is refused like a wrong password. The new password is
    /// hashed only after the current one is right.
    pub async fn change_password(
        &self,
        session: &Session,
        current_session: &SessionToken,
        current: Password,
        new: Password,
    ) -> Result<(), IdentityError> {
        let stored_hash: Option<String> = self
            .call(
                "select identity_find_account($1)",
                [session.email.as_str().into()],
            )
            .await?;
        let password_ok = self.hasher.verify(current, stored_hash.clone()).await?;
        let new_hash = if password_ok {
            Some(self.hasher.hash(new).await?)
        } else {
            None
        };
        // The function compares the checked hash with the stored one under the row lock, so a reset
        // or another change in between makes this one fail.
        let changed: bool = self
            .call(
                "select identity_change_password($1, $2, $3, $4, $5)",
                [
                    session.account_id.into(),
                    stored_hash.into(),
                    password_ok.into(),
                    new_hash.into(),
                    current_session.hash().into(),
                ],
            )
            .await?;
        if changed {
            Ok(())
        } else {
            Err(IdentityError::CurrentPasswordRefused)
        }
    }
}
