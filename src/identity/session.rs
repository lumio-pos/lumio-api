use sea_orm::{ConnectionTrait, DbBackend, Statement, prelude::Uuid};

use super::{CsrfToken, Email, Identity, IdentityError, Password, SessionToken};
use crate::{db::TenantTx, permission};

/// The signed-in back-office user, read afresh for every request, so a change to the role or the
/// outlets applies at the next request.
#[derive(Debug)]
pub struct Session {
    pub account_id: Uuid,
    pub tenant_id: Uuid,
    pub staff_id: Uuid,
    pub email: String,
    pub csrf_token: CsrfToken,
    pub idle_expires_at: String,
    pub expires_at: String,
    pub role: Role,
    pub permissions: Vec<String>,
    pub outlet_ids: Vec<Uuid>,
}

#[derive(Debug)]
pub struct Role {
    pub id: Uuid,
    pub name: String,
}

impl Identity {
    /// Signs in and returns the token of the new session, or none when the email, the password,
    /// the lock or the staff profile does not allow it. Every email costs one Argon2 check.
    pub async fn sign_in(
        &self,
        email: &Email,
        password: Password,
    ) -> Result<Option<SessionToken>, IdentityError> {
        let stored_hash: Option<String> = self
            .call("select identity_find_account($1)", [email.as_str().into()])
            .await?;
        let password_ok = self.hasher.verify(password, stored_hash).await?;
        let token = SessionToken::generate()?;
        let csrf_token = CsrfToken::generate()?;
        let signed_in: bool = self
            .call(
                "select identity_complete_sign_in($1, $2, $3, $4, now())",
                [
                    email.as_str().into(),
                    password_ok.into(),
                    token.hash().into(),
                    csrf_token.as_str().into(),
                ],
            )
            .await?;
        Ok(signed_in.then_some(token))
    }

    /// The live session of a token, or none. Expiry is judged by the database clock.
    pub async fn session(&self, token: &SessionToken) -> Result<Option<Session>, IdentityError> {
        let Some(row) = self
            .call_row(
                "select account_id, tenant_id, email, csrf_token, idle_expires_at, expires_at
                 from identity_find_session($1, now())",
                [token.hash().into()],
            )
            .await?
        else {
            return Ok(None);
        };
        let tenant_id: Uuid = row.try_get("", "tenant_id")?;
        let account_id: Uuid = row.try_get("", "account_id")?;

        // Row-level security scopes both reads to the tenant of the session.
        let tx = TenantTx::begin(&self.database, tenant_id).await?;
        let profile = tx
            .query_one_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "select s.id as staff_id, s.has_all_outlets, r.id as role_id,
                        r.name::text as role_name, r.is_owner, r.permissions
                 from staff s
                 join role r on r.tenant_id = s.tenant_id and r.id = s.role_id
                 where s.account_id = $1",
                [account_id.into()],
            ))
            .await?;
        let Some(profile) = profile else {
            return Ok(None);
        };
        let outlet_ids = if profile.try_get::<bool>("", "has_all_outlets")? {
            tx.query_all_raw(Statement::from_string(
                DbBackend::Postgres,
                "select id from outlet order by id",
            ))
            .await?
            .iter()
            .map(|outlet| outlet.try_get("", "id"))
            .collect::<Result<_, _>>()?
        } else {
            // Until the outlets of a staff profile can be chosen, only "all outlets" exists.
            Vec::new()
        };
        tx.commit().await?;

        // The Owner role holds every permission, even one added after its list was stored.
        let permissions = if profile.try_get::<bool>("", "is_owner")? {
            permission::all_names()
        } else {
            profile.try_get("", "permissions")?
        };
        Ok(Some(Session {
            account_id,
            tenant_id,
            staff_id: profile.try_get("", "staff_id")?,
            email: row.try_get("", "email")?,
            csrf_token: CsrfToken::from_stored(row.try_get("", "csrf_token")?),
            idle_expires_at: row.try_get("", "idle_expires_at")?,
            expires_at: row.try_get("", "expires_at")?,
            role: Role {
                id: profile.try_get("", "role_id")?,
                name: profile.try_get("", "role_name")?,
            },
            permissions,
            outlet_ids,
        }))
    }

    /// Ends the session of a token. A token that is already gone is not an error.
    pub async fn delete_session(&self, token: &SessionToken) -> Result<(), IdentityError> {
        let _existed: bool = self
            .call("select identity_delete_session($1)", [token.hash().into()])
            .await?;
        Ok(())
    }
}
