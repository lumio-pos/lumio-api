// The operation `refund.create`: a till paid back part or all of a sale (`docs/contract/sync.md`,
// "RefundCreatePayload").
//
// The customer has the money already, so the refund is never refused for a business rule, and the
// cash that left the drawer always counts in the shift. The server stores what the till paid, takes
// back only the units that were left, and flags what does not match. A refund that names a sale, a
// line, a tender or a staff member the server does not hold cannot be stored: only its cash counts,
// until the till sends it again. A till may have called `createRefund` with the same id first, so a
// refund that is stored already changes nothing here.
//
// The locks are those of `createRefund`, in the same order: the sale, the shift, the stock of the
// outlet. `refunds/create.rs` says which cycles remain. A till names its own shift, so it knows the
// cash already and no `cash_refund` is stamped. A refund of a sale that another till made is stamped
// for that till, after everything else in the push.

use std::collections::{BTreeSet, HashSet};

use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, ConnectionTrait, DbErr, EntityTrait,
    QueryFilter, QuerySelect, prelude::Uuid, sea_query::LockType,
};
use serde::Deserialize;
use serde_json::{Value, json};
use utoipa::{ToSchema, openapi::Schema};

use super::{
    budget::movements_fit,
    ingest::Effect,
    instant::CLOCK_BEHIND,
    push::{Reader, Refusal},
    sale::{ShiftRow, read_shift, within},
    shift::{applied_or_clash, lock_shift, mark_refund, read_staff, refund_cash, statement},
};
use crate::{
    api::{
        envelope::capped_array_result,
        refunds::{
            RefundFlag, RefundReason, StockAction,
            amounts::is_off_the_rule,
            create::{LINES_MAX, NOTE_MAX, REFERENCE_MAX, RefundValues, RequestLine},
            write::{Planned, plan_lines, plan_stock, sold_lines, store_parts},
        },
        shifts::MAX_AMOUNT,
        stock::{
            self,
            refunds::{Plan, PlanError},
        },
        tenders::TenderKind,
    },
    audit::Actor,
    db::{
        TenantTx,
        entity::{refund, sale, sale_line},
    },
    permission::Permission,
};

pub(super) const FIELD: &str = "refundCreate";

/// The payload of a `refund.create` operation: a till paid back part or all of a sale of its outlet.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(in crate::api) struct RefundCreatePayload {
    /// Refund id made on the till. A till that called `createRefund` uses the same one. A refund that the server holds already with the same values changes nothing. The `amount` of a line, `kind` and `refundedAt` are not compared, and the stored refund stays. Other values are quarantined with `E-200004`. While the server cannot store the refund, it compares only the cash and its shift.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7ba001")
    )]
    id: String,
    /// The sale refunded, of the outlet of the till. When the server does not hold it, only the cash of the refund counts, and the result has `unknown_reference`.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b9a01")
    )]
    sale_id: String,
    /// The open shift of the till, whatever the tender. A shift the server does not know, or one that another till opened, flags the refund `unknown_reference`. A shift that is closed still takes the refund, and the shift gets `ops_after_close`.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8e10")
    )]
    shift_id: String,
    /// The staff member who refunded. A role without `sales.refund` flags the refund `staff_lacked_permission`.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8c20")
    )]
    staff_id: String,
    /// The till clock when the money was paid back, in UTC. Written with seconds and a final `Z`. Any other form, `+00:00` included, quarantines the operation. The server works out the business date from it. A time more than 5 minutes after the server received the refund, or more than 7 days before, flags the refund `clock_out_of_range`.
    #[schema(format = DateTime, examples("2026-12-20T10:15:00.000Z"))]
    refunded_at: String,
    #[schema(inline)]
    reason: RefundReason,
    /// Free text. An empty text is read as null. Over 500 characters it is cut.
    #[schema(max_length = 500, examples("The cup was cracked"))]
    note: Option<String>,
    /// The tender paid back by. One that is off now, or that the outlet no longer accepts, is fine. The till copies `kind` from it. The server does not compare the two, `kind` alone decides whether cash left the drawer, and the tender totals go by this id.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8e01")
    )]
    tender_id: String,
    // The kind the till wrote at the refund, never the kind the tender has now.
    #[schema(inline)]
    kind: TenderKind,
    /// The reference of the pay-back. An empty text is read as null. Over 64 characters it is cut.
    #[schema(max_length = 64, examples("TRF-20261220-0042"))]
    reference_number: Option<String>,
    #[schema(schema_with = lines_schema)]
    lines: Vec<RefundCreatePayloadLine>,
}

/// One line of a refund that a till made.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(in crate::api) struct RefundCreatePayloadLine {
    /// The line of the sale. When it is not on the sale, or is named twice, only the cash of the refund counts, and the result has `unknown_reference`.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b9b01")
    )]
    sale_line_id: String,
    /// The units taken back, 1 or more. More than were left on the line flags the refund `quantity_exceeded`, and only the units that were left come off the sale and go back to stock.
    #[schema(format = Int32, examples(1))]
    quantity: i32,
    /// The rupiah paid back for the line, from 0 to 10000000000000. An amount more than 1 rupiah from the rule of `createRefund` flags the refund `totals_mismatch`, and it is kept as sent.
    #[schema(format = Int64, minimum = 0, maximum = 10000000000000_i64, examples(22_000))]
    amount: i64,
    #[schema(inline)]
    stock_action: StockAction,
}

fn lines_schema() -> Schema {
    capped_array_result(
        "RefundCreatePayloadLine",
        "The lines refunded, 1 to 200, each sale line at most once. The sum of their amounts is what the till paid back.",
        json!([{
            "saleLineId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b9b01",
            "quantity": 1,
            "amount": 22_000,
            "stockAction": "return_to_stock",
        }]),
        LINES_MAX,
    )
}

/// What the server needs of a `refund.create` that passed its checks.
pub(super) struct PushedRefund {
    // Every line has what the till paid.
    pub(super) values: RefundValues,
    // Also in `values`, where the back office can leave them out.
    pub(super) shift_id: Uuid,
    pub(super) staff_id: Uuid,
    pub(super) refunded_at: String,
    kind: TenderKind,
}

impl RefundCreatePayload {
    pub(super) fn parse(value: &Value) -> Result<PushedRefund, Refusal> {
        let reader = Reader::new(FIELD);
        let payload: Self = reader.read(value)?;
        let id = reader.uuid(&payload.id, "id")?;
        let sale_id = reader.uuid(&payload.sale_id, "saleId")?;
        let shift_id = reader.uuid(&payload.shift_id, "shiftId")?;
        let staff_id = reader.uuid(&payload.staff_id, "staffId")?;
        let refunded_at = reader.instant(payload.refunded_at, "refundedAt")?;
        let note = text(&reader, payload.note, NOTE_MAX, "note")?;
        let tender_id = reader.uuid(&payload.tender_id, "tenderId")?;
        let reference_number = text(
            &reader,
            payload.reference_number,
            REFERENCE_MAX,
            "referenceNumber",
        )?;
        if payload.lines.is_empty() {
            return Err(reader.refuse(Some("lines")));
        }
        within(&reader, &payload.lines, LINES_MAX, "lines")?;
        let mut lines = Vec::with_capacity(payload.lines.len());
        for (index, line) in payload.lines.iter().enumerate() {
            let at = |field: &str| format!("lines.{index}.{field}");
            let sale_line_id = reader.uuid(&line.sale_line_id, &at("saleLineId"))?;
            if !(0..=MAX_AMOUNT).contains(&line.amount) {
                return Err(reader.refuse(Some(&at("amount"))));
            }
            lines.push(RequestLine {
                sale_line_id,
                quantity: line.quantity,
                action: line.stock_action,
                paid: Some(line.amount),
            });
        }
        Ok(PushedRefund {
            values: RefundValues {
                id,
                sale_id,
                staff_id: Some(staff_id),
                reason: payload.reason,
                note,
                lines,
                tender_id,
                reference_number,
                shift_id: Some(shift_id),
            },
            shift_id,
            staff_id,
            refunded_at,
            kind: payload.kind,
        })
    }
}

// A text that is too long is cut, because it must not cost the refund.
fn text(
    reader: &Reader,
    text: Option<String>,
    max: usize,
    field: &str,
) -> Result<Option<String>, Refusal> {
    let Some(text) = text.filter(|text| !text.is_empty()) else {
        return Ok(None);
    };
    if text.contains('\0') {
        return Err(reader.refuse(Some(field)));
    }
    Ok(Some(text.chars().take(max).collect()))
}

impl PushedRefund {
    fn total(&self) -> i64 {
        self.values.lines.iter().filter_map(|line| line.paid).sum()
    }

    /// What left the drawer: nothing when the tender is not cash.
    pub(super) fn cash(&self) -> i64 {
        if matches!(self.kind, TenderKind::Cash) {
            self.total()
        } else {
            0
        }
    }

    /// The payload as the server read it, for the audit entry and for a kept op.
    pub(super) fn payload(&self) -> Value {
        let values = &self.values;
        json!({
            "id": values.id.to_string(),
            "saleId": values.sale_id.to_string(),
            "shiftId": self.shift_id.to_string(),
            "staffId": self.staff_id.to_string(),
            "refundedAt": self.refunded_at,
            "reason": values.reason.name(),
            "note": values.note,
            "tenderId": values.tender_id.to_string(),
            "kind": self.kind.name(),
            "referenceNumber": values.reference_number,
            "lines": values
                .lines
                .iter()
                .map(|line| json!({
                    "saleLineId": line.sale_line_id.to_string(),
                    "quantity": line.quantity,
                    "amount": line.paid,
                    "stockAction": line.action.name(),
                }))
                .collect::<Vec<Value>>(),
        })
    }
}

// Whether the refund is stored already, and what it names that the tenant may not hold.
struct Facts {
    stored_hash: Option<Vec<u8>>,
    staff_name: Option<String>,
    tender_known: bool,
}

/// Applies a `refund.create`. A refund the server holds already with the same values is left as it
/// is, and one with other values is a clash. `movements` is what the request has written so far, and
/// a refund that would pass the budget of the request is `Deferred`. A stored refund of a sale that
/// another till made goes into `refunded_elsewhere` with its outlet.
pub(super) async fn apply(
    tx: &TenantTx,
    device_id: Uuid,
    outlet_id: Uuid,
    op_id: Uuid,
    refund: &PushedRefund,
    movements: &mut usize,
    refunded_elsewhere: &mut BTreeSet<(Uuid, Uuid)>,
) -> Result<Effect, DbErr> {
    let values = &refund.values;
    // `read_staff` flags a time outside the window.
    let (clock, _) = stock::clock_at(tx, outlet_id, &refund.refunded_at, CLOCK_BEHIND).await?;
    let sale = sale::Entity::find_by_id((tx.tenant_id(), values.sale_id))
        .filter(sale::Column::OutletId.eq(outlet_id))
        .lock(LockType::NoKeyUpdate)
        .one(tx)
        .await?;
    let facts = read_facts(tx, refund).await?;
    let hash = values.hash();
    if let Some(stored) = facts.stored_hash {
        return Ok(applied_or_clash(stored == hash));
    }
    lock_shift(tx, refund.shift_id).await?;
    let shift = read_shift(tx, refund.shift_id).await?;
    let sold = match &sale {
        Some(sale) => sold_lines(tx, sale.id).await?,
        None => Vec::new(),
    };
    let (Some(sale), Some(chosen), Some(staff_name), true) = (
        sale,
        choose_lines(&values.lines, &sold),
        facts.staff_name,
        facts.tender_known,
    ) else {
        let closed = shift.is_some_and(|shift| shift.closed);
        return refund_cash(tx, device_id, outlet_id, op_id, refund, closed, &clock).await;
    };
    let planned = plan_lines(&sale, &sold, &chosen);
    let mut flags = raise(tx, device_id, refund, shift.as_ref(), &planned).await?;
    let stock = match plan_stock(tx, &sale, &planned).await {
        Ok(stock) => stock,
        Err(PlanError::TooBig) => {
            flags.insert(RefundFlag::TotalsMismatch);
            Plan::default()
        }
        Err(PlanError::Database(error)) => return Err(error),
    };
    if !movements_fit(*movements, stock.movement_count()) {
        return Ok(Effect::Deferred);
    }
    let stored = refund::ActiveModel {
        tenant_id: Set(tx.tenant_id()),
        id: Set(values.id),
        sale_id: Set(sale.id),
        outlet_id: Set(outlet_id),
        business_date: Set(clock.business_date),
        created_at: Set(clock.at),
        reason: Set(values.reason.name().to_owned()),
        note: Set(values.note.clone()),
        tender_id: Set(values.tender_id),
        kind: Set(refund.kind.name().to_owned()),
        reference_number: Set(values.reference_number.clone()),
        total_amount: Set(refund.total()),
        tax_amount: Set(planned.iter().map(|line| line.tax).sum()),
        staff_id: Set(refund.staff_id),
        staff_name: Set(staff_name),
        shift_id: Set(Some(refund.shift_id)),
        device_id: Set(Some(device_id)),
        flags: Set(flags.iter().map(|flag| flag.name().to_owned()).collect()),
        create_hash: Set(hash),
    }
    .insert(tx)
    .await?;
    let actor = Actor::StaffOnDevice {
        staff_id: refund.staff_id,
        device_id,
    };
    if !store_parts(tx, &stored, &planned, &stock, actor).await? {
        return Ok(Effect::Clash);
    }
    let closed = shift.map(|shift| shift.closed);
    mark_refund(tx, device_id, outlet_id, op_id, refund, closed).await?;
    *movements += stock.movement_count();
    if sale.device_id != device_id {
        refunded_elsewhere.insert((stored.id, outlet_id));
    }
    Ok(Effect::Applied {
        flags: flags.into_iter().map(Into::into).collect(),
        locked: None,
    })
}

async fn read_facts(tx: &TenantTx, refund: &PushedRefund) -> Result<Facts, DbErr> {
    let row = tx
        .query_one_raw(statement(
            "select (select create_hash from refund where tenant_id = $1 and id = $2)
                        as stored_hash,
                    (select name from staff where tenant_id = $1 and id = $3) as staff_name,
                    exists (select 1 from tender where tenant_id = $1 and id = $4)
                        as tender_known",
            [
                tx.tenant_id().into(),
                refund.values.id.into(),
                refund.staff_id.into(),
                refund.values.tender_id.into(),
            ],
        ))
        .await?
        .ok_or_else(|| DbErr::RecordNotFound("refund facts".to_owned()))?;
    Ok(Facts {
        stored_hash: row.try_get("", "stored_hash")?,
        staff_name: row.try_get("", "staff_name")?,
        tender_known: row.try_get("", "tender_known")?,
    })
}

// The line of the sale that each line names, with its place in `sold`. None when one is not on the
// sale, is named twice or takes back less than 1 unit, which no refund can hold.
fn choose_lines<'a>(
    lines: &'a [RequestLine],
    sold: &[sale_line::Model],
) -> Option<Vec<(usize, &'a RequestLine)>> {
    let mut seen = HashSet::new();
    lines
        .iter()
        .map(|line| {
            let at = sold.iter().position(|row| row.id == line.sale_line_id)?;
            (line.quantity >= 1 && seen.insert(at)).then_some((at, line))
        })
        .collect()
}

async fn raise(
    tx: &TenantTx,
    device_id: Uuid,
    refund: &PushedRefund,
    shift: Option<&ShiftRow>,
    planned: &[Planned<'_>],
) -> Result<BTreeSet<RefundFlag>, DbErr> {
    let staff = read_staff(tx, refund.staff_id, &refund.refunded_at).await?;
    let off_the_rule = |line: &Planned| {
        is_off_the_rule(
            line.amount,
            line.row.total_amount,
            line.row.quantity,
            line.quantity,
        )
    };
    Ok([
        (RefundFlag::ClockOutOfRange, staff.clock_out_of_range),
        (
            RefundFlag::QuantityExceeded,
            planned.iter().any(|line| line.quantity > line.counted),
        ),
        (
            RefundFlag::StaffLackedPermission,
            !staff.holds(Permission::SalesRefund),
        ),
        (RefundFlag::TotalsMismatch, planned.iter().any(off_the_rule)),
        (
            RefundFlag::UnknownReference,
            shift.is_none_or(|shift| shift.opened_by != device_id),
        ),
    ]
    .into_iter()
    .filter_map(|(flag, raised)| raised.then_some(flag))
    .collect())
}

#[cfg(test)]
mod tests {
    use utoipa::PartialSchema;

    use super::*;

    #[test]
    fn the_schema_states_the_limits_of_the_read() {
        let payload = serde_json::to_value(RefundCreatePayload::schema()).unwrap();
        assert_eq!(payload["properties"]["note"]["maxLength"], NOTE_MAX);
        assert_eq!(
            payload["properties"]["referenceNumber"]["maxLength"],
            REFERENCE_MAX
        );
        let line = serde_json::to_value(RefundCreatePayloadLine::schema()).unwrap();
        assert_eq!(line["properties"]["amount"]["maximum"], MAX_AMOUNT);
    }
}
