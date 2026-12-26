// What every owner dashboard stream shares: the caps on open streams and the one connection that
// listens for sales. A sale or refund that is stored makes PostgreSQL send a notification to the
// channel (`reports::rollup`), the listener turns it into a `Signal`, and each stream takes the
// ones of its own tenant. The notification carries the tenant id and no figure, and a stream reads
// its figures in a transaction of its own under row-level security. So a notification that is
// forged or sent to the wrong stream can only make a stream read its own tenant again.

use std::{sync::Arc, time::Duration};

use axum::response::Response;
use sea_orm::prelude::Uuid;
use sqlx::postgres::PgListener;
use tokio::sync::{OnceCell, broadcast};

use crate::{
    api::{
        error::{ApiError, dashboard_streams_full},
        places::{Limits, Place, Places},
        reports::rollup::CHANNEL,
    },
    db::Database,
};

/// `process`: one stream is a task, a small buffer and a socket, so 50 fit in the memory budget of
/// the VM (`docs/stack.md`, "Memory budget on the VM", capped SSE streams). A starting value to
/// measure on the VM. `tenant`: the owners and managers of one business with the app open at once
/// (assessment). `user`: the app holds one stream for a sign-in. The others cover a phone that
/// changes its network a few times before the server has seen that the old connections are gone
/// (assessment).
const STREAM_LIMITS: Limits = Limits {
    process: 50,
    tenant: 10,
    user: 5,
};
/// What a refused stream is told to wait. A place frees when a stream ends, which is at the latest
/// when its token expires, and 30 seconds keeps the phones that were refused from asking in a loop.
const RETRY_AFTER: Duration = Duration::from_secs(30);
/// A stream drains its receiver all the time and a signal is one tenant id, so 256 is room for a
/// burst of several seconds. A stream that still falls behind reads again, as for a reconnect.
const SIGNAL_BACKLOG: usize = 256;
/// The wait before the listener connects again after it failed. The pool's own wait for a
/// connection comes on top.
const RECONNECT_WAIT: Duration = Duration::from_secs(1);

/// Why a stream may need to read again.
#[derive(Clone, Copy)]
pub(super) enum Signal {
    /// A sale or a refund of this tenant was stored.
    Tenant(Uuid),
    /// The listener was cut off and listens again, so any tenant may have changed unheard.
    RefreshAll,
}

/// The open streams of this process and the listener that feeds them.
#[derive(Clone)]
pub(in crate::api) struct Hub {
    signals: broadcast::Sender<Signal>,
    places: Places,
    // Set once the first stream has made the listener listen. A VM with no owner app open keeps
    // no listening connection, and `app` can be built without a database.
    listening: Arc<OnceCell<()>>,
}

impl Hub {
    pub(in crate::api) fn new() -> Self {
        Self {
            signals: broadcast::channel(SIGNAL_BACKLOG).0,
            places: Places::new(STREAM_LIMITS),
            listening: Arc::new(OnceCell::new()),
        }
    }

    /// Takes one of the places for a stream of this sign-in, which the stream gives back when it
    /// ends, or answers 503 `E-600004`.
    pub(super) fn take_place(&self, tenant_id: Uuid, family_id: Uuid) -> Result<Place, Response> {
        self.places
            .take(tenant_id, family_id)
            .ok_or_else(|| dashboard_streams_full(RETRY_AFTER))
    }

    /// Makes sure the listener is listening, which the first stream does and the others find done.
    /// A stream subscribes and reads after this, so a sale stored after its read is announced to
    /// it. When PostgreSQL cannot be reached the stream is refused and the next one tries again.
    pub(super) async fn listen(&self, database: &Database) -> Result<(), ApiError> {
        self.listening
            .get_or_try_init(|| async {
                let listener = connect(database).await.map_err(|error| {
                    tracing::error!(%error, "cannot listen for owner dashboard changes");
                    ApiError::DatabaseUnavailable
                })?;
                tokio::spawn(relay(listener, database.clone(), self.signals.clone()));
                Ok(())
            })
            .await?;
        Ok(())
    }

    pub(super) fn subscribe(&self) -> broadcast::Receiver<Signal> {
        self.signals.subscribe()
    }
}

async fn connect(database: &Database) -> Result<PgListener, sqlx::Error> {
    let mut listener = database.listener().await?;
    // sqlx reconnects with no pause when the error is not a refused connection, which would spin
    // on a backend that dies at once. The relay reconnects instead, after a pause.
    listener.eager_reconnect(false);
    listener.listen(CHANNEL).await?;
    Ok(listener)
}

// Runs for the life of the process. `try_recv` and not `recv`, because `recv` hides a connection
// that was lost and brought back, and then notifications made in between are never heard of. The
// listener that lost its connection is dropped and a new one is made, so the streams read only
// after a LISTEN that is in place.
async fn relay(mut listener: PgListener, database: Database, signals: broadcast::Sender<Signal>) {
    loop {
        match listener.try_recv().await {
            Ok(Some(notification)) => match Uuid::parse_str(notification.payload()) {
                Ok(tenant_id) => announce(&signals, Signal::Tenant(tenant_id)),
                Err(error) => {
                    tracing::warn!(%error, "an owner dashboard notification names no tenant");
                }
            },
            Ok(None) => {
                tracing::warn!("the listening connection to PostgreSQL was lost");
                listener = reconnect(&database, listener).await;
                announce(&signals, Signal::RefreshAll);
            }
            Err(error) => {
                tracing::warn!(%error, "listening for owner dashboard changes failed");
                listener = reconnect(&database, listener).await;
                announce(&signals, Signal::RefreshAll);
            }
        }
    }
}

// Takes the old listener to end it first, so two connections never listen at once.
async fn reconnect(database: &Database, lost: PgListener) -> PgListener {
    drop(lost);
    loop {
        tokio::time::sleep(RECONNECT_WAIT).await;
        match connect(database).await {
            Ok(listener) => return listener,
            Err(error) => tracing::warn!(%error, "cannot listen for owner dashboard changes"),
        }
    }
}

fn announce(signals: &broadcast::Sender<Signal>, signal: Signal) {
    if signals.send(signal).is_err() {
        // No stream is open, which is no failure. A stream that opens later reads for itself.
        tracing::debug!("no owner dashboard stream to tell");
    }
}
