use std::{
    future::Future,
    sync::Arc,
    time::{Duration, Instant},
};

use axum::{Router, routing::get};
use tokio::{
    io::AsyncWriteExt,
    net::{TcpListener, TcpStream},
    sync::{Notify, oneshot},
    task::JoinHandle,
};

const DRAIN: Duration = Duration::from_millis(500);

async fn start(
    app: Router,
) -> (
    std::net::SocketAddr,
    oneshot::Sender<()>,
    JoinHandle<std::io::Result<()>>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (stop, stopped) = oneshot::channel::<()>();
    let shutdown = async {
        stopped.await.ok();
    };
    let server = tokio::spawn(lumio_api::serve(listener, app, shutdown, DRAIN));
    (addr, stop, server)
}

async fn time_until_stopped(
    server: impl Future<Output = Result<std::io::Result<()>, tokio::task::JoinError>>,
) -> Duration {
    let started = Instant::now();
    tokio::time::timeout(DRAIN * 4, server)
        .await
        .expect("the server did not stop")
        .unwrap()
        .unwrap();
    started.elapsed()
}

#[tokio::test]
async fn an_idle_server_stops_as_soon_as_shutdown_starts() {
    let (_, stop, server) = start(Router::new()).await;
    stop.send(()).unwrap();
    let elapsed = time_until_stopped(server).await;
    assert!(elapsed < DRAIN, "{elapsed:?}");
}

#[tokio::test]
#[expect(
    clippy::disallowed_methods,
    reason = "a test route that never answers, kept out of the documented API"
)]
async fn a_stalled_request_holds_shutdown_for_the_drain_time_only() {
    let handler_started = Arc::new(Notify::new());
    let notify = Arc::clone(&handler_started);
    let app = Router::new().route(
        "/stall",
        get(move || async move {
            notify.notify_one();
            std::future::pending::<()>().await;
        }),
    );
    let (addr, stop, server) = start(app).await;
    let mut client = TcpStream::connect(addr).await.unwrap();
    client
        .write_all(b"GET /stall HTTP/1.1\r\nHost: lumio\r\n\r\n")
        .await
        .unwrap();
    handler_started.notified().await;

    stop.send(()).unwrap();
    let elapsed = time_until_stopped(server).await;
    assert!(elapsed >= DRAIN, "{elapsed:?}");
}
