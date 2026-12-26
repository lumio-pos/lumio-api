// The rules every writer of stock follows, so two writers never read one level and overwrite each
// other. A writer claims its document first, except a count and a refund (below), then calls
// `lock_levels` with every item it touches, and only then works out the new quantity and average
// from the locked rows. The levels are locked in ascending order of item, whatever the order of the
// request, so two writers that share items wait on each other in a line and never in a cycle. The
// sale and the refund call the same function. A count claims its document after the levels, because
// its header holds a total that only the locked rows give, and it writes nothing before the claim.
// A refund claims its document after the levels too, because the header holds the time of the
// write, which is read once the locks are held, and a refund of one sale is already one at a time
// by the lock on the sale.
//
// A quantity is in thousandths of the unit and a cost in ten-thousandths of a rupiah. The sums
// run in `i128`, which holds the largest product with room to spare, and `decimal::text` writes
// the results.

use std::collections::HashMap;

use axum::response::Response;
use sea_orm::{
    ColumnTrait, ConnectionTrait, DbBackend, DbErr, EntityTrait, QueryFilter, QuerySelect,
    Statement,
    prelude::{TimeDate, TimeDateTimeWithTimeZone, Uuid},
};

use crate::{
    api::{
        error::{ApiError, database_error, sqlstate},
        fields::not_an_instant,
        sync::instant::{CLOCK_AHEAD, STOCK_BEHIND},
    },
    db::{TenantTx, entity::item},
    push::{self, PushAlertType},
};

/// The most the quantity on hand holds in either direction: 12 whole digits and 3 decimals, which
/// leaves room for the sum of many requests of 9 whole digits.
const ON_HAND_MAX: i64 = 999_999_999_999_999;

/// The most one movement holds in either direction, in thousandths of a unit: the check of the
/// ledger table.
pub(super) const MOVEMENT_MAX: i64 = 999_999_999_999;

/// Rows of one insert of stock movements, so no statement grows with the size of a sale or a refund.
pub(super) const MOVEMENT_CHUNK: usize = 2000;

/// What a stock level holds, as read under its lock.
pub(super) struct Level {
    pub(super) on_hand_milli: i64,
    pub(super) average_cost_e4: i64,
    pub(super) low_stock_threshold_milli: Option<i64>,
    pub(super) typed_cost_e4: Option<i64>,
}

impl Level {
    pub(super) fn unit_cost_e4(&self) -> Option<i64> {
        unit_cost_e4(self.average_cost_e4, self.typed_cost_e4)
    }
}

/// What one unit costs: the average, or the typed cost of the item while there is no average.
/// None is unknown.
pub(super) fn unit_cost_e4(average_cost_e4: i64, typed_cost_e4: Option<i64>) -> Option<i64> {
    if average_cost_e4 > 0 {
        Some(average_cost_e4)
    } else {
        typed_cost_e4
    }
}

/// Takes the lock of the stock of an outlet until the transaction ends. It is held by the writers
/// of stock, and by the writers of the sales rollups (`reports::rollup`), which join the line so
/// that two pushes of one outlet never take the rollup rows in a cycle. A session that holds it
/// takes it again without waiting.
pub(in crate::api) async fn lock_outlet(tx: &TenantTx, outlet_id: Uuid) -> Result<(), DbErr> {
    // The prefix keeps the key apart from the keys of the shift locks, which are ids alone.
    tx.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "select pg_advisory_xact_lock(hashtextextended('stock:' || $1::text, 0))",
        [outlet_id.to_string().into()],
    ))
    .await?;
    Ok(())
}

/// Makes the level of each item at zero where it is missing and locks them all until the
/// transaction ends, in ascending order of item. Every writer of stock calls it, with every item
/// it touches, before it reads a quantity. Every item must exist, because a level names its item.
///
/// A push carries up to 50 sales and calls this once for each, so ascending order inside one call
/// does not order the locks of two calls: a till that sold milk and then beans and a till that sold
/// beans and then milk would each hold one level and wait for the other. The writers of an outlet
/// therefore take one lock on the outlet first and run one after another, whatever items they
/// name. The error is a database error and not an `ApiError`, because the ingest of a sale maps
/// only the data errors of its own to a quarantine.
pub(super) async fn lock_levels(
    tx: &TenantTx,
    outlet_id: Uuid,
    item_ids: &[Uuid],
) -> Result<HashMap<Uuid, Level>, DbErr> {
    let mut ids = item_ids.to_vec();
    ids.sort();
    ids.dedup();
    lock_outlet(tx, outlet_id).await?;
    tx.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "insert into stock_level (tenant_id, outlet_id, item_id)
         select $1, $2, item_id from unnest($3::uuid[]) as item_id order by item_id
         on conflict do nothing",
        [tx.tenant_id().into(), outlet_id.into(), ids.clone().into()],
    ))
    .await?;
    // The lock rows sit above the sort, so the rows lock in the order of the item.
    let rows = tx
        .query_all_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "select l.item_id, l.on_hand_milli, l.average_cost_e4, l.low_stock_threshold_milli,
                    i.cost_e4
             from stock_level l
             join item i on i.tenant_id = l.tenant_id and i.id = l.item_id
             where l.tenant_id = $1 and l.outlet_id = $2 and l.item_id = any($3::uuid[])
             order by l.item_id
             for update of l",
            [tx.tenant_id().into(), outlet_id.into(), ids.into()],
        ))
        .await?;
    rows.iter()
        .map(|row| {
            Ok((
                row.try_get("", "item_id")?,
                Level {
                    on_hand_milli: row.try_get("", "on_hand_milli")?,
                    average_cost_e4: row.try_get("", "average_cost_e4")?,
                    low_stock_threshold_milli: row.try_get("", "low_stock_threshold_milli")?,
                    typed_cost_e4: row.try_get("", "cost_e4")?,
                },
            ))
        })
        .collect()
}

/// Stores the quantity and the average of levels that the caller has locked: one entry for each
/// item, as the item, its quantity on hand and its average cost.
///
/// This is where every change of a level passes, so it is also where the low-stock alert is
/// raised, once for the call. A level crosses when it was above its threshold and now is at or
/// below it, by the rule of the stored low flag itself, so an item with no threshold never crosses and one
/// that stays low does not alert again. An inactive or unstocked item and an archived outlet are
/// left out, as `listStockAlerts` leaves them out.
pub(super) async fn write_levels(
    tx: &TenantTx,
    outlet_id: Uuid,
    levels: &[(Uuid, i64, i64)],
) -> Result<(), DbErr> {
    let row = tx
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "with changed as (
                 update stock_level as l
                 set on_hand_milli = v.on_hand_milli, average_cost_e4 = v.average_cost_e4
                 from unnest($3::uuid[], $4::bigint[], $5::bigint[])
                      as v (item_id, on_hand_milli, average_cost_e4)
                 where l.tenant_id = $1 and l.outlet_id = $2 and l.item_id = v.item_id
                 returning l.item_id, old.is_low as was_low, new.is_low as is_low
             )
             select exists (
                 select from changed c
                 join item i on i.tenant_id = $1 and i.id = c.item_id
                 join outlet o on o.tenant_id = $1 and o.id = $2
                 where c.is_low and not c.was_low
                     and i.is_active and i.is_stocked and o.archived_at is null
             ) as crossed",
            [
                tx.tenant_id().into(),
                outlet_id.into(),
                levels
                    .iter()
                    .map(|level| level.0)
                    .collect::<Vec<_>>()
                    .into(),
                levels
                    .iter()
                    .map(|level| level.1)
                    .collect::<Vec<_>>()
                    .into(),
                levels
                    .iter()
                    .map(|level| level.2)
                    .collect::<Vec<_>>()
                    .into(),
            ],
        ))
        .await?
        .ok_or_else(|| DbErr::RecordNotFound("the levels write returned no row".to_owned()))?;
    if row.try_get::<bool>("", "crossed")? {
        push::enqueue(tx, PushAlertType::LowStock, outlet_id).await?;
    }
    Ok(())
}

/// When a write happens, and the business day of the outlet that holds that time.
pub(in crate::api) struct Clock {
    pub(in crate::api) at: TimeDateTimeWithTimeZone,
    pub(in crate::api) business_date: TimeDate,
}

/// The time of a write, read after its locks are held, so the rows of two writers of one level
/// are in time order as they are in the order the levels changed. One statement, so the date and
/// the time agree.
pub(in crate::api) async fn clock(tx: &TenantTx, outlet_id: Uuid) -> Result<Clock, ApiError> {
    let row = tx
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "with t as (select clock_timestamp() as at)
             select at, business_date(at, $1) as business_date from t",
            [outlet_id.into()],
        ))
        .await
        .map_err(database_error)?
        .ok_or(ApiError::Internal)?;
    let business_date: Option<TimeDate> =
        row.try_get("", "business_date").map_err(database_error)?;
    Ok(Clock {
        at: row.try_get("", "at").map_err(database_error)?,
        business_date: business_date.ok_or_else(|| {
            tracing::error!(%outlet_id, "the outlet has no business day for the time of a write");
            ApiError::Internal
        })?,
    })
}

/// The time that a till gave, the business day of the outlet that holds it, and whether the time is
/// in the window: at most `CLOCK_AHEAD` ahead and `behind` back.
pub(in crate::api) async fn clock_at(
    tx: &TenantTx,
    outlet_id: Uuid,
    at: &str,
    behind: &str,
) -> Result<(Clock, bool), DbErr> {
    let row = tx
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "select at, business_date(at, $2) as business_date,
                    at between now() - $3::interval and now() + $4::interval as in_window
             from (select $1::timestamptz as at) t",
            [
                at.into(),
                outlet_id.into(),
                behind.into(),
                CLOCK_AHEAD.into(),
            ],
        ))
        .await?
        .ok_or_else(|| DbErr::RecordNotFound("the business date of a till clock".to_owned()))?;
    let clock = Clock {
        at: row.try_get("", "at")?,
        business_date: row.try_get("", "business_date")?,
    };
    Ok((clock, row.try_get("", "in_window")?))
}

/// The time that a till gave a stock record, and None outside the window. `check_occurred_at` has
/// read the text, so the only thing left for the database to refuse is a date that does not exist.
pub(super) async fn till_clock(
    tx: &TenantTx,
    outlet_id: Uuid,
    at: &str,
    behind: &str,
) -> Result<Option<Clock>, Response> {
    let (clock, in_window) =
        clock_at(tx, outlet_id, at, behind)
            .await
            .map_err(|error| match sqlstate(&error) {
                // Class 22 is a data exception.
                Some(state) if state.starts_with("22") => not_an_instant("occurredAt"),
                _ => database_error(error).into(),
            })?;
    Ok(in_window.then_some(clock))
}

/// The time of goods in, an adjustment or waste: the one its till gave, or the time of the write
/// when it gave none or one outside the window. A count takes no such second choice
/// (`counts::apply`).
pub(super) async fn record_clock(
    tx: &TenantTx,
    outlet_id: Uuid,
    occurred_at: Option<&str>,
) -> Result<Clock, Response> {
    if let Some(at) = occurred_at
        && let Some(given) = till_clock(tx, outlet_id, at, STOCK_BEHIND).await?
    {
        return Ok(given);
    }
    Ok(clock(tx, outlet_id).await?)
}

/// What a stock write needs of a catalogue item.
pub(super) struct ItemInfo {
    pub(super) name: String,
    pub(super) unit: String,
    pub(super) is_stocked: bool,
}

/// The items among `ids` that exist in the tenant.
pub(super) async fn items(
    tx: &TenantTx,
    ids: &[Uuid],
) -> Result<HashMap<Uuid, ItemInfo>, ApiError> {
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let rows: Vec<(Uuid, String, String, bool)> = item::Entity::find()
        .select_only()
        .columns([
            item::Column::Id,
            item::Column::Name,
            item::Column::Unit,
            item::Column::IsStocked,
        ])
        .filter(item::Column::Id.is_in(ids.iter().copied()))
        .into_tuple()
        .all(tx)
        .await
        .map_err(database_error)?;
    Ok(rows
        .into_iter()
        .map(|(id, name, unit, is_stocked)| {
            let info = ItemInfo {
                name,
                unit,
                is_stocked,
            };
            (id, info)
        })
        .collect())
}

/// The locked level of an item that the caller passed to `lock_levels`.
pub(super) fn level_of(levels: &HashMap<Uuid, Level>, item_id: Uuid) -> Result<&Level, ApiError> {
    levels.get(&item_id).ok_or_else(|| {
        tracing::error!(%item_id, "a locked level is missing");
        ApiError::Internal
    })
}

/// `ensure_stocked` for the one item of a request that has no list, so the error names `itemId`.
pub(super) fn ensure_one_stocked(
    items: &HashMap<Uuid, ItemInfo>,
    item_id: Uuid,
) -> Result<(), ApiError> {
    match items.get(&item_id) {
        None => Err(ApiError::StockItemNotFound),
        Some(item) if !item.is_stocked => Err(ApiError::ItemNotStocked),
        Some(_) => Ok(()),
    }
}

/// Refuses the first item that is unknown with `E-220001`, and then the first one that is not
/// stocked with `E-220002`, each on its field. A recipe does not change the test, and an archived
/// item passes: the leftovers of a delisted item are a real case.
pub(super) fn ensure_stocked(
    items: &HashMap<Uuid, ItemInfo>,
    wanted: &[(String, Uuid)],
) -> Result<(), Response> {
    if let Some((field, _)) = wanted.iter().find(|(_, id)| !items.contains_key(id)) {
        return Err(ApiError::StockItemNotFound.into_response_in_field(field.clone()));
    }
    if let Some((field, _)) = wanted
        .iter()
        .find(|(_, id)| items.get(id).is_some_and(|item| !item.is_stocked))
    {
        return Err(ApiError::ItemNotStocked.into_response_in_field(field.clone()));
    }
    Ok(())
}

/// The quantity on hand after a change, or none when it leaves the range the API keeps.
pub(super) fn on_hand_after(on_hand_milli: i64, delta_milli: i64) -> Option<i64> {
    on_hand_milli
        .checked_add(delta_milli)
        .filter(|after| (-ON_HAND_MAX..=ON_HAND_MAX).contains(after))
}

/// The average cost after goods come in, in ten-thousandths of a rupiah per unit. With a quantity
/// above zero on hand it is the weighted mean of the old average and the price paid, rounded half
/// up. At zero or below, the price paid becomes the average, because the goods that are on hand
/// are not there.
pub(super) fn average_after_receipt(
    on_hand_milli: i64,
    average_cost_e4: i64,
    received_milli: i64,
    unit_cost_e4: i64,
) -> Result<i64, ApiError> {
    if on_hand_milli <= 0 {
        return Ok(unit_cost_e4);
    }
    let (on_hand, average) = (i128::from(on_hand_milli), i128::from(average_cost_e4));
    let (received, cost) = (i128::from(received_milli), i128::from(unit_cost_e4));
    let total = on_hand * average + received * cost;
    let units = on_hand + received;
    // Both are above zero, so integer division floors and adding half the divisor rounds half up.
    let rounded = (2 * total + units) / (2 * units);
    i64::try_from(rounded).map_err(|_| {
        tracing::error!(rounded, "an average cost does not fit the column");
        ApiError::Internal
    })
}

/// A quantity times a unit cost in ten-thousandths of a rupiah, rounded half away from zero. The
/// product is in ten-millionths, and a total can pass an `i64`, so it is an `i128`.
pub(super) fn total_cost_e4(quantity_milli: i64, unit_cost_e4: i64) -> i128 {
    let product = i128::from(quantity_milli) * i128::from(unit_cost_e4);
    let half = if product < 0 { -500 } else { 500 };
    (product + half) / 1000
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    // The most a single quantity of a request holds, and the most a unit cost holds.
    const COST_MAX: i64 = 9_999_999_999_999;

    fn average(on_hand: i64, average: i64, received: i64, cost: i64) -> i64 {
        average_after_receipt(on_hand, average, received, cost)
            .ok()
            .unwrap()
    }

    #[test]
    fn a_unit_costs_the_average_and_the_typed_cost_while_there_is_none() {
        for (average_cost_e4, typed_cost_e4, expected) in [
            (25_000_000, Some(28_000_000), Some(25_000_000)),
            (0, Some(28_000_000), Some(28_000_000)),
            (0, None, None),
            (0, Some(0), Some(0)),
        ] {
            let level = Level {
                on_hand_milli: 0,
                average_cost_e4,
                low_stock_threshold_milli: None,
                typed_cost_e4,
            };
            assert_eq!(level.unit_cost_e4(), expected);
        }
    }

    #[test]
    fn two_receipts_give_the_weighted_average() {
        // 10 at Rp 1000, then 5 at Rp 1300, is Rp 1100.
        assert_eq!(average(10_000, 10_000_000, 5_000, 13_000_000), 11_000_000);
        // 10 at 1000, then 10 at 2000.
        assert_eq!(average(10_000, 10_000_000, 10_000, 20_000_000), 15_000_000);
    }

    #[test]
    fn a_receipt_at_zero_or_below_takes_its_price() {
        for on_hand in [0, -1, -5_000, -ON_HAND_MAX] {
            assert_eq!(average(on_hand, 99_999, 2_000, 12_345), 12_345);
        }
    }

    #[test]
    fn the_average_rounds_half_up_to_four_places() {
        // 0.5 of the last place rounds up, 0.4 down and 0.6 up.
        assert_eq!(average(1_000, 1, 1_000, 0), 1);
        assert_eq!(average(1_000, 0, 1_000, 1), 1);
        assert_eq!(average(3_000, 0, 2_000, 1), 0);
        assert_eq!(average(2_000, 0, 3_000, 1), 1);
    }

    #[test]
    fn the_largest_inputs_do_not_overflow() {
        assert_eq!(
            average(ON_HAND_MAX, COST_MAX, MOVEMENT_MAX, COST_MAX),
            COST_MAX
        );
        assert_eq!(
            average(ON_HAND_MAX, COST_MAX, MOVEMENT_MAX, 0),
            9_990_009_990_009
        );
        assert_eq!(average(1, 0, MOVEMENT_MAX, COST_MAX), 9_999_999_999_989);
    }

    #[test]
    fn a_total_is_rounded_half_away_from_zero_to_four_places() {
        for (quantity, cost, expected) in [
            (10_000, 10_000_000, 100_000_000),
            (-2_500, 11_000_000, -27_500_000),
            (1, 1, 0),
            // 0.0005 of a ten-thousandth rounds away from zero, on either side.
            (500, 1, 1),
            (-500, 1, -1),
            (499, 1, 0),
            (-499, 1, 0),
            (0, 5_000_000, 0),
        ] {
            assert_eq!(total_cost_e4(quantity, cost), expected, "{quantity} {cost}");
        }
        assert_eq!(
            total_cost_e4(MOVEMENT_MAX, COST_MAX),
            9_999_999_999_989_000_000_000
        );
    }

    #[test]
    fn the_quantity_on_hand_stays_in_its_range() {
        assert_eq!(on_hand_after(ON_HAND_MAX - 5, 5), Some(ON_HAND_MAX));
        assert_eq!(on_hand_after(ON_HAND_MAX - 5, 6), None);
        assert_eq!(on_hand_after(-ON_HAND_MAX + 5, -5), Some(-ON_HAND_MAX));
        assert_eq!(on_hand_after(-ON_HAND_MAX + 5, -6), None);
        assert_eq!(on_hand_after(0, -MOVEMENT_MAX), Some(-MOVEMENT_MAX));
    }

    proptest! {
        // The mean lies between the two costs, and it is the nearest whole unit of the last
        // place: the rounding error is at most half a unit of it.
        #[test]
        fn the_average_is_the_nearest_whole_to_the_weighted_mean(
            on_hand in 1_i64..=ON_HAND_MAX,
            old_average in 0_i64..=COST_MAX,
            received in 1_i64..=MOVEMENT_MAX,
            cost in 0_i64..=COST_MAX,
        ) {
            let result = average(on_hand, old_average, received, cost);
            prop_assert!(result >= old_average.min(cost));
            prop_assert!(result <= old_average.max(cost));
            let units = i128::from(on_hand) + i128::from(received);
            let total = i128::from(on_hand) * i128::from(old_average)
                + i128::from(received) * i128::from(cost);
            prop_assert!(2 * (i128::from(result) * units - total).abs() <= units);
        }

        #[test]
        fn a_total_is_within_half_of_the_exact_product(
            quantity in -MOVEMENT_MAX..=MOVEMENT_MAX,
            cost in 0_i64..=COST_MAX,
        ) {
            let product = i128::from(quantity) * i128::from(cost);
            let total = total_cost_e4(quantity, cost);
            prop_assert!((total * 1000 - product).abs() <= 500);
            prop_assert!(total == 0 || total.signum() == product.signum());
        }
    }
}
