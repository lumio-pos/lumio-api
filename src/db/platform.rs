use sea_orm::{
    AccessMode, DatabaseConnection, DatabaseTransaction, DbErr, IsolationLevel,
    SqlxPostgresConnector, TransactionTrait,
};
use sqlx::PgPool;

/// The connection of the platform routes and of `lumio-admin`, as `lumio_operator`. A type of its
/// own, so no function of a tenant (`&Database`, `&TenantTx`) takes it.
#[derive(Clone)]
pub struct PlatformDatabase(DatabaseConnection);

impl PlatformDatabase {
    /// `pool` is one of `db::operator_pool`.
    pub fn new(pool: PgPool) -> Self {
        Self(SqlxPostgresConnector::from_sqlx_postgres_pool(pool))
    }

    // This and `begin_snapshot` are the only ways in, so every read and write of Lumio staff is in a
    // transaction.
    pub(crate) async fn begin(&self) -> Result<DatabaseTransaction, DbErr> {
        self.0.begin().await
    }

    // As `TenantTx::begin_snapshot`: for a read whose statements must add up.
    pub(crate) async fn begin_snapshot(&self) -> Result<DatabaseTransaction, DbErr> {
        self.0
            .begin_with_config(
                Some(IsolationLevel::RepeatableRead),
                Some(AccessMode::ReadOnly),
            )
            .await
    }
}
