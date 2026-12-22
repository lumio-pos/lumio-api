// The two programs under test and how they are bound to the size of the production VM: a
// PostgreSQL container with two CPUs and a memory limit, and the release build of the API, pinned
// to the same CPUs, as a child process whose peak memory is read from /proc.

use std::{
    fs::{self, File},
    net::{Ipv4Addr, TcpListener},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

use lumio_api::db::{self, DatabaseUrl};
use reqwest::Client;
use sqlx::{AssertSqlSafe, Connection, PgConnection};
use testcontainers::{
    ContainerAsync, GenericImage, ImageExt,
    core::{ExecCommand, IntoContainerPort, WaitFor, wait::LogWaitStrategy},
    runners::AsyncRunner,
};

use crate::LoadError;

pub const POSTGRES_TAG: &str = "18.7";
pub const DATABASE: &str = "lumio";
// The VM has two vCPUs for the API and PostgreSQL together, so both are held to the same two CPUs.
// The 2,816 MiB is 4 GiB less the system (250 MiB), the API at its cap (768 MiB), Caddy (50 MiB)
// and pgBackRest (70 MiB), rounded down to a multiple of 256 (`docs/stack.md`, "Memory budget on
// the VM"). The memory and connection settings are those of `deploy/postgresql/lumio.conf`. WAL
// archiving is off, so a run leaves out what pgBackRest costs.
pub const PINNED_CPUS: &str = "0,1";
pub const POSTGRES_MEMORY_MIB: i64 = 2816;
const SHM_BYTES: u64 = 128 * 1024 * 1024;
// A container left behind by a killed run stops itself after this many seconds.
const LIFETIME_SECONDS: &str = "7200";
const READY_WAIT: Duration = Duration::from_secs(30);
const READY_REQUEST: Duration = Duration::from_secs(1);

// KiB, as `Api::peak_memory_kib` gives them.
pub struct MemoryUse {
    pub peak: u64,
    pub anonymous: u64,
    pub shared: u64,
    pub page_cache: u64,
}

pub struct Postgres {
    container: ContainerAsync<GenericImage>,
    host: String,
    port: u16,
}

impl Postgres {
    pub async fn start() -> Result<Self, LoadError> {
        let memory = POSTGRES_MEMORY_MIB * 1024 * 1024;
        // fsync stays on, because the writes are what the run measures. The auto-remove flag is
        // set in the same closure as the limits, because a second modifier replaces the first.
        let container = GenericImage::new("postgres", POSTGRES_TAG)
            .with_entrypoint("timeout")
            .with_exposed_port(5432.tcp())
            .with_wait_for(WaitFor::log(LogWaitStrategy::stderr(
                "database system is ready to accept connections",
            )))
            .with_cmd(
                [
                    "--signal=INT",
                    "--kill-after=10",
                    LIFETIME_SECONDS,
                    "docker-entrypoint.sh",
                    "postgres",
                    "-c",
                    "shared_buffers=1GB",
                    "-c",
                    "effective_cache_size=2GB",
                    "-c",
                    "max_connections=20",
                ]
                .map(str::to_owned),
            )
            .with_env_var("POSTGRES_HOST_AUTH_METHOD", "trust")
            .with_shm_size(SHM_BYTES)
            .with_host_config_modifier(move |host_config| {
                host_config.auto_remove = Some(true);
                host_config.cpuset_cpus = Some(PINNED_CPUS.to_owned());
                host_config.memory = Some(memory);
                host_config.memory_swap = Some(memory);
            })
            .start()
            .await?;
        println!("postgres container {}", container.id());
        Ok(Self {
            host: container.get_host().await?.to_string(),
            port: container.get_host_port_ipv4(5432.tcp()).await?,
            container,
        })
    }

    fn url(&self, role: &str, database: &str) -> String {
        format!("postgres://{role}@{}:{}/{database}", self.host, self.port)
    }

    pub fn app_url(&self) -> String {
        self.url("lumio_app", DATABASE)
    }

    pub async fn superuser(&self, database: &str) -> Result<PgConnection, LoadError> {
        Ok(PgConnection::connect(&self.url("postgres", database)).await?)
    }

    // The database, its roles and grants, and the migrations, as the tests and `lumio-migrate`
    // make them.
    pub async fn prepare(&self) -> Result<(), LoadError> {
        let mut maintenance = self.superuser("postgres").await?;
        sqlx::raw_sql(AssertSqlSafe(format!("create database {DATABASE}")))
            .execute(&mut maintenance)
            .await?;
        maintenance.close().await?;
        let mut superuser = self.superuser(DATABASE).await?;
        sqlx::raw_sql(include_str!("../../db/bootstrap.sql"))
            .execute(&mut superuser)
            .await?;
        superuser.close().await?;
        let owner: DatabaseUrl = self.url("lumio_owner", DATABASE).parse()?;
        db::migrate(&owner).await?;
        Ok(())
    }

    // What the container's cgroup says: the peak and, at this moment, the anonymous memory, the
    // shared memory and the page cache. The peak counts page cache, which the kernel gives back
    // under pressure, so it reaches the limit on any busy database. It is information, so a
    // kernel without the files answers none.
    pub async fn memory_use(&self) -> Option<MemoryUse> {
        let mut exec = self
            .container
            .exec(ExecCommand::new([
                "cat",
                "/sys/fs/cgroup/memory.peak",
                "/sys/fs/cgroup/memory.stat",
            ]))
            .await
            .ok()?;
        let output = String::from_utf8(exec.stdout_to_vec().await.ok()?).ok()?;
        let mut lines = output.lines();
        let peak: u64 = lines.next()?.trim().parse().ok()?;
        let stat = |name: &str| -> Option<u64> {
            output
                .lines()
                .find_map(|line| line.strip_prefix(name)?.strip_prefix(' '))
                .and_then(|value| value.trim().parse().ok())
        };
        Some(MemoryUse {
            peak: peak / 1024,
            anonymous: stat("anon")? / 1024,
            shared: stat("shmem")? / 1024,
            page_cache: stat("file")? / 1024,
        })
    }

    pub async fn remove(self) -> Result<(), LoadError> {
        self.container.rm().await?;
        Ok(())
    }
}

// The release build of the API, started on a free port and killed when it goes out of scope.
pub struct Api {
    child: Child,
    port: u16,
    log: PathBuf,
}

impl Api {
    // `setpriv` and `taskset` replace themselves with the API, so the process id is the API's.
    // `setpriv` makes the kernel kill the API when this program dies, also by SIGKILL, because the
    // API is outside the container and would run on holding its port. The log goes to a file and
    // never to a pipe, because a pipe that nobody drains would block the API.
    pub fn start(binary: &Path, log: &Path, database_url: &str) -> Result<Self, LoadError> {
        // The listener only finds a free port and is closed before the API binds it.
        let port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?
            .local_addr()?
            .port();
        let file = File::create(log)?;
        let mut command = Command::new("setpriv");
        command
            .args(["--pdeathsig", "KILL", "taskset", "-c", PINNED_CPUS])
            .arg(binary)
            .env_clear()
            .env("LUMIO_ENV", "development")
            .env("LUMIO_DATABASE_URL", database_url)
            .env("LUMIO_WEB_ORIGIN", "http://localhost:5173")
            // Made-up plan prices and bank details, which the API needs and this load test never reads.
            .env("LUMIO_PLAN_MONTHLY_PER_OUTLET", "10000")
            .env("LUMIO_PLAN_YEARLY_PER_OUTLET", "100000")
            .env("LUMIO_BANK_NAME", "Bank Uji")
            .env("LUMIO_BANK_ACCOUNT_NUMBER", "000-000-0000")
            .env("LUMIO_BANK_ACCOUNT_HOLDER", "PT Uji Lumio")
            .env("LUMIO_BIND_ADDR", format!("127.0.0.1:{port}"))
            .env("TOKIO_WORKER_THREADS", "2")
            .env("RUST_LOG", "info")
            .stdin(Stdio::null())
            .stdout(file.try_clone()?)
            .stderr(file);
        if let Some(path) = std::env::var_os("PATH") {
            command.env("PATH", path);
        }
        Ok(Self {
            child: command.spawn()?,
            port,
            log: log.to_owned(),
        })
    }

    pub fn base(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    pub async fn wait_ready(&mut self, http: &Client) -> Result<(), LoadError> {
        let url = format!("{}/api/health/ready", self.base());
        let started = Instant::now();
        while started.elapsed() < READY_WAIT {
            if let Some(status) = self.child.try_wait()? {
                return Err(LoadError::Setup(format!(
                    "the API exited with {status}, see {}",
                    self.log.display()
                )));
            }
            if let Ok(response) = http.get(&url).timeout(READY_REQUEST).send().await
                && response.status().is_success()
            {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        Err(LoadError::Setup(format!(
            "the API was not ready after {READY_WAIT:?}, see {}",
            self.log.display()
        )))
    }

    // The peak of the resident set of the process, in KiB, as the kernel counts it.
    pub fn peak_memory_kib(&self) -> Result<u64, LoadError> {
        let status = fs::read_to_string(format!("/proc/{}/status", self.child.id()))?;
        status
            .lines()
            .find_map(|line| line.strip_prefix("VmHWM:"))
            .and_then(|rest| rest.split_whitespace().next())
            .and_then(|kib| kib.parse().ok())
            .ok_or_else(|| LoadError::Setup("the status of the API has no VmHWM".to_owned()))
    }

    // The lines the API logged at level ERROR.
    pub fn error_lines(&self) -> Result<usize, LoadError> {
        let log = fs::read_to_string(&self.log)?;
        Ok(log
            .lines()
            .filter(|line| line.contains("\"level\":\"ERROR\""))
            .count())
    }

    fn stop(&mut self) {
        if let Err(error) = self.child.kill().and_then(|()| self.child.wait().map(drop)) {
            eprintln!("could not stop the API: {error}");
        }
    }
}

impl Drop for Api {
    fn drop(&mut self) {
        self.stop();
    }
}
