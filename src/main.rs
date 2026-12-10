use std::{io, num::NonZeroU32, process::ExitCode, time::Duration};

use lumio_api::{
    Config,
    db::{self, Database},
};
use tokio::{
    net::TcpListener,
    signal::unix::{SignalKind, signal},
    sync::oneshot,
};
use tracing_subscriber::{EnvFilter, filter::LevelFilter};

// The 1 GiB VM cannot afford tokio's default of 512 blocking threads with 2 MiB stacks.
// 4 still fits the 2 to 4 concurrent password hashes planned for the blocking pool.
const MAX_BLOCKING_THREADS: usize = 4;

// The stack doc's one shared pool of about 6, inside PostgreSQL's max_connections of about 20 on
// the VM.
const DATABASE_MAX_CONNECTIONS: NonZeroU32 = NonZeroU32::new(6).unwrap();

// A stalled client must not hold a restart until the service manager kills the process.
const SHUTDOWN_DRAIN: Duration = Duration::from_secs(10);

fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .json()
        .with_span_list(false)
        .with_env_filter(
            EnvFilter::builder()
                .with_default_directive(LevelFilter::INFO.into())
                .from_env_lossy(),
        )
        .init();

    let config = match Config::from_env() {
        Ok(config) => config,
        Err(error) => {
            tracing::error!(%error, "invalid configuration");
            return ExitCode::FAILURE;
        }
    };

    // Worker count is left to tokio: TOKIO_WORKER_THREADS if set, else one per available CPU.
    let result = tokio::runtime::Builder::new_multi_thread()
        .max_blocking_threads(MAX_BLOCKING_THREADS)
        .enable_all()
        .build()
        .and_then(|runtime| runtime.block_on(serve(config)));
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            tracing::error!(%error, "server failed");
            ExitCode::FAILURE
        }
    }
}

async fn serve(config: Config) -> io::Result<()> {
    let database = Database::new(db::pool(&config.database_url, DATABASE_MAX_CONNECTIONS));
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let listener = TcpListener::bind(config.bind_addr).await?;
    tracing::info!(addr = %listener.local_addr()?, "listening");
    let (stopping_tx, stopping_rx) = oneshot::channel();
    let server = axum::serve(listener, lumio_api::app(database))
        .with_graceful_shutdown(async move {
            tokio::select! {
                _ = terminate.recv() => {}
                _ = interrupt.recv() => {}
            }
            tracing::info!("shutting down, waiting for open requests");
            let _ = stopping_tx.send(());
        })
        .into_future();
    tokio::pin!(server);
    tokio::select! {
        result = &mut server => result,
        Ok(()) = stopping_rx => match tokio::time::timeout(SHUTDOWN_DRAIN, server).await {
            Ok(result) => result,
            Err(_) => {
                tracing::warn!("open requests did not finish in time, closing them");
                Ok(())
            }
        },
    }
}
