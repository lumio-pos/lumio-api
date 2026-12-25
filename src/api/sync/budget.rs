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
use tokio::{
    sync::{OwnedSemaphorePermit, Semaphore},
    time::timeout,
};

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
/// database connection and a parsed body, and the VM sustains 0.6 vCPU. The place is taken after
/// the bytes are read and before they are parsed, so a slow upload holds none of the places and at
/// most this many bodies are parsed at once. A device in flight does hold up to `BODY_LIMIT` bytes
/// of raw body, and there is one per device. A push that waits for a place holds its body too, and
/// `WAIT_ROOM_BYTES` bounds those.
const INGEST_CONCURRENCY: usize = 2;
/// Longest a push waits for an ingest place, in the order the pushes came. A place that is free
/// goes to the push that has waited longest, so no till is served again before the others. A
/// refusal sends the till away for `RETRY_AFTER`, and the tills that were just served come back
/// first, so without this wait the same few tills kept the places while others went 80 seconds
/// without one. A client sets a read timeout of at least 30 seconds for the push, which covers
/// this wait, a batch and its lock waits (`docs/contract/sync.md`, "pushOperations", Budget). The
/// wait is under the 10 seconds of the shutdown drain.
const INGEST_WAIT: Duration = Duration::from_secs(5);
/// Bytes of request body that may wait for an ingest place in all. A waiting push holds its body,
/// and memory is what is at risk, so the room counts bytes: a count of pushes either leaves out
/// part of a fleet of 15 tills or lets 1 MiB bodies fill more than the memory budget allows. Small
/// bodies are bounded by the one push per device. A push whose body does not fit in what is left
/// of the room is refused at once, like one that waited in vain.
const WAIT_ROOM_BYTES: usize = 8 * 1024 * 1024;
/// What a refused device is told to wait. A batch takes about a second.
const RETRY_AFTER: Duration = Duration::from_secs(2);
/// Stock movements that the sales and refunds of one request write in all. A push holds the stock
/// lock of the outlet until it commits, and a sale with a 100-ingredient recipe writes up to 20,000
/// movements in about a second on the load-test machine, so a request of such sales held it for
/// 14.6 s and the owner's stock receipts met the statement timeout. A sale or a refund that would
/// pass the budget is not stored, and it and the operations after it are `not_processed`, so the
/// device sends them in the next request. It is stored whatever it writes when nothing earlier in
/// the request wrote a movement.
pub(super) const MAX_BATCH_MOVEMENTS: usize = 20_000;

/// Bytes of quarantined operations that one tenant may store in a rolling 24 hours, as
/// `sync_quarantine.stored_bytes` counts them. The operation that passes it is still stored, and so
/// is what each other device of the tenant pushes at the same moment. Settled by the session on
/// 24 December 2026 (LUM-249), as is `QUARANTINE_RETRY_AFTER`.
pub(super) const MAX_QUARANTINE_BYTES: i64 = 64 * 1024 * 1024;
/// What a device is told to wait when the first operation of its push needs a budget that is spent.
/// It frees itself over hours, so the wait is that of the timer ping, which also keeps the contact
/// of the device fresh.
pub(super) const QUARANTINE_RETRY_AFTER: Duration = Duration::from_secs(15 * 60);

/// Whether a sale or a refund that writes `planned` movements may join a request that has written
/// `written`.
pub(super) fn movements_fit(written: usize, planned: usize) -> bool {
    written == 0 || written.saturating_add(planned) <= MAX_BATCH_MOVEMENTS
}

/// The pushes in progress: one per device, and `INGEST_CONCURRENCY` that parse a body in all, with
/// the others waiting for a place in the order they came.
#[derive(Clone)]
pub(in crate::api) struct PushBudget {
    ingest: Arc<Semaphore>,
    // Body bytes that wait for `ingest`, one permit per byte.
    waiting_room: Arc<Semaphore>,
    wait: Duration,
    in_flight: Arc<Mutex<HashSet<Uuid>>>,
}

impl PushBudget {
    pub(in crate::api) fn new() -> Self {
        Self::with_limits(INGEST_WAIT, WAIT_ROOM_BYTES)
    }

    // The limits are arguments so that the tests need no clock that moves by itself and no
    // megabytes of body.
    fn with_limits(wait: Duration, room_bytes: usize) -> Self {
        Self {
            ingest: Arc::new(Semaphore::new(INGEST_CONCURRENCY)),
            waiting_room: Arc::new(Semaphore::new(room_bytes)),
            wait,
            in_flight: Arc::default(),
        }
    }

    // Takes an ingest place for a push with a body of `body_len` bytes, or gives `None` when the
    // room for waiting bodies is full or no place came free within `wait`. The semaphore of the
    // places is first in, first out, and a place that is released goes to the head of its queue
    // at once, so a push that arrives later cannot take it, however the two compare in speed.
    async fn take_place(&self, body_len: usize) -> Option<OwnedSemaphorePermit> {
        let bytes = u32::try_from(body_len).ok()?;
        // Held until the place is taken or the wait is over, and so given back on every path.
        let _room = Arc::clone(&self.waiting_room)
            .try_acquire_many_owned(bytes)
            .ok()?;
        timeout(self.wait, Arc::clone(&self.ingest).acquire_owned())
            .await
            .ok()?
            .ok()
    }
}

// The device id in the set of devices that push now, removed when the push ends. A second push of
// a device is refused at once and never queued: a till sends one batch at a time, so the twin is
// a retry of a batch that runs, and it would hold a second copy of the body for nothing.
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
    budget: PushBudget,
    _in_flight: InFlight,
}

impl PushSlot {
    /// Takes one of the places that parse a body, waiting for it for up to `INGEST_WAIT`, or
    /// refuses with 429 when the waiting room is full or the wait is over. A refused push is still
    /// contact, so the device does not lock while the server is busy.
    pub(super) async fn ingest_permit(
        &self,
        database: &Database,
        body_len: usize,
    ) -> Result<OwnedSemaphorePermit, Response> {
        match self.budget.take_place(body_len).await {
            Some(permit) => Ok(permit),
            None => {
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
            budget,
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

    // As in `reports::export`, the tests use real time: a short wait to see a refusal, an hour
    // that no test reaches where a push must keep waiting.
    const SHORT: Duration = Duration::from_millis(20);
    const HOUR: Duration = Duration::from_secs(3600);

    fn hold_both(budget: &PushBudget) -> Vec<OwnedSemaphorePermit> {
        (0..INGEST_CONCURRENCY)
            .map(|_| Arc::clone(&budget.ingest).try_acquire_owned().unwrap())
            .collect()
    }

    fn wait_for_place(
        budget: &PushBudget,
        body_len: usize,
    ) -> tokio::task::JoinHandle<Option<OwnedSemaphorePermit>> {
        let budget = budget.clone();
        tokio::spawn(async move { budget.take_place(body_len).await })
    }

    #[tokio::test]
    async fn pushes_get_the_places_in_the_order_they_came() {
        let budget = PushBudget::with_limits(HOUR, 1000);
        let places = hold_both(&budget);
        let served = Arc::new(Mutex::new(Vec::new()));
        let mut tasks = Vec::new();
        for name in ['a', 'b', 'c'] {
            let (budget, served) = (budget.clone(), Arc::clone(&served));
            tasks.push(tokio::spawn(async move {
                let place = budget.take_place(10).await.unwrap();
                served.lock().unwrap().push(name);
                drop(place);
            }));
            // Lets the push reach its place in the queue before the next one is spawned.
            tokio::task::yield_now().await;
        }
        drop(places);
        for task in tasks {
            task.await.unwrap();
        }
        assert_eq!(*served.lock().unwrap(), ['a', 'b', 'c']);
    }

    #[tokio::test]
    async fn a_push_that_comes_later_cannot_take_a_place_from_one_that_waits() {
        let budget = PushBudget::with_limits(HOUR, 1000);
        let mut places = hold_both(&budget);
        let waiting = wait_for_place(&budget, 10);
        tokio::task::yield_now().await;
        // A place that is released goes to the head of the queue inside the release.
        drop(places.pop());

        let late = PushBudget {
            wait: SHORT,
            ..budget.clone()
        };
        assert!(late.take_place(10).await.is_none());
        assert!(waiting.await.unwrap().is_some());
    }

    #[tokio::test]
    async fn a_push_is_served_when_a_place_comes_free_within_the_wait() {
        let budget = PushBudget::with_limits(HOUR, 1000);
        let mut places = hold_both(&budget);
        let waiting = wait_for_place(&budget, 10);
        tokio::task::yield_now().await;
        assert!(!waiting.is_finished());

        drop(places.pop());
        assert!(waiting.await.unwrap().is_some());
    }

    #[tokio::test]
    async fn a_push_is_refused_when_no_place_comes_free_within_the_wait() {
        let budget = PushBudget::with_limits(SHORT, 1000);
        let _places = hold_both(&budget);
        let started = std::time::Instant::now();
        assert!(budget.take_place(10).await.is_none());
        assert!(started.elapsed() >= SHORT);
        assert_eq!(budget.waiting_room.available_permits(), 1000);
    }

    #[tokio::test]
    async fn a_push_is_refused_at_once_when_the_room_for_waiting_bodies_is_full() {
        let budget = PushBudget::with_limits(HOUR, 100);
        let places = hold_both(&budget);
        let waiting = wait_for_place(&budget, 100);
        tokio::task::yield_now().await;

        let refused = tokio::time::timeout(Duration::from_secs(10), budget.take_place(1))
            .await
            .expect("a full room refuses and does not wait");
        assert!(refused.is_none());

        drop(places);
        assert!(waiting.await.unwrap().is_some());
        assert_eq!(budget.waiting_room.available_permits(), 100);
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
