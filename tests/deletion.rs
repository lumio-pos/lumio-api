// The deletion of a lapsed tenant (`docs/contract/billing.md`, "Data retention"): the job
// `delete_lapsed_tenants`, against a stand-in of the blob container (`tests/common/blob.rs`). The
// database decides what is due with its own clock, so a test moves the subscription of a tenant,
// not the clock. No row can be 12 months past the floor of its dates before 8 January 2027, so the
// floor is lifted in the database of each test.

use std::{collections::BTreeMap, io::Cursor, time::Duration};

use axum::http::{Method, StatusCode};
use image::{ImageFormat, Rgb, RgbImage};
use lumio_api::{
    JobOutcome, Runner,
    db::operator::{MarkInvoicePaid, MarkPaidError, mark_invoice_paid},
    sync_invoices,
};
use sea_orm::prelude::TimeDateTimeWithTimeZone;
use serde_json::Value;

mod common;
use common::{
    EMAIL, SignedIn, billing,
    blob::BlobStandIn,
    device::KEY_A,
    fixture::{Fixture, ITEMS, created, item, item_path, ok},
    sign_up,
};

const OTHER_EMAIL: &str = "budi@kopibudi.example";
const SUBSCRIPTION: &str = "/api/subscription";
const KEPT_TABLES: [&str; 3] = ["invoice", "invoice_line", "platform_audit"];

fn png() -> Vec<u8> {
    let image = RgbImage::from_fn(64, 48, |x, y| Rgb([(x * 4) as u8, (y * 5) as u8, 90]));
    let mut bytes = Cursor::new(Vec::new());
    image.write_to(&mut bytes, ImageFormat::Png).unwrap();
    bytes.into_inner()
}

// Creates the item the first time, then uploads a photo of it and runs the thumbnail job.
async fn add_photo(f: &mut Fixture, blob: &BlobStandIn, who: &SignedIn, number: u32) {
    let path = item_path(number);
    if f.get(&path, who).await.status != StatusCode::OK {
        created(&f.post(ITEMS, who, &item(number, "Tea")).await);
    }
    let reply = f
        .put_file(&format!("{path}/photo"), who, Some("image/png"), png())
        .await;
    ok(&reply);
    let mut runner = Runner::purge(f.db.database()).with_photos(blob.storage());
    runner.run_once().await;
}

struct Shop {
    f: Fixture,
    blob: BlobStandIn,
    a: SignedIn,
    tenant_a: String,
    tenant_b: String,
}

impl Shop {
    // Two businesses, each with an outlet, an item with a photo and its thumbnails, and an open
    // invoice. A has a till and a replaced photo as well, which leaves the blobs of the old upload
    // for the cleanup job. Both are in trial.
    async fn open() -> Self {
        let blob = BlobStandIn::start().await;
        let mut f = Fixture::signed_up().await;
        // The inbox hears only the app that signed up, so the second business is signed up before
        // the app is swapped for one with photo storage.
        sign_up(&f.app, &mut f.inbox, OTHER_EMAIL).await;
        let mut f = f.with_photos(blob.storage());
        f.run("alter table subscription drop constraint subscription_time_range_check")
            .await;
        let a = f.sign_in(EMAIL).await;
        let b = f.sign_in(OTHER_EMAIL).await;
        let tenant_a = f.tenant().await;
        let tenant_b: String = f
            .scalar(&format!(
                "select tenant_id::text from account where email = '{OTHER_EMAIL}'"
            ))
            .await;
        f.add_outlet(&a, 1, "Kedai A").await;
        f.add_outlet(&b, 11, "Kedai B").await;
        add_photo(&mut f, &blob, &a, 201).await;
        add_photo(&mut f, &blob, &a, 201).await;
        add_photo(&mut f, &blob, &b, 211).await;
        f.till(&a, 1, &KEY_A).await;
        let shop = Self {
            f,
            blob,
            a,
            tenant_a,
            tenant_b,
        };
        let now = TimeDateTimeWithTimeZone::now_utc() + Duration::from_secs(20 * 86_400);
        let issued = sync_invoices(&shop.f.db.database(), billing().prices, now)
            .await
            .unwrap();
        assert_eq!(issued, 2);
        shop
    }

    // Moves the deletion of the tenant to `offset` from now, as the database counts it: 12 months
    // and 168 hours after the end of the trial, with no paid period.
    async fn delete_in(&mut self, tenant: &str, offset: &str) {
        self.f
            .run(&format!(
                "update subscription set
                     trial_ends_at = (((now() + interval '{offset}') at time zone 'UTC'
                                       - interval '12 months') at time zone 'UTC')
                                     - interval '168 hours',
                     current_period_start = null, current_period_end = null
                 where tenant_id = '{tenant}'"
            ))
            .await;
    }

    async fn run_job(&self) -> Result<i64, String> {
        let mut runner =
            Runner::new(self.f.db.database(), Vec::new()).with_tenant_deletion(self.blob.storage());
        let mut reports = runner.run_once().await;
        assert_eq!(reports.len(), 1);
        match reports.remove(0).outcome {
            JobOutcome::Done { rows } => Ok(rows),
            JobOutcome::Skipped => Err("skipped".to_owned()),
            JobOutcome::Failed(error) => Err(error.to_string()),
        }
    }

    // The rows of the tenant in every table that has a tenant_id, and the tenant itself.
    async fn rows_of(&mut self, tenant: &str) -> BTreeMap<String, i64> {
        let tables: Vec<String> = sqlx::query_scalar(
            "select c.relname::text from pg_class c
             join pg_attribute a on a.attrelid = c.oid and a.attname = 'tenant_id'
                 and not a.attisdropped
             where c.relnamespace = 'public'::regnamespace and c.relkind = 'r'
             order by 1",
        )
        .fetch_all(&mut self.f.superuser)
        .await
        .unwrap();
        let mut rows = BTreeMap::new();
        for table in &tables {
            let count = self
                .f
                .scalar(&format!(
                    "select count(*) from {table} where tenant_id = '{tenant}'"
                ))
                .await;
            rows.insert(table.clone(), count);
        }
        let tenants = self
            .f
            .scalar(&format!(
                "select count(*) from tenant where id = '{tenant}'"
            ))
            .await;
        rows.insert("tenant".to_owned(), tenants);
        rows
    }

    fn blobs_of(&self, tenant: &str) -> Vec<String> {
        self.blob
            .names()
            .into_iter()
            .filter(|name| name.starts_with(&format!("{tenant}/")))
            .collect()
    }

    fn deletions(&self) -> usize {
        self.blob.count(Method::DELETE)
    }
}

fn is_gone(rows: &BTreeMap<String, i64>) -> bool {
    rows.iter()
        .all(|(table, count)| KEPT_TABLES.contains(&table.as_str()) || *count == 0)
}

async fn subscription_of(shop: &Shop) -> Value {
    ok(&shop.f.get(SUBSCRIPTION, &shop.a).await).clone()
}

#[tokio::test]
async fn a_lapsed_tenant_is_deleted_with_its_files_and_nothing_of_another_tenant() {
    let mut shop = Shop::open().await;
    let (a, b) = (shop.tenant_a.clone(), shop.tenant_b.clone());
    let before_a = shop.rows_of(&a).await;
    let before_b = shop.rows_of(&b).await;
    assert!(before_a["device"] >= 1 && before_a["credential"] >= 2 && before_a["audit_event"] >= 1);
    assert_eq!(before_a["photo_blob_deletion"], 1);
    // Two uploads of A with three blobs each, and one of B.
    assert_eq!(shop.blobs_of(&a).len(), 6);
    assert_eq!(shop.blobs_of(&b).len(), 3);
    let invoices_a = before_a["invoice"];
    assert_eq!(invoices_a, 1);

    shop.delete_in(&a, "-1 second").await;
    assert_eq!(shop.run_job().await, Ok(1));

    let after_a = shop.rows_of(&a).await;
    assert!(is_gone(&after_a), "{after_a:?}");
    assert_eq!(after_a["invoice"], invoices_a);
    assert_eq!(after_a["invoice_line"], before_a["invoice_line"]);
    assert!(shop.blobs_of(&a).is_empty());
    assert_eq!(shop.rows_of(&b).await, before_b);
    assert_eq!(shop.blobs_of(&b).len(), 3);
    let accounts: i64 = shop
        .f
        .scalar(&format!(
            "select count(*) from account where email = '{EMAIL}'"
        ))
        .await;
    assert_eq!(accounts, 0);
    let accounts: i64 = shop
        .f
        .scalar(&format!(
            "select count(*) from account where email = '{OTHER_EMAIL}'"
        ))
        .await;
    assert_eq!(accounts, 1);

    // One audit row, with the system as the actor.
    let audit: (String, String) =
        sqlx::query_as("select actor::text, action from platform_audit where tenant_id = $1::uuid")
            .bind(&a)
            .fetch_one(&mut shop.f.superuser)
            .await
            .unwrap();
    assert_eq!(audit, ("system".to_owned(), "tenant.deleted".to_owned()));

    // The kept invoice is the database owner's to read, through its platform read, and no tenant's.
    let mut owner = shop.f.db.connect("lumio_owner").await;
    let seen: i64 = common::scalar(
        &mut owner,
        &format!("select count(*) from invoice where tenant_id = '{a}'"),
    )
    .await;
    assert_eq!(seen, 1);
    let mut app = shop.f.db.connect("lumio_app").await;
    let seen: i64 = common::scalar(&mut app, "select count(*) from invoice").await;
    assert_eq!(seen, 0);
    let refused = sqlx::query("select 1 from platform_audit")
        .fetch_one(&mut app)
        .await
        .unwrap_err();
    assert_eq!(
        refused.as_database_error().unwrap().code().as_deref(),
        Some("42501")
    );

    // The open invoice cannot be paid any more: the tenant is gone, and the answer is the one of
    // an unknown number.
    let number: String = shop
        .f
        .scalar(&format!(
            "select number from invoice where tenant_id = '{a}'"
        ))
        .await;
    let today: String = shop
        .f
        .scalar("select to_char((now() at time zone 'Asia/Jakarta')::date, 'YYYY-MM-DD')")
        .await;
    let request = MarkInvoicePaid::new(&number, &today, "Rina Operator", None).unwrap();
    let paid = mark_invoice_paid(&shop.f.db.url("lumio_operator"), &request).await;
    assert!(matches!(paid, Err(MarkPaidError::NotFound)), "{paid:?}");

    // The next run finds nothing.
    assert_eq!(shop.run_job().await, Ok(0));
}

#[tokio::test]
async fn a_tenant_is_deleted_a_second_after_its_instant_and_not_an_hour_before() {
    let mut shop = Shop::open().await;
    let a = shop.tenant_a.clone();
    let before = shop.rows_of(&a).await;

    shop.delete_in(&a, "1 hour").await;
    assert_eq!(shop.run_job().await, Ok(0));
    assert_eq!(shop.rows_of(&a).await, before);
    assert_eq!(shop.deletions(), 0);
    assert_eq!(shop.blobs_of(&a).len(), 6);

    shop.delete_in(&a, "-1 second").await;
    assert_eq!(shop.run_job().await, Ok(1));
    assert!(is_gone(&shop.rows_of(&a).await));
    assert!(shop.deletions() >= 6);
}

#[tokio::test]
async fn a_tenant_that_paid_is_kept_with_its_files() {
    let mut shop = Shop::open().await;
    let a = shop.tenant_a.clone();
    let before = shop.rows_of(&a).await;
    // The trial ended long ago, and a period that runs holds the tenant in `active`.
    shop.f
        .run(&format!(
            "update subscription set trial_ends_at = now() - interval '14 months',
                 current_period_start = now() - interval '1 day',
                 current_period_end = now() + interval '29 days'
             where tenant_id = '{a}'"
        ))
        .await;
    assert_eq!(shop.run_job().await, Ok(0));
    assert_eq!(shop.rows_of(&a).await, before);
    assert_eq!(shop.deletions(), 0);
    assert_eq!(shop.blobs_of(&a).len(), 6);
}

#[tokio::test]
async fn a_storage_failure_keeps_the_rows_of_that_tenant_and_the_others_go_on() {
    let mut shop = Shop::open().await;
    let (a, b) = (shop.tenant_a.clone(), shop.tenant_b.clone());
    let before_a = shop.rows_of(&a).await;
    shop.blob
        .fail_names(Method::DELETE, &a, StatusCode::INTERNAL_SERVER_ERROR);
    shop.delete_in(&a, "-1 second").await;
    shop.delete_in(&b, "-1 second").await;

    let failed = shop.run_job().await.unwrap_err();
    assert!(failed.contains("photo storage error"), "{failed}");
    assert_eq!(shop.rows_of(&a).await, before_a);
    assert!(is_gone(&shop.rows_of(&b).await));
    assert!(shop.blobs_of(&b).is_empty());
}

#[tokio::test]
async fn the_next_run_retries_a_tenant_whose_files_could_not_be_deleted() {
    let mut shop = Shop::open().await;
    let (a, b) = (shop.tenant_a.clone(), shop.tenant_b.clone());
    let before_a = shop.rows_of(&a).await;
    let before_b = shop.rows_of(&b).await;
    shop.blob
        .fail(Method::DELETE, Some(StatusCode::INTERNAL_SERVER_ERROR));
    shop.delete_in(&a, "-1 second").await;
    shop.delete_in(&b, "-1 second").await;

    assert!(shop.run_job().await.is_err());
    assert_eq!(shop.rows_of(&a).await, before_a);
    assert_eq!(shop.rows_of(&b).await, before_b);

    shop.blob.fail(Method::DELETE, None);
    assert_eq!(shop.run_job().await, Ok(2));
    assert!(is_gone(&shop.rows_of(&a).await));
    assert!(is_gone(&shop.rows_of(&b).await));
    assert!(shop.blob.names().is_empty());
}

#[tokio::test]
async fn the_subscription_shows_when_a_read_only_tenant_is_deleted_and_otherwise_null() {
    let mut shop = Shop::open().await;
    let a = shop.tenant_a.clone();
    // Trial.
    let trial = subscription_of(&shop).await;
    assert_eq!(trial["status"]["state"], "trial");
    assert_eq!(trial["deletionScheduledAt"], Value::Null);

    // Grace: the trial ended a day ago.
    shop.f
        .run(&format!(
            "update subscription set trial_ends_at = now() - interval '1 day' where tenant_id = '{a}'"
        ))
        .await;
    let grace = subscription_of(&shop).await;
    assert_eq!(grace["status"]["state"], "grace");
    assert_eq!(grace["deletionScheduledAt"], Value::Null);

    // Active.
    shop.f
        .run(&format!(
            "update subscription set current_period_start = now() - interval '1 day',
                 current_period_end = now() + interval '29 days' where tenant_id = '{a}'"
        ))
        .await;
    let active = subscription_of(&shop).await;
    assert_eq!(active["status"]["state"], "active");
    assert_eq!(active["deletionScheduledAt"], Value::Null);

    // read_only since 8 days and a minute: 12 months after the end of the grace.
    shop.f
        .run(&format!(
            "update subscription set trial_ends_at = now() - interval '8 days',
                 current_period_start = null, current_period_end = null
             where tenant_id = '{a}'"
        ))
        .await;
    let read_only = subscription_of(&shop).await;
    assert_eq!(read_only["status"]["state"], "read_only");
    let expected: String = shop
        .f
        .scalar(&format!(
            "select identity_utc_text(identity_deletion_at(
                 trial_ends_at, current_period_start, current_period_end, now()))
             from subscription where tenant_id = '{a}'"
        ))
        .await;
    assert_eq!(read_only["deletionScheduledAt"], expected);
    assert_eq!(
        read_only["deletionScheduledAt"],
        read_only["status"]["changedAt"]
            .as_str()
            .map(|changed| {
                // 12 months after the instant the state changed, in the year of the instant.
                let (year, rest) = changed.split_at(4);
                format!("{}{rest}", year.parse::<i32>().unwrap() + 1)
            })
            .unwrap()
    );
}
