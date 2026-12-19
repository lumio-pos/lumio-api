use sea_orm::DbErr;

use super::{AppAccessToken, AppRefreshToken, Email, Identity, IdentityError, Password};

/// A new pair of tokens of the owner app, with the times they end, as text in UTC.
#[derive(Debug)]
pub struct AppTokens {
    pub access_token: AppAccessToken,
    pub access_expires_at: String,
    pub refresh_token: AppRefreshToken,
    pub refresh_expires_at: String,
}

impl Identity {
    /// Signs in to the owner app and starts a token family, or gives none when the email, the
    /// password, the lock or the staff profile does not allow it. It is the check of `sign_in`.
    pub async fn sign_in_app(
        &self,
        email: &Email,
        password: Password,
    ) -> Result<Option<AppTokens>, IdentityError> {
        let checked = self.check_password(email.as_str(), password).await?;
        let access_token = AppAccessToken::generate()?;
        let refresh_token = AppRefreshToken::generate()?;
        let Some(row) = self
            .call_row(
                "select access_expires_at, refresh_expires_at
                 from identity_complete_app_sign_in($1, $2, $3, $4, $5)",
                [
                    email.as_str().into(),
                    checked.stored_hash.into(),
                    checked.password_ok.into(),
                    access_token.hash().into(),
                    refresh_token.hash().into(),
                ],
            )
            .await?
        else {
            return Ok(None);
        };
        Ok(Some(AppTokens {
            access_token,
            access_expires_at: row.try_get("", "access_expires_at")?,
            refresh_token,
            refresh_expires_at: row.try_get("", "refresh_expires_at")?,
        }))
    }

    /// Swaps a refresh token for a new pair of its family. One call decides and writes under a
    /// lock on the family. The reuse of a token revokes the family before this returns the error,
    /// so the revocation is kept.
    pub async fn refresh_app_session(
        &self,
        token: &AppRefreshToken,
    ) -> Result<AppTokens, IdentityError> {
        let access_token = AppAccessToken::generate()?;
        let refresh_token = AppRefreshToken::generate()?;
        let row = self
            .call_row(
                "select status, access_expires_at, refresh_expires_at
                 from identity_refresh_credential($1, $2, $3)",
                [
                    token.hash().into(),
                    access_token.hash().into(),
                    refresh_token.hash().into(),
                ],
            )
            .await?
            .ok_or_else(|| {
                DbErr::RecordNotFound("an identity function returned no row".to_owned())
            })?;
        let status: String = row.try_get("", "status")?;
        match status.as_str() {
            "rotated" => Ok(AppTokens {
                access_token,
                access_expires_at: row.try_get("", "access_expires_at")?,
                refresh_token,
                refresh_expires_at: row.try_get("", "refresh_expires_at")?,
            }),
            "unknown" | "reused" => Err(IdentityError::RefreshTokenRefused),
            _ => Err(IdentityError::UnknownStatus(status)),
        }
    }

    /// Revokes the whole family of an access token. A token that is already gone is not an error.
    pub async fn delete_app_session(&self, token: &AppAccessToken) -> Result<(), IdentityError> {
        let _existed: bool = self
            .call("select identity_revoke_family($1)", [token.hash().into()])
            .await?;
        Ok(())
    }
}
