// The sales a till brings back after 7 days offline, made without a random generator: every
// choice comes from a hash of (till, sale, salt), so the same inputs give the same bytes and a
// resend of a log is a repeat of the same operations. The same code works out what the server
// must deduct from stock for them, by the rules of `docs/contract/stock.md`, "Sale deduction at
// payment", so the run checks the ledger against an independent count.

use std::{cmp::Reverse, collections::BTreeMap, sync::Arc};

use serde_json::{Value, json};

const DAY_MS: i64 = 86_400_000;
// The outlet is in Asia/Jakarta, which has no daylight saving.
const OUTLET_OFFSET_MS: i64 = 7 * 3_600_000;
// The oldest sale is 6 days 20 hours old. The server flags a sale older than 7 days, and the 4
// hours of margin cover a run that lasts that long.
const OLDEST_MS: i64 = 6 * DAY_MS + 20 * 3_600_000;
const NEWEST_MS: i64 = 10 * 60_000;
const SHIFT_MARGIN_MS: i64 = 60_000;
const OPENING_FLOAT: i64 = 200_000;
const PBJT_PERCENT: i64 = 10;
const ORDER_DISCOUNT: i64 = 2_000;
const ORDER_DISCOUNT_FROM: i64 = 10_000;
// The most a sale holds: 200 lines of an item whose recipe has 100 ingredients, and on a line 20
// modifiers with 20 ingredient changes each (`src/api/sync/sale.rs`, `LINES_MAX` and the rest).
const WORST_LINES: u64 = 200;
const WORST_INGREDIENTS: u64 = 100;
const MODIFIERS_MAX: u64 = 20;
const DELTAS_MAX: u64 = 20;
const DELTA_INGREDIENTS: u64 = MODIFIERS_MAX * DELTAS_MAX;
// Lines of the largest single sale that carry the 400 changes. The recipe lines take 71 KiB of a
// body of 1 MiB, and each of these takes about 32 KiB of the rest.
const FAT_LINES: u64 = 28;
// A body that holds as many operations as fit under the limit of 1 MiB, with room for the fields
// around the operations.
const BATCH_BODY_BYTES: usize = 1_040_000;
// The sales of the till that pushes while the worst batch holds the outlet.
pub const BYSTANDER_SALES: usize = 200;
// A request holds at most 50 operations: the shift opens, the sales, and the shift closes.
const MAX_BATCH_SALES: usize = 48;

// The kinds of id. An id is `0196a3f0-7b3c-7d2e-9c1a-` and 12 hex digits: kind, till, index.
const OP: u64 = 0x01;
const SALE: u64 = 0x02;
const LINE: u64 = 0x03;
const PAYMENT: u64 = 0x04;
const APPLICATION: u64 = 0x05;
const SHIFT: u64 = 0x06;
const MODIFIER: u64 = 0x07;
const CATALOGUE: u64 = 0x10;
const PROBE_RECEIPT: u64 = 0x11;
const SETUP_RECEIPT: u64 = 0x12;

// The numbers of the catalogue. An id is made from the number alone, so a sale can name an item
// before the server has answered anything.
pub const OUTLET: u64 = 1;
const BEANS: u64 = 2;
const MILK: u64 = 3;
pub const SUGAR: u64 = 4;
const LATTE: u64 = 11;
const KOPI: u64 = 12;
const WATER: u64 = 13;
const BAG: u64 = 14;
const SUGAR_GROUP: u64 = 21;
const SHOT_GROUP: u64 = 22;
const LATTE_RECIPE: u64 = 31;
const KOPI_RECIPE: u64 = 32;
const PROMO: u64 = 41;
const VOUCHER: u64 = 42;
const QRIS: u64 = 51;
const MEGA: u64 = 71;
const MEGA_RECIPE: u64 = 72;
const MEGA_INGREDIENT: u64 = 100;
const DELTA_INGREDIENT: u64 = 1000;

fn uuid(kind: u64, till: u64, index: u64) -> String {
    format!("0196a3f0-7b3c-7d2e-9c1a-{kind:02x}{till:03x}{index:07x}")
}

pub fn catalogue_id(number: u64) -> String {
    uuid(CATALOGUE, 0, number)
}

// What every sale id of a till starts with.
pub fn sale_id_prefix(till: u64) -> String {
    format!("0196a3f0-7b3c-7d2e-9c1a-{SALE:02x}{till:03x}")
}

pub fn probe_receipt_id(number: u64) -> String {
    uuid(PROBE_RECEIPT, 0, number)
}

// The goods receipts that bring the stock in before the tills push. A receipt holds up to 200 lines.
pub fn setup_receipt_id(number: u64) -> String {
    uuid(SETUP_RECEIPT, 0, number)
}

// A quantity in thousandths as the API writes it: `-5`, `1.5`.
pub fn decimal(milli: i128) -> String {
    let sign = if milli < 0 { "-" } else { "" };
    let milli = milli.unsigned_abs();
    let (whole, fraction) = (milli / 1000, milli % 1000);
    if fraction == 0 {
        format!("{sign}{whole}")
    } else {
        format!(
            "{sign}{whole}.{}",
            format!("{fraction:03}").trim_end_matches('0')
        )
    }
}

// SplitMix64 over the three inputs.
fn mix(till: u64, index: u64, salt: u64) -> u64 {
    let mut z = ((till << 40) ^ (index << 8) ^ salt).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

pub fn instant(ms: i64) -> String {
    let (days, rest) = (ms.div_euclid(DAY_MS), ms.rem_euclid(DAY_MS));
    let (year, month, day) = civil_date(days);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
        rest / 3_600_000,
        rest % 3_600_000 / 60_000,
        rest % 60_000 / 1000,
        rest % 1000
    )
}

// The proleptic Gregorian date of a day count from 1970-01-01 (Howard Hinnant's algorithm).
fn civil_date(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_part = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_part + 2) / 5 + 1;
    let month = if month_part < 10 {
        month_part + 3
    } else {
        month_part - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

// What a sale takes out of stock, in thousandths per item, and how many movements it writes.
#[derive(Default, Clone)]
pub struct Deduction {
    pub movements: u64,
    pub milli: BTreeMap<u64, i128>,
}

impl Deduction {
    pub fn add(&mut self, other: &Deduction) {
        self.movements += other.movements;
        for (item, milli) in &other.milli {
            *self.milli.entry(*item).or_default() += milli;
        }
    }

    // One line of a sale: a movement for each item it takes.
    pub fn line(&mut self, amounts: &BTreeMap<u64, i128>) {
        self.movements += amounts.len() as u64;
        for (item, milli) in amounts {
            *self.milli.entry(*item).or_default() += milli;
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Product {
    Latte,
    Kopi,
    Water,
    Bag,
}

impl Product {
    fn number(self) -> u64 {
        match self {
            Self::Latte => LATTE,
            Self::Kopi => KOPI,
            Self::Water => WATER,
            Self::Bag => BAG,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Latte => "Latte",
            Self::Kopi => "Kopi susu",
            Self::Water => "Air mineral",
            Self::Bag => "Kantong plastik",
        }
    }

    fn price(self) -> i64 {
        match self {
            Self::Latte => 28_000,
            Self::Kopi => 22_000,
            Self::Water => 5_000,
            Self::Bag => 1_000,
        }
    }

    // The plastic bag is the one item that PBJT does not cover.
    fn taxed(self) -> bool {
        self != Self::Bag
    }

    // Only the water is stocked as itself. The drinks take their ingredients out, and a bag is
    // not counted.
    fn stocked(self) -> bool {
        self == Self::Water
    }

    // The ingredient and its quantity for one unit, in thousandths.
    fn recipe(self) -> &'static [(u64, i64)] {
        match self {
            Self::Latte => &[(BEANS, 18_000), (MILK, 150_000), (SUGAR, 5_000)],
            Self::Kopi => &[(BEANS, 18_000), (MILK, 100_000), (SUGAR, 5_000)],
            Self::Water | Self::Bag => &[],
        }
    }

    fn recipe_version(self) -> Option<u64> {
        match self {
            Self::Latte => Some(LATTE_RECIPE),
            Self::Kopi => Some(KOPI_RECIPE),
            Self::Water | Self::Bag => None,
        }
    }
}

// An option of a modifier group. It is sent without an id, so the server makes one and `Menu` holds
// it.
#[derive(Clone, Copy)]
enum Choice {
    Normal,
    LessSugar,
    ExtraShot,
}

impl Choice {
    fn name(self) -> &'static str {
        match self {
            Self::Normal => "Normal sugar",
            Self::LessSugar => "Less sugar",
            Self::ExtraShot => "Extra shot",
        }
    }

    fn group(self) -> u64 {
        match self {
            Self::Normal | Self::LessSugar => SUGAR_GROUP,
            Self::ExtraShot => SHOT_GROUP,
        }
    }

    fn price_delta(self) -> i64 {
        match self {
            Self::ExtraShot => 5_000,
            Self::Normal | Self::LessSugar => 0,
        }
    }

    // The change of the recipe for one unit, in thousandths. Less sugar cancels the sugar of the
    // recipe, so its movement is not written at all.
    fn deltas(self) -> &'static [(u64, i64)] {
        match self {
            Self::Normal => &[],
            Self::LessSugar => &[(SUGAR, -5_000)],
            Self::ExtraShot => &[(BEANS, 18_000)],
        }
    }
}

// What the server holds that the tills name: the ids of the options and of the cash tender.
pub struct Menu {
    cash_tender: String,
    normal: String,
    less_sugar: String,
    extra_shot: String,
}

impl Menu {
    // The ids of the options by name, as the server answered the creation of the groups.
    pub fn new(cash_tender: String, options: &BTreeMap<String, String>) -> Option<Self> {
        let id = |choice: Choice| options.get(choice.name()).cloned();
        Some(Self {
            cash_tender,
            normal: id(Choice::Normal)?,
            less_sugar: id(Choice::LessSugar)?,
            extra_shot: id(Choice::ExtraShot)?,
        })
    }

    fn option_id(&self, choice: Choice) -> &str {
        match choice {
            Choice::Normal => &self.normal,
            Choice::LessSugar => &self.less_sugar,
            Choice::ExtraShot => &self.extra_shot,
        }
    }
}

// The requests that make the catalogue, in the order they must be sent.
pub struct Setup {
    pub ingredients: Vec<Value>,
    pub groups: Vec<Value>,
    pub items: Vec<Value>,
    pub recipes: Vec<(String, Value)>,
    pub discounts: Vec<Value>,
    pub tender: Value,
    // The unit cost of each stocked item, as the receipt writes it.
    pub costs: BTreeMap<u64, &'static str>,
}

fn item(number: u64, name: &str, price: Option<i64>, stocked: bool, taxed: bool) -> Value {
    json!({
        "id": catalogue_id(number), "name": name, "categoryId": null, "barcode": null,
        "price": price, "unit": "pcs", "isStocked": stocked, "isIngredient": price.is_none(),
        "isTaxed": taxed, "isActive": true, "modifierGroupIds": [], "unavailableOutletIds": [],
    })
}

// The ingredient and its quantity of each line, as a recipe or an option writes them.
fn ingredient_lines(lines: &[(u64, i64)]) -> Vec<Value> {
    lines
        .iter()
        .map(|(ingredient, milli)| {
            json!({
                "ingredientId": catalogue_id(*ingredient),
                "quantity": decimal(i128::from(*milli)),
            })
        })
        .collect()
}

fn group(number: u64, name: &str, min: u32, choices: &[Choice]) -> Value {
    let options: Vec<Value> = choices
        .iter()
        .map(|choice| {
            json!({
                "name": choice.name(), "priceDelta": choice.price_delta(), "isActive": true,
                "ingredientDeltas": ingredient_lines(choice.deltas()),
            })
        })
        .collect();
    json!({
        "id": catalogue_id(number), "name": name, "minChoices": min, "maxChoices": 1,
        "isActive": true, "options": options,
    })
}

fn recipe(number: u64, lines: &[(u64, i64)]) -> Value {
    json!({"id": catalogue_id(number), "lines": ingredient_lines(lines)})
}

pub fn setup() -> Setup {
    let ingredient = |number, name: &str| item(number, name, None, true, true);
    let mut ingredients = vec![
        ingredient(BEANS, "Coffee beans"),
        ingredient(MILK, "Milk"),
        ingredient(SUGAR, "Sugar"),
    ];
    ingredients.extend(
        (0..WORST_INGREDIENTS)
            .map(|n| ingredient(MEGA_INGREDIENT + n, &format!("Ingredient {n:03}"))),
    );
    ingredients.extend(
        (0..DELTA_INGREDIENTS).map(|n| ingredient(DELTA_INGREDIENT + n, &format!("Extra {n:03}"))),
    );
    let groups = vec![
        group(
            SUGAR_GROUP,
            "Sugar",
            1,
            &[Choice::Normal, Choice::LessSugar],
        ),
        group(SHOT_GROUP, "Shot", 0, &[Choice::ExtraShot]),
    ];
    let coffee = |product: Product| {
        let mut body = item(
            product.number(),
            product.name(),
            Some(product.price()),
            false,
            true,
        );
        body["modifierGroupIds"] = json!([catalogue_id(SUGAR_GROUP), catalogue_id(SHOT_GROUP)]);
        body
    };
    let items = vec![
        coffee(Product::Latte),
        coffee(Product::Kopi),
        item(
            WATER,
            Product::Water.name(),
            Some(Product::Water.price()),
            true,
            true,
        ),
        item(
            BAG,
            Product::Bag.name(),
            Some(Product::Bag.price()),
            false,
            false,
        ),
        item(MEGA, "Mega bowl", Some(1_000), false, false),
    ];
    let mega: Vec<(u64, i64)> = (0..WORST_INGREDIENTS)
        .map(|n| (MEGA_INGREDIENT + n, 1_000))
        .collect();
    let recipes = vec![
        (
            catalogue_id(LATTE),
            recipe(LATTE_RECIPE, Product::Latte.recipe()),
        ),
        (
            catalogue_id(KOPI),
            recipe(KOPI_RECIPE, Product::Kopi.recipe()),
        ),
        (catalogue_id(MEGA), recipe(MEGA_RECIPE, &mega)),
    ];
    let discounts = vec![
        json!({
            "id": catalogue_id(PROMO), "name": "Promo 10%", "kind": "percent", "percent": "10",
            "scope": "line",
        }),
        json!({
            "id": catalogue_id(VOUCHER), "name": "Voucher 2000", "kind": "amount",
            "amount": ORDER_DISCOUNT, "scope": "order",
        }),
    ];
    let mut costs = BTreeMap::from([
        (BEANS, "150"),
        (MILK, "20"),
        (SUGAR, "12.5"),
        (WATER, "3000"),
    ]);
    costs.extend((0..WORST_INGREDIENTS).map(|n| (MEGA_INGREDIENT + n, "10")));
    costs.extend((0..DELTA_INGREDIENTS).map(|n| (DELTA_INGREDIENT + n, "10")));
    Setup {
        ingredients,
        groups,
        items,
        recipes,
        discounts,
        tender: json!({"id": catalogue_id(QRIS), "kind": "edc_qris", "name": "QRIS"}),
        costs,
    }
}

// The device a log belongs to, as the enrolment answered.
#[derive(Clone)]
pub struct Till {
    pub number: u64,
    pub letter: char,
    pub epoch: String,
    pub staff: String,
}

// What stock must hold after a log is applied, and what the shifts must show.
#[derive(Default, Clone)]
pub struct Expected {
    pub deduction: Deduction,
    pub cash: i64,
}

struct Day {
    first_sale: usize,
    sales: usize,
    first_op: usize,
}

// How the sales of one till fall on the days of the outlet. Every till has the same shape, so it
// is worked out once.
pub struct Layout {
    t0_ms: i64,
    sales: usize,
    days: Vec<Day>,
}

impl Layout {
    pub fn new(sales: usize, t0_ms: i64) -> Self {
        let mut layout = Self {
            t0_ms,
            sales,
            days: Vec::new(),
        };
        let mut current = None;
        let mut ops = 0;
        for index in 0..sales {
            let day = (layout.sold_ms(index) + OUTLET_OFFSET_MS).div_euclid(DAY_MS);
            if current != Some(day) {
                current = Some(day);
                layout.days.push(Day {
                    first_sale: index,
                    sales: 0,
                    first_op: ops,
                });
                ops += 2;
            }
            if let Some(last) = layout.days.last_mut() {
                last.sales += 1;
            }
            ops += 1;
        }
        layout
    }

    fn sold_ms(&self, index: usize) -> i64 {
        let span = OLDEST_MS - NEWEST_MS;
        let steps = self.sales.saturating_sub(1).max(1) as i64;
        self.t0_ms - OLDEST_MS + index as i64 * span / steps
    }
}

// One sale in the form the till pushes it, and what it adds to the cash of the shift.
struct Sale {
    payload: Value,
    cash: i64,
    deduction: Deduction,
}

struct BuiltLine {
    product: Product,
    quantity: i64,
    choices: Vec<Choice>,
    line_amount: i64,
    promo: i64,
    order_share: i64,
    net: i64,
    total: i64,
}

// The floor of each share, then the rupiah that are left to the largest fractions, the first line
// winning a tie, so the shares add up to `total` exactly.
fn split(total: i64, bases: &[i64]) -> Vec<i64> {
    let sum: i64 = bases.iter().sum();
    if sum == 0 {
        return vec![0; bases.len()];
    }
    let mut shares: Vec<i64> = bases.iter().map(|base| total * base / sum).collect();
    let left = (total - shares.iter().sum::<i64>()) as usize;
    let mut order: Vec<usize> = (0..bases.len()).collect();
    order.sort_by_key(|&line| (Reverse(total * bases[line] % sum), line));
    for &line in order.iter().take(left) {
        shares[line] += 1;
    }
    shares
}

// What a line takes out of stock: the recipe or the item itself, plus the changes of its options,
// times the quantity. A change that outweighs the recipe leaves nothing to take out.
fn take(product: Product, quantity: i64, choices: &[Choice]) -> BTreeMap<u64, i128> {
    let quantity = i128::from(quantity);
    let mut amounts: BTreeMap<u64, i128> = BTreeMap::new();
    if product.recipe().is_empty() {
        if product.stocked() {
            amounts.insert(product.number(), quantity * 1000);
        }
    } else {
        for (ingredient, milli) in product.recipe() {
            *amounts.entry(*ingredient).or_default() += quantity * i128::from(*milli);
        }
    }
    for choice in choices {
        for (ingredient, milli) in choice.deltas() {
            *amounts.entry(*ingredient).or_default() += quantity * i128::from(*milli);
        }
    }
    amounts.retain(|_, milli| *milli > 0);
    amounts
}

// One to four lines: the product, the quantity, the options of a drink and a preset discount on
// some lines.
fn pick_lines(number: u64, at: u64) -> Vec<BuiltLine> {
    let count = 1 + mix(number, at, 0) % 4;
    (0..count)
        .map(|n| {
            let pick = |salt: u64| mix(number, at, 16 + n * 8 + salt);
            let product = match pick(0) % 10 {
                0..=3 => Product::Latte,
                4..=6 => Product::Kopi,
                7 | 8 => Product::Water,
                _ => Product::Bag,
            };
            let mut choices = Vec::new();
            if !product.recipe().is_empty() {
                choices.push(if pick(1) % 10 < 4 {
                    Choice::LessSugar
                } else {
                    Choice::Normal
                });
                if pick(2).is_multiple_of(4) {
                    choices.push(Choice::ExtraShot);
                }
            }
            let quantity = 1 + (pick(3) % 3) as i64;
            let unit = product.price()
                + choices
                    .iter()
                    .map(|choice| choice.price_delta())
                    .sum::<i64>();
            let line_amount = unit * quantity;
            let promo = if pick(4).is_multiple_of(4) {
                line_amount / 10
            } else {
                0
            };
            BuiltLine {
                product,
                quantity,
                choices,
                line_amount,
                promo,
                order_share: 0,
                net: 0,
                total: 0,
            }
        })
        .collect()
}

// The voucher on some bills of 10,000 or more, split over the lines by what the line preset
// discount left, and the net of each line. Returns the discount of the whole bill.
fn discount_lines(lines: &mut [BuiltLine], number: u64, at: u64) -> i64 {
    let items: i64 = lines.iter().map(|line| line.line_amount).sum();
    if items >= ORDER_DISCOUNT_FROM && mix(number, at, 8).is_multiple_of(5) {
        let bases: Vec<i64> = lines
            .iter()
            .map(|line| line.line_amount - line.promo)
            .collect();
        for (line, share) in lines.iter_mut().zip(split(ORDER_DISCOUNT, &bases)) {
            line.order_share = share;
        }
    }
    for line in lines.iter_mut() {
        line.net = line.line_amount - line.promo - line.order_share;
        line.total = line.net;
    }
    lines.iter().map(|line| line.promo + line.order_share).sum()
}

// PBJT on the lines that carry it, inside their price or on top. On top, the tax is split over
// the taxed lines, so the total of a line is its net and its share. Returns the tax entries of
// the sale and their sum.
fn pbjt(lines: &mut [BuiltLine], inclusive: bool) -> (Vec<Value>, i64) {
    let taxed: Vec<usize> = (0..lines.len())
        .filter(|&n| lines[n].product.taxed())
        .collect();
    if taxed.is_empty() {
        return (Vec::new(), 0);
    }
    let taxed_net: i64 = taxed.iter().map(|&n| lines[n].net).sum();
    let (tax, base) = if inclusive {
        let rate = 100 + PBJT_PERCENT;
        let tax = (2 * taxed_net * PBJT_PERCENT + rate) / (2 * rate);
        (tax, taxed_net - tax)
    } else {
        let tax = (2 * taxed_net * PBJT_PERCENT + 100) / 200;
        let nets: Vec<i64> = taxed.iter().map(|&n| lines[n].net).collect();
        for (&n, share) in taxed.iter().zip(split(tax, &nets)) {
            lines[n].total += share;
        }
        (tax, taxed_net)
    };
    let entry = json!({
        "taxType": "pbjt", "ratePercent": PBJT_PERCENT.to_string(), "baseAmount": base,
        "amount": tax,
    });
    (vec![entry], tax)
}

// Cash, QRIS, or both on every fifth bill. Returns the payments, the cash and the change.
fn tenders_of(menu: &Menu, number: u64, index: usize, total: i64) -> (Vec<Value>, i64, i64) {
    let at = index as u64;
    let (cash, qris) = if index % 5 == 4 {
        (total / 2, total - total / 2)
    } else if mix(number, at, 9).is_multiple_of(3) {
        (0, total)
    } else {
        (total, 0)
    };
    let mut tenders = Vec::new();
    let mut change = 0;
    if cash > 0 {
        let tendered = (cash + 9_999) / 10_000 * 10_000;
        change = tendered - cash;
        tenders.push(json!({
            "id": uuid(PAYMENT, number, at * 256), "tenderId": menu.cash_tender, "kind": "cash",
            "name": "Tunai", "amount": cash, "tenderedAmount": tendered, "referenceNumber": null,
        }));
    }
    if qris > 0 {
        tenders.push(json!({
            "id": uuid(PAYMENT, number, at * 256 + 1), "tenderId": catalogue_id(QRIS),
            "kind": "edc_qris", "name": "QRIS", "amount": qris, "tenderedAmount": null,
            "referenceNumber": format!("QR{index:06}"),
        }));
    }
    (tenders, cash, change)
}

fn line_json(menu: &Menu, number: u64, at: u64, n: usize, line: &BuiltLine) -> Value {
    let mut discounts = Vec::new();
    if line.promo > 0 {
        discounts.push(json!({
            "applicationId": uuid(APPLICATION, number, at * 256 + n as u64),
            "discountId": catalogue_id(PROMO), "name": "Promo 10%", "kind": "percent",
            "scope": "line", "origin": "preset", "percent": "10", "amount": line.promo,
            "reason": null, "beneficiaryStaffId": null,
        }));
    }
    if line.order_share > 0 {
        discounts.push(json!({
            "applicationId": uuid(APPLICATION, number, at * 256 + 255),
            "discountId": catalogue_id(VOUCHER), "name": "Voucher 2000", "kind": "amount",
            "scope": "order", "origin": "preset", "percent": null, "amount": line.order_share,
            "reason": null, "beneficiaryStaffId": null,
        }));
    }
    let modifiers: Vec<Value> = line
        .choices
        .iter()
        .map(|choice| {
            json!({
                "modifierId": menu.option_id(*choice),
                "modifierGroupId": catalogue_id(choice.group()),
                "name": choice.name(), "priceDelta": choice.price_delta(),
                "ingredientDeltas": ingredient_lines(choice.deltas()),
            })
        })
        .collect();
    json!({
        "id": uuid(LINE, number, at * 256 + n as u64), "position": n + 1,
        "itemId": catalogue_id(line.product.number()), "itemName": line.product.name(),
        "barcode": null,
        "recipeVersionId": line.product.recipe_version().map(catalogue_id),
        "quantity": line.quantity, "listUnitPrice": line.product.price(),
        "modifiers": modifiers, "note": null,
        "taxRatePercent": line.product.taxed().then(|| PBJT_PERCENT.to_string()),
        "lineAmount": line.line_amount, "discounts": discounts, "netAmount": line.net,
        "totalAmount": line.total,
    })
}

// A bill of `index` for the till: PBJT inside the price on even tills and on top on odd ones.
fn build_sale(
    menu: &Menu,
    till: &Till,
    shift_id: &str,
    index: usize,
    daily: usize,
    sold_at: &str,
) -> Sale {
    let (number, at) = (till.number, index as u64);
    let inclusive = number.is_multiple_of(2);
    let mut lines = pick_lines(number, at);
    let items_amount: i64 = lines.iter().map(|line| line.line_amount).sum();
    let discount_amount = discount_lines(&mut lines, number, at);
    let (taxes, tax_amount) = pbjt(&mut lines, inclusive);
    let total_amount = items_amount - discount_amount + if inclusive { 0 } else { tax_amount };
    let (tenders, cash, change_amount) = tenders_of(menu, number, index, total_amount);

    let mut deduction = Deduction::default();
    for line in &lines {
        deduction.line(&take(line.product, line.quantity, &line.choices));
    }
    let line_values: Vec<Value> = lines
        .iter()
        .enumerate()
        .map(|(n, line)| line_json(menu, number, at, n, line))
        .collect();
    let payload = json!({
        "id": uuid(SALE, number, at), "shiftId": shift_id, "staffId": till.staff,
        "soldAt": sold_at, "orderNumber": format!("{}-{daily:03}", till.letter),
        "receiptNumber": format!("{}{:06}", till.letter, index + 1), "orderNote": null,
        "lines": line_values, "isTaxInclusive": inclusive, "taxes": taxes,
        "itemsAmount": items_amount, "discountAmount": discount_amount, "taxAmount": tax_amount,
        "totalAmount": total_amount, "tenders": tenders, "changeAmount": change_amount,
    });
    Sale {
        payload,
        cash,
        deduction,
    }
}

fn envelope(
    till: &Till,
    sequence: usize,
    kind: &str,
    field: &str,
    at: &str,
    payload: Value,
) -> Value {
    json!({
        "id": uuid(OP, till.number, sequence as u64), "createdEpoch": till.epoch,
        "sequence": sequence, "type": kind, "version": 1, "createdAt": at, field: payload,
    })
}

fn shift_open(till: &Till, sequence: usize, shift: &str, at: &str, float: i64) -> Value {
    let payload = json!({
        "shiftId": shift, "openedAt": at, "openedByStaffId": till.staff, "openingFloat": float,
    });
    envelope(till, sequence, "shift.open", "shiftOpen", at, payload)
}

fn shift_close(till: &Till, sequence: usize, shift: &str, at: &str, counted: i64) -> Value {
    let payload = json!({
        "shiftId": shift, "closedAt": at, "closedByStaffId": till.staff, "countedCash": counted,
    });
    envelope(till, sequence, "shift.close", "shiftClose", at, payload)
}

fn sale_op(till: &Till, sequence: usize, at: &str, payload: Value) -> Value {
    envelope(till, sequence, "sale.create", "saleCreate", at, payload)
}

// A log that is made once, with what it holds and what it must leave behind.
struct Fixed {
    ops: Vec<Value>,
    sales: usize,
    expected: Expected,
}

// Where the operations of a log come from.
#[derive(Clone)]
enum Source {
    // Shifts and sales made from the number of the operation.
    Generated {
        layout: Arc<Layout>,
        menu: Arc<Menu>,
    },
    Fixed(Arc<Fixed>),
}

// The whole log of one till: its operations in sequence.
#[derive(Clone)]
pub struct Backlog {
    source: Source,
    till: Till,
}

impl Backlog {
    pub fn new(layout: Arc<Layout>, menu: Arc<Menu>, till: Till) -> Self {
        Self {
            source: Source::Generated { layout, menu },
            till,
        }
    }

    pub fn total_ops(&self) -> usize {
        match &self.source {
            Source::Generated { layout, .. } => layout.sales + 2 * layout.days.len(),
            Source::Fixed(log) => log.ops.len(),
        }
    }

    pub fn sales(&self) -> usize {
        match &self.source {
            Source::Generated { layout, .. } => layout.sales,
            Source::Fixed(log) => log.sales,
        }
    }

    // Every day of a generated log is a shift, and a fixed log is one shift.
    pub fn shifts(&self) -> usize {
        match &self.source {
            Source::Generated { layout, .. } => layout.days.len(),
            Source::Fixed(_) => 1,
        }
    }

    fn shift_id(&self, day: usize) -> String {
        uuid(SHIFT, self.till.number, day as u64)
    }

    // The sale `offset` places into the day, and its index among the sales of the till.
    fn sale(
        &self,
        layout: &Layout,
        menu: &Menu,
        day_number: usize,
        offset: usize,
    ) -> (usize, Sale) {
        let index = layout.days[day_number].first_sale + offset;
        let sold_at = instant(layout.sold_ms(index));
        let shift = self.shift_id(day_number);
        let sale = build_sale(menu, &self.till, &shift, index, offset + 1, &sold_at);
        (index, sale)
    }

    // The operation with the 0-based number `k`: a shift opens, its sales follow, and it closes.
    pub fn op(&self, k: usize) -> Value {
        let (layout, menu) = match &self.source {
            Source::Generated { layout, menu } => (layout, menu),
            Source::Fixed(log) => return log.ops[k].clone(),
        };
        let day_number = layout.days.partition_point(|day| day.first_op <= k) - 1;
        let day = &layout.days[day_number];
        let (offset, sequence) = (k - day.first_op, k + 1);
        let shift = self.shift_id(day_number);
        if offset == 0 {
            let at = instant(layout.sold_ms(day.first_sale) - SHIFT_MARGIN_MS);
            return shift_open(&self.till, sequence, &shift, &at, OPENING_FLOAT);
        }
        if offset <= day.sales {
            let (index, sale) = self.sale(layout, menu, day_number, offset - 1);
            let at = instant(layout.sold_ms(index));
            return sale_op(&self.till, sequence, &at, sale.payload);
        }
        let at = instant(layout.sold_ms(day.first_sale + day.sales - 1) + SHIFT_MARGIN_MS);
        let cash: i64 = (0..day.sales)
            .map(|n| self.sale(layout, menu, day_number, n).1.cash)
            .sum();
        shift_close(&self.till, sequence, &shift, &at, OPENING_FLOAT + cash)
    }

    // What the log leaves in stock and in the cash of its shifts.
    pub fn expected(&self) -> Expected {
        let (layout, menu) = match &self.source {
            Source::Generated { layout, menu } => (layout, menu),
            Source::Fixed(log) => return log.expected.clone(),
        };
        let mut expected = Expected::default();
        for (day_number, day) in layout.days.iter().enumerate() {
            for offset in 0..day.sales {
                let (_, sale) = self.sale(layout, menu, day_number, offset);
                expected.deduction.add(&sale.deduction);
                expected.cash += sale.cash;
            }
        }
        expected
    }
}

// A sale of the largest size the contract allows by lines: `WORST_LINES` lines of the item whose
// recipe has `WORST_INGREDIENTS` ingredients, which is 100 movements a line. The first `fat` lines
// also carry 20 modifiers of 20 ingredient changes, which are 400 more movements on each of them.
fn mega_sale(menu: &Menu, till: &Till, shift: &str, n: u64, fat: u64, sold_at: &str) -> Sale {
    let number = till.number;
    let lines: Vec<Value> = (0..WORST_LINES)
        .map(|line| {
            let place = n * 256 + line;
            let modifiers: Vec<Value> = if line < fat {
                (0..MODIFIERS_MAX)
                    .map(|m| {
                        let changes: Vec<(u64, i64)> = (0..DELTAS_MAX)
                            .map(|d| (DELTA_INGREDIENT + m * DELTAS_MAX + d, 1_000))
                            .collect();
                        json!({
                            "modifierId": uuid(MODIFIER, number, place * 32 + m),
                            "modifierGroupId": catalogue_id(SUGAR_GROUP), "name": "Extra",
                            "priceDelta": 0, "ingredientDeltas": ingredient_lines(&changes),
                        })
                    })
                    .collect()
            } else {
                Vec::new()
            };
            json!({
                "id": uuid(LINE, number, place), "position": line + 1,
                "itemId": catalogue_id(MEGA), "itemName": "Mega bowl", "barcode": null,
                "recipeVersionId": catalogue_id(MEGA_RECIPE), "quantity": 1,
                "listUnitPrice": 1_000, "modifiers": modifiers, "note": null,
                "taxRatePercent": null, "lineAmount": 1_000, "discounts": [],
                "netAmount": 1_000, "totalAmount": 1_000,
            })
        })
        .collect();
    let total = 1_000 * WORST_LINES as i64;
    let payload = json!({
        "id": uuid(SALE, number, n), "shiftId": shift, "staffId": till.staff, "soldAt": sold_at,
        "orderNumber": format!("{}-{:03}", till.letter, n + 1),
        "receiptNumber": format!("{}{:06}", till.letter, n + 1), "orderNote": null,
        "lines": lines, "isTaxInclusive": false, "taxes": [], "itemsAmount": total,
        "discountAmount": 0, "taxAmount": 0, "totalAmount": total,
        "tenders": [{
            "id": uuid(PAYMENT, number, n), "tenderId": menu.cash_tender, "kind": "cash",
            "name": "Tunai", "amount": total, "tenderedAmount": total, "referenceNumber": null,
        }],
        "changeAmount": 0,
    });
    let mut deduction = Deduction {
        movements: WORST_LINES * WORST_INGREDIENTS + fat * DELTA_INGREDIENTS,
        milli: BTreeMap::new(),
    };
    for ingredient in 0..WORST_INGREDIENTS {
        deduction
            .milli
            .insert(MEGA_INGREDIENT + ingredient, i128::from(WORST_LINES) * 1000);
    }
    for ingredient in 0..DELTA_INGREDIENTS {
        deduction
            .milli
            .insert(DELTA_INGREDIENT + ingredient, i128::from(fat) * 1000);
    }
    Sale {
        payload,
        cash: total,
        deduction,
    }
}

// One shift of a till of its own with sales in it, made once. `fat` is the count of lines of each
// sale that carry modifiers. `fits` gets the count of sales so far and the bytes of the sales with
// the next one, and says whether that sale still belongs to the log.
fn fixed_log(
    menu: &Menu,
    till: &Till,
    t0_ms: i64,
    fat: u64,
    fits: impl Fn(usize, usize) -> bool,
) -> Backlog {
    let shift = uuid(SHIFT, till.number, 0);
    let opened = instant(t0_ms - 31 * 60_000);
    let mut ops = vec![shift_open(till, 1, &shift, &opened, 0)];
    let mut expected = Expected::default();
    let mut bytes = 0;
    while ops.len() < 1 + MAX_BATCH_SALES {
        let n = ops.len() as u64 - 1;
        let at = instant(t0_ms - 30 * 60_000 + n as i64 * 1000);
        let sale = mega_sale(menu, till, &shift, n, fat, &at);
        let op = sale_op(till, ops.len() + 1, &at, sale.payload);
        let size = op.to_string().len() + 1;
        if !fits(ops.len() - 1, bytes + size) {
            break;
        }
        bytes += size;
        expected.deduction.add(&sale.deduction);
        expected.cash += sale.cash;
        ops.push(op);
    }
    let closed = instant(t0_ms - 20 * 60_000);
    ops.push(shift_close(
        till,
        ops.len() + 1,
        &shift,
        &closed,
        expected.cash,
    ));
    Backlog {
        source: Source::Fixed(Arc::new(Fixed {
            sales: ops.len() - 2,
            ops,
            expected,
        })),
        till: till.clone(),
    }
}

// The largest single sale: its 200 lines and as many modifiers as fit in a body of 1 MiB.
pub fn worst_sale(menu: &Menu, till: &Till, t0_ms: i64) -> Backlog {
    fixed_log(menu, till, t0_ms, FAT_LINES, |sales, _| sales < 1)
}

// The largest batch: as many sales of 200 recipe lines as fit in a body of 1 MiB. A recipe line
// writes 100 movements in about 350 bytes and a modifier change one in about 80, so the recipe
// lines give the most movements for the bytes.
pub fn worst_batch(menu: &Menu, till: &Till, t0_ms: i64) -> Backlog {
    fixed_log(menu, till, t0_ms, 0, |_, bytes| bytes <= BATCH_BODY_BYTES)
}
