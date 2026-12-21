// What a refund does to stock (`docs/contract/stock.md`, "Refund return and waste"). The rows come
// from the rows the sale wrote for the refunded lines and never from the recipe or the catalogue, so
// a recipe that changed since the sale changes nothing here, and a line that took no stock out of
// the shelf puts none back.
//
// A line puts back its share of each sale row: the rows of the line are divided by the units sold,
// as the amount is (`refunds/amounts.rs`), so every unit of a line adds up to the whole row. A
// share is exact in thousandths, because a sale row is the units sold times what one unit takes.
// Only the cost is rounded, per row, so the cost of a refund line is the sum of the rows the ledger
// shows. Every sum runs in `i128`.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use sea_orm::{ConnectionTrait, DbBackend, DbErr, Statement, prelude::Uuid};
use serde_json::{Value, json};

use super::{
    Clock,
    ledger::{self, MOVEMENT_MAX},
};
use crate::{
    api::{
        error::{ApiError, database_error},
        refunds::StockAction,
    },
    db::TenantTx,
};

// Rows of one insert of the movements of a refund.
const MOVEMENT_CHUNK: usize = 2000;

/// A line of a refund as stock reads it.
pub(in crate::api) struct RefundedLine {
    pub(in crate::api) id: Uuid,
    pub(in crate::api) position: i32,
    /// Units the sale sold, 1 or more.
    pub(in crate::api) sold: i32,
    /// Units refunded before this refund.
    pub(in crate::api) refunded: i32,
    /// Units this refund takes back.
    pub(in crate::api) quantity: i32,
    pub(in crate::api) action: StockAction,
}

// A row the sale wrote for a line.
struct Deduction {
    line_id: Uuid,
    item_id: Uuid,
    // What the sale took, in thousandths of the unit. Above zero.
    taken_milli: i128,
    unit_cost_e4: i64,
    recipe_version_id: Option<Uuid>,
}

// What one refunded line gives back of one sale row.
struct Part {
    line_id: Uuid,
    item_id: Uuid,
    share_milli: i64,
    unit_cost_e4: i64,
    recipe_version_id: Option<Uuid>,
    action: StockAction,
}

/// The rows a refund writes, worked out from the levels the caller holds locked.
#[derive(Default)]
pub(in crate::api) struct Plan {
    rows: Vec<Value>,
    /// The item, its quantity on hand and its average cost, for the items that got stock back.
    levels: Vec<(Uuid, i64, i64)>,
    /// The cost of each line that has rows, in ten-thousandths of a rupiah.
    line_costs: HashMap<Uuid, i64>,
}

impl Plan {
    /// The cost of the refunded quantity of the line, or none when the sale took no stock out for
    /// it.
    pub(in crate::api) fn line_cost(&self, line_id: Uuid) -> Option<i64> {
        self.line_costs.get(&line_id).copied()
    }

    /// Writes the rows and the new levels, which are locked by `plan`.
    pub(in crate::api) async fn write(
        &self,
        tx: &TenantTx,
        stamp: &Stamp,
        clock: &Clock,
    ) -> Result<(), ApiError> {
        if self.rows.is_empty() {
            return Ok(());
        }
        // In chunks, so no statement grows with the size of the sale, as the rows of the sale
        // were written. The count of the rows that went in is summed over the chunks.
        let mut written = 0;
        for chunk in self.rows.chunks(MOVEMENT_CHUNK) {
            written += self
                .write_chunk(tx, stamp, clock, chunk)
                .await
                .map_err(database_error)?;
        }
        // The levels change next, so a row that did not go in must not pass silently.
        if usize::try_from(written).ok() != Some(self.rows.len()) {
            tracing::error!(
                written,
                planned = self.rows.len(),
                refund_id = %stamp.refund_id,
                "a refund wrote fewer stock rows than it planned"
            );
            return Err(ApiError::Internal);
        }
        ledger::write_levels(tx, stamp.outlet_id, &self.levels)
            .await
            .map_err(database_error)
    }

    async fn write_chunk(
        &self,
        tx: &TenantTx,
        stamp: &Stamp,
        clock: &Clock,
        chunk: &[Value],
    ) -> Result<u64, DbErr> {
        let rows = serde_json::to_string(chunk)
            .map_err(|error| DbErr::Custom(format!("the movements of a refund: {error}")))?;
        // The rows go in as one JSON text, so a refund of many lines does not reach the limit of
        // parameters of a statement, and `n` makes the ids, which are the order of the ledger
        // within one instant, follow the order the plan ran in.
        let result = tx
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "insert into stock_movement
                 (tenant_id, outlet_id, item_id, type, reason, quantity_delta_milli,
                  wasted_quantity_milli, unit_cost_e4, average_cost_after_e4, is_negative_after,
                  sale_id, sale_line_id, recipe_version_id, refund_id, staff_id, occurred_at,
                  business_date)
                 select $1, $2, r.item_id, r.type, r.reason, r.quantity_delta_milli,
                        r.wasted_quantity_milli, r.unit_cost_e4, r.average_cost_after_e4,
                        r.is_negative_after, $3, r.sale_line_id, r.recipe_version_id, $4, $5, $6, $7
                 from jsonb_to_recordset($8::text::jsonb)
                     as r (n integer, sale_line_id uuid, item_id uuid, type text, reason text,
                           quantity_delta_milli bigint, wasted_quantity_milli bigint,
                           unit_cost_e4 bigint, average_cost_after_e4 bigint,
                           is_negative_after boolean, recipe_version_id uuid)
                 order by r.n",
                [
                    tx.tenant_id().into(),
                    stamp.outlet_id.into(),
                    stamp.sale_id.into(),
                    stamp.refund_id.into(),
                    stamp.staff_id.into(),
                    clock.at.into(),
                    clock.business_date.into(),
                    rows.into(),
                ],
            ))
            .await?;
        Ok(result.rows_affected())
    }
}

/// What every row of one refund shares besides its time.
pub(in crate::api) struct Stamp {
    pub(in crate::api) outlet_id: Uuid,
    pub(in crate::api) sale_id: Uuid,
    pub(in crate::api) refund_id: Uuid,
    pub(in crate::api) staff_id: Uuid,
}

async fn read_deductions(
    tx: &TenantTx,
    sale_id: Uuid,
    line_ids: Vec<Uuid>,
) -> Result<Vec<Deduction>, DbErr> {
    let rows = tx
        .query_all_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "select sale_line_id, item_id, quantity_delta_milli, unit_cost_e4, recipe_version_id
             from stock_movement
             where tenant_id = $1 and sale_id = $2 and sale_line_id = any($3::uuid[])
               and type = 'sale'",
            [tx.tenant_id().into(), sale_id.into(), line_ids.into()],
        ))
        .await?;
    rows.iter()
        .map(|row| {
            let delta: i64 = row.try_get("", "quantity_delta_milli")?;
            Ok(Deduction {
                line_id: row.try_get("", "sale_line_id")?,
                item_id: row.try_get("", "item_id")?,
                taken_milli: -i128::from(delta),
                unit_cost_e4: row.try_get("", "unit_cost_e4")?,
                recipe_version_id: row.try_get("", "recipe_version_id")?,
            })
        })
        .collect()
}

// The thousandths of a sale row that the units `refunded + 1` to `refunded + quantity` of the line
// give back: the running total of the row at the units after the refund less the one before it,
// rounded half up. Whatever the split, the shares of a row add up to the row.
fn share_of(taken_milli: i128, line: &RefundedLine) -> i128 {
    let running = |units: i32| {
        (2 * taken_milli * i128::from(units) + i128::from(line.sold)) / (2 * i128::from(line.sold))
    };
    running(line.refunded + line.quantity) - running(line.refunded)
}

// The parts in the order of the receipt and then of the item, so the level that two lines share
// runs through them the same way for every body order.
fn parts_of(lines: &[RefundedLine], deductions: Vec<Deduction>) -> Result<Vec<Part>, ApiError> {
    let mut by_line: HashMap<Uuid, Vec<Deduction>> = HashMap::new();
    for deduction in deductions {
        by_line
            .entry(deduction.line_id)
            .or_default()
            .push(deduction);
    }
    let mut ordered: Vec<&RefundedLine> = lines.iter().collect();
    ordered.sort_by_key(|line| (line.position, line.id));
    let mut parts = Vec::new();
    for line in ordered {
        let mut rows = by_line.remove(&line.id).unwrap_or_default();
        rows.sort_by_key(|row| row.item_id);
        for row in rows {
            let share = share_of(row.taken_milli, line);
            // The share is at most the row, which the ledger holds, so it fits.
            let share_milli = i64::try_from(share).map_err(|_| too_big("a quantity", share))?;
            if share_milli == 0 {
                continue;
            }
            parts.push(Part {
                line_id: line.id,
                item_id: row.item_id,
                share_milli,
                unit_cost_e4: row.unit_cost_e4,
                recipe_version_id: row.recipe_version_id,
                action: line.action,
            });
        }
    }
    Ok(parts)
}

fn too_big(what: &str, value: i128) -> ApiError {
    tracing::error!(
        value,
        "{what} of a refund does not fit what the ledger holds"
    );
    ApiError::Internal
}

/// Works out what the refund of `lines` does to stock and locks the levels it needs, once, in the
/// transaction that holds the lock on the sale.
pub(in crate::api) async fn plan(
    tx: &TenantTx,
    outlet_id: Uuid,
    sale_id: Uuid,
    lines: &[RefundedLine],
) -> Result<Plan, ApiError> {
    let deductions = read_deductions(tx, sale_id, lines.iter().map(|line| line.id).collect())
        .await
        .map_err(database_error)?;
    let parts = parts_of(lines, deductions)?;
    if parts.is_empty() {
        return Ok(Plan::default());
    }
    let item_ids: Vec<Uuid> = parts.iter().map(|part| part.item_id).collect();
    let levels = ledger::lock_levels(tx, outlet_id, &item_ids)
        .await
        .map_err(database_error)?;
    // The quantity on hand and the average cost of each item as the rows leave them.
    let mut running: BTreeMap<Uuid, (i64, i64)> = BTreeMap::new();
    for item_id in &item_ids {
        let level = ledger::level_of(&levels, *item_id)?;
        running.insert(*item_id, (level.on_hand_milli, level.average_cost_e4));
    }
    let mut plan = Plan::default();
    let mut costs: HashMap<Uuid, i128> = HashMap::new();
    let mut changed: BTreeSet<Uuid> = BTreeSet::new();
    for part in &parts {
        let (on_hand, average) = running.get_mut(&part.item_id).ok_or_else(|| {
            tracing::error!(item_id = %part.item_id, "a locked level is missing");
            ApiError::Internal
        })?;
        if part.share_milli > MOVEMENT_MAX {
            return Err(too_big("a quantity", part.share_milli.into()));
        }
        let (kind, delta, wasted, average_after, after) = match part.action {
            StockAction::ReturnToStock => {
                let after = ledger::on_hand_after(*on_hand, part.share_milli)
                    .ok_or_else(|| too_big("the quantity on hand", part.share_milli.into()))?;
                let average_after = ledger::average_after_receipt(
                    *on_hand,
                    *average,
                    part.share_milli,
                    part.unit_cost_e4,
                )?;
                changed.insert(part.item_id);
                (
                    "refund_return",
                    part.share_milli,
                    None,
                    average_after,
                    after,
                )
            }
            // The sale took the goods out already, so the level stays as it is.
            StockAction::Waste => ("waste", 0, Some(part.share_milli), *average, *on_hand),
        };
        *costs.entry(part.line_id).or_default() +=
            ledger::total_cost_e4(part.share_milli, part.unit_cost_e4);
        plan.rows.push(json!({
            "n": plan.rows.len(),
            "sale_line_id": part.line_id.to_string(),
            "item_id": part.item_id.to_string(),
            "type": kind,
            "reason": wasted.map(|_| "refund"),
            "quantity_delta_milli": delta,
            "wasted_quantity_milli": wasted,
            "unit_cost_e4": part.unit_cost_e4,
            "average_cost_after_e4": average_after,
            "is_negative_after": after < 0,
            "recipe_version_id": part.recipe_version_id.map(|id| id.to_string()),
        }));
        *on_hand = after;
        *average = average_after;
    }
    for (line_id, cost) in costs {
        let cost = i64::try_from(cost).map_err(|_| too_big("the cost of a line", cost))?;
        plan.line_costs.insert(line_id, cost);
    }
    plan.levels = changed
        .into_iter()
        .filter_map(|item_id| {
            running
                .get(&item_id)
                .map(|(on_hand, average)| (item_id, *on_hand, *average))
        })
        .collect();
    Ok(plan)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(sold: i32, refunded: i32, quantity: i32) -> RefundedLine {
        RefundedLine {
            id: Uuid::from_u128(1),
            position: 1,
            sold,
            refunded,
            quantity,
            action: StockAction::ReturnToStock,
        }
    }

    #[test]
    fn the_shares_of_a_sale_row_add_up_to_the_row_in_any_split() {
        // Three lattes took 600 of milk, a row of 600000 thousandths.
        let taken = 600_000;
        for parts in [[1, 1, 1], [2, 1, 0], [0, 3, 0]] {
            let mut refunded = 0;
            let mut sum = 0;
            for quantity in parts.into_iter().filter(|quantity| *quantity > 0) {
                sum += share_of(taken, &line(3, refunded, quantity));
                refunded += quantity;
            }
            assert_eq!(sum, taken);
        }
    }

    #[test]
    fn a_row_of_the_units_sold_times_a_unit_divides_exactly() {
        // 4 units of 1.5 took 6000 thousandths, so each unit gives 1500 back.
        assert_eq!(share_of(6_000, &line(4, 0, 1)), 1_500);
        assert_eq!(share_of(6_000, &line(4, 1, 2)), 3_000);
    }
}
