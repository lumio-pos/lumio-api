use std::{io, num::NonZeroU32, process::ExitCode, time::Duration};

use lumio_api::{
    AppParts, Config, Console, FCM_ENDPOINT, FcmClient, MailConfig, MailTransport, PhotoStorage,
    RESEND_ENDPOINT, Runner, TURNSTILE_ENDPOINT, Turnstile,
    db::{self, Database, platform::PlatformDatabase},
};
use tokio::{
    net::TcpListener,
    signal::unix::{SignalKind, signal},
    sync::watch,
};
use tracing_subscriber::{EnvFilter, filter::LevelFilter};

// tokio's default of 512 blocking threads with 2 MiB stacks is far more than the VM can run. 4 still
// fits the 2 to 4 concurrent password hashes planned for the blocking pool.
const MAX_BLOCKING_THREADS: usize = 4;

// The stack doc's one shared pool of about 6, inside PostgreSQL's max_connections of about 20 on
// the VM.
const DATABASE_MAX_CONNECTIONS: NonZeroU32 = NonZeroU32::new(6).unwrap();

// Long enough for a normal request, short enough that a stalled client cannot hold a restart.
const SHUTDOWN_DRAIN: Duration = Duration::from_secs(10);

// The emails under way get this long after the drain. The two together stay under
// TimeoutStopSec=15s of deploy/systemd/lumio-api.service, after which systemd kills the process.
const EMAIL_WAIT: Duration = Duration::from_secs(4);

// The hourly jobs start up to this long after their interval.
const JOB_TICK: Duration = Duration::from_secs(60);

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
    let mail = match config.mail {
        MailConfig::Log => MailTransport::log(),
        MailConfig::Resend { api_key, from } => {
            MailTransport::resend(RESEND_ENDPOINT, api_key, from).map_err(io::Error::other)?
        }
    };
    let turnstile = match config.turnstile {
        Some(secret) => Some(Turnstile::new(TURNSTILE_ENDPOINT, secret).map_err(io::Error::other)?),
        None => {
            tracing::warn!("LUMIO_TURNSTILE_SECRET_KEY is not set, so sign-up has no challenge");
            None
        }
    };
    let photos = config
        .photos
        .map(PhotoStorage::new)
        .transpose()
        .map_err(io::Error::other)?;
    let fcm = match config.fcm {
        Some(account) => Some(FcmClient::new(FCM_ENDPOINT, account).map_err(io::Error::other)?),
        None => {
            tracing::warn!("LUMIO_FCM_SERVICE_ACCOUNT_FILE is not set, so push alerts are off");
            None
        }
    };
    // The shops do not need the console, so nothing here stops the API.
    let console = match config.console {
        Ok(Some(console)) => Some(Console {
            origin: console.origin,
            database: PlatformDatabase::new(db::operator_pool(
                &console.operator_database_url,
                "lumio-api-console",
            )),
            key: console.key,
        }),
        Ok(None) => {
            tracing::warn!("LUMIO_CONSOLE_ORIGIN is not set, so the console of Lumio staff is off");
            None
        }
        Err(error) => {
            tracing::error!(%error, "a setting is wrong, so the console of Lumio staff is off");
            None
        }
    };
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let listener = TcpListener::bind(config.bind_addr).await?;
    tracing::info!(addr = %listener.local_addr()?, "listening");
    let (stop_jobs, jobs_stopped) = watch::channel(());
    let mut runner = Runner::purge(database.clone());
    // Without storage there are no files to delete first, and only development runs without it, so
    // no tenant is deleted there.
    if let Some(storage) = photos.clone() {
        runner = runner
            .with_photos(storage.clone())
            .with_tenant_deletion(storage);
    }
    runner = runner.with_push(fcm).with_billing(config.billing.prices);
    let jobs = runner.spawn(JOB_TICK, jobs_stopped);
    // The jobs stop first and drop a run in flight, so none holds a connection while the open
    // requests drain.
    let shutdown = async move {
        tokio::select! {
            _ = terminate.recv() => {}
            _ = interrupt.recv() => {}
        }
        stop_jobs.send_replace(());
        if let Err(error) = jobs.await {
            tracing::error!(%error, "the job runner failed");
        }
    };
    let served = lumio_api::serve(
        listener,
        lumio_api::app(AppParts {
            database,
            web_origin: config.web_origin,
            mail: mail.clone(),
            turnstile,
            pin_iterations: config.pin_iterations,
            min_versions: config.min_versions,
            photos,
            billing: config.billing,
            console,
        }),
        shutdown,
        SHUTDOWN_DRAIN,
    )
    .await;
    mail.wait_for_sends(EMAIL_WAIT).await;
    served
}
