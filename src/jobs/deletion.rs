// The daily job that deletes the data of a tenant 12 months after it became read_only
// (`docs/contract/billing.md`, "Data retention"). The rows go in one transaction per tenant, through
// `identity_delete_tenant`, which uses the database clock and checks the due time itself. The
// photo files go before it, outside any transaction, so a failure leaves the rows that name them
// and the next run finds them again. Invoices, invoice lines and platform audit rows stay.

use std::{collections::BTreeSet, time::Duration};

use sea_orm::{
    ConnectionTrait, DbBackend, DbErr, EntityTrait, QuerySelect, Statement,
    prelude::{TimeDateTimeWithTimeZone, Uuid},
};
use tokio::time::Instant;

use super::{Job, JobError, photos::delete_blobs};
use crate::{
    api::deletion_due,
    db::{
        Database, TenantTx,
        entity::{item_photo, photo_blob_deletion, subscription},
    },
    photos::PhotoStorage,
};

const INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);

// The runner runs the jobs one after the other, so a long run would hold up the push alerts. A
// tenant is deleted in one transaction, whatever its size, so a small batch keeps the run short and
// the next day goes on.
const BATCH: i32 = 5;

// No new tenant is started after this time. A tenant already started is finished, which can take
// the statement timeout below.
const BUDGET: Duration = Duration::from_secs(45);

// The pool's statement_timeout is 5 s. The delete of a tenant with a million rows is one statement
// that runs for minutes on the VM's sustained 0.6 vCPU. It fits only with the foreign key indexes
// of migrations/20261220000028_delete_lapsed_tenants.sql.
const DELETE_TIMEOUT: &str = "set local statement_timeout = '10min'";

pub(super) fn jobs(storage: PhotoStorage) -> Vec<Job> {
    vec![Job::new(
        "delete_lapsed_tenants",
        INTERVAL,
        move |database| {
            let storage = storage.clone();
            Box::pin(delete_lapsed_tenants(database, storage))
        },
    )]
}

// A tenant that fails does not stop the others: it is logged, and the run ends with the first
// error after it has been through the rest.
async fn delete_lapsed_tenants(database: Database, storage: PhotoStorage) -> Result<i64, JobError> {
    let started = Instant::now();
    let mut deleted = 0;
    let mut failure = None;
    for tenant_id in due_tenants(&database).await? {
        if started.elapsed() >= BUDGET {
            break;
        }
        match delete_tenant(&database, &storage, tenant_id).await {
            Ok(true) => {
                tracing::info!(%tenant_id, "deleted the data of a lapsed tenant");
                deleted += 1;
            }
            Ok(false) => {
                tracing::info!(%tenant_id, "the tenant is not due for deletion any more");
            }
            Err(error) => {
                tracing::error!(%tenant_id, %error, "cannot delete the data of a lapsed tenant");
                failure.get_or_insert(error);
            }
        }
    }
    failure.map_or(Ok(deleted), Err)
}

// The function is in migrations/20261220000028_delete_lapsed_tenants.sql. It returns only ids,
// and `delete_tenant` checks the due time again.
async fn due_tenants(database: &Database) -> Result<Vec<Uuid>, DbErr> {
    database
        .identity_call_all(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "select tenant_id from identity_tenants_due_for_deletion($1)",
            [BATCH.into()],
        ))
        .await?
        .iter()
        .map(|row| row.try_get("", "tenant_id"))
        .collect()
}

async fn delete_tenant(
    database: &Database,
    storage: &PhotoStorage,
    tenant_id: Uuid,
) -> Result<bool, JobError> {
    let Some(uploads) = uploads_if_due(database, tenant_id).await? else {
        return Ok(false);
    };
    for upload_id in uploads {
        delete_blobs(storage, tenant_id, upload_id).await?;
    }
    Ok(delete_rows(database, tenant_id).await?)
}

// The uploads of the tenant, when it is still due. A payment since the listing moves it out of
// read_only, and then its photos must stay. The files are read here and deleted after the
// transaction ends, so no transaction waits on the network. The two tables name every file the
// tenant can have: a row of `photo_blob_deletion` is committed before any file is written.
async fn uploads_if_due(
    database: &Database,
    tenant_id: Uuid,
) -> Result<Option<BTreeSet<Uuid>>, DbErr> {
    // Nothing is written, so a return before the commit rolls back an empty transaction.
    let tx = TenantTx::begin(database, tenant_id).await?;
    let Some(row) = subscription::Entity::find().one(&tx).await? else {
        return Ok(None);
    };
    if !deletion_due(&row, TimeDateTimeWithTimeZone::now_utc()) {
        return Ok(None);
    }
    let photos = item_photo::Entity::find()
        .select_only()
        .column(item_photo::Column::UploadId)
        .into_tuple::<Uuid>()
        .all(&tx)
        .await?;
    let deletions = photo_blob_deletion::Entity::find()
        .select_only()
        .column(photo_blob_deletion::Column::UploadId)
        .into_tuple::<Uuid>()
        .all(&tx)
        .await?;
    tx.commit().await?;
    Ok(Some(photos.into_iter().chain(deletions).collect()))
}

async fn delete_rows(database: &Database, tenant_id: Uuid) -> Result<bool, DbErr> {
    let tx = TenantTx::begin(database, tenant_id).await?;
    tx.execute_unprepared(DELETE_TIMEOUT).await?;
    let deleted = tx
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "select identity_delete_tenant($1) as deleted",
            [tenant_id.into()],
        ))
        .await?
        .ok_or_else(|| DbErr::RecordNotFound("identity_delete_tenant returned no row".to_owned()))?
        .try_get("", "deleted")?;
    tx.commit().await?;
    Ok(deleted)
}
