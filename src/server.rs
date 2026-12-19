use std::{future::Future, io, net::SocketAddr, sync::Arc, time::Duration};

use axum::Router;
use tokio::{net::TcpListener, sync::Notify};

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
    // The rate limiter keys clients by the peer address, so every request must carry it.
    let server = axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async move {
        shutdown.await;
        tracing::info!("shutting down, waiting for open requests");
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
