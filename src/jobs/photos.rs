// The two jobs of the item photos (`docs/contract/catalogue.md`, `uploadItemPhoto`): one makes the
// thumbnails of the photos that were uploaded, one deletes the blobs that no photo needs any more.
//
// A job never holds a transaction while it talks to the storage or decodes an image: it claims
// the work in a statement of its own, works, and then writes the result in a short transaction.

use std::time::Duration;

use axum::body::Bytes;
use sea_orm::{DbBackend, DbErr, Statement, prelude::Uuid};
use tokio::time::Instant;

use super::{Job, JobError};
use crate::{
    api::{PhotoOutcome, finish_photo},
    db::Database,
    photos::{
        MAX_FILE_BYTES, MadeThumbnails, PhotoFormat, PhotoStorage, PhotoStorageError, blob_names,
        make_thumbnails, original_name, thumbnail_name,
    },
};

const INTERVAL: Duration = Duration::from_secs(60);

// The runner runs the jobs one after the other, so a long run of this one would hold up the
// purges. A run stops when it has done this many photos or has run this long, and the next run
// goes on.
const THUMBNAIL_BATCH: i64 = 10;
const THUMBNAIL_BUDGET: Duration = Duration::from_secs(45);

// A decoder that hangs would stall the runner, so the wait for it ends. The photo is then tried
// again later like after a storage failure, and the thread itself runs on until it ends.
const DECODE_TIMEOUT: Duration = Duration::from_secs(30);

// A photo is claimed again after a storage failure, with a longer wait each time. A claim above
// this count gives up, about an hour after the upload, inside the two hours of grace of a replaced photo.
const MAX_ATTEMPTS: i16 = 6;

const DELETION_BATCH: i32 = 100;
const DELETION_BUDGET: Duration = Duration::from_secs(45);

pub(super) fn jobs(storage: PhotoStorage) -> Vec<Job> {
    let for_thumbnails = storage.clone();
    vec![
        Job::new("make_photo_thumbnails", INTERVAL, move |database| {
            let storage = for_thumbnails.clone();
            Box::pin(make_photo_thumbnails(database, storage))
        }),
        Job::new("delete_photo_blobs", INTERVAL, move |database| {
            let storage = storage.clone();
            Box::pin(delete_photo_blobs(database, storage))
        }),
    ]
}

struct Claim {
    tenant_id: Uuid,
    item_id: Uuid,
    upload_id: Uuid,
    content_type: String,
    attempts: i16,
}

// The function is in migrations/20261220000011_create_item_photos.sql. It commits on its own and
// counts the try, so a crash in the middle of a decode is counted.
async fn claim(database: &Database) -> Result<Option<Claim>, DbErr> {
    let Some(row) = database
        .identity_call(Statement::from_string(
            DbBackend::Postgres,
            "select * from identity_claim_item_photo()",
        ))
        .await?
    else {
        return Ok(None);
    };
    Ok(Some(Claim {
        tenant_id: row.try_get("", "tenant_id")?,
        item_id: row.try_get("", "item_id")?,
        upload_id: row.try_get("", "upload_id")?,
        content_type: row.try_get("", "content_type")?,
        attempts: row.try_get("", "attempts")?,
    }))
}

// A storage failure ends the run with an error: the claim has set the wait before the next try, so
// the photo comes back. A photo that can never be made, such as one that is not an image, is
// marked `failed` instead.
async fn make_photo_thumbnails(database: Database, storage: PhotoStorage) -> Result<i64, JobError> {
    let started = Instant::now();
    let mut done = 0;
    while done < THUMBNAIL_BATCH && started.elapsed() < THUMBNAIL_BUDGET {
        let Some(claim) = claim(&database).await? else {
            break;
        };
        make_one(&database, &storage, &claim).await?;
        done += 1;
    }
    Ok(done)
}

async fn make_one(
    database: &Database,
    storage: &PhotoStorage,
    claim: &Claim,
) -> Result<(), JobError> {
    let outcome = match load(storage, claim).await? {
        Source::Made(made) => {
            let (width, height) = (made.width, made.height);
            for file in made.files {
                storage
                    .put(
                        &thumbnail_name(claim.tenant_id, claim.upload_id, file.target),
                        "image/jpeg",
                        Bytes::from(file.jpeg),
                    )
                    .await?;
            }
            PhotoOutcome::Ready { width, height }
        }
        Source::Never(reason) => {
            tracing::warn!(
                tenant_id = %claim.tenant_id,
                item_id = %claim.item_id,
                upload_id = %claim.upload_id,
                reason,
                "the photo cannot be made into thumbnails"
            );
            PhotoOutcome::Failed
        }
    };
    finish_photo(
        database,
        claim.tenant_id,
        claim.item_id,
        claim.upload_id,
        outcome,
    )
    .await?;
    Ok(())
}

// What the original gave: its thumbnails, or the reason this photo can never have them. A storage
// failure or a decode that did not end is an error instead, which a later try may get past.
enum Source {
    Made(MadeThumbnails),
    Never(String),
}

async fn load(storage: &PhotoStorage, claim: &Claim) -> Result<Source, JobError> {
    if claim.attempts > MAX_ATTEMPTS {
        return Ok(Source::Never("storage failed on every try".to_owned()));
    }
    let Some(format) = PhotoFormat::from_content_type(&claim.content_type) else {
        return Ok(Source::Never(format!(
            "unknown content type {}",
            claim.content_type
        )));
    };
    let original = match storage
        .get(
            &original_name(claim.tenant_id, claim.upload_id),
            MAX_FILE_BYTES,
        )
        .await
    {
        Ok(bytes) => bytes,
        Err(error @ (PhotoStorageError::NotFound | PhotoStorageError::TooLarge)) => {
            return Ok(Source::Never(error.to_string()));
        }
        Err(error) => return Err(error.into()),
    };
    // The decode holds the whole image in memory and takes seconds on the VM's sustained 0.6 vCPU,
    // so it runs on the blocking pool, which the runtime caps.
    let decode = tokio::task::spawn_blocking(move || make_thumbnails(&original, format));
    let made = tokio::time::timeout(DECODE_TIMEOUT, decode)
        .await
        .map_err(|_| JobError::DecodeTimeout)?;
    Ok(match made {
        Ok(Ok(made)) => Source::Made(made),
        Ok(Err(error)) => Source::Never(error.to_string()),
        Err(error) => Source::Never(format!("the decode did not finish: {error}")),
    })
}

// The functions are in migrations/20261220000011_create_item_photos.sql. The row is forgotten only
// after the three blobs are deleted, so a failure leaves it for the next run. A run stops at the
// same budget as the thumbnail job. A status the storage answers for one blob, such as a lease or a
// legal hold, skips that row and goes on, or the oldest such row would block every later one. A
// timeout or a lost connection ends the run, because it holds for every row.
async fn delete_photo_blobs(database: Database, storage: PhotoStorage) -> Result<i64, JobError> {
    let started = Instant::now();
    let due = database
        .identity_call_all(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "select tenant_id, upload_id from identity_due_photo_blob_deletions($1)",
            [DELETION_BATCH.into()],
        ))
        .await?;
    let mut deleted = 0;
    for row in due {
        if started.elapsed() >= DELETION_BUDGET {
            break;
        }
        let tenant_id: Uuid = row.try_get("", "tenant_id")?;
        let upload_id: Uuid = row.try_get("", "upload_id")?;
        match delete_blobs(&storage, tenant_id, upload_id).await {
            Ok(()) => {}
            Err(PhotoStorageError::Status(status)) => {
                tracing::warn!(%tenant_id, %upload_id, %status, "the photo files were not deleted");
                continue;
            }
            Err(error) => return Err(error.into()),
        }
        database
            .identity_call(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "select identity_forget_photo_blob_deletion($1, $2)",
                [tenant_id.into(), upload_id.into()],
            ))
            .await?;
        deleted += 1;
    }
    Ok(deleted)
}

pub(super) async fn delete_blobs(
    storage: &PhotoStorage,
    tenant_id: Uuid,
    upload_id: Uuid,
) -> Result<(), PhotoStorageError> {
    for name in blob_names(tenant_id, upload_id) {
        storage.delete(&name).await?;
    }
    Ok(())
}
