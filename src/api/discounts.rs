use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
    response::Response,
};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, EntityTrait, IntoActiveModel, QueryFilter, Set,
    prelude::{TimeDate, Uuid},
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use utoipa::{
    IntoParams, ToSchema,
    openapi::{ObjectBuilder, Schema, Type, schema::SchemaType},
};

use super::{
    bill_settings::{hundredths, rate_text},
    business_dates::body_date,
    create::{self, CreateHash, Created},
    envelope::{Meta, array_result, object_result, success_body},
    error::{
        ApiError, DatabaseUnavailable, Internal, InvalidQueryRequest, NotSignedIn, PayloadTooLarge,
        StaffReadRefused, StaffTenantWriteRefused, database_error, invalid_field,
        response_examples, response_type,
    },
    fields::{body_uuid, display_text, path_uuid},
    items::{ItemSaleKind, ids_field, ids_schema},
    json::ApiJson,
    outlets::present,
    paging::{Paging, Sort},
    principal::StaffPrincipal,
    query::ApiQuery,
    read_only::ensure_writable,
    subscription::utc_text,
    sync::change::{SyncChangeAction, SyncEntityType, stamp_tenant_wide},
};
use crate::{
    audit::{self, Changes},
    db::{
        Database, TenantTx,
        entity::{discount, item},
    },
    permission::Permission,
};

const NAME_MAX: usize = 60;
// 100 percent, in hundredths of a percent.
const MAX_PERCENT: i16 = 10_000;
const QUANTITY_MAX: i16 = 99;
const ITEMS_MAX: usize = 200;

/// How the value of a discount is read.
///
/// - `percent`: a percent of the base.
/// - `amount`: a fixed amount of rupiah.
/// - `buy_get`: free units of an item, such as buy 2 get 1. The till gives it by itself.
// The value is also the `kind` column of `discount`.
#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[schema(examples("percent"))]
pub(super) enum DiscountKind {
    Percent,
    Amount,
    BuyGet,
}

impl DiscountKind {
    const ALL: [Self; 3] = [Self::Percent, Self::Amount, Self::BuyGet];

    fn name(self) -> &'static str {
        match self {
            Self::Percent => "percent",
            Self::Amount => "amount",
            Self::BuyGet => "buy_get",
        }
    }

    fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.name() == name)
    }
}

/// Where a discount applies.
///
/// - `line`: one line of the sale.
/// - `order`: the whole order, which the sale spreads across its lines.
// The value is also the `scope` column of `discount`.
#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[schema(examples("order"))]
pub(super) enum DiscountScope {
    Line,
    Order,
}

impl DiscountScope {
    const ALL: [Self; 2] = [Self::Line, Self::Order];

    fn name(self) -> &'static str {
        match self {
            Self::Line => "line",
            Self::Order => "order",
        }
    }

    fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|scope| scope.name() == name)
    }
}

/// A preset discount that a manager makes. A cashier picks it, except a `buy_get` one, which the till gives by itself. It applies in every outlet.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct Discount {
    /// Discount id.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d01")
    )]
    id: String,
    /// Label the cashier sees, which a sale line keeps. Unique in the tenant ignoring letter case.
    #[schema(min_length = 1, max_length = 60, examples("Member 10 percent"))]
    name: String,
    #[schema(inline)]
    kind: DiscountKind,
    /// Percent off, above 0 and at most 100, with up to two decimals and no trailing zero. Null when `kind` is not `percent`.
    #[schema(
        required = true,
        pattern = "^(0|[1-9][0-9]?)(\\.[0-9]{1,2})?$|^100$",
        examples("10")
    )]
    percent: Option<String>,
    /// Rupiah off. Null when `kind` is not `amount`.
    #[schema(required = true, format = Int64, minimum = 1, examples(5000))]
    amount: Option<i64>,
    #[schema(inline)]
    scope: DiscountScope,
    /// True when the cashier must pick the staff member who gets the discount, as for an employee discount.
    #[schema(examples(false))]
    requires_beneficiary: bool,
    /// False when the discount is turned off: it is hidden from new sales and kept for old ones.
    #[schema(examples(true))]
    is_active: bool,
    /// The first day the discount can be picked, a business date of the outlet that sells. Null has no first day.
    #[schema(required = true, format = Date, examples("2026-12-24"))]
    starts_on: Option<String>,
    /// The last day the discount can be picked, included, a business date of the outlet that sells. Null has no last day.
    #[schema(required = true, format = Date, examples("2026-12-31"))]
    ends_on: Option<String>,
    /// Units the customer pays for in each group of a `buy_get` discount, such as 2 of buy 2 get 1. Null for another `kind`.
    #[schema(required = true, format = Int32, minimum = 1, maximum = 99, examples(2))]
    buy_quantity: Option<i16>,
    /// Units that are free in each group of a `buy_get` discount. Null for another `kind`.
    #[schema(required = true, format = Int32, minimum = 1, maximum = 99, examples(1))]
    get_quantity: Option<i16>,
    #[schema(required = true, schema_with = items_of_discount)]
    item_ids: Option<Vec<String>>,
    /// When the discount was created.
    #[schema(format = DateTime, examples("2026-12-19T09:00:00.000Z"))]
    created_at: String,
    /// When the discount last changed.
    #[schema(format = DateTime, examples("2026-12-19T09:00:00.000Z"))]
    updated_at: String,
}

fn discount_example() -> serde_json::Value {
    json!({
        "id": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d01",
        "name": "Member 10 percent",
        "kind": "percent",
        "percent": "10",
        "amount": null,
        "scope": "order",
        "requiresBeneficiary": false,
        "isActive": true,
        "startsOn": "2026-12-24",
        "endsOn": "2026-12-31",
        "buyQuantity": null,
        "getQuantity": null,
        "itemIds": null,
        "createdAt": "2026-12-19T09:00:00.000Z",
        "updatedAt": "2026-12-19T09:00:00.000Z",
    })
}

success_body!(
    pub(super) DiscountBody,
    "Body of a successful response that returns one discount.",
    Discount,
    object_result(Discount::name(), "The discount.", discount_example())
);

success_body!(
    pub(super) DiscountListBody,
    "Body of a successful response that returns discounts.",
    Vec<Discount>,
    array_result(
        Discount::name(),
        "The discounts.",
        json!([discount_example()])
    )
);

/// Request body of `createDiscount`.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct DiscountCreate {
    /// Id of the new discount, made by the client. A UUID in its 36-character form.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d01")
    )]
    id: String,
    /// Name of the new discount. 1 to 60 characters, no blank at either end and no control character.
    #[schema(min_length = 1, max_length = 60, examples("Member 10 percent"))]
    name: String,
    #[schema(inline)]
    kind: DiscountKind,
    /// Percent off, above 0 and at most 100, written with up to two decimals and no sign, such as `10` or `7.5`. A JSON number is refused. Needed when `kind` is `percent`, and refused for another `kind`. Null counts as absent.
    #[schema(pattern = "^(0|[1-9][0-9]?)(\\.[0-9]{1,2})?$|^100$", examples("10"))]
    percent: Option<String>,
    /// Rupiah off, 1 or more. Needed when `kind` is `amount`, and refused for another `kind`. Null counts as absent.
    #[schema(format = Int64, minimum = 1, examples(5000))]
    amount: Option<i64>,
    #[schema(inline)]
    scope: DiscountScope,
    /// Whether the cashier must pick the staff member who gets the discount. Absent means false.
    #[schema(examples(false))]
    requires_beneficiary: Option<bool>,
    /// Whether the discount is on. Absent means true.
    #[schema(examples(true))]
    is_active: Option<bool>,
    /// The first day the cashier can pick it, written `YYYY-MM-DD`, a business date of the outlet that sells. Absent or null has no first day.
    #[schema(format = Date, examples("2026-12-24"))]
    starts_on: Option<String>,
    /// The last day, included, with the rules of `startsOn`. It is not before `startsOn`. Absent or null has no last day.
    #[schema(format = Date, examples("2026-12-31"))]
    ends_on: Option<String>,
    /// Units to pay for in each group, 1 to 99, such as 2 of buy 2 get 1. Needed when `kind` is `buy_get`, and refused for another `kind`. Null counts as absent.
    #[schema(format = Int32, minimum = 1, maximum = 99, examples(2))]
    buy_quantity: Option<i16>,
    /// Free units in each group, with the rules of `buyQuantity`.
    #[schema(format = Int32, minimum = 1, maximum = 99, examples(1))]
    get_quantity: Option<i16>,
    #[schema(schema_with = items_of_create)]
    item_ids: Option<Vec<String>>,
}

fn items_of_create() -> Schema {
    items_schema(
        "The items the offer is for, 1 to 200, each once. Each is sold as goods at its price (`saleKind` `goods`) and is no ingredient. An archived item is accepted. Needed when `kind` is `buy_get`, and refused for another `kind`.",
    )
}

fn items_of_update() -> Schema {
    items_schema(
        "The items the offer is for, which replace the ones it has, with the rules of `itemIds` in `createDiscount`.",
    )
}

fn items_of_discount() -> Schema {
    let mut schema = items_schema(
        "The items a `buy_get` discount is for, in the order of their ids. Units are counted for each item apart. Null for another `kind`.",
    );
    if let Schema::Array(array) = &mut schema {
        array.schema_type = SchemaType::from_iter([Type::Array, Type::Null]);
    }
    schema
}

fn items_schema(description: &str) -> Schema {
    let item = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8b01";
    let mut schema = ids_schema("item", item, description, Some(ITEMS_MAX));
    if let Schema::Array(array) = &mut schema {
        array.min_items = Some(1);
        array.examples = vec![json!([item])];
    }
    schema
}

// The derive drops the example of an optional inline enum, so the schema is built here.
fn new_scope() -> Schema {
    ObjectBuilder::new()
        .schema_type(SchemaType::new(Type::String))
        .enum_values(Some(DiscountScope::ALL.map(DiscountScope::name)))
        .description(Some(
            "New scope: `line` for one line of the sale, `order` for the whole order.",
        ))
        .examples(["line"])
        .into()
}

/// Request body of `updateDiscount`. A field that is absent stays as it is, and so does one that is null, except `startsOn` and `endsOn`. The `kind` never changes.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct DiscountUpdate {
    /// New name, with the rules of `name` in `createDiscount`.
    #[schema(min_length = 1, max_length = 60, examples("Member 15 percent"))]
    name: Option<String>,
    /// New percent, with the rules of `percent` in `createDiscount`. Refused when the `kind` of the discount is not `percent`.
    #[schema(pattern = "^(0|[1-9][0-9]?)(\\.[0-9]{1,2})?$|^100$", examples("15"))]
    percent: Option<String>,
    /// New amount of rupiah, 1 or more. Refused when the `kind` of the discount is not `amount`.
    #[schema(format = Int64, minimum = 1, examples(7500))]
    amount: Option<i64>,
    #[schema(schema_with = new_scope)]
    scope: Option<DiscountScope>,
    /// New value of the switch for the beneficiary.
    #[schema(examples(true))]
    requires_beneficiary: Option<bool>,
    /// False turns the discount off. True turns it on again.
    #[schema(examples(false))]
    is_active: Option<bool>,
    /// New first day, with the rules of `startsOn` in `createDiscount`. Null removes it.
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = Option<String>, format = Date, examples("2026-12-24"))]
    starts_on: Option<Option<String>>,
    /// New last day, with the rules of `endsOn` in `createDiscount`. Null removes it.
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = Option<String>, format = Date, examples("2027-01-03"))]
    ends_on: Option<Option<String>>,
    /// New units to pay for, with the rules of `buyQuantity` in `createDiscount`. Refused when the `kind` of the discount is not `buy_get`.
    #[schema(format = Int32, minimum = 1, maximum = 99, examples(3))]
    buy_quantity: Option<i16>,
    /// New free units, with the rules of `buyQuantity`.
    #[schema(format = Int32, minimum = 1, maximum = 99, examples(1))]
    get_quantity: Option<i16>,
    #[schema(schema_with = items_of_update)]
    item_ids: Option<Vec<String>>,
}

/// Query of `listDiscounts`.
#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(rename_all = "camelCase")]
pub(super) struct DiscountListQuery {
    /// The page, counted from 1. Default 1.
    #[param(minimum = 1, example = 1)]
    page: Option<u64>,
    /// How many discounts a page holds, 1 to 200. Default 50.
    #[param(minimum = 1, maximum = 200, example = 50)]
    page_size: Option<u64>,
    /// `name` or `createdAt`, with `-` in front for descending order. Default `name`. Discounts with the same value come in the order of `id`.
    #[param(example = "name")]
    sort: Option<String>,
    /// `true` lists discounts that are on and `false` those that are off. Absent lists both.
    #[param(example = true)]
    is_active: Option<bool>,
    /// Only the discounts of this kind. Absent lists every kind.
    #[param(inline, example = "percent")]
    kind: Option<DiscountKind>,
    /// Only the discounts of this scope. Absent lists every scope.
    #[param(inline, example = "order")]
    scope: Option<DiscountScope>,
}

response_examples!(
    CreateDiscountInvalid,
    "The body is not valid JSON, does not match the schema, or breaks a rule of one field (`E-100005`, which names the field), or a value does not fit the `kind`, or `percent` is 0 (`E-140008`), or an item of `itemIds` does not exist or is not sold as goods (`E-210007`).",
    [
        ("invalidBody", "The body is refused.", ApiError::InvalidBody),
        (
            "invalidValue",
            "The value does not fit the kind.",
            ApiError::DiscountValueInvalid
        ),
        (
            "itemMissing",
            "An item does not exist or is not sold as goods.",
            ApiError::CatalogueReferenceMissing
        ),
    ]
);

response_examples!(
    CreateDiscountConflict,
    "A discount with this name exists (`E-140007`), or the `id` belongs to a discount with other values (`E-100009`).",
    [
        (
            "nameTaken",
            "Another discount has this name.",
            ApiError::DiscountNameTaken
        ),
        (
            "idConflict",
            "The `id` belongs to another discount.",
            ApiError::IdConflict
        ),
    ]
);

response_examples!(
    UpdateDiscountInvalid,
    "The body is not valid JSON, does not match the schema, or breaks a rule of one field (`E-100005`, which names the field), a path parameter is malformed (`E-100008`), or a value does not fit the `kind`, or `percent` is 0 (`E-140008`), or an item of `itemIds` does not exist or is not sold as goods (`E-210007`).",
    [
        ("invalidBody", "The body is refused.", ApiError::InvalidBody),
        (
            "invalidPath",
            "A path parameter is malformed.",
            ApiError::InvalidQuery
        ),
        (
            "invalidValue",
            "The value does not fit the kind.",
            ApiError::DiscountValueInvalid
        ),
        (
            "itemMissing",
            "An item does not exist or is not sold as goods.",
            ApiError::CatalogueReferenceMissing
        ),
    ]
);

response_type!(
    UpdateDiscountConflict,
    ApiError::DiscountNameTaken,
    "Another discount has this name, ignoring letter case (`E-140007`)."
);

response_type!(
    DiscountMissing,
    ApiError::DiscountNotFound,
    "The discount does not exist, or belongs to another tenant (`E-140009`)."
);

impl CreateHash for discount::Model {
    fn create_hash(&self) -> Option<&[u8]> {
        Some(&self.create_hash)
    }

    fn taken() -> ApiError {
        ApiError::DiscountNameTaken
    }
}

impl TryFrom<discount::Model> for Discount {
    type Error = ApiError;

    fn try_from(row: discount::Model) -> Result<Self, ApiError> {
        let kind = kind_of(&row)?;
        let scope = scope_of(&row)?;
        Ok(Self {
            id: row.id.to_string(),
            name: row.name,
            kind,
            percent: row.percent_bp.map(rate_text),
            amount: row.amount,
            scope,
            requires_beneficiary: row.requires_beneficiary,
            is_active: row.is_active,
            starts_on: row.starts_on.map(|date| date.to_string()),
            ends_on: row.ends_on.map(|date| date.to_string()),
            buy_quantity: row.buy_quantity,
            get_quantity: row.get_quantity,
            item_ids: row.item_ids.as_deref().map(id_texts),
            created_at: utc_text(row.created_at),
            updated_at: utc_text(row.updated_at),
        })
    }
}

// The table allows no other kind or scope, so an unknown one is a bug.
fn kind_of(row: &discount::Model) -> Result<DiscountKind, ApiError> {
    DiscountKind::from_name(&row.kind).ok_or_else(|| {
        tracing::error!(discount_id = %row.id, "the discount has an unknown kind");
        ApiError::Internal
    })
}

fn scope_of(row: &discount::Model) -> Result<DiscountScope, ApiError> {
    DiscountScope::from_name(&row.scope).ok_or_else(|| {
        tracing::error!(discount_id = %row.id, "the discount has an unknown scope");
        ApiError::Internal
    })
}

// The pattern of a bill rate stops at 99.99, so 100 is the one value added here.
fn percent_hundredths(raw: &str) -> Option<i16> {
    if raw == "100" {
        Some(MAX_PERCENT)
    } else {
        hundredths(raw)
    }
}

/// The hundredths of a percent in the `percent` of a body. A text the pattern does not match is
/// `E-100005`, and 0, which it does match, is `E-140008`.
fn parse_percent(raw: &str) -> Result<i16, Response> {
    let percent = percent_hundredths(raw).ok_or_else(|| {
        invalid_field(
            "percent",
            "`percent` is a percent above 0 and at most 100, written with up to two decimals, such as `10` or `7.5`."
                .to_owned(),
        )
    })?;
    if percent == 0 {
        return Err(ApiError::DiscountValueInvalid.into());
    }
    Ok(percent)
}

fn parse_amount(amount: i64) -> Result<i64, Response> {
    if amount < 1 {
        return Err(invalid_field("amount", "`amount` is 1 or more.".to_owned()));
    }
    Ok(amount)
}

fn parse_quantity(quantity: i16, field: &'static str) -> Result<i16, Response> {
    if !(1..=QUANTITY_MAX).contains(&quantity) {
        return Err(invalid_field(
            field,
            format!("`{field}` is 1 to {QUANTITY_MAX}."),
        ));
    }
    Ok(quantity)
}

// In the order of the body, so an error can name the position the client sent.
fn parse_items(raw: &[String]) -> Result<Vec<Uuid>, Response> {
    if raw.is_empty() || raw.len() > ITEMS_MAX {
        return Err(invalid_field(
            "itemIds",
            format!("`itemIds` holds 1 to {ITEMS_MAX} items."),
        ));
    }
    ids_field(raw, "itemIds")
}

fn id_texts(ids: &[Uuid]) -> Vec<String> {
    ids.iter().map(Uuid::to_string).collect()
}

/// The value fields of a body, of which a kind has its own.
struct Values {
    percent: Option<i16>,
    amount: Option<i64>,
    buy_quantity: Option<i16>,
    get_quantity: Option<i16>,
    item_ids: Option<Vec<Uuid>>,
}

impl Values {
    fn parse(
        percent: Option<&str>,
        amount: Option<i64>,
        buy_quantity: Option<i16>,
        get_quantity: Option<i16>,
        item_ids: Option<&[String]>,
    ) -> Result<Self, Response> {
        Ok(Self {
            percent: percent.map(parse_percent).transpose()?,
            amount: amount.map(parse_amount).transpose()?,
            buy_quantity: buy_quantity
                .map(|quantity| parse_quantity(quantity, "buyQuantity"))
                .transpose()?,
            get_quantity: get_quantity
                .map(|quantity| parse_quantity(quantity, "getQuantity"))
                .transpose()?,
            item_ids: item_ids.map(parse_items).transpose()?,
        })
    }

    // Each field, the kind that has it, and whether the body names it.
    fn fields(&self) -> [(&'static str, DiscountKind, bool); 5] {
        use DiscountKind::{Amount, BuyGet, Percent};
        [
            ("percent", Percent, self.percent.is_some()),
            ("amount", Amount, self.amount.is_some()),
            ("buyQuantity", BuyGet, self.buy_quantity.is_some()),
            ("getQuantity", BuyGet, self.get_quantity.is_some()),
            ("itemIds", BuyGet, self.item_ids.is_some()),
        ]
    }

    // A value that the kind does not have is refused, and the answer names it.
    fn refuse_others(&self, kind: DiscountKind) -> Result<(), Response> {
        refuse(
            self.fields()
                .into_iter()
                .find(|(_, of, named)| *named && *of != kind),
        )
    }

    fn require_all(&self, kind: DiscountKind) -> Result<(), Response> {
        refuse(
            self.fields()
                .into_iter()
                .find(|(_, of, named)| !*named && *of == kind),
        )
    }

    // In the order they are stored in.
    fn sorted_items(&self) -> Option<Vec<Uuid>> {
        let mut sorted = self.item_ids.clone()?;
        sorted.sort();
        Some(sorted)
    }

    // Each item has to exist and to sell as goods: the amount of a service is typed, and an
    // ingredient is not sold.
    async fn check_items(&self, tx: &TenantTx) -> Result<(), Response> {
        let Some(ids) = &self.item_ids else {
            return Ok(());
        };
        let select = item::Entity::find()
            .filter(item::Column::SaleKind.eq(ItemSaleKind::Goods.name()))
            .filter(item::Column::IsIngredient.eq(false));
        let found = create::existing_ids(tx, select, item::Column::Id, ids).await?;
        if let Some(position) = ids.iter().position(|id| !found.contains(id)) {
            return Err(ApiError::CatalogueReferenceMissing
                .into_response_in_field(format!("itemIds.{position}")));
        }
        Ok(())
    }
}

fn refuse(field: Option<(&'static str, DiscountKind, bool)>) -> Result<(), Response> {
    match field {
        Some((field, ..)) => Err(ApiError::DiscountValueInvalid.into_response_in_field(field)),
        None => Ok(()),
    }
}

// The till gives a `buy_get` discount by itself, on the lines of its items.
fn check_buy_get(
    kind: DiscountKind,
    scope: DiscountScope,
    requires_beneficiary: bool,
) -> Result<(), Response> {
    if kind != DiscountKind::BuyGet {
        return Ok(());
    }
    if scope != DiscountScope::Line {
        return Err(ApiError::DiscountValueInvalid.into_response_in_field("scope"));
    }
    if requires_beneficiary {
        return Err(ApiError::DiscountValueInvalid.into_response_in_field("requiresBeneficiary"));
    }
    Ok(())
}

fn check_period(starts_on: Option<TimeDate>, ends_on: Option<TimeDate>) -> Result<(), Response> {
    if let (Some(starts_on), Some(ends_on)) = (starts_on, ends_on)
        && ends_on < starts_on
    {
        return Err(invalid_field(
            "endsOn",
            "`endsOn` is before `startsOn`.".to_owned(),
        ));
    }
    Ok(())
}

#[utoipa::path(
    get,
    path = "/discounts",
    operation_id = "listDiscounts",
    tag = super::DISCOUNTS_TAG,
    summary = "List the discounts of the tenant",
    description = "Returns one page of the discounts of the tenant, the ones that are off included unless `isActive` says otherwise. It needs `selling-settings.view`. The order is `sort`, then `id`. A cashier device calls it for its staff member.",
    params(DiscountListQuery, StaffPrincipal),
    security(("session" = []), ("device" = [])),
    responses(
        (status = OK, description = "A page of discounts.", body = DiscountListBody),
        (status = BAD_REQUEST, response = inline(InvalidQueryRequest)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(StaffReadRefused)),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn list_discounts(
    principal: StaffPrincipal,
    State(database): State<Database>,
    query: Result<ApiQuery<DiscountListQuery>, Response>,
) -> Result<Json<DiscountListBody>, Response> {
    principal.require(Permission::SellingSettingsView)?;
    let ApiQuery(query) = query?;
    let paging = Paging::new(query.page, query.page_size)?;
    let sort = Sort::parse(query.sort.as_deref())?;
    let mut select = discount::Entity::find();
    if let Some(is_active) = query.is_active {
        select = select.filter(discount::Column::IsActive.eq(is_active));
    }
    if let Some(kind) = query.kind {
        select = select.filter(discount::Column::Kind.eq(kind.name()));
    }
    if let Some(scope) = query.scope {
        select = select.filter(discount::Column::Scope.eq(scope.name()));
    }
    let select = sort.apply(
        select,
        discount::Column::Name,
        discount::Column::CreatedAt,
        discount::Column::Id,
    );

    let tx = TenantTx::begin(&database, principal.person_for_read().tenant_id)
        .await
        .map_err(database_error)?;
    let (rows, total) = paging.fetch(&tx, select).await?;
    tx.commit().await.map_err(database_error)?;
    let discounts = rows
        .into_iter()
        .map(Discount::try_from)
        .collect::<Result<_, _>>()?;
    Ok(Json(DiscountListBody::new(discounts, paging.meta(total))))
}

#[utoipa::path(
    post,
    path = "/discounts",
    operation_id = "createDiscount",
    tag = super::DISCOUNTS_TAG,
    summary = "Create a discount",
    description = "Creates a discount with the `id` the client made. It needs `discounts.manage`, and a person who works in some outlets only gets 403 `E-180002`, because a discount applies in every outlet. A `percent` discount takes `percent` and no `amount`, and an `amount` discount takes `amount` and no `percent`. A `buy_get` discount takes `buyQuantity`, `getQuantity` and `itemIds` instead, its `scope` is `line`, and `requiresBeneficiary` is false. The till gives it by itself, for each item apart: with buy 2 get 1, one unit of every 3 of an item is free. An item that does not exist, or is not sold as goods, answers 400 `E-210007` on its place in `itemIds`. A value that does not fit the `kind`, or a `percent` of 0, answers 400 `E-140008` on the field that is wrong. Nothing else limits the value: `percent` can be 100. `startsOn` and `endsOn` are the first and the last day the cashier can pick it, and an `endsOn` before the `startsOn` answers 400 `E-100005` on `endsOn`. The till checks the days, also offline, and the server refuses no sale for them. A name that another discount has, ignoring letter case, answers 409 `E-140007`, a discount that is off included. A discount that is on reaches the tills at their next pull, and one that is created off reaches none. A repeat of the same `id` with the same values answers 200 with the stored discount and changes nothing, and the same `id` with other values answers 409 `E-100009`. A cashier device calls it for its staff member. The write is recorded as `discount.create`.",
    params(StaffPrincipal),
    request_body(
        content = DiscountCreate,
        description = "The new discount.",
        example = json!({
            "id": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d01",
            "name": "Member 10 percent",
            "kind": "percent",
            "percent": "10",
            "scope": "order",
        }),
    ),
    security(("session" = [], "csrf" = []), ("device" = [])),
    responses(
        (status = CREATED, description = "The discount is created.", body = DiscountBody),
        (status = OK, description = "The `id` and the values repeat an earlier create, so the stored discount is returned and nothing changed.", body = DiscountBody),
        (status = BAD_REQUEST, response = inline(CreateDiscountInvalid)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(StaffTenantWriteRefused)),
        (status = CONFLICT, response = inline(CreateDiscountConflict)),
        (status = PAYLOAD_TOO_LARGE, response = PayloadTooLarge),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn create_discount(
    principal: StaffPrincipal,
    State(database): State<Database>,
    body: Result<ApiJson<DiscountCreate>, Response>,
) -> Result<(StatusCode, Json<DiscountBody>), Response> {
    principal.require(Permission::DiscountsManage)?;
    let ApiJson(body) = body?;
    let id = body_uuid(&body.id, "id")?;
    let name = display_text(body.name, "name", NAME_MAX)?;
    let given = Values::parse(
        body.percent.as_deref(),
        body.amount,
        body.buy_quantity,
        body.get_quantity,
        body.item_ids.as_deref(),
    )?;
    given.refuse_others(body.kind)?;
    given.require_all(body.kind)?;
    let requires_beneficiary = body.requires_beneficiary.unwrap_or(false);
    check_buy_get(body.kind, body.scope, requires_beneficiary)?;
    let starts_on = body
        .starts_on
        .as_deref()
        .map(|date| body_date(date, "startsOn"))
        .transpose()?;
    let ends_on = body
        .ends_on
        .as_deref()
        .map(|date| body_date(date, "endsOn"))
        .transpose()?;
    check_period(starts_on, ends_on)?;
    let is_active = body.is_active.unwrap_or(true);

    let (tx, person) = principal
        .begin_tenant_write(&database, Permission::DiscountsManage)
        .await?;
    ensure_writable(&tx).await?;
    let item_ids = given.sorted_items();
    // The percent is written from the parsed value, so `10` and `10.00` are one body.
    let mut values = json!({
        "kind": body.kind.name(),
        "name": name,
        "percent": given.percent.map(rate_text),
        "amount": given.amount,
        "scope": body.scope.name(),
        "requiresBeneficiary": requires_beneficiary,
        "isActive": is_active,
    });
    // Only a field that is set is in the hash, so the hash of a discount from before these fields
    // still matches a repeat of its create.
    for (key, date) in [("startsOn", starts_on), ("endsOn", ends_on)] {
        if let Some(date) = date {
            values[key] = json!(date.to_string());
        }
    }
    if let Some(item_ids) = &item_ids {
        values["buyQuantity"] = json!(given.buy_quantity);
        values["getQuantity"] = json!(given.get_quantity);
        values["itemIds"] = json!(id_texts(item_ids));
    }
    let hash = create::hash(&values);
    // A repeat answers the stored discount, also when an item is no goods any more.
    if create::find::<discount::Entity>(&tx, id, &hash)
        .await?
        .is_none()
    {
        given.check_items(&tx).await?;
    }
    let row = discount::ActiveModel {
        tenant_id: Set(tx.tenant_id()),
        id: Set(id),
        name: Set(name),
        kind: Set(body.kind.name().to_owned()),
        percent_bp: Set(given.percent),
        amount: Set(given.amount),
        buy_quantity: Set(given.buy_quantity),
        get_quantity: Set(given.get_quantity),
        item_ids: Set(item_ids),
        scope: Set(body.scope.name().to_owned()),
        requires_beneficiary: Set(requires_beneficiary),
        is_active: Set(is_active),
        starts_on: Set(starts_on),
        ends_on: Set(ends_on),
        create_hash: Set(hash.clone()),
        ..Default::default()
    };
    let (status, row) = match create::insert::<discount::Entity>(&tx, id, row, &hash).await? {
        Created::New(row) => {
            audit::record(
                &tx,
                person.actor(),
                "discount.create",
                "discount",
                id,
                None,
                Some(values),
            )
            .await
            .map_err(database_error)?;
            // A discount that is off is in no copy of a device, so there is nothing to stamp. The
            // stamp is the last statement.
            if row.is_active {
                stamp_tenant_wide(&tx, SyncEntityType::Discount, id, SyncChangeAction::Upsert)
                    .await
                    .map_err(database_error)?;
            }
            (StatusCode::CREATED, row)
        }
        Created::Repeat(row) => (StatusCode::OK, row),
    };
    tx.commit().await.map_err(database_error)?;
    Ok((
        status,
        Json(DiscountBody::new(row.try_into()?, Meta::default())),
    ))
}

#[utoipa::path(
    get,
    path = "/discounts/{discountId}",
    operation_id = "getDiscount",
    tag = super::DISCOUNTS_TAG,
    summary = "Get a discount",
    description = "Returns one discount, whether it is on or off. It needs `selling-settings.view`. A discount that does not exist, or belongs to another tenant, answers 404 `E-140009`. A cashier device calls it for its staff member.",
    params(
        ("discountId" = String, Path, format = "uuid", description = "The discount.", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d01"),
        StaffPrincipal,
    ),
    security(("session" = []), ("device" = [])),
    responses(
        (status = OK, description = "The discount.", body = DiscountBody),
        (status = BAD_REQUEST, response = inline(InvalidQueryRequest)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(StaffReadRefused)),
        (status = NOT_FOUND, response = inline(DiscountMissing)),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn get_discount(
    principal: StaffPrincipal,
    State(database): State<Database>,
    Path(discount_id): Path<String>,
) -> Result<Json<DiscountBody>, Response> {
    principal.require(Permission::SellingSettingsView)?;
    let discount_id = path_uuid(&discount_id, "discountId")?;
    let tx = TenantTx::begin(&database, principal.person_for_read().tenant_id)
        .await
        .map_err(database_error)?;
    let row = create::find_locked::<discount::Entity>(
        &tx,
        discount_id,
        false,
        ApiError::DiscountNotFound,
    )
    .await?;
    tx.commit().await.map_err(database_error)?;
    Ok(Json(DiscountBody::new(row.try_into()?, Meta::default())))
}

#[utoipa::path(
    patch,
    path = "/discounts/{discountId}",
    operation_id = "updateDiscount",
    tag = super::DISCOUNTS_TAG,
    summary = "Change a discount or turn it on or off",
    description = "Changes the fields that the body names and leaves the others. A null `startsOn` or `endsOn` removes that day, and an `endsOn` before the `startsOn`, counting the day that stays, answers 400 `E-100005` on `endsOn`. The `kind` never changes, and there is no delete: a manager sets `isActive` to false. It needs `discounts.manage`, and a person who works in some outlets only gets 403 `E-180002`, because a discount applies in every outlet. A value that the `kind` of the discount does not have, or a `percent` of 0, answers 400 `E-140008` on the field that is wrong. A name that another discount has, ignoring letter case, answers 409 `E-140007`, and an unknown discount answers 404 `E-140009`. A change reaches the tills at their next pull: a discount that is turned off leaves them, and one that is turned on again returns. A sale that a till made offline with the old values is still accepted. A body that changes nothing records no audit entry. A cashier device calls it for its staff member. The write is recorded as `discount.update`, with the changed fields only.",
    params(
        ("discountId" = String, Path, format = "uuid", description = "The discount.", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d01"),
        StaffPrincipal,
    ),
    request_body(
        content = DiscountUpdate,
        description = "The fields to change.",
        example = json!({"name": "Member 15 percent", "percent": "15"}),
    ),
    security(("session" = [], "csrf" = []), ("device" = [])),
    responses(
        (status = OK, description = "The discount after the change.", body = DiscountBody),
        (status = BAD_REQUEST, response = inline(UpdateDiscountInvalid)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(StaffTenantWriteRefused)),
        (status = NOT_FOUND, response = inline(DiscountMissing)),
        (status = CONFLICT, response = inline(UpdateDiscountConflict)),
        (status = PAYLOAD_TOO_LARGE, response = PayloadTooLarge),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn update_discount(
    principal: StaffPrincipal,
    State(database): State<Database>,
    Path(discount_id): Path<String>,
    body: Result<ApiJson<DiscountUpdate>, Response>,
) -> Result<Json<DiscountBody>, Response> {
    principal.require(Permission::DiscountsManage)?;
    let ApiJson(body) = body?;
    let discount_id = path_uuid(&discount_id, "discountId")?;
    let name = body
        .name
        .map(|name| display_text(name, "name", NAME_MAX))
        .transpose()?;
    let given = Values::parse(
        body.percent.as_deref(),
        body.amount,
        body.buy_quantity,
        body.get_quantity,
        body.item_ids.as_deref(),
    )?;
    let new_date = |date: Option<Option<String>>, field| {
        date.map(|date| date.map(|date| body_date(&date, field)).transpose())
            .transpose()
    };
    let starts_on = new_date(body.starts_on, "startsOn")?;
    let ends_on = new_date(body.ends_on, "endsOn")?;

    let (tx, person) = principal
        .begin_tenant_write(&database, Permission::DiscountsManage)
        .await?;
    ensure_writable(&tx).await?;
    let row =
        create::find_locked::<discount::Entity>(&tx, discount_id, true, ApiError::DiscountNotFound)
            .await?;
    let kind = kind_of(&row)?;
    given.refuse_others(kind)?;
    check_buy_get(
        kind,
        body.scope.unwrap_or(scope_of(&row)?),
        body.requires_beneficiary
            .unwrap_or(row.requires_beneficiary),
    )?;
    let starts_on = starts_on.unwrap_or(row.starts_on);
    let ends_on = ends_on.unwrap_or(row.ends_on);
    check_period(starts_on, ends_on)?;
    given.check_items(&tx).await?;
    let item_ids = given.sorted_items();

    let mut changes = Changes::default();
    let mut active = row.clone().into_active_model();
    if let Some(name) = name.filter(|name| *name != row.name) {
        changes.record("name", row.name.clone(), name.clone());
        active.name = Set(name);
    }
    if let Some(percent) = given
        .percent
        .filter(|percent| Some(*percent) != row.percent_bp)
    {
        changes.record("percent", row.percent_bp.map(rate_text), rate_text(percent));
        active.percent_bp = Set(Some(percent));
    }
    if let Some(amount) = given.amount.filter(|amount| Some(*amount) != row.amount) {
        changes.record("amount", row.amount, amount);
        active.amount = Set(Some(amount));
    }
    if let Some(scope) = body.scope.filter(|scope| scope.name() != row.scope) {
        changes.record("scope", row.scope.clone(), scope.name());
        active.scope = Set(scope.name().to_owned());
    }
    if let Some(switch) = body
        .requires_beneficiary
        .filter(|switch| *switch != row.requires_beneficiary)
    {
        changes.record("requiresBeneficiary", row.requires_beneficiary, switch);
        active.requires_beneficiary = Set(switch);
    }
    if let Some(is_active) = body
        .is_active
        .filter(|is_active| *is_active != row.is_active)
    {
        changes.record("isActive", row.is_active, is_active);
        active.is_active = Set(is_active);
    }
    let text = |date: Option<TimeDate>| date.map(|date| date.to_string());
    if starts_on != row.starts_on {
        changes.record("startsOn", text(row.starts_on), text(starts_on));
        active.starts_on = Set(starts_on);
    }
    if ends_on != row.ends_on {
        changes.record("endsOn", text(row.ends_on), text(ends_on));
        active.ends_on = Set(ends_on);
    }
    if given.buy_quantity.is_some() && given.buy_quantity != row.buy_quantity {
        changes.record("buyQuantity", row.buy_quantity, given.buy_quantity);
        active.buy_quantity = Set(given.buy_quantity);
    }
    if given.get_quantity.is_some() && given.get_quantity != row.get_quantity {
        changes.record("getQuantity", row.get_quantity, given.get_quantity);
        active.get_quantity = Set(given.get_quantity);
    }
    if item_ids.is_some() && item_ids != row.item_ids {
        changes.record(
            "itemIds",
            row.item_ids.as_deref().map(id_texts),
            item_ids.as_deref().map(id_texts),
        );
        active.item_ids = Set(item_ids);
    }

    let discount = if changes.is_empty() {
        row
    } else {
        let updated = active
            .update(&tx)
            .await
            .map_err(|error| create::name_taken(error, ApiError::DiscountNameTaken))?;
        changes
            .write(
                &tx,
                person.actor(),
                "discount.update",
                "discount",
                discount_id,
            )
            .await
            .map_err(database_error)?;
        // A discount that was off and stays off is in no copy of a device. The stamp is the last
        // statement.
        if row.is_active || updated.is_active {
            let action = if updated.is_active {
                SyncChangeAction::Upsert
            } else {
                SyncChangeAction::Delete
            };
            stamp_tenant_wide(&tx, SyncEntityType::Discount, discount_id, action)
                .await
                .map_err(database_error)?;
        }
        updated
    };
    tx.commit().await.map_err(database_error)?;
    Ok(Json(DiscountBody::new(
        discount.try_into()?,
        Meta::default(),
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_percent_is_read_in_hundredths_up_to_100() {
        for (raw, expected) in [
            ("0", 0),
            ("0.01", 1),
            ("7.5", 750),
            ("10", 1000),
            ("99.99", 9999),
            ("100", MAX_PERCENT),
        ] {
            assert_eq!(percent_hundredths(raw), Some(expected), "{raw}");
        }
    }

    #[test]
    fn a_percent_that_is_not_written_as_the_schema_says_is_refused() {
        for raw in [
            "", "100.0", "100.00", "101", "100.01", "1000", "-1", "1.234", "1e1", " 100", "100 ",
        ] {
            assert_eq!(percent_hundredths(raw), None, "{raw:?}");
        }
    }
}
