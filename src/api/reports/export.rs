// The body of `exportReport`, written as it is read. The rollup is read in chunks of
// `CHUNK_ROWS` rows by key, each chunk in a transaction of its own, and each chunk goes to the
// client before the next is read. So the memory of an export is a few chunks, whatever the range,
// and no database connection is held while a slow client downloads. The API runs on 1 GB and
// pushes of the tills share it (`docs/stack.md`, layer 3), so one export runs at a time.

use std::{io, sync::Arc};

use axum::body::Body;
use sea_orm::{
    ConnectionTrait, DbBackend, Statement, Value,
    prelude::{TimeDate, Uuid},
};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc};
use tokio_stream::wrappers::ReceiverStream;

use super::{
    ReportKind,
    csv::{self, BYTE_ORDER_MARK, Cell},
    query::{ITEM_COLUMNS, RANGE_FILTER, SUMMARY_COLUMNS, range_values, totals_of},
    range::DateRange,
};
use crate::{
    api::{
        error::{ApiError, database_error},
        till_close::report_tx,
    },
    db::Database,
};

/// Rows in one chunk. A chunk is about a few hundred KB of text and the same rows in memory.
const CHUNK_ROWS: usize = 5_000;
/// Chunks that can wait for the client. With the one being read and the one the client is
/// receiving, no more than four chunks are in memory.
const CHANNEL_CHUNKS: usize = 2;

const SUMMARY_HEADER: [&str; 11] = [
    "businessDate",
    "outletId",
    "outletName",
    "salesCount",
    "itemsAmount",
    "discountAmount",
    "taxAmount",
    "totalAmount",
    "salesExcludingTaxAmount",
    "refundAmount",
    "refundTaxAmount",
];

const ITEM_HEADER: [&str; 8] = [
    "businessDate",
    "outletId",
    "outletName",
    "itemId",
    "itemName",
    "quantity",
    "itemsAmount",
    "discountAmount",
];

/// The exports in progress in this process, which is at most one.
#[derive(Clone)]
pub(in crate::api) struct ExportBudget {
    slot: Arc<Semaphore>,
}

impl ExportBudget {
    pub(in crate::api) fn new() -> Self {
        Self {
            slot: Arc::new(Semaphore::new(1)),
        }
    }

    // A second export waits here, before it holds a connection or a row.
    async fn take(&self) -> Result<OwnedSemaphorePermit, ApiError> {
        Arc::clone(&self.slot)
            .acquire_owned()
            .await
            .map_err(|error| {
                tracing::error!(%error, "the export slot is closed");
                ApiError::Internal
            })
    }
}

/// What the export needs to read its rows.
pub(super) struct Export {
    pub(super) kind: ReportKind,
    pub(super) range: DateRange,
    pub(super) outlet_ids: Vec<Uuid>,
}

// Where the next chunk starts: the values of the key of the last row written, which is the
// date and the outlet of a summary line and also the item of an item line.
type After = Vec<Value>;

struct Chunk {
    text: String,
    rows: usize,
    last: Option<After>,
}

impl Export {
    /// Reads the first chunk, so a failure of the database before the first byte is still an
    /// error response, and returns the body that carries the rest. A failure after that ends the
    /// body with an error, which the client sees as a broken download.
    pub(super) async fn start(
        self,
        database: &Database,
        tenant_id: Uuid,
        budget: &ExportBudget,
    ) -> Result<Body, ApiError> {
        let permit = budget.take().await?;
        let first = self.read(database, tenant_id, None).await?;
        let (sender, receiver) = mpsc::channel(CHANNEL_CHUNKS);
        let mut text = String::from(BYTE_ORDER_MARK);
        header(&mut text, self.kind);
        text.push_str(&first.text);
        // The channel is new and has room, so this never waits.
        if sender.send(Ok(text.into_bytes())).await.is_err() {
            return Err(ApiError::Internal);
        }
        if first.rows == CHUNK_ROWS {
            tokio::spawn(self.continue_after(
                first.last,
                database.clone(),
                tenant_id,
                sender,
                permit,
            ));
        }
        Ok(Body::from_stream(ReceiverStream::new(receiver)))
    }

    // Reads and sends the chunks after the first, until a short one ends the file. The permit is
    // held until the body ends, whichever way, and a client that leaves ends the loop at its next
    // send.
    async fn continue_after(
        self,
        mut after: Option<After>,
        database: Database,
        tenant_id: Uuid,
        sender: mpsc::Sender<Result<Vec<u8>, io::Error>>,
        _permit: OwnedSemaphorePermit,
    ) {
        loop {
            let chunk = match self.read(&database, tenant_id, after.take()).await {
                Ok(chunk) => chunk,
                Err(_) => {
                    // The cause is logged where the database error is mapped.
                    tracing::error!(
                        report = self.kind.name(),
                        "the export failed after it began"
                    );
                    if sender
                        .send(Err(io::Error::other("the export failed")))
                        .await
                        .is_err()
                    {
                        tracing::debug!("the client left before the export failed");
                    }
                    return;
                }
            };
            let done = chunk.rows < CHUNK_ROWS;
            after = chunk.last;
            // An empty frame in a chunked body would end it, and the last chunk is empty when the
            // rows came to a whole number of chunks.
            if !chunk.text.is_empty() && sender.send(Ok(chunk.text.into_bytes())).await.is_err() {
                return;
            }
            if done {
                return;
            }
        }
    }

    async fn read(
        &self,
        database: &Database,
        tenant_id: Uuid,
        after: Option<After>,
    ) -> Result<Chunk, ApiError> {
        let tx = report_tx(database, tenant_id).await?;
        let mut values = range_values(&tx, &self.range, &self.outlet_ids);
        values.extend(after.iter().flatten().cloned());
        let rows = tx
            .query_all_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                self.kind.chunk_sql(after.is_some()),
                values,
            ))
            .await
            .map_err(database_error)?;
        tx.commit().await.map_err(database_error)?;
        let mut text = String::new();
        let mut last = None;
        for row in &rows {
            last = Some(self.kind.write_row(row, &mut text)?);
        }
        Ok(Chunk {
            text,
            rows: rows.len(),
            last,
        })
    }
}

fn header(out: &mut String, kind: ReportKind) {
    let names = match kind {
        ReportKind::SalesSummary => SUMMARY_HEADER.as_slice(),
        ReportKind::ItemSales => ITEM_HEADER.as_slice(),
    };
    let cells: Vec<Cell<'_>> = names.iter().map(|name| Cell::Text(name)).collect();
    csv::record(out, &cells);
}

impl ReportKind {
    // The rows after the key `$5` and on, in the order of the key, which is the order of the
    // primary key of the rollup, so every chunk is a range scan of the index. The first chunk has
    // no key. The name of the outlet is the one it has now.
    fn chunk_sql(self, after_key: bool) -> String {
        let (table, columns, key, key_types) = match self {
            Self::SalesSummary => (
                "daily_sales_rollup",
                SUMMARY_COLUMNS,
                "r.business_date, r.outlet_id",
                "$5::date, $6::uuid",
            ),
            Self::ItemSales => (
                "daily_item_sales_rollup",
                ITEM_COLUMNS,
                "r.business_date, r.outlet_id, r.item_id",
                "$5::date, $6::uuid, $7::uuid",
            ),
        };
        let after = if after_key {
            format!(" and ({key}) > ({key_types})")
        } else {
            String::new()
        };
        format!(
            "select {columns}, o.name::text as outlet_name
             from {table} r
             join outlet o on o.tenant_id = r.tenant_id and o.id = r.outlet_id
             where {RANGE_FILTER}{after}
             order by {key}
             limit {CHUNK_ROWS}"
        )
    }

    // Writes the row as a record and returns its key.
    fn write_row(self, row: &sea_orm::QueryResult, out: &mut String) -> Result<After, ApiError> {
        let date: TimeDate = row.try_get("", "business_date").map_err(database_error)?;
        let outlet_id: Uuid = row.try_get("", "outlet_id").map_err(database_error)?;
        let outlet_name: String = row.try_get("", "outlet_name").map_err(database_error)?;
        let date_text = date.to_string();
        let outlet_text = outlet_id.to_string();
        let mut key: After = vec![date.into(), outlet_id.into()];
        match self {
            Self::SalesSummary => {
                let totals = totals_of(row)?;
                // The same difference the report shows, in a type that cannot overflow.
                let excluding_tax =
                    i64::try_from(i128::from(totals.total_amount) - i128::from(totals.tax_amount))
                        .map_err(|_| ApiError::Internal)?;
                csv::record(
                    out,
                    &[
                        Cell::Text(&date_text),
                        Cell::Text(&outlet_text),
                        Cell::Text(&outlet_name),
                        Cell::Number(totals.sales_count),
                        Cell::Number(totals.items_amount),
                        Cell::Number(totals.discount_amount),
                        Cell::Number(totals.tax_amount),
                        Cell::Number(totals.total_amount),
                        Cell::Number(excluding_tax),
                        Cell::Number(totals.refund_amount),
                        Cell::Number(totals.refund_tax_amount),
                    ],
                );
            }
            Self::ItemSales => {
                let item_id: Uuid = row.try_get("", "item_id").map_err(database_error)?;
                let item_name: String = row.try_get("", "item_name").map_err(database_error)?;
                let read = |column: &str| row.try_get::<i64>("", column).map_err(database_error);
                csv::record(
                    out,
                    &[
                        Cell::Text(&date_text),
                        Cell::Text(&outlet_text),
                        Cell::Text(&outlet_name),
                        Cell::Text(&item_id.to_string()),
                        Cell::Text(&item_name),
                        Cell::Number(read("quantity")?),
                        Cell::Number(read("items_amount")?),
                        Cell::Number(read("discount_amount")?),
                    ],
                );
                key.push(item_id.into());
            }
        }
        Ok(key)
    }
}
