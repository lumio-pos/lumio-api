pub mod entity;
pub mod operator;
pub mod platform;

use std::{fmt, num::NonZeroU32, str::FromStr, sync::Arc, time::Duration};

use sea_orm::{
    AccessMode, ConnectionTrait, DatabaseConnection, DatabaseTransaction, DbBackend, DbErr,
    ExecResult, IsolationLevel, QueryResult, SqlxPostgresConnector, Statement, TransactionTrait,
    prelude::Uuid,
};
use sqlx::{
    Connection, PgConnection, PgPool, Postgres, Row,
    migrate::{MigrateError, Migrator},
    pool::PoolConnection,
    postgres::{PgConnectOptions, PgListener, PgPoolOptions},
};
use tokio::sync::Semaphore;

use operator::OPERATOR_ROLE;

static MIGRATOR: Migrator = sqlx::migrate!();

// sqlx's default of 30 s would let requests pile up on a saturated VM. 5 s is far above a
// normal transaction and still fails fast to the caller.
const ACQUIRE_TIMEOUT: Duration = Duration::from_secs(5);

// The role the API connects as, which refuse_rls_bypass names when a URL has another.
const APP_ROLE: &str = "lumio_app";

// How `pg_stat_activity` names the connection that listens, so an operator and a test find it.
const LISTENER_NAME: &str = "lumio-api-listen";

// Gives the backends' memory back after a burst. Reconnecting once per 5 minutes costs little.
const IDLE_TIMEOUT: Duration = Duration::from_secs(300);

pub struct DatabaseUrl(PgConnectOptions);

impl FromStr for DatabaseUrl {
    type Err = sqlx::Error;

    fn from_str(url: &str) -> Result<Self, Self::Err> {
        // A `/`, `?` or `#` in a password ends the host part of the URL too early. The rest of the
        // password is then a database name, which PostgreSQL repeats when it refuses it, or a
        // parameter, which sqlx logs when it does not know it.
        let after_host = url.split_once("://").map_or(url, |(_, rest)| {
            rest.trim_start_matches(|c| !matches!(c, '/' | '?' | '#'))
        });
        if after_host.contains('@') {
            return Err(sqlx::Error::Configuration(
                "an @ follows the host part, so percent-encode a /, ? or # in the password".into(),
            ));
        }
        url.parse().map(Self)
    }
}

// PgConnectOptions derives Debug with the password in it.
impl fmt::Debug for DatabaseUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DatabaseUrl").finish_non_exhaustive()
    }
}

/// The pool of the API and its jobs, as `lumio_app`.
pub fn pool(url: &DatabaseUrl, max_connections: NonZeroU32) -> PgPool {
    pool_as(APP_ROLE, url.0.clone(), max_connections)
}

/// The pool of Lumio staff, as `lumio_operator`. It has one connection: the role may open two on
/// the VM (`docs/runbook.md`), one for the API and one for `lumio-admin`. `application_name` tells
/// them apart in `pg_stat_activity`.
pub fn operator_pool(url: &DatabaseUrl, application_name: &str) -> PgPool {
    pool_as(
        OPERATOR_ROLE,
        url.0.clone().application_name(application_name),
        NonZeroU32::MIN,
    )
}

// Lazy, so the API starts while PostgreSQL is down and readiness reports it. The pool spawns its
// maintenance task on the current tokio runtime, so this must be called inside one.
fn pool_as(role: &'static str, options: PgConnectOptions, max_connections: NonZeroU32) -> PgPool {
    PgPoolOptions::new()
        .max_connections(max_connections.get())
        .acquire_timeout(ACQUIRE_TIMEOUT)
        .idle_timeout(IDLE_TIMEOUT)
        .after_connect(move |connection, _| Box::pin(refuse_rls_bypass(connection, role)))
        // A plain SET, a WITH HOLD cursor, a LISTEN or a session advisory lock from one TenantTx
        // outlives its transaction and must not reach the next borrower. This is DISCARD ALL
        // without the parts that would drop sqlx's cached prepared statements. An error closes
        // the connection instead of returning it. The job lock of try_lock_job relies on the
        // unlock here, so that call must stay.
        .after_release(|connection, _| {
            Box::pin(async move {
                sqlx::raw_sql("close all; reset all; unlisten *; select pg_advisory_unlock_all()")
                    .execute(connection)
                    .await?;
                Ok(true)
            })
        })
        // Six statements stuck on a lock, or six transactions left open, would hold the whole
        // pool. Startup options are the session defaults, so the reset on release keeps them. A
        // route that needs longer raises the limit with SET LOCAL inside its transaction.
        .connect_lazy_with(options.options([
            ("statement_timeout", "5s"),
            ("idle_in_transaction_session_timeout", "10s"),
        ]))
}

pub async fn migrate(owner_url: &DatabaseUrl) -> Result<(), MigrateError> {
    let mut connection = PgConnection::connect_with(&owner_url.0).await?;
    MIGRATOR.run(&mut connection).await?;
    connection.close().await?;
    Ok(())
}

// The connection stays private, so code holding a Database has nothing to query with: tenant
// data is reachable only through TenantTx.
#[derive(Clone)]
pub struct Database {
    connection: DatabaseConnection,
    // One permit, so readiness probes that all time out open one extra backend, not one each.
    cause_check: Arc<Semaphore>,
}

impl Database {
    pub fn new(pool: PgPool) -> Self {
        Self {
            connection: SqlxPostgresConnector::from_sqlx_postgres_pool(pool),
            cause_check: Arc::new(Semaphore::new(1)),
        }
    }

    pub async fn ping(&self) -> Result<(), DbErr> {
        self.connection.ping().await
    }

    // Outside the pool, so the error says why the pool cannot connect: sqlx retries a refused
    // connection and too_many_connections silently until its acquire timeout. None when another
    // call is still connecting.
    pub async fn connect_once(&self) -> Option<Result<(), sqlx::Error>> {
        let _permit = self.cause_check.try_acquire().ok()?;
        let options = self
            .connection
            .get_postgres_connection_pool()
            .connect_options();
        Some(
            async {
                let mut connection = PgConnection::connect_with(&options).await?;
                refuse_rls_bypass(&mut connection, APP_ROLE).await?;
                connection.close().await
            }
            .await,
        )
    }

    // A listening connection of its own, outside the pool of the requests, so it counts as one
    // backend next to the pool's six (`docs/stack.md`, "Memory budget on the VM"). `PgListener`
    // keeps a pooled connection, so the pool has one slot and recycles nothing (`max_lifetime` and
    // `idle_timeout` off), because a LISTEN dies with its connection.
    pub(crate) async fn listener(&self) -> Result<PgListener, sqlx::Error> {
        let options = self
            .connection
            .get_postgres_connection_pool()
            .connect_options();
        let pool = PgPoolOptions::new()
            .max_connections(1)
            .acquire_timeout(ACQUIRE_TIMEOUT)
            .idle_timeout(None)
            .max_lifetime(None)
            .after_connect(|connection, _| Box::pin(refuse_rls_bypass(connection, APP_ROLE)))
            .connect_lazy_with((*options).clone().application_name(LISTENER_NAME));
        PgListener::connect_with(&pool).await
    }

    // One statement on a pooled connection, outside any TenantTx, for the narrow SECURITY DEFINER
    // identity functions that run before a tenant exists. The app role has no grant on the tables
    // behind them, so a statement that is not such a call reads nothing.
    pub(crate) async fn identity_call(
        &self,
        statement: Statement,
    ) -> Result<Option<QueryResult>, DbErr> {
        self.connection.query_one_raw(statement).await
    }

    // As `identity_call`, for a function that returns several rows.
    pub(crate) async fn identity_call_all(
        &self,
        statement: Statement,
    ) -> Result<Vec<QueryResult>, DbErr> {
        self.connection.query_all_raw(statement).await
    }

    // None when another process holds the lock of the job. The lock is a session advisory lock on
    // a connection that the guard keeps until it drops. The pool's after_release then unlocks it,
    // and so does PostgreSQL if the connection or the process dies, so a crash cannot leave a job
    // locked.
    pub(crate) async fn try_lock_job(&self, name: &str) -> Result<Option<JobLock>, sqlx::Error> {
        let mut connection = self
            .connection
            .get_postgres_connection_pool()
            .acquire()
            .await?;
        let locked: bool = sqlx::query_scalar(
            "select pg_try_advisory_lock(hashtextextended('lumio.job.' || $1, 0))",
        )
        .bind(name)
        .fetch_one(&mut *connection)
        .await?;
        Ok(locked.then_some(JobLock {
            _connection: connection,
        }))
    }
}

// Holds the connection that holds the lock.
pub(crate) struct JobLock {
    _connection: PoolConnection<Postgres>,
}

// The tenant setting lives only inside this transaction, so every statement for the tenant must
// run on the TenantTx itself. Dropping it without commit rolls back.
pub struct TenantTx {
    transaction: DatabaseTransaction,
    tenant_id: Uuid,
}

impl TenantTx {
    pub async fn begin(database: &Database, tenant_id: Uuid) -> Result<Self, DbErr> {
        Self::set_tenant(database.connection.begin().await?, tenant_id).await
    }

    // For a read that makes several statements and must add up: every statement sees the snapshot
    // of the first one, so a commit between two of them cannot make the parts disagree. The
    // isolation level has to be set when the transaction begins, before the tenant setting.
    pub async fn begin_snapshot(database: &Database, tenant_id: Uuid) -> Result<Self, DbErr> {
        let transaction = database
            .connection
            .begin_with_config(
                Some(IsolationLevel::RepeatableRead),
                Some(AccessMode::ReadOnly),
            )
            .await?;
        Self::set_tenant(transaction, tenant_id).await
    }

    async fn set_tenant(transaction: DatabaseTransaction, tenant_id: Uuid) -> Result<Self, DbErr> {
        // is_local = true ends the setting with the transaction. A plain SET would stay on the
        // session until the pool resets it on release.
        transaction
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "select set_config('app.tenant_id', $1, true)",
                [tenant_id.to_string().into()],
            ))
            .await?;
        Ok(Self {
            transaction,
            tenant_id,
        })
    }

    pub fn tenant_id(&self) -> Uuid {
        self.tenant_id
    }

    pub async fn commit(self) -> Result<(), DbErr> {
        self.transaction.commit().await
    }
}

// No nested transaction is offered: it would be an owned handle that can outlive the TenantTx,
// and while it lives TenantTx::commit only releases a savepoint.
#[sea_orm::prelude::async_trait::async_trait]
impl ConnectionTrait for TenantTx {
    fn get_database_backend(&self) -> DbBackend {
        self.transaction.get_database_backend()
    }

    async fn execute_raw(&self, statement: Statement) -> Result<ExecResult, DbErr> {
        self.transaction.execute_raw(statement).await
    }

    async fn execute_unprepared(&self, sql: &str) -> Result<ExecResult, DbErr> {
        self.transaction.execute_unprepared(sql).await
    }

    async fn query_one_raw(&self, statement: Statement) -> Result<Option<QueryResult>, DbErr> {
        self.transaction.query_one_raw(statement).await
    }

    async fn query_all_raw(&self, statement: Statement) -> Result<Vec<QueryResult>, DbErr> {
        self.transaction.query_all_raw(statement).await
    }
}

// A superuser or a BYPASSRLS role skips row-level security without any error, and a member of
// lumio_owner can lift FORCE or drop the policies, so a URL for such a role fails every connection.
// sqlx logs each refused connection, and the readiness cause check logs the reason next to the
// failed check. A simple query, so no prepared statement stays cached on every backend.
// `role` is the role the caller should have used, for the message.
async fn refuse_rls_bypass(connection: &mut PgConnection, role: &str) -> Result<(), sqlx::Error> {
    let bypasses_rls: bool = sqlx::raw_sql(
        "select rolsuper or rolbypassrls or exists (
             select from pg_roles o
             where o.rolname = 'lumio_owner' and pg_has_role(current_user, o.oid, 'member')
         )
         from pg_roles where rolname = current_user",
    )
    .fetch_one(connection)
    .await?
    .try_get(0)?;
    if bypasses_rls {
        return Err(sqlx::Error::Configuration(
            format!("the database role can bypass row-level security, connect as {role}").into(),
        ));
    }
    Ok(())
}
