use axum::{
    Json,
    extract::{Path, State},
    response::Response,
};
use sea_orm::{ActiveModelTrait, EntityTrait, IntoActiveModel, Set, prelude::Uuid};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use utoipa::{
    ToSchema,
    openapi::{ObjectBuilder, Schema, Type, schema::SchemaType},
};

use super::{
    envelope::{Meta, object_result, success_body},
    error::{
        ApiError, DatabaseUnavailable, Internal, InvalidQueryRequest, NotSignedIn, PayloadTooLarge,
        database_error, invalid_field, response_examples,
    },
    fields::path_uuid,
    json::ApiJson,
    outlets::{
        OutletMissing, StaffOutletReadRefused, StaffOutletWriteRefused, UpdateOutletConflict,
        find_in_scope,
    },
    principal::StaffPrincipal,
    read_only::ensure_writable,
    subscription::utc_text,
    sync::change::{SyncChangeAction, stamp_outlet},
};
use crate::{
    audit::Changes,
    db::{Database, TenantTx, entity::receipt_settings},
    display_name,
    permission::Permission,
};

const TEXT_MAX: usize = 300;

/// The width of the paper roll of a counter printer.
///
/// - `mm58`: a 58 mm roll.
/// - `mm80`: an 80 mm roll.
// The value is also the `paper_width` column of `receipt_settings` and of `device_printer`.
#[derive(Clone, Copy, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[schema(examples("mm58"))]
pub(super) enum PaperWidth {
    Mm58,
    Mm80,
}

impl PaperWidth {
    const ALL: [Self; 2] = [Self::Mm58, Self::Mm80];

    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Mm58 => "mm58",
            Self::Mm80 => "mm80",
        }
    }

    // The tables allow no other value, so an unknown one is a bug.
    pub(super) fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|width| width.name() == name)
    }
}

// The derive gives an optional inline enum neither its description nor its example, and null is a
// value of the enum, so the schema of a paper width that can be null is built here.
pub(super) fn nullable_paper_width(description: &'static str, example: &'static str) -> Schema {
    ObjectBuilder::new()
        .schema_type(SchemaType::from_iter([Type::String, Type::Null]))
        .enum_values(Some(
            PaperWidth::ALL
                .map(|width| Value::from(width.name()))
                .into_iter()
                .chain([Value::Null]),
        ))
        .description(Some(description))
        .examples([example])
        .into()
}

/// The receipt and order ticket settings of one outlet.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct ReceiptSettings {
    /// The outlet.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca0")
    )]
    outlet_id: String,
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
    /// Whether the order ticket prints as a second slip after the receipt. A new outlet prints it.
    #[schema(examples(true))]
    order_ticket_enabled: bool,
    /// When the settings of the outlet last changed.
    #[schema(format = DateTime, examples("2026-12-20T09:00:00.000Z"))]
    updated_at: String,
}

fn receipt_settings_example() -> serde_json::Value {
    json!({
        "outletId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca0",
        "headerText": "Warung Bu Siti\nJl. Pahlawan No. 12",
        "footerText": "Terima kasih",
        "paperWidth": "mm58",
        "orderTicketEnabled": true,
        "updatedAt": "2026-12-20T09:00:00.000Z",
    })
}

success_body!(
    pub(super) ReceiptSettingsBody,
    "Body of a successful response that returns the receipt settings of one outlet.",
    ReceiptSettings,
    object_result(
        ReceiptSettings::name(),
        "The receipt settings of the outlet.",
        receipt_settings_example()
    )
);

/// Request body of `updateOutletReceiptSettings`. It replaces the whole record, so every key must be present.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct ReceiptSettingsUpdate {
    /// Text printed above the receipt body: 1 to 300 characters, line breaks allowed and no other control character. Null prints nothing. An empty text is refused.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schema(
        required = true,
        min_length = 1,
        max_length = 300,
        examples("Warung Bu Siti\nJl. Pahlawan No. 12")
    )]
    header_text: Option<String>,
    /// Text printed below the receipt body, with the rules of `headerText`.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schema(
        required = true,
        min_length = 1,
        max_length = 300,
        examples("Terima kasih")
    )]
    footer_text: Option<String>,
    #[schema(inline)]
    paper_width: PaperWidth,
    /// Whether the order ticket prints as a second slip after the receipt. False stops the second slip and changes no order number.
    #[schema(examples(false))]
    order_ticket_enabled: bool,
}

response_examples!(
    UpdateReceiptSettingsInvalid,
    "The body is not valid JSON, does not match the schema, or breaks a rule of one field (`E-100005`, which names the field), or a path parameter is malformed (`E-100008`).",
    [
        ("invalidBody", "The body is refused.", ApiError::InvalidBody),
        (
            "invalidPath",
            "A path parameter is malformed.",
            ApiError::InvalidQuery
        ),
    ]
);

impl TryFrom<receipt_settings::Model> for ReceiptSettings {
    type Error = ApiError;

    fn try_from(row: receipt_settings::Model) -> Result<Self, ApiError> {
        let paper_width = paper_width_of(&row)?;
        Ok(Self {
            outlet_id: row.outlet_id.to_string(),
            header_text: row.header_text,
            footer_text: row.footer_text,
            paper_width,
            order_ticket_enabled: row.order_ticket_enabled,
            updated_at: utc_text(row.updated_at),
        })
    }
}

pub(super) fn paper_width_of(row: &receipt_settings::Model) -> Result<PaperWidth, ApiError> {
    PaperWidth::from_name(&row.paper_width).ok_or_else(|| {
        tracing::error!(outlet_id = %row.outlet_id, "the outlet has an unknown paper width");
        ApiError::Internal
    })
}

// Every API path that makes an outlet also makes this row, so a missing one is a bug.
pub(super) async fn outlet_row(
    tx: &TenantTx,
    outlet_id: Uuid,
) -> Result<receipt_settings::Model, ApiError> {
    receipt_settings::Entity::find_by_id((tx.tenant_id(), outlet_id))
        .one(tx)
        .await
        .map_err(database_error)?
        .ok_or_else(|| {
            tracing::error!(%outlet_id, "the outlet has no receipt settings");
            ApiError::Internal
        })
}

/// Gives a new outlet its receipt settings, which the column defaults fill. No tenant-wide row
/// feeds them, so nothing is read first.
pub(super) async fn start_outlet(tx: &TenantTx, outlet_id: Uuid) -> Result<(), ApiError> {
    receipt_settings::Entity::insert(receipt_settings::ActiveModel {
        tenant_id: Set(tx.tenant_id()),
        outlet_id: Set(outlet_id),
        ..Default::default()
    })
    .exec_without_returning(tx)
    .await
    .map_err(database_error)?;
    Ok(())
}

// A receipt text may hold line breaks, which `display_text` refuses, so it has its own check. The
// separators of a line and a paragraph count as control characters, as they do for a name.
fn receipt_text(raw: Option<String>, field: &'static str) -> Result<Option<String>, Response> {
    let Some(text) = raw else {
        return Ok(None);
    };
    let valid = (1..=TEXT_MAX).contains(&text.chars().count())
        && !text
            .chars()
            .any(|c| display_name::is_control(c) && c != '\n');
    if valid {
        Ok(Some(text))
    } else {
        Err(invalid_field(
            field,
            format!(
                "`{field}` is null, or 1 to {TEXT_MAX} characters with line breaks and no other control character."
            ),
        ))
    }
}

#[utoipa::path(
    get,
    path = "/outlets/{outletId}/receipt-settings",
    operation_id = "getOutletReceiptSettings",
    tag = super::RECEIPT_SETTINGS_TAG,
    summary = "Get the receipt settings of an outlet",
    description = "Returns the header, the footer, the paper width and the order ticket switch of one outlet. A new outlet has no header and no footer, paper `mm58` and the order ticket on. It needs `selling-settings.view`, and the outlet must be one the user works in. An archived outlet is returned as well. An outlet that exists but is not among the outlets the user works in answers 403 `E-180002`, and an unknown outlet, or one of another tenant, answers 404 `E-180001`. A cashier device calls it for its staff member, in its own outlet only.",
    params(
        ("outletId" = String, Path, format = "uuid", description = "The outlet.", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca0"),
        StaffPrincipal,
    ),
    security(("session" = []), ("device" = [])),
    responses(
        (status = OK, description = "The receipt settings of the outlet.", body = ReceiptSettingsBody),
        (status = BAD_REQUEST, response = inline(InvalidQueryRequest)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(StaffOutletReadRefused)),
        (status = NOT_FOUND, response = inline(OutletMissing)),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn get_outlet_receipt_settings(
    principal: StaffPrincipal,
    State(database): State<Database>,
    Path(outlet_id): Path<String>,
) -> Result<Json<ReceiptSettingsBody>, Response> {
    principal.require(Permission::SellingSettingsView)?;
    let outlet_id = path_uuid(&outlet_id, "outletId")?;
    let person = principal.person_for_read();
    let tx = TenantTx::begin(&database, person.tenant_id)
        .await
        .map_err(database_error)?;
    find_in_scope(&tx, person, outlet_id, false).await?;
    let row = outlet_row(&tx, outlet_id).await?;
    tx.commit().await.map_err(database_error)?;
    Ok(Json(ReceiptSettingsBody::new(
        row.try_into()?,
        Meta::default(),
    )))
}

#[utoipa::path(
    put,
    path = "/outlets/{outletId}/receipt-settings",
    operation_id = "updateOutletReceiptSettings",
    tag = super::RECEIPT_SETTINGS_TAG,
    summary = "Replace the receipt settings of an outlet",
    description = "Replaces the header, the footer, the paper width and the order ticket switch of one outlet, so the body names all four. A text that is not null is 1 to 300 characters, with line breaks allowed and no other control character, and an empty text answers 400 `E-100005` on that field: null is how to print nothing. It needs `receipt-settings.manage`, and the outlet must be one the user works in. An archived outlet answers 409 `E-180004`. The change reaches the tills of the outlet at their next pull. Turning the order ticket off stops the second slip and does not touch the daily order number of an order. A body that changes nothing records no audit entry. A cashier device calls it for its staff member, in its own outlet only. The write is recorded as `receipt_settings.update`, with the changed fields only.",
    params(
        ("outletId" = String, Path, format = "uuid", description = "The outlet.", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca0"),
        StaffPrincipal,
    ),
    request_body(
        content = ReceiptSettingsUpdate,
        description = "The new receipt settings. Every key is needed.",
        example = json!({
            "headerText": "Warung Bu Siti\nJl. Pahlawan No. 12",
            "footerText": "Terima kasih",
            "paperWidth": "mm58",
            "orderTicketEnabled": true,
        }),
    ),
    security(("session" = [], "csrf" = []), ("device" = [])),
    responses(
        (status = OK, description = "The receipt settings of the outlet after the change.", body = ReceiptSettingsBody),
        (status = BAD_REQUEST, response = inline(UpdateReceiptSettingsInvalid)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(StaffOutletWriteRefused)),
        (status = NOT_FOUND, response = inline(OutletMissing)),
        (status = CONFLICT, response = inline(UpdateOutletConflict)),
        (status = PAYLOAD_TOO_LARGE, response = PayloadTooLarge),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn update_outlet_receipt_settings(
    principal: StaffPrincipal,
    State(database): State<Database>,
    Path(outlet_id): Path<String>,
    body: Result<ApiJson<ReceiptSettingsUpdate>, Response>,
) -> Result<Json<ReceiptSettingsBody>, Response> {
    principal.require(Permission::ReceiptSettingsManage)?;
    let ApiJson(body) = body?;
    let outlet_id = path_uuid(&outlet_id, "outletId")?;
    let header_text = receipt_text(body.header_text, "headerText")?;
    let footer_text = receipt_text(body.footer_text, "footerText")?;

    let (tx, person) = principal
        .begin_write(&database, Permission::ReceiptSettingsManage)
        .await?;
    ensure_writable(&tx).await?;
    let outlet = find_in_scope(&tx, &person, outlet_id, true).await?;
    if outlet.archived_at.is_some() {
        return Err(ApiError::OutletArchived.into());
    }
    let row = outlet_row(&tx, outlet_id).await?;

    let mut changes = Changes::default();
    let mut active = row.clone().into_active_model();
    if header_text != row.header_text {
        changes.record("headerText", row.header_text.clone(), header_text.clone());
        active.header_text = Set(header_text);
    }
    if footer_text != row.footer_text {
        changes.record("footerText", row.footer_text.clone(), footer_text.clone());
        active.footer_text = Set(footer_text);
    }
    if body.paper_width.name() != row.paper_width {
        changes.record(
            "paperWidth",
            row.paper_width.clone(),
            body.paper_width.name(),
        );
        active.paper_width = Set(body.paper_width.name().to_owned());
    }
    if body.order_ticket_enabled != row.order_ticket_enabled {
        changes.record(
            "orderTicketEnabled",
            row.order_ticket_enabled,
            body.order_ticket_enabled,
        );
        active.order_ticket_enabled = Set(body.order_ticket_enabled);
    }

    let settings = if changes.is_empty() {
        row
    } else {
        let updated = active.update(&tx).await.map_err(database_error)?;
        changes
            .write(
                &tx,
                person.actor(),
                "receipt_settings.update",
                "receipt_settings",
                outlet_id,
            )
            .await
            .map_err(database_error)?;
        // The stamp is the last statement.
        stamp_outlet(&tx, outlet_id, SyncChangeAction::Upsert)
            .await
            .map_err(database_error)?;
        updated
    };
    tx.commit().await.map_err(database_error)?;
    Ok(Json(ReceiptSettingsBody::new(
        settings.try_into()?,
        Meta::default(),
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_text_is_null_or_up_to_300_characters_with_line_breaks() {
        let long = "a".repeat(TEXT_MAX);
        for text in ["a", "Terima kasih\nSampai jumpa", "\n", long.as_str()] {
            assert!(
                receipt_text(Some(text.to_owned()), "headerText").is_ok(),
                "{text:?}"
            );
        }
        assert!(matches!(receipt_text(None, "headerText"), Ok(None)));
    }

    #[test]
    fn a_text_that_is_empty_too_long_or_holds_another_control_character_is_refused() {
        let long = "a".repeat(TEXT_MAX + 1);
        for text in [
            "",
            long.as_str(),
            "a\rb",
            "a\tb",
            "a\0b",
            "a\u{2028}b",
            "a\u{2029}b",
        ] {
            assert!(
                receipt_text(Some(text.to_owned()), "headerText").is_err(),
                "{text:?}"
            );
        }
    }

    #[test]
    fn every_paper_width_is_read_back_by_its_name() {
        for width in PaperWidth::ALL {
            assert_eq!(
                PaperWidth::from_name(width.name()).map(PaperWidth::name),
                Some(width.name())
            );
        }
        assert!(PaperWidth::from_name("mm100").is_none());
    }
}
