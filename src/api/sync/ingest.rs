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
// sequence that is already held with other content. An operation from an epoch that is no
// enrolment of the device has no place in any sequence, so it is quarantined and not acknowledged.

use std::collections::{BTreeSet, HashMap};

use sea_orm::{ConnectionTrait, DbBackend, DbErr, Statement, prelude::Uuid};
use serde_json::Value;

use super::{
    canonical,
    instant::is_utc_instant,
    push::{
        PushedOp, Refusal, SyncOperationErrorCode, SyncOperationResult, SyncOperationStatus,
        SyncOperationType,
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
const PAYLOAD_FIELDS: [&str; 5] = [
    "saleCreate",
    "shiftOpen",
    "shiftClose",
    "cashMovementCreate",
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
}

/// Processes the operations in the order of the request. The first gap stops the processing, and
/// that operation and every later one is `not_processed`. A database error that no operation caused
/// is returned and ends the batch, so nothing of it is stored.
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
    Ok(Ingested {
        results,
        last_acked_sequence,
        locked_staff: ingest.locked_staff,
    })
}

// An enrolment of the device with how far its sequence is acknowledged.
#[derive(Clone, Copy)]
struct Epoch {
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
}

impl Ingest<'_> {
    // None means the operation is past a gap and must be told so.
    async fn process(&mut self, op: &PushedOp) -> Result<Option<SyncOperationResult>, ApiError> {
        let epoch = match op.epoch {
            Some(id) => self.epoch(id).await?.map(|epoch| (id, epoch)),
            None => None,
        };
        let Some((epoch_id, epoch)) = epoch else {
            let refusal = Refusal::new(
                SyncOperationErrorCode::InvalidPayload,
                "createdEpoch".to_owned(),
            );
            self.quarantine(op, None, &refusal).await?;
            return Ok(Some(quarantined(op, refusal)));
        };
        let hash = canonical::payload_hash(&op.raw);
        if op.sequence <= epoch.acked {
            return self.replay(op, epoch_id, epoch, &hash).await.map(Some);
        }
        if op.sequence > epoch.acked + 1 {
            return Ok(None);
        }
        let refusal = match read(op) {
            Ok(action) => match self
                .apply(op, epoch_id, epoch.outlet_id, &hash, &action)
                .await?
            {
                None => {
                    self.acknowledge(epoch_id, epoch, op.sequence);
                    return Ok(Some(SyncOperationResult::new(
                        op.id,
                        op.sequence,
                        SyncOperationStatus::Applied,
                        None,
                    )));
                }
                Some(refusal) => refusal,
            },
            Err(refusal) => refusal,
        };
        self.park(op, epoch_id, epoch, &hash, &refusal).await?;
        Ok(Some(quarantined(op, refusal)))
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
                    outlet_id: row.try_get("", "outlet_id")?,
                    acked: row.try_get("", "acked")?,
                })
            })
            .transpose()
            .map_err(database_error)?;
        self.epochs.insert(id, epoch);
        Ok(epoch)
    }

    fn acknowledge(&mut self, id: Uuid, epoch: Epoch, sequence: i64) {
        self.epochs.insert(
            id,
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
        &self,
        op: &PushedOp,
        epoch_id: Uuid,
        epoch: Epoch,
        hash: &[u8],
    ) -> Result<SyncOperationResult, ApiError> {
        let row = self
            .tx
            .query_one_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "select op_id, payload_hash, outcome, code from sync_operation
                 where tenant_id = $1 and device_id = $2 and created_epoch = $3 and sequence = $4",
                [
                    self.tx.tenant_id().into(),
                    self.device_id.into(),
                    epoch_id.into(),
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
        if stored_id != op.id || stored_hash != hash {
            let refusal = Refusal::root(SyncOperationErrorCode::ContentClash);
            self.quarantine(op, Some(epoch.outlet_id), &refusal).await?;
            return Ok(quarantined(op, refusal));
        }
        // A quarantined operation stays quarantined when the answer is lost and the device asks
        // again, so the device parks it and does not think it was applied.
        match code.as_deref().and_then(SyncOperationErrorCode::parse) {
            Some(code) if outcome == "quarantined" => Ok(quarantined(op, Refusal::root(code))),
            _ => Ok(SyncOperationResult::new(
                op.id,
                op.sequence,
                SyncOperationStatus::Duplicate,
                None,
            )),
        }
    }

    // Applies the operation and stores it as applied, in a savepoint of its own so that what it
    // wrote goes with it when it fails. A failure of the data of the operation, which the database
    // says with an error of class 22 (data) or 23 (constraint), is a refusal and the batch goes on.
    // Any other failure, such as a lost connection or a statement that ran too long, is no fault of
    // the operation: it is returned and ends the batch.
    async fn apply(
        &mut self,
        op: &PushedOp,
        epoch_id: Uuid,
        outlet_id: Uuid,
        hash: &[u8],
        action: &Action,
    ) -> Result<Option<Refusal>, ApiError> {
        self.tx
            .execute_unprepared("savepoint op")
            .await
            .map_err(database_error)?;
        match self.write(op, epoch_id, outlet_id, hash, action).await {
            Ok(locked) => {
                self.tx
                    .execute_unprepared("release savepoint op")
                    .await
                    .map_err(database_error)?;
                self.locked_staff.extend(locked);
                Ok(None)
            }
            Err(error) => {
                let Some(refusal) = refusal_of(&error) else {
                    return Err(database_error(error));
                };
                // Released as well, so the savepoints do not nest from one operation to the next.
                self.tx
                    .execute_unprepared("rollback to savepoint op")
                    .await
                    .map_err(database_error)?;
                self.tx
                    .execute_unprepared("release savepoint op")
                    .await
                    .map_err(database_error)?;
                Ok(Some(refusal))
            }
        }
    }

    // The row that acknowledges the operation goes in first, so an id that is applied already
    // fails here, before the effect takes a lock or changes anything, and that is a clash. Returns
    // the profile the operation locked.
    async fn write(
        &self,
        op: &PushedOp,
        epoch_id: Uuid,
        outlet_id: Uuid,
        hash: &[u8],
        action: &Action,
    ) -> Result<Option<Uuid>, DbErr> {
        self.store(op, epoch_id, hash, "applied", None).await?;
        match action {
            Action::StaffLockReport(report) => {
                staff_lock::apply(
                    self.tx,
                    self.device_id,
                    self.device_revoked,
                    outlet_id,
                    report,
                )
                .await
            }
        }
    }

    async fn store(
        &self,
        op: &PushedOp,
        epoch_id: Uuid,
        hash: &[u8],
        outcome: &str,
        code: Option<&str>,
    ) -> Result<(), DbErr> {
        self.tx
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "insert into sync_operation
                     (tenant_id, device_id, created_epoch, sequence, op_id, op_type, op_version,
                      payload_hash, outcome, code)
                 values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
                [
                    self.tx.tenant_id().into(),
                    self.device_id.into(),
                    epoch_id.into(),
                    op.sequence.into(),
                    op.id.into(),
                    clean_text(&op.operation.op_type).into(),
                    op.operation
                        .version
                        .as_i64()
                        .and_then(|version| i32::try_from(version).ok())
                        .into(),
                    hash.to_vec().into(),
                    outcome.into(),
                    code.map(str::to_owned).into(),
                ],
            ))
            .await?;
        Ok(())
    }

    // Keeps an operation aside and acknowledges its sequence.
    async fn park(
        &mut self,
        op: &PushedOp,
        epoch_id: Uuid,
        epoch: Epoch,
        hash: &[u8],
        refusal: &Refusal,
    ) -> Result<(), ApiError> {
        self.quarantine(op, Some(epoch.outlet_id), refusal).await?;
        self.store(
            op,
            epoch_id,
            hash,
            "quarantined",
            Some(refusal.code.as_str()),
        )
        .await
        .map_err(database_error)?;
        self.acknowledge(epoch_id, epoch, op.sequence);
        Ok(())
    }

    // The operation as received, and the alert that tells Lumio staff to look at it. The alert
    // names the operation and never holds its payload, nor the text of a database error, which can
    // quote the key values of the row.
    async fn quarantine(
        &self,
        op: &PushedOp,
        outlet_id: Option<Uuid>,
        refusal: &Refusal,
    ) -> Result<(), ApiError> {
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
                "select pg_input_is_valid($1::text, 'timestamptz') as instant,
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
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "insert into sync_quarantine
                     (tenant_id, device_id, created_epoch, sequence, op_id, code, outlet_id,
                      op_created_at, operation)
                 values ($1, $2, $3, $4, $5, $6, $7, $8::timestamptz, $9::text::jsonb)",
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
                ],
            ))
            .await
            .map_err(database_error)?;
        tracing::error!(
            alert = "sync_quarantine",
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
        Ok(())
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

// What an operation asks for, once its type, version and payload have passed.
enum Action {
    StaffLockReport(StaffLockReport),
}

// Whether the operation can be applied as it is: the dispatch on its type, and the checks of its
// version and payload that do not need the database.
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
    // Exactly one payload field is filled, the one of the type.
    let own = match kind {
        SyncOperationType::StaffLockReport => PAYLOAD_FIELD,
    };
    if let Some(other) = PAYLOAD_FIELDS
        .into_iter()
        .find(|field| *field != own && op.raw.get(field).is_some_and(|value| !value.is_null()))
    {
        return Err(Refusal::new(
            SyncOperationErrorCode::InvalidPayload,
            other.to_owned(),
        ));
    }
    match kind {
        SyncOperationType::StaffLockReport => {
            StaffLockReportPayload::parse(&op.operation.staff_lock_report)
                .map(Action::StaffLockReport)
        }
    }
}

// The refusal that a database error of the data of an operation stands for, none for any other
// error. An id that another batch applied between the check and the insert is a clash, as it is
// when the same id is applied at another sequence.
fn refusal_of(error: &DbErr) -> Option<Refusal> {
    let state = sqlstate(error)?;
    if !(state.starts_with("22") || state.starts_with("23")) {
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
