use sea_orm::{
    ColumnTrait, Condition, ConnectionTrait, DbBackend, DbErr, Statement, prelude::Uuid,
};

use super::{AppAccessToken, CsrfToken, Email, Identity, IdentityError, Password, SessionToken};
use crate::{db::TenantTx, permission};

/// The signed-in back-office user, read afresh for every request, so a change to the role or the
/// outlets applies at the next request.
pub struct Session {
    pub account_id: Uuid,
    pub tenant_id: Uuid,
    pub staff_id: Uuid,
    pub staff_name: String,
    pub email: String,
    /// None for a session of an app access token, which needs none.
    pub csrf_token: Option<CsrfToken>,
    /// The token family of an app access token, which names the sign-in session. None for a cookie.
    pub family_id: Option<Uuid>,
    pub idle_expires_at: String,
    pub expires_at: String,
    pub role: Role,
    pub permissions: Vec<String>,
    /// Whether the profile works in every outlet, the ones opened later included.
    pub has_all_outlets: bool,
    /// The outlets the profile works in, archived ones too, because archiving keeps the assignment.
    pub outlet_ids: Vec<Uuid>,
}

impl Session {
    /// Keeps the rows whose outlet `column` is one the profile works in. A profile that works in
    /// every outlet needs no filter, and an outlet opened later is covered too.
    pub fn outlet_filter(&self, column: impl ColumnTrait) -> Condition {
        if self.has_all_outlets {
            Condition::all()
        } else {
            Condition::all().add(column.is_in(self.outlet_ids.iter().copied()))
        }
    }

    /// The session with the role, the permissions and the outlets that are committed now, or none
    /// when the token or the profile no longer gives one. It reads in `tx`, so a caller that has
    /// locked the profile and its role decides on what stays true until the commit.
    pub async fn reread(self, tx: &TenantTx, token: &SessionToken) -> Result<Option<Self>, DbErr> {
        let live_tenant: Option<Uuid> = tx
            .query_one_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                SESSION_TENANT_SQL,
                [token.hash().into()],
            ))
            .await?
            .map(|row| row.try_get_by_index(0))
            .transpose()?
            .flatten();
        if live_tenant.is_none() {
            return Ok(None);
        }
        let profile = Profile::read(tx, self.account_id).await?;
        Ok(profile.map(|profile| Self {
            staff_id: profile.staff_id,
            staff_name: profile.staff_name,
            role: profile.role,
            permissions: profile.permissions,
            has_all_outlets: profile.has_all_outlets,
            outlet_ids: profile.outlet_ids,
            ..self
        }))
    }
}

pub struct Role {
    pub id: Uuid,
    pub name: String,
}

const SESSION_TENANT_SQL: &str = "select identity_session_tenant($1)";

// What a session takes from the staff profile of its account.
struct Profile {
    staff_id: Uuid,
    staff_name: String,
    role: Role,
    permissions: Vec<String>,
    has_all_outlets: bool,
    outlet_ids: Vec<Uuid>,
}

impl Profile {
    // Row-level security scopes the read to the tenant of the transaction. A deactivated profile
    // has no session, whatever token is presented.
    async fn read(tx: &TenantTx, account_id: Uuid) -> Result<Option<Self>, DbErr> {
        let row = tx
            .query_one_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "select s.id as staff_id, s.name::text as staff_name, r.id as role_id, r.name::text as role_name, r.is_owner,
                        r.permissions, s.has_all_outlets,
                        case when s.has_all_outlets then array(select o.id from outlet o order by o.id)
                             else array(select so.outlet_id from staff_outlet so
                                        where so.staff_id = s.id order by so.outlet_id)
                        end as outlet_ids
                 from staff s
                 join role r on r.tenant_id = s.tenant_id and r.id = s.role_id
                 where s.account_id = $1 and s.deactivated_at is null",
                [account_id.into()],
            ))
            .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        // The Owner role holds every permission, even one added after its list was stored.
        let permissions = if row.try_get::<bool>("", "is_owner")? {
            permission::all_names()
        } else {
            row.try_get("", "permissions")?
        };
        Ok(Some(Self {
            staff_id: row.try_get("", "staff_id")?,
            staff_name: row.try_get("", "staff_name")?,
            role: Role {
                id: row.try_get("", "role_id")?,
                name: row.try_get("", "role_name")?,
            },
            permissions,
            has_all_outlets: row.try_get("", "has_all_outlets")?,
            outlet_ids: row.try_get("", "outlet_ids")?,
        }))
    }
}

impl Identity {
    /// Signs in and returns the token of the new session, or none when the email, the password,
    /// the lock or the staff profile does not allow it. Every email costs one Argon2 check.
    pub async fn sign_in(
        &self,
        email: &Email,
        password: Password,
    ) -> Result<Option<SessionToken>, IdentityError> {
        let checked = self.check_password(email.as_str(), password).await?;
        let token = SessionToken::generate()?;
        let csrf_token = CsrfToken::generate()?;
        let signed_in: bool = self
            .call(
                "select identity_complete_sign_in($1, $2, $3, $4, $5)",
                [
                    email.as_str().into(),
                    checked.stored_hash.into(),
                    checked.password_ok.into(),
                    token.hash().into(),
                    csrf_token.as_str().into(),
                ],
            )
            .await?;
        Ok(signed_in.then_some(token))
    }

    /// The live session of a token, or none. Expiry is judged by the database clock.
    pub async fn session(&self, token: &SessionToken) -> Result<Option<Session>, IdentityError> {
        self.load_session(
            "select account_id, tenant_id, email, csrf_token, idle_expires_at, expires_at,
                    null::uuid as family_id
             from identity_find_session($1)",
            token.hash(),
        )
        .await
    }

    /// The tenant of the live session of a token, or none. It writes nothing, so asking does not
    /// move the idle limit as `session` does.
    pub async fn session_tenant(
        &self,
        token: &SessionToken,
    ) -> Result<Option<Uuid>, IdentityError> {
        self.call(SESSION_TENANT_SQL, [token.hash().into()]).await
    }

    /// The live session of an app access token, or none. It is the same session as a cookie gives,
    /// without a CSRF token.
    pub async fn app_session(
        &self,
        token: &AppAccessToken,
    ) -> Result<Option<Session>, IdentityError> {
        self.load_session(
            "select account_id, tenant_id, email, csrf_token, idle_expires_at, expires_at,
                    family_id
             from identity_find_app_session($1)",
            token.hash(),
        )
        .await
    }

    // The credential function says who the token belongs to. The role and the outlets are read
    // afresh here, so every kind of credential gets the same session.
    async fn load_session(
        &self,
        credential_sql: &str,
        token_hash: Vec<u8>,
    ) -> Result<Option<Session>, IdentityError> {
        let Some(row) = self.call_row(credential_sql, [token_hash.into()]).await? else {
            return Ok(None);
        };
        let tenant_id: Uuid = row.try_get("", "tenant_id")?;
        let account_id: Uuid = row.try_get("", "account_id")?;

        let tx = TenantTx::begin(&self.database, tenant_id).await?;
        let profile = Profile::read(&tx, account_id).await?;
        tx.commit().await?;
        let Some(profile) = profile else {
            return Ok(None);
        };

        Ok(Some(Session {
            account_id,
            tenant_id,
            staff_id: profile.staff_id,
            staff_name: profile.staff_name,
            email: row.try_get("", "email")?,
            csrf_token: row
                .try_get::<Option<String>>("", "csrf_token")?
                .map(CsrfToken::from_stored),
            family_id: row.try_get("", "family_id")?,
            idle_expires_at: row.try_get("", "idle_expires_at")?,
            expires_at: row.try_get("", "expires_at")?,
            role: profile.role,
            permissions: profile.permissions,
            has_all_outlets: profile.has_all_outlets,
            outlet_ids: profile.outlet_ids,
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
