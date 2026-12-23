// The body of `exportReport`, written as it is read. The rows are read in chunks of
// `CHUNK_ROWS` rows by key, each chunk in a transaction of its own, and each chunk goes to the
// client before the next is read. So the memory of an export is a few chunks, whatever the range,
// and no database connection is held while a slow client downloads. The API's memory is capped and
// pushes of the tills share it (`docs/stack.md`, layer 3), so one export runs at a time. A client
// that stops reading holds that slot, so a wait for the slot and a wait for the client both end
// after a time, and a body that ends before its end marker is a failed download.

use std::{io, sync::Arc, time::Duration};

use axum::{body::Body, response::Response};
use sea_orm::{
    ConnectionTrait, DbBackend, FromQueryResult, QueryResult, Statement, Value, prelude::Uuid,
};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc, mpsc::error::SendTimeoutError};
use tokio_stream::{Stream, StreamExt, wrappers::ReceiverStream};

use super::{
    ReportKind, cost_and_profit,
    csv::{self, BYTE_ORDER_MARK, Cell},
    lines,
    query::{ITEM_COLUMNS, ItemLine, RANGE_FILTER, SUMMARY_COLUMNS, SummaryLine, range_values},
    range::DateRange,
};
use crate::{
    api::{
        error::{ApiError, database_error, export_busy},
        stock::Costs,
        till_close::report_tx,
    },
    db::Database,
};

/// Rows in one chunk. A chunk is a few hundred KB of text for the rollups and about 2 MB for the
/// list of sales and refunds, and the same rows in memory.
pub(super) const CHUNK_ROWS: usize = 5_000;
/// Chunks that can wait for the client. With the one being read and the one the client is
/// receiving, no more than four chunks are in memory.
const CHANNEL_CHUNKS: usize = 2;
/// How long a second export waits for the slot before it answers 503.
const SLOT_WAIT: Duration = Duration::from_secs(30);
/// How long a chunk waits for the client to take the ones before it. A client that is slower
/// than this on every chunk ends its own download, so it cannot hold the slot for everyone.
const CHUNK_WAIT: Duration = Duration::from_secs(60);

const SUMMARY_HEADER: [&str; 15] = [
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
    "passThroughAmount",
    "costAmount",
    "grossProfitAmount",
    "uncostedAmount",
];

const ITEM_HEADER: [&str; 12] = [
    "businessDate",
    "outletId",
    "outletName",
    "itemId",
    "itemName",
    "quantity",
    "itemsAmount",
    "discountAmount",
    "passThroughAmount",
    "costAmount",
    "grossProfitAmount",
    "uncostedAmount",
];

/// The exports in progress in this process, which is at most one.
#[derive(Clone)]
pub(in crate::api) struct ExportBudget {
    slot: Arc<Semaphore>,
    slot_wait: Duration,
    chunk_wait: Duration,
}

impl ExportBudget {
    pub(in crate::api) fn new() -> Self {
        Self::with_waits(SLOT_WAIT, CHUNK_WAIT)
    }

    fn with_waits(slot_wait: Duration, chunk_wait: Duration) -> Self {
        Self {
            slot: Arc::new(Semaphore::new(1)),
            slot_wait,
            chunk_wait,
        }
    }

    // A second export waits here, before it holds a connection or a row, and answers 503 when
    // the slot does not come free in time.
    async fn take(&self) -> Result<OwnedSemaphorePermit, Response> {
        match tokio::time::timeout(self.slot_wait, Arc::clone(&self.slot).acquire_owned()).await {
            Ok(Ok(permit)) => Ok(permit),
            Ok(Err(error)) => {
                tracing::error!(%error, "the export slot is closed");
                Err(ApiError::Internal.into())
            }
            Err(_) => Err(export_busy(self.slot_wait)),
        }
    }
}

/// What the export needs to read its rows.
pub(super) struct Export {
    pub(super) kind: ReportKind,
    pub(super) range: DateRange,
    pub(super) outlet_ids: Vec<Uuid>,
    pub(super) database: Database,
    pub(super) tenant_id: Uuid,
    pub(super) costs: Costs,
}

// Where the next chunk starts: the values of the key of the last row written, which is the
// date and the outlet of a summary line, also the item of an item line, and six values for a
// line of `lines`.
pub(super) type After = Vec<Value>;

struct Chunk {
    text: String,
    rows: usize,
    last: Option<After>,
}

// A piece of the body: some bytes, or `None` for the end of the file. A channel that closes
// before the end was sent means the export stopped early.
type Piece = Option<Vec<u8>>;

impl Export {
    /// Reads the first chunk, so a failure of the database before the first byte is still an
    /// error response, and returns the body that carries the rest. A failure after that ends the
    /// body with an error, which the client sees as a broken download.
    pub(super) async fn start(self, budget: &ExportBudget) -> Result<Body, Response> {
        let permit = budget.take().await?;
        let first = self.read(None).await?;
        let (sender, receiver) = mpsc::channel(CHANNEL_CHUNKS);
        let mut text = String::from(BYTE_ORDER_MARK);
        self.kind.header(&mut text);
        text.push_str(&first.text);
        // The channel is new and has room, so this never waits.
        if sender.send(Some(text.into_bytes())).await.is_err() {
            return Err(ApiError::Internal.into());
        }
        tokio::spawn(self.send_rest(first, sender, permit, budget.chunk_wait));
        Ok(Body::from_stream(whole_file(receiver)))
    }

    // Reads and sends the chunks after the first, until a short one ends the file, and then the
    // end marker. The permit is held until the body ends, whichever way. A task that stops before
    // the marker drops the sender, and the body then fails.
    async fn send_rest(
        self,
        first: Chunk,
        sender: mpsc::Sender<Piece>,
        _permit: OwnedSemaphorePermit,
        wait: Duration,
    ) {
        let mut last = first.last;
        let mut more = first.rows == CHUNK_ROWS;
        while more {
            let Ok(chunk) = self.read(last.take()).await else {
                // The cause is logged where the database error is mapped.
                tracing::error!(
                    report = self.kind.name(),
                    "the export failed after it began"
                );
                return;
            };
            more = chunk.rows == CHUNK_ROWS;
            last = chunk.last;
            // The read after a whole number of chunks is empty. Skip it.
            if !chunk.text.is_empty()
                && !hand_over(&sender, Some(chunk.text.into_bytes()), wait).await
            {
                return;
            }
        }
        hand_over(&sender, None, wait).await;
    }

    async fn read(&self, after: Option<After>) -> Result<Chunk, ApiError> {
        let tx = report_tx(&self.database, self.tenant_id).await?;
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
            last = Some(self.kind.write_row(row, self.costs, &mut text)?);
        }
        Ok(Chunk {
            text,
            rows: rows.len(),
            last,
        })
    }
}

// Gives the body a piece. It is false, and the export ends, when the client left or did not take
// the pieces before it for `wait`.
async fn hand_over(sender: &mpsc::Sender<Piece>, piece: Piece, wait: Duration) -> bool {
    match sender.send_timeout(piece, wait).await {
        Ok(()) => true,
        Err(SendTimeoutError::Timeout(_)) => {
            tracing::warn!("the client stopped reading the export, so it ends");
            false
        }
        Err(SendTimeoutError::Closed(_)) => {
            tracing::debug!("the client left the export");
            false
        }
    }
}

// The bytes until the end marker. A channel that closes without it adds an error, so the client
// sees a broken download and never a short file that looks whole.
fn whole_file(
    receiver: mpsc::Receiver<Piece>,
) -> impl Stream<Item = Result<Vec<u8>, io::Error>> + Send + 'static {
    ReceiverStream::new(receiver)
        .map(Ok)
        .chain(tokio_stream::once(Err(io::Error::other(
            "the export stopped before its end",
        ))))
        .map_while(|piece| match piece {
            Ok(Some(bytes)) => Some(Ok(bytes)),
            Ok(None) => None,
            Err(error) => Some(Err(error)),
        })
}

impl ReportKind {
    fn header(self, out: &mut String) {
        let names = match self {
            Self::SalesSummary => SUMMARY_HEADER.as_slice(),
            Self::ItemSales => ITEM_HEADER.as_slice(),
            Self::SalesRefunds => lines::HEADER.as_slice(),
        };
        let cells: Vec<Cell<'_>> = names.iter().map(|name| Cell::Text(name)).collect();
        csv::record(out, &cells);
    }

    // The rows after the key `$5` and on, in the order of the key, which is the order of the
    // primary key of the rollup, so every chunk is a range scan of the index. The first chunk has
    // no key. The name of the outlet is the one it has now.
    fn chunk_sql(self, after_key: bool) -> String {
        let (table, columns, key, key_types) = match self {
            Self::SalesRefunds => return lines::sql(after_key),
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

    // Writes the row as a record and returns its key. The line is read as the report reads it.
    fn write_row(
        self,
        row: &QueryResult,
        costs: Costs,
        out: &mut String,
    ) -> Result<After, ApiError> {
        let outlet_name: String = row.try_get("", "outlet_name").map_err(database_error)?;
        match self {
            Self::SalesSummary => {
                let line = SummaryLine::from_query_result(row, "").map_err(database_error)?;
                let totals = &line.totals;
                let date = line.business_date.to_string();
                let [cost, profit] = cost_and_profit(costs, totals.costed_amount, totals.cost_e4)
                    .map(Option::unwrap_or_default);
                csv::record(
                    out,
                    &[
                        Cell::Text(&date),
                        Cell::Text(&line.outlet_id.to_string()),
                        Cell::Text(&outlet_name),
                        Cell::Number(totals.sales_count),
                        Cell::Number(totals.items_amount),
                        Cell::Number(totals.discount_amount),
                        Cell::Number(totals.tax_amount),
                        Cell::Number(totals.total_amount),
                        Cell::Number(totals.sales_excluding_tax()?),
                        Cell::Number(totals.refund_amount),
                        Cell::Number(totals.refund_tax_amount),
                        Cell::Number(totals.pass_through_amount),
                        Cell::Decimal(&cost),
                        Cell::Decimal(&profit),
                        lines::number(costs.show_amount(totals.uncosted()?)),
                    ],
                );
                Ok(vec![line.business_date.into(), line.outlet_id.into()])
            }
            Self::ItemSales => {
                let line = ItemLine::from_query_result(row, "").map_err(database_error)?;
                let date = line.business_date.to_string();
                let [cost, profit] = cost_and_profit(costs, line.costed_amount, line.cost_e4)
                    .map(Option::unwrap_or_default);
                csv::record(
                    out,
                    &[
                        Cell::Text(&date),
                        Cell::Text(&line.outlet_id.to_string()),
                        Cell::Text(&outlet_name),
                        Cell::Text(&line.item_id.to_string()),
                        Cell::Text(&line.item_name),
                        Cell::Number(line.quantity),
                        Cell::Number(line.items_amount),
                        Cell::Number(line.discount_amount),
                        Cell::Number(line.pass_through_amount),
                        Cell::Decimal(&cost),
                        Cell::Decimal(&profit),
                        lines::number(costs.show_amount(line.uncosted_amount)),
                    ],
                );
                Ok(vec![
                    line.business_date.into(),
                    line.outlet_id.into(),
                    line.item_id.into(),
                ])
            }
            Self::SalesRefunds => lines::write_row(row, &outlet_name, out),
        }
    }
}

#[cfg(test)]
mod tests {
    use axum::http::{StatusCode, header::RETRY_AFTER};

    use super::*;

    const SHORT: Duration = Duration::from_millis(20);

    async fn collect(receiver: mpsc::Receiver<Piece>) -> Vec<Result<Vec<u8>, io::Error>> {
        whole_file(receiver).collect().await
    }

    #[tokio::test]
    async fn a_body_that_got_its_end_marker_is_a_whole_file() {
        let (sender, receiver) = mpsc::channel(4);
        sender.send(Some(b"a".to_vec())).await.unwrap();
        sender.send(Some(b"b".to_vec())).await.unwrap();
        sender.send(None).await.unwrap();
        drop(sender);
        let pieces = collect(receiver).await;
        assert_eq!(pieces.len(), 2);
        assert!(pieces.iter().all(Result::is_ok));
    }

    #[tokio::test]
    async fn a_body_whose_channel_closed_before_the_end_marker_ends_with_an_error() {
        let (sender, receiver) = mpsc::channel(4);
        sender.send(Some(b"a".to_vec())).await.unwrap();
        drop(sender);
        let pieces = collect(receiver).await;
        assert_eq!(pieces.len(), 2);
        assert!(pieces[0].is_ok());
        assert!(pieces[1].is_err());
    }

    #[tokio::test]
    async fn a_chunk_waits_for_the_client_only_up_to_the_time_given() {
        let (sender, receiver) = mpsc::channel(1);
        assert!(hand_over(&sender, Some(vec![1]), SHORT).await);
        // Nothing reads, so the channel stays full.
        assert!(!hand_over(&sender, Some(vec![2]), SHORT).await);
        drop(receiver);
        assert!(!hand_over(&sender, Some(vec![3]), SHORT).await);
    }

    #[tokio::test]
    async fn a_second_export_waits_for_the_slot_and_then_gets_the_busy_answer() {
        let budget = ExportBudget::with_waits(SHORT, SHORT);
        let held = budget.take().await.unwrap();
        let refused = budget.take().await.unwrap_err();
        assert_eq!(refused.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(refused.headers()[RETRY_AFTER], "1");
        drop(held);
        assert!(budget.take().await.is_ok());
    }
}
