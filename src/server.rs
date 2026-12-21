use std::{future::Future, io, net::SocketAddr, sync::Arc, time::Duration};

use axum::{Extension, Router};
use tokio::{
    net::TcpListener,
    sync::{Notify, watch},
};

/// Tells a request that runs for long when the server starts to shut down. A route that streams
/// takes it as `Option<Extension<Stopping>>`, because only `serve` adds it, and ends its stream
/// when `requested` resolves. Without that a restart would wait the whole drain for every stream
/// that is open.
#[derive(Clone)]
pub(crate) struct Stopping(watch::Receiver<()>);

impl Stopping {
    /// Resolves once the shutdown has started. A server that is gone counts too.
    pub(crate) async fn requested(&mut self) {
        match self.0.changed().await {
            Ok(()) | Err(_) => {}
        }
    }
}

// Stops accepting once `shutdown` resolves, then gives open requests `drain` to finish. After that
// it returns even if requests are still open: their connections run on spawned tasks and end when
// the caller drops the runtime, as `main` does. So a stalled client cannot hold a restart until
// the service manager kills the process.
pub async fn serve(
    listener: TcpListener,
    app: Router,
    shutdown: impl Future<Output = ()> + Send + 'static,
    drain: Duration,
) -> io::Result<()> {
    // notify_one keeps a permit when nobody waits yet, so the drain timer cannot miss it.
    let stopping = Arc::new(Notify::new());
    let notify = Arc::clone(&stopping);
    let (stop, stopped) = watch::channel(());
    // The rate limiter keys clients by the peer address, so every request must carry it.
    let server = axum::serve(
        listener,
        app.layer(Extension(Stopping(stopped)))
            .into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async move {
        shutdown.await;
        tracing::info!("shutting down, waiting for open requests");
        stop.send_replace(());
        notify.notify_one();
    })
    .into_future();
    tokio::pin!(server);
    tokio::select! {
        result = &mut server => result,
        () = stopping.notified() => match tokio::time::timeout(drain, server).await {
            Ok(result) => result,
            Err(_) => {
                tracing::warn!("open requests did not finish in time, they end when the runtime stops");
                Ok(())
            }
        },
    }
}
