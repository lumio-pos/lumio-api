use std::{
    future::Future,
    io::{ErrorKind, Read, Write},
    net::SocketAddr,
    sync::Arc,
    time::{Duration, Instant},
};

use axum::{Router, routing::get};
use tokio::{
    net::TcpListener,
    sync::{Notify, oneshot},
    task::JoinHandle,
};

const DRAIN: Duration = Duration::from_millis(500);

async fn start(
    app: Router,
) -> (
    SocketAddr,
    oneshot::Sender<()>,
    JoinHandle<std::io::Result<()>>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (stop, stopped) = oneshot::channel::<()>();
    // A dropped sender also starts the shutdown.
    let shutdown = async { stopped.await.unwrap_or(()) };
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

// serve returns after the drain while the stalled request is still open. Its connection runs on
// a spawned task, so it ends only when the runtime is dropped.
#[test]
#[expect(
    clippy::disallowed_methods,
    reason = "a test route that never answers, kept out of the documented API"
)]
fn a_stalled_request_holds_shutdown_for_the_drain_time_only() {
    // Multi-thread, so the server keeps running while this thread blocks on the client socket.
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .unwrap();
    let handler_started = Arc::new(Notify::new());
    let notify = Arc::clone(&handler_started);
    let app = Router::new().route(
        "/stall",
        get(move || async move {
            notify.notify_one();
            std::future::pending::<()>().await;
        }),
    );
    let (addr, stop, server) = runtime.block_on(start(app));
    let mut client = std::net::TcpStream::connect(addr).unwrap();
    client
        .write_all(b"GET /stall HTTP/1.1\r\nHost: lumio\r\n\r\n")
        .unwrap();

    let elapsed = runtime.block_on(async {
        tokio::time::timeout(DRAIN * 4, handler_started.notified())
            .await
            .expect("the request never reached the handler");
        stop.send(()).unwrap();
        time_until_stopped(server).await
    });
    assert!(elapsed >= DRAIN, "{elapsed:?}");

    let mut byte = [0; 1];
    client
        .set_read_timeout(Some(Duration::from_millis(100)))
        .unwrap();
    let error = client.read(&mut byte).unwrap_err();
    assert!(
        matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut),
        "the connection should still be open: {error:?}"
    );

    drop(runtime);
    client.set_read_timeout(Some(DRAIN * 4)).unwrap();
    match client.read(&mut byte) {
        Ok(0) => {}
        Err(error) if error.kind() == ErrorKind::ConnectionReset => {}
        other => panic!("the connection should be closed: {other:?}"),
    }
}
