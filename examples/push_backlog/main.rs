// Load test of `pushOperations` (LUM-61): several tills come back after 7 days offline and push
// their sales through the real routes of a release build of the API, which is held to one CPU and
// the PostgreSQL container to the memory the 1 GB VM leaves it. It reports how long the backlog
// takes to drain, how long a read and a stock receipt of the owner wait meanwhile, and the peak
// memory of the API, checks every row against what the tills sent, and exits 1 when a pass line
// or a check fails. The command is in README.md, "Load test".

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
use tokio::{sync::watch, task::JoinSet};

use client::{Device, Expect, KEYS, Samples, Stats, Web};
use sales::{Backlog, Deduction, Layout, Till};
use stack::{Api, Postgres};

const DEFAULT_DEVICES: usize = 5;
const DEFAULT_SALES: usize = 3_500;
// The enrolment of devices is limited to 20 an hour for one address. A run enrols the devices, one
// device that drains alone and one that sends the largest sale.
const MAX_DEVICES: usize = 16;
const MAX_SALES: usize = 10_000;
const USAGE: &str = "usage: push_backlog [--devices 1..=16] [--sales 1..=10000]";

const EMAIL: &str = "owner@load-test.example";
const PASSWORD: &str = "kopi-tubruk-pagi";
// The code of the sign-up. The log transport of a development run never prints the real one.
const CODE: &str = "424242";

// The pass lines of LUM-61.
const SOLO_LIMIT: Duration = Duration::from_secs(5 * 60);
const FLEET_LIMIT: Duration = Duration::from_secs(15 * 60);
const READ_P95_LIMIT: Duration = Duration::from_millis(500);
const API_PEAK_LIMIT_KIB: u64 = 200 * 1024;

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
        .map_or(0, |elapsed| i64::try_from(elapsed.as_millis()).unwrap_or(0))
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
    probe: Stats,
    solo: Stats,
    fleet: Vec<Stats>,
    fleet_elapsed: Duration,
    resend: Stats,
    reads: Samples,
    receipts: Samples,
    api_peak_after_setup_kib: u64,
    api_peak_after_worst_kib: u64,
    api_peak_kib: u64,
    postgres: Option<stack::MemoryUse>,
    api_error_lines: usize,
    mismatches: Vec<String>,
}

async fn run(args: &Args) -> Result<bool, LoadError> {
    let binary = api_binary()?;
    lumio_api::install_crypto_provider();
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(120))
        .build()?;
    let postgres = Postgres::start().await?;
    let outcome = measure(args, &http, &postgres, &binary).await;
    // The container goes whatever the run did, and the run's own error comes first.
    let removed = postgres.remove().await;
    let outcome = outcome?;
    removed?;
    Ok(report(args, &outcome))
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
    let base = api.base();
    let mut superuser = postgres.superuser(stack::DATABASE).await?;

    // The owner signs up through the routes. Only the code is set by hand, in the table.
    client::open_post(
        http,
        &base,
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
    .execute(&mut superuser)
    .await?;
    let confirm = json!({
        "email": EMAIL, "code": CODE, "password": PASSWORD, "businessName": "Load test",
    });
    client::open_post(
        http,
        &base,
        "confirm sign up",
        "/api/auth/verify-email",
        &confirm,
    )
    .await?;
    let web = Web::sign_in(http, &base, EMAIL, PASSWORD).await?;
    client::create_outlet(&web).await?;
    let cash_tender: String = sqlx::query_scalar("select id::text from tender where kind = 'cash'")
        .fetch_one(&mut superuser)
        .await?;
    let staff: String =
        sqlx::query_scalar("select id::text from staff order by created_at limit 1")
            .fetch_one(&mut superuser)
            .await?;
    let setup = sales::setup();
    let menu = Arc::new(client::build_catalogue(&web, &setup, cash_tender).await?);

    // Till 1 drains alone, tills 2 to n + 1 drain together, and the last one sends the largest sale.
    let t0_ms = now_ms();
    let layout = Arc::new(Layout::new(args.sales, t0_ms));
    let till_of = |device: &Device| Till {
        number: device.number,
        letter: device.letter,
        epoch: device.epoch.clone(),
        staff: staff.clone(),
    };
    let mut devices = Vec::new();
    for number in 1..=(args.devices as u64 + 2) {
        let key = &KEYS[usize::try_from(number).unwrap_or(0) % KEYS.len()];
        devices.push(Device::enrol(&web, number, key).await?);
    }
    let probe_device = devices
        .pop()
        .ok_or_else(|| LoadError::Setup("no device".to_owned()))?;
    let solo_device = devices.remove(0);
    let backlog_of =
        |device: &Device| Backlog::new(Arc::clone(&layout), Arc::clone(&menu), till_of(device));
    let solo_backlog = backlog_of(&solo_device);
    let fleet: Vec<(Device, Backlog)> = devices
        .into_iter()
        .map(|device| {
            let backlog = backlog_of(&device);
            (device, backlog)
        })
        .collect();
    let (probe_backlog, probe_expected) = sales::worst(&menu, &till_of(&probe_device), t0_ms);

    let mut all = Deduction::default();
    let mut cash = 0;
    for backlog in std::iter::once(&solo_backlog).chain(fleet.iter().map(|(_, backlog)| backlog)) {
        let expected = backlog.expected();
        all.add(&expected.deduction);
        cash += expected.cash;
    }
    let mut with_worst = all.clone();
    with_worst.add(&probe_expected.deduction);
    let received = client::receive_stock(&web, &setup, &with_worst).await?;
    let api_peak_after_setup_kib = api.peak_memory_kib()?;

    println!("setup done, worst single sale");
    let (_, probe) = client::drain(
        http.clone(),
        base.clone(),
        probe_device,
        probe_backlog,
        Expect::Applied,
    )
    .await;
    let worst_applied = probe.failures.is_empty();
    let api_peak_after_worst_kib = api.peak_memory_kib()?;

    println!("solo drain");
    let ops_per_till = solo_backlog.total_ops() as i64;
    let (solo_device, solo) = client::drain(
        http.clone(),
        base.clone(),
        solo_device,
        solo_backlog.clone(),
        Expect::Applied,
    )
    .await;

    println!("fleet drain of {} tills", fleet.len());
    let (stop, stopped) = watch::channel(false);
    let reader = tokio::spawn(client::read_shifts(web.clone(), stopped.clone()));
    let receipts = tokio::spawn(client::receive_sugar(web.clone(), stopped));
    let fleet_started = Instant::now();
    let mut drains = JoinSet::new();
    for (device, backlog) in fleet {
        drains.spawn(client::drain(
            http.clone(),
            base.clone(),
            device,
            backlog,
            Expect::Applied,
        ));
    }
    let mut fleet_stats = Vec::new();
    while let Some(done) = drains.join_next().await {
        fleet_stats.push(done?.1);
    }
    let fleet_elapsed = fleet_started.elapsed();
    stop.send_replace(true);
    let (reads, receipts) = (reader.await?, receipts.await?);

    let tills = args.devices as i64 + 1;
    let probe_rows = i64::from(worst_applied);
    let mut expected_deduction = all;
    if worst_applied {
        expected_deduction.add(&probe_expected.deduction);
    }
    let mut mismatches = Vec::new();
    let first = snapshot(&mut superuser).await?;
    let wanted = Snapshot {
        sales: tills * args.sales as i64 + probe_rows,
        flagged: 0,
        operations: tills * ops_per_till + 3 * probe_rows,
        quarantined: 0,
        shifts: tills * layout.shifts() as i64 + probe_rows,
        closed: tills * layout.shifts() as i64 + probe_rows,
        cash_sales: cash
            + if worst_applied {
                probe_expected.cash
            } else {
                0
            },
        movements: expected_deduction.movements as i64,
        levels: received
            .iter()
            .map(|(item, milli)| {
                let sold = expected_deduction.milli.get(item).copied().unwrap_or(0);
                // Each sugar receipt of the owner adds one gram.
                let gram = if *item == sales::SUGAR {
                    1000 * i128::from(receipts.accepted)
                } else {
                    0
                };
                (
                    sales::catalogue_id(*item),
                    i64::try_from(milli - sold + gram).unwrap_or(i64::MAX),
                )
            })
            .collect(),
    };
    first.compare("after the drain", &wanted, &mut mismatches);

    // Till 1 has waited longer than the 15 minutes of its access token, so its first resend is
    // refused with 401 and it refreshes, as a till does.
    sqlx::query(
        "update credential set expires_at = now(), idle_expires_at = now()
         where kind = 'device_access' and device_id = $1::uuid",
    )
    .bind(solo_device.id())
    .execute(&mut superuser)
    .await?;
    println!("resend of the log of till 1");
    let (_, resend) = client::drain(
        http.clone(),
        base.clone(),
        solo_device,
        solo_backlog,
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
    api.stop();
    Ok(Outcome {
        started_ms,
        probe,
        solo,
        fleet: fleet_stats,
        fleet_elapsed,
        resend,
        reads,
        receipts,
        api_peak_after_setup_kib,
        api_peak_after_worst_kib,
        api_peak_kib,
        postgres: postgres_memory,
        api_error_lines,
        mismatches,
    })
}

// The rows of the run, counted as the superuser, who is not held by row-level security.
struct Snapshot {
    sales: i64,
    flagged: i64,
    operations: i64,
    quarantined: i64,
    shifts: i64,
    closed: i64,
    cash_sales: i64,
    movements: i64,
    levels: BTreeMap<String, i64>,
}

async fn snapshot(connection: &mut PgConnection) -> Result<Snapshot, LoadError> {
    let (sales, flagged, operations, quarantined, shifts, closed, cash_sales, movements): (
        i64,
        i64,
        i64,
        i64,
        i64,
        i64,
        i64,
        i64,
    ) = sqlx::query_as(
        "select (select count(*) from sale),
                (select count(*) from sale where cardinality(flags) > 0),
                (select count(*) from sync_operation),
                (select count(*) from sync_quarantine),
                (select count(*) from shift),
                (select count(*) from shift where status = 'closed'),
                (select coalesce(sum(cash_sales), 0)::bigint from shift),
                (select count(*) from stock_movement where type = 'sale')",
    )
    .fetch_one(&mut *connection)
    .await?;
    let levels: Vec<(String, i64)> =
        sqlx::query_as("select item_id::text, on_hand_milli from stock_level")
            .fetch_all(&mut *connection)
            .await?;
    Ok(Snapshot {
        sales,
        flagged,
        operations,
        quarantined,
        shifts,
        closed,
        cash_sales,
        movements,
        levels: levels.into_iter().collect(),
    })
}

impl Snapshot {
    // Adds a line to `mismatches` for each count that differs, and for each level that does.
    fn compare(&self, when: &str, wanted: &Snapshot, mismatches: &mut Vec<String>) {
        let counts = [
            ("sales", self.sales, wanted.sales),
            ("sales with a flag", self.flagged, wanted.flagged),
            ("sync operations", self.operations, wanted.operations),
            (
                "quarantined operations",
                self.quarantined,
                wanted.quarantined,
            ),
            ("shifts", self.shifts, wanted.shifts),
            ("closed shifts", self.closed, wanted.closed),
            ("cash of the shifts", self.cash_sales, wanted.cash_sales),
            ("sale movements", self.movements, wanted.movements),
        ];
        for (name, found, expected) in counts {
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

// The four constants of the push budget, as their source lines say them.
fn budget_lines() -> Vec<&'static str> {
    include_str!("../../src/api/sync/budget.rs")
        .lines()
        .filter(|line| {
            [
                "const MAX_OPERATIONS",
                "const BODY_LIMIT",
                "const INGEST_CONCURRENCY",
                "const RETRY_AFTER",
            ]
            .iter()
            .any(|name| line.contains(name))
        })
        .map(str::trim)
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
        "machine: {}, API and PostgreSQL {} pinned to CPU {}, PostgreSQL {} limited to {} MiB with shared_buffers 128 MiB and fsync on",
        cpu_model(),
        stack::POSTGRES_TAG,
        stack::PINNED_CPU,
        stack::POSTGRES_TAG,
        stack::POSTGRES_MEMORY_MIB
    );
    for line in budget_lines() {
        println!("budget: {line}");
    }

    let all: Vec<&Stats> = [&outcome.probe, &outcome.solo, &outcome.resend]
        .into_iter()
        .chain(&outcome.fleet)
        .collect();
    let worst_latencies = &outcome.probe.latencies;
    println!(
        "worst sale (200 lines of a 100-ingredient recipe, 20,000 movements): {}, body {:.0} KiB, API peak {} after it",
        worst_latencies
            .first()
            .map_or("no answer".to_owned(), |took| seconds(*took)),
        outcome.probe.largest_body as f64 / 1024.0,
        mib(outcome.api_peak_after_worst_kib)
    );
    println!(
        "solo drain: {}, {} requests, {} throttled, push request {}",
        seconds(outcome.solo.elapsed),
        outcome.solo.requests,
        outcome.solo.throttled,
        summary(&outcome.solo.latencies)
    );
    let mut per_till: Vec<Duration> = outcome.fleet.iter().map(|stats| stats.elapsed).collect();
    per_till.sort();
    let requests: u64 = outcome.fleet.iter().map(|stats| stats.requests).sum();
    let throttled: u64 = outcome.fleet.iter().map(|stats| stats.throttled).sum();
    let largest = outcome
        .fleet
        .iter()
        .map(|stats| stats.largest_body)
        .max()
        .unwrap_or(0);
    let fleet_latencies: Vec<Duration> = outcome
        .fleet
        .iter()
        .flat_map(|stats| stats.latencies.iter().copied())
        .collect();
    println!(
        "fleet drain: {}, tills min {} median {} max {}, {requests} requests, {throttled} throttled ({:.1} %), largest body {:.0} KiB",
        seconds(outcome.fleet_elapsed),
        per_till.first().map_or("-".to_owned(), |d| seconds(*d)),
        percentile(&per_till, 50).map_or("-".to_owned(), seconds),
        per_till.last().map_or("-".to_owned(), |d| seconds(*d)),
        if requests == 0 {
            0.0
        } else {
            throttled as f64 * 100.0 / requests as f64
        },
        largest as f64 / 1024.0
    );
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
    let refreshes: u64 = all.iter().map(|stats| stats.refreshes).sum();
    println!(
        "resend of the log of till 1: {}, {} requests, token refreshes in the run {refreshes}",
        seconds(outcome.resend.elapsed),
        outcome.resend.requests
    );
    println!(
        "API peak memory (VmHWM): {} after setup, {} after the worst sale, {} at the end",
        mib(outcome.api_peak_after_setup_kib),
        mib(outcome.api_peak_after_worst_kib),
        mib(outcome.api_peak_kib)
    );
    match &outcome.postgres {
        Some(memory) => println!(
            "PostgreSQL container: peak {} with page cache, at the end {} anonymous, {} page cache of which {} shared",
            mib(memory.peak / 1024),
            mib(memory.anonymous / 1024),
            mib(memory.page_cache / 1024),
            mib(memory.shared / 1024)
        ),
        None => println!("PostgreSQL container memory: not read"),
    }

    let server_errors: u64 = all.iter().map(|stats| stats.server_errors).sum();
    let failures: Vec<&String> = all
        .iter()
        .flat_map(|stats| &stats.failures)
        .chain(&outcome.reads.failures)
        .chain(&outcome.receipts.failures)
        .collect();
    let mut read_latencies = outcome.reads.latencies.clone();
    read_latencies.sort();
    let read_p95 = percentile(&read_latencies, 95);
    let lines = [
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
            "every operation applied with no flag, and no failed call",
            failures.is_empty(),
            format!("{} failures", failures.len()),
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
    ];
    println!();
    let mut pass = true;
    for (name, holds, found) in lines {
        pass &= holds;
        println!("{}: {name} ({found})", if holds { "PASS" } else { "FAIL" });
    }
    for failure in failures.iter().take(5) {
        println!("failure: {failure}");
    }
    for mismatch in outcome.mismatches.iter().take(10) {
        println!("difference: {mismatch}");
    }
    pass
}
