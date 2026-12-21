// The staff PIN of a refund made on a cashier device (`docs/contract/staff.md`, "Wrong PINs and
// locks"). A cashier device refunds only for a staff member who proves who they are, because a
// refund pays cash out and the device token alone could name anyone.
//
// The check is three short transactions with the hash between them, so no connection of the small
// pool and no row of the profile is held while PBKDF2 runs (as `setStaffPin` does):
//
// 1. Read the state of the device, the tenant and the profile. A locked profile is refused here,
//    without a hash and without a count.
// 2. Hash the typed PIN against the stored verifier, outside any transaction.
// 3. Count the result in one conditional update that commits before the answer goes out. So the
//    count of a wrong PIN stays whatever the refund would have done, and a right PIN resets it
//    whatever a later rule of the refund says.
//
// The refund then runs in a transaction of its own and never locks the profile row. A push that
// ingests a sale takes the stock rows and then, for a lock report, the profile row, so a refund that
// held the profile through its stock writes could wait for it in a cycle.

use std::{collections::BTreeSet, time::Instant};

use axum::response::Response;
use sea_orm::{ConnectionTrait, DbBackend, EntityTrait, Statement, prelude::Uuid};
use serde_json::json;

use super::create::Refunder;
use crate::{
    api::{
        error::{ApiError, database_error, identity_error, rate_limited},
        rate_limit::RateLimiter,
        read_only::ensure_writable,
        sync::stamp_locked,
    },
    audit::{self, Actor},
    db::{Database, TenantTx, entity::device},
    identity::{DeviceSession, Identity, Pin},
    permission::{Permission, role_holds},
};

/// The staff member a device names and the PIN it typed.
#[derive(Clone)]
pub(super) struct StaffProof {
    pub(super) staff_id: Uuid,
    pub(super) pin: Pin,
}

const PIN_STATE: &str = "select pin_verifier,
            lock_state <> 'none' or coalesce(pin_locked_until > now(), false) as locked
     from staff
     where tenant_id = $1 and id = $2";

// What a profile holds for the check: its verifier, if it has a PIN, and whether it is locked.
struct Stored {
    verifier: Option<String>,
    locked: bool,
}

// The credential was read before this transaction, so an enrolment or a revoke that committed in
// between is found here, as `printers` finds it. A device that is locked for being offline too long
// may still refund, because it is online now.
pub(super) async fn ensure_device_usable(
    tx: &TenantTx,
    session: &DeviceSession,
) -> Result<(), ApiError> {
    let row = device::Entity::find_by_id((tx.tenant_id(), session.device_id))
        .one(tx)
        .await
        .map_err(database_error)?
        .ok_or(ApiError::NotSignedIn)?;
    if row.epoch != session.epoch {
        return Err(ApiError::NotSignedIn);
    }
    if row.revoked_at.is_some() {
        return Err(ApiError::DeviceRevoked);
    }
    Ok(())
}

async fn read_state(tx: &TenantTx, staff_id: Uuid) -> Result<Option<Stored>, ApiError> {
    let row = tx
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            PIN_STATE,
            [tx.tenant_id().into(), staff_id.into()],
        ))
        .await
        .map_err(database_error)?;
    row.map(|row| {
        Ok(Stored {
            verifier: row.try_get("", "pin_verifier").map_err(database_error)?,
            locked: row.try_get("", "locked").map_err(database_error)?,
        })
    })
    .transpose()
}

/// Checks the PIN and counts the result. It answers `Ok` for the right PIN of a profile that is not
/// locked, and the count is back to 0 and committed. Every other answer is an error, and a wrong PIN
/// has counted before it is returned.
pub(super) async fn prove(
    database: &Database,
    identity: &Identity,
    limiter: &RateLimiter,
    session: &DeviceSession,
    proof: &StaffProof,
) -> Result<(), Response> {
    let stored = {
        let tx = TenantTx::begin(database, session.tenant_id)
            .await
            .map_err(database_error)?;
        ensure_device_usable(&tx, session).await?;
        ensure_writable(&tx).await?;
        read_state(&tx, proof.staff_id).await?
    };
    if stored.as_ref().is_some_and(|stored| stored.locked) {
        return Err(ApiError::StaffPinLocked.into());
    }
    let verifier = stored.and_then(|stored| stored.verifier);

    // Counted for every check that hashes, an unknown profile included, so a stolen device token
    // cannot spend the CPU of the VM.
    limiter
        .device_pin_within_budget(session.device_id, Instant::now())
        .map_err(rate_limited)?;
    // A profile that does not exist, or has no PIN, costs the same hash and is not told apart from
    // a wrong PIN.
    let right = identity
        .check_pin(proof.pin.clone(), verifier.clone())
        .await
        .map_err(identity_error)?;
    let Some(verifier) = verifier else {
        return Err(ApiError::WrongStaffPin.into());
    };
    count(database, session, proof.staff_id, &verifier, right).await
}

// One conditional update, so there is no read to go stale. It matches only the verifier that was
// hashed, and only while the profile is not locked: a new PIN or a lock that landed since the read
// leaves the row alone, and nothing is counted. The fifth wrong PIN locks the profile for 15
// minutes (team item 16, C121) and the count stays at 5 when that ends, so the tenth wrong PIN in
// a row is the hard lock, which also tells the tills.
async fn count(
    database: &Database,
    session: &DeviceSession,
    staff_id: Uuid,
    verifier: &str,
    right: bool,
) -> Result<(), Response> {
    let tx = TenantTx::begin(database, session.tenant_id)
        .await
        .map_err(database_error)?;
    let row = tx
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "update staff s set
                 failed_pin_count = case when $4 then 0 else s.failed_pin_count + 1 end,
                 pin_locked_until = case
                     when $4 then null
                     when s.failed_pin_count + 1 = 5 then now() + interval '15 minutes'
                     else s.pin_locked_until end,
                 lock_state = case
                     when not $4 and s.failed_pin_count + 1 >= 10 then 'hard'
                     else s.lock_state end,
                 locked_at = case
                     when not $4 and s.failed_pin_count + 1 >= 10 then now()
                     else s.locked_at end
             where s.tenant_id = $1 and s.id = $2 and s.pin_verifier = $3
               and s.lock_state = 'none'
               and (s.pin_locked_until is null or s.pin_locked_until <= now())
             returning s.lock_state",
            [
                tx.tenant_id().into(),
                staff_id.into(),
                verifier.into(),
                right.into(),
            ],
        ))
        .await
        .map_err(database_error)?;
    let Some(row) = row else {
        let locked = read_state(&tx, staff_id)
            .await?
            .is_some_and(|stored| stored.locked);
        return Err(if locked {
            ApiError::StaffPinLocked
        } else {
            ApiError::WrongStaffPin
        }
        .into());
    };
    let lock_state: String = row.try_get("", "lock_state").map_err(database_error)?;
    if lock_state == "hard" {
        audit::record(
            &tx,
            Actor::Device(session.device_id),
            "staff.lock",
            "staff",
            staff_id,
            None,
            Some(json!({"event": "hard_lock", "applied": true})),
        )
        .await
        .map_err(database_error)?;
        stamp_locked(&tx, &BTreeSet::from([staff_id])).await?;
    }
    tx.commit().await.map_err(database_error)?;
    if right {
        Ok(())
    } else {
        Err(ApiError::WrongStaffPin.into())
    }
}

/// The staff member of a device refund, after the PIN was right: the profile must be active and
/// work in the outlet of the device, and its role must hold `sales.refund`. It is read inside the
/// transaction of the refund, so a deactivation or a role change that committed since the PIN check
/// is found, and it takes no lock on the profile.
pub(super) async fn refunder(
    tx: &TenantTx,
    session: &DeviceSession,
    staff_id: Uuid,
) -> Result<Refunder, ApiError> {
    let row = tx
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "select s.name,
                    s.deactivated_at is null
                        and (s.has_all_outlets
                             or exists (select 1 from staff_outlet o
                                        where o.tenant_id = s.tenant_id and o.staff_id = s.id
                                          and o.outlet_id = $3)) as is_active_here,
                    r.is_owner, r.permissions
             from staff s
             join role r on r.tenant_id = s.tenant_id and r.id = s.role_id
             where s.tenant_id = $1 and s.id = $2",
            [
                tx.tenant_id().into(),
                staff_id.into(),
                session.outlet_id.into(),
            ],
        ))
        .await
        .map_err(database_error)?;
    let Some(row) = row else {
        return Err(ApiError::StaffNotInOutlet);
    };
    if !row
        .try_get::<bool>("", "is_active_here")
        .map_err(database_error)?
    {
        return Err(ApiError::StaffNotInOutlet);
    }
    let is_owner: bool = row.try_get("", "is_owner").map_err(database_error)?;
    let permissions: Vec<String> = row.try_get("", "permissions").map_err(database_error)?;
    if !role_holds(is_owner, &permissions, Permission::SalesRefund) {
        return Err(ApiError::PermissionDenied);
    }
    Ok(Refunder {
        staff_id,
        staff_name: row.try_get("", "name").map_err(database_error)?,
        device_id: Some(session.device_id),
    })
}
