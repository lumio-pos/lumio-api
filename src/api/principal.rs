use axum::{
    extract::{FromRef, FromRequestParts},
    http::{HeaderName, request::Parts},
    response::Response,
};
use sea_orm::{
    ColumnTrait, EntityTrait, QueryFilter, QueryOrder, QuerySelect, prelude::Uuid,
    sea_query::LockType,
};

use super::{
    bearer, cookie,
    devices::{
        principal::{DevicePrincipal, usable_device},
        staff::{acting_person, signed_person},
    },
    error::{ApiError, database_error, identity_error, invalid_field},
};
use crate::{
    db::{
        Database, TenantTx,
        entity::{role, staff},
    },
    identity::{AppAccessToken, DeviceSession, Identity, Person, Session, SessionToken},
    permission::Permission,
};

pub(super) const X_CSRF_TOKEN: HeaderName = HeaderName::from_static("x-csrf-token");

/// The one credential a request carries.
pub(super) enum Credential {
    Cookie(SessionToken),
    Bearer(AppAccessToken),
}

/// The signed-in user by the session cookie or by an owner-app access token. The owner app is
/// read-only at launch (`CLAUDE.md`, "Fixed"), so only reads it makes and `deleteSession` take
/// this, never another write. The billing routes wrap it in `BillingCaller`, which lets only the
/// cookie through, so `updateSubscriptionInterval` is a write that a bearer token cannot make. Without a live session the route answers 401 `E-110006`, and with a
/// wrong CSRF token on a cookie 403 `E-110007`. A bearer token needs no CSRF token. The origin
/// layer has already refused a cross-site request.
pub(super) struct AnyPrincipal {
    pub(super) session: Session,
    pub(super) credential: Credential,
}

/// The signed-in user of a request that carries an owner-app access token and nothing else. A
/// cookie gets 401 `E-110006` with no lookup, so the web back office cannot use a route that takes
/// this. The owner app is the only caller of the owner dashboard (`docs/contract/reports-owner-app.md`).
pub(super) struct AppPrincipal {
    pub(super) session: Session,
    /// The token family of the access token, which names the sign-in session of the app.
    pub(super) family_id: Uuid,
}

/// The signed-in back-office user of a request that carries the session cookie. A bearer token
/// gets 401 `E-110006`. Every route takes this one unless the owner app or a till calls it.
pub(super) struct Principal {
    pub(super) session: Session,
    pub(super) token: SessionToken,
}

/// The person who acts on a route that a till calls for its staff member: the signed-in user `P`,
/// or the staff member whom the till names in the signed `x-lumio-staff` header (`signed_person`).
/// A route that needs a person is closed to a till until it takes this. The device token alone gets
/// 401 `E-110006` here, so a till never acts with rights of its own. `P` is `AnyPrincipal` on a read
/// that the owner app makes too. A read takes `person_for_read`. A write begins with `begin_write`,
/// with `begin_tenant_write` when it applies in every outlet, or with `begin_access_write` when it
/// gives or takes access, and is recorded with `Person::actor`, which names the till too.
pub(super) struct StaffPrincipal<P = Principal>(Caller<P>);

enum Caller<P> {
    User(P),
    // The till, and the staff member whom it acts for.
    Till(DeviceSession, Box<Person>),
}

impl AnyPrincipal {
    /// Refuses with 403 `E-110011` a caller whose role lacks the permission. A handler calls it
    /// before any other check, so a caller without the permission learns nothing about a record.
    pub(super) fn require(&self, permission: Permission) -> Result<(), ApiError> {
        require(&self.session, permission)
    }
}

impl AppPrincipal {
    /// As `AnyPrincipal::require`.
    pub(super) fn require(&self, permission: Permission) -> Result<(), ApiError> {
        require(&self.session, permission)
    }
}

impl Principal {
    /// As `AnyPrincipal::require`.
    pub(super) fn require(&self, permission: Permission) -> Result<(), ApiError> {
        require(&self.session, permission)
    }

    /// Refuses with 403 `E-180002` a caller who does not work in all outlets. A write that applies
    /// in every outlet of the tenant needs it.
    pub(super) fn require_all_outlets(&self) -> Result<(), ApiError> {
        require_all_outlets(&self.session)
    }

    /// Begins the transaction of a write that gives or takes access: staff, roles, invitations,
    /// enrolment codes and the revoke of a device. The session was read before the body came and
    /// before any lock, so it is read again here, and the write decides on the session this
    /// returns. One that has ended by then gets 401 `E-110006`, and one whose role lost
    /// `permission` gets 403 `E-110011`.
    ///
    /// Such writes take their locks in one order, so they never deadlock each other: the staff rows
    /// of the caller and of `target` by id, the caller's role, the Owner role
    /// (`guard::ensure_owner_stays`), and the other records after those. `NO KEY UPDATE` and
    /// `SHARE` leave the inserts that point at the rows alone, such as a sale of the caller. A sync
    /// push locks its device first and staff rows in the order of its operations, so a deadlock
    /// with one is possible but rare: PostgreSQL ends one side, and a push rolls back whole and is
    /// sent again.
    pub(super) async fn begin_access_write(
        self,
        database: &Database,
        permission: Permission,
        target: Option<Uuid>,
    ) -> Result<(TenantTx, Session), ApiError> {
        let tx = begin_with_caller_locked(database, &self.session, target).await?;
        let session = self
            .session
            .reread(&tx, &self.token)
            .await
            .map_err(database_error)?
            .ok_or(ApiError::NotSignedIn)?;
        require(&session, permission)?;
        Ok((tx, session))
    }
}

impl<P: AsRef<Person>> StaffPrincipal<P> {
    /// As `AnyPrincipal::require`.
    pub(super) fn require(&self, permission: Permission) -> Result<(), ApiError> {
        require(self.person_for_read(), permission)
    }

    /// The person as the request found them. A write takes the one of `begin_write` instead.
    pub(super) fn person_for_read(&self) -> &Person {
        match &self.0 {
            Caller::User(user) => user.as_ref(),
            Caller::Till(_, person) => person,
        }
    }
}

// Not for `AnyPrincipal`, because the owner app writes nothing.
impl StaffPrincipal {
    /// Begins the transaction of a write and gives the person who makes it. The till and its staff
    /// member were read before the body came, so both are read again here, by the rules of
    /// `signed_person`, and the write decides on the person this returns. One whose role lost
    /// `permission` gets 403 `E-110011`. A signed-in user is not read again.
    pub(super) async fn begin_write(
        self,
        database: &Database,
        permission: Permission,
    ) -> Result<(TenantTx, Person), ApiError> {
        let tx = TenantTx::begin(database, self.person_for_read().tenant_id)
            .await
            .map_err(database_error)?;
        let person = match self.0 {
            Caller::User(user) => *user.session.person,
            Caller::Till(till, person) => person_now(&tx, &till, person.staff_id).await?,
        };
        require(&person, permission)?;
        Ok((tx, person))
    }

    /// As `begin_write`, for a write that applies in every outlet of the tenant. A person who does
    /// not work in all outlets gets 403 `E-180002`.
    pub(super) async fn begin_tenant_write(
        self,
        database: &Database,
        permission: Permission,
    ) -> Result<(TenantTx, Person), ApiError> {
        let (tx, person) = self.begin_write(database, permission).await?;
        require_all_outlets(&person)?;
        Ok((tx, person))
    }

    /// As `Principal::begin_access_write`. The staff member of a till is locked and read again as a
    /// user is, with the answers of `begin_write`.
    pub(super) async fn begin_access_write(
        self,
        database: &Database,
        permission: Permission,
        target: Option<Uuid>,
    ) -> Result<(TenantTx, Person), ApiError> {
        match self.0 {
            Caller::User(user) => {
                let (tx, session) = user
                    .begin_access_write(database, permission, target)
                    .await?;
                Ok((tx, *session.person))
            }
            Caller::Till(till, person) => {
                let tx = begin_with_caller_locked(database, &person, target).await?;
                let person = person_now(&tx, &till, person.staff_id).await?;
                require(&person, permission)?;
                Ok((tx, person))
            }
        }
    }

    /// Refuses with 400 `E-100005` a body of a till that names a field which is changed in the back
    /// office only. `fields` has each such field of the body, and whether the body names it.
    pub(super) fn refuse_from_till(&self, fields: &[(&'static str, bool)]) -> Result<(), Response> {
        let named = fields.iter().find(|(_, is_named)| *is_named);
        match (&self.0, named) {
            (Caller::Till(..), Some((field, _))) => Err(invalid_field(
                *field,
                format!("`{field}` is changed in the back office only."),
            )),
            _ => Ok(()),
        }
    }
}

// The transaction of `begin_access_write` with its first locks: the staff rows, then the role of
// the caller. What the caller may do is read after it, in a statement of its own: one that waits for
// a lock sees the locked row as it is after the wait, but the rows it joins as they were before. That
// read also refuses a caller whose row is gone.
async fn begin_with_caller_locked(
    database: &Database,
    caller: &Person,
    target: Option<Uuid>,
) -> Result<TenantTx, ApiError> {
    let caller_id = caller.staff_id;
    let tx = TenantTx::begin(database, caller.tenant_id)
        .await
        .map_err(database_error)?;
    let locked = staff::Entity::find()
        .filter(staff::Column::Id.is_in([caller_id, target.unwrap_or(caller_id)]))
        .order_by_asc(staff::Column::Id)
        .lock(LockType::NoKeyUpdate)
        .all(&tx)
        .await
        .map_err(database_error)?;
    if let Some(caller) = locked.into_iter().find(|row| row.id == caller_id) {
        // The Owner role never changes, so it needs no lock here. Two owners who both shared it
        // would block each other in `guard::ensure_owner_stays`.
        role::Entity::find_by_id((tx.tenant_id(), caller.role_id))
            .filter(role::Column::IsOwner.eq(false))
            .lock(LockType::Share)
            .one(&tx)
            .await
            .map_err(database_error)?;
    }
    Ok(tx)
}

// The till and its staff member as they are now, by the rules of `signed_person`.
async fn person_now(
    tx: &TenantTx,
    till: &DeviceSession,
    staff_id: Uuid,
) -> Result<Person, ApiError> {
    usable_device(tx, till).await?;
    acting_person(tx, till, staff_id).await
}

impl AsRef<Person> for AnyPrincipal {
    fn as_ref(&self) -> &Person {
        &self.session
    }
}

impl AsRef<Person> for Principal {
    fn as_ref(&self) -> &Person {
        &self.session
    }
}

/// Who calls a route that a signed-in user and a cashier device both read.
pub(super) enum UserOrDevice<P> {
    User(P),
    Device(DeviceSession),
}

/// Takes the user `P` of the request, and the cashier device when the request has no user session.
/// A device token has the shape of an owner-app token, so the lookup of the owner app finds no
/// session for it, and the device lookup is the next to try. A refusal of the user session itself,
/// such as the CSRF check, is the answer.
pub(super) async fn user_or_device<P, S>(
    parts: &mut Parts,
    state: &S,
) -> Result<UserOrDevice<P>, ApiError>
where
    S: Send + Sync,
    Identity: FromRef<S>,
    P: FromRequestParts<S, Rejection = ApiError>,
{
    match P::from_request_parts(parts, state).await {
        Ok(user) => Ok(UserOrDevice::User(user)),
        Err(ApiError::NotSignedIn) => {
            let device = DevicePrincipal::from_request_parts(parts, state).await?;
            Ok(UserOrDevice::Device(device.session))
        }
        Err(error) => Err(error),
    }
}

// The Owner role holds every permission here, even one added after its list was stored.
pub(super) fn require(person: &Person, permission: Permission) -> Result<(), ApiError> {
    if person
        .permissions
        .iter()
        .any(|held| held == permission.name())
    {
        Ok(())
    } else {
        Err(ApiError::PermissionDenied)
    }
}

// The profile decides and not the scope of the call: the scope of a till is its own outlet, and a
// person who works in every outlet may still change an item there.
fn require_all_outlets(person: &Person) -> Result<(), ApiError> {
    if person.profile_has_all_outlets {
        Ok(())
    } else {
        Err(ApiError::OutletOutOfScope)
    }
}

impl<S> FromRequestParts<S> for AnyPrincipal
where
    S: Send + Sync,
    Identity: FromRef<S>,
{
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, ApiError> {
        let credential = credential(parts)?;
        let session = match &credential {
            Credential::Cookie(token) => cookie_session(parts, state, token).await?,
            Credential::Bearer(token) => app_session(state, token).await?,
        };
        Ok(Self {
            session,
            credential,
        })
    }
}

impl<S> FromRequestParts<S> for AppPrincipal
where
    S: Send + Sync,
    Identity: FromRef<S>,
{
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, ApiError> {
        let Credential::Bearer(token) = credential(parts)? else {
            return Err(ApiError::NotSignedIn);
        };
        let session = app_session(state, &token).await?;
        // The lookup of an app access token always finds its family.
        let family_id = session.family_id.ok_or(ApiError::Internal)?;
        Ok(Self { session, family_id })
    }
}

impl<S> FromRequestParts<S> for Principal
where
    S: Send + Sync,
    Identity: FromRef<S>,
{
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, ApiError> {
        let Credential::Cookie(token) = credential(parts)? else {
            return Err(ApiError::NotSignedIn);
        };
        let session = cookie_session(parts, state, &token).await?;
        Ok(Self { session, token })
    }
}

impl<P, S> FromRequestParts<S> for StaffPrincipal<P>
where
    S: Send + Sync,
    Identity: FromRef<S>,
    Database: FromRef<S>,
    P: FromRequestParts<S, Rejection = ApiError> + Send,
{
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, ApiError> {
        Ok(Self(match user_or_device::<P, _>(parts, state).await? {
            UserOrDevice::User(user) => Caller::User(user),
            UserOrDevice::Device(till) => {
                let database = Database::from_ref(state);
                let person = signed_person(parts, &database, &till).await?;
                Caller::Till(till, Box::new(person))
            }
        }))
    }
}

// A request with both a cookie and a bearer token has two claims to who it is, and picking one
// would let a stray header or cookie decide, so it is refused like a request with neither.
fn credential(parts: &Parts) -> Result<Credential, ApiError> {
    match (
        cookie::BACK_OFFICE.token(&parts.headers),
        bearer::value(&parts.headers),
    ) {
        (Some(token), None) => Ok(Credential::Cookie(token)),
        (None, Some(raw)) => AppAccessToken::parse(raw)
            .map(Credential::Bearer)
            .ok_or(ApiError::NotSignedIn),
        _ => Err(ApiError::NotSignedIn),
    }
}

async fn app_session<S>(state: &S, token: &AppAccessToken) -> Result<Session, ApiError>
where
    Identity: FromRef<S>,
{
    Identity::from_ref(state)
        .app_session(token)
        .await
        .map_err(identity_error)?
        .ok_or(ApiError::NotSignedIn)
}

// Only a cookie is sent by the browser by itself, so only a cookie session needs the CSRF token.
async fn cookie_session<S>(
    parts: &Parts,
    state: &S,
    token: &SessionToken,
) -> Result<Session, ApiError>
where
    Identity: FromRef<S>,
{
    let session = Identity::from_ref(state)
        .session(token)
        .await
        .map_err(identity_error)?
        .ok_or(ApiError::NotSignedIn)?;
    let csrf_ok = parts.method.is_safe()
        || parts.headers.get(&X_CSRF_TOKEN).is_some_and(|value| {
            session
                .csrf_token
                .as_ref()
                .is_some_and(|csrf| csrf.matches(value.as_bytes()))
        });
    if csrf_ok {
        Ok(session)
    } else {
        Err(ApiError::CrossSiteRequest)
    }
}
