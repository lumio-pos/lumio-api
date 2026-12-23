// What a paid sale does to stock (`docs/contract/stock.md`, "Sale deduction at payment"). The
// ingest of a `sale.create` asks for a plan, with the lines the till sold, and writes it in the
// transaction of the sale. A sale is a fact that already happened, so stock never refuses it: a
// shelf that runs empty goes negative, and a deduction that the ledger cannot hold is left out and
// reported, so the sale is flagged and nothing is parked.
//
// A line sells whole units and a recipe or a modifier names thousandths of a unit, so a deduction
// is exact in thousandths and nothing is rounded. Only the cost is, and it is rounded per movement,
// so the cost of a line that takes stock out is the sum of the rows the ledger shows. A line of an
// item that is not stocked has a cost and no row. Every sum runs in `i128`.

use std::collections::{BTreeMap, HashMap};

use sea_orm::{ConnectionTrait, DbBackend, DbErr, Statement, prelude::Uuid};
use serde_json::{Value, json};

use super::ledger::{self, Level, MOVEMENT_CHUNK, MOVEMENT_MAX};
use crate::db::TenantTx;

/// A whole unit in thousandths, for an item that is sold as itself.
const UNIT_MILLI: i128 = 1000;

/// A line of a sale as stock reads it: what was sold and the copy of the changes that the options
/// chosen on the line make to its recipe, which the till held at the sale.
pub(in crate::api) struct SoldLine {
    pub(in crate::api) id: Uuid,
    pub(in crate::api) position: i32,
    pub(in crate::api) item_id: Uuid,
    pub(in crate::api) quantity: i32,
    pub(in crate::api) recipe_version_id: Option<Uuid>,
    /// The ingredient and the change of one unit of the line, in thousandths. It may be negative.
    pub(in crate::api) deltas: Vec<(Uuid, i64)>,
    /// True for money that the shop only hands on.
    pub(in crate::api) is_pass_through: bool,
}

struct Recipe {
    item_id: Uuid,
    lines: Vec<(Uuid, i64)>,
}

/// What the catalogue holds of what the lines name.
struct Catalogue {
    /// The recipe versions that have a line, by id. An unknown version and an empty one are not here.
    recipes: HashMap<Uuid, Recipe>,
    /// The items among the ones a line sold and a delta changed.
    items: HashMap<Uuid, KnownItem>,
}

struct KnownItem {
    is_stocked: bool,
    cost_e4: Option<i64>,
}

async fn read_catalogue(tx: &TenantTx, lines: &[SoldLine]) -> Result<Catalogue, DbErr> {
    let mut versions: Vec<Uuid> = lines
        .iter()
        .filter_map(|line| line.recipe_version_id)
        .collect();
    versions.sort();
    versions.dedup();
    let mut recipes: HashMap<Uuid, Recipe> = HashMap::new();
    if !versions.is_empty() {
        let rows = tx
            .query_all_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "select v.id as version_id, v.item_id, l.ingredient_id, l.quantity_milli
                 from recipe_version v
                 join recipe_line l
                     on l.tenant_id = v.tenant_id and l.recipe_version_id = v.id
                 where v.tenant_id = $1 and v.id = any($2::uuid[])",
                [tx.tenant_id().into(), versions.into()],
            ))
            .await?;
        for row in rows {
            let item_id = row.try_get("", "item_id")?;
            recipes
                .entry(row.try_get("", "version_id")?)
                .or_insert_with(|| Recipe {
                    item_id,
                    lines: Vec::new(),
                })
                .lines
                .push((
                    row.try_get("", "ingredient_id")?,
                    row.try_get("", "quantity_milli")?,
                ));
        }
    }
    let mut named: Vec<Uuid> = lines
        .iter()
        .flat_map(|line| {
            std::iter::once(line.item_id).chain(line.deltas.iter().map(|(item_id, _)| *item_id))
        })
        .collect();
    named.sort();
    named.dedup();
    let rows = tx
        .query_all_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "select id, is_stocked, cost_e4 from item
             where tenant_id = $1 and id = any($2::uuid[])",
            [tx.tenant_id().into(), named.into()],
        ))
        .await?;
    let items = rows
        .iter()
        .map(|row| {
            Ok((
                row.try_get("", "id")?,
                KnownItem {
                    is_stocked: row.try_get("", "is_stocked")?,
                    cost_e4: row.try_get("", "cost_e4")?,
                },
            ))
        })
        .collect::<Result<_, DbErr>>()?;
    Ok(Catalogue { recipes, items })
}

/// What one line takes out of stock.
struct Taken {
    /// The recipe version the line was deducted by, when it had one.
    version: Option<Uuid>,
    /// Thousandths per item, always above zero.
    amounts: BTreeMap<Uuid, i128>,
    /// The cost that no movement carries, in ten-thousandths of a rupiah. None is unknown.
    own_cost_e4: Option<i128>,
}

fn take(line: &SoldLine, catalogue: &Catalogue) -> Taken {
    // A line of 0 or below is stored and flagged by the sale, and takes nothing out: a negative
    // quantity times a negative change would put stock back. A line whose item the tenant does not
    // hold is flagged too, and its options take nothing out with it. A line of money that is only
    // handed on names the item of its fee line, so the goods or the cost would count twice.
    let Some(sold) = catalogue
        .items
        .get(&line.item_id)
        .filter(|_| line.quantity > 0 && !line.is_pass_through)
    else {
        return Taken {
            version: None,
            amounts: BTreeMap::new(),
            own_cost_e4: None,
        };
    };
    let quantity = i128::from(line.quantity);
    // A version that the server does not hold, that belongs to another item or that has no line
    // means the item has no recipe. Versions are made online and never deleted, so only a till
    // that is out of order sends one that is not there.
    let version = line.recipe_version_id.filter(|id| {
        catalogue
            .recipes
            .get(id)
            .is_some_and(|recipe| recipe.item_id == line.item_id)
    });
    let mut amounts: BTreeMap<Uuid, i128> = BTreeMap::new();
    let mut own_cost_e4 = Some(0);
    match version.and_then(|id| catalogue.recipes.get(&id)) {
        // Whatever the sold item is: the ingredients are what leaves the shelf.
        Some(recipe) => {
            for (ingredient_id, milli) in &recipe.lines {
                *amounts.entry(*ingredient_id).or_default() += quantity * i128::from(*milli);
            }
        }
        None if sold.is_stocked => {
            amounts.insert(line.item_id, quantity * UNIT_MILLI);
        }
        None => own_cost_e4 = sold.cost_e4.map(|cost| quantity * i128::from(cost)),
    }
    // The ingredient of a delta that the tenant does not hold has no level to take it from. One that
    // is added has an unknown cost, and one that is taken away was not in the line.
    for (ingredient_id, milli) in &line.deltas {
        if catalogue.items.contains_key(ingredient_id) {
            *amounts.entry(*ingredient_id).or_default() += quantity * i128::from(*milli);
        } else if *milli > 0 {
            own_cost_e4 = None;
        }
    }
    // A change that outweighs the recipe leaves nothing to take out, and never puts stock back.
    amounts.retain(|_, amount| *amount > 0);
    Taken {
        version,
        amounts,
        own_cost_e4,
    }
}

/// The movements a sale writes, worked out from the levels the caller holds locked.
#[derive(Default)]
pub(in crate::api) struct Plan {
    movements: Vec<Value>,
    /// The item, its quantity on hand and its average cost once the sale is in.
    levels: Vec<(Uuid, i64, i64)>,
    /// The cost of each line whose cost is known, in ten-thousandths of a rupiah.
    line_costs: HashMap<Uuid, i64>,
    too_big: bool,
}

impl Plan {
    fn too_big_to_hold() -> Self {
        Self {
            too_big: true,
            ..Self::default()
        }
    }

    /// How many movements the sale writes.
    pub(in crate::api) fn movement_count(&self) -> usize {
        self.movements.len()
    }

    /// The cost of the line, or none when it is unknown or the sale is `too_big`.
    pub(in crate::api) fn line_cost(&self, line_id: Uuid) -> Option<i64> {
        self.line_costs.get(&line_id).copied()
    }

    /// True when a deduction, a quantity on hand or a cost is beyond what the ledger holds. The
    /// plan is then empty: the sale takes no stock out at all, so what the ledger says is whole
    /// and the sale says so in its flags.
    pub(in crate::api) fn too_big(&self) -> bool {
        self.too_big
    }

    /// Writes the movements and the new levels, which are locked by `plan`. The staff member is
    /// none when the till named one the tenant does not hold, because a movement keeps a key on
    /// the staff table.
    pub(in crate::api) async fn write(
        &self,
        tx: &TenantTx,
        outlet_id: Uuid,
        sale_id: Uuid,
        staff_id: Option<Uuid>,
    ) -> Result<(), DbErr> {
        if self.movements.is_empty() {
            return Ok(());
        }
        // The rows go in chunks, so no statement grows with the size of the sale: the sale that
        // writes 31,000 movements is alone in its request whatever the budget says, and one
        // statement of that size could pass the statement timeout on a slow vCPU. The chunks keep
        // the order of the plan, and the count of the rows that went in is summed over them.
        let mut written = 0;
        for chunk in self.movements.chunks(MOVEMENT_CHUNK) {
            written += self.write_chunk(tx, sale_id, staff_id, chunk).await?;
        }
        // The levels change next, so a sale row that the join did not find must not pass silently.
        if usize::try_from(written).ok() != Some(self.movements.len()) {
            return Err(DbErr::Custom(format!(
                "the sale {sale_id} wrote {written} of {} planned movements",
                self.movements.len()
            )));
        }
        ledger::write_levels(tx, outlet_id, &self.levels).await
    }

    async fn write_chunk(
        &self,
        tx: &TenantTx,
        sale_id: Uuid,
        staff_id: Option<Uuid>,
        chunk: &[Value],
    ) -> Result<u64, DbErr> {
        let rows = serde_json::to_string(chunk)
            .map_err(|error| DbErr::Custom(format!("the movements of a sale: {error}")))?;
        // The time and the business day are those of the sale, and the cost is the unit cost at the
        // time of this write. The rows go in as one JSON text, so a sale of many lines does not
        // reach the limit of parameters of a statement, and `n` makes the ids, which are the order
        // of the ledger within one instant, follow the order the plan ran in.
        let result = tx
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "insert into stock_movement
                 (tenant_id, outlet_id, item_id, type, quantity_delta_milli, unit_cost_e4,
                  average_cost_after_e4, is_negative_after, sale_id, sale_line_id,
                  recipe_version_id, staff_id, occurred_at, business_date)
             select s.tenant_id, s.outlet_id, r.item_id, 'sale', r.quantity_delta_milli,
                    r.unit_cost_e4, r.average_cost_after_e4, r.is_negative_after, s.id,
                    r.sale_line_id, r.recipe_version_id, $4::uuid, s.sold_at, s.business_date
             from sale s,
                  jsonb_to_recordset($3::text::jsonb)
                      as r (n integer, sale_line_id uuid, item_id uuid,
                            quantity_delta_milli bigint, unit_cost_e4 bigint,
                            average_cost_after_e4 bigint, is_negative_after boolean,
                            recipe_version_id uuid)
             where s.tenant_id = $1 and s.id = $2
             order by r.n",
                [
                    tx.tenant_id().into(),
                    sale_id.into(),
                    rows.into(),
                    staff_id.into(),
                ],
            ))
            .await?;
        Ok(result.rows_affected())
    }
}

/// Works out what the sale takes out of stock and locks the levels it needs, once, after the sale
/// is claimed.
pub(in crate::api) async fn plan(
    tx: &TenantTx,
    outlet_id: Uuid,
    lines: &[SoldLine],
) -> Result<Plan, DbErr> {
    let catalogue = read_catalogue(tx, lines).await?;
    // In the order of the receipt, so a shelf that runs out is negative from the line that emptied
    // it. The sort is stable, so lines that share a place keep the order they came in.
    let mut ordered: Vec<&SoldLine> = lines.iter().collect();
    ordered.sort_by_key(|line| line.position);
    let taken: Vec<(Uuid, Taken)> = ordered
        .into_iter()
        .map(|line| (line.id, take(line, &catalogue)))
        .collect();
    let item_ids: Vec<Uuid> = taken
        .iter()
        .flat_map(|(_, taken)| taken.amounts.keys().copied())
        .collect();
    let levels = if item_ids.is_empty() {
        HashMap::new()
    } else {
        ledger::lock_levels(tx, outlet_id, &item_ids).await?
    };
    price(&taken, &levels)
}

// The rows of the movements, in the order of the lines and then of the items, and the level of each
// item after them all.
fn price(taken: &[(Uuid, Taken)], levels: &HashMap<Uuid, Level>) -> Result<Plan, DbErr> {
    // The level of each item, and its quantity on hand as the sale leaves it.
    let mut running: HashMap<Uuid, (&Level, i64)> = levels
        .iter()
        .map(|(item_id, level)| (*item_id, (level, level.on_hand_milli)))
        .collect();
    let mut plan = Plan::default();
    for (line_id, taken) in taken {
        let mut cost = taken.own_cost_e4;
        for (item_id, amount) in &taken.amounts {
            let (level, on_hand) = running.get_mut(item_id).ok_or_else(|| {
                DbErr::Custom(format!(
                    "the level of item {item_id} is missing after its lock"
                ))
            })?;
            let Some(delta) = i64::try_from(*amount)
                .ok()
                .filter(|amount| *amount <= MOVEMENT_MAX)
                .map(|amount| -amount)
            else {
                return Ok(Plan::too_big_to_hold());
            };
            let Some(after) = ledger::on_hand_after(*on_hand, delta) else {
                return Ok(Plan::too_big_to_hold());
            };
            let unit_cost = level.unit_cost_e4();
            cost = cost
                .zip(unit_cost)
                .map(|(cost, unit_cost)| cost - ledger::total_cost_e4(delta, unit_cost));
            *on_hand = after;
            plan.movements.push(json!({
                "n": plan.movements.len(),
                "sale_line_id": line_id.to_string(),
                "item_id": item_id.to_string(),
                "quantity_delta_milli": delta,
                "unit_cost_e4": unit_cost.unwrap_or(0),
                "average_cost_after_e4": level.average_cost_e4,
                "is_negative_after": after < 0,
                "recipe_version_id": taken.version.map(|id| id.to_string()),
            }));
        }
        if let Some(cost) = cost {
            let Ok(cost) = i64::try_from(cost) else {
                return Ok(Plan::too_big_to_hold());
            };
            plan.line_costs.insert(*line_id, cost);
        }
    }
    plan.levels = running
        .into_iter()
        .map(|(item_id, (level, on_hand))| (item_id, on_hand, level.average_cost_e4))
        .collect();
    Ok(plan)
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    const BEANS: Uuid = Uuid::from_u128(1);
    const MILK: Uuid = Uuid::from_u128(2);
    const SUGAR: Uuid = Uuid::from_u128(3);
    const LATTE: Uuid = Uuid::from_u128(10);
    const VERSION: Uuid = Uuid::from_u128(20);

    fn catalogue() -> Catalogue {
        Catalogue {
            recipes: HashMap::from([(
                VERSION,
                Recipe {
                    item_id: LATTE,
                    lines: vec![(BEANS, 18_000), (MILK, 200_000)],
                },
            )]),
            items: known(&[(LATTE, false), (BEANS, true), (MILK, true), (SUGAR, false)]),
        }
    }

    fn known(items: &[(Uuid, bool)]) -> HashMap<Uuid, KnownItem> {
        items
            .iter()
            .map(|&(item_id, is_stocked)| {
                (
                    item_id,
                    KnownItem {
                        is_stocked,
                        cost_e4: None,
                    },
                )
            })
            .collect()
    }

    fn line(quantity: i32, version: Option<Uuid>, deltas: &[(Uuid, i64)]) -> SoldLine {
        SoldLine {
            id: Uuid::from_u128(100),
            position: 1,
            item_id: LATTE,
            quantity,
            recipe_version_id: version,
            deltas: deltas.to_vec(),
            is_pass_through: false,
        }
    }

    fn amounts(line: &SoldLine) -> Vec<(Uuid, i128)> {
        take(line, &catalogue()).amounts.into_iter().collect()
    }

    fn level(on_hand_milli: i64, average_cost_e4: i64) -> Level {
        Level {
            on_hand_milli,
            average_cost_e4,
            low_stock_threshold_milli: None,
            typed_cost_e4: None,
        }
    }

    #[test]
    fn a_recipe_and_the_options_of_the_line_give_the_ingredients_times_the_quantity() {
        let taken = take(
            &line(2, Some(VERSION), &[(SUGAR, 5_000), (BEANS, 18_000)]),
            &catalogue(),
        );
        assert_eq!(taken.version, Some(VERSION));
        // The unstocked sugar is taken too, as the ingredient of an option.
        assert_eq!(
            taken.amounts.into_iter().collect::<Vec<_>>(),
            [(BEANS, 72_000), (MILK, 400_000), (SUGAR, 10_000)]
        );
    }

    #[test]
    fn a_change_that_outweighs_the_recipe_takes_nothing_out() {
        assert_eq!(
            amounts(&line(3, Some(VERSION), &[(BEANS, -20_000)])),
            [(MILK, 600_000)]
        );
    }

    #[test]
    fn an_item_with_no_usable_recipe_takes_itself_when_it_is_stocked() {
        let catalogue = Catalogue {
            items: known(&[(LATTE, true)]),
            ..catalogue()
        };
        let line = |version| line(2, version, &[]);
        let by = |version| {
            take(&line(version), &catalogue)
                .amounts
                .into_iter()
                .collect::<Vec<_>>()
        };
        let own = [(LATTE, 2_000)];
        assert_eq!(by(None), own);
        // Not in the catalogue.
        assert_eq!(by(Some(Uuid::from_u128(99))), own);
        // The version of another item.
        let mut other = catalogue;
        other.recipes.get_mut(&VERSION).unwrap().item_id = Uuid::from_u128(11);
        assert_eq!(
            take(&line(Some(VERSION)), &other)
                .amounts
                .into_iter()
                .collect::<Vec<_>>(),
            own
        );
        assert_eq!(take(&line(Some(VERSION)), &other).version, None);
    }

    #[test]
    fn an_unstocked_item_or_a_quantity_of_zero_or_below_takes_nothing_out() {
        assert_eq!(amounts(&line(2, None, &[])), []);
        let mut catalogue = catalogue();
        catalogue.items.get_mut(&LATTE).unwrap().cost_e4 = Some(28_000_000);
        for quantity in [0, -1, i32::MIN] {
            assert_eq!(
                amounts(&line(quantity, Some(VERSION), &[(BEANS, -5_000)])),
                []
            );
            let taken = take(&line(quantity, None, &[]), &catalogue);
            assert_eq!(taken.own_cost_e4, None);
        }
        // An item the tenant does not hold takes nothing out, and its options with it.
        let mut unknown = line(1, None, &[(BEANS, 5_000)]);
        unknown.item_id = Uuid::from_u128(77);
        assert_eq!(amounts(&unknown), []);
        assert_eq!(take(&unknown, &catalogue).own_cost_e4, None);
        // An ingredient the tenant does not hold is skipped.
        assert_eq!(amounts(&line(1, None, &[(Uuid::from_u128(77), 5_000)])), []);
    }

    #[test]
    fn a_line_that_only_passes_money_through_takes_nothing_out() {
        let marked = SoldLine {
            is_pass_through: true,
            ..line(1, Some(VERSION), &[(SUGAR, 5_000)])
        };
        let taken = take(&marked, &catalogue());
        assert!(taken.amounts.is_empty());
        assert_eq!(taken.own_cost_e4, None);
    }

    #[test]
    fn the_costs_are_rounded_per_movement_and_a_shelf_that_runs_out_goes_negative() {
        let levels = HashMap::from([(BEANS, level(20_000, 5)), (MILK, level(0, 10_000))]);
        let taken = [(
            Uuid::from_u128(100),
            take(&line(1, Some(VERSION), &[]), &catalogue()),
        )];
        let plan = price(&taken, &levels).unwrap();
        assert!(!plan.too_big());
        // 18 of beans at 0.0005 cost 0.009, which is 90 of the last place, and 200 of milk at 1.0
        // cost 200.
        assert_eq!(plan.line_cost(Uuid::from_u128(100)), Some(2_000_090));
        assert_eq!(
            plan.movements
                .iter()
                .map(|row| row["is_negative_after"].as_bool().unwrap())
                .collect::<Vec<_>>(),
            [false, true]
        );
        let mut levels = plan.levels.clone();
        levels.sort();
        assert_eq!(levels, [(BEANS, 2_000, 5), (MILK, -200_000, 10_000)]);
    }

    #[test]
    fn two_lines_of_one_item_run_one_count_of_the_shelf() {
        let levels = HashMap::from([(BEANS, level(100_000, 0)), (MILK, level(300_000, 10_000))]);
        let mut second = line(1, Some(VERSION), &[]);
        second.id = Uuid::from_u128(101);
        second.position = 2;
        let catalogue = catalogue();
        let taken = [
            (
                Uuid::from_u128(100),
                take(&line(1, Some(VERSION), &[]), &catalogue),
            ),
            (Uuid::from_u128(101), take(&second, &catalogue)),
        ];
        let plan = price(&taken, &levels).unwrap();
        let negative: Vec<bool> = plan
            .movements
            .iter()
            .filter(|row| row["item_id"] == MILK.to_string())
            .map(|row| row["is_negative_after"].as_bool().unwrap())
            .collect();
        assert_eq!(negative, [false, true]);
    }

    #[test]
    fn a_deduction_the_ledger_cannot_hold_leaves_the_whole_sale_out() {
        // One movement past the limit of a movement.
        let levels = HashMap::from([(BEANS, level(0, 1)), (MILK, level(0, 1))]);
        let taken = [(
            Uuid::from_u128(100),
            take(&line(i32::MAX, Some(VERSION), &[]), &catalogue()),
        )];
        let plan = price(&taken, &levels).unwrap();
        assert!(plan.too_big());
        assert!(plan.movements.is_empty());
        assert!(plan.levels.is_empty());
        assert_eq!(plan.line_cost(Uuid::from_u128(100)), None);
        // A quantity on hand that would leave its range.
        let levels = HashMap::from([(BEANS, level(-999_999_999_999_999, 1)), (MILK, level(0, 1))]);
        let taken = [(
            Uuid::from_u128(100),
            take(&line(1, Some(VERSION), &[]), &catalogue()),
        )];
        assert!(price(&taken, &levels).unwrap().too_big());
    }

    proptest! {
        // A plan that is held keeps every movement inside the check of the ledger, each level is
        // the sum of its movements, and the cost of a line is the sum of the rounded movements.
        #[test]
        fn a_held_plan_fits_the_ledger(
            quantity in 1_i32..=i32::MAX,
            beans in 1_i64..=999_999_999_999,
            change in -999_999_999_999_i64..=999_999_999_999,
            on_hand in -999_999_999_999_999_i64..=999_999_999_999_999,
            average in 1_i64..=9_999_999_999_999,
        ) {
            let catalogue = Catalogue {
                recipes: HashMap::from([(VERSION, Recipe { item_id: LATTE, lines: vec![(BEANS, beans)] })]),
                items: known(&[(LATTE, false), (BEANS, true)]),
            };
            let sold = line(quantity, Some(VERSION), &[(BEANS, change)]);
            let levels = HashMap::from([(BEANS, level(on_hand, average))]);
            let taken = [(sold.id, take(&sold, &catalogue))];
            let plan = price(&taken, &levels).unwrap();
            let wanted = i128::from(quantity) * i128::from(beans) + i128::from(quantity) * i128::from(change);
            if plan.too_big() {
                prop_assert!(plan.movements.is_empty() && plan.line_cost(sold.id).is_none());
            } else if wanted <= 0 {
                prop_assert!(plan.movements.is_empty());
            } else {
                let delta = plan.movements[0]["quantity_delta_milli"].as_i64().unwrap();
                prop_assert_eq!(i128::from(delta), -wanted);
                prop_assert!(delta.abs() <= MOVEMENT_MAX);
                prop_assert_eq!(plan.levels[0].1, on_hand + delta);
                prop_assert_eq!(
                    i128::from(plan.line_cost(sold.id).unwrap()),
                    -ledger::total_cost_e4(delta, average)
                );
            }
        }
    }
}
