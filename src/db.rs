pub mod entity;

use std::{fmt, num::NonZeroU32, str::FromStr, time::Duration};

use sea_orm::{
    ConnectionTrait, DatabaseConnection, DatabaseTransaction, DbBackend, DbErr, ExecResult,
    QueryResult, SqlxPostgresConnector, Statement, TransactionTrait, prelude::Uuid,
};
use sqlx::{
    Connection, PgConnection, PgPool,
    migrate::{MigrateError, Migrator},
    postgres::{PgConnectOptions, PgPoolOptions},
};

static MIGRATOR: Migrator = sqlx::migrate!();

// sqlx's default of 30 s would let requests pile up on a saturated 1 vCPU. 5 s is far above a
// normal transaction and still fails fast to the caller.
const ACQUIRE_TIMEOUT: Duration = Duration::from_secs(5);

// Gives the backends' memory back after a burst. Reconnecting once per 5 minutes costs little.
const IDLE_TIMEOUT: Duration = Duration::from_secs(300);

pub struct DatabaseUrl(PgConnectOptions);

impl FromStr for DatabaseUrl {
    type Err = sqlx::Error;

    fn from_str(url: &str) -> Result<Self, Self::Err> {
        url.parse().map(Self)
    }
}

// PgConnectOptions derives Debug with the password in it.
impl fmt::Debug for DatabaseUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DatabaseUrl").finish_non_exhaustive()
    }
}

// Lazy, so the API starts while PostgreSQL is down and readiness reports it. The pool spawns its
// maintenance task on the current tokio runtime, so this must be called inside one.
pub fn pool(url: &DatabaseUrl, max_connections: NonZeroU32) -> PgPool {
    PgPoolOptions::new()
        .max_connections(max_connections.get())
        .acquire_timeout(ACQUIRE_TIMEOUT)
        .idle_timeout(IDLE_TIMEOUT)
        // A plain SET, a WITH HOLD cursor, a LISTEN or a session advisory lock from one TenantTx
        // outlives its transaction and must not reach the next borrower. This is DISCARD ALL
        // without the parts that would drop sqlx's cached prepared statements. An error closes
        // the connection instead of returning it.
        .after_release(|connection, _| {
            Box::pin(async move {
                sqlx::raw_sql("close all; reset all; unlisten *; select pg_advisory_unlock_all()")
                    .execute(connection)
                    .await?;
                Ok(true)
            })
        })
        .connect_lazy_with(url.0.clone())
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
pub struct Database(DatabaseConnection);

impl Database {
    pub fn new(pool: PgPool) -> Self {
        Self(SqlxPostgresConnector::from_sqlx_postgres_pool(pool))
    }

    pub async fn ping(&self) -> Result<(), DbErr> {
        self.0.ping().await
    }

    // Outside the pool, so the error says why the pool cannot connect: sqlx retries a refused
    // connection and too_many_connections silently until its acquire timeout.
    pub async fn connect_once(&self) -> Result<(), sqlx::Error> {
        let options = self.0.get_postgres_connection_pool().connect_options();
        PgConnection::connect_with(&options).await?.close().await
    }
}

// The tenant setting lives only inside this transaction, so every statement for the tenant must
// run on the TenantTx itself. Dropping it without commit rolls back.
pub struct TenantTx(DatabaseTransaction);

impl TenantTx {
    pub async fn begin(database: &Database, tenant_id: Uuid) -> Result<Self, DbErr> {
        let transaction = database.0.begin().await?;
        // is_local = true ends the setting with the transaction. A plain SET would stay on the
        // session until the pool resets it on release.
        transaction
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "select set_config('app.tenant_id', $1, true)",
                [tenant_id.to_string().into()],
            ))
            .await?;
        Ok(Self(transaction))
    }

    pub async fn commit(self) -> Result<(), DbErr> {
        self.0.commit().await
    }
}

// No nested transaction is offered: it would be an owned handle that can outlive the TenantTx,
// and while it lives TenantTx::commit only releases a savepoint.
#[sea_orm::prelude::async_trait::async_trait]
impl ConnectionTrait for TenantTx {
    fn get_database_backend(&self) -> DbBackend {
        self.0.get_database_backend()
    }

    async fn execute_raw(&self, statement: Statement) -> Result<ExecResult, DbErr> {
        self.0.execute_raw(statement).await
    }

    async fn execute_unprepared(&self, sql: &str) -> Result<ExecResult, DbErr> {
        self.0.execute_unprepared(sql).await
    }

    async fn query_one_raw(&self, statement: Statement) -> Result<Option<QueryResult>, DbErr> {
        self.0.query_one_raw(statement).await
    }

    async fn query_all_raw(&self, statement: Statement) -> Result<Vec<QueryResult>, DbErr> {
        self.0.query_all_raw(statement).await
    }
}
