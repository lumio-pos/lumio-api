// What one device may ask of `pushOperations` (`docs/contract/sync.md`, "pushOperations", Budget).
//
// The numbers were settled by the 7-day load test of LUM-61 (`examples/push_backlog`, results in
// `docs/stack.md`, layer 3). Each is changed here only, and the test is run again after a change.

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

/// Most operations in one request. Each operation that writes holds a savepoint with its own
/// transaction id until the commit, and PostgreSQL slows every snapshot of the server once one
/// transaction holds more than 64, so do not raise this past 64 without running the load test
/// again (`examples/push_backlog`).
pub(super) const MAX_OPERATIONS: usize = 50;
/// Most bytes in one request body.
pub(in crate::api) const BODY_LIMIT: usize = 1024 * 1024;
/// Pushes that parse and apply a body at once, over all devices of the process. A batch holds a
/// database connection and a parsed body, and the VM has 1 vCPU and 1 GB. The place is taken after
/// the bytes are read and before they are parsed, so a slow upload holds none of the places and at
/// most this many bodies are parsed at once. A device in flight does hold up to `BODY_LIMIT` bytes
/// of raw body, and there is one per device.
const INGEST_CONCURRENCY: usize = 2;
/// What a refused device is told to wait. A batch takes about a second.
const RETRY_AFTER: Duration = Duration::from_secs(2);
/// Stock movements that the sales of one request write in all. A push holds the stock lock of the
/// outlet until it commits, and a sale with a 100-ingredient recipe writes up to 20,000 movements
/// in about a second on the load-test machine, so a request of such sales held it for 14.6 s and
/// the owner's stock receipts met the statement timeout. A sale that would pass the budget is not
/// stored, and it and the operations after it are `not_processed`, so the device sends them in
/// the next request. A sale is stored whatever it writes when no earlier sale of the request
/// wrote a movement.
pub(super) const MAX_BATCH_MOVEMENTS: usize = 20_000;

/// Whether a sale that writes `planned` movements may join a request that has written `written`.
pub(super) fn movements_fit(written: usize, planned: usize) -> bool {
    written == 0 || written.saturating_add(planned) <= MAX_BATCH_MOVEMENTS
}

/// The pushes in progress: one per device, and `INGEST_CONCURRENCY` that parse a body in all.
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
}

// The device id in the set of devices that push now, removed when the push ends. A device that is
// refused retries after `RETRY_AFTER`, and a waiting request would hold its body in memory
// meanwhile, so nothing here waits.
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
/// second push of a device costs no read. The device is refused without a contact write, because
/// the push that runs writes contact itself. The place that bounds the parse is taken by
/// `ingest_permit`, once the body is read.
pub(in crate::api) struct PushSlot {
    pub(super) session: DeviceSession,
    ingest: Arc<Semaphore>,
    _in_flight: InFlight,
}

impl PushSlot {
    /// Takes one of the places that parse a body, or refuses with 429. A refused push is still
    /// contact, so the device does not lock while the server is busy.
    pub(super) async fn ingest_permit(
        &self,
        database: &Database,
    ) -> Result<OwnedSemaphorePermit, Response> {
        match Arc::clone(&self.ingest).try_acquire_owned() {
            Ok(permit) => Ok(permit),
            Err(_) => {
                write_contact(database, &self.session)
                    .await
                    .map_err(Response::from)?;
                Err(rate_limited(RETRY_AFTER))
            }
        }
    }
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
        let budget = PushBudget::from_ref(state);
        let in_flight = InFlight::insert(&budget.in_flight, session.device_id)
            .ok_or_else(|| rate_limited(RETRY_AFTER))?;
        Ok(Self {
            session,
            ingest: budget.ingest,
            _in_flight: in_flight,
        })
    }
}

// In a transaction of its own, because nothing else of the request runs. It never waits for the
// device row: a transaction that holds it is a push or another write of the device, and waiting
// would hold a connection of the small pool for as long as that takes.
async fn write_contact(database: &Database, session: &DeviceSession) -> Result<(), ApiError> {
    let tx = TenantTx::begin(database, session.tenant_id)
        .await
        .map_err(database_error)?;
    contact::record_without_waiting(&tx, session.device_id)
        .await
        .map_err(database_error)?;
    tx.commit().await.map_err(database_error)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_device_has_one_push_and_the_process_parses_two_bodies() {
        let budget = PushBudget::new();
        let (a, b) = (Uuid::from_u128(1), Uuid::from_u128(2));
        let first = InFlight::insert(&budget.in_flight, a).expect("the first push is let in");
        assert!(
            InFlight::insert(&budget.in_flight, a).is_none(),
            "one push per device"
        );
        assert!(InFlight::insert(&budget.in_flight, b).is_some());
        drop(first);
        assert!(InFlight::insert(&budget.in_flight, a).is_some());

        let one = Arc::clone(&budget.ingest).try_acquire_owned().unwrap();
        let two = Arc::clone(&budget.ingest).try_acquire_owned().unwrap();
        assert!(Arc::clone(&budget.ingest).try_acquire_owned().is_err());
        drop(one);
        assert!(Arc::clone(&budget.ingest).try_acquire_owned().is_ok());
        drop(two);
    }

    #[test]
    fn a_sale_that_would_pass_the_movement_budget_waits_for_the_next_request() {
        assert!(movements_fit(0, MAX_BATCH_MOVEMENTS));
        assert!(
            movements_fit(0, MAX_BATCH_MOVEMENTS + 1),
            "a sale alone is never refused"
        );
        assert!(movements_fit(15_000, 5_000));
        assert!(!movements_fit(15_000, 5_001));
        assert!(!movements_fit(MAX_BATCH_MOVEMENTS, 1));
    }
}
