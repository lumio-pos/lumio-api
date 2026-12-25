// `uploadItemPhoto`, `deleteItemPhoto`, the thumbnail job and the cleanup job, against a stand-in
// of the blob container (`tests/common/blob.rs`).

use std::{convert::Infallible, time::Duration};

use axum::{
    body::Body,
    http::{Method, Request, StatusCode, header},
};
use image::{ImageFormat, RgbImage};
use lumio_api::Runner;
use serde_json::{Value, json};
use tokio::{
    sync::mpsc::{UnboundedSender, unbounded_channel},
    task::JoinSet,
};
use tokio_stream::StreamExt;

use crate::common::{
    self, EMAIL, Reply, SignedIn, assert_error,
    blob::{BlobStandIn, SAS_SIGNATURE, encode, jpeg, png},
    capture_logs, denied,
    device::{KEY_A, Till},
    fixture::{Fixture, ITEMS, created, id, item, item_path, ok},
    out_of_scope, outcome,
};

const MANAGER_EMAIL: &str = "dewi@warungsiti.example";
const CASHIER_EMAIL: &str = "agus@warungsiti.example";

fn photo_path(number: u32) -> String {
    format!("{}/photo", item_path(number))
}

fn dimensions(bytes: &[u8]) -> (u32, u32) {
    let image = image::load_from_memory_with_format(bytes, ImageFormat::Jpeg).unwrap();
    (image.width(), image.height())
}

struct Shop {
    f: Fixture,
    blob: BlobStandIn,
    owner: SignedIn,
    tenant: String,
}

impl Shop {
    // A business with one outlet and the item 201, behind an app that stores photos.
    async fn open() -> Self {
        let blob = BlobStandIn::start().await;
        let mut f = Fixture::signed_up().await.with_photos(blob.storage());
        let owner = f.sign_in(EMAIL).await;
        f.add_outlet(&owner, 1, "Kedai 1").await;
        created(&f.post(ITEMS, &owner, &item(201, "Tea")).await);
        let tenant = f.tenant().await;
        Self {
            f,
            blob,
            owner,
            tenant,
        }
    }

    async fn upload(&self, number: u32, content_type: &str, bytes: Vec<u8>) -> Reply {
        self.f
            .put_file(&photo_path(number), &self.owner, Some(content_type), bytes)
            .await
    }

    async fn item(&self, number: u32) -> Value {
        ok(&self.f.get(&item_path(number), &self.owner).await).clone()
    }

    // Runs the photo jobs, and the purge, once. The rows of the job `name` that was due.
    async fn run_jobs(&self, name: &str) -> Result<i64, String> {
        let mut runner = Runner::purge(self.f.db.database()).with_photos(self.blob.storage());
        let mut rows = None;
        for report in runner.run_once().await {
            if report.name != name {
                continue;
            }
            rows = Some(outcome(report));
        }
        rows.expect("the job did not run")
    }

    async fn make_thumbnails(&self) -> i64 {
        self.run_jobs("make_photo_thumbnails").await.unwrap()
    }

    // Makes every pending deletion due, then runs the cleanup job.
    async fn clean_up(&mut self) -> i64 {
        self.f
            .run("update photo_blob_deletion set due_at = now() - interval '1 minute'")
            .await;
        self.run_jobs("delete_photo_blobs").await.unwrap()
    }

    async fn upload_id(&mut self) -> String {
        self.f
            .scalar("select upload_id::text from item_photo")
            .await
    }

    async fn status(&mut self) -> String {
        self.f.scalar("select status from item_photo").await
    }

    async fn version(&mut self) -> i64 {
        let tenant = self.tenant.clone();
        self.f.version(&tenant).await
    }

    fn url(&self, upload: &str, name: &str) -> String {
        format!(
            "{}/{}/{upload}/{name}",
            self.blob.container_url, self.tenant
        )
    }

    fn blob_name(&self, upload: &str, name: &str) -> String {
        format!("{}/{upload}/{name}", self.tenant)
    }

    async fn till(&self) -> Till {
        self.f.till(&self.owner, 1, &KEY_A).await
    }
}

// The item record of a pull of changes after `cursor`, if it has one, and the next cursor.
async fn pulled_item(shop: &Shop, till: &Till, cursor: &str) -> (Option<Value>, String) {
    let reply = shop.f.pull(till, Some(cursor), 500).await;
    let result = ok(&reply);
    let item = result["changes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|change| change["entity"] == "item")
        .map(|change| change["item"].clone());
    (item, result["nextCursor"].as_str().unwrap().to_owned())
}

#[tokio::test]
async fn an_upload_is_stored_at_once_and_the_job_makes_the_thumbnails_the_tills_pull() {
    let mut shop = Shop::open().await;
    let till = shop.till().await;
    let reply = shop.f.pull(&till, None, 500).await;
    let cursor = ok(&reply)["nextCursor"].as_str().unwrap().to_owned();
    let before = shop.item(201).await;
    assert_eq!(before["photo"], Value::Null);
    let version = shop.version().await;

    let reply = shop.upload(201, "image/png", png(640, 480)).await;
    let photo = ok(&reply);
    let upload = shop.upload_id().await;
    assert_eq!(photo["status"], "processing");
    assert_eq!(photo["thumbnails"], json!([]));
    assert_eq!(photo["originalUrl"], shop.url(&upload, "original"));
    let original = shop.blob.get(&shop.blob_name(&upload, "original")).unwrap();
    assert_eq!(original.content_type, "image/png");
    assert_eq!(
        original.cache_control,
        "public, max-age=31536000, immutable"
    );
    assert_eq!(shop.blob.names().len(), 1);
    assert_eq!(shop.f.audit_entries("item_photo.upload").await, 1);
    // Neither the upload nor the item record moves a till: the thumbnails are not there yet.
    assert_eq!(shop.version().await, version);
    assert_eq!(shop.item(201).await["updatedAt"], before["updatedAt"]);
    assert_eq!(shop.item(201).await["photo"]["status"], "processing");
    assert_eq!(pulled_item(&shop, &till, &cursor).await.0, None);
    assert_eq!(shop.f.count("photo_blob_deletion").await, 0);

    assert_eq!(shop.make_thumbnails().await, 1);
    assert_eq!(shop.status().await, "ready");
    let small = shop.blob.get(&shop.blob_name(&upload, "160.jpg")).unwrap();
    let large = shop.blob.get(&shop.blob_name(&upload, "320.jpg")).unwrap();
    assert_eq!(small.content_type, "image/jpeg");
    assert_eq!(dimensions(&small.bytes), (160, 120));
    assert_eq!(dimensions(&large.bytes), (320, 240));
    let expected = json!([
        {"width": 160, "height": 120, "url": shop.url(&upload, "160.jpg")},
        {"width": 320, "height": 240, "url": shop.url(&upload, "320.jpg")},
    ]);
    let ready = shop.item(201).await;
    assert_eq!(ready["photo"]["status"], "ready");
    assert_eq!(ready["photo"]["thumbnails"], expected);
    assert_eq!(ready["photo"]["updatedAt"], photo["updatedAt"]);
    assert_eq!(ready["updatedAt"], before["updatedAt"]);

    // The end of the job is the stamp that sends the thumbnails to the tills.
    assert_eq!(shop.version().await, version + 1);
    let (pulled, _) = pulled_item(&shop, &till, &cursor).await;
    assert_eq!(pulled.unwrap()["thumbnails"], expected);
    let reply = shop.f.pull(&till, None, 500).await;
    let full = ok(&reply)["changes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|change| change["entity"] == "item")
        .unwrap()["item"]
        .clone();
    assert_eq!(full["thumbnails"], expected);

    // A second run finds nothing to do.
    assert_eq!(shop.make_thumbnails().await, 0);
    assert_eq!(shop.version().await, version + 1);
    assert_eq!(shop.blob.names().len(), 3);
}

#[tokio::test]
async fn a_thumbnail_is_never_larger_than_the_photo_and_keeps_its_proportions() {
    let mut shop = Shop::open().await;
    ok(&shop.upload(201, "image/png", png(100, 40)).await);
    shop.make_thumbnails().await;
    let upload = shop.upload_id().await;
    assert_eq!(
        shop.item(201).await["photo"]["thumbnails"],
        json!([
            {"width": 100, "height": 40, "url": shop.url(&upload, "160.jpg")},
            {"width": 100, "height": 40, "url": shop.url(&upload, "320.jpg")},
        ])
    );
    let stored = shop.blob.get(&shop.blob_name(&upload, "160.jpg")).unwrap();
    assert_eq!(dimensions(&stored.bytes), (100, 40));
}

#[tokio::test]
async fn the_type_of_the_bytes_is_stored_not_the_type_the_client_declared() {
    let mut shop = Shop::open().await;
    ok(&shop.upload(201, "image/png", jpeg(64, 48)).await);
    let upload = shop.upload_id().await;
    let original = shop.blob.get(&shop.blob_name(&upload, "original")).unwrap();
    assert_eq!(original.content_type, "image/jpeg");
    let stored: String = shop.f.scalar("select content_type from item_photo").await;
    assert_eq!(stored, "image/jpeg");
    shop.make_thumbnails().await;
    assert_eq!(shop.status().await, "ready");
}

#[tokio::test]
async fn a_file_that_cannot_be_a_photo_is_refused_and_nothing_is_stored() {
    let mut shop = Shop::open().await;
    fn refused(shop: &Shop, reply: &Reply, status: StatusCode, code: &str, field: &str) {
        assert_error(reply, status, code, field);
        assert!(shop.blob.requests().is_empty());
    }

    let reply = shop
        .upload(201, "image/png", b"just some text".to_vec())
        .await;
    refused(&shop, &reply, StatusCode::BAD_REQUEST, "E-210011", "_root");
    let reply = shop.upload(201, "image/png", Vec::new()).await;
    refused(&shop, &reply, StatusCode::BAD_REQUEST, "E-210011", "_root");

    let reply = shop.upload(201, "text/plain", png(32, 32)).await;
    refused(
        &shop,
        &reply,
        StatusCode::UNSUPPORTED_MEDIA_TYPE,
        "E-210010",
        "content-type",
    );
    let reply = shop.upload(201, "image/gif", png(32, 32)).await;
    refused(
        &shop,
        &reply,
        StatusCode::UNSUPPORTED_MEDIA_TYPE,
        "E-210010",
        "content-type",
    );
    let reply = shop
        .f
        .put_file(&photo_path(201), &shop.owner, None, png(32, 32))
        .await;
    refused(
        &shop,
        &reply,
        StatusCode::UNSUPPORTED_MEDIA_TYPE,
        "E-210010",
        "content-type",
    );

    // Over 5 MiB by one byte, and over the 6 MiB the route reads.
    let mut big = png(32, 32);
    big.resize(5 * 1024 * 1024 + 1, 0);
    let reply = shop.upload(201, "image/png", big).await;
    refused(
        &shop,
        &reply,
        StatusCode::PAYLOAD_TOO_LARGE,
        "E-100006",
        "_root",
    );
    let reply = shop
        .upload(201, "image/png", vec![0; 7 * 1024 * 1024])
        .await;
    refused(
        &shop,
        &reply,
        StatusCode::PAYLOAD_TOO_LARGE,
        "E-100006",
        "_root",
    );

    assert_eq!(shop.f.count("item_photo").await, 0);
    assert_eq!(shop.f.count("photo_blob_deletion").await, 0);
    assert_eq!(shop.f.audit_entries("item_photo.upload").await, 0);

    // Exactly 5 MiB is stored.
    let mut full = png(32, 32);
    full.resize(5 * 1024 * 1024, 0);
    ok(&shop.upload(201, "image/png", full).await);
}

#[tokio::test]
async fn the_stored_file_has_no_metadata_and_nothing_behind_the_image() {
    const PLACE: &[u8] = b"GPS -0.502106, 117.153709";
    let mut shop = Shop::open().await;
    // An EXIF segment that turns the picture a quarter and names a place, and the place again
    // behind the end of the image.
    let exif = [
        b"Exif\0\0II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x06\0\0\0\0\0\0\0".as_slice(),
        PLACE,
    ]
    .concat();
    let mut bytes = jpeg(640, 320);
    let mut segment = vec![0xff, 0xe1];
    segment.extend_from_slice(&(exif.len() as u16 + 2).to_be_bytes());
    segment.extend(exif);
    bytes.splice(2..2, segment);
    bytes.extend_from_slice(PLACE);

    ok(&shop.upload(201, "image/jpeg", bytes).await);
    let upload = shop.upload_id().await;
    let stored = shop.blob.get(&shop.blob_name(&upload, "original")).unwrap();
    assert!(!stored.bytes.windows(PLACE.len()).any(|part| part == PLACE));
    let (_, after) = shop.f.audit_values("item_photo.upload").await;
    assert_eq!(after.unwrap()["sizeBytes"], stored.bytes.len());

    // The orientation is kept, so the thumbnail is upright.
    shop.make_thumbnails().await;
    let thumbnail = shop.blob.get(&shop.blob_name(&upload, "160.jpg")).unwrap();
    assert_eq!(dimensions(&thumbnail.bytes), (160, 320));
}

#[tokio::test]
async fn an_image_over_the_pixel_limits_is_refused_before_it_is_decoded() {
    let shop = Shop::open().await;
    // 20000 pixels wide is over 8000 on a side, and 5000 by 3400 is over 16,777,216 pixels.
    for (width, height) in [(20000, 1), (1, 9000), (5000, 3400)] {
        // A blank picture, so the file is small and only its size in pixels is wrong.
        let bytes = encode(&RgbImage::new(width, height), ImageFormat::Png);
        let reply = shop.upload(201, "image/png", bytes).await;
        assert_error(&reply, StatusCode::BAD_REQUEST, "E-210018", "_root");
    }
    assert!(shop.blob.requests().is_empty());
}

#[tokio::test]
async fn a_replaced_photo_keeps_its_files_for_two_hours_and_never_reaches_a_till() {
    let mut shop = Shop::open().await;
    ok(&shop.upload(201, "image/png", png(640, 480)).await);
    let first = shop.upload_id().await;
    shop.make_thumbnails().await;
    assert_eq!(shop.blob.names().len(), 3);
    let version = shop.version().await;

    // The second upload replaces the first before its thumbnails of the second exist.
    ok(&shop.upload(201, "image/jpeg", jpeg(400, 400)).await);
    let second = shop.upload_id().await;
    assert_ne!(first, second);
    assert_eq!(shop.f.count("item_photo").await, 1);
    assert_eq!(shop.status().await, "processing");
    assert_eq!(shop.version().await, version);
    assert_eq!(shop.item(201).await["photo"]["thumbnails"], json!([]));
    assert_eq!(shop.blob.names().len(), 4);
    assert_eq!(shop.f.count("photo_blob_deletion").await, 1);

    // Before the grace is over the cleanup removes nothing. The same run makes the new thumbnails,
    // because the runner runs every job that is due.
    assert_eq!(shop.run_jobs("delete_photo_blobs").await, Ok(0));
    assert_eq!(shop.blob.names().len(), 6);
    assert_eq!(shop.status().await, "ready");
    assert_eq!(shop.version().await, version + 1);
    assert_eq!(shop.clean_up().await, 1);
    let mut left = shop.blob.names();
    left.sort();
    let mut expected = vec![
        shop.blob_name(&second, "160.jpg"),
        shop.blob_name(&second, "320.jpg"),
        shop.blob_name(&second, "original"),
    ];
    expected.sort();
    assert_eq!(left, expected);
    assert_eq!(shop.f.count("photo_blob_deletion").await, 0);
    assert_eq!(shop.f.audit_entries("item_photo.upload").await, 2);
    let (before, _) = shop.f.audit_values("item_photo.upload").await;
    assert_eq!(before.unwrap()["status"], "ready");
}

#[tokio::test]
async fn a_photo_replaced_while_it_is_processing_is_never_made_into_thumbnails() {
    let mut shop = Shop::open().await;
    ok(&shop.upload(201, "image/png", png(640, 480)).await);
    let first = shop.upload_id().await;
    ok(&shop.upload(201, "image/png", png(320, 240)).await);
    let second = shop.upload_id().await;

    assert_eq!(shop.make_thumbnails().await, 1);
    assert_eq!(shop.clean_up().await, 1);
    assert_eq!(shop.upload_id().await, second);
    assert!(
        shop.blob.names().iter().all(|name| !name.contains(&first)),
        "{:?}",
        shop.blob.names()
    );
    assert_eq!(shop.blob.names().len(), 3);
}

#[tokio::test]
async fn deleting_a_photo_stamps_the_item_once_and_removes_the_files_after_the_grace() {
    let mut shop = Shop::open().await;
    ok(&shop.upload(201, "image/png", png(640, 480)).await);
    shop.make_thumbnails().await;
    let version = shop.version().await;

    let reply = shop.f.delete(&photo_path(201), &shop.owner).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert_eq!(shop.item(201).await["photo"], Value::Null);
    assert_eq!(shop.f.count("item_photo").await, 0);
    assert_eq!(shop.version().await, version + 1);
    assert_eq!(shop.f.audit_entries("item_photo.delete").await, 1);
    assert_eq!(shop.blob.names().len(), 3);
    assert_eq!(shop.clean_up().await, 1);
    assert!(shop.blob.names().is_empty());

    // An item that has no photo: the same answer, and no audit entry and no stamp.
    let reply = shop.f.delete(&photo_path(201), &shop.owner).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert_eq!(shop.f.audit_entries("item_photo.delete").await, 1);
    assert_eq!(shop.version().await, version + 1);
    assert_error(
        &shop.f.delete(&photo_path(999), &shop.owner).await,
        StatusCode::NOT_FOUND,
        "E-210009",
        "_root",
    );
}

#[tokio::test]
async fn an_item_that_is_not_on_sale_is_not_stamped_by_its_photo() {
    let mut shop = Shop::open().await;
    ok(&shop.upload(201, "image/png", png(64, 64)).await);
    let mut archived = item(201, "Tea");
    archived["isActive"] = json!(false);
    ok(&shop
        .f
        .put(
            &item_path(201),
            &shop.owner,
            &common::fixture::replace_of(&archived),
        )
        .await);
    let version = shop.version().await;
    shop.make_thumbnails().await;
    assert_eq!(shop.status().await, "ready");
    assert_eq!(shop.version().await, version);
    ok(&shop.f.delete(&photo_path(201), &shop.owner).await);
    assert_eq!(shop.version().await, version);
}

// An upload that sends nothing and says on `reading` when the API starts to read it.
fn stalled_upload(owner: &SignedIn, reading: &UnboundedSender<()>) -> Request<Body> {
    let reading = reading.clone();
    let chunks = tokio_stream::iter(std::iter::once(()).map(move |()| {
        reading.send(()).unwrap();
        Ok::<_, Infallible>(Vec::new())
    }));
    Request::put(photo_path(201))
        .header(header::COOKIE, &owner.cookie)
        .header("x-csrf-token", &owner.csrf)
        .header(header::CONTENT_TYPE, "image/png")
        .body(Body::from_stream(chunks.chain(tokio_stream::pending())))
        .unwrap()
}

#[tokio::test]
async fn a_user_with_many_uploads_shuts_nobody_out_and_a_place_comes_free() {
    let mut shop = Shop::open().await;
    let manager = shop.f.add_staff(MANAGER_EMAIL, "Manager", &[]).await;
    let third = shop
        .f
        .add_staff("rina@warungsiti.example", "Manager", &[])
        .await;
    let (reading, mut read) = unbounded_channel();
    let mut held = JoinSet::new();
    let mut hold = |who: &SignedIn| {
        let (app, request) = (shop.f.app.clone(), stalled_upload(who, &reading));
        held.spawn(async move { common::send(&app, request).await })
    };
    let mut of_owner = Vec::new();
    for _ in 0..4 {
        of_owner.push(hold(&shop.owner));
        read.recv().await.unwrap();
    }

    let refused = async |who: &SignedIn| {
        let request = stalled_upload(who, &reading);
        let reply =
            tokio::time::timeout(Duration::from_secs(10), common::send(&shop.f.app, request))
                .await
                .expect("a refusal does not read the body");
        assert_error(&reply, StatusCode::SERVICE_UNAVAILABLE, "E-210019", "_root");
        assert_eq!(reply.headers[header::RETRY_AFTER], "5");
    };
    refused(&shop.owner).await;

    // The others of the shop still have two places, and then the shop has all of its six.
    for _ in 0..2 {
        hold(&manager);
        read.recv().await.unwrap();
    }
    refused(&third).await;
    assert!(read.try_recv().is_err(), "a refused upload was read");

    // An upload that ends in the middle gives its place back.
    of_owner.remove(0).abort();
    while held.join_next().await.unwrap().is_ok() {}
    let file = png(64, 64);
    let path = photo_path(201);
    ok(&shop
        .f
        .put_file(&path, &third, Some("image/png"), file)
        .await);
}

#[tokio::test]
async fn without_photo_storage_an_upload_answers_503_and_a_delete_still_works() {
    let mut shop = Shop::open().await;
    ok(&shop.upload(201, "image/png", png(64, 64)).await);

    shop.f.app = common::app(shop.f.db.database());
    assert_error(
        &shop.upload(201, "image/png", png(64, 64)).await,
        StatusCode::SERVICE_UNAVAILABLE,
        "E-210019",
        "_root",
    );
    // No URL can be built, so the photo is not shown, and a list does not fail either.
    assert_eq!(shop.item(201).await["photo"], Value::Null);
    let list = ok(&shop.f.get(ITEMS, &shop.owner).await).clone();
    assert_eq!(list[0]["photo"], Value::Null);
    let reply = shop.f.delete(&photo_path(201), &shop.owner).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert_eq!(shop.f.count("item_photo").await, 0);
    assert_eq!(shop.f.count("photo_blob_deletion").await, 1);
}

#[tokio::test]
async fn an_upload_the_storage_refuses_leaves_no_photo_and_its_cleanup_row_is_removed_later() {
    let (logs, _guard) = capture_logs();
    let mut shop = Shop::open().await;
    shop.blob
        .fail(Method::PUT, Some(StatusCode::INTERNAL_SERVER_ERROR));
    let reply = shop.upload(201, "image/png", png(64, 64)).await;
    assert_error(&reply, StatusCode::SERVICE_UNAVAILABLE, "E-210019", "_root");
    // The cause raises the alert, although the answer itself is only a warning.
    let cause = logs
        .text()
        .lines()
        .find(|line| line.contains("the photo was not stored"))
        .unwrap()
        .to_owned();
    assert!(cause.contains(r#""level":"ERROR""#), "{cause}");
    assert_eq!(shop.f.count("item_photo").await, 0);
    assert_eq!(shop.f.audit_entries("item_photo.upload").await, 0);
    assert_eq!(shop.item(201).await["photo"], Value::Null);
    // The intent row is committed before the file is sent, so the cleanup finds what a crash left.
    assert_eq!(shop.f.count("photo_blob_deletion").await, 1);

    shop.blob.fail(Method::PUT, None);
    assert_eq!(shop.clean_up().await, 1);
    assert_eq!(shop.f.count("photo_blob_deletion").await, 0);
    // Three names are deleted for the upload, and the ones that were never written are 404.
    assert_eq!(shop.blob.count(Method::DELETE), 3);
}

#[tokio::test]
async fn a_storage_that_cannot_be_reached_keeps_the_photo_processing_and_the_job_tries_again() {
    let mut shop = Shop::open().await;
    ok(&shop.upload(201, "image/png", png(64, 64)).await);
    let version = shop.version().await;

    shop.blob
        .fail(Method::GET, Some(StatusCode::SERVICE_UNAVAILABLE));
    assert!(shop.run_jobs("make_photo_thumbnails").await.is_err());
    assert_eq!(shop.status().await, "processing");
    let attempts: i16 = shop.f.scalar("select attempts from item_photo").await;
    assert_eq!(attempts, 1);
    assert_eq!(shop.version().await, version);
    // The first wait is 1 minute.
    let wait: f64 = shop
        .f
        .scalar::<f64>("select extract(epoch from next_attempt_at - now())::float8 from item_photo")
        .await;
    assert!((30.0..=60.0).contains(&wait), "{wait}");

    // The claim has set the wait, so the next run has nothing due.
    shop.blob.fail(Method::GET, None);
    assert_eq!(shop.make_thumbnails().await, 0);
    shop.f
        .run("update item_photo set next_attempt_at = now() - interval '1 second'")
        .await;
    assert_eq!(shop.make_thumbnails().await, 1);
    assert_eq!(shop.status().await, "ready");
    assert_eq!(shop.version().await, version + 1);
}

#[tokio::test]
async fn a_photo_that_cannot_be_decoded_ends_failed_and_the_tills_are_told() {
    let mut shop = Shop::open().await;
    let till = shop.till().await;
    let reply = shop.f.pull(&till, None, 500).await;
    let cursor = ok(&reply)["nextCursor"].as_str().unwrap().to_owned();
    let bytes = png(300, 300);
    let version = shop.version().await;

    ok(&shop
        .upload(201, "image/png", bytes[..bytes.len() / 2].to_vec())
        .await);
    assert_eq!(shop.make_thumbnails().await, 1);
    assert_eq!(shop.status().await, "failed");
    let item = shop.item(201).await;
    assert_eq!(item["photo"]["status"], "failed");
    assert_eq!(item["photo"]["thumbnails"], json!([]));
    assert_eq!(shop.version().await, version + 1);
    let (pulled, _) = pulled_item(&shop, &till, &cursor).await;
    assert_eq!(pulled.unwrap()["thumbnails"], json!([]));
    // A failed photo is not claimed again.
    assert_eq!(shop.make_thumbnails().await, 0);
    // Uploading another file replaces it.
    ok(&shop.upload(201, "image/png", png(64, 64)).await);
    shop.make_thumbnails().await;
    assert_eq!(shop.status().await, "ready");
}

#[tokio::test]
async fn a_photo_whose_file_is_gone_ends_failed() {
    let mut shop = Shop::open().await;
    ok(&shop.upload(201, "image/png", png(64, 64)).await);
    // The file is gone behind the API's back: the stand-in answers 404 to a read.
    shop.blob.fail(Method::GET, Some(StatusCode::NOT_FOUND));
    assert_eq!(shop.make_thumbnails().await, 1);
    assert_eq!(shop.status().await, "failed");
}

#[tokio::test]
async fn a_photo_is_written_by_a_manager_who_works_in_every_outlet_and_nobody_else() {
    let mut shop = Shop::open().await;
    shop.f.add_outlet(&shop.owner, 2, "Kedai 2").await;
    let scoped = shop
        .f
        .add_staff(MANAGER_EMAIL, "Manager", &[id(1).as_str()])
        .await;
    let manager = shop
        .f
        .add_staff("rina@warungsiti.example", "Manager", &[])
        .await;
    let cashier = shop.f.add_staff(CASHIER_EMAIL, "Cashier", &[]).await;

    async fn file(shop: &Shop, who: &SignedIn) -> Reply {
        shop.f
            .put_file(&photo_path(201), who, Some("image/png"), png(32, 32))
            .await
    }
    denied(&file(&shop, &cashier).await);
    out_of_scope(&file(&shop, &scoped).await);
    denied(&shop.f.delete(&photo_path(201), &cashier).await);
    out_of_scope(&shop.f.delete(&photo_path(201), &scoped).await);
    assert!(shop.blob.requests().is_empty());
    assert_eq!(shop.f.count("item_photo").await, 0);

    ok(&file(&shop, &manager).await);
    assert_eq!(shop.f.count("item_photo").await, 1);

    // Not signed in: no file is read.
    let reply = common::send(
        &shop.f.app,
        axum::http::Request::builder()
            .method(Method::PUT)
            .uri(photo_path(201))
            .header("content-type", "image/png")
            .body(axum::body::Body::from(png(32, 32)))
            .unwrap(),
    )
    .await;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn an_unknown_item_and_a_tenant_in_read_only_get_no_blob_call() {
    let mut shop = Shop::open().await;
    assert_error(
        &shop.upload(999, "image/png", png(32, 32)).await,
        StatusCode::NOT_FOUND,
        "E-210009",
        "_root",
    );
    assert!(shop.blob.requests().is_empty());
    assert_eq!(shop.f.count("photo_blob_deletion").await, 0);

    shop.f
        .run("update subscription set trial_ends_at = now() - interval '8 days'")
        .await;
    let refused = |reply: &Reply| assert_error(reply, StatusCode::FORBIDDEN, "E-100010", "_root");
    refused(&shop.upload(201, "image/png", png(32, 32)).await);
    refused(&shop.f.delete(&photo_path(201), &shop.owner).await);
    assert!(shop.blob.requests().is_empty());
    assert_eq!(shop.f.count("photo_blob_deletion").await, 0);
    assert_eq!(shop.f.audit_entries("item_photo.upload").await, 0);
    // Reads stay open.
    assert_eq!(shop.item(201).await["photo"], Value::Null);
}

#[tokio::test]
async fn the_signature_goes_only_in_the_requests_to_the_storage() {
    let (logs, _guard) = capture_logs();
    let mut shop = Shop::open().await;
    let upload = ok(&shop.upload(201, "image/png", png(64, 64)).await).clone();
    shop.make_thumbnails().await;
    shop.blob.fail(Method::PUT, Some(StatusCode::FORBIDDEN));
    let refused = shop.upload(201, "image/png", png(64, 64)).await;
    assert_eq!(refused.status, StatusCode::SERVICE_UNAVAILABLE);
    shop.blob.fail(Method::PUT, None);
    shop.clean_up().await;

    assert!(logs.text().contains("/items/{itemId}/photo"));
    for text in [
        upload.to_string(),
        refused.body.to_string(),
        shop.item(201).await.to_string(),
        ok(&shop.f.get(ITEMS, &shop.owner).await).to_string(),
        logs.text(),
    ] {
        assert!(!text.contains(SAS_SIGNATURE), "{text}");
    }
    let requests = shop.blob.requests();
    assert!(!requests.is_empty());
    assert!(
        requests
            .iter()
            .all(|request| request.query.contains(SAS_SIGNATURE)),
        "{requests:?}"
    );
}

#[tokio::test]
async fn a_photo_replaced_while_the_job_reads_it_gets_its_own_thumbnails_and_nothing_of_the_old_one()
 {
    let mut shop = Shop::open().await;
    ok(&shop.upload(201, "image/png", png(640, 480)).await);
    let first = shop.upload_id().await;
    let version = shop.version().await;

    // The job has claimed the first upload and waits for its file when the second one replaces it.
    let gate = shop.blob.gate_next_get();
    let job = shop.run_jobs("make_photo_thumbnails");
    let rival = async {
        gate.arrived().await;
        let reply = shop.upload(201, "image/png", png(100, 100)).await;
        gate.release();
        reply
    };
    let (rows, reply) = tokio::join!(job, rival);
    ok(&reply);
    // The first claim ends without a write, and the same run then makes the second photo.
    assert_eq!(rows, Ok(2));
    let second = shop.upload_id().await;
    assert_ne!(first, second);
    assert_eq!(shop.status().await, "ready");
    // Only the thumbnails of the second photo reach the item, and one stamp says so.
    assert_eq!(
        shop.item(201).await["photo"]["thumbnails"],
        json!([
            {"width": 100, "height": 100, "url": shop.url(&second, "160.jpg")},
            {"width": 100, "height": 100, "url": shop.url(&second, "320.jpg")},
        ])
    );
    assert_eq!(shop.version().await, version + 1);
    // The files the job wrote for the first upload are queued with it and deleted later.
    assert_eq!(shop.clean_up().await, 1);
    assert!(
        shop.blob.names().iter().all(|name| !name.contains(&first)),
        "{:?}",
        shop.blob.names()
    );
}

#[tokio::test]
async fn a_photo_deleted_while_the_job_reads_it_is_not_brought_back() {
    let mut shop = Shop::open().await;
    ok(&shop.upload(201, "image/png", png(640, 480)).await);
    let version = shop.version().await;

    let gate = shop.blob.gate_next_get();
    let job = shop.run_jobs("make_photo_thumbnails");
    let rival = async {
        gate.arrived().await;
        let reply = shop.f.delete(&photo_path(201), &shop.owner).await;
        gate.release();
        reply
    };
    let (rows, reply) = tokio::join!(job, rival);
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert_eq!(rows, Ok(1));
    assert_eq!(shop.f.count("item_photo").await, 0);
    assert_eq!(shop.item(201).await["photo"], Value::Null);
    // The stamp is the delete's own, and the job added none.
    assert_eq!(shop.version().await, version + 1);
}

#[tokio::test]
async fn a_photo_the_storage_failed_on_every_try_ends_failed_without_a_read() {
    let mut shop = Shop::open().await;
    ok(&shop.upload(201, "image/png", png(64, 64)).await);
    let version = shop.version().await;
    // The claim counts the seventh try, which is the one that gives up.
    shop.f
        .run("update item_photo set attempts = 6, next_attempt_at = now()")
        .await;
    assert_eq!(shop.make_thumbnails().await, 1);
    assert_eq!(shop.status().await, "failed");
    assert_eq!(shop.blob.count(Method::GET), 0);
    assert_eq!(shop.version().await, version + 1);

    // The sixth try still reads.
    ok(&shop.upload(201, "image/png", png(64, 64)).await);
    shop.f
        .run("update item_photo set attempts = 5, next_attempt_at = now()")
        .await;
    assert_eq!(shop.make_thumbnails().await, 1);
    assert_eq!(shop.status().await, "ready");
    assert_eq!(shop.blob.count(Method::GET), 1);
}

#[tokio::test]
async fn a_file_the_storage_will_not_delete_does_not_block_the_ones_after_it() {
    let mut shop = Shop::open().await;
    for size in [32, 48, 64] {
        ok(&shop.upload(201, "image/png", png(size, size)).await);
    }
    let kept = shop.upload_id().await;
    let queued: Vec<String> =
        sqlx::query_scalar("select upload_id::text from photo_blob_deletion order by upload_id")
            .fetch_all(&mut shop.f.superuser)
            .await
            .unwrap();
    assert_eq!(queued.len(), 2);
    // The oldest due row answers 409, as a file under a lease or a legal hold does.
    shop.f
        .run(&format!(
            "update photo_blob_deletion set due_at = now() - interval '3 hours'
             where upload_id = '{}'",
            queued[0]
        ))
        .await;
    shop.f
        .run(&format!(
            "update photo_blob_deletion set due_at = now() - interval '2 hours'
             where upload_id = '{}'",
            queued[1]
        ))
        .await;
    shop.blob
        .fail_names(Method::DELETE, &queued[0], StatusCode::CONFLICT);

    assert_eq!(shop.run_jobs("delete_photo_blobs").await, Ok(1));
    assert_eq!(shop.f.count("photo_blob_deletion").await, 1);
    let left = shop.blob.names();
    assert!(
        left.iter().any(|name| name.contains(&queued[0])),
        "{left:?}"
    );
    assert!(
        left.iter().all(|name| !name.contains(&queued[1])),
        "{left:?}"
    );
    assert!(left.iter().any(|name| name.contains(&kept)), "{left:?}");
}
