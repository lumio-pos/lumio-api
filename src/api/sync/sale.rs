// The operation `sale.create`: a till took a paid sale (`docs/contract/sync.md`,
// "SaleCreatePayload").
//
// A sale is a fact that already happened, so it is never refused for a value the server can still
// store. The server keeps what the till sent, adds the amounts up and flags what does not match,
// and only a payload it cannot read or store is quarantined: a field of the wrong type, a text
// with a NUL or over what is kept, an array past its cap, a repeated line or payment id, and a
// value that the database refuses. The tables hold no key on an item, a tender, a staff member or
// a shift, so a catalogue that moved on never refuses a sale. A sale never stamps a change and
// never takes the change counter, because no till pulls a sale. Every statement locks in one
// order, the device row of the push, then the shift (its advisory lock, then its row), then the
// stock of the outlet, and last the rollup rows of the sales reports (`reports::rollup`, which
// takes the stock lock of the outlet first), so a batch that carries sales of one shift waits for
// another and never deadlocks. The sale takes its goods out of stock in the same transaction
// (`stock::sales`), and the stock never refuses it.

use std::collections::{BTreeSet, HashSet};

use sea_orm::{ConnectionTrait, DbErr, prelude::Uuid};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use utoipa::{
    ToSchema,
    openapi::{Ref, Schema, schema::ArrayBuilder},
};

use super::{
    budget::movements_fit,
    ingest::Effect,
    push::{Reader, Refusal},
    shift::{actor, applied_or_clash, capped, lock_shift, read_staff, same_or_clash, statement},
};
use crate::{
    api::{
        decimal::{self, PERCENT, RATE},
        discounts::DiscountScope,
        envelope::capped_array_result,
        items, modifier_groups,
        quantity::{self, IngredientQuantity, capped_quantities_schema},
        refunds::amounts::{LineFacts, line_taxes},
        reports::rollup,
        sales::SaleFlag,
        shifts::ShiftStatus,
        stock::sales::{Plan, SoldLine, plan},
        tenders::TenderKind,
    },
    audit,
    db::TenantTx,
    permission::Permission,
};

pub(super) const FIELD: &str = "saleCreate";

// The most the server stores of any text of a sale. A longer text is a payload it cannot read,
// because a megabyte of text would sit in every sale of a page. What a till is meant to send is
// shorter and said in the schema of each field.
const TEXT_STORE_MAX: usize = 1000;
// A receipt number is indexed, and a btree entry holds about 2700 bytes, so a text kept up to
// `TEXT_STORE_MAX` of four-byte characters would fail the insert. The till makes a short code.
const RECEIPT_NUMBER_MAX: usize = 64;
const LINES_MAX: usize = 200;
// The most an item of the catalogue lets a line pick. The body limit of a push bounds the sale as
// a whole.
const MODIFIERS_MAX: usize = items::GROUPS_MAX * modifier_groups::OPTIONS_MAX;
// The description of `modifiers` names the number.
const _: () = assert!(MODIFIERS_MAX == 1000);
const DELTAS_MAX: usize = 20;
const DISCOUNTS_MAX: usize = 5;
const TAXES_MAX: usize = 4;
const TENDERS_MAX: usize = 5;

/// Who chose a discount of a sale.
///
/// - `preset`: a discount a manager created, which the cashier picked or the till gave by itself.
/// - `manual`: a discount typed by staff whose role has the permission to give one. A staff member whose role lacks it flags the sale `staff_lacked_permission`.
#[derive(Clone, Copy, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[schema(examples("preset"))]
pub(in crate::api) enum DiscountOrigin {
    Preset,
    Manual,
}

/// How a discount of a sale was worked out. The free units of a `buy_get` discount are an `amount`.
///
/// - `percent`: a percent of the base.
/// - `amount`: rupiah.
#[derive(Clone, Copy, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[schema(examples("percent"))]
pub(in crate::api) enum SaleDiscountKind {
    Percent,
    Amount,
}

/// What a tax of a sale is.
///
/// - `pbjt`: the regional restaurant tax.
#[derive(Clone, Copy, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[schema(examples("pbjt"))]
pub(in crate::api) enum TaxType {
    Pbjt,
}

/// The payload of a `sale.create` operation: a paid sale that the till took.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(in crate::api) struct SaleCreatePayload {
    /// Sale id made on the till. An operation that sends a sale the server holds already, with the same content from the same till, changes nothing. A sale id the server holds with other content, or from another till, is quarantined with `E-200004`.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b9a01")
    )]
    id: String,
    /// The shift the sale belongs to. A shift the server does not know, or one that another till opened, flags the sale `unknown_reference`. A shift that is closed still takes the sale, and the shift gets `ops_after_close`.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8e10")
    )]
    shift_id: String,
    /// The staff member who rang the sale. A staff member the server does not know flags the sale `unknown_reference`, and a role without the permission to sell flags it `staff_lacked_permission`.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8c20")
    )]
    staff_id: String,
    /// The till clock when the sale was paid, in UTC. Written with seconds and a final `Z`. Any other form, `+00:00` included, quarantines the operation. The server works out the business date from it. A time more than 5 minutes after the server received the sale, or more than 7 days before, flags the sale `clock_out_of_range`.
    #[schema(format = DateTime, examples("2026-12-20T10:15:00.000Z"))]
    sold_at: String,
    /// The short daily order number, such as `A-017`. The till sends 1 to 16 characters, and up to 1000 characters are kept as sent. It is for display and is not unique.
    #[schema(max_length = 1000, examples("A-017"))]
    order_number: String,
    /// The receipt number, made of the `deviceLetter` of the till and a counter of the till that a new enrolment does not restart. The till sends 1 to 32 characters, and up to 64 characters are kept as sent. A number that another sale of the same till has flags the sale `receipt_number_reused`.
    #[schema(max_length = 64, examples("A-000412"))]
    receipt_number: String,
    /// Free text for the whole order. The till sends up to 500 characters, and up to 1000 characters are kept as sent. Null or absent when there is none.
    #[schema(max_length = 1000, examples("No ice"))]
    order_note: Option<String>,
    #[schema(schema_with = lines_schema)]
    lines: Vec<SaleLine>,
    /// The price mode the till billed with: true when item prices already held the tax, false when the tax was added on top. Set also when `taxes` is empty. The server keeps it as sent and never reads the setting of the tenant.
    #[schema(examples(false))]
    is_tax_inclusive: bool,
    #[schema(schema_with = taxes_schema)]
    taxes: Vec<SaleTax>,
    /// The sum of the `lineAmount` of the lines, in rupiah, from -10000000000000 to 10000000000000. A sum that does not match flags the sale `totals_mismatch`, and the value is kept as sent.
    #[schema(format = Int64, minimum = -10000000000000_i64, maximum = 10000000000000_i64, examples(44_000))]
    items_amount: i64,
    /// The sum of the discount amounts of every line, in rupiah, from -10000000000000 to 10000000000000. A sum that does not match flags the sale `totals_mismatch`, and the value is kept as sent.
    #[schema(format = Int64, minimum = -10000000000000_i64, maximum = 10000000000000_i64, examples(4_000))]
    discount_amount: i64,
    /// The sum of the tax amounts, in rupiah, from -10000000000000 to 10000000000000. A sum that does not match flags the sale `totals_mismatch`, and the value is kept as sent.
    #[schema(format = Int64, minimum = -10000000000000_i64, maximum = 10000000000000_i64, examples(4_000))]
    tax_amount: i64,
    /// What the customer owes, in rupiah, from -10000000000000 to 10000000000000. It is the items less the discounts, plus the tax when `isTaxInclusive` is false. A value that does not match flags the sale `totals_mismatch`, and it is kept as sent.
    #[schema(format = Int64, minimum = -10000000000000_i64, maximum = 10000000000000_i64, examples(44_000))]
    total_amount: i64,
    #[schema(schema_with = tenders_schema)]
    tenders: Vec<SaleTender>,
    /// The cash change handed back, in rupiah, from -10000000000000 to 10000000000000. A value that does not match the cash handed over flags the sale `totals_mismatch`, and it is kept as sent.
    #[schema(format = Int64, minimum = -10000000000000_i64, maximum = 10000000000000_i64, examples(6_000))]
    change_amount: i64,
}

/// One line of a sale, with what the till knew of the item when it sold.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(in crate::api) struct SaleLine {
    /// Line id made on the till. It is unique inside the sale, and a repeat of it in the same sale is quarantined.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b9b01")
    )]
    id: String,
    /// Place of the line on the receipt, from 1. The server keeps it as sent.
    #[schema(format = Int32, examples(1))]
    position: i32,
    /// The item sold. An item the tenant does not hold flags the sale `unknown_reference`. An archived item is known.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8f01")
    )]
    item_id: String,
    /// The name of the item at the time of sale. The till sends 1 to 120 characters, and up to 1000 characters are kept as sent.
    #[schema(max_length = 1000, examples("Es kopi susu"))]
    item_name: String,
    /// The barcode scanned or held by the item. The till sends up to 64 characters, and up to 1000 characters are kept as sent. Null or absent when there is none.
    #[schema(max_length = 1000, examples("8991234567890"))]
    barcode: Option<String>,
    /// The recipe version the till held for the item. Null or absent for an item with no recipe. The server keeps it as sent.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8f21")
    )]
    recipe_version_id: Option<String>,
    /// Units sold, a whole number from 1. A number below 1 is kept as sent and flags the sale `totals_mismatch`.
    #[schema(format = Int32, examples(2))]
    quantity: i32,
    /// The price of one unit at the time of sale, in rupiah: the catalogue price, or the typed price of an `open_price` item or typed fee of a service. On a line with `isPassThrough` true, the amount the customer named. From -10000000000000 to 10000000000000.
    #[schema(format = Int64, minimum = -10000000000000_i64, maximum = 10000000000000_i64, examples(20_000))]
    list_unit_price: i64,
    #[schema(schema_with = modifiers_schema)]
    modifiers: Vec<SaleLineModifier>,
    /// The note of the line. The till sends up to 200 characters, and up to 1000 characters are kept as sent. Null or absent when there is none.
    #[schema(max_length = 1000, examples("Less sugar"))]
    note: Option<String>,
    /// The tax rate that applied to the line, as a decimal text in percent with up to 2 whole digits and up to 2 decimals. Null or absent when the item carried no tax at the time of sale, and then the line has no tax.
    #[schema(pattern = "^[0-9]{1,2}(\\.[0-9]{1,2})?$", examples("10"))]
    tax_rate_percent: Option<String>,
    /// The line before discounts: the list price plus the price changes of the modifiers, taken as 0 when that sum is below 0, times the quantity, in rupiah, from -10000000000000 to 10000000000000. A value that does not match flags the sale `totals_mismatch`, and it is kept as sent.
    #[schema(format = Int64, minimum = -10000000000000_i64, maximum = 10000000000000_i64, examples(44_000))]
    line_amount: i64,
    #[schema(schema_with = discounts_schema)]
    discounts: Vec<SaleLineDiscount>,
    /// The line less its discounts, in rupiah, from -10000000000000 to 10000000000000. A value that does not match flags the sale `totals_mismatch`, and it is kept as sent.
    #[schema(format = Int64, minimum = -10000000000000_i64, maximum = 10000000000000_i64, examples(40_000))]
    net_amount: i64,
    /// What the line was charged, in rupiah, from -10000000000000 to 10000000000000: the net amount, plus the share of the tax when `isTaxInclusive` is false and the line has a tax rate. A value that does not match flags the sale `totals_mismatch`, and it is kept as sent.
    #[schema(format = Int64, minimum = -10000000000000_i64, maximum = 10000000000000_i64, examples(44_000))]
    total_amount: i64,
    /// True for money that the shop only hands on, such as the amount of a top-up. Such a line has no tax rate and no discount, or the sale is flagged `totals_mismatch`. The sales reports show its money apart. Null or absent means false.
    #[schema(examples(false))]
    is_pass_through: Option<bool>,
}

/// A modifier option chosen on a line, as the till held it.
#[derive(Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(in crate::api) struct SaleLineModifier {
    /// The option chosen. The server keeps it as sent.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8f31")
    )]
    pub(in crate::api) modifier_id: String,
    /// The group of the option. The server keeps it as sent.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8f41")
    )]
    pub(in crate::api) modifier_group_id: String,
    /// The name of the option at the time of sale. The till sends 1 to 120 characters, and up to 1000 characters are kept as sent.
    #[schema(max_length = 1000, examples("Large"))]
    pub(in crate::api) name: String,
    /// The change of the price of one unit of the line, in rupiah, from -10000000000000 to 10000000000000. It may be negative.
    #[schema(format = Int64, minimum = -10000000000000_i64, maximum = 10000000000000_i64, examples(2_000))]
    pub(in crate::api) price_delta: i64,
    #[schema(schema_with = ingredient_deltas_schema)]
    pub(in crate::api) ingredient_deltas: Vec<IngredientQuantity>,
}

/// The share of a discount that one line carries.
#[derive(Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(in crate::api) struct SaleLineDiscount {
    /// Shared by every line that carries a share of one order discount. For a line discount it belongs to that discount alone.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b9c01")
    )]
    pub(in crate::api) application_id: String,
    /// The preset discount a manager created. Null or absent for a manual discount. The server keeps it as sent.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d01")
    )]
    pub(in crate::api) discount_id: Option<String>,
    /// The name of the discount at the time of sale. The till sends 1 to 120 characters, and up to 1000 characters are kept as sent.
    #[schema(max_length = 1000, examples("Member 5%"))]
    pub(in crate::api) name: String,
    #[schema(inline)]
    pub(in crate::api) kind: SaleDiscountKind,
    #[schema(inline)]
    pub(in crate::api) scope: DiscountScope,
    #[schema(inline)]
    pub(in crate::api) origin: DiscountOrigin,
    /// The percent when `kind` is `percent`, as a decimal text with up to 3 whole digits and up to 2 decimals. Null or absent otherwise.
    #[schema(pattern = "^[0-9]{1,3}(\\.[0-9]{1,2})?$", examples("5"))]
    pub(in crate::api) percent: Option<String>,
    /// The rupiah that this line carries of the discount, from -10000000000000 to 10000000000000. It is what the discount really takes off, never more than what is left of the line: a voucher of 10000 on a line of 8000 sends 8000. A negative value is kept as sent and flags the sale `totals_mismatch`.
    #[schema(format = Int64, minimum = -10000000000000_i64, maximum = 10000000000000_i64, examples(4_000))]
    pub(in crate::api) amount: i64,
    /// The reason the cashier gave. The till sends up to 200 characters, and up to 1000 characters are kept as sent. Null or absent when there is none.
    #[schema(max_length = 1000, examples("Loyal customer"))]
    pub(in crate::api) reason: Option<String>,
    /// The staff member who gets an employee discount. Null or absent otherwise. The server keeps it as sent.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8c21")
    )]
    pub(in crate::api) beneficiary_staff_id: Option<String>,
}

/// A tax of the bill.
#[derive(Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(in crate::api) struct SaleTax {
    #[schema(inline)]
    pub(in crate::api) tax_type: TaxType,
    /// The rate that applied, as a decimal text in percent with up to 2 whole digits and up to 2 decimals: the rate of the tenant or the override of the outlet.
    #[schema(pattern = "^[0-9]{1,2}(\\.[0-9]{1,2})?$", examples("10"))]
    pub(in crate::api) rate_percent: String,
    /// The amount the tax is worked out on, after discounts, in rupiah, from -10000000000000 to 10000000000000. When `isTaxInclusive` is true it is that amount less the tax. With one tax on the bill, a value that does not match flags the sale `totals_mismatch`, and it is kept as sent.
    #[schema(format = Int64, minimum = -10000000000000_i64, maximum = 10000000000000_i64, examples(40_000))]
    pub(in crate::api) base_amount: i64,
    /// The tax of the bill, in rupiah, from -10000000000000 to 10000000000000. The server never works it out again.
    #[schema(format = Int64, minimum = -10000000000000_i64, maximum = 10000000000000_i64, examples(4_000))]
    pub(in crate::api) amount: i64,
}

/// One payment of a sale.
#[derive(Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(in crate::api) struct SaleTender {
    /// Payment id made on the till. It is unique inside the sale, and a repeat of it in the same sale is quarantined.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b9d01")
    )]
    pub(in crate::api) id: String,
    /// The configured tender. A tender the tenant does not hold flags the sale `unknown_reference`. A tender that is turned off is known.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8e01")
    )]
    pub(in crate::api) tender_id: String,
    #[schema(inline)]
    pub(in crate::api) kind: TenderKind,
    /// The name of the tender at the time of sale. The till sends 1 to 60 characters, and up to 1000 characters are kept as sent.
    #[schema(max_length = 1000, examples("Cash"))]
    pub(in crate::api) name: String,
    /// The amount applied to the bill, in rupiah, from -10000000000000 to 10000000000000. The till sends 1 or more. The cash of the shift counts this amount of a `cash` payment, never the cash handed over.
    #[schema(format = Int64, minimum = -10000000000000_i64, maximum = 10000000000000_i64, examples(44_000))]
    pub(in crate::api) amount: i64,
    /// The cash handed over, in rupiah, from -10000000000000 to 10000000000000. Null or absent for a payment that is not `cash`. A value below `amount`, or one on a payment that is not `cash`, flags the sale `totals_mismatch`.
    #[schema(format = Int64, minimum = -10000000000000_i64, maximum = 10000000000000_i64, examples(50_000))]
    pub(in crate::api) tendered_amount: Option<i64>,
    /// The number the cashier typed for a payment that is not `cash`, to match it at the close of the till. The till sends up to 64 characters, and up to 1000 characters are kept as sent. Null or absent when there is none.
    #[schema(max_length = 1000, examples("QR-88123"))]
    pub(in crate::api) reference_number: Option<String>,
}

fn lines_schema() -> Schema {
    ArrayBuilder::new()
        .items(Ref::from_schema_name("SaleLine"))
        .min_items(Some(1))
        .max_items(Some(LINES_MAX))
        .description(Some("The sold lines, 1 to 200."))
        .examples([json!([{
            "id": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b9b01",
            "position": 1,
            "itemId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8f01",
            "itemName": "Es kopi susu",
            "barcode": null,
            "recipeVersionId": null,
            "quantity": 2,
            "listUnitPrice": 20_000,
            "modifiers": [{
                "modifierId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8f31",
                "modifierGroupId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8f41",
                "name": "Large",
                "priceDelta": 2_000,
                "ingredientDeltas": [],
            }],
            "note": null,
            "taxRatePercent": "10",
            "lineAmount": 44_000,
            "discounts": [{
                "applicationId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b9c01",
                "discountId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d01",
                "name": "Member",
                "kind": "amount",
                "scope": "line",
                "origin": "preset",
                "percent": null,
                "amount": 4_000,
                "reason": null,
                "beneficiaryStaffId": null,
            }],
            "netAmount": 40_000,
            "totalAmount": 44_000,
            "isPassThrough": false,
        }])])
        .into()
}

pub(in crate::api) fn taxes_schema() -> Schema {
    capped_array_result(
        "SaleTax",
        "The taxes of the bill, 0 to 4. Empty when the outlet charges none.",
        json!([{
            "taxType": "pbjt",
            "ratePercent": "10",
            "baseAmount": 40_000,
            "amount": 4_000,
        }]),
        TAXES_MAX,
    )
}

pub(in crate::api) fn tenders_schema() -> Schema {
    capped_array_result(
        "SaleTender",
        "How the sale was paid, 0 to 5 payments. More than one is a split payment. Empty exactly when `totalAmount` is 0, and any other combination flags the sale `totals_mismatch`.",
        json!([{
            "id": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b9d01",
            "tenderId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8e01",
            "kind": "cash",
            "name": "Cash",
            "amount": 44_000,
            "tenderedAmount": 50_000,
            "referenceNumber": null,
        }]),
        TENDERS_MAX,
    )
}

pub(in crate::api) fn modifiers_schema() -> Schema {
    capped_array_result(
        "SaleLineModifier",
        "The modifier options chosen on the line, 0 to 1000.",
        json!([{
            "modifierId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8f31",
            "modifierGroupId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8f41",
            "name": "Large",
            "priceDelta": 2_000,
            "ingredientDeltas": [],
        }]),
        MODIFIERS_MAX,
    )
}

pub(in crate::api) fn discounts_schema() -> Schema {
    capped_array_result(
        "SaleLineDiscount",
        "The shares of discounts that this line carries, 0 to 5.",
        json!([{
            "applicationId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b9c01",
            "discountId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d01",
            "name": "Member",
            "kind": "amount",
            "scope": "line",
            "origin": "preset",
            "percent": null,
            "amount": 4_000,
            "reason": null,
            "beneficiaryStaffId": null,
        }]),
        DISCOUNTS_MAX,
    )
}

fn ingredient_deltas_schema() -> Schema {
    capped_quantities_schema(
        "The ingredient changes of the option as the till held them at the sale, 0 to 20. A negative quantity takes an ingredient away. Stock reads these and never the current catalogue.",
        DELTAS_MAX,
    )
}

/// What the server needs of a `sale.create` that passed its checks. The rows of the parts are
/// built here, from the values that passed, so the statements that store them take one parameter
/// each and cannot fail on a value.
pub(super) struct SaleCreate {
    id: Uuid,
    shift_id: Uuid,
    staff_id: Uuid,
    sold_at: String,
    order_number: String,
    receipt_number: String,
    order_note: Option<String>,
    is_tax_inclusive: bool,
    items_amount: i64,
    discount_amount: i64,
    tax_amount: i64,
    total_amount: i64,
    change_amount: i64,
    // Each row with the id of its line.
    lines: Vec<(Uuid, Value)>,
    // What the split of the tax reads of each line.
    facts: Vec<LineFacts>,
    // What stock reads of the lines that sell something.
    sold_lines: Vec<SoldLine>,
    modifiers: Vec<Value>,
    discounts: Vec<Value>,
    taxes: Vec<Value>,
    tenders: Vec<Value>,
    item_ids: Vec<String>,
    tender_ids: Vec<String>,
    // What the cash payments add to the drawer of the shift.
    cash: i64,
    manual_discount: bool,
    totals_match: bool,
}

// A text the server stores: no NUL, which a text column cannot hold, and no more than it keeps.
fn stored_up_to<'a>(
    reader: &Reader,
    text: &'a str,
    max: usize,
    path: &str,
) -> Result<&'a str, Refusal> {
    if text.contains('\0') || text.chars().count() > max {
        Err(reader.refuse(Some(path)))
    } else {
        Ok(text)
    }
}

fn stored<'a>(reader: &Reader, text: &'a str, path: &str) -> Result<&'a str, Refusal> {
    stored_up_to(reader, text, TEXT_STORE_MAX, path)
}

fn stored_opt<'a>(
    reader: &Reader,
    text: Option<&'a String>,
    path: &str,
) -> Result<Option<&'a str>, Refusal> {
    text.map(|text| stored(reader, text, path)).transpose()
}

fn uuid_opt(reader: &Reader, text: Option<&String>, path: &str) -> Result<Option<Uuid>, Refusal> {
    text.map(|text| reader.uuid(text, path)).transpose()
}

// A decimal text in the one shape its pattern allows, as units of its last place.
fn units(reader: &Reader, text: &str, format: decimal::Format, path: &str) -> Result<i64, Refusal> {
    decimal::parse(text, format).ok_or_else(|| reader.refuse(Some(path)))
}

// An array that is past its cap is refused under the name of the array.
pub(super) fn within<T>(
    reader: &Reader,
    items: &[T],
    max: usize,
    path: &str,
) -> Result<(), Refusal> {
    if items.len() > max {
        Err(reader.refuse(Some(path)))
    } else {
        Ok(())
    }
}

fn wide(amount: impl Into<i128>) -> i128 {
    amount.into()
}

impl SaleCreatePayload {
    pub(super) fn parse(value: &Value) -> Result<SaleCreate, Refusal> {
        let reader = Reader::new(FIELD);
        let payload: Self = reader.read(value)?;
        let id = reader.uuid(&payload.id, "id")?;
        let shift_id = reader.uuid(&payload.shift_id, "shiftId")?;
        let staff_id = reader.uuid(&payload.staff_id, "staffId")?;
        let sold_at = reader.instant(payload.sold_at.clone(), "soldAt")?;
        let order_number = stored(&reader, &payload.order_number, "orderNumber")?;
        let receipt_number = stored_up_to(
            &reader,
            &payload.receipt_number,
            RECEIPT_NUMBER_MAX,
            "receiptNumber",
        )?;
        let order_note = stored_opt(&reader, payload.order_note.as_ref(), "orderNote")?;
        if payload.lines.is_empty() {
            return Err(reader.refuse(Some("lines")));
        }
        within(&reader, &payload.lines, LINES_MAX, "lines")?;
        within(&reader, &payload.taxes, TAXES_MAX, "taxes")?;
        within(&reader, &payload.tenders, TENDERS_MAX, "tenders")?;

        let mut sale = SaleCreate {
            id,
            shift_id,
            staff_id,
            sold_at,
            order_number: order_number.to_owned(),
            receipt_number: receipt_number.to_owned(),
            order_note: order_note.map(str::to_owned),
            is_tax_inclusive: payload.is_tax_inclusive,
            items_amount: capped(&reader, payload.items_amount, "itemsAmount")?,
            discount_amount: capped(&reader, payload.discount_amount, "discountAmount")?,
            tax_amount: capped(&reader, payload.tax_amount, "taxAmount")?,
            total_amount: capped(&reader, payload.total_amount, "totalAmount")?,
            change_amount: capped(&reader, payload.change_amount, "changeAmount")?,
            lines: Vec::new(),
            facts: Vec::new(),
            sold_lines: Vec::new(),
            modifiers: Vec::new(),
            discounts: Vec::new(),
            taxes: Vec::new(),
            tenders: Vec::new(),
            item_ids: Vec::new(),
            tender_ids: Vec::new(),
            cash: 0,
            manual_discount: false,
            totals_match: payload.totals_add_up(),
        };
        let mut line_ids = HashSet::new();
        for (index, line) in payload.lines.iter().enumerate() {
            sale.read_line(&reader, index, line, &mut line_ids)?;
        }
        for (index, tax) in payload.taxes.iter().enumerate() {
            sale.read_tax(&reader, index, tax)?;
        }
        let mut tender_ids = HashSet::new();
        for (index, tender) in payload.tenders.iter().enumerate() {
            sale.read_tender(&reader, index, tender, &mut tender_ids)?;
        }
        Ok(sale)
    }

    // Whether the amounts add up as a till makes them (`docs/contract/sync.md`). A split gives each
    // line the floor of its share and the leftover rupiah to the largest fractions, so a share is
    // never negative or above its line, and every identity below holds exactly in the till's own
    // arithmetic with no tolerance. A tax and a percent are never worked out again: a till may
    // round them in its own way, and the server accepts the prices of the till as facts. Sums are
    // `i128`, so no value that the read let through can overflow.
    fn totals_add_up(&self) -> bool {
        let inclusive = self.is_tax_inclusive;
        let mut holds = true;
        let mut require = |condition: bool| holds &= condition;
        let (mut items, mut discounts, mut line_totals, mut taxed_net) = (0, 0, 0, 0);
        for line in &self.lines {
            let price = wide(line.list_unit_price)
                + line
                    .modifiers
                    .iter()
                    .map(|modifier| wide(modifier.price_delta))
                    .sum::<i128>();
            let line_discounts: i128 = line
                .discounts
                .iter()
                .map(|discount| wide(discount.amount))
                .sum();
            // Equal to the net amount in both modes unless the line carries a tax of its own that
            // an exclusive bill adds, which can only make it larger.
            let total_ok = if inclusive || line.tax_rate_percent.is_none() {
                line.total_amount == line.net_amount
            } else {
                line.total_amount >= line.net_amount
            };
            require(
                line.quantity >= 1
                    && line.list_unit_price >= 0
                    && line.line_amount >= 0
                    && line.net_amount >= 0
                    && line.total_amount >= 0
                    && line.discounts.iter().all(|discount| discount.amount >= 0)
                    && wide(line.line_amount) == price.max(0) * wide(line.quantity)
                    && wide(line.net_amount) == wide(line.line_amount) - line_discounts
                    && total_ok
                    && (line.is_pass_through != Some(true)
                        || (line.tax_rate_percent.is_none() && line_discounts == 0)),
            );
            items += wide(line.line_amount);
            discounts += line_discounts;
            line_totals += wide(line.total_amount);
            if line.tax_rate_percent.is_some() {
                taxed_net += wide(line.net_amount);
            }
        }
        let tax: i128 = self.taxes.iter().map(|tax| wide(tax.amount)).sum();
        require(
            wide(self.items_amount) == items
                && wide(self.discount_amount) == discounts
                && wide(self.tax_amount) == tax
                && wide(self.total_amount) == items - discounts + if inclusive { 0 } else { tax }
                && wide(self.total_amount) == line_totals
                && [
                    self.items_amount,
                    self.discount_amount,
                    self.tax_amount,
                    self.total_amount,
                    self.change_amount,
                ]
                .iter()
                .all(|amount| *amount >= 0),
        );
        // With several taxes the bases overlap, so only a bill with one tax has a base to check.
        if let [only] = self.taxes.as_slice() {
            require(wide(only.base_amount) == taxed_net - if inclusive { tax } else { 0 });
        }
        let paid: i128 = self.tenders.iter().map(|tender| wide(tender.amount)).sum();
        let given_back: i128 = self
            .tenders
            .iter()
            .filter_map(|tender| {
                tender
                    .tendered_amount
                    .map(|given| wide(given) - wide(tender.amount))
            })
            .sum();
        require(
            wide(self.total_amount) == paid
                && wide(self.change_amount) == given_back
                && self.tenders.iter().all(|tender| {
                    tender.amount >= 1
                        && tender.tendered_amount.is_none_or(|given| {
                            matches!(tender.kind, TenderKind::Cash) && given >= tender.amount
                        })
                }),
        );
        holds
    }
}

impl SaleCreate {
    // The parts of a line go into the rows of their own tables, which carry the id of the line.
    fn read_line(
        &mut self,
        reader: &Reader,
        index: usize,
        line: &SaleLine,
        line_ids: &mut HashSet<Uuid>,
    ) -> Result<(), Refusal> {
        let at = |field: &str| format!("lines.{index}.{field}");
        let id = reader.uuid(&line.id, &at("id"))?;
        if !line_ids.insert(id) {
            return Err(reader.refuse(Some(&at("id"))));
        }
        let item_id = reader.uuid(&line.item_id, &at("itemId"))?;
        let item_name = stored(reader, &line.item_name, &at("itemName"))?;
        let barcode = stored_opt(reader, line.barcode.as_ref(), &at("barcode"))?;
        let recipe_version_id = uuid_opt(
            reader,
            line.recipe_version_id.as_ref(),
            &at("recipeVersionId"),
        )?;
        let list_unit_price = capped(reader, line.list_unit_price, &at("listUnitPrice"))?;
        within(reader, &line.modifiers, MODIFIERS_MAX, &at("modifiers"))?;
        let note = stored_opt(reader, line.note.as_ref(), &at("note"))?;
        let tax_rate_bp = line
            .tax_rate_percent
            .as_deref()
            .map(|rate| units(reader, rate, RATE, &at("taxRatePercent")))
            .transpose()?;
        let line_amount = capped(reader, line.line_amount, &at("lineAmount"))?;
        within(reader, &line.discounts, DISCOUNTS_MAX, &at("discounts"))?;
        let net_amount = capped(reader, line.net_amount, &at("netAmount"))?;
        let total_amount = capped(reader, line.total_amount, &at("totalAmount"))?;
        let mut deltas = Vec::new();
        for (ordinal, modifier) in line.modifiers.iter().enumerate() {
            let (row, changes) = read_modifier(reader, (index, id), ordinal, modifier)?;
            self.modifiers.push(row);
            deltas.extend(changes);
        }
        for (ordinal, discount) in line.discounts.iter().enumerate() {
            let (row, manual) = read_discount(reader, (index, id), ordinal, discount)?;
            self.manual_discount |= manual;
            self.discounts.push(row);
        }
        let is_pass_through = line.is_pass_through.unwrap_or(false);
        self.item_ids.push(item_id.to_string());
        // Money that is only handed on moves no stock and has no cost: its item is the one of the
        // fee line.
        if !is_pass_through {
            self.sold_lines.push(SoldLine {
                id,
                position: line.position,
                item_id,
                quantity: line.quantity,
                recipe_version_id,
                deltas,
            });
        }
        self.facts.push(LineFacts {
            id,
            position: line.position,
            quantity: line.quantity,
            is_taxed: tax_rate_bp.is_some(),
            net_amount,
            total_amount,
        });
        let row = json!({
            "id": id.to_string(),
            "position": line.position,
            "item_id": item_id.to_string(),
            "item_name": item_name,
            "barcode": barcode,
            "recipe_version_id": recipe_version_id.map(|id| id.to_string()),
            "quantity": line.quantity,
            "list_unit_price": list_unit_price,
            "note": note,
            "tax_rate_bp": tax_rate_bp,
            "line_amount": line_amount,
            "net_amount": net_amount,
            "total_amount": total_amount,
            "is_pass_through": is_pass_through,
        });
        self.lines.push((id, row));
        Ok(())
    }

    fn read_tax(&mut self, reader: &Reader, index: usize, tax: &SaleTax) -> Result<(), Refusal> {
        let at = |field: &str| format!("taxes.{index}.{field}");
        let rate_bp = units(reader, &tax.rate_percent, RATE, &at("ratePercent"))?;
        let base_amount = capped(reader, tax.base_amount, &at("baseAmount"))?;
        let amount = capped(reader, tax.amount, &at("amount"))?;
        self.taxes.push(json!({
            "ordinal": index,
            "tax_type": tax.tax_type,
            "rate_bp": rate_bp,
            "base_amount": base_amount,
            "amount": amount,
        }));
        Ok(())
    }

    fn read_tender(
        &mut self,
        reader: &Reader,
        index: usize,
        tender: &SaleTender,
        tender_ids: &mut HashSet<Uuid>,
    ) -> Result<(), Refusal> {
        let at = |field: &str| format!("tenders.{index}.{field}");
        let id = reader.uuid(&tender.id, &at("id"))?;
        if !tender_ids.insert(id) {
            return Err(reader.refuse(Some(&at("id"))));
        }
        let tender_id = reader.uuid(&tender.tender_id, &at("tenderId"))?;
        let name = stored(reader, &tender.name, &at("name"))?;
        let amount = capped(reader, tender.amount, &at("amount"))?;
        let tendered_amount = tender
            .tendered_amount
            .map(|given| capped(reader, given, &at("tenderedAmount")))
            .transpose()?;
        let reference_number = stored_opt(
            reader,
            tender.reference_number.as_ref(),
            &at("referenceNumber"),
        )?;
        // The kind the till wrote at the sale, never the kind the tender has now.
        if matches!(tender.kind, TenderKind::Cash) {
            self.cash += amount;
        }
        self.tender_ids.push(tender_id.to_string());
        self.tenders.push(json!({
            "id": id.to_string(),
            "position": index,
            "tender_id": tender_id.to_string(),
            "kind": tender.kind,
            "name": name,
            "amount": amount,
            "tendered_amount": tendered_amount,
            "reference_number": reference_number,
        }));
        Ok(())
    }
}

// The line of a modifier or a discount is named by its place, for the path of a refusal, and by
// its id, which with the place in its list is the key of the row.
type Line = (usize, Uuid);

fn read_modifier(
    reader: &Reader,
    (line, line_id): Line,
    ordinal: usize,
    modifier: &SaleLineModifier,
) -> Result<(Value, Vec<(Uuid, i64)>), Refusal> {
    let at = |field: &str| format!("lines.{line}.modifiers.{ordinal}.{field}");
    let modifier_id = reader.uuid(&modifier.modifier_id, &at("modifierId"))?;
    let modifier_group_id = reader.uuid(&modifier.modifier_group_id, &at("modifierGroupId"))?;
    let name = stored(reader, &modifier.name, &at("name"))?;
    let price_delta = capped(reader, modifier.price_delta, &at("priceDelta"))?;
    within(
        reader,
        &modifier.ingredient_deltas,
        DELTAS_MAX,
        &at("ingredientDeltas"),
    )?;
    let mut deltas = Vec::with_capacity(modifier.ingredient_deltas.len());
    for (position, delta) in modifier.ingredient_deltas.iter().enumerate() {
        let delta_at = |field: &str| at(&format!("ingredientDeltas.{position}.{field}"));
        let ingredient_id = reader.uuid(&delta.ingredient_id, &delta_at("ingredientId"))?;
        let thousandths = units(
            reader,
            &delta.quantity,
            decimal::QUANTITY,
            &delta_at("quantity"),
        )?;
        deltas.push((ingredient_id, thousandths));
    }
    let row = json!({
        "sale_line_id": line_id.to_string(),
        "ordinal": ordinal,
        "modifier_id": modifier_id.to_string(),
        "modifier_group_id": modifier_group_id.to_string(),
        "name": name,
        "price_delta": price_delta,
        "ingredient_deltas": quantity::lines_json(&deltas),
    });
    Ok((row, deltas))
}

// The row of a discount, and whether it was typed by the staff member and not picked.
fn read_discount(
    reader: &Reader,
    (line, line_id): Line,
    ordinal: usize,
    discount: &SaleLineDiscount,
) -> Result<(Value, bool), Refusal> {
    let at = |field: &str| format!("lines.{line}.discounts.{ordinal}.{field}");
    let application_id = reader.uuid(&discount.application_id, &at("applicationId"))?;
    let discount_id = uuid_opt(reader, discount.discount_id.as_ref(), &at("discountId"))?;
    let name = stored(reader, &discount.name, &at("name"))?;
    let percent_bp = discount
        .percent
        .as_deref()
        .map(|percent| units(reader, percent, PERCENT, &at("percent")))
        .transpose()?;
    let amount = capped(reader, discount.amount, &at("amount"))?;
    let reason = stored_opt(reader, discount.reason.as_ref(), &at("reason"))?;
    let beneficiary = uuid_opt(
        reader,
        discount.beneficiary_staff_id.as_ref(),
        &at("beneficiaryStaffId"),
    )?;
    let row = json!({
        "sale_line_id": line_id.to_string(),
        "ordinal": ordinal,
        "application_id": application_id.to_string(),
        "discount_id": discount_id.map(|id| id.to_string()),
        "name": name,
        "kind": discount.kind,
        "scope": discount.scope,
        "origin": discount.origin,
        "percent_bp": percent_bp,
        "amount": amount,
        "reason": reason,
        "beneficiary_staff_id": beneficiary.map(|id| id.to_string()),
    });
    Ok((row, matches!(discount.origin, DiscountOrigin::Manual)))
}

// Why a flag was raised, kept on the record and never in the result of the push
// (`docs/contract/sales-refunds.md`, "Error codes"). Not an `ApiError`: no request is refused with
// it. Declared in the order of the codes, so a set of them is written in that order.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum FlagReason {
    ShiftUnknown,
    ItemUnknown,
    TenderUnknown,
    StaffUnknown,
    ReceiptNumberReused,
    TotalsMismatch,
    StockOutOfRange,
}

impl FlagReason {
    fn code(self) -> &'static str {
        match self {
            Self::ShiftUnknown => "E-150010",
            Self::ItemUnknown => "E-400009",
            Self::TenderUnknown => "E-400010",
            Self::StaffUnknown => "E-400011",
            Self::ReceiptNumberReused => "E-400012",
            Self::TotalsMismatch => "E-400013",
            Self::StockOutOfRange => "E-400014",
        }
    }
}

// What the sale found odd. Both are sets, so a value is there once and in a fixed order.
#[derive(Default)]
struct Raised {
    flags: BTreeSet<SaleFlag>,
    reasons: BTreeSet<FlagReason>,
}

impl Raised {
    fn flag(&mut self, flag: SaleFlag) {
        self.flags.insert(flag);
    }

    fn flag_for(&mut self, flag: SaleFlag, reason: FlagReason) {
        self.flags.insert(flag);
        self.reasons.insert(reason);
    }

    fn flag_names(&self) -> Vec<String> {
        self.flags
            .iter()
            .map(|flag| flag.name().to_owned())
            .collect()
    }

    fn reason_codes(&self) -> Vec<String> {
        self.reasons
            .iter()
            .map(|reason| reason.code().to_owned())
            .collect()
    }
}

// One statement that inserts the rows of one part of the sale. The rows go in as one JSON text, so
// the number of parameters does not depend on the size of the sale, and a null is a JSON null.
async fn insert_rows(tx: &TenantTx, sql: &str, sale_id: Uuid, rows: &[Value]) -> Result<(), DbErr> {
    if rows.is_empty() {
        return Ok(());
    }
    let rows = serde_json::to_string(rows)
        .map_err(|error| DbErr::Custom(format!("the rows of a sale: {error}")))?;
    tx.execute_raw(statement(
        sql,
        [tx.tenant_id().into(), sale_id.into(), rows.into()],
    ))
    .await?;
    Ok(())
}

const INSERT_LINES: &str = "insert into sale_line
         (tenant_id, sale_id, id, position, item_id, item_name, barcode, recipe_version_id,
          quantity, list_unit_price, note, tax_rate_bp, line_amount, net_amount, total_amount,
          is_pass_through, cost_e4)
     select $1::uuid, $2::uuid, r.id, r.position, r.item_id, r.item_name, r.barcode,
            r.recipe_version_id, r.quantity, r.list_unit_price, r.note, r.tax_rate_bp,
            r.line_amount, r.net_amount, r.total_amount, r.is_pass_through, r.cost_e4
     from jsonb_to_recordset($3::text::jsonb)
          as r (id uuid, position integer, item_id uuid, item_name text, barcode text,
                recipe_version_id uuid, quantity integer, list_unit_price bigint, note text,
                tax_rate_bp smallint, line_amount bigint, net_amount bigint, total_amount bigint,
                is_pass_through boolean, cost_e4 bigint)";

const INSERT_MODIFIERS: &str = "insert into sale_line_modifier
         (tenant_id, sale_id, sale_line_id, ordinal, modifier_id, modifier_group_id, name,
          price_delta, ingredient_deltas)
     select $1::uuid, $2::uuid, r.sale_line_id, r.ordinal, r.modifier_id, r.modifier_group_id,
            r.name, r.price_delta, r.ingredient_deltas
     from jsonb_to_recordset($3::text::jsonb)
          as r (sale_line_id uuid, ordinal smallint, modifier_id uuid, modifier_group_id uuid,
                name text, price_delta bigint, ingredient_deltas jsonb)";

const INSERT_DISCOUNTS: &str = "insert into sale_line_discount
         (tenant_id, sale_id, sale_line_id, ordinal, application_id, discount_id, name, kind,
          scope, origin, percent_bp, amount, reason, beneficiary_staff_id)
     select $1::uuid, $2::uuid, r.sale_line_id, r.ordinal, r.application_id, r.discount_id,
            r.name, r.kind, r.scope, r.origin, r.percent_bp, r.amount, r.reason,
            r.beneficiary_staff_id
     from jsonb_to_recordset($3::text::jsonb)
          as r (sale_line_id uuid, ordinal smallint, application_id uuid, discount_id uuid,
                name text, kind text, scope text, origin text, percent_bp integer,
                amount bigint, reason text, beneficiary_staff_id uuid)";

const INSERT_TAXES: &str = "insert into sale_tax
         (tenant_id, sale_id, ordinal, tax_type, rate_bp, base_amount, amount)
     select $1::uuid, $2::uuid, r.ordinal, r.tax_type, r.rate_bp, r.base_amount, r.amount
     from jsonb_to_recordset($3::text::jsonb)
          as r (ordinal smallint, tax_type text, rate_bp smallint, base_amount bigint,
                amount bigint)";

const INSERT_TENDERS: &str = "insert into sale_tender
         (tenant_id, sale_id, id, position, tender_id, kind, name, amount, tendered_amount,
          reference_number)
     select $1::uuid, $2::uuid, r.id, r.position, r.tender_id, r.kind, r.name, r.amount,
            r.tendered_amount, r.reference_number
     from jsonb_to_recordset($3::text::jsonb)
          as r (id uuid, position smallint, tender_id uuid, kind text, name text,
                amount bigint, tendered_amount bigint, reference_number text)";

// The shift a sale or a refund names, as far as they need it.
pub(super) struct ShiftRow {
    pub(super) closed: bool,
    pub(super) opened_by: Uuid,
}

// What the sale names that the tenant may not hold, and whether the sale is held already.
struct Facts {
    same: Option<bool>,
    item_missing: bool,
    tender_missing: bool,
    receipt_reused: bool,
}

/// Applies a `sale.create`. A sale the server holds already with the same content from the same
/// till is left as it is, and one with other content or from another till is a clash. A sale of a
/// shift that is closed, or that the server does not know yet, is stored too, and the cash of its
/// cash payments counts in the shift (`docs/contract/sync.md`, "pushOperations", Rules). `movements`
/// is what the request has written so far, and a sale that would pass the budget of the request is
/// `Deferred`. What it stored by then stays for the caller to roll back with the savepoint.
pub(super) async fn apply(
    tx: &TenantTx,
    device_id: Uuid,
    outlet_id: Uuid,
    payload_hash: &[u8],
    sale: &SaleCreate,
    movements: &mut usize,
) -> Result<Effect, DbErr> {
    lock_shift(tx, sale.shift_id).await?;
    let shift = read_shift(tx, sale.shift_id).await?;
    let facts = read_facts(tx, device_id, payload_hash, sale).await?;
    if let Some(same) = facts.same {
        return Ok(applied_or_clash(same));
    }
    let (mut raised, staff_known) = raise(tx, device_id, sale, shift.as_ref(), &facts).await?;
    if let Some(effect) = insert_sale(tx, device_id, outlet_id, payload_hash, sale, &raised).await?
    {
        return Ok(effect);
    }
    // After the claim of the sale id, so two tills that race on one sale wait for each other at
    // the sale and never at a level. The cost of each line is in the plan, so the lines go in with
    // it, and the movements follow them, because a movement names its line.
    let stock = plan(tx, outlet_id, &sale.sold_lines).await?;
    if !movements_fit(*movements, stock.movement_count()) {
        return Ok(Effect::Deferred);
    }
    insert_parts(tx, sale, &stock).await?;
    stock
        .write(tx, outlet_id, sale.id, staff_known.then_some(sale.staff_id))
        .await?;
    if stock.too_big() {
        raised.flag_for(SaleFlag::TotalsMismatch, FlagReason::StockOutOfRange);
        save_flags(tx, sale.id, &raised).await?;
    }
    // The tax inside a price is stored on the sale only, so it is split by the rule that a refund
    // uses, and a sale and its refunds agree.
    let taxes = line_taxes(&sale.facts, sale.is_tax_inclusive, sale.tax_amount);
    // After the movement budget and the stock, so a sale that is deferred counts nowhere, and
    // inside the savepoint of the operation, so a sale that is refused later takes it back.
    rollup::add_sale(tx, outlet_id, sale.id, &sale.facts, taxes).await?;
    if let Some(shift) = &shift {
        add_cash(tx, sale, shift.closed).await?;
    }
    // The sale itself is immutable and holds every line, so the entry keeps what the owner looks
    // for and not a copy of the sale.
    audit::record(
        tx,
        actor(staff_known, sale.staff_id, device_id),
        "sale.create",
        "sale",
        sale.id,
        None,
        Some(json!({
            "shiftId": sale.shift_id.to_string(),
            "receiptNumber": sale.receipt_number,
            "totalAmount": sale.total_amount,
            "flags": raised.flag_names(),
        })),
    )
    .await?;
    *movements += stock.movement_count();
    Ok(Effect::Applied {
        flags: raised.flags.into_iter().map(Into::into).collect(),
        locked: None,
    })
}

pub(super) async fn read_shift(tx: &TenantTx, shift_id: Uuid) -> Result<Option<ShiftRow>, DbErr> {
    tx.query_one_raw(statement(
        "select status, device_id from shift
         where tenant_id = $1 and id = $2 for no key update",
        [tx.tenant_id().into(), shift_id.into()],
    ))
    .await?
    .map(|row| {
        Ok(ShiftRow {
            closed: row.try_get::<String>("", "status")? == ShiftStatus::Closed.name(),
            opened_by: row.try_get("", "device_id")?,
        })
    })
    .transpose()
}

// The receipt number of the sale itself is left out, so a repeat does not reuse its own number.
async fn read_facts(
    tx: &TenantTx,
    device_id: Uuid,
    payload_hash: &[u8],
    sale: &SaleCreate,
) -> Result<Facts, DbErr> {
    let row = tx
        .query_one_raw(statement(
            "select (select s.device_id = $3 and s.payload_hash = $4
                     from sale s where s.tenant_id = $1 and s.id = $2) as same,
                    exists (select 1 from unnest($5::text[]) as x (id)
                            where not exists (select 1 from item i
                                              where i.tenant_id = $1 and i.id = x.id::uuid))
                        as item_missing,
                    exists (select 1 from unnest($6::text[]) as x (id)
                            where not exists (select 1 from tender t
                                              where t.tenant_id = $1 and t.id = x.id::uuid))
                        as tender_missing,
                    exists (select 1 from sale s
                            where s.tenant_id = $1 and s.device_id = $3 and s.id <> $2
                              and s.receipt_number = $7) as receipt_reused",
            [
                tx.tenant_id().into(),
                sale.id.into(),
                device_id.into(),
                payload_hash.to_vec().into(),
                sale.item_ids.clone().into(),
                sale.tender_ids.clone().into(),
                sale.receipt_number.clone().into(),
            ],
        ))
        .await?
        .ok_or_else(|| DbErr::RecordNotFound("sale facts".to_owned()))?;
    Ok(Facts {
        same: row.try_get("", "same")?,
        item_missing: row.try_get("", "item_missing")?,
        tender_missing: row.try_get("", "tender_missing")?,
        receipt_reused: row.try_get("", "receipt_reused")?,
    })
}

// What the server finds odd about the sale, and whether the staff member is one it holds.
async fn raise(
    tx: &TenantTx,
    device_id: Uuid,
    sale: &SaleCreate,
    shift: Option<&ShiftRow>,
    facts: &Facts,
) -> Result<(Raised, bool), DbErr> {
    let mut raised = Raised::default();
    if shift.is_none_or(|shift| shift.opened_by != device_id) {
        raised.flag_for(SaleFlag::UnknownReference, FlagReason::ShiftUnknown);
    }
    if facts.item_missing {
        raised.flag_for(SaleFlag::UnknownReference, FlagReason::ItemUnknown);
    }
    if facts.tender_missing {
        raised.flag_for(SaleFlag::UnknownReference, FlagReason::TenderUnknown);
    }
    if facts.receipt_reused {
        raised.flag_for(
            SaleFlag::ReceiptNumberReused,
            FlagReason::ReceiptNumberReused,
        );
    }
    if !sale.totals_match {
        raised.flag_for(SaleFlag::TotalsMismatch, FlagReason::TotalsMismatch);
    }
    let staff = read_staff(tx, sale.staff_id, &sale.sold_at).await?;
    if !staff.known {
        raised.flag_for(SaleFlag::UnknownReference, FlagReason::StaffUnknown);
    } else if !staff.holds(Permission::SalesSell)
        || (sale.manual_discount && !staff.holds(Permission::SalesManualDiscount))
    {
        raised.flag(SaleFlag::StaffLackedPermission);
    }
    if staff.clock_out_of_range {
        raised.flag(SaleFlag::ClockOutOfRange);
    }
    Ok((raised, staff.known))
}

// None when the sale is in. Some effect when another batch stored this sale id between the check
// and the insert, which is a repeat or a clash like any other.
async fn insert_sale(
    tx: &TenantTx,
    device_id: Uuid,
    outlet_id: Uuid,
    payload_hash: &[u8],
    sale: &SaleCreate,
    raised: &Raised,
) -> Result<Option<Effect>, DbErr> {
    let tenant_id = tx.tenant_id();
    let inserted = tx
        .execute_raw(statement(
            "insert into sale
                 (tenant_id, id, outlet_id, device_id, shift_id, staff_id, sold_at, business_date,
                  order_number, receipt_number, order_note, is_tax_inclusive, items_amount,
                  discount_amount, tax_amount, total_amount, change_amount, flags, flag_reasons,
                  payload_hash)
             values ($1, $2, $3, $4, $5, $6, $7::timestamptz,
                     business_date($7::timestamptz, $3), $8, $9, $10, $11, $12, $13, $14, $15,
                     $16, $17::text[], $18::text[], $19)
             on conflict (tenant_id, id) do nothing",
            [
                tenant_id.into(),
                sale.id.into(),
                outlet_id.into(),
                device_id.into(),
                sale.shift_id.into(),
                sale.staff_id.into(),
                sale.sold_at.clone().into(),
                sale.order_number.clone().into(),
                sale.receipt_number.clone().into(),
                sale.order_note.clone().into(),
                sale.is_tax_inclusive.into(),
                sale.items_amount.into(),
                sale.discount_amount.into(),
                sale.tax_amount.into(),
                sale.total_amount.into(),
                sale.change_amount.into(),
                raised.flag_names().into(),
                raised.reason_codes().into(),
                payload_hash.to_vec().into(),
            ],
        ))
        .await?
        .rows_affected();
    if inserted > 0 {
        return Ok(None);
    }
    same_or_clash(
        tx.query_one_raw(statement(
            "select device_id = $3 and payload_hash = $4 as same
             from sale where tenant_id = $1 and id = $2",
            [
                tenant_id.into(),
                sale.id.into(),
                device_id.into(),
                payload_hash.to_vec().into(),
            ],
        ))
        .await?,
    )
    .map(Some)
}

// A sale whose stock the ledger cannot hold was flagged after it was stored, which is the only
// change a sale gets. The flags are written as the whole set, in the order they are stored in.
async fn save_flags(tx: &TenantTx, sale_id: Uuid, raised: &Raised) -> Result<(), DbErr> {
    tx.execute_raw(statement(
        "update sale set flags = $3::text[], flag_reasons = $4::text[]
         where tenant_id = $1 and id = $2",
        [
            tx.tenant_id().into(),
            sale_id.into(),
            raised.flag_names().into(),
            raised.reason_codes().into(),
        ],
    ))
    .await?;
    Ok(())
}

async fn insert_parts(tx: &TenantTx, sale: &SaleCreate, stock: &Plan) -> Result<(), DbErr> {
    let lines: Vec<Value> = sale
        .lines
        .iter()
        .map(|(id, row)| {
            let mut row = row.clone();
            row["cost_e4"] = json!(stock.line_cost(*id));
            row
        })
        .collect();
    for (sql, rows) in [
        (INSERT_LINES, &lines),
        (INSERT_MODIFIERS, &sale.modifiers),
        (INSERT_DISCOUNTS, &sale.discounts),
        (INSERT_TAXES, &sale.taxes),
        (INSERT_TENDERS, &sale.tenders),
    ] {
        insert_rows(tx, sql, sale.id, rows).await?;
    }
    Ok(())
}

// The cash counts in the shift the sale names, also when the shift is closed or another till
// opened it, as a cash movement does. A closed shift is flagged, and the sale is not.
async fn add_cash(tx: &TenantTx, sale: &SaleCreate, closed: bool) -> Result<(), DbErr> {
    if sale.cash == 0 && !closed {
        return Ok(());
    }
    tx.execute_raw(statement(
        "update shift
         set cash_sales = cash_sales + $3,
             flags = case when $4
                          then array(select distinct f
                                     from unnest(flags || array['ops_after_close']) as f
                                     order by f)
                          else flags end
         where tenant_id = $1 and id = $2",
        [
            tx.tenant_id().into(),
            sale.shift_id.into(),
            sale.cash.into(),
            closed.into(),
        ],
    ))
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use utoipa::PartialSchema;

    use super::*;
    use crate::api::shifts::MAX_AMOUNT;

    // A cash sale of two large coffees: 2 x (20000 + 2000), a discount of 4000, a PBJT of 10
    // percent added on top, paid with 50000 in cash.
    fn sale() -> Value {
        json!({
            "id": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b9a01",
            "shiftId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8e10",
            "staffId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8c20",
            "soldAt": "2026-12-20T10:15:00.000Z",
            "orderNumber": "A-017",
            "receiptNumber": "A01-000412",
            "orderNote": null,
            "lines": [{
                "id": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b9b01",
                "position": 1,
                "itemId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8f01",
                "itemName": "Es kopi susu",
                "barcode": null,
                "recipeVersionId": null,
                "quantity": 2,
                "listUnitPrice": 20_000,
                "modifiers": [{
                    "modifierId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8f31",
                    "modifierGroupId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8f41",
                    "name": "Large",
                    "priceDelta": 2_000,
                    "ingredientDeltas": [{
                        "ingredientId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8f11",
                        "quantity": "-1.5",
                    }],
                }],
                "note": null,
                "taxRatePercent": "10",
                "lineAmount": 44_000,
                "discounts": [{
                    "applicationId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b9c01",
                    "discountId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d01",
                    "name": "Member",
                    "kind": "amount",
                    "scope": "line",
                    "origin": "preset",
                    "percent": null,
                    "amount": 4_000,
                    "reason": null,
                    "beneficiaryStaffId": null,
                }],
                "netAmount": 40_000,
                "totalAmount": 44_000,
            }],
            "isTaxInclusive": false,
            "taxes": [{
                "taxType": "pbjt",
                "ratePercent": "10",
                "baseAmount": 40_000,
                "amount": 4_000,
            }],
            "itemsAmount": 44_000,
            "discountAmount": 4_000,
            "taxAmount": 4_000,
            "totalAmount": 44_000,
            "tenders": [{
                "id": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b9d01",
                "tenderId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8e01",
                "kind": "cash",
                "name": "Cash",
                "amount": 44_000,
                "tenderedAmount": 50_000,
                "referenceNumber": null,
            }],
            "changeAmount": 6_000,
        })
    }

    // The same coffees with the tax inside the price: 40000 is 36364 and 3636.
    fn inclusive() -> Value {
        changed(
            sale(),
            &[
                ("/isTaxInclusive", json!(true)),
                ("/taxes/0/baseAmount", json!(36_364)),
                ("/taxes/0/amount", json!(3_636)),
                ("/taxAmount", json!(3_636)),
                ("/totalAmount", json!(40_000)),
                ("/lines/0/totalAmount", json!(40_000)),
                ("/tenders/0/amount", json!(40_000)),
                ("/changeAmount", json!(10_000)),
            ],
        )
    }

    // An order discount of 1500 split over two lines, of which the second is untaxed.
    fn split() -> Value {
        let mut payload = sale();
        let first = changed(
            payload["lines"][0].clone(),
            &[
                ("/quantity", json!(1)),
                ("/listUnitPrice", json!(10_000)),
                ("/modifiers", json!([])),
                ("/lineAmount", json!(10_000)),
                ("/discounts/0/scope", json!("order")),
                ("/discounts/0/amount", json!(1_000)),
                ("/netAmount", json!(9_000)),
                ("/totalAmount", json!(9_900)),
            ],
        );
        let second = changed(
            first.clone(),
            &[
                ("/id", json!("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b9b02")),
                ("/position", json!(2)),
                ("/listUnitPrice", json!(5_000)),
                ("/taxRatePercent", json!(null)),
                ("/lineAmount", json!(5_000)),
                ("/discounts/0/amount", json!(500)),
                ("/netAmount", json!(4_500)),
                ("/totalAmount", json!(4_500)),
            ],
        );
        payload["lines"] = json!([first, second]);
        for (pointer, value) in [
            ("/itemsAmount", json!(15_000)),
            ("/discountAmount", json!(1_500)),
            ("/taxAmount", json!(900)),
            ("/totalAmount", json!(14_400)),
            ("/taxes/0/baseAmount", json!(9_000)),
            ("/taxes/0/amount", json!(900)),
            ("/tenders/0/amount", json!(14_400)),
            ("/tenders/0/tenderedAmount", json!(15_000)),
            ("/changeAmount", json!(600)),
        ] {
            *payload.pointer_mut(pointer).unwrap() = value;
        }
        payload
    }

    // An order discount of 1001 over 1500, 1500 and a free item: the shares are 501, 500 and 0, and
    // the leftover rupiah goes to the first of the two equal fractions.
    fn free_item() -> Value {
        let line = |n: u32, price: i64, share: i64| {
            changed(
                sale()["lines"][0].clone(),
                &[
                    (
                        "/id",
                        json!(format!("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b9b{n:02}")),
                    ),
                    ("/position", json!(n)),
                    ("/quantity", json!(1)),
                    ("/listUnitPrice", json!(price)),
                    ("/modifiers", json!([])),
                    ("/taxRatePercent", json!(null)),
                    ("/lineAmount", json!(price)),
                    ("/discounts/0/scope", json!("order")),
                    ("/discounts/0/amount", json!(share)),
                    ("/netAmount", json!(price - share)),
                    ("/totalAmount", json!(price - share)),
                ],
            )
        };
        let mut payload = sale();
        payload["lines"] = json!([line(1, 1500, 501), line(2, 1500, 500), line(3, 0, 0)]);
        changed(
            payload,
            &[
                ("/taxes", json!([])),
                ("/itemsAmount", json!(3000)),
                ("/discountAmount", json!(1001)),
                ("/taxAmount", json!(0)),
                ("/totalAmount", json!(1999)),
                ("/tenders/0/amount", json!(1999)),
                ("/tenders/0/tenderedAmount", json!(2000)),
                ("/changeAmount", json!(1)),
            ],
        )
    }

    // A top-up of 100000 with a fee of 2500, paid with 105000 in cash.
    fn service() -> Value {
        let line = |n: u32, amount: i64| {
            let mut line = changed(
                sale()["lines"][0].clone(),
                &[
                    (
                        "/id",
                        json!(format!("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b9b{n:02}")),
                    ),
                    ("/position", json!(n)),
                    ("/quantity", json!(1)),
                    ("/listUnitPrice", json!(amount)),
                    ("/modifiers", json!([])),
                    ("/taxRatePercent", json!(null)),
                    ("/lineAmount", json!(amount)),
                    ("/discounts", json!([])),
                    ("/netAmount", json!(amount)),
                    ("/totalAmount", json!(amount)),
                ],
            );
            line["isPassThrough"] = json!(n == 1);
            line
        };
        let mut payload = sale();
        payload["lines"] = json!([line(1, 100_000), line(2, 2_500)]);
        changed(
            payload,
            &[
                ("/taxes", json!([])),
                ("/itemsAmount", json!(102_500)),
                ("/discountAmount", json!(0)),
                ("/taxAmount", json!(0)),
                ("/totalAmount", json!(102_500)),
                ("/tenders/0/amount", json!(102_500)),
                ("/tenders/0/tenderedAmount", json!(105_000)),
                ("/changeAmount", json!(2_500)),
            ],
        )
    }

    // A bill discounted to zero: no tender, no tax.
    fn free() -> Value {
        changed(
            sale(),
            &[
                ("/lines/0/quantity", json!(1)),
                ("/lines/0/modifiers", json!([])),
                ("/lines/0/lineAmount", json!(20_000)),
                ("/lines/0/discounts/0/amount", json!(20_000)),
                ("/lines/0/netAmount", json!(0)),
                ("/lines/0/totalAmount", json!(0)),
                ("/lines/0/taxRatePercent", json!(null)),
                ("/taxes", json!([])),
                ("/itemsAmount", json!(20_000)),
                ("/discountAmount", json!(20_000)),
                ("/taxAmount", json!(0)),
                ("/totalAmount", json!(0)),
                ("/tenders", json!([])),
                ("/changeAmount", json!(0)),
            ],
        )
    }

    fn changed(mut payload: Value, changes: &[(&str, Value)]) -> Value {
        for (pointer, value) in changes {
            *payload
                .pointer_mut(pointer)
                .unwrap_or_else(|| panic!("{pointer}")) = value.clone();
        }
        payload
    }

    fn refused(payload: &Value) -> String {
        SaleCreatePayload::parse(payload)
            .map(|_| ())
            .expect_err("the payload is refused")
            .field
    }

    fn read(payload: &Value) -> SaleCreate {
        SaleCreatePayload::parse(payload)
            .map_err(|refusal| refusal.field)
            .unwrap()
    }

    fn adds_up(payload: &Value) -> bool {
        read(payload).totals_match
    }

    #[test]
    fn a_unit_price_below_0_counts_as_0() {
        // An option that takes 5000 off a drink of 4000.
        let free = changed(
            sale(),
            &[
                ("/lines/0/listUnitPrice", json!(4_000)),
                ("/lines/0/modifiers/0/priceDelta", json!(-5_000)),
                ("/lines/0/lineAmount", json!(0)),
                ("/lines/0/discounts", json!([])),
                ("/lines/0/netAmount", json!(0)),
                ("/lines/0/totalAmount", json!(0)),
                ("/taxes", json!([])),
                ("/itemsAmount", json!(0)),
                ("/discountAmount", json!(0)),
                ("/taxAmount", json!(0)),
                ("/totalAmount", json!(0)),
                ("/tenders", json!([])),
                ("/changeAmount", json!(0)),
            ],
        );
        assert!(adds_up(&free));
        let below = changed(free, &[("/lines/0/lineAmount", json!(-1_000))]);
        assert!(!adds_up(&below));
    }

    #[test]
    fn a_sale_that_follows_the_schema_passes_and_an_unknown_field_is_ignored() {
        let parsed = read(&changed(sale(), &[]));
        assert!(parsed.totals_match);
        assert_eq!(parsed.cash, 44_000);
        assert!(!parsed.manual_discount);
        assert_eq!(parsed.item_ids, ["0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8f01"]);
        // Stock reads the quantity and the changes of the options as thousandths.
        let [sold] = parsed.sold_lines.as_slice() else {
            panic!("one line")
        };
        assert_eq!(sold.quantity, 2);
        assert_eq!(
            sold.deltas,
            [(
                Uuid::parse_str("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8f11").unwrap(),
                -1500
            )]
        );
        assert_eq!(parsed.tender_ids, ["0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8e01"]);
        // The deltas are written as the API writes a quantity, and the line carries the rate in
        // hundredths.
        assert_eq!(
            parsed.modifiers[0]["ingredient_deltas"],
            json!([{"ingredientId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8f11", "quantity": "-1.5"}])
        );
        assert_eq!(parsed.lines[0].1["tax_rate_bp"], 1000);
        assert_eq!(parsed.taxes[0]["rate_bp"], 1000);
        let mut extra = sale();
        extra["extra"] = json!("x");
        assert!(SaleCreatePayload::parse(&extra).is_ok());
        let manual = changed(sale(), &[("/lines/0/discounts/0/origin", json!("manual"))]);
        assert!(read(&manual).manual_discount);
        // The kind of the payment is the kind the till wrote.
        let card = changed(sale(), &[("/tenders/0/kind", json!("edc_qris"))]);
        assert_eq!(read(&card).cash, 0);
    }

    #[test]
    fn the_mark_is_false_when_it_is_null_or_absent() {
        // Stock reads a line only when it is not marked.
        let marked = |payload: &Value| -> Vec<bool> {
            let parsed = read(payload);
            assert!(parsed.totals_match);
            parsed
                .lines
                .iter()
                .map(|(id, row)| {
                    let is_sold = parsed.sold_lines.iter().any(|sold| sold.id == *id);
                    assert_eq!(row["is_pass_through"], !is_sold);
                    !is_sold
                })
                .collect()
        };
        assert_eq!(marked(&sale()), [false]);
        assert_eq!(marked(&service()), [true, false]);
        let null = changed(service(), &[("/lines/0/isPassThrough", json!(null))]);
        assert_eq!(marked(&null), [false, false]);
        let text = changed(service(), &[("/lines/0/isPassThrough", json!("yes"))]);
        assert_eq!(refused(&text), "saleCreate");
    }

    #[test]
    fn a_value_that_is_stored_and_flagged_passes_the_read() {
        for (pointer, value) in [
            ("/itemsAmount", json!(-MAX_AMOUNT)),
            ("/totalAmount", json!(MAX_AMOUNT)),
            ("/changeAmount", json!(-1)),
            ("/tenders/0/amount", json!(0)),
            ("/tenders/0/tenderedAmount", json!(1)),
            ("/tenders/0/referenceNumber", json!("")),
            ("/lines/0/quantity", json!(0)),
            ("/lines/0/quantity", json!(-3)),
            ("/lines/0/position", json!(0)),
            ("/lines/0/listUnitPrice", json!(-1)),
            ("/lines/0/itemName", json!("")),
            ("/lines/0/itemName", json!("tab\there")),
            ("/lines/0/itemName", json!("é".repeat(TEXT_STORE_MAX))),
            ("/lines/0/discounts/0/amount", json!(-5)),
            ("/lines/0/discounts/0/percent", json!("999.99")),
            ("/lines/0/discounts/0/kind", json!("percent")),
            (
                "/lines/0/discounts/0/discountId",
                json!("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b9fff"),
            ),
            ("/lines/0/modifiers/0/priceDelta", json!(-2_000)),
            ("/orderNumber", json!("")),
            ("/receiptNumber", json!("  ")),
            ("/receiptNumber", json!("😀".repeat(RECEIPT_NUMBER_MAX))),
            ("/orderNote", json!("x".repeat(TEXT_STORE_MAX))),
            ("/taxes/0/amount", json!(-1)),
        ] {
            assert!(
                SaleCreatePayload::parse(&changed(sale(), &[(pointer, value.clone())])).is_ok(),
                "{pointer} {value}"
            );
        }
        // An absent nullable field is a null, and a line of an unknown item reads as well.
        let mut bare = sale();
        bare.as_object_mut().unwrap().remove("orderNote");
        bare["lines"][0].as_object_mut().unwrap().remove("barcode");
        assert!(SaleCreatePayload::parse(&bare).is_ok());
        // Two payments or two discounts that look the same are rows with their own place.
        let mut twice = sale();
        let discount = twice["lines"][0]["discounts"][0].clone();
        twice["lines"][0]["discounts"] = json!([discount.clone(), discount]);
        let parsed = read(&twice);
        assert_eq!(parsed.discounts.len(), 2);
        assert_eq!(parsed.discounts[1]["ordinal"], 1);
    }

    #[test]
    fn the_refusal_names_the_first_field_that_breaks_a_rule() {
        let big = json!(MAX_AMOUNT + 1);
        let long = json!("x".repeat(TEXT_STORE_MAX + 1));
        let nul = json!("a\u{0}b");
        let discount = "/lines/0/discounts/0";
        let modifier = "/lines/0/modifiers/0";
        for (pointer, value, field) in [
            ("/id", json!("nope"), "saleCreate.id"),
            (
                "/shiftId",
                json!("0196A3F0-7B3C-7D2E-9C1A-5E4F6A7B8E10"),
                "saleCreate.shiftId",
            ),
            ("/staffId", json!("nope"), "saleCreate.staffId"),
            ("/soldAt", json!("now"), "saleCreate.soldAt"),
            (
                "/soldAt",
                json!("2026-12-20T10:15:00+07:00"),
                "saleCreate.soldAt",
            ),
            ("/orderNumber", nul.clone(), "saleCreate.orderNumber"),
            ("/receiptNumber", long.clone(), "saleCreate.receiptNumber"),
            (
                "/receiptNumber",
                json!("x".repeat(RECEIPT_NUMBER_MAX + 1)),
                "saleCreate.receiptNumber",
            ),
            ("/orderNote", nul.clone(), "saleCreate.orderNote"),
            ("/itemsAmount", big.clone(), "saleCreate.itemsAmount"),
            ("/discountAmount", big.clone(), "saleCreate.discountAmount"),
            ("/taxAmount", big.clone(), "saleCreate.taxAmount"),
            ("/totalAmount", big.clone(), "saleCreate.totalAmount"),
            (
                "/changeAmount",
                json!(-MAX_AMOUNT - 1),
                "saleCreate.changeAmount",
            ),
            ("/lines/0/id", json!("nope"), "saleCreate.lines.0.id"),
            (
                "/lines/0/itemId",
                json!("nope"),
                "saleCreate.lines.0.itemId",
            ),
            (
                "/lines/0/itemName",
                nul.clone(),
                "saleCreate.lines.0.itemName",
            ),
            (
                "/lines/0/barcode",
                long.clone(),
                "saleCreate.lines.0.barcode",
            ),
            (
                "/lines/0/recipeVersionId",
                json!("nope"),
                "saleCreate.lines.0.recipeVersionId",
            ),
            (
                "/lines/0/listUnitPrice",
                big.clone(),
                "saleCreate.lines.0.listUnitPrice",
            ),
            ("/lines/0/note", nul.clone(), "saleCreate.lines.0.note"),
            (
                "/lines/0/taxRatePercent",
                json!("100"),
                "saleCreate.lines.0.taxRatePercent",
            ),
            (
                "/lines/0/taxRatePercent",
                json!("1.234"),
                "saleCreate.lines.0.taxRatePercent",
            ),
            (
                "/lines/0/taxRatePercent",
                json!("-1"),
                "saleCreate.lines.0.taxRatePercent",
            ),
            (
                "/lines/0/lineAmount",
                big.clone(),
                "saleCreate.lines.0.lineAmount",
            ),
            (
                "/lines/0/netAmount",
                big.clone(),
                "saleCreate.lines.0.netAmount",
            ),
            (
                "/lines/0/totalAmount",
                big.clone(),
                "saleCreate.lines.0.totalAmount",
            ),
            (
                &format!("{modifier}/modifierId"),
                json!("nope"),
                "saleCreate.lines.0.modifiers.0.modifierId",
            ),
            (
                &format!("{modifier}/modifierGroupId"),
                json!("nope"),
                "saleCreate.lines.0.modifiers.0.modifierGroupId",
            ),
            (
                &format!("{modifier}/name"),
                nul.clone(),
                "saleCreate.lines.0.modifiers.0.name",
            ),
            (
                &format!("{modifier}/priceDelta"),
                big.clone(),
                "saleCreate.lines.0.modifiers.0.priceDelta",
            ),
            (
                &format!("{modifier}/ingredientDeltas/0/ingredientId"),
                json!("nope"),
                "saleCreate.lines.0.modifiers.0.ingredientDeltas.0.ingredientId",
            ),
            (
                &format!("{modifier}/ingredientDeltas/0/quantity"),
                json!("1e1"),
                "saleCreate.lines.0.modifiers.0.ingredientDeltas.0.quantity",
            ),
            (
                &format!("{modifier}/ingredientDeltas/0/quantity"),
                json!("1.2345"),
                "saleCreate.lines.0.modifiers.0.ingredientDeltas.0.quantity",
            ),
            (
                &format!("{discount}/applicationId"),
                json!("nope"),
                "saleCreate.lines.0.discounts.0.applicationId",
            ),
            (
                &format!("{discount}/discountId"),
                json!("nope"),
                "saleCreate.lines.0.discounts.0.discountId",
            ),
            (
                &format!("{discount}/name"),
                nul.clone(),
                "saleCreate.lines.0.discounts.0.name",
            ),
            (
                &format!("{discount}/percent"),
                json!("1000"),
                "saleCreate.lines.0.discounts.0.percent",
            ),
            (
                &format!("{discount}/percent"),
                json!("5.123"),
                "saleCreate.lines.0.discounts.0.percent",
            ),
            (
                &format!("{discount}/amount"),
                big.clone(),
                "saleCreate.lines.0.discounts.0.amount",
            ),
            (
                &format!("{discount}/reason"),
                nul.clone(),
                "saleCreate.lines.0.discounts.0.reason",
            ),
            (
                &format!("{discount}/beneficiaryStaffId"),
                json!("nope"),
                "saleCreate.lines.0.discounts.0.beneficiaryStaffId",
            ),
            (
                "/taxes/0/ratePercent",
                json!("100"),
                "saleCreate.taxes.0.ratePercent",
            ),
            (
                "/taxes/0/baseAmount",
                big.clone(),
                "saleCreate.taxes.0.baseAmount",
            ),
            ("/taxes/0/amount", big.clone(), "saleCreate.taxes.0.amount"),
            ("/tenders/0/id", json!("nope"), "saleCreate.tenders.0.id"),
            (
                "/tenders/0/tenderId",
                json!("nope"),
                "saleCreate.tenders.0.tenderId",
            ),
            ("/tenders/0/name", nul.clone(), "saleCreate.tenders.0.name"),
            (
                "/tenders/0/amount",
                big.clone(),
                "saleCreate.tenders.0.amount",
            ),
            (
                "/tenders/0/tenderedAmount",
                big.clone(),
                "saleCreate.tenders.0.tenderedAmount",
            ),
            (
                "/tenders/0/referenceNumber",
                long.clone(),
                "saleCreate.tenders.0.referenceNumber",
            ),
            // A payload that is no object of the type, or has a field of the wrong type, is
            // refused as a whole.
            ("/lines/0/quantity", json!(1.5), "saleCreate"),
            (
                "/lines/0/quantity",
                json!(i64::from(i32::MAX) + 1),
                "saleCreate",
            ),
            ("/lines/0/quantity", json!("2"), "saleCreate"),
            ("/lines/0/position", json!(u64::MAX), "saleCreate"),
            ("/itemsAmount", json!(1.5), "saleCreate"),
            ("/isTaxInclusive", json!("false"), "saleCreate"),
            ("/tenders/0/kind", json!("crypto"), "saleCreate"),
            (&format!("{discount}/kind"), json!("fixed"), "saleCreate"),
            (&format!("{discount}/kind"), json!("buy_get"), "saleCreate"),
            (&format!("{discount}/scope"), json!("bill"), "saleCreate"),
            (&format!("{discount}/origin"), json!("auto"), "saleCreate"),
            ("/taxes/0/taxType", json!("ppn"), "saleCreate"),
            ("/lines", json!("none"), "saleCreate"),
        ] {
            assert_eq!(
                refused(&changed(sale(), &[(pointer, value.clone())])),
                field,
                "{pointer} {value}"
            );
        }
        for whole in [json!({}), json!("text"), json!([1, 2]), json!(null)] {
            assert_eq!(refused(&whole), "saleCreate");
        }
        for missing in ["id", "lines", "tenders", "isTaxInclusive", "changeAmount"] {
            let mut payload = sale();
            payload.as_object_mut().unwrap().remove(missing);
            assert_eq!(refused(&payload), "saleCreate", "{missing}");
        }
    }

    #[test]
    fn an_array_past_its_cap_is_refused_under_its_own_name() {
        let line = sale()["lines"][0].clone();
        let many = |part: &str, count: usize| -> Value {
            let mut payload = sale();
            let item = |pointer: &str| payload.pointer(pointer).unwrap().clone();
            let (target, element) = match part {
                "lines" => ("/lines", line.clone()),
                "taxes" => ("/taxes", item("/taxes/0")),
                "tenders" => ("/tenders", item("/tenders/0")),
                "modifiers" => ("/lines/0/modifiers", item("/lines/0/modifiers/0")),
                "discounts" => ("/lines/0/discounts", item("/lines/0/discounts/0")),
                _ => (
                    "/lines/0/modifiers/0/ingredientDeltas",
                    item("/lines/0/modifiers/0/ingredientDeltas/0"),
                ),
            };
            *payload.pointer_mut(target).unwrap() = json!(vec![element; count]);
            payload
        };
        // Repeated ids are another refusal, so each element of the arrays under test is made
        // different where it is a key.
        for (part, max, field) in [
            ("taxes", TAXES_MAX, "saleCreate.taxes"),
            ("modifiers", MODIFIERS_MAX, "saleCreate.lines.0.modifiers"),
            ("discounts", DISCOUNTS_MAX, "saleCreate.lines.0.discounts"),
            (
                "deltas",
                DELTAS_MAX,
                "saleCreate.lines.0.modifiers.0.ingredientDeltas",
            ),
        ] {
            assert!(
                SaleCreatePayload::parse(&many(part, max)).is_ok(),
                "{part} at the cap"
            );
            assert_eq!(refused(&many(part, max + 1)), field, "{part}");
        }
        assert_eq!(
            refused(&changed(sale(), &[("/lines", json!([]))])),
            "saleCreate.lines"
        );
        assert_eq!(refused(&many("lines", LINES_MAX + 1)), "saleCreate.lines");
        assert_eq!(
            refused(&many("tenders", TENDERS_MAX + 1)),
            "saleCreate.tenders"
        );
        // The elements of lines and tenders carry ids, and a repeated id is its own refusal.
        assert_eq!(refused(&many("lines", 2)), "saleCreate.lines.1.id");
        assert_eq!(refused(&many("tenders", 2)), "saleCreate.tenders.1.id");
    }

    #[test]
    fn the_documented_example_of_a_sale_adds_up() {
        let schema = serde_json::to_value(SaleCreatePayload::schema()).unwrap();
        let mut payload = sale();
        for name in [
            "lines",
            "isTaxInclusive",
            "taxes",
            "itemsAmount",
            "discountAmount",
            "taxAmount",
            "totalAmount",
            "tenders",
            "changeAmount",
        ] {
            payload[name] = schema["properties"][name]["examples"][0].clone();
        }
        assert!(adds_up(&payload));
    }

    #[test]
    fn the_sums_of_a_clean_bill_add_up_in_every_mode() {
        for (name, payload) in [
            ("exclusive", sale()),
            ("inclusive", inclusive()),
            ("split order discount and an untaxed line", split()),
            ("discounted to zero", free()),
            ("a free item under an order discount", free_item()),
            ("a service", service()),
        ] {
            assert!(adds_up(&payload), "{name}");
        }
        // Several taxes overlap, so their bases are not checked.
        let mut two = sale();
        let tax = two["taxes"][0].clone();
        two["taxes"] = json!([tax.clone(), changed(tax, &[("/baseAmount", json!(1))])]);
        two["taxes"][1]["amount"] = json!(0);
        assert!(adds_up(&two));
    }

    #[test]
    fn a_bill_whose_sums_break_an_identity_does_not_add_up() {
        let mut cases = vec![
            (
                "quantity below 1",
                sale(),
                vec![("/lines/0/quantity", json!(0))],
            ),
            (
                "negative price",
                sale(),
                vec![("/lines/0/listUnitPrice", json!(-1))],
            ),
            (
                "line amount",
                sale(),
                vec![("/lines/0/lineAmount", json!(43_999))],
            ),
            (
                "net amount",
                sale(),
                vec![("/lines/0/netAmount", json!(39_999))],
            ),
            (
                "line total under the net of a taxed line",
                sale(),
                vec![("/lines/0/totalAmount", json!(39_000))],
            ),
            (
                "negative discount",
                sale(),
                vec![("/lines/0/discounts/0/amount", json!(-4_000))],
            ),
            (
                "untaxed line charged more than its net",
                sale(),
                vec![("/lines/0/taxRatePercent", json!(null))],
            ),
            (
                "inclusive line charged more than its net",
                inclusive(),
                vec![("/lines/0/totalAmount", json!(44_000))],
            ),
            ("items", sale(), vec![("/itemsAmount", json!(1))]),
            ("discounts", sale(), vec![("/discountAmount", json!(1))]),
            ("tax", sale(), vec![("/taxAmount", json!(1))]),
            ("total", sale(), vec![("/totalAmount", json!(1))]),
            (
                "total that is not the sum of the lines",
                sale(),
                vec![
                    ("/totalAmount", json!(44_001)),
                    ("/tenders/0/amount", json!(44_001)),
                ],
            ),
            (
                "negative change",
                sale(),
                vec![("/changeAmount", json!(-1))],
            ),
            ("change", sale(), vec![("/changeAmount", json!(5_000))]),
            ("tax base", sale(), vec![("/taxes/0/baseAmount", json!(1))]),
            (
                "inclusive tax base",
                inclusive(),
                vec![("/taxes/0/baseAmount", json!(40_000))],
            ),
            (
                "payment amount",
                sale(),
                vec![("/tenders/0/amount", json!(43_999))],
            ),
            (
                "payment of 0",
                sale(),
                vec![
                    ("/tenders/0/amount", json!(0)),
                    ("/tenders/0/tenderedAmount", json!(0)),
                    ("/totalAmount", json!(0)),
                ],
            ),
            (
                "cash handed over below the payment",
                sale(),
                vec![("/tenders/0/tenderedAmount", json!(43_000))],
            ),
            (
                "cash handed over for a card",
                sale(),
                vec![("/tenders/0/kind", json!("edc_card"))],
            ),
            (
                "no payment for a bill with a total",
                sale(),
                vec![("/tenders", json!([]))],
            ),
            (
                "a tax rate on money that is only handed on",
                service(),
                vec![("/lines/0/taxRatePercent", json!("10"))],
            ),
            (
                "a discount on money that is only handed on",
                service(),
                vec![
                    (
                        "/lines/0/discounts",
                        json!([changed(
                            sale()["lines"][0]["discounts"][0].clone(),
                            &[("/amount", json!(1_000))],
                        )]),
                    ),
                    ("/lines/0/netAmount", json!(99_000)),
                    ("/lines/0/totalAmount", json!(99_000)),
                    ("/discountAmount", json!(1_000)),
                    ("/totalAmount", json!(101_500)),
                    ("/tenders/0/amount", json!(101_500)),
                    ("/changeAmount", json!(3_500)),
                ],
            ),
        ];
        cases.push((
            "a payment for a bill of 0",
            free(),
            vec![(
                "/tenders",
                json!([{
                    "id": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b9d01",
                    "tenderId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8e01",
                    "kind": "cash",
                    "name": "Cash",
                    "amount": 1,
                    "tenderedAmount": null,
                    "referenceNumber": null,
                }]),
            )],
        ));
        for (name, base, changes) in cases {
            assert!(adds_up(&base), "{name}: the base is clean");
            assert!(!adds_up(&changed(base, &changes)), "{name}");
        }
    }

    #[test]
    fn an_amount_at_the_cap_adds_up_without_overflow() {
        let payload = changed(
            sale(),
            &[
                ("/lines/0/listUnitPrice", json!(MAX_AMOUNT)),
                ("/lines/0/quantity", json!(i32::MAX)),
                ("/lines/0/modifiers/0/priceDelta", json!(MAX_AMOUNT)),
            ],
        );
        assert!(!adds_up(&payload));
    }

    #[test]
    fn the_schema_states_the_limits_of_the_read() {
        let schema = serde_json::to_value(SaleCreatePayload::schema()).unwrap();
        let property = |name: &str, key: &str| schema["properties"][name][key].clone();
        assert_eq!(property("lines", "minItems"), 1);
        assert_eq!(property("lines", "maxItems"), LINES_MAX);
        assert_eq!(property("taxes", "maxItems"), TAXES_MAX);
        assert_eq!(property("tenders", "maxItems"), TENDERS_MAX);
        assert_eq!(property("orderNumber", "maxLength"), TEXT_STORE_MAX);
        assert_eq!(property("receiptNumber", "maxLength"), RECEIPT_NUMBER_MAX);
        for name in [
            "itemsAmount",
            "discountAmount",
            "taxAmount",
            "totalAmount",
            "changeAmount",
        ] {
            assert_eq!(property(name, "minimum"), -MAX_AMOUNT, "{name}");
            assert_eq!(property(name, "maximum"), MAX_AMOUNT, "{name}");
        }
        let line = serde_json::to_value(SaleLine::schema()).unwrap();
        assert_eq!(line["properties"]["modifiers"]["maxItems"], MODIFIERS_MAX);
        assert_eq!(line["properties"]["discounts"]["maxItems"], DISCOUNTS_MAX);
        assert_eq!(line["properties"]["itemName"]["maxLength"], TEXT_STORE_MAX);
        let modifier = serde_json::to_value(SaleLineModifier::schema()).unwrap();
        assert_eq!(
            modifier["properties"]["ingredientDeltas"]["maxItems"],
            DELTAS_MAX
        );
    }

    #[test]
    fn the_flag_reasons_are_the_codes_of_the_contract() {
        let reasons = [
            FlagReason::ShiftUnknown,
            FlagReason::ItemUnknown,
            FlagReason::TenderUnknown,
            FlagReason::StaffUnknown,
            FlagReason::ReceiptNumberReused,
            FlagReason::TotalsMismatch,
        ];
        let codes: Vec<&str> = reasons.into_iter().map(FlagReason::code).collect();
        assert_eq!(
            codes,
            [
                "E-150010", "E-400009", "E-400010", "E-400011", "E-400012", "E-400013"
            ]
        );
        // A set of reasons is written in the order of the codes.
        let mut sorted = codes.clone();
        sorted.sort_unstable();
        assert_eq!(codes, sorted);
    }
}
