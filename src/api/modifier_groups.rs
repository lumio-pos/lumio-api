use std::collections::{HashMap, HashSet};

use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
    response::Response,
};
use sea_orm::{
    ActiveModelTrait,
    ActiveValue::{NotSet, Set, Unchanged},
    ColumnTrait, DbErr, EntityTrait, IntoActiveModel, QueryFilter, QueryOrder,
    prelude::Uuid,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use utoipa::{IntoParams, ToSchema, openapi::Schema};

use super::{
    create::{self, CreateHash, Created},
    envelope::{Meta, array_result, capped_array_result, object_result, success_body},
    error::{
        ApiError, DatabaseUnavailable, Internal, InvalidQueryRequest, NotSignedIn, PayloadTooLarge,
        StaffReadRefused, StaffTenantWriteRefused, constraint, database_error, invalid_field,
        response_examples, response_type,
    },
    fields::{body_uuid, display_text, path_uuid, rupiah},
    items::ingredients_among,
    json::ApiJson,
    paging::{Paging, SortBy},
    principal::StaffPrincipal,
    quantity::{self, IngredientQuantity, capped_quantities_schema, quantities_schema},
    query::ApiQuery,
    read_only::ensure_writable,
    shifts::MAX_AMOUNT,
    subscription::utc_text,
    sync::change::{SyncChangeAction, SyncEntityType, stamp_tenant_wide_many},
};
use crate::{
    audit::{self, Changes},
    db::{
        Database, TenantTx,
        entity::{modifier_group, modifier_option, modifier_option_ingredient},
    },
    permission::Permission,
};

const NAME_MAX: usize = 80;
pub(super) const OPTIONS_MAX: usize = 50;
const DELTAS_MAX: usize = 20;
const OPTION_KEY: &str = "modifier_option_pkey";

fn option_deltas_of_group() -> Schema {
    quantities_schema(
        "What picking the option adds to the recipe, in ascending order of `ingredientId`. A minus sign takes an ingredient away. Empty means no effect on stock.",
    )
}

fn option_deltas_of_input() -> Schema {
    capped_quantities_schema(
        "What picking the option adds to the recipe, as in `ModifierOption`. Every `ingredientId` must be an ingredient of the tenant and appear once, at most 20 in all. An archived ingredient is accepted. An amount may be 0 or negative.",
        DELTAS_MAX,
    )
}

fn options_of_group() -> Schema {
    array_result(
        ModifierOption::name(),
        "Every option of the group, archived ones included, in display order.",
        json!([option_example()]),
    )
}

fn options_of_create() -> Schema {
    capped_array_result(
        ModifierOptionInput::name(),
        "The options of the new group, in display order, at most 50. At least as many must be active as the larger of `minChoices` and 1, unless the group is archived.",
        json!([option_input_example()]),
        OPTIONS_MAX,
    )
}

fn options_of_update() -> Schema {
    capped_array_result(
        ModifierOptionInput::name(),
        "The full list of options, in display order, at most 50. An option whose `id` the group has is kept and changed, any other one is created, and an existing option that the list leaves out is archived and stays archived, so a client leaves the archived options out when a read holds more than 50. At least as many must be active as the larger of `minChoices` and 1, unless the group is archived.",
        json!([option_input_example()]),
        OPTIONS_MAX,
    )
}

/// One choice of a modifier group, such as a size or an extra shot.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct ModifierOption {
    /// Option id, made by the client, or by the server for an option that was sent without one.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d11")
    )]
    id: String,
    /// Name shown to the cashier.
    #[schema(min_length = 1, max_length = 80, examples("Large"))]
    name: String,
    /// Whole rupiah added to the price of the line for each unit sold. 0 means free, and a negative value lowers the price.
    #[schema(format = Int64, examples(3000))]
    price_delta: i64,
    /// False when the option is archived: not offered, and kept for the sales that used it.
    #[schema(examples(true))]
    is_active: bool,
    #[schema(schema_with = option_deltas_of_group)]
    ingredient_deltas: Vec<IngredientQuantity>,
}

/// A set of options that a cashier picks from when an item is sold, such as the size of a drink. It applies in every outlet.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct ModifierGroup {
    /// Group id.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d01")
    )]
    id: String,
    /// Name shown to the cashier. Not unique.
    #[schema(min_length = 1, max_length = 80, examples("Size"))]
    name: String,
    /// The fewest options the cashier must pick. 0 means the group is optional.
    #[schema(minimum = 0, examples(1))]
    min_choices: i32,
    /// The most options the cashier may pick. 1 means pick one. Never below `minChoices`.
    #[schema(minimum = 1, examples(1))]
    max_choices: i32,
    /// False when the group is archived: not offered, and kept for the sales that used it.
    #[schema(examples(true))]
    is_active: bool,
    #[schema(schema_with = options_of_group)]
    options: Vec<ModifierOption>,
    /// When the group was created.
    #[schema(format = DateTime, examples("2026-12-20T09:00:00.000Z"))]
    created_at: String,
    /// When the group last changed. A change of the options alone does not move it.
    #[schema(format = DateTime, examples("2026-12-20T09:00:00.000Z"))]
    updated_at: String,
}

fn option_example() -> Value {
    json!({
        "id": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d11",
        "name": "Large",
        "priceDelta": 3000,
        "isActive": true,
        "ingredientDeltas": [quantity::example()],
    })
}

fn group_example() -> Value {
    json!({
        "id": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d01",
        "name": "Size",
        "minChoices": 1,
        "maxChoices": 1,
        "isActive": true,
        "options": [option_example()],
        "createdAt": "2026-12-20T09:00:00.000Z",
        "updatedAt": "2026-12-20T09:00:00.000Z",
    })
}

success_body!(
    pub(super) ModifierGroupBody,
    "Body of a successful response that returns one modifier group.",
    ModifierGroup,
    object_result(
        ModifierGroup::name(),
        "The modifier group.",
        group_example()
    )
);

success_body!(
    pub(super) ModifierGroupListBody,
    "Body of a successful response that returns modifier groups.",
    Vec<ModifierGroup>,
    array_result(
        ModifierGroup::name(),
        "The modifier groups.",
        json!([group_example()])
    )
);

/// One option in the body of `createModifierGroup` and `updateModifierGroup`.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct ModifierOptionInput {
    /// Id of the option, a UUID in its 36-character form. One that the group has keeps and changes that option, and one that no group has creates an option with this `id`. Null or absent creates an option with an `id` that the server makes, so a repeat of `updateModifierGroup` creates one more.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d11")
    )]
    id: Option<String>,
    /// Name of the option. 1 to 80 characters, no blank at either end and no control character.
    #[schema(min_length = 1, max_length = 80, examples("Large"))]
    name: String,
    /// Whole rupiah added to the price of the line for each unit sold. May be 0 or negative.
    #[schema(format = Int64, minimum = -10000000000000_i64, maximum = 10000000000000_i64, examples(3000))]
    price_delta: i64,
    /// False keeps the option archived or creates it archived.
    #[schema(examples(true))]
    is_active: bool,
    #[schema(schema_with = option_deltas_of_input)]
    ingredient_deltas: Vec<IngredientQuantity>,
}

fn option_input_example() -> Value {
    json!({
        "id": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d11",
        "name": "Large",
        "priceDelta": 3000,
        "isActive": true,
        "ingredientDeltas": [quantity::example()],
    })
}

/// Request body of `createModifierGroup`.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct ModifierGroupCreate {
    /// Id of the new group, made by the client. A UUID in its 36-character form.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d01")
    )]
    id: String,
    /// Name of the new group. 1 to 80 characters, no blank at either end and no control character.
    #[schema(min_length = 1, max_length = 80, examples("Size"))]
    name: String,
    /// The fewest options the cashier must pick, 0 or more.
    #[schema(minimum = 0, examples(1))]
    min_choices: i32,
    /// The most options the cashier may pick, 1 or more and not below `minChoices`.
    #[schema(minimum = 1, examples(1))]
    max_choices: i32,
    /// False creates the group archived.
    #[schema(examples(true))]
    is_active: bool,
    #[schema(schema_with = options_of_create)]
    options: Vec<ModifierOptionInput>,
}

/// Request body of `updateModifierGroup`. It replaces the group and its options, so every field is needed.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct ModifierGroupInput {
    /// New name, with the rules of `name` in `createModifierGroup`.
    #[schema(min_length = 1, max_length = 80, examples("Cup size"))]
    name: String,
    /// New fewest options, 0 or more.
    #[schema(minimum = 0, examples(1))]
    min_choices: i32,
    /// New most options, 1 or more and not below `minChoices`.
    #[schema(minimum = 1, examples(1))]
    max_choices: i32,
    /// False archives the group. True turns an archived group on again.
    #[schema(examples(true))]
    is_active: bool,
    #[schema(schema_with = options_of_update)]
    options: Vec<ModifierOptionInput>,
}

/// Query of `listModifierGroups`.
#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(rename_all = "camelCase")]
pub(super) struct ModifierGroupListQuery {
    /// The page, counted from 1. Default 1.
    #[param(minimum = 1, example = 1)]
    page: Option<u64>,
    /// How many groups a page holds, 1 to 200. Default 50.
    #[param(minimum = 1, maximum = 200, example = 50)]
    page_size: Option<u64>,
    /// `name`, with `-` in front for descending order. Default `name`. Groups with the same name come in the order of `id`.
    #[param(example = "name")]
    sort: Option<String>,
    /// `true` lists groups that are on and `false` those that are archived. Absent lists both.
    #[param(example = true)]
    is_active: Option<bool>,
}

response_examples!(
    CreateModifierGroupInvalid,
    "The body is not valid JSON, does not match the schema, or breaks a rule of one field (`E-100005`, which names the field), `minChoices` is above `maxChoices` (`E-210012`), an active group has too few active options (`E-210013`), an option names an ingredient twice (`E-210014`), or an ingredient does not exist or is not an ingredient (`E-210007`).",
    [
        ("invalidBody", "The body is refused.", ApiError::InvalidBody),
        (
            "minChoicesAboveMax",
            "`minChoices` is above `maxChoices`.",
            ApiError::MinChoicesAboveMax
        ),
        (
            "tooFewActiveOptions",
            "The group has too few active options.",
            ApiError::TooFewActiveOptions
        ),
        (
            "ingredientRepeated",
            "An option names an ingredient twice.",
            ApiError::IngredientRepeated
        ),
        (
            "referenceMissing",
            "An ingredient does not exist or is not an ingredient.",
            ApiError::CatalogueReferenceMissing
        ),
    ]
);

response_examples!(
    UpdateModifierGroupInvalid,
    "The body is not valid JSON, does not match the schema, or breaks a rule of one field (`E-100005`, which names the field), a path parameter is malformed (`E-100008`), or a rule of `createModifierGroup` is broken (`E-210012`, `E-210013`, `E-210014`, `E-210007`).",
    [
        ("invalidBody", "The body is refused.", ApiError::InvalidBody),
        (
            "invalidPath",
            "A path parameter is malformed.",
            ApiError::InvalidQuery
        ),
        (
            "minChoicesAboveMax",
            "`minChoices` is above `maxChoices`.",
            ApiError::MinChoicesAboveMax
        ),
        (
            "tooFewActiveOptions",
            "The group has too few active options.",
            ApiError::TooFewActiveOptions
        ),
        (
            "ingredientRepeated",
            "An option names an ingredient twice.",
            ApiError::IngredientRepeated
        ),
        (
            "referenceMissing",
            "An ingredient does not exist or is not an ingredient.",
            ApiError::CatalogueReferenceMissing
        ),
    ]
);

response_type!(
    ModifierGroupMissing,
    ApiError::ModifierGroupNotFound,
    "The modifier group does not exist, or belongs to another tenant (`E-210015`)."
);

response_type!(
    CreateModifierGroupConflict,
    ApiError::IdConflict,
    "The `id` belongs to a group with other values, or the `id` of an option belongs to an option of another group (`E-100009`). The `field` is `_root` for the group and names the option, such as `options.0.id`."
);

response_type!(
    UpdateModifierGroupConflict,
    ApiError::IdConflict,
    "The `id` of an option belongs to an option of another group (`E-100009`). The `field` names it, such as `options.0.id`."
);

impl CreateHash for modifier_group::Model {
    fn create_hash(&self) -> Option<&[u8]> {
        Some(&self.create_hash)
    }
}

// An option as it is stored, with its ingredient amounts in ascending order of ingredient.
#[derive(Clone, PartialEq, Eq)]
struct OptionState {
    id: Uuid,
    name: String,
    price_delta: i64,
    is_active: bool,
    position: i32,
    deltas: Vec<(Uuid, i64)>,
}

// What an option is to become. One that came without an id has none yet.
struct Draft {
    id: Option<Uuid>,
    name: String,
    price_delta: i64,
    is_active: bool,
    position: i32,
    deltas: Vec<(Uuid, i64)>,
}

impl Draft {
    fn into_state(self, id: Uuid) -> OptionState {
        OptionState {
            id,
            name: self.name,
            price_delta: self.price_delta,
            is_active: self.is_active,
            position: self.position,
            deltas: self.deltas,
        }
    }

    fn is_the_row_of(&self, old: &OptionState) -> bool {
        self.name == old.name
            && self.price_delta == old.price_delta
            && self.is_active == old.is_active
            && self.position == old.position
    }
}

impl From<&OptionState> for ModifierOption {
    fn from(state: &OptionState) -> Self {
        Self {
            id: state.id.to_string(),
            name: state.name.clone(),
            price_delta: state.price_delta,
            is_active: state.is_active,
            ingredient_deltas: quantity::lines(&state.deltas),
        }
    }
}

impl ModifierGroup {
    fn new(row: modifier_group::Model, options: &[OptionState]) -> Self {
        Self {
            id: row.id.to_string(),
            name: row.name,
            min_choices: row.min_choices,
            max_choices: row.max_choices,
            is_active: row.is_active,
            options: options.iter().map(ModifierOption::from).collect(),
            created_at: utc_text(row.created_at),
            updated_at: utc_text(row.updated_at),
        }
    }
}

/// The options of each group, archived ones included, in display order. The amounts of an option
/// are in ascending order of ingredient.
async fn options_of(
    tx: &TenantTx,
    group_ids: &[Uuid],
) -> Result<HashMap<Uuid, Vec<OptionState>>, ApiError> {
    let rows = modifier_option::Entity::find()
        .filter(modifier_option::Column::GroupId.is_in(group_ids.iter().copied()))
        .order_by_asc(modifier_option::Column::Position)
        .order_by_asc(modifier_option::Column::Id)
        .all(tx)
        .await
        .map_err(database_error)?;
    let mut deltas = deltas_of(tx, rows.iter().map(|row| row.id).collect()).await?;
    let mut by_group: HashMap<Uuid, Vec<OptionState>> = HashMap::new();
    for row in rows {
        by_group.entry(row.group_id).or_default().push(OptionState {
            id: row.id,
            name: row.name,
            price_delta: row.price_delta,
            is_active: row.is_active,
            position: row.position,
            deltas: deltas.remove(&row.id).unwrap_or_default(),
        });
    }
    Ok(by_group)
}

/// The ingredient amounts of each option, in ascending order of ingredient. An option with none has
/// no entry.
pub(super) async fn deltas_of(
    tx: &TenantTx,
    option_ids: Vec<Uuid>,
) -> Result<HashMap<Uuid, Vec<(Uuid, i64)>>, ApiError> {
    let mut deltas: HashMap<Uuid, Vec<(Uuid, i64)>> = HashMap::new();
    for row in modifier_option_ingredient::Entity::find()
        .filter(modifier_option_ingredient::Column::OptionId.is_in(option_ids))
        .order_by_asc(modifier_option_ingredient::Column::IngredientId)
        .all(tx)
        .await
        .map_err(database_error)?
    {
        deltas
            .entry(row.option_id)
            .or_default()
            .push((row.ingredient_id, row.quantity_milli));
    }
    Ok(deltas)
}

async fn options_of_group_id(tx: &TenantTx, group_id: Uuid) -> Result<Vec<OptionState>, ApiError> {
    Ok(options_of(tx, &[group_id])
        .await?
        .remove(&group_id)
        .unwrap_or_default())
}

/// The fields of one option that passed every check that needs no read.
struct OptionFields {
    id: Option<Uuid>,
    name: String,
    price_delta: i64,
    is_active: bool,
    // As the body sent them, so an ingredient that is missing is named by its position.
    deltas_as_sent: Vec<(Uuid, i64)>,
    // In ascending order of ingredient, so the same set is one value for the hash, the audit and
    // the response.
    deltas: Vec<(Uuid, i64)>,
}

/// The fields of a group that passed every check that needs no read, in the form that is stored.
struct Fields {
    name: String,
    min_choices: i32,
    max_choices: i32,
    is_active: bool,
    options: Vec<OptionFields>,
}

fn option_fields(
    position: usize,
    option: ModifierOptionInput,
    seen_ids: &mut HashSet<Uuid>,
) -> Result<OptionFields, Response> {
    let id_field = format!("options.{position}.id");
    let id = option
        .id
        .as_deref()
        .map(|id| body_uuid(id, id_field.clone()))
        .transpose()?;
    if let Some(id) = id
        && !seen_ids.insert(id)
    {
        return Err(invalid_field(
            id_field,
            "`options` holds each `id` once.".to_owned(),
        ));
    }
    let name = display_text(option.name, format!("options.{position}.name"), NAME_MAX)?;
    let price_delta = rupiah(
        option.price_delta,
        -MAX_AMOUNT..=MAX_AMOUNT,
        format!("options.{position}.priceDelta"),
    )?;
    let deltas_field = format!("options.{position}.ingredientDeltas");
    if option.ingredient_deltas.len() > DELTAS_MAX {
        return Err(invalid_field(
            deltas_field,
            format!("`ingredientDeltas` holds at most {DELTAS_MAX} ingredients."),
        ));
    }
    let mut deltas_as_sent: Vec<(Uuid, i64)> = Vec::with_capacity(option.ingredient_deltas.len());
    for (index, delta) in option.ingredient_deltas.iter().enumerate() {
        let ingredient_field = format!("{deltas_field}.{index}.ingredientId");
        let ingredient_id = body_uuid(&delta.ingredient_id, ingredient_field.clone())?;
        if deltas_as_sent.iter().any(|(id, _)| *id == ingredient_id) {
            return Err(ApiError::IngredientRepeated.into_response_in_field(ingredient_field));
        }
        let milli = quantity::field(&delta.quantity, format!("{deltas_field}.{index}.quantity"))?;
        deltas_as_sent.push((ingredient_id, milli));
    }
    let mut deltas = deltas_as_sent.clone();
    deltas.sort();
    Ok(OptionFields {
        id,
        name,
        price_delta,
        is_active: option.is_active,
        deltas_as_sent,
        deltas,
    })
}

impl From<ModifierGroupCreate> for ModifierGroupInput {
    fn from(body: ModifierGroupCreate) -> Self {
        Self {
            name: body.name,
            min_choices: body.min_choices,
            max_choices: body.max_choices,
            is_active: body.is_active,
            options: body.options,
        }
    }
}

impl ModifierGroupInput {
    // The checks run in the order of the body, so the first field that is wrong is the one named.
    fn check(self) -> Result<Fields, Response> {
        let name = display_text(self.name, "name", NAME_MAX)?;
        if self.min_choices < 0 {
            return Err(invalid_field(
                "minChoices",
                "`minChoices` is 0 or more.".to_owned(),
            ));
        }
        if self.max_choices < 1 {
            return Err(invalid_field(
                "maxChoices",
                "`maxChoices` is 1 or more.".to_owned(),
            ));
        }
        if self.min_choices > self.max_choices {
            return Err(ApiError::MinChoicesAboveMax.into());
        }
        if self.options.len() > OPTIONS_MAX {
            return Err(invalid_field(
                "options",
                format!("`options` holds at most {OPTIONS_MAX} options."),
            ));
        }
        let mut seen_ids = HashSet::new();
        let options = self
            .options
            .into_iter()
            .enumerate()
            .map(|(position, option)| option_fields(position, option, &mut seen_ids))
            .collect::<Result<Vec<_>, _>>()?;
        let active = options.iter().filter(|option| option.is_active).count();
        let needed = usize::try_from(self.min_choices.max(1)).unwrap_or(usize::MAX);
        if self.is_active && active < needed {
            return Err(ApiError::TooFewActiveOptions.into());
        }
        Ok(Fields {
            name,
            min_choices: self.min_choices,
            max_choices: self.max_choices,
            is_active: self.is_active,
            options,
        })
    }
}

fn states_json(states: &[OptionState]) -> Vec<Value> {
    states
        .iter()
        .map(|state| {
            json!({
                "id": state.id.to_string(),
                "name": state.name,
                "priceDelta": state.price_delta,
                "isActive": state.is_active,
                "ingredientDeltas": quantity::lines_json(&state.deltas),
            })
        })
        .collect()
}

impl Fields {
    // The one form of the values of a new group, which the hash of a create and the audit entry of
    // its `after` both use. An option that came without an id has none here, so it is told apart by
    // its place, and the hash of such a create stays what it was before an option could have one.
    fn values(&self) -> Value {
        let options: Vec<Value> = self
            .options
            .iter()
            .map(|option| {
                let mut values = json!({
                    "name": option.name,
                    "priceDelta": option.price_delta,
                    "isActive": option.is_active,
                    "ingredientDeltas": quantity::lines_json(&option.deltas),
                });
                if let Some(id) = option.id {
                    values["id"] = json!(id.to_string());
                }
                values
            })
            .collect();
        json!({
            "name": self.name,
            "minChoices": self.min_choices,
            "maxChoices": self.max_choices,
            "isActive": self.is_active,
            "options": options,
        })
    }

    // The options of the body come first, in its order, and the options it leaves out follow in
    // their old order, archived, so the positions stay dense and an option is never deleted.
    fn drafts(&self, stored: &[OptionState]) -> Vec<Draft> {
        let mut drafts: Vec<Draft> = self
            .options
            .iter()
            .map(|option| Draft {
                id: option.id,
                name: option.name.clone(),
                price_delta: option.price_delta,
                is_active: option.is_active,
                position: 0,
                deltas: option.deltas.clone(),
            })
            .collect();
        let kept: HashSet<Uuid> = drafts.iter().filter_map(|draft| draft.id).collect();
        drafts.extend(
            stored
                .iter()
                .filter(|old| !kept.contains(&old.id))
                .map(|old| Draft {
                    id: Some(old.id),
                    name: old.name.clone(),
                    price_delta: old.price_delta,
                    is_active: false,
                    position: 0,
                    deltas: old.deltas.clone(),
                }),
        );
        for (position, draft) in drafts.iter_mut().enumerate() {
            draft.position = position as i32;
        }
        drafts
    }
}

// Names the first ingredient that is not one, by its position in the body. One that the group
// holds passes, so a body that a client read back does not fail on it.
async fn check_ingredients(
    tx: &TenantTx,
    options: &[OptionFields],
    held: &HashSet<Uuid>,
) -> Result<(), Response> {
    let wanted: Vec<Uuid> = options
        .iter()
        .flat_map(|option| option.deltas_as_sent.iter().map(|(id, _)| *id))
        .collect();
    let found = ingredients_among(tx, &wanted).await?;
    for (position, option) in options.iter().enumerate() {
        for (index, (ingredient_id, _)) in option.deltas_as_sent.iter().enumerate() {
            if !found.contains(ingredient_id) && !held.contains(ingredient_id) {
                return Err(
                    ApiError::CatalogueReferenceMissing.into_response_in_field(format!(
                        "options.{position}.ingredientDeltas.{index}.ingredientId"
                    )),
                );
            }
        }
    }
    Ok(())
}

async fn write_deltas(
    tx: &TenantTx,
    option_id: Uuid,
    deltas: &[(Uuid, i64)],
) -> Result<(), ApiError> {
    if deltas.is_empty() {
        return Ok(());
    }
    modifier_option_ingredient::Entity::insert_many(deltas.iter().map(
        |&(ingredient_id, milli)| modifier_option_ingredient::ActiveModel {
            tenant_id: Set(tx.tenant_id()),
            option_id: Set(option_id),
            ingredient_id: Set(ingredient_id),
            quantity_milli: Set(milli),
        },
    ))
    .exec(tx)
    .await
    .map_err(database_error)?;
    Ok(())
}

// The ids of the options of a tenant are one set, so an `id` that the group does not have can still
// be taken by another group. The key says so, which holds for two requests at once too. A new option
// comes from the body, so its position is its place there.
fn insert_error(error: DbErr, position: i32) -> Response {
    if constraint(&error).as_deref() == Some(OPTION_KEY) {
        ApiError::IdConflict.into_response_in_field(format!("options.{position}.id"))
    } else {
        database_error(error).into()
    }
}

// Writes what differs between the stored options and the drafts, and returns the options as they
// are now, in display order. A group that was just created has no stored option.
async fn write_options(
    tx: &TenantTx,
    group_id: Uuid,
    drafts: Vec<Draft>,
    stored: &HashMap<Uuid, &OptionState>,
) -> Result<Vec<OptionState>, Response> {
    let mut states = Vec::with_capacity(drafts.len());
    for draft in drafts {
        let id = match draft.id.and_then(|id| stored.get(&id)) {
            None => {
                let row = modifier_option::ActiveModel {
                    tenant_id: Set(tx.tenant_id()),
                    id: draft.id.map_or(NotSet, Set),
                    group_id: Set(group_id),
                    name: Set(draft.name.clone()),
                    price_delta: Set(draft.price_delta),
                    is_active: Set(draft.is_active),
                    position: Set(draft.position),
                }
                .insert(tx)
                .await
                .map_err(|error| insert_error(error, draft.position))?;
                write_deltas(tx, row.id, &draft.deltas).await?;
                row.id
            }
            Some(old) => {
                if !draft.is_the_row_of(old) {
                    modifier_option::ActiveModel {
                        tenant_id: Unchanged(tx.tenant_id()),
                        id: Unchanged(old.id),
                        name: Set(draft.name.clone()),
                        price_delta: Set(draft.price_delta),
                        is_active: Set(draft.is_active),
                        position: Set(draft.position),
                        ..Default::default()
                    }
                    .update(tx)
                    .await
                    .map_err(database_error)?;
                }
                if draft.deltas != old.deltas {
                    modifier_option_ingredient::Entity::delete_many()
                        .filter(modifier_option_ingredient::Column::OptionId.eq(old.id))
                        .exec(tx)
                        .await
                        .map_err(database_error)?;
                    write_deltas(tx, old.id, &draft.deltas).await?;
                }
                old.id
            }
        };
        states.push(draft.into_state(id));
    }
    Ok(states)
}

// What a till has to be told about an option. A till holds the options that are on in a group that
// is on, so an option is `upsert` where it is visible after the write and `delete` where it was
// visible before and is not now. An option that was and is out of sight, and one that did not
// change, tell it nothing.
fn option_action(
    group_was_on: bool,
    group_is_on: bool,
    before: Option<&OptionState>,
    after: &OptionState,
) -> Option<SyncChangeAction> {
    let was_visible = group_was_on && before.is_some_and(|old| old.is_active);
    let is_visible = group_is_on && after.is_active;
    let changed = before != Some(after);
    if (was_visible || is_visible) && (changed || was_visible != is_visible) {
        Some(if is_visible {
            SyncChangeAction::Upsert
        } else {
            SyncChangeAction::Delete
        })
    } else {
        None
    }
}

// The stamps of a write, the group first and then each option in display order. The group is told
// when it was or is on and one of its own fields changed.
fn stamps(
    group_id: Uuid,
    group_was_on: bool,
    group_is_on: bool,
    group_changed: bool,
    stored: &HashMap<Uuid, &OptionState>,
    states: &[OptionState],
) -> Vec<(SyncEntityType, Uuid, SyncChangeAction)> {
    let mut records = Vec::new();
    if (group_was_on || group_is_on) && group_changed {
        let action = if group_is_on {
            SyncChangeAction::Upsert
        } else {
            SyncChangeAction::Delete
        };
        records.push((SyncEntityType::ModifierGroup, group_id, action));
    }
    for state in states {
        let before = stored.get(&state.id).copied();
        if let Some(action) = option_action(group_was_on, group_is_on, before, state) {
            records.push((SyncEntityType::Modifier, state.id, action));
        }
    }
    records
}

#[utoipa::path(
    get,
    path = "/modifier-groups",
    operation_id = "listModifierGroups",
    tag = super::CATALOGUE_TAG,
    summary = "List the modifier groups of the tenant",
    description = "Returns one page of the modifier groups of the tenant with their options, the archived ones included unless `isActive` says otherwise. It needs `catalogue.view`. Every group lists all its options, the archived ones too, in display order. The order of the groups is `sort`, then `id`. A cashier device calls it for its staff member. The groups that it sells with come in its pull.",
    params(ModifierGroupListQuery, StaffPrincipal),
    security(("session" = []), ("device" = [])),
    responses(
        (status = OK, description = "A page of modifier groups.", body = ModifierGroupListBody),
        (status = BAD_REQUEST, response = inline(InvalidQueryRequest)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(StaffReadRefused)),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn list_modifier_groups(
    principal: StaffPrincipal,
    State(database): State<Database>,
    query: Result<ApiQuery<ModifierGroupListQuery>, Response>,
) -> Result<Json<ModifierGroupListBody>, Response> {
    principal.require(Permission::CatalogueView)?;
    let ApiQuery(query) = query?;
    let paging = Paging::new(query.page, query.page_size)?;
    let sort = SortBy::parse(
        query.sort.as_deref(),
        ("name", modifier_group::Column::Name),
        &[],
    )?;
    let mut select = modifier_group::Entity::find();
    if let Some(is_active) = query.is_active {
        select = select.filter(modifier_group::Column::IsActive.eq(is_active));
    }
    let select = sort.apply(select, &[modifier_group::Column::Id]);

    let tx = TenantTx::begin(&database, principal.person_for_read().tenant_id)
        .await
        .map_err(database_error)?;
    let (rows, total) = paging.fetch(&tx, select).await?;
    let ids: Vec<Uuid> = rows.iter().map(|row| row.id).collect();
    let mut options = options_of(&tx, &ids).await?;
    tx.commit().await.map_err(database_error)?;
    let groups = rows
        .into_iter()
        .map(|row| {
            let states = options.remove(&row.id).unwrap_or_default();
            ModifierGroup::new(row, &states)
        })
        .collect();
    Ok(Json(ModifierGroupListBody::new(groups, paging.meta(total))))
}

#[utoipa::path(
    post,
    path = "/modifier-groups",
    operation_id = "createModifierGroup",
    tag = super::CATALOGUE_TAG,
    summary = "Create a modifier group",
    description = "Creates a modifier group with its options. The client makes the `id` of the group and of each option, and the server makes one for an option that comes without it. An option `id` that another group of the tenant has answers 409 `E-100009`, and one that the body repeats answers 400 `E-100005`, both on the field of that `id`, such as `options.0.id`. It needs `catalogue.manage`, and a person who works in some outlets only gets 403 `E-180002`, because a group applies in every outlet. A cashier device calls it for its staff member. `minChoices` above `maxChoices` answers 400 `E-210012` on `minChoices`. An active group needs at least as many active options as the larger of `minChoices` and 1, or it answers 400 `E-210013` on `options`. An option that names an ingredient twice answers 400 `E-210014`, and one that names an item that does not exist or is not an ingredient answers 400 `E-210007`, both on the field of the ingredient. A group is offered on an item through `modifierGroupIds` of the item, and a group on no item is allowed. A group that is on reaches the tills at their next pull with its active options, and one that is created archived reaches none. A repeat of the same `id` with the same values, the ids of the options included, answers 200 with the group as it is now and changes nothing, and the same `id` with other values answers 409 `E-100009`. The write is recorded as `modifier_group.create`.",
    params(StaffPrincipal),
    request_body(
        content = ModifierGroupCreate,
        description = "The new modifier group with its options.",
        example = json!({
            "id": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d01",
            "name": "Size",
            "minChoices": 1,
            "maxChoices": 1,
            "isActive": true,
            "options": [option_input_example()],
        }),
    ),
    security(("session" = [], "csrf" = []), ("device" = [])),
    responses(
        (status = CREATED, description = "The group is created.", body = ModifierGroupBody),
        (status = OK, description = "The `id` and the values repeat an earlier create, so the stored group is returned and nothing changed.", body = ModifierGroupBody),
        (status = BAD_REQUEST, response = inline(CreateModifierGroupInvalid)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(StaffTenantWriteRefused)),
        (status = CONFLICT, response = inline(CreateModifierGroupConflict)),
        (status = PAYLOAD_TOO_LARGE, response = PayloadTooLarge),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn create_modifier_group(
    principal: StaffPrincipal,
    State(database): State<Database>,
    body: Result<ApiJson<ModifierGroupCreate>, Response>,
) -> Result<(StatusCode, Json<ModifierGroupBody>), Response> {
    principal.require(Permission::CatalogueManage)?;
    let ApiJson(body) = body?;
    let id = body_uuid(&body.id, "id")?;
    let fields = ModifierGroupInput::from(body).check()?;

    let (tx, person) = principal
        .begin_tenant_write(&database, Permission::CatalogueManage)
        .await?;
    ensure_writable(&tx).await?;
    let values = fields.values();
    let hash = create::hash(&values);
    // A repeat is answered before the ingredients are read, so it stays a repeat when an
    // ingredient has changed since.
    let (status, group) = match create::find::<modifier_group::Entity>(&tx, id, &hash).await? {
        Some(stored) => {
            let options = options_of_group_id(&tx, id).await?;
            (StatusCode::OK, ModifierGroup::new(stored, &options))
        }
        None => {
            check_ingredients(&tx, &fields.options, &HashSet::new()).await?;
            let row = modifier_group::ActiveModel {
                tenant_id: Set(tx.tenant_id()),
                id: Set(id),
                name: Set(fields.name.clone()),
                min_choices: Set(fields.min_choices),
                max_choices: Set(fields.max_choices),
                is_active: Set(fields.is_active),
                create_hash: Set(hash.clone()),
                ..Default::default()
            };
            match create::insert::<modifier_group::Entity>(&tx, id, row, &hash).await? {
                Created::New(row) => {
                    let states =
                        write_options(&tx, id, fields.drafts(&[]), &HashMap::new()).await?;
                    audit::record(
                        &tx,
                        person.actor(),
                        "modifier_group.create",
                        "modifier_group",
                        id,
                        None,
                        Some(values),
                    )
                    .await
                    .map_err(database_error)?;
                    // A group that is archived is in no copy of a device. The stamp is the last
                    // statement.
                    let records = stamps(id, false, row.is_active, true, &HashMap::new(), &states);
                    stamp_tenant_wide_many(&tx, &records)
                        .await
                        .map_err(database_error)?;
                    (StatusCode::CREATED, ModifierGroup::new(row, &states))
                }
                Created::Repeat(row) => {
                    let options = options_of_group_id(&tx, id).await?;
                    (StatusCode::OK, ModifierGroup::new(row, &options))
                }
            }
        }
    };
    tx.commit().await.map_err(database_error)?;
    Ok((status, Json(ModifierGroupBody::new(group, Meta::default()))))
}

#[utoipa::path(
    get,
    path = "/modifier-groups/{modifierGroupId}",
    operation_id = "getModifierGroup",
    tag = super::CATALOGUE_TAG,
    summary = "Get a modifier group",
    description = "Returns one modifier group with all its options, whether the group is on or archived. It needs `catalogue.view`. A group that does not exist, or belongs to another tenant, answers 404 `E-210015`. A cashier device calls it for its staff member.",
    params(
        ("modifierGroupId" = String, Path, format = "uuid", description = "The modifier group.", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d01"),
        StaffPrincipal,
    ),
    security(("session" = []), ("device" = [])),
    responses(
        (status = OK, description = "The modifier group.", body = ModifierGroupBody),
        (status = BAD_REQUEST, response = inline(InvalidQueryRequest)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(StaffReadRefused)),
        (status = NOT_FOUND, response = inline(ModifierGroupMissing)),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn get_modifier_group(
    principal: StaffPrincipal,
    State(database): State<Database>,
    Path(group_id): Path<String>,
) -> Result<Json<ModifierGroupBody>, Response> {
    principal.require(Permission::CatalogueView)?;
    let group_id = path_uuid(&group_id, "modifierGroupId")?;
    let tx = TenantTx::begin(&database, principal.person_for_read().tenant_id)
        .await
        .map_err(database_error)?;
    let row = create::find_locked::<modifier_group::Entity>(
        &tx,
        group_id,
        false,
        ApiError::ModifierGroupNotFound,
    )
    .await?;
    let options = options_of_group_id(&tx, group_id).await?;
    tx.commit().await.map_err(database_error)?;
    Ok(Json(ModifierGroupBody::new(
        ModifierGroup::new(row, &options),
        Meta::default(),
    )))
}

#[utoipa::path(
    put,
    path = "/modifier-groups/{modifierGroupId}",
    operation_id = "updateModifierGroup",
    tag = super::CATALOGUE_TAG,
    summary = "Replace a modifier group and its options",
    description = "Replaces the group and its list of options: every field of the body is needed. An option whose `id` the group has is kept and changed. Any other one is created, and the server makes its `id` when the body has none. An existing option that the list leaves out is archived, never deleted, because past sales name it. The options of the body come first in its order, and the archived ones follow in their old order. The list of `ingredientDeltas` of an option replaces its old one. There is no delete: a manager sets `isActive` to false. It needs `catalogue.manage`, and a person who works in some outlets only gets 403 `E-180002`, because a group applies in every outlet. A cashier device calls it for its staff member. The checks of `createModifierGroup` apply. A repeat finds the options by the ids that the client made and creates none, but it writes the values of its body again, also over a change that came in between. An ingredient that an option of the group already names is accepted after it stops being an ingredient. An unknown group answers 404 `E-210015`. A change reaches the tills at their next pull: a group or an option that is archived leaves them, and one that is turned on again returns. A change of an ingredient amount applies to sales made after a till pulls it, and a sale line keeps the amounts it used. A body that changes nothing records no audit entry. The write is recorded as `modifier_group.update`, with the changed fields of the group and, when an option changed, the whole list of options before and after.",
    params(
        ("modifierGroupId" = String, Path, format = "uuid", description = "The modifier group.", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d01"),
        StaffPrincipal,
    ),
    request_body(
        content = ModifierGroupInput,
        description = "The whole group with its options.",
        example = json!({
            "name": "Cup size",
            "minChoices": 1,
            "maxChoices": 1,
            "isActive": true,
            "options": [option_input_example()],
        }),
    ),
    security(("session" = [], "csrf" = []), ("device" = [])),
    responses(
        (status = OK, description = "The modifier group after the change.", body = ModifierGroupBody),
        (status = BAD_REQUEST, response = inline(UpdateModifierGroupInvalid)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(StaffTenantWriteRefused)),
        (status = NOT_FOUND, response = inline(ModifierGroupMissing)),
        (status = CONFLICT, response = inline(UpdateModifierGroupConflict)),
        (status = PAYLOAD_TOO_LARGE, response = PayloadTooLarge),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn update_modifier_group(
    principal: StaffPrincipal,
    State(database): State<Database>,
    Path(group_id): Path<String>,
    body: Result<ApiJson<ModifierGroupInput>, Response>,
) -> Result<Json<ModifierGroupBody>, Response> {
    principal.require(Permission::CatalogueManage)?;
    let ApiJson(body) = body?;
    let group_id = path_uuid(&group_id, "modifierGroupId")?;
    let fields = body.check()?;

    let (tx, person) = principal
        .begin_tenant_write(&database, Permission::CatalogueManage)
        .await?;
    ensure_writable(&tx).await?;
    let row = create::find_locked::<modifier_group::Entity>(
        &tx,
        group_id,
        true,
        ApiError::ModifierGroupNotFound,
    )
    .await?;
    let before = options_of_group_id(&tx, group_id).await?;
    let held: HashSet<Uuid> = before
        .iter()
        .flat_map(|option| option.deltas.iter().map(|(id, _)| *id))
        .collect();
    check_ingredients(&tx, &fields.options, &held).await?;

    let stored: HashMap<Uuid, &OptionState> =
        before.iter().map(|option| (option.id, option)).collect();
    let drafts = fields.drafts(&before);
    let options_changed = drafts.iter().any(|draft| {
        let old = draft.id.and_then(|id| stored.get(&id));
        old.is_none_or(|old| !draft.is_the_row_of(old) || draft.deltas != old.deltas)
    });
    let was_on = row.is_active;
    let mut changes = Changes::default();
    let mut active = row.clone().into_active_model();
    if fields.name != row.name {
        changes.record("name", row.name.clone(), fields.name.clone());
        active.name = Set(fields.name.clone());
    }
    if fields.min_choices != row.min_choices {
        changes.record("minChoices", row.min_choices, fields.min_choices);
        active.min_choices = Set(fields.min_choices);
    }
    if fields.max_choices != row.max_choices {
        changes.record("maxChoices", row.max_choices, fields.max_choices);
        active.max_choices = Set(fields.max_choices);
    }
    if fields.is_active != row.is_active {
        changes.record("isActive", row.is_active, fields.is_active);
        active.is_active = Set(fields.is_active);
    }

    let group = if changes.is_empty() && !options_changed {
        ModifierGroup::new(row, &before)
    } else {
        let group_changed = active.is_changed();
        let updated = if group_changed {
            active.update(&tx).await.map_err(database_error)?
        } else {
            row
        };
        let states = write_options(&tx, group_id, drafts, &stored).await?;
        if options_changed {
            changes.record(
                "options",
                Value::Array(states_json(&before)),
                Value::Array(states_json(&states)),
            );
        }
        changes
            .write(
                &tx,
                person.actor(),
                "modifier_group.update",
                "modifier_group",
                group_id,
            )
            .await
            .map_err(database_error)?;
        // The stamp is the last statement.
        let records = stamps(
            group_id,
            was_on,
            updated.is_active,
            group_changed,
            &stored,
            &states,
        );
        stamp_tenant_wide_many(&tx, &records)
            .await
            .map_err(database_error)?;
        ModifierGroup::new(updated, &states)
    };
    tx.commit().await.map_err(database_error)?;
    Ok(Json(ModifierGroupBody::new(group, Meta::default())))
}
