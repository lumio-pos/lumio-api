// `uploadItemPhoto` and `deleteItemPhoto` (`docs/contract/catalogue.md`), the photo of an item as
// the back office reads it, and the write that ends the thumbnail job.
//
// A file is written to blob storage outside any transaction, so a transaction never waits on the
// network. A row in `photo_blob_deletion` is committed first and names the upload, so a file whose
// photo row never committed is removed by the cleanup job. The writers lock the item, then the
// photo row, then the counter of the sync stamp, and the stamp is the last statement.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use axum::{
    Json,
    body::Bytes,
    extract::{FromRequest, Path, Request, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use sea_orm::{
    ActiveModelTrait, ActiveValue, ColumnTrait, DbErr, EntityTrait, IntoActiveModel, QueryFilter,
    QuerySelect, Set, prelude::Uuid, sea_query::LockType,
};
use serde::Serialize;
use serde_json::json;
use tokio::{
    sync::{OwnedSemaphorePermit, Semaphore},
    time::timeout,
};
use utoipa::{
    PartialSchema, ToSchema,
    openapi::{KnownFormat, ObjectBuilder, RefOr, Schema, Type, schema::SchemaFormat},
};

use super::{
    envelope::{
        EmptySuccessBody, Meta, array_result, nullable_result, object_result, success_body,
    },
    error::{
        ApiError, DatabaseUnavailable, Internal, InvalidQueryRequest, NotSignedIn, PayloadTooLarge,
        TenantSettingWriteRefused, database_error, invalid_body, response_examples, response_type,
    },
    fields::path_uuid,
    items::{ItemMissing, is_sellable},
    principal::Principal,
    read_only::ensure_writable,
    subscription::utc_text,
    sync::change::{SyncChangeAction, SyncEntityType, stamp_tenant_wide},
};
use crate::{
    audit,
    db::{
        Database, TenantTx,
        entity::{item, item_photo, photo_blob_deletion},
    },
    permission::Permission,
    photos::{
        InspectError, MAX_FILE_BYTES, PhotoFormat, PhotoStorage, PhotoUrls, THUMBNAIL_WIDTHS,
        inspect, original_name, strip_metadata, thumbnail_name, thumbnail_size,
    },
};

/// The body limit of `uploadItemPhoto`, above the largest file so that a file over the cap
/// answers with its own message and not with the limit of the transport.
pub(super) const ROUTE_BODY_LIMIT: usize = 6 * 1024 * 1024;
/// Uploads that hold a file at once, over all of the process: at most 48 MiB of bodies.
const UPLOADS_AT_ONCE: usize = 8;
/// Uploads of one user among them, so one user with slow uploads cannot shut out the others.
const UPLOADS_PER_USER: usize = 2;
/// Longest an upload waits for its place. It counts towards the 2 minutes that Caddy gives a body.
const PLACE_WAIT: Duration = Duration::from_secs(30);

#[derive(Clone)]
pub(super) struct UploadRoom {
    places: Arc<Semaphore>,
    // By account. An entry that no upload holds or waits on any more goes at the next upload.
    users: Arc<Mutex<HashMap<Uuid, Arc<Semaphore>>>>,
    wait: Duration,
}

/// The place of one upload, free again when this is dropped, also when the client goes away.
struct UploadPlace {
    _of_user: OwnedSemaphorePermit,
    _of_all: OwnedSemaphorePermit,
}

impl UploadRoom {
    pub(super) fn new() -> Self {
        Self::with_wait(PLACE_WAIT)
    }

    // The wait is an argument so that the test does not sleep.
    fn with_wait(wait: Duration) -> Self {
        Self {
            places: Arc::new(Semaphore::new(UPLOADS_AT_ONCE)),
            users: Arc::default(),
            wait,
        }
    }

    // The share of the user comes first, so whoever waits for it takes no place from the others.
    async fn take(&self, account_id: Uuid) -> Result<UploadPlace, ApiError> {
        let share = self.share_of(account_id);
        timeout(self.wait, async {
            Some(UploadPlace {
                _of_user: share.acquire_owned().await.ok()?,
                _of_all: Arc::clone(&self.places).acquire_owned().await.ok()?,
            })
        })
        .await
        .ok()
        .flatten()
        .ok_or(ApiError::PhotoStorageUnavailable)
    }

    fn share_of(&self, account_id: Uuid) -> Arc<Semaphore> {
        // The map holds no invariant a panic could break, so a poisoned lock is used as it is.
        let mut users = self.users.lock().unwrap_or_else(PoisonError::into_inner);
        // A permit and a wait hold the semaphore too, so one that only the map holds is unused.
        users.retain(|_, share| Arc::strong_count(share) > 1);
        Arc::clone(
            users
                .entry(account_id)
                .or_insert_with(|| Arc::new(Semaphore::new(UPLOADS_PER_USER))),
        )
    }
}

/// How far the thumbnails of a photo are.
///
/// - `processing`: the file is stored and the thumbnails are not made yet.
/// - `ready`: the thumbnails are made.
/// - `failed`: the thumbnails could not be made, so the file is probably not a usable image. Upload it again.
// The value is also the `status` column of `item_photo`.
#[derive(Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[schema(examples("ready"))]
pub(super) enum PhotoStatus {
    Processing,
    Ready,
    Failed,
}

impl PhotoStatus {
    const ALL: [Self; 3] = [Self::Processing, Self::Ready, Self::Failed];

    fn name(self) -> &'static str {
        match self {
            Self::Processing => "processing",
            Self::Ready => "ready",
            Self::Failed => "failed",
        }
    }

    fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|status| status.name() == name)
    }
}

/// A thumbnail of an item photo, a JPEG file.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(in crate::api) struct PhotoThumbnail {
    /// Width in pixels. 160 or 320, or less when the photo itself is narrower: a thumbnail is never enlarged.
    #[schema(minimum = 1, examples(160))]
    width: i32,
    /// Height in pixels, in the proportions of the photo.
    #[schema(minimum = 1, examples(120))]
    height: i32,
    /// Where the thumbnail is served. A public URL that never changes what it serves: a new upload has new URLs.
    #[schema(
        format = "uri",
        examples(
            "https://example.blob.core.windows.net/photos/0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8a01/0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b9a01/160.jpg"
        )
    )]
    url: String,
}

fn thumbnail_example() -> serde_json::Value {
    json!({
        "width": 160,
        "height": 120,
        "url": "https://example.blob.core.windows.net/photos/0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8a01/0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b9a01/160.jpg",
    })
}

/// The `thumbnails` array of a record, with a description of its own.
pub(in crate::api) fn thumbnails_schema(description: &str) -> Schema {
    array_result(
        PhotoThumbnail::name(),
        description,
        json!([thumbnail_example()]),
    )
}

fn item_thumbnails() -> Schema {
    thumbnails_schema(
        "The thumbnails, smallest first. Empty until `status` is `ready`. The cashier apps prefetch these.",
    )
}

/// The photo of an item.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct ItemPhoto {
    #[schema(inline)]
    status: PhotoStatus,
    /// Where the uploaded file is served. A public URL with a new name for each upload. Treat it as opaque.
    #[schema(
        format = "uri",
        examples(
            "https://example.blob.core.windows.net/photos/0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8a01/0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b9a01/original"
        )
    )]
    original_url: String,
    #[schema(schema_with = item_thumbnails)]
    thumbnails: Vec<PhotoThumbnail>,
    /// When the photo was last replaced. The end of the thumbnail job does not move it.
    #[schema(format = DateTime, examples("2026-12-20T09:00:00.000Z"))]
    updated_at: String,
}

fn photo_example() -> serde_json::Value {
    json!({
        "status": "ready",
        "originalUrl": "https://example.blob.core.windows.net/photos/0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8a01/0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b9a01/original",
        "thumbnails": [
            thumbnail_example(),
            {
                "width": 320,
                "height": 240,
                "url": "https://example.blob.core.windows.net/photos/0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8a01/0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b9a01/320.jpg",
            },
        ],
        "updatedAt": "2026-12-20T09:00:00.000Z",
    })
}

/// The `photo` of an `Item`: the photo, or null.
pub(super) fn photo_schema() -> Schema {
    nullable_result(
        ItemPhoto::name(),
        "The photo of the item and how far its thumbnails are. Null when the item has none, and also when the API has no photo storage set up.",
        photo_example(),
    )
}

success_body!(
    pub(super) ItemPhotoBody,
    "Body of a successful response that returns the photo of an item.",
    ItemPhoto,
    object_result(ItemPhoto::name(), "The photo.", photo_example())
);

/// The bytes of an image file, as the file is.
pub(super) struct ItemPhotoFile;

impl PartialSchema for ItemPhotoFile {
    fn schema() -> RefOr<Schema> {
        ObjectBuilder::new()
            .schema_type(Type::String)
            .format(Some(SchemaFormat::KnownFormat(KnownFormat::Binary)))
            .description(Some(
                "The bytes of a JPEG, PNG or WebP file, up to 5 MiB. The API reads the bytes, not the `Content-Type`, to know the format.",
            ))
            .into()
    }
}

impl ToSchema for ItemPhotoFile {}

response_type!(
    PhotoTypeRefused,
    ApiError::PhotoTypeNotAllowed,
    "The `Content-Type` is not `image/jpeg`, `image/png` or `image/webp` (`E-210010`)."
);

response_examples!(
    UploadPhotoInvalid,
    "A path parameter is malformed (`E-100008`), the body cannot be read (`E-100005`), the bytes are not a readable JPEG, PNG or WebP image (`E-210011`), or the image is over 8000 pixels on a side or 16 megapixels (`E-210018`).",
    [
        (
            "invalidPath",
            "A path parameter is malformed.",
            ApiError::InvalidQuery
        ),
        (
            "invalidBody",
            "The body cannot be read.",
            ApiError::InvalidBody
        ),
        (
            "unreadable",
            "The bytes are not a readable image.",
            ApiError::PhotoUnreadable
        ),
        (
            "tooLarge",
            "The image is too large to decode.",
            ApiError::PhotoTooLarge
        ),
    ]
);

response_examples!(
    UploadPhotoUnavailable,
    "The database cannot serve the request (`E-100004`), or the photo storage cannot take the file now or is not set up, or no place for the upload came free in 30 seconds (`E-210019`, and nothing is stored).",
    [
        (
            "databaseUnavailable",
            "The database cannot be reached.",
            ApiError::DatabaseUnavailable
        ),
        (
            "storageUnavailable",
            "The photo storage cannot take the file.",
            ApiError::PhotoStorageUnavailable
        ),
    ]
);

fn view(row: &item_photo::Model, urls: &PhotoUrls) -> Result<ItemPhoto, ApiError> {
    let status = PhotoStatus::from_name(&row.status).ok_or_else(|| {
        tracing::error!(item_id = %row.item_id, "the item photo has an unknown status");
        ApiError::Internal
    })?;
    Ok(ItemPhoto {
        status,
        original_url: urls.url(&original_name(row.tenant_id, row.upload_id)),
        thumbnails: thumbnails_of(row, urls),
        updated_at: utc_text(row.uploaded_at),
    })
}

/// The thumbnails of a photo, smallest first, or none while it is not `ready`. The sizes come from
/// the stored size of the photo, so none is stored.
pub(in crate::api) fn thumbnails_of(
    row: &item_photo::Model,
    urls: &PhotoUrls,
) -> Vec<PhotoThumbnail> {
    let (Some(width), Some(height)) = (row.width, row.height) else {
        return Vec::new();
    };
    if row.status != PhotoStatus::Ready.name() {
        return Vec::new();
    }
    THUMBNAIL_WIDTHS
        .into_iter()
        .map(|target| {
            // The table holds the size as 1 to 8000.
            let (width, height) = thumbnail_size(target, width as u32, height as u32);
            PhotoThumbnail {
                width: width as i32,
                height: height as i32,
                url: urls.url(&thumbnail_name(row.tenant_id, row.upload_id, target)),
            }
        })
        .collect()
}

/// The photo rows of the items, by item.
pub(in crate::api) async fn photo_rows(
    tx: &TenantTx,
    item_ids: &[Uuid],
) -> Result<HashMap<Uuid, item_photo::Model>, ApiError> {
    let rows = item_photo::Entity::find()
        .filter(item_photo::Column::ItemId.is_in(item_ids.iter().copied()))
        .all(tx)
        .await
        .map_err(database_error)?;
    Ok(rows.into_iter().map(|row| (row.item_id, row)).collect())
}

/// The photo of an item as the back office reads it. Null without a storage: no URL can be built.
pub(super) fn photo_of(
    row: Option<&item_photo::Model>,
    urls: Option<&PhotoUrls>,
) -> Result<Option<ItemPhoto>, ApiError> {
    match (row, urls) {
        (Some(row), Some(urls)) => view(row, urls).map(Some),
        _ => Ok(None),
    }
}

/// The photo of one item, read in the transaction of the caller.
pub(super) async fn photo_of_item(
    tx: &TenantTx,
    item_id: Uuid,
    urls: Option<&PhotoUrls>,
) -> Result<Option<ItemPhoto>, ApiError> {
    photo_of(photo_rows(tx, &[item_id]).await?.get(&item_id), urls)
}

fn queue_deletion(
    tx: &TenantTx,
    item_id: Uuid,
    upload_id: Option<Uuid>,
) -> photo_blob_deletion::ActiveModel {
    photo_blob_deletion::ActiveModel {
        tenant_id: Set(tx.tenant_id()),
        item_id: Set(item_id),
        upload_id: upload_id.map_or(ActiveValue::NotSet, Set),
        ..Default::default()
    }
}

// The one place that reads the type a client declared: it must be one of the three. What is
// stored is the type of the bytes, so a misnamed file is still a valid image.
fn ensure_declared_type(headers: &HeaderMap) -> Result<(), ApiError> {
    let declared = headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .map(|essence| essence.trim().to_ascii_lowercase());
    match declared.and_then(|essence| PhotoFormat::from_content_type(&essence)) {
        Some(_) => Ok(()),
        None => Err(ApiError::PhotoTypeNotAllowed),
    }
}

async fn read_body(request: Request) -> Result<Bytes, Response> {
    Bytes::from_request(request, &())
        .await
        .map_err(|rejection| {
            if rejection.status() == StatusCode::PAYLOAD_TOO_LARGE {
                ApiError::PayloadTooLarge.into_response()
            } else {
                invalid_body(rejection.body_text())
            }
        })
}

#[utoipa::path(
    put,
    path = "/items/{itemId}/photo",
    operation_id = "uploadItemPhoto",
    tag = super::CATALOGUE_TAG,
    summary = "Upload the photo of an item",
    description = "Stores the image in the body as the photo of the item and replaces the one it has. The body is the file itself, not multipart, and its `Content-Type` must be `image/jpeg`, `image/png` or `image/webp`. The file is at most 5 MiB and at most 8000 pixels on a side and 16 megapixels. The API reads the bytes to know the format, so a file that is a valid image of one of the three formats is accepted under a wrong `Content-Type`, and it is stored with the type of its bytes. The stored file is the upload without its metadata, such as the place and the camera in EXIF, XMP, IPTC and comments, and without any bytes after the image. The picture itself is not encoded again, and the colour profile and the orientation are kept. It needs `catalogue.manage`, and a user who works in some outlets only gets 403 `E-180002`, because an item applies in every outlet. A content type that is not allowed answers 415 `E-210010`, a file over 5 MiB answers 413 `E-100006` (from 6 MiB up the proxy refuses it with a 413 that has no body, so a client checks the size before it sends), bytes that are not a readable image answer 400 `E-210011`, and an image that is too large answers 400 `E-210018`. The API takes 8 uploads at once, 2 of them from one user. One more waits up to 30 seconds for a place before its body is read, and then answers 503 `E-210019`: send it again. An unknown item answers 404 `E-210009`. The answer has `status` `processing`: a background job makes the thumbnails within a few minutes, and the photo is then `ready`, or `failed` when the file cannot be decoded, which says to upload another. The item reaches the tills with its thumbnails at their next pull after the job ends, and until then they keep the thumbnails of the earlier photo. A till that pulls the item before that for another reason, such as a new price or a full download, gets it with no thumbnails until the job ends. The file keeps a URL that never changes what it serves, and a new upload has new URLs. The photo that was replaced is deleted from the storage two hours later. When the photo storage is not set up or cannot take the file, the answer is 503 `E-210019` and nothing is stored. The write is recorded as `item_photo.upload`.",
    params(("itemId" = String, Path, format = "uuid", description = "The item.", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8f01")),
    request_body(
        description = "The image file, with its own `Content-Type`.",
        content(
            (ItemPhotoFile = "image/jpeg", example = json!("(the bytes of a JPEG file)")),
            (ItemPhotoFile = "image/png", example = json!("(the bytes of a PNG file)")),
            (ItemPhotoFile = "image/webp", example = json!("(the bytes of a WebP file)")),
        ),
    ),
    security(("session" = [], "csrf" = [])),
    responses(
        (status = OK, description = "The photo is stored and its thumbnails are being made.", body = ItemPhotoBody),
        (status = BAD_REQUEST, response = inline(UploadPhotoInvalid)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(TenantSettingWriteRefused)),
        (status = NOT_FOUND, response = inline(ItemMissing)),
        (status = PAYLOAD_TOO_LARGE, response = PayloadTooLarge),
        (status = UNSUPPORTED_MEDIA_TYPE, response = inline(PhotoTypeRefused)),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = inline(UploadPhotoUnavailable)),
    ),
)]
pub(super) async fn upload_item_photo(
    principal: Principal,
    State(database): State<Database>,
    State(storage): State<Option<PhotoStorage>>,
    State(room): State<UploadRoom>,
    Path(item_id): Path<String>,
    request: Request,
) -> Result<Json<ItemPhotoBody>, Response> {
    principal.require(Permission::CatalogueManage)?;
    principal.require_all_outlets()?;
    let item_id = path_uuid(&item_id, "itemId")?;
    let storage = storage.ok_or(ApiError::PhotoStorageUnavailable)?;
    ensure_declared_type(request.headers())?;
    // Taken before the body is read and held to the end of the request.
    let _place = room.take(principal.session.account_id).await?;
    let upload = read_body(request).await?;
    if upload.len() > MAX_FILE_BYTES {
        return Err(ApiError::PayloadTooLarge.into());
    }
    let format = inspect(&upload).map_err(|error| match error {
        InspectError::Unreadable => ApiError::PhotoUnreadable,
        InspectError::TooLarge => ApiError::PhotoTooLarge,
    })?;
    // The file is served on a public URL, so where and with what it was taken does not go with it.
    let bytes =
        Bytes::from(strip_metadata(&upload, format).map_err(|_| ApiError::PhotoUnreadable)?);
    // Not needed any more, and the calls to the database and the storage may take seconds.
    drop(upload);

    let tenant_id = principal.session.tenant_id;
    let upload_id = reserve_upload(&database, tenant_id, item_id).await?;
    let size_bytes = bytes.len();
    storage
        .put(
            &original_name(tenant_id, upload_id),
            format.content_type(),
            bytes,
        )
        .await
        .map_err(|error| {
            tracing::error!(%error, %tenant_id, %item_id, %upload_id, "the photo was not stored");
            ApiError::PhotoStorageUnavailable
        })?;
    let row = publish_upload(
        &database,
        &principal,
        item_id,
        upload_id,
        format.content_type(),
        size_bytes,
    )
    .await?;
    Ok(Json(ItemPhotoBody::new(
        view(&row, &storage.urls())?,
        Meta::default(),
    )))
}

// The first transaction names the upload before its file exists. If the process dies, or the
// second transaction fails, the cleanup job removes what the file left behind.
async fn reserve_upload(
    database: &Database,
    tenant_id: Uuid,
    item_id: Uuid,
) -> Result<Uuid, Response> {
    let tx = TenantTx::begin(database, tenant_id)
        .await
        .map_err(database_error)?;
    ensure_writable(&tx).await?;
    super::create::find_locked::<item::Entity>(&tx, item_id, false, ApiError::ItemNotFound).await?;
    let upload_id = queue_deletion(&tx, item_id, None)
        .insert(&tx)
        .await
        .map_err(database_error)?
        .upload_id;
    tx.commit().await.map_err(database_error)?;
    Ok(upload_id)
}

// The second transaction swaps the photo row for the new upload. It locks the item, then the photo
// row, as every writer of the photo does, so none can wait on the other.
async fn publish_upload(
    database: &Database,
    principal: &Principal,
    item_id: Uuid,
    upload_id: Uuid,
    content_type: &str,
    size_bytes: usize,
) -> Result<item_photo::Model, Response> {
    let tenant_id = principal.session.tenant_id;
    let tx = TenantTx::begin(database, tenant_id)
        .await
        .map_err(database_error)?;
    ensure_writable(&tx).await?;
    super::create::find_locked::<item::Entity>(&tx, item_id, true, ApiError::ItemNotFound).await?;
    let cleared = photo_blob_deletion::Entity::delete_by_id((tenant_id, upload_id))
        .exec(&tx)
        .await
        .map_err(database_error)?;
    if cleared.rows_affected != 1 {
        tracing::error!(%tenant_id, %upload_id, "the cleanup row of an upload is not there");
        return Err(ApiError::Internal.into());
    }
    let replaced = lock_photo(&tx, item_id).await?;
    if let Some(old) = &replaced {
        remove_photo(&tx, old).await?;
    }
    let row = item_photo::ActiveModel {
        tenant_id: Set(tenant_id),
        item_id: Set(item_id),
        upload_id: Set(upload_id),
        content_type: Set(content_type.to_owned()),
        ..Default::default()
    }
    .insert(&tx)
    .await
    .map_err(database_error)?;
    audit::record(
        &tx,
        principal.session.actor(),
        "item_photo.upload",
        "item",
        item_id,
        replaced.as_ref().map(summary),
        Some(json!({"contentType": row.content_type, "sizeBytes": size_bytes})),
    )
    .await
    .map_err(database_error)?;
    // No stamp: the tills keep the thumbnails of the replaced photo until the job makes the new
    // ones, and the replaced blobs wait out their grace for that.
    tx.commit().await.map_err(database_error)?;
    Ok(row)
}

// The photo row of the item, locked until commit.
async fn lock_photo(tx: &TenantTx, item_id: Uuid) -> Result<Option<item_photo::Model>, ApiError> {
    item_photo::Entity::find_by_id((tx.tenant_id(), item_id))
        .lock(LockType::Update)
        .one(tx)
        .await
        .map_err(database_error)
}

// The old row goes, and its blobs are queued: they are deleted after their grace.
async fn remove_photo(tx: &TenantTx, photo: &item_photo::Model) -> Result<(), ApiError> {
    item_photo::Entity::delete_by_id((tx.tenant_id(), photo.item_id))
        .exec(tx)
        .await
        .map_err(database_error)?;
    queue_deletion(tx, photo.item_id, Some(photo.upload_id))
        .insert(tx)
        .await
        .map_err(database_error)?;
    Ok(())
}

fn summary(photo: &item_photo::Model) -> serde_json::Value {
    json!({"contentType": photo.content_type, "status": photo.status})
}

#[utoipa::path(
    delete,
    path = "/items/{itemId}/photo",
    operation_id = "deleteItemPhoto",
    tag = super::CATALOGUE_TAG,
    summary = "Remove the photo of an item",
    description = "Removes the photo of the item. It needs `catalogue.manage`, and a user who works in some outlets only gets 403 `E-180002`, because an item applies in every outlet. It succeeds when the item has no photo, and then changes and records nothing. An unknown item answers 404 `E-210009`. The files are deleted from the storage two hours later by a background job. An item that is on sale reaches the tills without its thumbnails at their next pull. It works when the photo storage is not set up. The write is recorded as `item_photo.delete`.",
    params(("itemId" = String, Path, format = "uuid", description = "The item.", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8f01")),
    security(("session" = [], "csrf" = [])),
    responses(
        (status = OK, description = "The item has no photo.", body = EmptySuccessBody, example = EmptySuccessBody::ok),
        (status = BAD_REQUEST, response = inline(InvalidQueryRequest)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(TenantSettingWriteRefused)),
        (status = NOT_FOUND, response = inline(ItemMissing)),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn delete_item_photo(
    principal: Principal,
    State(database): State<Database>,
    Path(item_id): Path<String>,
) -> Result<Json<EmptySuccessBody>, Response> {
    principal.require(Permission::CatalogueManage)?;
    principal.require_all_outlets()?;
    let item_id = path_uuid(&item_id, "itemId")?;

    let tx = TenantTx::begin(&database, principal.session.tenant_id)
        .await
        .map_err(database_error)?;
    ensure_writable(&tx).await?;
    let row =
        super::create::find_locked::<item::Entity>(&tx, item_id, true, ApiError::ItemNotFound)
            .await?;
    if let Some(photo) = lock_photo(&tx, item_id).await? {
        remove_photo(&tx, &photo).await?;
        audit::record(
            &tx,
            principal.session.actor(),
            "item_photo.delete",
            "item",
            item_id,
            Some(summary(&photo)),
            None,
        )
        .await
        .map_err(database_error)?;
        // The tills may hold the thumbnails of this photo. An item that is not on sale is in no
        // copy of a device. The stamp is the last statement.
        if is_sellable(&row) {
            stamp_tenant_wide(&tx, SyncEntityType::Item, item_id, SyncChangeAction::Upsert)
                .await
                .map_err(database_error)?;
        }
    }
    tx.commit().await.map_err(database_error)?;
    Ok(Json(EmptySuccessBody::ok()))
}

/// How the thumbnail job ended for a photo.
pub(crate) enum PhotoOutcome {
    /// The thumbnails are written. The size is that of the photo after its orientation is applied.
    Ready {
        width: u32,
        height: u32,
    },
    Failed,
}

/// Records the end of the thumbnail job for an upload, and stamps the item so the tills pull the
/// thumbnails, or drop the ones of the photo it replaced. It writes nothing when the photo was
/// replaced, deleted or finished meanwhile: that upload's blobs are queued for deletion already.
/// The job is not a staff action, so no audit entry is written.
pub(crate) async fn finish_photo(
    database: &Database,
    tenant_id: Uuid,
    item_id: Uuid,
    upload_id: Uuid,
    outcome: PhotoOutcome,
) -> Result<(), DbErr> {
    let tx = TenantTx::begin(database, tenant_id).await?;
    // The item first, as every writer of the photo locks, so none can wait on the other.
    let Some(row) = item::Entity::find_by_id((tenant_id, item_id))
        .lock(LockType::NoKeyUpdate)
        .one(&tx)
        .await?
    else {
        return Ok(());
    };
    let Some(photo) = item_photo::Entity::find_by_id((tenant_id, item_id))
        .filter(item_photo::Column::UploadId.eq(upload_id))
        .filter(item_photo::Column::Status.eq(PhotoStatus::Processing.name()))
        .lock(LockType::Update)
        .one(&tx)
        .await?
    else {
        return Ok(());
    };
    let mut active = photo.into_active_model();
    match outcome {
        PhotoOutcome::Ready { width, height } => {
            active.status = Set(PhotoStatus::Ready.name().to_owned());
            active.width = Set(Some(width as i32));
            active.height = Set(Some(height as i32));
        }
        PhotoOutcome::Failed => active.status = Set(PhotoStatus::Failed.name().to_owned()),
    }
    active.update(&tx).await?;
    if is_sellable(&row) {
        stamp_tenant_wide(&tx, SyncEntityType::Item, item_id, SyncChangeAction::Upsert).await?;
    }
    tx.commit().await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn one_user_holds_two_places_and_everybody_eight() {
        let room = UploadRoom::with_wait(Duration::ZERO);
        let mut held = Vec::new();
        for user in 1..=4 {
            for _ in 0..UPLOADS_PER_USER {
                held.push(room.take(Uuid::from_u128(user)).await.ok().unwrap());
            }
            assert!(room.take(Uuid::from_u128(user)).await.is_err());
        }
        assert_eq!(held.len(), UPLOADS_AT_ONCE);
        assert!(room.take(Uuid::from_u128(5)).await.is_err());

        held.pop();
        held.push(room.take(Uuid::from_u128(5)).await.ok().unwrap());
        drop(held);
        drop(room.take(Uuid::from_u128(6)).await);
        assert_eq!(room.users.lock().unwrap().len(), 1);
        assert_eq!(room.places.available_permits(), UPLOADS_AT_ONCE);
    }
}
