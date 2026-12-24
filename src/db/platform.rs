use sea_orm::{
    DatabaseConnection, DatabaseTransaction, DbErr, SqlxPostgresConnector, TransactionTrait,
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

    // The only way in, so every read and write of Lumio staff is in a transaction.
    pub(crate) async fn begin(&self) -> Result<DatabaseTransaction, DbErr> {
        self.0.begin().await
    }
}
