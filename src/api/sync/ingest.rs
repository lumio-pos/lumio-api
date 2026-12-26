// The ingest of one batch of operations (`docs/contract/sync.md`, "pushOperations", Rules), in the
// transaction of the push, which has the tenant set and the device row locked.
//
// An epoch is acknowledged up to the highest sequence of its `sync_operation` rows, so the data of an
// operation and its acknowledgement commit together. A row is written only for the next sequence,
// so the rows of an epoch have no gap, and the highest sequence is the count.
//
// An operation that cannot be applied is quarantined and its sequence is acknowledged, and that is
// the only way the server drops one (`docs/research/sync.md`, "Safe-build checklist", rule 2): a
// device that is refused for good would hold its outbox forever. Three things quarantine an
// operation: an unsupported type or version, a payload that does not fit its type, and an id or a
// sequence that is already held with other content, which for a sale, a shift, a cash movement or a
// refund is the id of that record. An operation from an epoch that is no enrolment of the device
// has no place in any sequence, so it is quarantined and not acknowledged.
//
// A request stops at the first sale or refund that would take its stock movements past
// `budget::MAX_BATCH_MOVEMENTS`, and that one and every later operation are `not_processed`, as
// they are after a gap. The device sends them again, and the transaction that held the stock lock
// of the outlet ends sooner.
//
// It stops the same way at an operation that must be quarantined when the tenant has spent
// `budget::MAX_QUARANTINE_BYTES`, so nothing is stored and no sequence is used up. An operation that
// is in the quarantine already gets its answer again and is not stored twice.
//
// An operation that is applied marks what it solves in the quarantine, in its own savepoint
// (`docs/contract/platform.md`, "Failed operations").

use std::collections::{BTreeSet, HashMap};

use sea_orm::{ConnectionTrait, DbBackend, DbErr, Statement, prelude::Uuid};
use serde_json::Value;

use super::{
    budget::MAX_QUARANTINE_BYTES,
    instant::is_utc_instant,
    push::{
        PushedOp, Refusal, SyncOperationErrorCode, SyncOperationFlag, SyncOperationResult,
        SyncOperationStatus, SyncOperationType, parse_uuid,
    },
    refund::{self, PushedRefund, RefundCreatePayload},
    sale::{self, SaleCreate, SaleCreatePayload},
    shift::{
        self, CLOSE_FIELD, CashMovementCreate, CashMovementCreatePayload, MOVEMENT_FIELD,
        OPEN_FIELD, ShiftClose, ShiftClosePayload, ShiftOpen, ShiftOpenPayload,
    },
    staff_lock::{self, PAYLOAD_FIELD, StaffLockReport, StaffLockReportPayload},
};
use crate::{
    api::error::{ApiError, constraint, database_error, sqlstate},
    db::TenantTx,
};

// The only version of a payload there is.
const SUPPORTED_VERSION: i64 = 1;
// The payload fields of the operation types the contract lists, so a field filled for another type
// is told from a field the server does not know.
const PAYLOAD_FIELDS: [&str; 6] = [
    sale::FIELD,
    refund::FIELD,
    OPEN_FIELD,
    CLOSE_FIELD,
    MOVEMENT_FIELD,
    PAYLOAD_FIELD,
];
const OP_ID_INDEX: &str = "sync_operation_tenant_id_op_id_key";
// What the log and the stored type keep of a text the device chose.
const MAX_TEXT_LEN: usize = 64;

pub(super) struct Ingested {
    pub(super) results: Vec<SyncOperationResult>,
    pub(super) last_acked_sequence: i64,
    // The profiles that this batch locked, which the caller stamps after everything else.
    pub(super) locked_staff: BTreeSet<Uuid>,
    // The refunds, each with its outlet, of sales that another till made, which the caller stamps
    // after everything else.
    pub(super) refunded_elsewhere: BTreeSet<(Uuid, Uuid)>,
    // The first operation had to be quarantined and the budget for that is spent, so nothing was
    // processed and sending the batch again at once would change nothing.
    pub(super) quarantine_blocked: bool,
}

/// Processes the operations in the order of the request. The first gap, the first sale or refund
/// that would pass the movement budget of the request, or the first operation that the quarantine
/// has no room for, stops the processing, and that operation and every later one is
/// `not_processed`. A database error that no operation caused is returned and ends the batch, so
/// nothing of it is stored.
pub(super) async fn run(
    tx: &TenantTx,
    device_id: Uuid,
    device_revoked: bool,
    current_epoch: Uuid,
    operations: &[PushedOp],
) -> Result<Ingested, ApiError> {
    let mut ingest = Ingest {
        tx,
        device_id,
        device_revoked,
        epochs: HashMap::new(),
        locked_staff: BTreeSet::new(),
        refunded_elsewhere: BTreeSet::new(),
        movements: 0,
        quarantined: Vec::new(),
        quarantine_bytes: None,
        quarantine_blocked: false,
    };
    let mut results = Vec::with_capacity(operations.len());
    let mut stopped = false;
    for op in operations {
        if !stopped {
            if let Some(result) = ingest.process(op).await? {
                results.push(result);
                continue;
            }
            stopped = true;
        }
        results.push(SyncOperationResult::new(
            op.id,
            op.sequence,
            SyncOperationStatus::NotProcessed,
            Some(Refusal::root(SyncOperationErrorCode::SequenceGap)),
        ));
    }
    // An epoch that is no enrolment has no sequence to acknowledge.
    let last_epoch = operations
        .last()
        .map_or(Some(current_epoch), |last| last.epoch);
    let last_acked_sequence = match last_epoch {
        Some(epoch) => ingest.epoch(epoch).await?.map_or(0, |epoch| epoch.acked),
        None => 0,
    };
    ingest.alert();
    let quarantine_blocked = ingest.quarantine_blocked
        && results
            .first()
            .is_some_and(|first| first.status == SyncOperationStatus::NotProcessed);
    Ok(Ingested {
        results,
        last_acked_sequence,
        quarantine_blocked,
        locked_staff: ingest.locked_staff,
        refunded_elsewhere: ingest.refunded_elsewhere,
    })
}

// An enrolment of the device with how far its sequence is acknowledged.
#[derive(Clone, Copy)]
struct Epoch {
    id: Uuid,
    outlet_id: Uuid,
    acked: i64,
}

struct Ingest<'a> {
    tx: &'a TenantTx,
    device_id: Uuid,
    device_revoked: bool,
    // None for an epoch that is no enrolment of the device.
    epochs: HashMap<Uuid, Option<Epoch>>,
    locked_staff: BTreeSet<Uuid>,
    refunded_elsewhere: BTreeSet<(Uuid, Uuid)>,
    // The stock movements that the sales and refunds of this request have written.
    movements: usize,
    // What this request added to the quarantine, for its one alert.
    quarantined: Vec<(&'a PushedOp, Refusal)>,
    // What the tenant has stored in the quarantine in the last 24 hours, read when first needed.
    quarantine_bytes: Option<i64>,
    quarantine_blocked: bool,
}

impl<'a> Ingest<'a> {
    // None means the operation is past a gap, or would pass the movement budget or the quarantine
    // budget, and must be told so.
    async fn process(&mut self, op: &'a PushedOp) -> Result<Option<SyncOperationResult>, ApiError> {
        let epoch = match op.epoch {
            Some(id) => self.epoch(id).await?,
            None => None,
        };
        let Some(epoch) = epoch else {
            let refusal = Refusal::new(
                SyncOperationErrorCode::InvalidPayload,
                "createdEpoch".to_owned(),
            );
            return self.quarantine(op, None, refusal).await;
        };
        if op.sequence <= epoch.acked {
            return self.replay(op, epoch).await;
        }
        if op.sequence > epoch.acked + 1 {
            return Ok(None);
        }
        let refusal = match read(op) {
            Ok(action) => match self.apply(op, epoch, &action).await? {
                Verdict::Applied(flags) => {
                    self.acknowledge(epoch, op.sequence);
                    return Ok(Some(SyncOperationResult::applied(
                        op.id,
                        op.sequence,
                        flags,
                    )));
                }
                Verdict::Deferred => return Ok(None),
                Verdict::Refused(refusal) => refusal,
            },
            Err(refusal) => refusal,
        };
        self.park(op, epoch, refusal).await
    }

    // What the server holds for an epoch, read once per request.
    async fn epoch(&mut self, id: Uuid) -> Result<Option<Epoch>, ApiError> {
        if let Some(known) = self.epochs.get(&id) {
            return Ok(*known);
        }
        let row = self
            .tx
            .query_one_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "select e.outlet_id,
                        coalesce((select max(o.sequence) from sync_operation o
                                  where o.tenant_id = e.tenant_id and o.device_id = e.device_id
                                    and o.created_epoch = e.epoch), 0) as acked
                 from device_enrolment e
                 where e.tenant_id = $1 and e.device_id = $2 and e.epoch = $3",
                [self.tx.tenant_id().into(), self.device_id.into(), id.into()],
            ))
            .await
            .map_err(database_error)?;
        let epoch = row
            .map(|row| {
                Ok::<_, DbErr>(Epoch {
                    id,
                    outlet_id: row.try_get("", "outlet_id")?,
                    acked: row.try_get("", "acked")?,
                })
            })
            .transpose()
            .map_err(database_error)?;
        self.epochs.insert(id, epoch);
        Ok(epoch)
    }

    fn acknowledge(&mut self, epoch: Epoch, sequence: i64) {
        self.epochs.insert(
            epoch.id,
            Some(Epoch {
                acked: sequence,
                ..epoch
            }),
        );
    }

    // A sequence the server already acknowledged: the same operation answers as it was answered
    // before, and another one is a clash. The row exists, because the acknowledged sequences of an
    // epoch have no gap.
    async fn replay(
        &mut self,
        op: &'a PushedOp,
        epoch: Epoch,
    ) -> Result<Option<SyncOperationResult>, ApiError> {
        let row = self
            .tx
            .query_one_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "select op_id, payload_hash, outcome, code from sync_operation
                 where tenant_id = $1 and device_id = $2 and created_epoch = $3 and sequence = $4",
                [
                    self.tx.tenant_id().into(),
                    self.device_id.into(),
                    epoch.id.into(),
                    op.sequence.into(),
                ],
            ))
            .await
            .map_err(database_error)?
            .ok_or_else(|| {
                tracing::error!("an acknowledged sequence has no operation row");
                ApiError::Internal
            })?;
        let stored_id: Uuid = row.try_get("", "op_id").map_err(database_error)?;
        let stored_hash: Vec<u8> = row.try_get("", "payload_hash").map_err(database_error)?;
        let outcome: String = row.try_get("", "outcome").map_err(database_error)?;
        let code: Option<String> = row.try_get("", "code").map_err(database_error)?;
        if stored_id != op.id || stored_hash != op.hash {
            let refusal = Refusal::root(SyncOperationErrorCode::ContentClash);
            return self.quarantine(op, Some(epoch.outlet_id), refusal).await;
        }
        // A quarantined operation stays quarantined when the answer is lost and the device asks
        // again, so the device parks it and does not think it was applied.
        Ok(Some(
            match code.as_deref().and_then(SyncOperationErrorCode::parse) {
                Some(code) if outcome == "quarantined" => quarantined(op, Refusal::root(code)),
                _ => SyncOperationResult::new(
                    op.id,
                    op.sequence,
                    SyncOperationStatus::Duplicate,
                    None,
                ),
            },
        ))
    }

    // Applies the operation and stores it as applied, in a savepoint of its own so that what it
    // wrote goes with it when it fails. A failure of the data of the operation, which the database
    // says with an error of class 22 (data), 23 (constraint) or 54000 (too big to index), is a
    // refusal and the batch goes on, and so is an id of a sale, a shift, a movement or a refund
    // that is held with other values. Any other failure, such as a lost connection or a statement
    // that ran too long, is no fault of the operation: it is returned and ends the batch.
    async fn apply(
        &mut self,
        op: &PushedOp,
        epoch: Epoch,
        action: &Action,
    ) -> Result<Verdict, ApiError> {
        self.tx
            .execute_unprepared("savepoint op")
            .await
            .map_err(database_error)?;
        let verdict = match self.write(op, epoch, action).await {
            Ok(Effect::Applied { flags, locked }) => {
                self.locked_staff.extend(locked);
                Verdict::Applied(flags)
            }
            Ok(Effect::Clash) => {
                Verdict::Refused(Refusal::root(SyncOperationErrorCode::ContentClash))
            }
            Ok(Effect::Deferred) => Verdict::Deferred,
            Err(error) => {
                Verdict::Refused(refusal_of(&error).ok_or_else(|| database_error(error))?)
            }
        };
        if matches!(verdict, Verdict::Refused(_) | Verdict::Deferred) {
            self.tx
                .execute_unprepared("rollback to savepoint op")
                .await
                .map_err(database_error)?;
        }
        // Released on both paths, so the savepoints do not nest from one operation to the next.
        self.tx
            .execute_unprepared("release savepoint op")
            .await
            .map_err(database_error)?;
        Ok(verdict)
    }

    // The row that acknowledges the operation goes in first, so an id that is applied already
    // fails here, before the effect takes a lock on the stock or a shift or changes anything, and
    // that is a clash.
    async fn write(
        &mut self,
        op: &PushedOp,
        epoch: Epoch,
        action: &Action,
    ) -> Result<Effect, DbErr> {
        self.store(op, epoch, "applied", None).await?;
        match action {
            Action::StaffLockReport(report) => {
                staff_lock::apply(
                    self.tx,
                    self.device_id,
                    self.device_revoked,
                    epoch.outlet_id,
                    report,
                )
                .await
            }
            Action::SaleCreate(sale) => {
                sale::apply(
                    self.tx,
                    self.device_id,
                    epoch.outlet_id,
                    &op.hash,
                    sale,
                    &mut self.movements,
                )
                .await
            }
            Action::RefundCreate(refund) => {
                refund::apply(
                    self.tx,
                    self.device_id,
                    epoch.outlet_id,
                    op.id,
                    refund,
                    &mut self.movements,
                    &mut self.refunded_elsewhere,
                )
                .await
            }
            Action::ShiftOpen(open) => {
                shift::open(self.tx, self.device_id, epoch.outlet_id, open).await
            }
            Action::ShiftClose(close) => {
                shift::close(self.tx, self.device_id, epoch.outlet_id, op.id, close).await
            }
            Action::CashMovementCreate(movement) => {
                shift::movement(self.tx, self.device_id, epoch.outlet_id, op.id, movement).await
            }
        }
    }

    // An applied operation marks the failed operations that it solves in the same statement, because
    // this runs for every sale and a call of its own would be one more round trip.
    async fn store(
        &self,
        op: &PushedOp,
        epoch: Epoch,
        outcome: &str,
        code: Option<&str>,
    ) -> Result<(), DbErr> {
        self.tx
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "insert into sync_operation
                     (tenant_id, device_id, created_epoch, sequence, op_id, op_type, op_version,
                      payload_hash, outcome, code)
                 values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)
                 returning case when outcome = 'applied'
                     then identity_solve_quarantined(op_type, $11, op_id) end",
                [
                    self.tx.tenant_id().into(),
                    self.device_id.into(),
                    epoch.id.into(),
                    op.sequence.into(),
                    op.id.into(),
                    clean_text(&op.operation.op_type).into(),
                    op.operation
                        .version
                        .as_i64()
                        .and_then(|version| i32::try_from(version).ok())
                        .into(),
                    op.hash.clone().into(),
                    outcome.into(),
                    code.map(str::to_owned).into(),
                    record_id(op).into(),
                ],
            ))
            .await?;
        Ok(())
    }

    // Keeps an operation aside and acknowledges its sequence, or does neither when the quarantine
    // has no room.
    async fn park(
        &mut self,
        op: &'a PushedOp,
        epoch: Epoch,
        refusal: Refusal,
    ) -> Result<Option<SyncOperationResult>, ApiError> {
        let code = refusal.code;
        let result = self.quarantine(op, Some(epoch.outlet_id), refusal).await?;
        if result.is_some() {
            self.store(op, epoch, "quarantined", Some(code.as_str()))
                .await
                .map_err(database_error)?;
            self.acknowledge(epoch, op.sequence);
        }
        Ok(result)
    }

    // Keeps the operation aside as received, once however often it is sent. None when the budget of
    // the tenant is spent, and then nothing is stored.
    async fn quarantine(
        &mut self,
        op: &'a PushedOp,
        outlet_id: Option<Uuid>,
        refusal: Refusal,
    ) -> Result<Option<SyncOperationResult>, ApiError> {
        if self.is_quarantined(op).await? {
            return Ok(Some(quarantined(op, refusal)));
        }
        let used = self.quarantine_bytes().await?;
        if used >= MAX_QUARANTINE_BYTES {
            self.quarantine_blocked = true;
            // Not an `ERROR`, which would email Lumio staff at every retry of every till. The
            // operation that spent the budget has logged one.
            tracing::warn!(
                tenant_id = %self.tx.tenant_id(),
                device_id = %self.device_id,
                op_id = %op.id,
                "operation not taken, the quarantine budget of the tenant is spent"
            );
            return Ok(None);
        }
        let bytes = self.keep_aside(op, outlet_id, &refusal).await?;
        self.quarantine_bytes = Some(used + bytes);
        self.quarantined.push((op, refusal.clone()));
        Ok(Some(quarantined(op, refusal)))
    }

    async fn is_quarantined(&self, op: &PushedOp) -> Result<bool, ApiError> {
        let row = self
            .tx
            .query_one_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "select 1 from sync_quarantine
                 where tenant_id = $1 and device_id = $2 and op_id = $3 and sequence = $4
                   and payload_hash = $5 and created_epoch = $6
                 limit 1",
                [
                    self.tx.tenant_id().into(),
                    self.device_id.into(),
                    op.id.into(),
                    op.sequence.into(),
                    op.hash.clone().into(),
                    op.operation.created_epoch.as_str().into(),
                ],
            ))
            .await
            .map_err(database_error)?;
        Ok(row.is_some())
    }

    async fn quarantine_bytes(&self) -> Result<i64, ApiError> {
        if let Some(bytes) = self.quarantine_bytes {
            return Ok(bytes);
        }
        self.tx
            .query_one_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "select coalesce(sum(stored_bytes), 0) as bytes from sync_quarantine
                 where tenant_id = $1 and received_at > now() - interval '24 hours'",
                [self.tx.tenant_id().into()],
            ))
            .await
            .and_then(|row| {
                row.ok_or_else(|| DbErr::RecordNotFound("quarantine bytes".to_owned()))?
                    .try_get("", "bytes")
            })
            .map_err(database_error)
    }

    // Writes the row of the operation and gives what it counts for in the budget.
    async fn keep_aside(
        &self,
        op: &PushedOp,
        outlet_id: Option<Uuid>,
        refusal: &Refusal,
    ) -> Result<i64, ApiError> {
        let created_at = op
            .operation
            .created_at
            .as_str()
            .filter(|text| is_utc_instant(text));
        // The jsonb type refuses a text with an escaped NUL, and the instant may be a date that does
        // not exist. Either would fail the insert, and the outbox with it, so the text is stored as
        // it came and the instant is left null. The check is its own statement because the planner
        // folds a cast of a bound value even in a `case` arm that is never taken.
        let raw = op.raw.to_string();
        let row = self
            .tx
            .query_one_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "select coalesce(pg_input_is_valid($1::text, 'timestamptz'), false) as instant,
                        pg_input_is_valid($2::text, 'jsonb') as json",
                [created_at.map(str::to_owned).into(), raw.clone().into()],
            ))
            .await
            .map_err(database_error)?
            .ok_or_else(|| database_error(DbErr::RecordNotFound("validity check".to_owned())))?;
        let instant: bool = row.try_get("", "instant").map_err(database_error)?;
        let json: bool = row.try_get("", "json").map_err(database_error)?;
        let stored = if json {
            raw
        } else {
            Value::String(raw).to_string()
        };
        self.tx
            .query_one_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "insert into sync_quarantine
                     (tenant_id, device_id, created_epoch, sequence, op_id, code, outlet_id,
                      op_created_at, operation, payload_hash, stored_bytes, field, op_type,
                      record_id)
                 values ($1, $2, $3, $4, $5, $6, $7, $8::timestamptz, $9::text::jsonb, $10,
                         pg_column_size($9::text::jsonb) + 1024, $11, $12, $13)
                 returning stored_bytes::bigint as bytes",
                [
                    self.tx.tenant_id().into(),
                    self.device_id.into(),
                    op.operation.created_epoch.as_str().into(),
                    op.sequence.into(),
                    op.id.into(),
                    refusal.code.as_str().into(),
                    outlet_id.into(),
                    created_at.filter(|_| instant).map(str::to_owned).into(),
                    stored.into(),
                    op.hash.clone().into(),
                    refusal.path().map(str::to_owned).into(),
                    clean_text(&op.operation.op_type).into(),
                    record_id(op).into(),
                ],
            ))
            .await
            .and_then(|row| {
                row.ok_or_else(|| DbErr::RecordNotFound("quarantine row".to_owned()))?
                    .try_get("", "bytes")
            })
            .map_err(database_error)
    }

    // The one alert of a request that tells Lumio staff to look at what it added to the quarantine.
    // It names the first operation, and the rows of the others have the same device and
    // `received_at`. It never holds a payload, nor the text of a database error, which can quote the
    // key values of the row.
    fn alert(&self) {
        let Some((op, refusal)) = self.quarantined.first() else {
            return;
        };
        let codes: BTreeSet<&str> = self
            .quarantined
            .iter()
            .map(|(_, refusal)| refusal.code.as_str())
            .collect();
        tracing::error!(
            alert = "sync_quarantine",
            count = self.quarantined.len(),
            codes = Vec::from_iter(codes).join(","),
            code = refusal.code.as_str(),
            tenant_id = %self.tx.tenant_id(),
            device_id = %self.device_id,
            op_id = %op.id,
            created_epoch = op.operation.created_epoch,
            sequence = op.sequence,
            op_type = clean_text(&op.operation.op_type).as_deref().unwrap_or("unreadable"),
            field = refusal.field,
            sqlstate = refusal.sqlstate.as_deref(),
            "operation quarantined"
        );
        // This request found room and left none. Two tills that push at once do not see the rows of
        // each other, so what they spend together can go without this line.
        if self
            .quarantine_bytes
            .is_some_and(|bytes| bytes >= MAX_QUARANTINE_BYTES)
        {
            tracing::error!(
                alert = "sync_quarantine_budget",
                tenant_id = %self.tx.tenant_id(),
                device_id = %self.device_id,
                "quarantine budget spent"
            );
        }
    }
}

fn quarantined(op: &PushedOp, refusal: Refusal) -> SyncOperationResult {
    SyncOperationResult::new(
        op.id,
        op.sequence,
        SyncOperationStatus::Quarantined,
        Some(refusal),
    )
}

// A short text without control characters, so it can be stored in a text column and written to a
// log. A device chose it, and a NUL in it would fail the insert.
fn clean_text(value: &Value) -> Option<String> {
    value
        .as_str()
        .filter(|text| text.chars().count() <= MAX_TEXT_LEN && !text.chars().any(char::is_control))
        .map(str::to_owned)
}

// The id of the sale, the shift, the movement or the refund that an operation is about. It is what
// an operation that is sent again under a new id shares with the one that was set aside. A type that
// the server does not know calls the id of its record `id`, in the payload field that has its name in
// camel case. The server keeps no id of a `staff_lock.report`.
fn record_id(op: &PushedOp) -> Option<Uuid> {
    let kind = clean_text(&op.operation.op_type)?;
    let field = match SyncOperationType::parse(&kind) {
        Some(SyncOperationType::StaffLockReport) => return None,
        Some(SyncOperationType::ShiftOpen | SyncOperationType::ShiftClose) => "shiftId",
        Some(SyncOperationType::CashMovementCreate) => "movementId",
        Some(SyncOperationType::SaleCreate | SyncOperationType::RefundCreate) | None => "id",
    };
    op.raw
        .get(camel_case(&kind))?
        .get(field)?
        .as_str()
        .and_then(parse_uuid)
}

fn camel_case(kind: &str) -> String {
    let mut words = kind.split(['.', '_']);
    let mut name = words.next().unwrap_or_default().to_owned();
    for word in words {
        let mut letters = word.chars();
        name.extend(letters.next().map(|first| first.to_ascii_uppercase()));
        name.push_str(letters.as_str());
    }
    name
}

// What an operation asks for, once its type, version and payload have passed.
enum Action {
    // Boxed because it holds the rows of a whole sale.
    SaleCreate(Box<SaleCreate>),
    RefundCreate(PushedRefund),
    StaffLockReport(StaffLockReport),
    ShiftOpen(ShiftOpen),
    ShiftClose(ShiftClose),
    CashMovementCreate(CashMovementCreate),
}

// What the effect of an operation wrote.
pub(super) enum Effect {
    Applied {
        // What the operation raised on a sale, a refund or a shift.
        flags: Vec<SyncOperationFlag>,
        // The staff profile it locked, which the caller stamps after everything else.
        locked: Option<Uuid>,
    },
    // The id of a sale, a shift, a movement or a refund is held with other values.
    Clash,
    // A sale or a refund that would take the request past its movement budget, left for the next
    // request.
    Deferred,
}

// How an operation ended, once its savepoint is closed.
enum Verdict {
    Applied(Vec<SyncOperationFlag>),
    Deferred,
    Refused(Refusal),
}

type ReadPayload = fn(&PushedOp) -> Result<Action, Refusal>;

// Whether the operation can be applied as it is: the dispatch on its type, and the checks of its
// version and payload that do not need the database. An operation type adds a line to the dispatch.
fn read(op: &PushedOp) -> Result<Action, Refusal> {
    let unsupported = |field: &str| {
        Refusal::new(
            SyncOperationErrorCode::UnsupportedOperation,
            field.to_owned(),
        )
    };
    let Some(kind) = op
        .operation
        .op_type
        .as_str()
        .and_then(SyncOperationType::parse)
    else {
        return Err(unsupported("type"));
    };
    if op.operation.version.as_i64() != Some(SUPPORTED_VERSION) {
        return Err(unsupported("version"));
    }
    // The payload field of the type, and how its payload is read.
    let (own, parse): (&str, ReadPayload) = match kind {
        SyncOperationType::SaleCreate => (sale::FIELD, |op| {
            SaleCreatePayload::parse(&op.operation.sale_create)
                .map(|sale| Action::SaleCreate(Box::new(sale)))
        }),
        SyncOperationType::RefundCreate => (refund::FIELD, |op| {
            RefundCreatePayload::parse(&op.operation.refund_create).map(Action::RefundCreate)
        }),
        SyncOperationType::StaffLockReport => (PAYLOAD_FIELD, |op| {
            StaffLockReportPayload::parse(&op.operation.staff_lock_report)
                .map(Action::StaffLockReport)
        }),
        SyncOperationType::ShiftOpen => (OPEN_FIELD, |op| {
            ShiftOpenPayload::parse(&op.operation.shift_open).map(Action::ShiftOpen)
        }),
        SyncOperationType::ShiftClose => (CLOSE_FIELD, |op| {
            ShiftClosePayload::parse(&op.operation.shift_close).map(Action::ShiftClose)
        }),
        SyncOperationType::CashMovementCreate => (MOVEMENT_FIELD, |op| {
            CashMovementCreatePayload::parse(&op.operation.cash_movement_create)
                .map(Action::CashMovementCreate)
        }),
    };
    // Exactly one payload field is filled, the one of the type.
    if let Some(other) = PAYLOAD_FIELDS
        .into_iter()
        .find(|field| *field != own && op.raw.get(field).is_some_and(|value| !value.is_null()))
    {
        return Err(Refusal::new(
            SyncOperationErrorCode::InvalidPayload,
            other.to_owned(),
        ));
    }
    parse(op)
}

// The refusal that a database error of the data of an operation stands for, none for any other
// error. An id that another batch applied between the check and the insert is a clash, as it is
// when the same id is applied at another sequence.
fn refusal_of(error: &DbErr) -> Option<Refusal> {
    let state = sqlstate(error)?;
    // 54000 is a value that is too big for an index entry, which no till can fix by sending the
    // batch again, so it parks the operation like a value that is out of range.
    if !(state.starts_with("22") || state.starts_with("23") || state == "54000") {
        return None;
    }
    let code = if constraint(error).as_deref() == Some(OP_ID_INDEX) {
        SyncOperationErrorCode::ContentClash
    } else {
        SyncOperationErrorCode::InvalidPayload
    };
    let mut refusal = Refusal::root(code);
    refusal.sqlstate = Some(state);
    Some(refusal)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_type_names_its_payload_field_in_camel_case() {
        for (kind, field) in [
            ("sale.create", sale::FIELD),
            ("refund.create", refund::FIELD),
            ("shift.open", OPEN_FIELD),
            ("shift.close", CLOSE_FIELD),
            ("cash_movement.create", MOVEMENT_FIELD),
            ("staff_lock.report", PAYLOAD_FIELD),
            ("..é_x", "éX"),
            ("", ""),
        ] {
            assert_eq!(camel_case(kind), field, "{kind}");
        }
    }
}
