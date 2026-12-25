// The records a till pulls, as the till gets them (`docs/contract/outlets.md`,
// "DeviceOutletConfig, fields of this area", `docs/contract/staff.md`, "DeviceStaffProfile", and
// `docs/contract/catalogue.md`, "What the sync pull carries for the catalogue").

use std::collections::HashMap;

use sea_orm::{
    ActiveEnum, ColumnTrait, ConnectionTrait, DbBackend, EntityTrait, QueryFilter, QueryOrder,
    QuerySelect, Select, Statement,
    prelude::Uuid,
    sea_query::{Expr, ExprTrait, Query},
};
use serde::Serialize;
use serde_json::json;
use utoipa::{ToSchema, openapi::Schema};

use super::{change::SyncEntityType, pull::ClientApp};
use crate::{
    api::{
        bill_settings::{self, rate_text},
        business_day::{self, OutletTimeZone},
        categories::Category,
        discounts::Discount,
        envelope::{array_result, capped_array_result},
        error::{ApiError, database_error},
        fields::stored_name,
        item_photos::{PhotoThumbnail, photo_rows, thumbnails_of, thumbnails_schema},
        items::{ItemSaleKind, group_ids_schema, groups_of_items},
        modifier_groups::deltas_of,
        outlets, printers,
        quantity::{self, IngredientQuantity, quantities_schema},
        receipt_settings::{self, PaperWidth},
        recipe_versions,
        refunds::create::LINES_MAX,
        roles::Role,
        shifts::{CashMovement, ShiftStatus, staff_names},
        staff::StaffLockState,
        stock::cost_text,
        subscription::utc_text,
        tenders::{self, TenderKind},
    },
    db::{
        TenantTx,
        entity::{
            cash_movement, category, discount, item, item_unavailable_outlet, modifier_group,
            modifier_option, outlet, refund, role, sale, shift, staff,
        },
    },
    photos::PhotoUrls,
};

/// What the till bills and prints with, from the outlet it is enrolled for.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(in crate::api) struct DeviceOutletConfig {
    /// Outlet name for the till header.
    #[schema(min_length = 1, max_length = 100, examples("Kopi Nusantara Pusat"))]
    name: String,
    /// Street address of the outlet. A receipt prints `headerText`, not this. Null means none.
    #[schema(
        required = true,
        min_length = 1,
        max_length = 300,
        examples("Jl. Pahlawan No. 12, Samarinda")
    )]
    address: Option<String>,
    /// Phone number of the outlet. Null means none.
    #[schema(
        required = true,
        min_length = 1,
        max_length = 32,
        examples("0541 123456")
    )]
    phone: Option<String>,
    /// The front part of the receipt numbers: the till writes `<receiptPrefix>-<deviceLetter>-<counter>`, such as `FUTURA-A-000001`. Null means the till makes the front part itself. After a change the counter goes on.
    #[schema(
        required = true,
        min_length = 1,
        max_length = 12,
        pattern = "^[A-Z0-9]+([-/.][A-Z0-9]+)*$",
        examples("FUTURA")
    )]
    receipt_prefix: Option<String>,
    #[schema(inline)]
    time_zone: OutletTimeZone,
    /// The latest saved value, as `HH:MM`. The till uses it only to restart its daily order sequence.
    #[schema(pattern = "^([01][0-9]|2[0-3]):[0-5][0-9]$", examples("04:00"))]
    business_day_cutoff: String,
    /// When the latest change of the time zone or the cut-off starts. Null when the schedule never changed. Before this instant the till keeps the values it held.
    #[schema(required = true, format = DateTime, examples("2026-12-27T21:00:00.000Z"))]
    business_day_effective_from: Option<String>,
    /// The letter of the pulling device, which starts its order numbers. It does not change inside one `deviceEpoch`.
    #[schema(pattern = "^[A-Z]$", examples("A"))]
    device_letter: String,
    /// PBJT percent that applies to the outlet: its own rate when it has one, else the rate of the tenant. Up to two decimals and no trailing zero.
    #[schema(pattern = "^(0|[1-9][0-9]?)(\\.[0-9]{1,2})?$", examples("10"))]
    pbjt_rate: String,
    /// True when item prices already contain PBJT, false when PBJT is added on top of them. The switch of the tenant: no outlet overrides it.
    #[schema(examples(false))]
    is_tax_inclusive: bool,
    #[schema(schema_with = device_tenders_schema)]
    tenders: Vec<DeviceTender>,
    /// Text printed above the receipt body. Null prints nothing.
    #[schema(
        required = true,
        min_length = 1,
        max_length = 300,
        examples("Warung Bu Siti\nJl. Pahlawan No. 12")
    )]
    header_text: Option<String>,
    /// Text printed below the receipt body. Null prints nothing.
    #[schema(
        required = true,
        min_length = 1,
        max_length = 300,
        examples("Terima kasih")
    )]
    footer_text: Option<String>,
    #[schema(inline)]
    paper_width: PaperWidth,
    /// Whether the order ticket prints as a second slip after the receipt. It never changes the daily order number.
    #[schema(examples(true))]
    order_ticket_enabled: bool,
    #[schema(schema_with = printers::pulled_printers_schema)]
    printers: Vec<printers::DevicePrinter>,
}

fn device_tenders_schema() -> Schema {
    array_result(
        DeviceTender::name(),
        "The tenders the outlet accepts, in cashier order. A tender that is turned off leaves the list.",
        json!([{
            "id": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8e01",
            "kind": "cash",
            "name": "Cash",
        }]),
    )
}

/// A tender that the outlet of the till accepts.
#[derive(Serialize, ToSchema)]
pub(in crate::api) struct DeviceTender {
    /// Tender id. A sale names it.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8e01")
    )]
    id: String,
    #[schema(inline)]
    kind: TenderKind,
    /// Label the cashier sees.
    #[schema(min_length = 1, max_length = 40, examples("BCA EDC"))]
    name: String,
}

/// A staff profile that works in the outlet of the till, with what the till needs to check its PIN offline.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(in crate::api) struct DeviceStaffProfile {
    /// Staff profile id.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8cd1")
    )]
    id: String,
    /// Display name for the profile list on the till.
    #[schema(min_length = 1, max_length = 100, examples("Dewi"))]
    name: String,
    /// The role of the profile. The till finds it in its copy of the `role` records.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8cb1")
    )]
    role_id: String,
    /// True when the profile works in every outlet of the tenant.
    #[schema(examples(false))]
    has_all_outlets: bool,
    /// The PIN verifier: `pbkdf2-sha256$<iterations>$<salt>$<key>`, PBKDF2-HMAC-SHA256 over the 6 digits, with the 16-byte salt and the 32-byte key in padded base64. Null means no PIN is set, so the profile cannot sign in on a till.
    #[schema(
        required = true,
        examples(
            "pbkdf2-sha256$100000$AAECAwQFBgcICQoLDA0ODw==$NXPNhI1SFbpSCwK0pN4tp13JDC1L6Cwo+BTbNCuYgmY="
        )
    )]
    pin_verifier: Option<String>,
    #[schema(inline)]
    lock_state: StaffLockState,
}

/// An item that the outlet of the till sells.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(in crate::api) struct DeviceItem {
    /// Item id. A sale line names it.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8f01")
    )]
    id: String,
    /// Name on the grid and the receipt.
    #[schema(min_length = 1, max_length = 120, examples("Iced tea"))]
    name: String,
    /// Category of the item, which the till finds in its copy of the `category` records. Null means uncategorised.
    #[schema(
        required = true,
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8e01")
    )]
    category_id: Option<String>,
    /// The one barcode of the item. Null means none. After a barcode moved from one item to another, two items of the till can hold it until the next page or the next pull, so the till keeps no unique rule on it.
    #[schema(
        required = true,
        min_length = 1,
        max_length = 64,
        pattern = "^[!-~]{1,64}$",
        examples("8991234567890")
    )]
    barcode: Option<String>,
    /// List price in whole rupiah. Whether it includes PBJT is `isTaxInclusive` of the outlet.
    #[schema(format = Int64, minimum = 0, examples(8000))]
    price: i64,
    /// The unit the item is sold in.
    #[schema(min_length = 1, max_length = 16, examples("glass"))]
    unit: String,
    /// True when the item keeps its own stock level.
    #[schema(examples(false))]
    is_stocked: bool,
    /// True when PBJT applies to the item.
    #[schema(examples(true))]
    is_taxed: bool,
    #[schema(inline)]
    sale_kind: ItemSaleKind,
    /// Always true: an archived item is sent as a delete.
    #[schema(examples(true))]
    is_active: bool,
    #[schema(schema_with = item_groups_schema)]
    modifier_group_ids: Vec<String>,
    /// The recipe that a sale of the item uses. A sale line carries it, and the server works out stock from it. Null means the item has no recipe.
    #[schema(
        required = true,
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8c01")
    )]
    current_recipe_version_id: Option<String>,
    #[schema(schema_with = item_thumbnails_schema)]
    thumbnails: Vec<PhotoThumbnail>,
    /// The typed cost of one unit, with the rules of `costAmount` in `Item`. It is not the moving average of an outlet. Null means it is unknown. Only the desktop cashier gets the field, and shows it to staff whose role has `costs.view`.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(
        value_type = Option<String>,
        required = false,
        pattern = "^[0-9]{1,9}(\\.[0-9]{1,4})?$",
        examples("2800")
    )]
    cost_amount: Option<Option<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(schema_with = item_recipe_schema)]
    recipe_lines: Option<Vec<IngredientQuantity>>,
}

fn item_recipe_schema() -> Schema {
    quantities_schema(
        "The lines of the recipe that `currentRecipeVersionId` names, in ascending order of `ingredientId`. Empty means the item has no recipe. A line may name an ingredient that is switched off, which the device does not hold. Only the desktop cashier gets the field.",
    )
}

/// An ingredient that is on, which recipes and modifier options name. Only the desktop cashier gets it.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(in crate::api) struct DeviceIngredient {
    /// Id of the ingredient, which is an item id.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8f11")
    )]
    id: String,
    /// Name of the ingredient.
    #[schema(min_length = 1, max_length = 120, examples("Sugar"))]
    name: String,
    /// The unit that the amounts of recipes are in.
    #[schema(min_length = 1, max_length = 16, examples("gram"))]
    unit: String,
    /// True when the ingredient keeps its own stock level.
    #[schema(examples(true))]
    is_stocked: bool,
    /// The typed cost of one unit, with the rules of `costAmount` in `Item`. It is not the moving average of an outlet. Null means it is unknown.
    #[schema(
        required = true,
        pattern = "^[0-9]{1,9}(\\.[0-9]{1,4})?$",
        examples("14.5")
    )]
    cost_amount: Option<String>,
}

fn item_thumbnails_schema() -> Schema {
    thumbnails_schema(
        "The thumbnails of the photo of the item, smallest first, for the till to prefetch. Empty when the item has no photo, when its thumbnails are not made yet, or when the API has no photo storage. A URL never changes what it serves, so a changed photo has new URLs.",
    )
}

fn item_groups_schema() -> Schema {
    group_ids_schema(
        "The modifier groups the item offers, in display order, an archived group included. The till finds each in its copy of the `modifier_group` records and skips an id it does not hold, because a group may arrive after the item.",
    )
}

/// A modifier group that is on, which the till offers on the items that list it.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(in crate::api) struct DeviceModifierGroup {
    /// Group id. A sale line names it.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d01")
    )]
    id: String,
    /// Name shown to the cashier.
    #[schema(min_length = 1, max_length = 80, examples("Size"))]
    name: String,
    /// The fewest options the cashier must pick. 0 means the group is optional.
    #[schema(minimum = 0, examples(1))]
    min_choices: i32,
    /// The most options the cashier may pick.
    #[schema(minimum = 1, examples(1))]
    max_choices: i32,
    /// Always true: an archived group is sent as a delete.
    #[schema(examples(true))]
    is_active: bool,
}

/// An option of a modifier group that is on, which the cashier picks when an item is sold.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(in crate::api) struct DeviceModifier {
    /// Option id. A sale line names it.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d11")
    )]
    id: String,
    /// The group the option belongs to, which the till finds in its copy of the `modifier_group` records.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d01")
    )]
    modifier_group_id: String,
    /// Name shown to the cashier.
    #[schema(min_length = 1, max_length = 80, examples("Large"))]
    name: String,
    /// Whole rupiah added to the price of the line for each unit sold. May be negative.
    #[schema(format = Int64, examples(3000))]
    price_delta: i64,
    /// Always true: an archived option, or an option of an archived group, is sent as a delete.
    #[schema(examples(true))]
    is_active: bool,
    /// Where the option stands in its group, counted from 0. Options show in ascending order of it.
    #[schema(minimum = 0, examples(0))]
    position: i32,
    #[schema(schema_with = modifier_deltas_schema)]
    ingredient_deltas: Vec<IngredientQuantity>,
}

fn modifier_deltas_schema() -> Schema {
    quantities_schema(
        "What picking the option adds to the recipe, in ascending order of `ingredientId`. A minus sign takes an ingredient away. A sale line copies them, so a late sync never uses changed amounts. Empty means no effect on stock.",
    )
}

/// A refund of a sale that this device made, so the till knows what is left of each line.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(in crate::api) struct DeviceSaleRefund {
    /// Id of the refund.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7ba001")
    )]
    id: String,
    /// The sale refunded.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b9a01")
    )]
    sale_id: String,
    /// When the refund was made, in UTC: the server clock for `createRefund`, and the till clock for one that a till pushed.
    #[schema(format = DateTime, examples("2026-12-21T09:30:00.000Z"))]
    created_at: String,
    #[schema(schema_with = sale_refund_lines_schema)]
    lines: Vec<DeviceSaleRefundLine>,
}

/// One line of a refund of a sale that this device made.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(in crate::api) struct DeviceSaleRefundLine {
    /// The line of the sale.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b9b01")
    )]
    sale_line_id: String,
    /// The units that the refund took back. The refunds of a line can add up to more than was sold, and then nothing is left of it.
    #[schema(format = Int32, minimum = 1, examples(1))]
    quantity: i32,
}

fn sale_refund_lines_schema() -> Schema {
    capped_array_result(
        "DeviceSaleRefundLine",
        "The lines refunded, in the order of the receipt.",
        json!([{"saleLineId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b9b01", "quantity": 1}]),
        LINES_MAX,
    )
}

/// The body of one pulled record.
pub(super) enum Body {
    Outlet(DeviceOutletConfig),
    Role(Role),
    StaffProfile(DeviceStaffProfile),
    Discount(Discount),
    Category(Category),
    Item(DeviceItem),
    ModifierGroup(DeviceModifierGroup),
    Modifier(DeviceModifier),
    CashRefund(CashMovement),
    Ingredient(DeviceIngredient),
    SaleRefund(DeviceSaleRefund),
}

/// The device that pulls, which decides what it may see.
pub(super) struct Puller {
    pub(super) app: ClientApp,
    pub(super) device_id: Uuid,
    pub(super) outlet_id: Uuid,
    pub(super) device_letter: String,
    /// None when the API has no photo storage, so no thumbnail URL can be built.
    pub(super) photos: Option<PhotoUrls>,
}

/// Which records of an entity to load.
pub(super) enum Which<'a> {
    /// These ids, the ones the device may see, in any order.
    Ids(&'a [Uuid]),
    /// The next `limit` records after `after`, in the order of their ids.
    After { after: Option<Uuid>, limit: usize },
}

/// The records of `entity` that the device may see now, among those `which` names. An id that is
/// not in the result is gone for the device: it was deleted, archived, deactivated, or the device
/// has no access to it.
pub(super) async fn load(
    tx: &TenantTx,
    puller: &Puller,
    entity: SyncEntityType,
    which: Which<'_>,
) -> Result<Vec<(Uuid, Body)>, ApiError> {
    match entity {
        SyncEntityType::Outlet => outlet_config(tx, puller, which).await,
        SyncEntityType::Role => roles(tx, which).await,
        SyncEntityType::StaffProfile => staff_profiles(tx, puller, which).await,
        SyncEntityType::Discount => discounts(tx, which).await,
        SyncEntityType::Category => categories(tx, which).await,
        SyncEntityType::Item => items(tx, puller, which).await,
        SyncEntityType::ModifierGroup => modifier_groups(tx, which).await,
        SyncEntityType::Modifier => modifiers(tx, which).await,
        SyncEntityType::CashRefund => cash_refunds(tx, puller, which).await,
        SyncEntityType::Ingredient => match puller.app {
            ClientApp::CashierDesktop => ingredients(tx, which).await,
            ClientApp::CashierAndroid => Ok(Vec::new()),
        },
        SyncEntityType::SaleRefund => sale_refunds(tx, puller, which).await,
    }
}

// The outlet of the device is the only one it sees, so a page of outlets has at most one.
async fn outlet_config(
    tx: &TenantTx,
    puller: &Puller,
    which: Which<'_>,
) -> Result<Vec<(Uuid, Body)>, ApiError> {
    let wanted = match which {
        Which::Ids(ids) => ids.contains(&puller.outlet_id),
        Which::After { after, .. } => after.is_none_or(|after| puller.outlet_id > after),
    };
    if !wanted {
        return Ok(Vec::new());
    }
    let Some(row) = outlet::Entity::find_by_id((tx.tenant_id(), puller.outlet_id))
        .filter(outlet::Column::ArchivedAt.is_null())
        .one(tx)
        .await
        .map_err(database_error)?
    else {
        return Ok(Vec::new());
    };
    let schedule = outlets::schedule_of(&row)?;
    let changes = business_day::latest_changes(tx, &[row.id]).await?;
    let tenant_settings = bill_settings::tenant_row(tx, None).await?;
    let outlet_settings = bill_settings::outlet_row(tx, row.id).await?;
    let tenders = device_tenders(tx, row.id).await?;
    let receipt = receipt_settings::outlet_row(tx, row.id).await?;
    let paper_width = receipt_settings::paper_width_of(&receipt)?;
    let printers = printers::pulled(tx, puller.device_id).await?;
    Ok(vec![(
        row.id,
        Body::Outlet(DeviceOutletConfig {
            name: row.name,
            address: row.address,
            phone: row.phone,
            receipt_prefix: row.receipt_prefix,
            time_zone: schedule.zone,
            business_day_cutoff: business_day::cutoff_text(schedule.cutoff),
            business_day_effective_from: changes.get(&row.id).copied().map(utc_text),
            device_letter: puller.device_letter.clone(),
            pbjt_rate: rate_text(
                outlet_settings
                    .pbjt_rate_bp
                    .unwrap_or(tenant_settings.pbjt_rate_bp),
            ),
            is_tax_inclusive: tenant_settings.is_tax_inclusive,
            tenders,
            header_text: receipt.header_text,
            footer_text: receipt.footer_text,
            paper_width,
            order_ticket_enabled: receipt.order_ticket_enabled,
            printers,
        }),
    )])
}

// A deactivation also removes the selection, and the active filter of `outlet_tenders` keeps a
// tender that is off from reaching a till whatever the selection says.
async fn device_tenders(tx: &TenantTx, outlet_id: Uuid) -> Result<Vec<DeviceTender>, ApiError> {
    tenders::outlet_tenders(tx, outlet_id)
        .await?
        .into_iter()
        .map(|row| {
            Ok(DeviceTender {
                id: row.id.to_string(),
                kind: tenders::kind_of(&row)?,
                name: row.name,
            })
        })
        .collect()
}

// Narrows a select of records keyed by `id` to what `which` names, in id order.
fn pick<E: EntityTrait>(select: Select<E>, id: E::Column, which: Which<'_>) -> Select<E> {
    let select = select.order_by_asc(id);
    match which {
        Which::Ids(ids) => select.filter(id.is_in(ids.iter().copied())),
        Which::After { after, limit } => {
            let select = match after {
                Some(after) => select.filter(id.gt(after)),
                None => select,
            };
            select.limit(limit as u64)
        }
    }
}

// Every role of the tenant goes to every device, because a till checks the permissions of any
// profile it holds.
async fn roles(tx: &TenantTx, which: Which<'_>) -> Result<Vec<(Uuid, Body)>, ApiError> {
    Ok(pick(role::Entity::find(), role::Column::Id, which)
        .all(tx)
        .await
        .map_err(database_error)?
        .into_iter()
        .map(|row| (row.id, Body::Role(row.into())))
        .collect())
}

// Every active discount of the tenant goes to every device. One that is off is not loaded, so the
// pull sends it as a delete.
async fn discounts(tx: &TenantTx, which: Which<'_>) -> Result<Vec<(Uuid, Body)>, ApiError> {
    let select = discount::Entity::find().filter(discount::Column::IsActive.eq(true));
    pick(select, discount::Column::Id, which)
        .all(tx)
        .await
        .map_err(database_error)?
        .into_iter()
        .map(|row| Ok((row.id, Body::Discount(Discount::try_from(row)?))))
        .collect()
}

// Every active category goes to every device. One that is archived is not loaded, so the pull
// sends it as a delete.
async fn categories(tx: &TenantTx, which: Which<'_>) -> Result<Vec<(Uuid, Body)>, ApiError> {
    let select = category::Entity::find().filter(category::Column::IsActive.eq(true));
    Ok(pick(select, category::Column::Id, which)
        .all(tx)
        .await
        .map_err(database_error)?
        .into_iter()
        .map(|row| (row.id, Body::Category(row.into())))
        .collect())
}

// An item that is on sale goes to the devices of every outlet that does not turn it off, and an
// ingredient goes to none. The stamp of an item is in the scope of every device, so an outlet that
// turned it off gets a delete from the same row.
async fn items(
    tx: &TenantTx,
    puller: &Puller,
    which: Which<'_>,
) -> Result<Vec<(Uuid, Body)>, ApiError> {
    let turned_off = Query::select()
        .column(item_unavailable_outlet::Column::ItemId)
        .from(item_unavailable_outlet::Entity)
        .and_where(item_unavailable_outlet::Column::OutletId.eq(puller.outlet_id))
        .to_owned();
    let select = item::Entity::find()
        .filter(item::Column::IsActive.eq(true))
        .filter(item::Column::IsIngredient.eq(false))
        .filter(item::Column::Id.not_in_subquery(turned_off));
    let rows = pick(select, item::Column::Id, which)
        .all(tx)
        .await
        .map_err(database_error)?;
    let ids: Vec<Uuid> = rows.iter().map(|row| row.id).collect();
    let mut groups = groups_of_items(tx, &ids).await?;
    let photos = photo_rows(tx, &ids).await?;
    // Only the desktop gets the recipes, so None for Android.
    let mut recipes = match puller.app {
        ClientApp::CashierDesktop => Some(
            recipe_versions::lines_of(
                tx,
                rows.iter()
                    .filter_map(|row| row.current_recipe_version_id)
                    .collect(),
            )
            .await?,
        ),
        ClientApp::CashierAndroid => None,
    };
    rows.into_iter()
        .map(|row| {
            let group_ids = groups.remove(&row.id).unwrap_or_default();
            let thumbnails = match (photos.get(&row.id), &puller.photos) {
                (Some(photo), Some(urls)) => thumbnails_of(photo, urls),
                _ => Vec::new(),
            };
            let recipe = recipes.as_mut().map(|by_version| {
                row.current_recipe_version_id
                    .and_then(|id| by_version.remove(&id))
                    .unwrap_or_default()
            });
            Ok((
                row.id,
                Body::Item(DeviceItem::new(row, &group_ids, thumbnails, recipe)?),
            ))
        })
        .collect()
}

// Every active ingredient of the tenant goes to the desktop, whichever outlet sells the items that
// use it.
async fn ingredients(tx: &TenantTx, which: Which<'_>) -> Result<Vec<(Uuid, Body)>, ApiError> {
    let select = item::Entity::find()
        .filter(item::Column::IsActive.eq(true))
        .filter(item::Column::IsIngredient.eq(true));
    Ok(pick(select, item::Column::Id, which)
        .all(tx)
        .await
        .map_err(database_error)?
        .into_iter()
        .map(|row| {
            (
                row.id,
                Body::Ingredient(DeviceIngredient {
                    id: row.id.to_string(),
                    name: row.name,
                    unit: row.unit,
                    is_stocked: row.is_stocked,
                    cost_amount: row.cost_e4.map(|e4| cost_text(e4.into())),
                }),
            )
        })
        .collect())
}

// Every active group of the tenant goes to every device. One that is archived is not loaded, so
// the pull sends it as a delete.
async fn modifier_groups(tx: &TenantTx, which: Which<'_>) -> Result<Vec<(Uuid, Body)>, ApiError> {
    let select = modifier_group::Entity::find().filter(modifier_group::Column::IsActive.eq(true));
    Ok(pick(select, modifier_group::Column::Id, which)
        .all(tx)
        .await
        .map_err(database_error)?
        .into_iter()
        .map(|row| {
            (
                row.id,
                Body::ModifierGroup(DeviceModifierGroup {
                    id: row.id.to_string(),
                    name: row.name,
                    min_choices: row.min_choices,
                    max_choices: row.max_choices,
                    is_active: row.is_active,
                }),
            )
        })
        .collect())
}

// An option goes to every device while it is active and its group is active, so archiving a group
// sends a delete for each of its options.
async fn modifiers(tx: &TenantTx, which: Which<'_>) -> Result<Vec<(Uuid, Body)>, ApiError> {
    let active_groups = Query::select()
        .column(modifier_group::Column::Id)
        .from(modifier_group::Entity)
        .and_where(modifier_group::Column::IsActive.eq(true))
        .to_owned();
    let select = modifier_option::Entity::find()
        .filter(modifier_option::Column::IsActive.eq(true))
        .filter(modifier_option::Column::GroupId.in_subquery(active_groups));
    let rows = pick(select, modifier_option::Column::Id, which)
        .all(tx)
        .await
        .map_err(database_error)?;
    let mut deltas = deltas_of(tx, rows.iter().map(|row| row.id).collect()).await?;
    Ok(rows
        .into_iter()
        .map(|row| {
            (
                row.id,
                Body::Modifier(DeviceModifier {
                    id: row.id.to_string(),
                    modifier_group_id: row.group_id.to_string(),
                    name: row.name,
                    price_delta: row.price_delta,
                    is_active: row.is_active,
                    position: row.position,
                    ingredient_deltas: quantity::lines(&deltas.remove(&row.id).unwrap_or_default()),
                }),
            )
        })
        .collect())
}

// A cash refund goes only to the device that owns the shift of the movement, because the cash left
// that till's drawer. For every other device of the outlet the record is not loaded, and the pull
// drops its change. A page of a full download holds only the refunds of open shifts, which is what
// the expected cash of the till needs, and a page of changes holds the refund of a shift that
// closed since.
async fn cash_refunds(
    tx: &TenantTx,
    puller: &Puller,
    which: Which<'_>,
) -> Result<Vec<(Uuid, Body)>, ApiError> {
    let mut shifts = Query::select()
        .column(shift::Column::Id)
        .from(shift::Entity)
        .and_where(shift::Column::DeviceId.eq(puller.device_id))
        .to_owned();
    if matches!(which, Which::After { .. }) {
        shifts.and_where(shift::Column::Status.eq(ShiftStatus::Open.name()));
    }
    let select = cash_movement::Entity::find()
        .filter(cash_movement::Column::Kind.eq("cash_refund"))
        .filter(cash_movement::Column::ShiftId.in_subquery(shifts));
    let rows = pick(select, cash_movement::Column::Id, which)
        .all(tx)
        .await
        .map_err(database_error)?;
    let names = staff_names(tx, rows.iter().map(|row| row.created_by)).await?;
    rows.into_iter()
        .map(|row| {
            let id = row.id;
            Ok((id, Body::CashRefund(CashMovement::of(row, &names)?)))
        })
        .collect()
}

// A refund of a sale of the outlet goes to the device that made the sale, whoever refunded and by
// any tender. For every other device the pull drops its change. A page of a full download holds only
// the refunds of the sales of the last 14 days, and a page of changes holds those of older sales too.
async fn sale_refunds(
    tx: &TenantTx,
    puller: &Puller,
    which: Which<'_>,
) -> Result<Vec<(Uuid, Body)>, ApiError> {
    let mut sales = Query::select()
        .column(sale::Column::Id)
        .from(sale::Entity)
        .and_where(sale::Column::DeviceId.eq(puller.device_id))
        .and_where(sale::Column::OutletId.eq(puller.outlet_id))
        .to_owned();
    if matches!(which, Which::After { .. }) {
        sales.and_where(
            Expr::col(sale::Column::SoldAt).gt(Expr::cust("now() - interval '14 days'")),
        );
    }
    let select = refund::Entity::find().filter(refund::Column::SaleId.in_subquery(sales));
    let rows = pick(select, refund::Column::Id, which)
        .all(tx)
        .await
        .map_err(database_error)?;
    let mut lines = sale_refund_lines(tx, rows.iter().map(|row| row.id).collect()).await?;
    Ok(rows
        .into_iter()
        .map(|row| {
            (
                row.id,
                Body::SaleRefund(DeviceSaleRefund {
                    id: row.id.to_string(),
                    sale_id: row.sale_id.to_string(),
                    created_at: utc_text(row.created_at),
                    lines: lines.remove(&row.id).unwrap_or_default(),
                }),
            )
        })
        .collect())
}

// The lines of each of the refunds, in the order of the receipt.
async fn sale_refund_lines(
    tx: &TenantTx,
    refund_ids: Vec<Uuid>,
) -> Result<HashMap<Uuid, Vec<DeviceSaleRefundLine>>, ApiError> {
    let rows = tx
        .query_all_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "select r.refund_id, r.sale_line_id, r.quantity
             from refund_line r
             join sale_line l
                 on l.tenant_id = r.tenant_id and l.sale_id = r.sale_id and l.id = r.sale_line_id
             where r.tenant_id = $1 and r.refund_id = any($2)
             order by l.position, l.id",
            [tx.tenant_id().into(), refund_ids.into()],
        ))
        .await
        .map_err(database_error)?;
    let mut lines: HashMap<Uuid, Vec<DeviceSaleRefundLine>> = HashMap::new();
    for row in &rows {
        let refund_id = row.try_get("", "refund_id").map_err(database_error)?;
        let sale_line_id: Uuid = row.try_get("", "sale_line_id").map_err(database_error)?;
        lines
            .entry(refund_id)
            .or_default()
            .push(DeviceSaleRefundLine {
                sale_line_id: sale_line_id.to_string(),
                quantity: row.try_get("", "quantity").map_err(database_error)?,
            });
    }
    Ok(lines)
}

impl DeviceItem {
    // `group_ids` are the groups of the item in display order, and `recipe` is None for an app
    // that gets no recipe and no cost.
    fn new(
        row: item::Model,
        group_ids: &[Uuid],
        thumbnails: Vec<PhotoThumbnail>,
        recipe: Option<Vec<(Uuid, i64)>>,
    ) -> Result<Self, ApiError> {
        // The table holds a price for every item that is not an ingredient.
        let price = row.price.ok_or_else(|| {
            tracing::error!(item_id = %row.id, "an item on sale has no price");
            ApiError::Internal
        })?;
        Ok(Self {
            id: row.id.to_string(),
            name: row.name,
            category_id: row.category_id.map(|id| id.to_string()),
            barcode: row.barcode,
            price,
            unit: row.unit,
            is_stocked: row.is_stocked,
            is_taxed: row.is_taxed,
            sale_kind: stored_name("sale kind", &row.sale_kind)?,
            is_active: row.is_active,
            modifier_group_ids: group_ids.iter().map(Uuid::to_string).collect(),
            current_recipe_version_id: row.current_recipe_version_id.map(|id| id.to_string()),
            thumbnails,
            cost_amount: recipe
                .is_some()
                .then(|| row.cost_e4.map(|e4| cost_text(e4.into()))),
            recipe_lines: recipe.map(|lines| quantity::lines(&lines)),
        })
    }
}

// Raw SQL: the verifier is in no entity, so that no `Debug` line can print it. It is read into the
// body and nowhere else.
async fn staff_profiles(
    tx: &TenantTx,
    puller: &Puller,
    which: Which<'_>,
) -> Result<Vec<(Uuid, Body)>, ApiError> {
    const SELECT: &str = "select s.id, s.name, s.role_id, s.has_all_outlets, s.pin_verifier,
                s.lock_state
         from staff s
         where s.deactivated_at is null
           and (s.has_all_outlets or exists (
                select 1 from staff_outlet o
                where o.tenant_id = s.tenant_id and o.staff_id = s.id and o.outlet_id = $1))";
    let statement = match which {
        Which::Ids(ids) => Statement::from_sql_and_values(
            DbBackend::Postgres,
            format!("{SELECT} and s.id = any($2)"),
            [puller.outlet_id.into(), ids.to_vec().into()],
        ),
        // The nil UUID sorts before every id, so it stands for no start.
        Which::After { after, limit } => Statement::from_sql_and_values(
            DbBackend::Postgres,
            // An integer, so formatted in rather than bound.
            format!("{SELECT} and s.id > $2 order by s.id limit {limit}"),
            [puller.outlet_id.into(), after.unwrap_or(Uuid::nil()).into()],
        ),
    };
    let rows = tx.query_all_raw(statement).await.map_err(database_error)?;
    rows.iter()
        .map(|row| {
            let id: Uuid = row.try_get("", "id").map_err(database_error)?;
            let lock_state: String = row.try_get("", "lock_state").map_err(database_error)?;
            let lock_state = staff::LockState::try_from_value(&lock_state).map_err(|_| {
                tracing::error!(staff_id = %id, "the staff profile has an unknown lock state");
                ApiError::Internal
            })?;
            Ok((
                id,
                Body::StaffProfile(DeviceStaffProfile {
                    id: id.to_string(),
                    name: row.try_get("", "name").map_err(database_error)?,
                    role_id: row
                        .try_get::<Uuid>("", "role_id")
                        .map_err(database_error)?
                        .to_string(),
                    has_all_outlets: row.try_get("", "has_all_outlets").map_err(database_error)?,
                    pin_verifier: row.try_get("", "pin_verifier").map_err(database_error)?,
                    lock_state: lock_state.into(),
                }),
            ))
        })
        .collect()
}
