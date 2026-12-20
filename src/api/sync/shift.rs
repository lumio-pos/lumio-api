// The operations `shift.open`, `shift.close` and `cash_movement.create`: a till opens a shift, takes
// cash in and out of the drawer and closes it (`docs/contract/shifts-till-close.md`, "Sync
// operations and payloads").
//
// These are facts that already happened, so an operation is never quarantined for a payload
// problem the server can still store: it is applied, and the shift gets a flag. Only an operation
// that cannot be read, or that reuses an id with other values, is refused. A shift operation never
// stamps a change and never takes the change counter, because no till pulls a shift. Every
// statement locks in one order, the device row of the push, then the row of the shift, then the
// rest, so two batches that touch one shift wait for each other and never deadlock.

use std::collections::BTreeSet;

use sea_orm::{ConnectionTrait, DbBackend, DbErr, QueryResult, Statement, prelude::Uuid};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use utoipa::ToSchema;

use super::{
    instant::is_utc_instant,
    push::{Refusal, SyncOperationErrorCode, parse_uuid},
};
use crate::{
    api::shifts::{MAX_AMOUNT, ShiftFlag},
    audit::{self, Actor},
    db::TenantTx,
    permission::Permission,
};

// The names of the payload fields of the operations. A test of `push.rs` keeps them equal to the
// ones in the schema.
pub(super) const OPEN_FIELD: &str = "shiftOpen";
pub(super) const CLOSE_FIELD: &str = "shiftClose";
pub(super) const MOVEMENT_FIELD: &str = "cashMovementCreate";

// A till clock that runs a little ahead of the server is normal, and one that is older than the
// lock of an offline till is wrong.
const CLOCK_AHEAD: &str = "5 minutes";
const CLOCK_BEHIND: &str = "7 days";
// The note a till is meant to send, and the most the server stores. A note longer than the store
// is a payload the server cannot read, because a megabyte of text would sit in every movement page.
const NOTE_MAX: usize = 200;
const NOTE_STORE_MAX: usize = 1000;

/// What a pushed cash movement is.
///
/// - `pay_in`: cash put in the drawer.
/// - `pay_out`: cash taken out of the drawer.
#[derive(Clone, Copy, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[schema(examples("pay_in"))]
pub(in crate::api) enum CashMovementPayloadKind {
    PayIn,
    PayOut,
}

impl CashMovementPayloadKind {
    fn name(self) -> &'static str {
        match self {
            Self::PayIn => "pay_in",
            Self::PayOut => "pay_out",
        }
    }
}

/// The payload of a `shift.open` operation: a till opened a shift.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(in crate::api) struct ShiftOpenPayload {
    /// Shift id made on the till. An operation that opens a shift the server holds already, with the same values, changes nothing.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8e10")
    )]
    shift_id: String,
    /// The till clock when the shift was opened, in UTC.
    #[schema(format = DateTime, examples("2026-12-20T09:00:00.000Z"))]
    opened_at: String,
    /// The staff member who opened the shift.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8c20")
    )]
    opened_by_staff_id: String,
    /// Cash in the drawer when the shift opened, in rupiah, from -10000000000000 to 10000000000000. A negative number is kept as sent and flags the shift `value_out_of_range`.
    #[schema(format = Int64, minimum = -10000000000000_i64, maximum = 10000000000000_i64, examples(500_000))]
    opening_float: i64,
}

/// The payload of a `shift.close` operation: a till closed a shift.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(in crate::api) struct ShiftClosePayload {
    /// The shift to close. A shift the server does not know is kept aside and flags the result `unknown_reference`.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8e10")
    )]
    shift_id: String,
    /// The till clock when the shift was closed, in UTC.
    #[schema(format = DateTime, examples("2026-12-20T17:00:00.000Z"))]
    closed_at: String,
    /// The staff member who closed the shift.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8c20")
    )]
    closed_by_staff_id: String,
    /// The cash counted in the drawer, in rupiah, from -10000000000000 to 10000000000000. A count is required to close. A negative number is kept as sent and flags the shift `value_out_of_range`.
    #[schema(format = Int64, minimum = -10000000000000_i64, maximum = 10000000000000_i64, examples(745_000))]
    counted_cash: i64,
}

/// The payload of a `cash_movement.create` operation: cash went in or out of the drawer of a shift.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(in crate::api) struct CashMovementCreatePayload {
    /// Movement id made on the till. An operation that creates a movement the server holds already, with the same values, changes nothing.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8e20")
    )]
    movement_id: String,
    /// The shift the cash moved in. The movement counts also when the shift is closed, or not known yet.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8e10")
    )]
    shift_id: String,
    #[schema(inline)]
    kind: CashMovementPayloadKind,
    /// The amount in rupiah, positive, up to 10000000000000. The kind gives the direction. A number below 1 is kept as sent and flags the shift `value_out_of_range`.
    #[schema(format = Int64, minimum = -10000000000000_i64, maximum = 10000000000000_i64, examples(10_000))]
    amount: i64,
    /// The reason the cashier typed, 1 to 200 characters, up to 1000 characters kept. A note that is empty, blank, over 200 characters or holds a control character is kept as sent and flags the shift `value_out_of_range`.
    #[schema(max_length = 1000, examples("Change for the parking attendant"))]
    note: String,
    /// The till clock when the movement was made, in UTC.
    #[schema(format = DateTime, examples("2026-12-20T10:15:00.000Z"))]
    created_at: String,
    /// The staff member who was signed in.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8c20")
    )]
    created_by_staff_id: String,
}

/// What the server needs of a `shift.open` that passed its checks.
pub(super) struct ShiftOpen {
    shift_id: Uuid,
    opened_at: String,
    opened_by: Uuid,
    opening_float: i64,
}

/// What the server needs of a `shift.close` that passed its checks.
pub(super) struct ShiftClose {
    shift_id: Uuid,
    closed_at: String,
    closed_by: Uuid,
    counted_cash: i64,
}

/// What the server needs of a `cash_movement.create` that passed its checks.
pub(super) struct CashMovementCreate {
    movement_id: Uuid,
    shift_id: Uuid,
    kind: CashMovementPayloadKind,
    amount: i64,
    note: String,
    created_at: String,
    created_by: Uuid,
}

// The checks the three payloads share. The field of a refusal is the first that breaks a rule, in
// the order of the schema. A payload that is no object, or has a missing field or a field of the
// wrong type, is refused as a whole.
struct Reader {
    payload: &'static str,
}

impl Reader {
    fn refuse(&self, field: Option<&str>) -> Refusal {
        Refusal::new(
            SyncOperationErrorCode::InvalidPayload,
            field.map_or_else(
                || self.payload.to_owned(),
                |field| format!("{}.{field}", self.payload),
            ),
        )
    }

    fn read<T: DeserializeOwned>(&self, value: &Value) -> Result<T, Refusal> {
        // An array would also deserialise, by position, and is not the schema.
        if !value.is_object() {
            return Err(self.refuse(None));
        }
        T::deserialize(value).map_err(|_| self.refuse(None))
    }

    fn uuid(&self, text: &str, field: &str) -> Result<Uuid, Refusal> {
        parse_uuid(text).ok_or_else(|| self.refuse(Some(field)))
    }

    fn instant(&self, text: String, field: &str) -> Result<String, Refusal> {
        if is_utc_instant(&text) {
            Ok(text)
        } else {
            Err(self.refuse(Some(field)))
        }
    }

    // An amount beyond the cap would overflow the sums of the shift, and the database would refuse
    // it with no field to name.
    fn amount(&self, amount: i64, field: &str) -> Result<i64, Refusal> {
        if (-MAX_AMOUNT..=MAX_AMOUNT).contains(&amount) {
            Ok(amount)
        } else {
            Err(self.refuse(Some(field)))
        }
    }
}

impl ShiftOpenPayload {
    pub(super) fn parse(value: &Value) -> Result<ShiftOpen, Refusal> {
        let reader = Reader {
            payload: OPEN_FIELD,
        };
        let payload: Self = reader.read(value)?;
        Ok(ShiftOpen {
            shift_id: reader.uuid(&payload.shift_id, "shiftId")?,
            opened_at: reader.instant(payload.opened_at, "openedAt")?,
            opened_by: reader.uuid(&payload.opened_by_staff_id, "openedByStaffId")?,
            opening_float: reader.amount(payload.opening_float, "openingFloat")?,
        })
    }
}

impl ShiftClosePayload {
    pub(super) fn parse(value: &Value) -> Result<ShiftClose, Refusal> {
        let reader = Reader {
            payload: CLOSE_FIELD,
        };
        let payload: Self = reader.read(value)?;
        Ok(ShiftClose {
            shift_id: reader.uuid(&payload.shift_id, "shiftId")?,
            closed_at: reader.instant(payload.closed_at, "closedAt")?,
            closed_by: reader.uuid(&payload.closed_by_staff_id, "closedByStaffId")?,
            counted_cash: reader.amount(payload.counted_cash, "countedCash")?,
        })
    }
}

impl CashMovementCreatePayload {
    pub(super) fn parse(value: &Value) -> Result<CashMovementCreate, Refusal> {
        let reader = Reader {
            payload: MOVEMENT_FIELD,
        };
        let payload: Self = reader.read(value)?;
        let movement_id = reader.uuid(&payload.movement_id, "movementId")?;
        let shift_id = reader.uuid(&payload.shift_id, "shiftId")?;
        let amount = reader.amount(payload.amount, "amount")?;
        // Text cannot hold a NUL.
        if payload.note.contains('\0') || payload.note.chars().count() > NOTE_STORE_MAX {
            return Err(reader.refuse(Some("note")));
        }
        Ok(CashMovementCreate {
            movement_id,
            shift_id,
            kind: payload.kind,
            amount,
            note: payload.note,
            created_at: reader.instant(payload.created_at, "createdAt")?,
            created_by: reader.uuid(&payload.created_by_staff_id, "createdByStaffId")?,
        })
    }
}

// Why a flag was raised, kept on the record and never in the result of the push
// (`docs/contract/shifts-till-close.md`, "Operations"). Not an `ApiError`: no request is refused
// with it.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum FlagReason {
    ShiftUnknown,
    ValueOutOfRange,
    StaffUnknown,
}

impl FlagReason {
    fn code(self) -> &'static str {
        match self {
            Self::ShiftUnknown => "E-150010",
            Self::ValueOutOfRange => "E-150011",
            Self::StaffUnknown => "E-150012",
        }
    }
}

// What one operation found odd. Both are sets, so a value is there once and in a fixed order.
#[derive(Default)]
struct Raised {
    flags: BTreeSet<ShiftFlag>,
    reasons: BTreeSet<FlagReason>,
}

impl Raised {
    fn flag(&mut self, flag: ShiftFlag) {
        self.flags.insert(flag);
    }

    fn flag_for(&mut self, flag: ShiftFlag, reason: FlagReason) {
        self.flags.insert(flag);
        self.reasons.insert(reason);
    }

    fn flag_names(&self) -> Vec<&'static str> {
        self.flags.iter().map(|flag| flag.name()).collect()
    }

    fn reason_codes(&self) -> Vec<&'static str> {
        self.reasons.iter().map(|reason| reason.code()).collect()
    }

    fn into_flags(self) -> Vec<ShiftFlag> {
        self.flags.into_iter().collect()
    }
}

/// What the effect of an operation was.
pub(super) enum Effect {
    /// Applied, with the flags it raised. An operation that changed nothing raises none.
    Done(Vec<ShiftFlag>),
    /// The id of the shift or the movement is held already with other values.
    Clash,
}

fn statement(sql: &str, values: impl IntoIterator<Item = sea_orm::Value>) -> Statement {
    Statement::from_sql_and_values(DbBackend::Postgres, sql, values)
}

fn flag_texts(names: Vec<&'static str>) -> Vec<String> {
    names.into_iter().map(str::to_owned).collect()
}

// Whether the till clock of an operation is beyond what a synced clock gives. The one place that
// says so, which the sales operations use too.
pub(super) async fn clock_out_of_range(tx: &TenantTx, at: &str) -> Result<bool, DbErr> {
    let row = tx
        .query_one_raw(statement(
            "select $1::timestamptz > now() + $2::interval
                    or $1::timestamptz < now() - $3::interval as out_of_range",
            [at.into(), CLOCK_AHEAD.into(), CLOCK_BEHIND.into()],
        ))
        .await?
        .ok_or_else(|| DbErr::RecordNotFound("clock check".to_owned()))?;
    row.try_get("", "out_of_range")
}

// What the staff member and the clock say about an operation, at the time it is ingested. The
// role is the one the staff member holds now, which is the best the server can know of the role
// when the till made the operation. A profile that was deactivated since still counts, because the
// operation came before. A profile the tenant does not hold has no role to lack anything, so it
// raises `unknown_reference`. Returns whether the profile exists, because the audit entry can name
// it only then.
async fn check(
    tx: &TenantTx,
    staff_id: Uuid,
    permission: Permission,
    at: &str,
    raised: &mut Raised,
) -> Result<bool, DbErr> {
    let role = tx
        .query_one_raw(statement(
            "select r.is_owner, r.permissions
             from staff s join role r on r.tenant_id = s.tenant_id and r.id = s.role_id
             where s.tenant_id = $1 and s.id = $2",
            [tx.tenant_id().into(), staff_id.into()],
        ))
        .await?;
    let known = match role {
        Some(row) => {
            let is_owner: bool = row.try_get("", "is_owner")?;
            let permissions: Vec<String> = row.try_get("", "permissions")?;
            if !is_owner && !permissions.iter().any(|held| held == permission.name()) {
                raised.flag(ShiftFlag::StaffLackedPermission);
            }
            true
        }
        None => {
            raised.flag_for(ShiftFlag::UnknownReference, FlagReason::StaffUnknown);
            false
        }
    };
    if clock_out_of_range(tx, at).await? {
        raised.flag(ShiftFlag::ClockOutOfRange);
    }
    Ok(known)
}

// Names the profile in the audit entry only when it exists, because the entry holds a foreign key
// to the profile and a till can send an id the tenant never had.
fn actor(known: bool, staff_id: Uuid, device_id: Uuid) -> Actor {
    if known {
        Actor::StaffOnDevice {
            staff_id,
            device_id,
        }
    } else {
        Actor::Device(device_id)
    }
}

// Whether a note is one a till is meant to send.
fn note_in_range(note: &str) -> bool {
    (1..=NOTE_MAX).contains(&note.chars().count())
        && !note.trim().is_empty()
        && !note.chars().any(char::is_control)
}

// Adds what the operation raised to the shift.
async fn raise(tx: &TenantTx, shift_id: Uuid, raised: &Raised) -> Result<(), DbErr> {
    if raised.flags.is_empty() {
        return Ok(());
    }
    tx.execute_raw(statement(
        "update shift
         set flags = array(select distinct f from unnest(flags || $3::text[]) as f order by f),
             flag_reasons = array(select distinct r from unnest(flag_reasons || $4::text[]) as r
                                  order by r)
         where tenant_id = $1 and id = $2",
        [
            tx.tenant_id().into(),
            shift_id.into(),
            flag_texts(raised.flag_names()).into(),
            flag_texts(raised.reason_codes()).into(),
        ],
    ))
    .await?;
    Ok(())
}

// The operation as the server read it, for a close or a movement that names no known shift.
async fn keep_orphan(
    tx: &TenantTx,
    device_id: Uuid,
    outlet_id: Uuid,
    op_id: Uuid,
    shift_id: Uuid,
    op_type: &str,
    payload: &Value,
) -> Result<(), DbErr> {
    tx.execute_raw(statement(
        "insert into shift_orphan_op
             (tenant_id, op_id, device_id, outlet_id, shift_id, op_type, payload)
         values ($1, $2, $3, $4, $5, $6, $7::text::jsonb)",
        [
            tx.tenant_id().into(),
            op_id.into(),
            device_id.into(),
            outlet_id.into(),
            shift_id.into(),
            op_type.into(),
            payload.to_string().into(),
        ],
    ))
    .await?;
    Ok(())
}

fn same(row: Option<QueryResult>) -> Result<bool, DbErr> {
    row.ok_or_else(|| DbErr::RecordNotFound("the row of a repeated id".to_owned()))?
        .try_get("", "same")
}

/// Applies a `shift.open`. A shift that the server holds already with the same values is left as it
/// is, and one with other values is a clash.
pub(super) async fn open(
    tx: &TenantTx,
    device_id: Uuid,
    outlet_id: Uuid,
    open: &ShiftOpen,
) -> Result<Effect, DbErr> {
    let mut raised = Raised::default();
    let known = check(
        tx,
        open.opened_by,
        Permission::ShiftsOpen,
        &open.opened_at,
        &mut raised,
    )
    .await?;
    if open.opening_float < 0 {
        raised.flag_for(ShiftFlag::ValueOutOfRange, FlagReason::ValueOutOfRange);
    }
    let second: bool = tx
        .query_one_raw(statement(
            "select exists (select 1 from shift
                            where tenant_id = $1 and device_id = $2 and status = 'open'
                              and id <> $3) as second",
            [
                tx.tenant_id().into(),
                device_id.into(),
                open.shift_id.into(),
            ],
        ))
        .await?
        .ok_or_else(|| DbErr::RecordNotFound("second open check".to_owned()))?
        .try_get("", "second")?;
    if second {
        raised.flag(ShiftFlag::SecondOpenOnDevice);
    }
    // What reached the server before the open: the cash that moved in the shift, and a close.
    let earlier = tx
        .query_one_raw(statement(
            "select coalesce(sum(amount) filter (where kind = 'pay_in'), 0)::bigint as pay_ins,
                    coalesce(sum(amount) filter (where kind = 'pay_out'), 0)::bigint as pay_outs,
                    exists (select 1 from shift_orphan_op
                            where tenant_id = $1 and shift_id = $2) as orphan
             from cash_movement where tenant_id = $1 and shift_id = $2",
            [tx.tenant_id().into(), open.shift_id.into()],
        ))
        .await?
        .ok_or_else(|| DbErr::RecordNotFound("earlier operations".to_owned()))?;
    if earlier.try_get::<bool>("", "orphan")? {
        raised.flag_for(ShiftFlag::UnknownReference, FlagReason::ShiftUnknown);
    }
    let inserted = tx
        .execute_raw(statement(
            "insert into shift
                 (tenant_id, id, outlet_id, device_id, business_date, opened_at, opened_by,
                  opening_float, pay_ins, pay_outs, flags, flag_reasons)
             values ($1, $2, $3, $4, business_date($5::timestamptz, $3), $5::timestamptz, $6, $7,
                     $8, $9, $10::text[], $11::text[])
             on conflict (tenant_id, id) do nothing",
            [
                tx.tenant_id().into(),
                open.shift_id.into(),
                outlet_id.into(),
                device_id.into(),
                open.opened_at.clone().into(),
                open.opened_by.into(),
                open.opening_float.into(),
                earlier.try_get::<i64>("", "pay_ins")?.into(),
                earlier.try_get::<i64>("", "pay_outs")?.into(),
                flag_texts(raised.flag_names()).into(),
                flag_texts(raised.reason_codes()).into(),
            ],
        ))
        .await?
        .rows_affected();
    if inserted == 0 {
        let same = same(
            tx.query_one_raw(statement(
                "select device_id = $3 and opened_at = $4::timestamptz and opened_by = $5
                        and opening_float = $6 as same
                 from shift where tenant_id = $1 and id = $2",
                [
                    tx.tenant_id().into(),
                    open.shift_id.into(),
                    device_id.into(),
                    open.opened_at.clone().into(),
                    open.opened_by.into(),
                    open.opening_float.into(),
                ],
            ))
            .await?,
        )?;
        return Ok(if same {
            Effect::Done(Vec::new())
        } else {
            Effect::Clash
        });
    }
    audit::record(
        tx,
        actor(known, open.opened_by, device_id),
        "shift.open",
        "shift",
        open.shift_id,
        None,
        Some(json!({
            "openedAt": open.opened_at,
            "openedBy": open.opened_by.to_string(),
            "openingFloat": open.opening_float,
            "flags": raised.flag_names(),
        })),
    )
    .await?;
    Ok(Effect::Done(raised.into_flags()))
}

/// Applies a `shift.close`. A close of a shift the server does not know is kept aside. A close of a
/// shift that is closed already never loses a count: after a force close the count of the till
/// shows, and after a close from the till the first close stays and the second is kept in the
/// audit log.
pub(super) async fn close(
    tx: &TenantTx,
    device_id: Uuid,
    outlet_id: Uuid,
    op_id: Uuid,
    close: &ShiftClose,
) -> Result<Effect, DbErr> {
    let held = tx
        .query_one_raw(statement(
            "select status, close_source,
                    coalesce(close_source = 'device' and device_id = $3
                             and closed_at = $4::timestamptz and closed_by = $5
                             and counted_cash = $6, false) as repeat
             from shift where tenant_id = $1 and id = $2 for no key update",
            [
                tx.tenant_id().into(),
                close.shift_id.into(),
                device_id.into(),
                close.closed_at.clone().into(),
                close.closed_by.into(),
                close.counted_cash.into(),
            ],
        ))
        .await?;
    let (status, source, repeat) = match &held {
        Some(row) => (
            Some(row.try_get::<String>("", "status")?),
            row.try_get::<Option<String>>("", "close_source")?,
            row.try_get::<bool>("", "repeat")?,
        ),
        None => (None, None, false),
    };
    if repeat {
        return Ok(Effect::Done(Vec::new()));
    }
    let mut raised = Raised::default();
    let known = check(
        tx,
        close.closed_by,
        Permission::ShiftsClose,
        &close.closed_at,
        &mut raised,
    )
    .await?;
    if close.counted_cash < 0 {
        raised.flag_for(ShiftFlag::ValueOutOfRange, FlagReason::ValueOutOfRange);
    }
    // The count of a close that lost to the first one is not applied.
    let applied = status.as_deref() != Some("closed") || source.as_deref() == Some("back_office");
    match status.as_deref() {
        None => {
            raised.flag_for(ShiftFlag::UnknownReference, FlagReason::ShiftUnknown);
            keep_orphan(
                tx,
                device_id,
                outlet_id,
                op_id,
                close.shift_id,
                "shift.close",
                &json!({
                    "shiftId": close.shift_id.to_string(),
                    "closedAt": close.closed_at,
                    "closedByStaffId": close.closed_by.to_string(),
                    "countedCash": close.counted_cash,
                }),
            )
            .await?;
        }
        Some(status) => {
            if status == "closed" {
                raised.flag(ShiftFlag::OpsAfterClose);
            }
            if applied {
                tx.execute_raw(statement(
                    "update shift
                     set status = 'closed', closed_at = $3::timestamptz, close_received_at = now(),
                         closed_by = $4, close_source = 'device', counted_cash = $5
                     where tenant_id = $1 and id = $2",
                    [
                        tx.tenant_id().into(),
                        close.shift_id.into(),
                        close.closed_at.clone().into(),
                        close.closed_by.into(),
                        close.counted_cash.into(),
                    ],
                ))
                .await?;
            }
            raise(tx, close.shift_id, &raised).await?;
        }
    }
    audit::record(
        tx,
        actor(known, close.closed_by, device_id),
        "shift.close",
        "shift",
        close.shift_id,
        None,
        Some(json!({
            "closedAt": close.closed_at,
            "closedBy": close.closed_by.to_string(),
            "countedCash": close.counted_cash,
            "applied": applied && status.is_some(),
            "flags": raised.flag_names(),
        })),
    )
    .await?;
    Ok(Effect::Done(raised.into_flags()))
}

/// Applies a `cash_movement.create`. The cash counts in its shift also when the shift is closed.
/// A movement of a shift the server does not know is stored too, and the shift counts it when it
/// arrives. A movement that the server holds already with the same values is left as it is, and
/// one with other values is a clash.
pub(super) async fn movement(
    tx: &TenantTx,
    device_id: Uuid,
    outlet_id: Uuid,
    op_id: Uuid,
    movement: &CashMovementCreate,
) -> Result<Effect, DbErr> {
    let status: Option<String> = tx
        .query_one_raw(statement(
            "select status from shift where tenant_id = $1 and id = $2 for no key update",
            [tx.tenant_id().into(), movement.shift_id.into()],
        ))
        .await?
        .map(|row| row.try_get("", "status"))
        .transpose()?;
    let inserted = tx
        .execute_raw(statement(
            "insert into cash_movement
                 (tenant_id, id, shift_id, kind, amount, note, created_by, created_at)
             values ($1, $2, $3, $4, $5, $6, $7, $8::timestamptz)
             on conflict (tenant_id, id) do nothing",
            [
                tx.tenant_id().into(),
                movement.movement_id.into(),
                movement.shift_id.into(),
                movement.kind.name().into(),
                movement.amount.into(),
                movement.note.clone().into(),
                movement.created_by.into(),
                movement.created_at.clone().into(),
            ],
        ))
        .await?
        .rows_affected();
    if inserted == 0 {
        let same = same(
            tx.query_one_raw(statement(
                "select shift_id = $3 and kind = $4 and amount = $5 and note is not distinct from $6
                        and created_at = $7::timestamptz and created_by = $8 as same
                 from cash_movement where tenant_id = $1 and id = $2",
                [
                    tx.tenant_id().into(),
                    movement.movement_id.into(),
                    movement.shift_id.into(),
                    movement.kind.name().into(),
                    movement.amount.into(),
                    movement.note.clone().into(),
                    movement.created_at.clone().into(),
                    movement.created_by.into(),
                ],
            ))
            .await?,
        )?;
        return Ok(if same {
            Effect::Done(Vec::new())
        } else {
            Effect::Clash
        });
    }
    let mut raised = Raised::default();
    let known = check(
        tx,
        movement.created_by,
        Permission::ShiftsCashMovement,
        &movement.created_at,
        &mut raised,
    )
    .await?;
    if movement.amount < 1 || !note_in_range(&movement.note) {
        raised.flag_for(ShiftFlag::ValueOutOfRange, FlagReason::ValueOutOfRange);
    }
    match status.as_deref() {
        None => {
            raised.flag_for(ShiftFlag::UnknownReference, FlagReason::ShiftUnknown);
            keep_orphan(
                tx,
                device_id,
                outlet_id,
                op_id,
                movement.shift_id,
                "cash_movement.create",
                &json!({
                    "movementId": movement.movement_id.to_string(),
                    "shiftId": movement.shift_id.to_string(),
                    "kind": movement.kind.name(),
                    "amount": movement.amount,
                    "note": movement.note,
                    "createdAt": movement.created_at,
                    "createdByStaffId": movement.created_by.to_string(),
                }),
            )
            .await?;
        }
        Some(status) => {
            if status == "closed" {
                raised.flag(ShiftFlag::OpsAfterClose);
            }
            let (pay_in, pay_out) = match movement.kind {
                CashMovementPayloadKind::PayIn => (movement.amount, 0),
                CashMovementPayloadKind::PayOut => (0, movement.amount),
            };
            tx.execute_raw(statement(
                "update shift set pay_ins = pay_ins + $3, pay_outs = pay_outs + $4
                 where tenant_id = $1 and id = $2",
                [
                    tx.tenant_id().into(),
                    movement.shift_id.into(),
                    pay_in.into(),
                    pay_out.into(),
                ],
            ))
            .await?;
            raise(tx, movement.shift_id, &raised).await?;
        }
    }
    audit::record(
        tx,
        actor(known, movement.created_by, device_id),
        "cash_movement.create",
        "cash_movement",
        movement.movement_id,
        None,
        Some(json!({
            "shiftId": movement.shift_id.to_string(),
            "kind": movement.kind.name(),
            "amount": movement.amount,
            "note": movement.note,
            "createdAt": movement.created_at,
            "createdBy": movement.created_by.to_string(),
            "flags": raised.flag_names(),
        })),
    )
    .await?;
    Ok(Effect::Done(raised.into_flags()))
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use utoipa::PartialSchema;

    use super::*;

    fn open_payload() -> Value {
        json!({
            "shiftId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8e10",
            "openedAt": "2026-12-20T09:00:00.000Z",
            "openedByStaffId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8c20",
            "openingFloat": 500_000,
        })
    }

    fn close_payload() -> Value {
        json!({
            "shiftId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8e10",
            "closedAt": "2026-12-20T17:00:00.000Z",
            "closedByStaffId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8c20",
            "countedCash": 745_000,
        })
    }

    fn movement_payload() -> Value {
        json!({
            "movementId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8e20",
            "shiftId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8e10",
            "kind": "pay_in",
            "amount": 10_000,
            "note": "Change",
            "createdAt": "2026-12-20T10:15:00.000Z",
            "createdByStaffId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8c20",
        })
    }

    fn refused_field<T>(result: Result<T, Refusal>) -> String {
        result
            .map(|_| ())
            .expect_err("the payload is refused")
            .field
    }

    fn changed(payload: Value, field: &str, value: Value) -> Value {
        let mut payload = payload;
        payload[field] = value;
        payload
    }

    #[test]
    fn a_payload_that_follows_the_schema_passes_and_an_unknown_field_is_ignored() {
        let extra = |payload: Value| changed(payload, "extra", json!("x"));
        assert!(ShiftOpenPayload::parse(&extra(open_payload())).is_ok());
        assert!(ShiftClosePayload::parse(&extra(close_payload())).is_ok());
        assert!(CashMovementCreatePayload::parse(&extra(movement_payload())).is_ok());
    }

    #[test]
    fn a_value_that_is_stored_and_flagged_passes_the_read() {
        let open = |value: i64| {
            ShiftOpenPayload::parse(&changed(open_payload(), "openingFloat", json!(value)))
        };
        for value in [-1, 0, MAX_AMOUNT, -MAX_AMOUNT] {
            assert!(open(value).is_ok(), "{value}");
        }
        let movement = |field: &str, value: Value| {
            CashMovementCreatePayload::parse(&changed(movement_payload(), field, value))
        };
        for (field, value) in [
            ("amount", json!(0)),
            ("amount", json!(-5)),
            ("note", json!("")),
            ("note", json!("  ")),
            ("note", json!("x".repeat(NOTE_STORE_MAX))),
            ("note", json!("tab\there")),
        ] {
            assert!(movement(field, value.clone()).is_ok(), "{field} {value}");
        }
    }

    #[test]
    fn the_refusal_names_the_first_field_that_breaks_a_rule() {
        let open = |field: &str, value: Value| {
            refused_field(ShiftOpenPayload::parse(&changed(
                open_payload(),
                field,
                value,
            )))
        };
        assert_eq!(open("shiftId", json!("nope")), "shiftOpen.shiftId");
        assert_eq!(open("openedAt", json!("now")), "shiftOpen.openedAt");
        assert_eq!(
            open("openedByStaffId", json!("nope")),
            "shiftOpen.openedByStaffId"
        );
        assert_eq!(
            open("openingFloat", json!(MAX_AMOUNT + 1)),
            "shiftOpen.openingFloat"
        );
        assert_eq!(open("openingFloat", json!(1.5)), "shiftOpen");
        assert_eq!(open("openingFloat", json!("5")), "shiftOpen");
        assert_eq!(open("openingFloat", json!(u64::MAX)), "shiftOpen");

        let close = |field: &str, value: Value| {
            refused_field(ShiftClosePayload::parse(&changed(
                close_payload(),
                field,
                value,
            )))
        };
        assert_eq!(close("closedAt", json!("")), "shiftClose.closedAt");
        assert_eq!(
            close("countedCash", json!(-MAX_AMOUNT - 1)),
            "shiftClose.countedCash"
        );
        let mut no_count = close_payload();
        no_count.as_object_mut().unwrap().remove("countedCash");
        assert_eq!(
            refused_field(ShiftClosePayload::parse(&no_count)),
            "shiftClose"
        );

        let movement = |field: &str, value: Value| {
            refused_field(CashMovementCreatePayload::parse(&changed(
                movement_payload(),
                field,
                value,
            )))
        };
        assert_eq!(
            movement("movementId", json!("nope")),
            "cashMovementCreate.movementId"
        );
        assert_eq!(
            movement("amount", json!(MAX_AMOUNT + 1)),
            "cashMovementCreate.amount"
        );
        assert_eq!(
            movement("note", json!("a\u{0}b")),
            "cashMovementCreate.note"
        );
        assert_eq!(
            movement("note", json!("x".repeat(NOTE_STORE_MAX + 1))),
            "cashMovementCreate.note"
        );
        assert_eq!(movement("kind", json!("cash_refund")), "cashMovementCreate");
        let mut no_note = movement_payload();
        no_note.as_object_mut().unwrap().remove("note");
        assert_eq!(
            refused_field(CashMovementCreatePayload::parse(&no_note)),
            "cashMovementCreate"
        );
        for whole in [json!({}), json!("text"), json!([1, 2])] {
            assert_eq!(refused_field(ShiftOpenPayload::parse(&whole)), "shiftOpen");
        }
    }

    #[test]
    fn only_a_note_of_1_to_200_printable_characters_is_in_range() {
        for note in ["a", "x".repeat(NOTE_MAX).as_str(), "uang parkir"] {
            assert!(note_in_range(note), "{note}");
        }
        for note in [
            "",
            " ",
            "\u{a0}",
            "x".repeat(NOTE_MAX + 1).as_str(),
            "a\nb",
            "a\u{7}b",
        ] {
            assert!(!note_in_range(note), "{note:?}");
        }
        // Counted in characters, not bytes.
        assert!(note_in_range(&"é".repeat(NOTE_MAX)));
    }

    #[test]
    fn the_schema_states_the_limits_of_the_read() {
        let amount = |schema: Value, field: &str| schema["properties"][field].clone();
        for (schema, field) in [
            (
                serde_json::to_value(ShiftOpenPayload::schema()).unwrap(),
                "openingFloat",
            ),
            (
                serde_json::to_value(ShiftClosePayload::schema()).unwrap(),
                "countedCash",
            ),
            (
                serde_json::to_value(CashMovementCreatePayload::schema()).unwrap(),
                "amount",
            ),
        ] {
            let amount = amount(schema, field);
            assert_eq!(amount["minimum"], -MAX_AMOUNT, "{field}");
            assert_eq!(amount["maximum"], MAX_AMOUNT, "{field}");
        }
        let movement = serde_json::to_value(CashMovementCreatePayload::schema()).unwrap();
        assert_eq!(movement["properties"]["note"]["maxLength"], NOTE_STORE_MAX);
    }

    #[test]
    fn the_flag_reasons_are_the_codes_of_the_contract() {
        let codes: Vec<&str> = [
            FlagReason::ShiftUnknown,
            FlagReason::ValueOutOfRange,
            FlagReason::StaffUnknown,
        ]
        .into_iter()
        .map(FlagReason::code)
        .collect();
        assert_eq!(codes, ["E-150010", "E-150011", "E-150012"]);
    }
}
