mod billing;
mod deletion;
mod photos;
mod purge;
mod push;

pub use billing::sync_invoices;

use std::{future::Future, pin::Pin, sync::Arc, time::Duration};

use sea_orm::DbErr;
use tokio::{
    sync::watch,
    task::{AbortHandle, JoinError, JoinHandle},
    time::{Instant, MissedTickBehavior},
};

use crate::{
    billing::PlanPrices,
    db::Database,
    photos::{PhotoStorage, PhotoStorageError},
    push::FcmClient,
};

pub type JobFuture = Pin<Box<dyn Future<Output = Result<i64, JobError>> + Send>>;

#[derive(Debug, thiserror::Error)]
pub enum JobError {
    #[error("database error: {0}")]
    Database(#[from] DbErr),
    #[error("cannot lock the job: {0}")]
    Lock(sqlx::Error),
    #[error("the job panicked or was cancelled: {0}")]
    Task(#[from] JoinError),
    #[error("photo storage error: {0}")]
    Photo(#[from] PhotoStorageError),
    #[error("decoding a photo took too long")]
    DecodeTimeout,
}

/// A sweep that runs every `interval`. It gets the database and returns how many rows it changed.
pub struct Job {
    name: &'static str,
    interval: Duration,
    run: Arc<dyn Fn(Database) -> JobFuture + Send + Sync>,
}

impl Job {
    pub fn new(
        name: &'static str,
        interval: Duration,
        run: impl Fn(Database) -> JobFuture + Send + Sync + 'static,
    ) -> Self {
        Self {
            name,
            interval,
            run: Arc::new(run),
        }
    }
}

pub enum JobOutcome {
    Done {
        rows: i64,
    },
    /// Another process holds the lock of the job.
    Skipped,
    Failed(JobError),
}

pub struct JobReport {
    pub name: &'static str,
    pub outcome: JobOutcome,
}

struct Scheduled {
    job: Job,
    next_due: Instant,
}

fn due_now(jobs: Vec<Job>) -> Vec<Scheduled> {
    let now = Instant::now();
    jobs.into_iter()
        .map(|job| Scheduled { job, next_due: now })
        .collect()
}

pub struct Runner {
    database: Database,
    jobs: Vec<Scheduled>,
}

impl Runner {
    /// Every job is due at once.
    pub fn new(database: Database, jobs: Vec<Job>) -> Self {
        Self {
            database,
            jobs: due_now(jobs),
        }
    }

    /// The hourly purge of expired credentials, registrations, invitations, enrolment codes, sync
    /// tombstones, the push tokens of ended sign-ins and the alerts a day old, and the entries of
    /// the log of Lumio staff after 3 years.
    pub fn purge(database: Database) -> Self {
        Self::new(database, purge::jobs())
    }

    /// Adds the jobs that make the thumbnails of the item photos and delete the blobs of replaced
    /// and removed ones.
    pub fn with_photos(mut self, storage: PhotoStorage) -> Self {
        self.jobs.extend(due_now(photos::jobs(storage)));
        self
    }

    /// Adds the job that sends the push alerts and the job that raises the alert of a device that
    /// went silent. Without a client nothing is sent, and the silent check still runs. The purge
    /// job drops the tokens of ended sign-ins and the alerts a day old, so the outbox does not fill
    /// with rows nobody sends.
    pub fn with_push(mut self, client: Option<FcmClient>) -> Self {
        self.jobs.extend(due_now(push::jobs(client)));
        self
    }

    /// Adds the job that issues the invoices of the subscriptions, 14 days before a period ends, and
    /// keeps the open ones right when outlets are added or archived. It prices them with `prices`.
    pub fn with_billing(mut self, prices: PlanPrices) -> Self {
        self.jobs.extend(due_now(billing::jobs(prices)));
        self
    }

    /// Adds the daily job that deletes the data of a tenant 12 months after it became read_only,
    /// photo files included. It needs the photo storage, because the files of a tenant go before
    /// its rows.
    pub fn with_tenant_deletion(mut self, storage: PhotoStorage) -> Self {
        self.jobs.extend(due_now(deletion::jobs(storage)));
        self
    }

    /// Runs the jobs that are due, one after the other. A failed run is reported and the job runs
    /// again at its next interval.
    pub async fn run_once(&mut self) -> Vec<JobReport> {
        let mut reports = Vec::new();
        for scheduled in &mut self.jobs {
            let started = Instant::now();
            if scheduled.next_due > started {
                continue;
            }
            // One interval after the run was due, not after its start. The jobs before it delay the
            // start, and counted from there the next run would miss its tick.
            scheduled.next_due = (scheduled.next_due + scheduled.job.interval).max(started);
            reports.push(run(&self.database, &scheduled.job, started).await);
        }
        reports
    }

    /// Checks for due jobs every `tick`, so a job starts up to one tick after its interval. A stop
    /// signal, or a dropped sender, ends the task at once and drops a run in flight.
    pub fn spawn(mut self, tick: Duration, mut stop: watch::Receiver<()>) -> JoinHandle<()> {
        tokio::spawn(async move {
            let mut ticks = tokio::time::interval(tick);
            // A run that overran its tick must not be followed by a burst of catch-up runs.
            ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    _ = stop.changed() => return,
                    _ = ticks.tick() => {}
                }
                tokio::select! {
                    _ = stop.changed() => return,
                    _ = self.run_once() => {}
                }
            }
        })
    }
}

async fn run(database: &Database, job: &Job, started: Instant) -> JobReport {
    let outcome = match execute(database, job).await {
        Ok(Some(rows)) => {
            tracing::info!(job = job.name, rows, duration = ?started.elapsed(), "job finished");
            JobOutcome::Done { rows }
        }
        Ok(None) => {
            tracing::debug!(job = job.name, "job skipped, another process runs it");
            JobOutcome::Skipped
        }
        Err(error) => {
            tracing::error!(job = job.name, %error, "job failed");
            JobOutcome::Failed(error)
        }
    };
    JobReport {
        name: job.name,
        outcome,
    }
}

// None when the lock is held elsewhere. The lock is kept until the run ends.
async fn execute(database: &Database, job: &Job) -> Result<Option<i64>, JobError> {
    let Some(_lock) = database
        .try_lock_job(job.name)
        .await
        .map_err(JobError::Lock)?
    else {
        return Ok(None);
    };
    // A task of its own, so a panic in the job ends this run and not the runner.
    let task = tokio::spawn((job.run)(database.clone()));
    let _abort_on_drop = AbortOnDrop(task.abort_handle());
    task.await?.map(Some)
}

// A spawned task outlives the future that awaits it. The runner drops a run in flight on shutdown,
// and the job must stop with it.
struct AbortOnDrop(AbortHandle);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}
