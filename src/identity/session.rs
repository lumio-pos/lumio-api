use std::ops::Deref;

use sea_orm::{
    ColumnTrait, Condition, ConnectionTrait, DbBackend, DbErr, Statement, prelude::Uuid,
};

use super::{AppAccessToken, CsrfToken, Email, Identity, IdentityError, Password, SessionToken};
use crate::{audit::Actor, db::TenantTx, permission};

/// The staff member who acts, read afresh for every request, so a change to the role or the
/// outlets applies at the next request.
pub struct Person {
    pub tenant_id: Uuid,
    pub staff_id: Uuid,
    pub staff_name: String,
    pub permissions: Vec<String>,
    /// The outlets the profile works in, archived ones too, because archiving keeps the assignment.
    /// On a till only its outlet, whatever the profile says.
    pub outlet_ids: Vec<Uuid>,
    /// Whether the profile works in every outlet, also while the person is on a till. It says who
    /// may write what applies in every outlet, such as an item.
    pub profile_has_all_outlets: bool,
    /// The till the person is signed in on. None in the back office and the owner app.
    pub device_id: Option<Uuid>,
}

impl Person {
    /// Who a write of the person is recorded under. Every handler takes the actor from here, so a
    /// write made on a till always names the till too.
    pub fn actor(&self) -> Actor {
        match self.device_id {
            Some(device_id) => Actor::StaffOnDevice {
                staff_id: self.staff_id,
                device_id,
            },
            None => Actor::Staff(self.staff_id),
        }
    }

    /// Whether the call reaches every outlet, the ones opened later included. Never on a till, which
    /// reaches its own outlet only.
    pub fn has_all_outlets(&self) -> bool {
        self.profile_has_all_outlets && self.device_id.is_none()
    }

    /// Keeps the rows whose outlet `column` is one the profile works in. A profile that works in
    /// every outlet needs no filter, and an outlet opened later is covered too.
    pub fn outlet_filter(&self, column: impl ColumnTrait) -> Condition {
        if self.has_all_outlets() {
            Condition::all()
        } else {
            Condition::all().add(column.is_in(self.outlet_ids.iter().copied()))
        }
    }

    // Row-level security scopes the read to the tenant of the transaction. A deactivated profile
    // has no session, whatever token is presented.
    async fn of_account(tx: &TenantTx, account_id: Uuid) -> Result<Option<(Self, Role)>, DbErr> {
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
        let profile_has_all_outlets = row.try_get("", "has_all_outlets")?;
        let person = Self {
            tenant_id: tx.tenant_id(),
            staff_id: row.try_get("", "staff_id")?,
            staff_name: row.try_get("", "staff_name")?,
            permissions: permission::held(
                row.try_get("", "is_owner")?,
                row.try_get("", "permissions")?,
            ),
            outlet_ids: row.try_get("", "outlet_ids")?,
            profile_has_all_outlets,
            device_id: None,
        };
        let role = Role {
            id: row.try_get("", "role_id")?,
            name: row.try_get("", "role_name")?,
        };
        Ok(Some((person, role)))
    }
}

/// The sign-in of a back-office account, by cookie or by an access token of the owner app, and the
/// person behind it. It derefs to the `Person`, so a handler reads `session.staff_id`.
pub struct Session {
    // In a box, to keep the enums of callers small: each holds a session or a device.
    pub person: Box<Person>,
    pub role: Role,
    pub account_id: Uuid,
    pub email: String,
    /// None for a session of an app access token, which needs none.
    pub csrf_token: Option<CsrfToken>,
    /// The token family of an app access token, which names the sign-in session. None for a cookie.
    pub family_id: Option<Uuid>,
    pub idle_expires_at: String,
    pub expires_at: String,
}

impl Deref for Session {
    type Target = Person;

    fn deref(&self) -> &Person {
        &self.person
    }
}

impl Session {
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
        let found = Person::of_account(tx, self.account_id).await?;
        Ok(found.map(|(person, role)| Self {
            person: Box::new(person),
            role,
            ..self
        }))
    }
}

pub struct Role {
    pub id: Uuid,
    pub name: String,
}

const SESSION_TENANT_SQL: &str = "select identity_session_tenant($1)";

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
        let found = Person::of_account(&tx, account_id).await?;
        tx.commit().await?;
        let Some((person, role)) = found else {
            return Ok(None);
        };

        Ok(Some(Session {
            person: Box::new(person),
            role,
            account_id,
            email: row.try_get("", "email")?,
            csrf_token: row
                .try_get::<Option<String>>("", "csrf_token")?
                .map(CsrfToken::from_stored),
            family_id: row.try_get("", "family_id")?,
            idle_expires_at: row.try_get("", "idle_expires_at")?,
            expires_at: row.try_get("", "expires_at")?,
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
