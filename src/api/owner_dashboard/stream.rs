// `streamOwnerDashboard`: one task for each open stream. It reads the dashboard when the stream
// opens, tells the client, and then reads it again whenever the hub says a sale or a refund of the
// tenant was stored, at most once a second. It holds no transaction and no connection between two
// reads. The task ends when the client goes away, when the access token expires, when the server
// shuts down, or when a read fails, and a client that reconnects gets the whole state again.

use std::{convert::Infallible, time::Duration};

use axum::{
    Extension,
    extract::State,
    response::{
        IntoResponse, Response,
        sse::{Event, KeepAlive, Sse},
    },
};
use serde::Serialize;
use tokio::{
    sync::{
        broadcast,
        broadcast::error::RecvError,
        mpsc::{self, error::SendTimeoutError},
    },
    time::{Instant, sleep},
};
use tokio_stream::wrappers::ReceiverStream;

use super::{
    ClosingReason, DashboardStreamClosing, OwnerDashboard, OwnerDashboardEventName,
    hub::{Hub, Signal},
    read, read_first,
};
use crate::{
    api::{
        error::{Internal, NotSignedIn, PermissionRefused, StreamUnavailable},
        places::Place,
        principal::AppPrincipal,
    },
    db::Database,
    identity::Session,
    permission::Permission,
    server::Stopping,
};

/// How long a change waits before the stream reads. The first signal starts the wait and the ones
/// that come in it join the read, so a busy outlet is read once a second and not on every sale.
const THROTTLE: Duration = Duration::from_secs(1);
/// Events that can wait for the client. The newest state is all a client needs, so little room is
/// enough.
const EVENT_BACKLOG: usize = 2;
/// How long an event waits once the buffers of a client that does not read are full. The socket
/// buffers take many events first, so a stalled client keeps its place for minutes and at the
/// latest until its token expires, and then this ends the stream.
const CLIENT_WAIT: Duration = Duration::from_secs(30);

#[utoipa::path(
    get,
    path = "/owner-dashboard/events",
    operation_id = "streamOwnerDashboard",
    tag = crate::api::OWNER_DASHBOARD_TAG,
    summary = "Stream the sales of today at each outlet",
    description = "Opens a stream of server-sent events that carries the same body as `getOwnerDashboard`. It needs `reports.view` and the owner-app access token as a bearer token, and the session cookie of the back office answers 401 `E-110006`. The stream starts with a `dashboard` event on every connect and reconnect. Another follows after a sale or a refund of the tenant is stored, at most one a second, so a busy outlet is not read on every sale. Every event holds the whole body, so a client never merges. A frame has `event:` with the name, `id:` with a number that counts the events of this stream from 1, and `data:` with the bare JSON of the schema, and the response is not an envelope. The server ignores `Last-Event-ID`, because it keeps no events to replay: after a reconnect the first event is the full state. A comment line every 15 seconds keeps the connection open. When the access token runs out, at most 15 minutes after the connect, the server sends a `closing` event with `reason` `token_expired` and ends the stream, and the app refreshes the token and connects again. The stream ends with no event when the service shuts down, when a read of the database fails, and when a client that stopped reading has filled its buffers, and the client connects again. A token that is revoked, and a change of the role or the outlets of the user, take effect when the stream ends, and so does a business date that rolls over or an outlet that is renamed, until the next sale. The service holds at most 50 open streams, at most 10 of one tenant and at most 5 of one sign-in of the app, and answers 503 `E-600004` with `Retry-After` when one of these limits is reached. A refused request holds no place. It works when the tenant is `read_only`. A proxy in front of the service must neither buffer this response nor end it after a time.",
    params(("Last-Event-ID" = Option<String>, Header, description = "The `id` of the last event the client got. The server ignores it.", example = "12")),
    security(("bearer" = [])),
    responses(
        (
            status = OK,
            description = "A stream of `dashboard` events, then a `closing` event when the token expires. The `data` of a `dashboard` event is an `OwnerDashboard` and the `data` of a `closing` event is a `DashboardStreamClosing`, both without the envelope. Example frame: `event: dashboard`, `id: 1`, `data: {\"outlets\":[],\"allOutlets\":{...},\"generatedAt\":\"2026-12-21T02:00:00.000Z\"}`.",
            content_type = "text/event-stream",
            body = String
        ),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(PermissionRefused)),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = inline(StreamUnavailable)),
    ),
)]
pub(in crate::api) async fn stream_owner_dashboard(
    principal: AppPrincipal,
    State(database): State<Database>,
    State(hub): State<Hub>,
    stopping: Option<Extension<Stopping>>,
) -> Result<impl IntoResponse, Response> {
    principal.require(Permission::ReportsView)?;
    // In this order: the listener listens, then the stream takes its place, subscribes and reads.
    // A sale that commits after the read is announced to the stream, and one that committed before
    // is in it. The place comes after the listen, so a stream that waits for a database that is
    // down holds none, and after the permission check, so a caller without a session cannot fill
    // the places or find out how many are taken.
    hub.listen(&database).await?;
    let place = hub.take_place(principal.session.tenant_id, principal.family_id)?;
    let signals = hub.subscribe();
    let (first, token_left) = read_first(&database, &principal.session).await?;

    let (sender, receiver) = mpsc::channel(EVENT_BACKLOG);
    tokio::spawn(
        Feed {
            database,
            session: principal.session,
            signals,
            frames: Frames { sender, last_id: 0 },
            stopping: stopping.map(|Extension(stopping)| stopping),
            _place: place,
        }
        .run(first, token_left),
    );
    Ok(Sse::new(ReceiverStream::new(receiver)).keep_alive(KeepAlive::default()))
}

// What the task of one stream owns. The place goes back to the hub when the task ends, whichever
// way it ends, because `run` keeps `self` to its end.
struct Feed {
    database: Database,
    session: Session,
    signals: broadcast::Receiver<Signal>,
    frames: Frames,
    stopping: Option<Stopping>,
    // Only held, to be dropped with the task.
    _place: Place,
}

impl Feed {
    async fn run(mut self, first: OwnerDashboard, token_left: Duration) {
        if !self
            .frames
            .send(OwnerDashboardEventName::Dashboard, &first)
            .await
        {
            return;
        }

        let expiry = sleep(token_left);
        tokio::pin!(expiry);
        // Throttle and not debounce: the wait starts at the first signal and later ones join it,
        // so a busy outlet is still read once in each wait.
        let throttle = sleep(THROTTLE);
        tokio::pin!(throttle);
        let mut waiting = false;
        loop {
            tokio::select! {
                () = self.frames.sender.closed() => return,
                () = &mut expiry => {
                    let closing = DashboardStreamClosing { reason: ClosingReason::TokenExpired };
                    self.frames.send(OwnerDashboardEventName::Closing, &closing).await;
                    return;
                }
                () = stop_requested(&mut self.stopping) => return,
                signal = self.signals.recv() => {
                    let changed = match signal {
                        Ok(Signal::Tenant(tenant_id)) => tenant_id == self.session.tenant_id,
                        Ok(Signal::RefreshAll) | Err(RecvError::Lagged(_)) => true,
                        // The hub keeps a sender for as long as the service runs.
                        Err(RecvError::Closed) => return,
                    };
                    if changed && !waiting {
                        waiting = true;
                        throttle.as_mut().reset(Instant::now() + THROTTLE);
                    }
                }
                () = &mut throttle, if waiting => {
                    waiting = false;
                    // `database_error` has logged the cause. The client reconnects and is told
                    // by the first read of the next stream.
                    let Ok(dashboard) = read(&self.database, &self.session).await else { return };
                    if !self.frames.send(OwnerDashboardEventName::Dashboard, &dashboard).await {
                        return;
                    }
                }
            }
        }
    }
}

// A server that cannot be told to stop, as in a test that calls the router, never stops a stream.
async fn stop_requested(stopping: &mut Option<Stopping>) {
    match stopping {
        Some(stopping) => stopping.requested().await,
        None => std::future::pending().await,
    }
}

struct Frames {
    sender: mpsc::Sender<Result<Event, Infallible>>,
    last_id: u64,
}

impl Frames {
    // False when the stream cannot go on: the client went away, did not read in time, or the data
    // did not serialise.
    async fn send(&mut self, name: OwnerDashboardEventName, data: &impl Serialize) -> bool {
        self.last_id += 1;
        let event = Event::default()
            .event(name.name())
            .id(self.last_id.to_string())
            .json_data(data);
        let event = match event {
            Ok(event) => event,
            Err(error) => {
                tracing::error!(%error, "an owner dashboard event does not serialise");
                return false;
            }
        };
        match self.sender.send_timeout(Ok(event), CLIENT_WAIT).await {
            Ok(()) => true,
            Err(SendTimeoutError::Closed(_)) => false,
            Err(SendTimeoutError::Timeout(_)) => {
                tracing::info!("an owner dashboard client did not read, its stream ends");
                false
            }
        }
    }
}
