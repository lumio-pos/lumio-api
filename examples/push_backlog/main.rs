// Load test of `pushOperations` (LUM-61): several tills come back after 7 days offline and push
// their sales through the real routes of a release build of the API, which is held to two CPUs and
// the PostgreSQL container to the memory the 4 GB VM leaves it. It reports how long the backlog
// takes to drain, how long a read and a stock receipt of the owner wait meanwhile, what the largest
// sale and the largest batch the contract allows do to the other callers, and the peak memory of
// the API, checks every row against what the tills sent, and exits 1 when a pass line or a check
// fails. The command is in README.md, "Load test", and it says when to run it again.

mod client;
mod sales;
mod stack;

use std::{
    collections::BTreeMap,
    path::PathBuf,
    process::ExitCode,
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use serde_json::json;
use sqlx::PgConnection;
use tokio::{
    signal::unix::{SignalKind, signal},
    sync::watch,
    task::JoinSet,
};

use client::{Device, Expect, KEYS, Samples, Stats, Web};
use sales::{Backlog, Deduction, Layout, Menu, Setup, Till};
use stack::{Api, Postgres};

const DEFAULT_DEVICES: usize = 5;
const DEFAULT_SALES: usize = 3_500;
// The enrolment of devices is limited to 20 an hour for one address. A run enrols the devices, one
// device that drains alone, and four more: two that send the largest sale at once, one that sends
// the largest batch, and a till that pushes meanwhile.
const MAX_DEVICES: usize = 15;
const MAX_SALES: usize = 10_000;
const USAGE: &str = "usage: push_backlog [--devices 1..=15] [--sales 1..=10000]";

const EMAIL: &str = "owner@load-test.example";
const PASSWORD: &str = "kopi-tubruk-pagi";
// The code of the sign-up. The log transport of a development run never prints the real one.
const CODE: &str = "424242";

// The pass lines of LUM-61.
const SOLO_LIMIT: Duration = Duration::from_secs(5 * 60);
const FLEET_LIMIT: Duration = Duration::from_secs(15 * 60);
const READ_P95_LIMIT: Duration = Duration::from_millis(500);
const API_PEAK_LIMIT_KIB: u64 = 200 * 1024;
// A call that waits for the stock lock longer than this is cut off by the database (`src/db.rs`).
const STATEMENT_TIMEOUT: Duration = Duration::from_secs(5);
// The constants of `src/api/sync/budget.rs` that the report prints.
const BUDGET_CONSTANTS: [&str; 7] = [
    "const MAX_OPERATIONS",
    "const MAX_BATCH_MOVEMENTS",
    "const BODY_LIMIT",
    "const INGEST_CONCURRENCY",
    "const INGEST_WAIT",
    "const WAIT_ROOM_BYTES",
    "const RETRY_AFTER",
];
// The pushes that parse a body at once (`INGEST_CONCURRENCY`), so the largest sale is sent as
// many times at once, which is the most memory the route holds.
const SIMULTANEOUS_SALES: u64 = 2;
// The owner receipts of the fleet phase number from here, after those of the worst batch phase.
const FLEET_RECEIPTS_FROM: u64 = 100_000;

#[derive(Debug, thiserror::Error)]
enum LoadError {
    #[error("{0}")]
    Setup(String),
    #[error("{what} answered {status}: {body}")]
    Reply {
        what: String,
        status: u16,
        body: String,
    },
    #[error("request: {0}")]
    Http(#[from] reqwest::Error),
    #[error("database: {0}")]
    Database(#[from] sqlx::Error),
    #[error("migration: {0}")]
    Migrate(#[from] sqlx::migrate::MigrateError),
    #[error("container: {0}")]
    Container(#[from] testcontainers::TestcontainersError),
    #[error("{0}")]
    Io(#[from] std::io::Error),
    #[error("json: {0}")]
    Json(#[from] serde_json::Error),
    #[error("task: {0}")]
    Task(#[from] tokio::task::JoinError),
    #[error("interrupted by {0}")]
    Interrupted(&'static str),
}

struct Args {
    devices: usize,
    sales: usize,
}

impl Args {
    fn parse(mut args: impl Iterator<Item = String>) -> Result<Self, String> {
        let mut parsed = Self {
            devices: DEFAULT_DEVICES,
            sales: DEFAULT_SALES,
        };
        while let Some(name) = args.next() {
            let (slot, most) = match name.as_str() {
                "--devices" => (&mut parsed.devices, MAX_DEVICES),
                "--sales" => (&mut parsed.sales, MAX_SALES),
                _ => return Err(format!("unknown argument {name}")),
            };
            let value = args.next().ok_or(format!("{name} needs a number"))?;
            *slot = value
                .parse()
                .ok()
                .filter(|number| (1..=most).contains(number))
                .ok_or(format!("{name} takes a number from 1 to {most}"))?;
        }
        Ok(parsed)
    }
}

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() -> ExitCode {
    let args = match Args::parse(std::env::args().skip(1)) {
        Ok(args) => args,
        Err(message) => {
            eprintln!("{message}\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    match run(&args).await {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(1),
        Err(error) => {
            eprintln!("push_backlog: {error}");
            ExitCode::from(2)
        }
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis() as i64)
}

// `target/<profile>/lumio-api`, next to the `examples` folder that holds this program.
fn api_binary() -> Result<PathBuf, LoadError> {
    let binary = std::env::current_exe()?
        .parent()
        .and_then(|examples| examples.parent())
        .map(|profile| profile.join("lumio-api"))
        .filter(|binary| binary.is_file());
    binary.ok_or_else(|| {
        LoadError::Setup(
            "the API binary is missing: run `cargo build --release --locked --bin lumio-api --example push_backlog`"
                .to_owned(),
        )
    })
}

// What a run found, before any pass line is applied.
struct Outcome {
    started_ms: i64,
    worst_sales: Vec<Stats>,
    worst_sale_movements: u64,
    batch: BatchPhase,
    solo: Stats,
    fleet: Vec<Stats>,
    fleet_elapsed: Duration,
    resend: Stats,
    reads: Samples,
    receipts: Samples,
    api_peak_after_setup_kib: u64,
    api_peak_after_worst_sale_kib: u64,
    api_peak_kib: u64,
    postgres: Option<stack::MemoryUse>,
    api_error_lines: usize,
    mismatches: Vec<String>,
}

// The worst batch, with what pushed and what the owner did while it held the outlet.
struct BatchPhase {
    batch: Stats,
    batch_sales: usize,
    batch_movements: u64,
    movements_written: i64,
    bystander: Stats,
    receipts: Samples,
    api_peak_kib: u64,
}

// The run ends on Ctrl-C or SIGTERM too: the run is dropped, which kills the API, and the
// container is removed on the way out.
async fn interrupted() -> Result<&'static str, LoadError> {
    let mut terminate = signal(SignalKind::terminate())?;
    tokio::select! {
        result = tokio::signal::ctrl_c() => result.map(|()| "Ctrl-C").map_err(LoadError::from),
        _ = terminate.recv() => Ok("SIGTERM"),
    }
}

async fn run(args: &Args) -> Result<bool, LoadError> {
    let binary = api_binary()?;
    lumio_api::install_crypto_provider();
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(120))
        .build()?;
    let postgres = Postgres::start().await?;
    let outcome = tokio::select! {
        outcome = measure(args, &http, &postgres, &binary) => outcome,
        signal = interrupted() => signal.and_then(|name| Err(LoadError::Interrupted(name))),
    };
    // The container goes whatever the run did. The run's own error comes first, and a failed
    // removal comes after the report, which a good run is not to lose.
    let removed = postgres.remove().await;
    let pass = report(args, &outcome?);
    removed?;
    Ok(pass)
}

// The owner and the web back office around one API.
struct Context {
    http: reqwest::Client,
    base: String,
    web: Web,
}

// A till with the log it brings back.
type TillLog = (Device, Backlog);

struct Tills {
    solo: TillLog,
    fleet: Vec<TillLog>,
    worst_sales: Vec<TillLog>,
    worst_batch: TillLog,
    bystander: TillLog,
}

// The owner signs up through the routes, and only the code is set by hand, in the table. Returns
// the owner in the back office, the staff profile of the tills and the menu the tills sell.
async fn setup_owner(
    http: &reqwest::Client,
    base: &str,
    superuser: &mut PgConnection,
    setup: &Setup,
) -> Result<(Web, String, Menu), LoadError> {
    client::open_post(
        http,
        base,
        "sign up",
        "/api/auth/sign-up/email",
        &json!({"email": EMAIL}),
    )
    .await?;
    sqlx::query(
        "update pending_registration set code_hash = identity_code_hash(email, $1)
         where email = $2",
    )
    .bind(CODE)
    .bind(EMAIL)
    .execute(&mut *superuser)
    .await?;
    let confirm = json!({
        "email": EMAIL, "code": CODE, "password": PASSWORD, "businessName": "Load test",
    });
    client::open_post(
        http,
        base,
        "confirm sign up",
        "/api/auth/verify-email",
        &confirm,
    )
    .await?;
    let web = Web::sign_in(http, base, EMAIL, PASSWORD).await?;
    client::create_outlet(&web).await?;
    let cash_tender: String = sqlx::query_scalar("select id::text from tender where kind = 'cash'")
        .fetch_one(&mut *superuser)
        .await?;
    let staff: String =
        sqlx::query_scalar("select id::text from staff order by created_at limit 1")
            .fetch_one(&mut *superuser)
            .await?;
    let menu = client::build_catalogue(&web, setup, cash_tender).await?;
    Ok((web, staff, menu))
}

// Till 1 drains alone, tills 2 to n + 1 drain together, and four more send the largest sale twice
// at once, the largest batch, and a short log while the batch runs.
async fn enrol_tills(
    web: &Web,
    args: &Args,
    staff: &str,
    menu: &Arc<Menu>,
    t0_ms: i64,
) -> Result<Tills, LoadError> {
    let layout = Arc::new(Layout::new(args.sales, t0_ms));
    let short = Arc::new(Layout::new(sales::BYSTANDER_SALES, t0_ms));
    let first_extra = args.devices as u64 + 2;
    let till_of = |device: &Device| Till {
        number: device.number,
        letter: device.letter,
        epoch: device.epoch.clone(),
        staff: staff.to_owned(),
    };
    let enrol = |number: u64| Device::enrol(web, number, &KEYS[number as usize % KEYS.len()]);
    let generated = |device: Device, layout: &Arc<Layout>| {
        let backlog = Backlog::new(Arc::clone(layout), Arc::clone(menu), till_of(&device));
        (device, backlog)
    };
    let solo = generated(enrol(1).await?, &layout);
    let mut fleet = Vec::new();
    for number in 2..first_extra {
        fleet.push(generated(enrol(number).await?, &layout));
    }
    let mut worst_sales = Vec::new();
    for number in first_extra..first_extra + SIMULTANEOUS_SALES {
        let device = enrol(number).await?;
        let backlog = sales::worst_sale(menu, &till_of(&device), t0_ms);
        worst_sales.push((device, backlog));
    }
    let number = first_extra + SIMULTANEOUS_SALES;
    let device = enrol(number).await?;
    let backlog = sales::worst_batch(menu, &till_of(&device), t0_ms);
    let worst_batch = (device, backlog);
    let bystander = generated(enrol(number + 1).await?, &short);
    Ok(Tills {
        solo,
        fleet,
        worst_sales,
        worst_batch,
        bystander,
    })
}

// What the rows must hold once some logs are applied.
#[derive(Default, Clone)]
struct Wanted {
    sales: i64,
    operations: i64,
    shifts: i64,
    cash: i64,
    deduction: Deduction,
}

impl Wanted {
    fn of(backlog: &Backlog) -> Self {
        let expected = backlog.expected();
        Self {
            sales: backlog.sales() as i64,
            operations: backlog.total_ops() as i64,
            shifts: backlog.shifts() as i64,
            cash: expected.cash,
            deduction: expected.deduction,
        }
    }

    fn add(&mut self, other: &Wanted) {
        self.sales += other.sales;
        self.operations += other.operations;
        self.shifts += other.shifts;
        self.cash += other.cash;
        self.deduction.add(&other.deduction);
    }
}

// What each part of the run leaves behind. The logs that drain in the main phases are applied
// whatever happens, and the others only when their own run had no failure.
struct Planned {
    drained: Wanted,
    worst_sales: Wanted,
    worst_sale_movements: u64,
    worst_batch: Wanted,
    bystander: Wanted,
}

impl Planned {
    fn of(tills: &Tills) -> Self {
        let mut drained = Wanted::default();
        for (_, backlog) in std::iter::once(&tills.solo).chain(&tills.fleet) {
            drained.add(&Wanted::of(backlog));
        }
        let mut worst_sales = Wanted::default();
        for (_, backlog) in &tills.worst_sales {
            worst_sales.add(&Wanted::of(backlog));
        }
        Self {
            drained,
            worst_sale_movements: worst_sales.deduction.movements / tills.worst_sales.len() as u64,
            worst_sales,
            worst_batch: Wanted::of(&tills.worst_batch.1),
            bystander: Wanted::of(&tills.bystander.1),
        }
    }

    // The stock covers every log, applied or not.
    fn all(&self) -> Wanted {
        let mut all = self.drained.clone();
        for part in [&self.worst_sales, &self.worst_batch, &self.bystander] {
            all.add(part);
        }
        all
    }
}

async fn measure(
    args: &Args,
    http: &reqwest::Client,
    postgres: &Postgres,
    binary: &std::path::Path,
) -> Result<Outcome, LoadError> {
    let started_ms = now_ms();
    postgres.prepare().await?;
    let mut api = Api::start(
        binary,
        &binary.with_file_name("push_backlog-api.log"),
        &postgres.app_url(),
    )?;
    api.wait_ready(http).await?;
    let mut superuser = postgres.superuser(stack::DATABASE).await?;
    let catalogue = sales::setup();
    let (web, staff, menu) = setup_owner(http, &api.base(), &mut superuser, &catalogue).await?;
    let ctx = Context {
        http: http.clone(),
        base: api.base(),
        web,
    };
    let t0_ms = now_ms();
    let tills = enrol_tills(&ctx.web, args, &staff, &Arc::new(menu), t0_ms).await?;

    let planned = Planned::of(&tills);
    let solo_log = tills.solo.1.clone();
    let Tills {
        solo,
        fleet,
        worst_sales,
        worst_batch,
        bystander,
    } = tills;
    let received = client::receive_stock(&ctx.web, &catalogue, &planned.all().deduction).await?;
    let api_peak_after_setup_kib = api.peak_memory_kib()?;

    println!("setup done, largest single sale from {SIMULTANEOUS_SALES} tills at once");
    let mut drains = JoinSet::new();
    for till in worst_sales {
        drains.spawn(ctx.spawn_drain(till));
    }
    let mut worst_sale_stats = Vec::new();
    while let Some(done) = drains.join_next().await {
        worst_sale_stats.push(done?.1);
    }
    let api_peak_after_worst_sale_kib = api.peak_memory_kib()?;

    println!("largest batch, with another till and the owner on the same outlet");
    let batch = ctx
        .worst_batch(worst_batch, bystander, &mut superuser, &api)
        .await?;

    println!("solo drain");
    let (solo_device, solo_stats) = ctx.drain(solo).await;

    println!("fleet drain of {} tills", fleet.len());
    let (stop, stopped) = watch::channel(false);
    let reader = tokio::spawn(client::read_shifts(ctx.web.clone(), stopped.clone()));
    let receipts = tokio::spawn(client::receive_sugar(
        ctx.web.clone(),
        stopped,
        FLEET_RECEIPTS_FROM,
    ));
    let fleet_started = Instant::now();
    let mut drains = JoinSet::new();
    for till in fleet {
        drains.spawn(ctx.spawn_drain(till));
    }
    let mut fleet_stats = Vec::new();
    while let Some(done) = drains.join_next().await {
        fleet_stats.push(done?.1);
    }
    let fleet_elapsed = fleet_started.elapsed();
    stop.send_replace(true);
    let (reads, receipts) = (reader.await?, receipts.await?);

    let mut wanted = planned.drained.clone();
    let sales_applied = worst_sale_stats
        .iter()
        .all(|stats| stats.failures.is_empty());
    for (applied, part) in [
        (sales_applied, &planned.worst_sales),
        (batch.batch.failures.is_empty(), &planned.worst_batch),
        (batch.bystander.failures.is_empty(), &planned.bystander),
    ] {
        if applied {
            wanted.add(part);
        }
    }
    let sugar_receipts = receipts.accepted + batch.receipts.accepted;
    let first = snapshot(&mut superuser).await?;
    let mut mismatches = Vec::new();
    first.compare(
        "after the drain",
        &expected_snapshot(&wanted, &received, sugar_receipts)?,
        &mut mismatches,
    );

    // A till that comes back after a long gap holds an expired access token, so the run expires
    // the token of till 1 and its resend goes through the refresh, as a till does.
    sqlx::query(
        "update credential set expires_at = now(), idle_expires_at = now()
         where kind = 'device_access' and device_id = $1::uuid",
    )
    .bind(solo_device.id())
    .execute(&mut superuser)
    .await?;
    println!("resend of the log of till 1");
    let (_, resend) = client::drain(
        ctx.http.clone(),
        ctx.base.clone(),
        solo_device,
        solo_log,
        Expect::Duplicate,
    )
    .await;
    let second = snapshot(&mut superuser).await?;
    second.compare("after the resend", &first, &mut mismatches);
    if resend.refreshes != 1 {
        mismatches.push(format!(
            "till 1 refreshed its expired token {} times, expected once",
            resend.refreshes
        ));
    }

    let api_peak_kib = api.peak_memory_kib()?;
    let postgres_memory = postgres.memory_use().await;
    let api_error_lines = api.error_lines()?;
    Ok(Outcome {
        started_ms,
        worst_sales: worst_sale_stats,
        worst_sale_movements: planned.worst_sale_movements,
        batch,
        solo: solo_stats,
        fleet: fleet_stats,
        fleet_elapsed,
        resend,
        reads,
        receipts,
        api_peak_after_setup_kib,
        api_peak_after_worst_sale_kib,
        api_peak_kib,
        postgres: postgres_memory,
        api_error_lines,
        mismatches,
    })
}

impl Context {
    // The drain of a log, as a future that owns what it needs.
    fn spawn_drain(&self, till: TillLog) -> impl Future<Output = (Device, Stats)> + use<> {
        let (device, backlog) = till;
        client::drain(
            self.http.clone(),
            self.base.clone(),
            device,
            backlog,
            Expect::Applied,
        )
    }

    async fn drain(&self, till: TillLog) -> (Device, Stats) {
        self.spawn_drain(till).await
    }

    // The largest batch is pushed. A second later another till pushes and the owner starts to
    // receive stock, both on the same outlet, so they meet the lock that the batch holds.
    async fn worst_batch(
        &self,
        worst: TillLog,
        bystander: TillLog,
        superuser: &mut PgConnection,
        api: &Api,
    ) -> Result<BatchPhase, LoadError> {
        let (number, batch_sales) = (worst.0.number, worst.1.sales());
        let batch_movements = worst.1.expected().deduction.movements;
        let batch = tokio::spawn(self.spawn_drain(worst));
        tokio::time::sleep(Duration::from_secs(1)).await;
        let (stop, stopped) = watch::channel(false);
        let receipts = tokio::spawn(client::receive_sugar(self.web.clone(), stopped, 0));
        let (_, bystander) = self.drain(bystander).await;
        let (_, batch) = batch.await?;
        stop.send_replace(true);
        let receipts = receipts.await?;
        let movements_written: i64 = sqlx::query_scalar(
            "select count(*) from stock_movement
             where type = 'sale' and sale_id::text like $1",
        )
        .bind(format!("{}%", sales::sale_id_prefix(number)))
        .fetch_one(&mut *superuser)
        .await?;
        Ok(BatchPhase {
            batch,
            batch_sales,
            batch_movements,
            movements_written,
            bystander,
            receipts,
            api_peak_kib: api.peak_memory_kib()?,
        })
    }
}

// The rows of the run, counted as the superuser, who is not held by row-level security.
#[derive(sqlx::FromRow, PartialEq)]
struct Counts {
    sales: i64,
    flagged: i64,
    operations: i64,
    quarantined: i64,
    shifts: i64,
    closed: i64,
    cash_sales: i64,
    movements: i64,
}

impl Counts {
    fn named(&self) -> [(&'static str, i64); 8] {
        [
            ("sales", self.sales),
            ("sales with a flag", self.flagged),
            ("sync operations", self.operations),
            ("quarantined operations", self.quarantined),
            ("shifts", self.shifts),
            ("closed shifts", self.closed),
            ("cash of the shifts", self.cash_sales),
            ("sale movements", self.movements),
        ]
    }
}

struct Snapshot {
    counts: Counts,
    levels: BTreeMap<String, i64>,
}

async fn snapshot(connection: &mut PgConnection) -> Result<Snapshot, LoadError> {
    let counts = sqlx::query_as::<_, Counts>(
        "select (select count(*) from sale) as sales,
                (select count(*) from sale where cardinality(flags) > 0) as flagged,
                (select count(*) from sync_operation) as operations,
                (select count(*) from sync_quarantine) as quarantined,
                (select count(*) from shift) as shifts,
                (select count(*) from shift where status = 'closed') as closed,
                (select coalesce(sum(cash_sales), 0)::bigint from shift) as cash_sales,
                (select count(*) from stock_movement where type = 'sale') as movements",
    )
    .fetch_one(&mut *connection)
    .await?;
    let levels: Vec<(String, i64)> =
        sqlx::query_as("select item_id::text, on_hand_milli from stock_level")
            .fetch_all(&mut *connection)
            .await?;
    Ok(Snapshot {
        counts,
        levels: levels.into_iter().collect(),
    })
}

// The rows and levels that the applied logs and the owner's receipts must leave. Each receipt of
// sugar adds one gram.
fn expected_snapshot(
    wanted: &Wanted,
    received: &BTreeMap<u64, i128>,
    sugar_receipts: u64,
) -> Result<Snapshot, LoadError> {
    let levels = received
        .iter()
        .map(|(item, milli)| {
            let sold = wanted.deduction.milli.get(item).copied().unwrap_or(0);
            let gram = if *item == sales::SUGAR {
                1000 * i128::from(sugar_receipts)
            } else {
                0
            };
            let level = i64::try_from(milli - sold + gram).map_err(|_| {
                LoadError::Setup(format!("the expected level of item {item} is out of range"))
            })?;
            Ok((sales::catalogue_id(*item), level))
        })
        .collect::<Result<_, LoadError>>()?;
    Ok(Snapshot {
        counts: Counts {
            sales: wanted.sales,
            flagged: 0,
            operations: wanted.operations,
            quarantined: 0,
            shifts: wanted.shifts,
            closed: wanted.shifts,
            cash_sales: wanted.cash,
            movements: wanted.deduction.movements as i64,
        },
        levels,
    })
}

impl Snapshot {
    fn compare(&self, when: &str, wanted: &Snapshot, mismatches: &mut Vec<String>) {
        for ((name, found), (_, expected)) in
            self.counts.named().into_iter().zip(wanted.counts.named())
        {
            if found != expected {
                mismatches.push(format!("{when}: {name} are {found}, expected {expected}"));
            }
        }
        let different: Vec<String> = wanted
            .levels
            .iter()
            .filter(|(item, expected)| self.levels.get(*item) != Some(expected))
            .map(|(item, expected)| {
                format!("{item} is {:?}, expected {expected}", self.levels.get(item))
            })
            .collect();
        if !different.is_empty() {
            mismatches.push(format!(
                "{when}: {} levels differ, first {}",
                different.len(),
                different[0]
            ));
        }
        if self.levels.len() != wanted.levels.len() {
            mismatches.push(format!(
                "{when}: {} levels, expected {}",
                self.levels.len(),
                wanted.levels.len()
            ));
        }
    }
}

// The value at the percent, by nearest rank.
fn percentile(sorted: &[Duration], percent: usize) -> Option<Duration> {
    let rank = (percent * sorted.len()).div_ceil(100).max(1);
    sorted.get(rank - 1).copied()
}

fn millis(duration: Duration) -> String {
    format!("{:.0} ms", duration.as_secs_f64() * 1000.0)
}

fn seconds(duration: Duration) -> String {
    format!("{:.1} s", duration.as_secs_f64())
}

fn summary(latencies: &[Duration]) -> String {
    let mut sorted = latencies.to_vec();
    sorted.sort();
    match (
        percentile(&sorted, 50),
        percentile(&sorted, 95),
        sorted.last(),
    ) {
        (Some(p50), Some(p95), Some(max)) => format!(
            "{} samples, p50 {}, p95 {}, max {}",
            sorted.len(),
            millis(p50),
            millis(p95),
            millis(*max)
        ),
        _ => "no samples".to_owned(),
    }
}

fn mib(kib: u64) -> String {
    format!("{:.1} MiB", kib as f64 / 1024.0)
}

fn body_kib(bytes: usize) -> String {
    format!("{:.0} KiB", bytes as f64 / 1024.0)
}

fn cpu_model() -> String {
    std::fs::read_to_string("/proc/cpuinfo")
        .ok()
        .and_then(|info| {
            info.lines()
                .find_map(|line| line.strip_prefix("model name"))
                .and_then(|rest| rest.split_once(':'))
                .map(|(_, model)| model.trim().to_owned())
        })
        .unwrap_or_else(|| "unknown CPU".to_owned())
}

// The constants of the push budget, as their source lines say them.
fn budget_lines() -> Vec<&'static str> {
    include_str!("../../src/api/sync/budget.rs")
        .lines()
        .filter(|line| BUDGET_CONSTANTS.iter().any(|name| line.contains(name)))
        .map(str::trim)
        .collect()
}

fn sum_of(stats: &[&Stats], count: impl Fn(&Stats) -> u64) -> u64 {
    stats.iter().map(|stats| count(stats)).sum()
}

// The line about the fleet drain: the tills together, and how the 429 answers fell.
fn fleet_line(outcome: &Outcome) -> String {
    let fleet: Vec<&Stats> = outcome.fleet.iter().collect();
    let mut per_till: Vec<Duration> = fleet.iter().map(|stats| stats.elapsed).collect();
    per_till.sort();
    let requests = sum_of(&fleet, |stats| stats.requests);
    let throttled = sum_of(&fleet, |stats| stats.throttled);
    let largest = fleet
        .iter()
        .map(|stats| stats.largest_body)
        .max()
        .unwrap_or(0);
    let mut batch_times: Vec<Duration> = fleet
        .iter()
        .flat_map(|stats| stats.batch_times.iter().copied())
        .collect();
    batch_times.sort();
    let longest_batch = batch_times.last().copied().unwrap_or_default();
    let batch_mean = u32::try_from(batch_times.len())
        .ok()
        .filter(|count| *count > 0)
        .map(|count| batch_times.iter().sum::<Duration>() / count);
    format!(
        "fleet drain: {}, tills min {} median {} max {}, {requests} requests, {throttled} throttled ({:.1} %), longest wait of one batch {}, batch p50 {} mean {}, largest body {}",
        seconds(outcome.fleet_elapsed),
        per_till.first().map_or("-".to_owned(), |d| seconds(*d)),
        percentile(&per_till, 50).map_or("-".to_owned(), seconds),
        per_till.last().map_or("-".to_owned(), |d| seconds(*d)),
        if requests == 0 {
            0.0
        } else {
            throttled as f64 * 100.0 / requests as f64
        },
        seconds(longest_batch),
        percentile(&batch_times, 50).map_or("-".to_owned(), millis),
        batch_mean.map_or("-".to_owned(), millis),
        body_kib(largest)
    )
}

// The pass lines: a name, whether it holds, and what was found.
fn pass_lines(outcome: &Outcome) -> Vec<(&'static str, bool, String)> {
    let server_errors = sum_of(&every_stats(outcome), |stats| stats.server_errors);
    let failures = failures(outcome).len();
    let mut read_latencies = outcome.reads.latencies.clone();
    read_latencies.sort();
    let read_p95 = percentile(&read_latencies, 95);
    let waited = outcome
        .batch
        .receipts
        .longest
        .max(outcome.batch.bystander.longest_batch());
    vec![
        (
            "solo drain under 5 min",
            outcome.solo.elapsed < SOLO_LIMIT,
            seconds(outcome.solo.elapsed),
        ),
        (
            "fleet drain under 15 min",
            outcome.fleet_elapsed < FLEET_LIMIT,
            seconds(outcome.fleet_elapsed),
        ),
        (
            "owner read p95 under 500 ms",
            read_p95.is_some_and(|p95| p95 < READ_P95_LIMIT),
            read_p95.map_or("no samples".to_owned(), millis),
        ),
        (
            "API peak memory under 200 MiB",
            outcome.api_peak_kib.max(outcome.api_peak_after_setup_kib) < API_PEAK_LIMIT_KIB,
            mib(outcome.api_peak_kib),
        ),
        (
            "no call waits past the statement timeout of 5 s during the worst batch",
            waited < STATEMENT_TIMEOUT,
            seconds(waited),
        ),
        (
            "every operation applied with no flag, and no failed call",
            failures == 0,
            format!("{failures} failures"),
        ),
        (
            "no 5xx answer",
            server_errors == 0,
            format!("{server_errors} answers"),
        ),
        (
            "rows and stock equal what the tills sent",
            outcome.mismatches.is_empty(),
            format!("{} differences", outcome.mismatches.len()),
        ),
        (
            "no ERROR line in the API log",
            outcome.api_error_lines == 0,
            format!("{} lines", outcome.api_error_lines),
        ),
        (
            "the budget constants are found in budget.rs",
            budget_lines().len() == BUDGET_CONSTANTS.len(),
            format!("{} of {}", budget_lines().len(), BUDGET_CONSTANTS.len()),
        ),
    ]
}

// The drain of every till of the run.
fn every_stats(outcome: &Outcome) -> Vec<&Stats> {
    [
        &outcome.batch.batch,
        &outcome.batch.bystander,
        &outcome.solo,
        &outcome.resend,
    ]
    .into_iter()
    .chain(&outcome.worst_sales)
    .chain(&outcome.fleet)
    .collect()
}

// Every failed call and failed operation of the run.
fn failures(outcome: &Outcome) -> Vec<&String> {
    every_stats(outcome)
        .into_iter()
        .flat_map(|stats| &stats.failures)
        .chain(&outcome.batch.receipts.failures)
        .chain(&outcome.reads.failures)
        .chain(&outcome.receipts.failures)
        .collect()
}

// Prints the report and says whether every pass line holds.
fn report(args: &Args, outcome: &Outcome) -> bool {
    println!();
    println!(
        "run: {} tills of {} sales each (till 1 alone, then {} together), started {}",
        args.devices + 1,
        args.sales,
        args.devices,
        sales::instant(outcome.started_ms)
    );
    println!(
        "machine: {}, API and PostgreSQL {} pinned to CPUs {}, PostgreSQL {} limited to {} MiB with shared_buffers 1 GiB, effective_cache_size 2 GiB and fsync on",
        cpu_model(),
        stack::POSTGRES_TAG,
        stack::PINNED_CPUS,
        stack::POSTGRES_TAG,
        stack::POSTGRES_MEMORY_MIB
    );
    for line in budget_lines() {
        println!("budget: {line}");
    }

    let sales = &outcome.worst_sales;
    println!(
        "largest single sale ({} movements: 200 lines of a 100-ingredient recipe, 28 lines with 400 modifier changes), from {} tills at once: {}, body {}, API peak {} after them",
        outcome.worst_sale_movements,
        sales.len(),
        seconds(
            sales
                .iter()
                .map(|stats| stats.elapsed)
                .max()
                .unwrap_or_default()
        ),
        body_kib(
            sales
                .iter()
                .map(|stats| stats.largest_body)
                .max()
                .unwrap_or(0)
        ),
        mib(outcome.api_peak_after_worst_sale_kib)
    );
    let batch = &outcome.batch;
    println!(
        "largest batch ({} sales of 200 recipe lines, {} movements planned, body {}): {} over {} requests, {} cut short by the server, {} movements written, API peak {} after it",
        batch.batch_sales,
        batch.batch_movements,
        body_kib(batch.batch.largest_body),
        seconds(batch.batch.elapsed),
        batch.batch.requests,
        batch.batch.cut_batches,
        batch.movements_written,
        mib(batch.api_peak_kib)
    );
    println!(
        "  meanwhile a second till pushed {} sales: {}, {} 5xx, {} throttled, longest wait of one batch {}, push request {}",
        sales::BYSTANDER_SALES,
        seconds(batch.bystander.elapsed),
        batch.bystander.server_errors,
        batch.bystander.throttled,
        seconds(batch.bystander.longest_batch()),
        summary(&batch.bystander.latencies)
    );
    println!(
        "  meanwhile the owner received 1 g of sugar every second ({} accepted, {} failed, longest call {}): {}",
        batch.receipts.accepted,
        batch.receipts.failures.len(),
        seconds(batch.receipts.longest),
        summary(&batch.receipts.latencies)
    );
    println!(
        "solo drain: {}, {} requests, {} throttled, push request {}",
        seconds(outcome.solo.elapsed),
        outcome.solo.requests,
        outcome.solo.throttled,
        summary(&outcome.solo.latencies)
    );
    println!("{}", fleet_line(outcome));
    let fleet_latencies: Vec<Duration> = outcome
        .fleet
        .iter()
        .flat_map(|stats| stats.latencies.iter().copied())
        .collect();
    println!("fleet push request: {}", summary(&fleet_latencies));
    println!(
        "owner reads shifts every 500 ms during the fleet: {}",
        summary(&outcome.reads.latencies)
    );
    println!(
        "owner receives 1 g of sugar every second during the fleet ({} accepted): {}",
        outcome.receipts.accepted,
        summary(&outcome.receipts.latencies)
    );
    let refreshes = sum_of(&every_stats(outcome), |stats| stats.refreshes);
    println!(
        "resend of the log of till 1: {}, {} requests, token refreshes in the run {refreshes}",
        seconds(outcome.resend.elapsed),
        outcome.resend.requests
    );
    println!(
        "API peak memory (VmHWM): {} after setup, {} after the largest sale, {} after the largest batch, {} at the end",
        mib(outcome.api_peak_after_setup_kib),
        mib(outcome.api_peak_after_worst_sale_kib),
        mib(batch.api_peak_kib),
        mib(outcome.api_peak_kib)
    );
    match &outcome.postgres {
        Some(memory) => println!(
            "PostgreSQL container: peak {} with page cache, at the end {} anonymous, {} page cache of which {} shared",
            mib(memory.peak),
            mib(memory.anonymous),
            mib(memory.page_cache),
            mib(memory.shared)
        ),
        None => println!("PostgreSQL container memory: not read"),
    }

    println!();
    let mut pass = true;
    for (name, holds, found) in pass_lines(outcome) {
        pass &= holds;
        println!("{}: {name} ({found})", if holds { "PASS" } else { "FAIL" });
    }
    for failure in failures(outcome).iter().take(5) {
        println!("failure: {failure}");
    }
    for mismatch in outcome.mismatches.iter().take(10) {
        println!("difference: {mismatch}");
    }
    pass
}
