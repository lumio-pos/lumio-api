// The staff member that a till acts for (`docs/contract/devices.md`, "The signed person"). The
// credential of a device names only the till, so a till that calls for a person names them in the
// `x-lumio-staff` header, signed with the key of the device for the access token of the call. What
// the person may do is read here on every call and never taken from the till.

use axum::http::{HeaderName, request::Parts};
use sea_orm::{ConnectionTrait, DbBackend, Statement, prelude::Uuid};
use serde_json::json;
use utoipa::{
    IntoParams,
    openapi::{
        ObjectBuilder, Required, Type,
        path::{Parameter, ParameterBuilder, ParameterIn},
    },
};

use super::principal::usable_device;
use crate::{
    api::{
        bearer,
        error::{ApiError, database_error},
        principal::StaffPrincipal,
    },
    db::{Database, TenantTx},
    identity::{DeviceAccessToken, DevicePublicKey, DeviceSession, Person, verify_staff_proof},
    permission::{self, Permission},
};

const X_LUMIO_STAFF: HeaderName = HeaderName::from_static("x-lumio-staff");

// A profile that is not deactivated and works in the outlet, with the outlet as `$3`. It is the
// scope of the pull of a till, which is what a device knows of the staff.
macro_rules! active_here {
    () => {
        "s.deactivated_at is null
         and (s.has_all_outlets
              or exists (select 1 from staff_outlet o
                         where o.tenant_id = s.tenant_id and o.staff_id = s.id
                           and o.outlet_id = $3))"
    };
}
pub(in crate::api) use active_here;

// A profile that is locked, for a while or until a manager sets a new PIN.
macro_rules! locked {
    () => {
        "(s.lock_state <> 'none' or coalesce(s.pin_locked_until > now(), false))"
    };
}
pub(in crate::api) use locked;

const STAFF_HERE: &str = concat!(
    "select s.name, s.has_all_outlets, s.pin_verifier is not null as has_pin, ",
    locked!(),
    " as is_locked, r.is_owner, r.permissions
     from staff s
     join role r on r.tenant_id = s.tenant_id and r.id = s.role_id
     where s.tenant_id = $1 and s.id = $2 and ",
    active_here!()
);

/// A staff member who is active in the outlet of a till, as the till may act for them.
pub(in crate::api) struct StaffHere {
    pub(in crate::api) person: Person,
    has_pin: bool,
    is_locked: bool,
}

/// The staff member `staff_id` on the till of `session`. None for a profile that is unknown, is
/// deactivated or does not work in the outlet. A device pulls only the profiles of its outlet, so
/// it is not told which of the three it is.
pub(in crate::api) async fn staff_here(
    tx: &TenantTx,
    session: &DeviceSession,
    staff_id: Uuid,
) -> Result<Option<StaffHere>, ApiError> {
    let row = tx
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            STAFF_HERE,
            [
                tx.tenant_id().into(),
                staff_id.into(),
                session.outlet_id.into(),
            ],
        ))
        .await
        .map_err(database_error)?;
    let Some(row) = row else {
        return Ok(None);
    };
    let staff_name = row.try_get("", "name").map_err(database_error)?;
    let is_owner = row.try_get("", "is_owner").map_err(database_error)?;
    let listed = row.try_get("", "permissions").map_err(database_error)?;
    let held = permission::held(is_owner, listed);
    let profile_has_all_outlets = row.try_get("", "has_all_outlets").map_err(database_error)?;
    Ok(Some(StaffHere {
        person: person_on_till(session, staff_id, staff_name, held, profile_has_all_outlets),
        has_pin: row.try_get("", "has_pin").map_err(database_error)?,
        is_locked: row.try_get("", "is_locked").map_err(database_error)?,
    }))
}

// On a till a person reaches the outlet of the till and nothing else, whatever the profile says.
// The profile still says whether they may write what applies in every outlet. Nobody manages roles
// there, not even the Owner, so somebody who takes a till over cannot change what a role may do.
fn person_on_till(
    session: &DeviceSession,
    staff_id: Uuid,
    staff_name: String,
    mut permissions: Vec<String>,
    profile_has_all_outlets: bool,
) -> Person {
    permissions.retain(|name| name != Permission::RolesManage.name());
    Person {
        tenant_id: session.tenant_id,
        staff_id,
        staff_name,
        permissions,
        outlet_ids: vec![session.outlet_id],
        profile_has_all_outlets,
        device_id: Some(session.device_id),
    }
}

/// The staff member `staff_id` as somebody who acts on the till of `session`. One who cannot sign in
/// on this till gets 403 `E-160007`, and a locked one 403 `E-160006`.
pub(in crate::api) async fn acting_person(
    tx: &TenantTx,
    session: &DeviceSession,
    staff_id: Uuid,
) -> Result<Person, ApiError> {
    let staff = staff_here(tx, session, staff_id)
        .await?
        .filter(|staff| staff.has_pin)
        .ok_or(ApiError::StaffNotInOutlet)?;
    if staff.is_locked {
        return Err(ApiError::StaffPinLocked);
    }
    Ok(staff.person)
}

/// The staff member that the till of `session` acts for in this request. A header that is missing,
/// or that the key of the device did not sign for the access token of this request, gets 401
/// `E-110006`, so the till refreshes its token and signs again. The device and the profile are read
/// now (`usable_device`, `acting_person`), so a revoke, a deactivation, a lock, a new role or a move
/// counts from the next request.
pub(in crate::api) async fn signed_person(
    parts: &Parts,
    database: &Database,
    session: &DeviceSession,
) -> Result<Person, ApiError> {
    let proof = parts
        .headers
        .get(&X_LUMIO_STAFF)
        .and_then(|value| value.to_str().ok())
        .ok_or(ApiError::NotSignedIn)?;
    let access_token = bearer::value(&parts.headers)
        .and_then(DeviceAccessToken::parse)
        .ok_or(ApiError::NotSignedIn)?;

    let tx = TenantTx::begin(database, session.tenant_id)
        .await
        .map_err(database_error)?;
    let device = usable_device(&tx, session).await?;
    let staff_id = DevicePublicKey::from_der(device.public_key)
        .and_then(|key| verify_staff_proof(proof, &key, session.device_id, &access_token))
        .ok_or(ApiError::NotSignedIn)?;
    let person = acting_person(&tx, session, staff_id).await?;
    tx.commit().await.map_err(database_error)?;
    Ok(person)
}

// An operation that takes the principal documents the header by naming the principal under `params`.
impl<P> IntoParams for StaffPrincipal<P> {
    fn into_params(_: impl Fn() -> Option<ParameterIn>) -> Vec<Parameter> {
        vec![
            ParameterBuilder::new()
                .name(X_LUMIO_STAFF.as_str())
                .parameter_in(ParameterIn::Header)
                .required(Required::False)
                .description(Some(
                    "Required from a cashier device and ignored from every other caller. It names the staff member who is signed in on the till: a compact JWS of at most 1024 characters, signed with the key of the device. The header is `{\"alg\":\"ES256\",\"typ\":\"JWT\"}` and nothing else, and the payload is `{\"deviceId\": <deviceId>, \"staffId\": <the staff member>, \"tokenHash\": <hash>, \"iat\": <seconds>}` and nothing else. Both ids are lowercase UUID strings. `tokenHash` is the SHA-256 of the access token of this request, taken over the 64 characters as they are sent, in base64url without padding. The signature has the format of `enrolDevice`. The till signs once for each staff member and access token, and sends the same value until one of the two changes. A value that is missing, does not verify or was made for another access token answers 401 `E-110006`: the till refreshes its token and signs again. The staff member acts with the permissions of the role, without `roles.manage`, and in the outlet of the device only. A staff member who is unknown, deactivated, without a PIN or not in that outlet answers 403 `E-160007`, and one who is locked 403 `E-160006`.",
                ))
                .schema(Some(
                    ObjectBuilder::new()
                        .schema_type(Type::String)
                        .max_length(Some(1024)),
                ))
                .example(Some(json!(
                    include_str!("../../../tests/fixtures/device_keys/device_a.staff_proof.txt")
                        .trim_end()
                )))
                .build(),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn permissions_on_a_till(is_owner: bool, listed: &[Permission]) -> Vec<String> {
        let session = DeviceSession {
            tenant_id: Uuid::from_u128(1),
            device_id: Uuid::from_u128(2),
            outlet_id: Uuid::from_u128(3),
            epoch: Uuid::from_u128(4),
            revoked_at: None,
            drained_at: None,
        };
        let listed = listed.iter().map(|held| held.name().to_owned()).collect();
        let held = permission::held(is_owner, listed);
        person_on_till(&session, Uuid::from_u128(5), "Siti".to_owned(), held, true).permissions
    }

    // No route that a till calls asks for `roles.manage`, so only this shows that it is not there.
    #[test]
    fn nobody_manages_roles_on_a_till_and_the_owner_holds_everything_else() {
        let mut all = permission::all_names();
        all.retain(|name| name != "roles.manage");
        assert_eq!(all.len(), permission::ALL.len() - 1);
        assert_eq!(permissions_on_a_till(true, &[]), all);
        assert_eq!(
            permissions_on_a_till(false, &[Permission::StockView, Permission::RolesManage]),
            ["stock.view"]
        );
    }
}
