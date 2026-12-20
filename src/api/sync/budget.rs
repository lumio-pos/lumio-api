// What one device may ask of `pushOperations` (`docs/contract/sync.md`, "pushOperations", Budget).
//
// The numbers are the working defaults of open question 5. The 7-day load test of LUM-61 settles
// them, and each is changed here only.

use std::{
    collections::HashSet,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use axum::{
    extract::{FromRef, FromRequestParts},
    http::request::Parts,
    response::Response,
};
use sea_orm::prelude::{TimeDateTimeWithTimeZone, Uuid};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::{
    api::{
        devices::principal::{find_session, push_closed},
        error::{ApiError, database_error, rate_limited},
    },
    db::{Database, TenantTx},
    identity::{DeviceSession, Identity},
};

use super::contact;

/// Most operations in one request.
pub(super) const MAX_OPERATIONS: usize = 50;
/// Most bytes in one request body.
pub(in crate::api) const BODY_LIMIT: usize = 1024 * 1024;
// Pushes that run at once over all devices of the process. A batch holds a database connection
// and a parsed body, and the VM has 1 vCPU and 1 GB.
const INGEST_CONCURRENCY: usize = 2;
// What a refused device is told to wait. A batch takes about a second.
const RETRY_AFTER: Duration = Duration::from_secs(2);

/// The pushes in progress: one per device, and `INGEST_CONCURRENCY` in all.
#[derive(Clone)]
pub(in crate::api) struct PushBudget {
    ingest: Arc<Semaphore>,
    in_flight: Arc<Mutex<HashSet<Uuid>>>,
}

impl PushBudget {
    pub(in crate::api) fn new() -> Self {
        Self {
            ingest: Arc::new(Semaphore::new(INGEST_CONCURRENCY)),
            in_flight: Arc::default(),
        }
    }

    // Neither waits: a device that is refused retries after `RETRY_AFTER`, and a waiting request
    // would hold its body in memory meanwhile.
    fn try_take(&self, device_id: Uuid) -> Option<(InFlight, OwnedSemaphorePermit)> {
        let in_flight = InFlight::insert(&self.in_flight, device_id)?;
        let permit = Arc::clone(&self.ingest).try_acquire_owned().ok()?;
        Some((in_flight, permit))
    }
}

// The device id in the set of devices that push now, removed when the push ends.
struct InFlight {
    set: Arc<Mutex<HashSet<Uuid>>>,
    device_id: Uuid,
}

impl InFlight {
    fn insert(set: &Arc<Mutex<HashSet<Uuid>>>, device_id: Uuid) -> Option<Self> {
        // The set holds no invariant a panic could break, so a poisoned lock is used as it is.
        let free = set
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(device_id);
        free.then(|| Self {
            set: Arc::clone(set),
            device_id,
        })
    }
}

impl Drop for InFlight {
    fn drop(&mut self) {
        self.set
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.device_id);
    }
}

/// The cashier device of a push that has its place in the budget, for as long as the request lives.
///
/// It authenticates like `DevicePrincipal`, except that a revoked device is accepted until its
/// queue is drained or the window after the revoke is over. It runs before the body is read, so a
/// refused push costs no parse and at most `INGEST_CONCURRENCY` bodies are parsed at once. A refused
/// push is still contact, so the device does not lock while the server is busy.
pub(in crate::api) struct PushSlot {
    pub(super) session: DeviceSession,
    _in_flight: InFlight,
    _permit: OwnedSemaphorePermit,
}

impl<S> FromRequestParts<S> for PushSlot
where
    S: Send + Sync,
    Identity: FromRef<S>,
    Database: FromRef<S>,
    PushBudget: FromRef<S>,
{
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Response> {
        let session = find_session(parts, state).await?;
        if push_closed(
            session.revoked_at,
            session.drained_at,
            TimeDateTimeWithTimeZone::now_utc(),
        ) {
            return Err(ApiError::DeviceRevoked.into());
        }
        match PushBudget::from_ref(state).try_take(session.device_id) {
            Some((in_flight, permit)) => Ok(Self {
                session,
                _in_flight: in_flight,
                _permit: permit,
            }),
            None => {
                write_contact(&Database::from_ref(state), &session)
                    .await
                    .map_err(Response::from)?;
                Err(rate_limited(RETRY_AFTER))
            }
        }
    }
}

// In a transaction of its own, because nothing else of the request runs.
async fn write_contact(database: &Database, session: &DeviceSession) -> Result<(), ApiError> {
    let tx = TenantTx::begin(database, session.tenant_id)
        .await
        .map_err(database_error)?;
    contact::record(&tx, session.device_id)
        .await
        .map_err(database_error)?;
    tx.commit().await.map_err(database_error)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_device_has_one_push_and_the_process_has_two() {
        let budget = PushBudget::new();
        let (a, b, c) = (Uuid::from_u128(1), Uuid::from_u128(2), Uuid::from_u128(3));
        let first = budget.try_take(a).expect("the first device is let in");
        assert!(budget.try_take(a).is_none(), "one push per device");
        let second = budget.try_take(b).expect("the second device is let in");
        assert!(budget.try_take(c).is_none(), "two pushes in all");
        // The refused device took no place: it is let in when one frees.
        drop(first);
        assert!(budget.try_take(a).is_some());
        drop(second);
        assert!(budget.try_take(c).is_some());
    }
}
