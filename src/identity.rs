mod app_session;
mod change;
mod device;
mod device_key;
pub(crate) mod enrolment_code;
mod input;
mod invitation;
mod password;
mod pin;
mod reset;
mod session;
mod staff_access;
mod token;

use sea_orm::{DbBackend, DbErr, QueryResult, Statement, TryGetable, Value};
use thiserror::Error;

use crate::{db::Database, permission::RoleTemplates};
pub use app_session::AppTokens;
pub use device::{
    DeviceRefreshOutcome, DeviceSession, DeviceTokens, EnrolmentTarget, claim_enrolment_handle,
    issue_device_credentials,
};
pub use device_key::{
    DevicePublicKey, verify_enrolment_proof, verify_refresh_proof, verify_staff_proof,
};
pub use enrolment_code::EnrolmentCode;
pub use input::{BusinessName, Email, Password, RegistrationCode};
pub use password::HashError;
use password::PasswordHasher;
pub use pin::{Pin, PinError, PinIterations};
pub use session::{Person, Session};
pub use staff_access::revoke_staff_access;
pub use token::{
    AppAccessToken, AppRefreshToken, CsrfToken, DeviceAccessToken, DeviceRefreshToken,
    InvitationToken, ResetToken, SessionToken, SetupToken,
};

#[derive(Debug, Error)]
pub enum IdentityError {
    #[error("the code is wrong, expired or tried too often")]
    WrongCode,
    #[error("the reset link is unknown, used or expired")]
    ResetTokenRefused,
    #[error("the current password is wrong or the account is locked")]
    CurrentPasswordRefused,
    #[error("the refresh token is unknown, expired or reused")]
    RefreshTokenRefused,
    #[error(
        "the invitation is unknown, used, cancelled or expired, or its profile cannot accept it"
    )]
    InvitationRefused,
    #[error("the email of the invitation has an account")]
    AccountExists,
    #[error("no sign-in to the console is under way")]
    PlatformSignInNotUnderWay,
    #[error(transparent)]
    Hash(#[from] HashError),
    #[error("the operating system gave no random bytes: {0}")]
    Random(#[from] rand::rngs::SysError),
    #[error(transparent)]
    Database(#[from] DbErr),
    #[error("an identity function answered with the unknown status {0:?}")]
    UnknownStatus(String),
}

/// What `start_registration` decided, so the caller can mail after it has answered.
pub enum StartOutcome {
    CodeStored(RegistrationCode),
    AccountExists,
    /// Nothing to mail: the address hit the wrong-code limit, or a code was issued for it less than
    /// 2 minutes ago and stays.
    Dropped,
}

/// Everything an unauthenticated caller can do before a tenant exists. It reaches the database only
/// through the narrow `identity_*` functions.
#[derive(Clone)]
pub struct Identity {
    database: Database,
    hasher: PasswordHasher,
    pin_iterations: PinIterations,
}

impl Identity {
    pub fn new(database: Database, pin_iterations: PinIterations) -> Self {
        Self {
            database,
            hasher: PasswordHasher::new(),
            pin_iterations,
        }
    }

    pub async fn start_registration(&self, email: &Email) -> Result<StartOutcome, IdentityError> {
        // Made on every path, so an existing account and a new email cost the same.
        let code = RegistrationCode::generate()?;
        let status: String = self
            .call(
                "select identity_start_registration($1, $2)",
                [email.as_str().into(), code.as_str().into()],
            )
            .await?;
        // The statuses the SQL functions return, which `identity_*` in the identity migration documents.
        match status.as_str() {
            "code_stored" => Ok(StartOutcome::CodeStored(code)),
            "account_exists" => Ok(StartOutcome::AccountExists),
            "dropped" | "throttled" => Ok(StartOutcome::Dropped),
            _ => Err(IdentityError::UnknownStatus(status)),
        }
    }

    /// Checks the code first and hashes the password only when it is right, so a wrong code costs
    /// no Argon2 work. The creating function checks the code again under a row lock, so of two
    /// concurrent confirms with the right code only one creates the account.
    pub async fn confirm_registration(
        &self,
        email: &Email,
        code: &RegistrationCode,
        password: Password,
        business_name: &BusinessName,
    ) -> Result<(), IdentityError> {
        let code_is_right: bool = self
            .call(
                "select identity_check_registration_code($1, $2)",
                [email.as_str().into(), code.as_str().into()],
            )
            .await?;
        if !code_is_right {
            return Err(IdentityError::WrongCode);
        }

        let password_hash = self.hasher.hash(password).await?;
        let templates = RoleTemplates::release_1();
        let status: String = self
            .call(
                "select identity_confirm_registration($1, $2, $3, $4, $5, $6, $7)",
                [
                    email.as_str().into(),
                    code.as_str().into(),
                    password_hash.into(),
                    business_name.as_str().into(),
                    templates.owner.into(),
                    templates.manager.into(),
                    templates.cashier.into(),
                ],
            )
            .await?;
        match status.as_str() {
            "created" => Ok(()),
            "wrong_code" => Err(IdentityError::WrongCode),
            _ => Err(IdentityError::UnknownStatus(status)),
        }
    }

    async fn call<T: TryGetable>(
        &self,
        sql: &str,
        values: impl IntoIterator<Item = Value>,
    ) -> Result<T, IdentityError> {
        let row = self.call_row(sql, values).await?.ok_or_else(|| {
            DbErr::RecordNotFound("an identity function returned no row".to_owned())
        })?;
        Ok(row.try_get_by_index(0)?)
    }

    async fn call_row(
        &self,
        sql: &str,
        values: impl IntoIterator<Item = Value>,
    ) -> Result<Option<QueryResult>, IdentityError> {
        Ok(self
            .database
            .identity_call(Statement::from_sql_and_values(
                DbBackend::Postgres,
                sql,
                values,
            ))
            .await?)
    }
}
