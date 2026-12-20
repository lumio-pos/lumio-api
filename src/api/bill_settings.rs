use axum::{
    Json,
    extract::{Path, State},
    response::Response,
};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, EntityTrait, IntoActiveModel, QueryFilter, QuerySelect, Set,
    prelude::Uuid, sea_query::LockType,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use utoipa::ToSchema;

use super::{
    envelope::{Meta, object_result, success_body},
    error::{
        ApiError, DatabaseUnavailable, Internal, InvalidQueryRequest, NotSignedIn, PayloadTooLarge,
        PermissionRefused, database_error, invalid_field, response_examples,
    },
    fields::path_uuid,
    json::ApiJson,
    outlets::{
        OutletMissing, OutletReadRefused, OutletWriteRefused, UpdateOutletConflict, find_in_scope,
    },
    principal::Principal,
    read_only::ensure_writable,
    subscription::utc_text,
    sync::change::{SyncChangeAction, stamp_outlet, stamp_outlets},
};
use crate::{
    audit::{Actor, Changes},
    db::{
        Database, TenantTx,
        entity::{bill_settings, outlet, outlet_bill_settings},
    },
    permission::Permission,
};

// The ceiling of the PBJT rate, in hundredths of a percent: 10 percent.
const MAX_RATE: i16 = 1000;

/// The tenant-wide settings of how a bill is built.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct BillSettings {
    /// PBJT percent, from 0 to 10, with up to two decimals and no trailing zero. `0` applies no PBJT. An outlet that has its own rate uses that one instead.
    #[schema(pattern = "^(0|[1-9][0-9]?)(\\.[0-9]{1,2})?$", examples("10"))]
    pbjt_rate: String,
    /// True when item prices already contain PBJT, false when PBJT is added on top of them. One switch for the tenant: no outlet overrides it. A change does not change any price.
    #[schema(examples(false))]
    is_tax_inclusive: bool,
    /// When the settings last changed.
    #[schema(format = DateTime, examples("2026-12-19T09:00:00.000Z"))]
    updated_at: String,
}

fn bill_settings_example() -> serde_json::Value {
    json!({
        "pbjtRate": "10",
        "isTaxInclusive": false,
        "updatedAt": "2026-12-19T09:00:00.000Z",
    })
}

success_body!(
    pub(super) BillSettingsBody,
    "Body of a successful response that returns the bill settings of the tenant.",
    BillSettings,
    object_result(
        BillSettings::name(),
        "The bill settings of the tenant.",
        bill_settings_example()
    )
);

/// What one outlet changes in the bill settings of the tenant. A null field means the outlet uses the tenant value.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct OutletBillSettings {
    /// The outlet.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca0")
    )]
    outlet_id: String,
    /// PBJT percent of this outlet, written as `pbjtRate` in the bill settings of the tenant. Null means the outlet uses the tenant rate.
    #[schema(
        required = true,
        pattern = "^(0|[1-9][0-9]?)(\\.[0-9]{1,2})?$",
        examples("8.5")
    )]
    pbjt_rate: Option<String>,
    /// When the settings of the outlet last changed.
    #[schema(format = DateTime, examples("2026-12-19T09:00:00.000Z"))]
    updated_at: String,
}

fn outlet_bill_settings_example() -> serde_json::Value {
    json!({
        "outletId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca0",
        "pbjtRate": "8.5",
        "updatedAt": "2026-12-19T09:00:00.000Z",
    })
}

success_body!(
    pub(super) OutletBillSettingsBody,
    "Body of a successful response that returns the bill settings of one outlet.",
    OutletBillSettings,
    object_result(
        OutletBillSettings::name(),
        "What the outlet changes in the bill settings.",
        outlet_bill_settings_example()
    )
);

/// Request body of `updateBillSettings`. A field that is absent or null stays as it is.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct BillSettingsUpdate {
    /// New PBJT percent, from 0 to 10, written with up to two decimals and no sign, such as `10` or `8.5`. A JSON number is refused.
    #[schema(pattern = "^(0|[1-9][0-9]?)(\\.[0-9]{1,2})?$", examples("8.5"))]
    pbjt_rate: Option<String>,
    /// New value of the switch. No item price is rewritten: each stays as typed and is read in the new mode.
    #[schema(examples(true))]
    is_tax_inclusive: Option<bool>,
}

/// Request body of `updateOutletBillSettings`.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct OutletBillSettingsUpdate {
    /// New PBJT percent of the outlet, with the rules of `pbjtRate` in `updateBillSettings`. Null clears it, so the outlet uses the tenant rate. The key must be present.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schema(
        required = true,
        pattern = "^(0|[1-9][0-9]?)(\\.[0-9]{1,2})?$",
        examples("8.5")
    )]
    pbjt_rate: Option<String>,
}

response_examples!(
    BillSettingsInvalid,
    "The body is not valid JSON, does not match the schema, or breaks a rule of one field (`E-100005`, which names the field), or `pbjtRate` is above 10 (`E-140006`).",
    [
        ("invalidBody", "The body is refused.", ApiError::InvalidBody),
        (
            "pbjtRateTooHigh",
            "The rate is above 10.",
            ApiError::PbjtRateTooHigh
        ),
    ]
);

response_examples!(
    OutletBillSettingsInvalid,
    "The body is not valid JSON, does not match the schema, or breaks a rule of one field (`E-100005`, which names the field), a path parameter is malformed (`E-100008`), or `pbjtRate` is above 10 (`E-140006`).",
    [
        ("invalidBody", "The body is refused.", ApiError::InvalidBody),
        (
            "invalidPath",
            "A path parameter is malformed.",
            ApiError::InvalidQuery
        ),
        (
            "pbjtRateTooHigh",
            "The rate is above 10.",
            ApiError::PbjtRateTooHigh
        ),
    ]
);

response_examples!(
    BillSettingsWriteRefused,
    "A request from another site or without a matching CSRF token (`E-110007`), a user who lacks the permission the operation needs (`E-110011`), a user who does not work in all outlets (`E-180002`), or a tenant whose subscription is read-only (`E-100010`).",
    [
        (
            "crossSite",
            "The request comes from another site.",
            ApiError::CrossSiteRequest
        ),
        (
            "permission",
            "The user lacks the permission.",
            ApiError::PermissionDenied
        ),
        (
            "outOfScope",
            "The user does not work in all outlets.",
            ApiError::OutletOutOfScope
        ),
        (
            "readOnly",
            "The tenant is read-only.",
            ApiError::TenantReadOnly
        ),
    ]
);

// The hundredths of a percent that `raw` writes, or none when it is not written as the schema says:
// no sign, no leading zero, one or two digits before the dot, one or two after it.
fn hundredths(raw: &str) -> Option<i16> {
    let (whole, fraction) = match raw.split_once('.') {
        Some((whole, fraction)) => (whole, Some(fraction)),
        None => (raw, None),
    };
    let digits = |text: &str, lengths: std::ops::RangeInclusive<usize>| {
        lengths.contains(&text.len()) && text.bytes().all(|byte| byte.is_ascii_digit())
    };
    if whole != "0" && !(digits(whole, 1..=2) && !whole.starts_with('0')) {
        return None;
    }
    let fraction = match fraction {
        None => 0,
        Some(fraction) if digits(fraction, 1..=2) => {
            // "5" is five tenths, which is 50 hundredths.
            fraction.parse::<i16>().ok()? * if fraction.len() == 1 { 10 } else { 1 }
        }
        Some(_) => return None,
    };
    whole
        .parse::<i16>()
        .ok()?
        .checked_mul(100)?
        .checked_add(fraction)
}

/// The hundredths of a percent in a `pbjtRate` of a body. A rate above 10 is `E-140006`.
fn parse_rate(raw: &str) -> Result<i16, Response> {
    let rate = hundredths(raw).ok_or_else(|| {
        invalid_field(
            "pbjtRate",
            "`pbjtRate` is a percent written with up to two decimals, such as `10` or `8.5`."
                .to_owned(),
        )
    })?;
    if rate > MAX_RATE {
        return Err(ApiError::PbjtRateTooHigh.into());
    }
    Ok(rate)
}

/// A rate as the API writes it: no trailing zero, so 1050 is `10.5` and 1000 is `10`.
pub(super) fn rate_text(hundredths: i16) -> String {
    let (whole, fraction) = (hundredths / 100, hundredths % 100);
    match fraction {
        0 => whole.to_string(),
        fraction if fraction % 10 == 0 => format!("{whole}.{}", fraction / 10),
        fraction => format!("{whole}.{fraction:02}"),
    }
}

impl From<bill_settings::Model> for BillSettings {
    fn from(row: bill_settings::Model) -> Self {
        Self {
            pbjt_rate: rate_text(row.pbjt_rate_bp),
            is_tax_inclusive: row.is_tax_inclusive,
            updated_at: utc_text(row.updated_at),
        }
    }
}

impl From<outlet_bill_settings::Model> for OutletBillSettings {
    fn from(row: outlet_bill_settings::Model) -> Self {
        Self {
            outlet_id: row.outlet_id.to_string(),
            pbjt_rate: row.pbjt_rate_bp.map(rate_text),
            updated_at: utc_text(row.updated_at),
        }
    }
}

// Every API path that makes a tenant or an outlet also makes these rows, so a missing one is a bug.
pub(super) async fn tenant_row(
    tx: &TenantTx,
    lock: Option<LockType>,
) -> Result<bill_settings::Model, ApiError> {
    let mut select = bill_settings::Entity::find_by_id(tx.tenant_id());
    if let Some(lock) = lock {
        select = select.lock(lock);
    }
    select
        .one(tx)
        .await
        .map_err(database_error)?
        .ok_or_else(|| {
            tracing::error!("the tenant has no bill settings");
            ApiError::Internal
        })
}

pub(super) async fn outlet_row(
    tx: &TenantTx,
    outlet_id: Uuid,
) -> Result<outlet_bill_settings::Model, ApiError> {
    outlet_bill_settings::Entity::find_by_id((tx.tenant_id(), outlet_id))
        .one(tx)
        .await
        .map_err(database_error)?
        .ok_or_else(|| {
            tracing::error!(%outlet_id, "the outlet has no bill settings");
            ApiError::Internal
        })
}

/// Gives a new outlet an empty override row. The tenant row is read `FOR SHARE` first: a change of
/// the tenant rate that commits before this transaction waits here and is seen, and one that comes
/// later waits for this transaction and then finds the outlet, so either way the outlet is stamped.
pub(super) async fn start_outlet(tx: &TenantTx, outlet_id: Uuid) -> Result<(), ApiError> {
    tenant_row(tx, Some(LockType::Share)).await?;
    outlet_bill_settings::Entity::insert(outlet_bill_settings::ActiveModel {
        tenant_id: Set(tx.tenant_id()),
        outlet_id: Set(outlet_id),
        ..Default::default()
    })
    .exec_without_returning(tx)
    .await
    .map_err(database_error)?;
    Ok(())
}

#[utoipa::path(
    get,
    path = "/bill-settings",
    operation_id = "getBillSettings",
    tag = super::BILL_SETTINGS_TAG,
    summary = "Get the bill settings of the tenant",
    description = "Returns the PBJT rate of the tenant and the switch that says whether item prices include PBJT. A new tenant has rate `0` and the switch false. It needs `selling-settings.view`.",
    security(("session" = [])),
    responses(
        (status = OK, description = "The bill settings.", body = BillSettingsBody),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(PermissionRefused)),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn get_bill_settings(
    principal: Principal,
    State(database): State<Database>,
) -> Result<Json<BillSettingsBody>, Response> {
    principal.require(Permission::SellingSettingsView)?;
    let tx = TenantTx::begin(&database, principal.session.tenant_id)
        .await
        .map_err(database_error)?;
    let row = tenant_row(&tx, None).await?;
    tx.commit().await.map_err(database_error)?;
    Ok(Json(BillSettingsBody::new(row.into(), Meta::default())))
}

#[utoipa::path(
    patch,
    path = "/bill-settings",
    operation_id = "updateBillSettings",
    tag = super::BILL_SETTINGS_TAG,
    summary = "Change the bill settings of the tenant",
    description = "Changes the fields that the body names and leaves the others. It needs `bill-settings.manage`, and a user who works in some outlets only gets 403 `E-180002`, because a change reaches every outlet. A `pbjtRate` above 10 is refused as `E-140006`. The change reaches the tills at their next pull, and a sale that exists keeps the rate and the mode it was billed with. Changing `isTaxInclusive` changes no item price. A body that changes nothing records no audit entry. The write is recorded as `bill_settings.update`, with the changed fields only.",
    request_body(
        content = BillSettingsUpdate,
        description = "The fields to change.",
        example = json!({"pbjtRate": "8.5", "isTaxInclusive": true}),
    ),
    security(("session" = [], "csrf" = [])),
    responses(
        (status = OK, description = "The bill settings after the change.", body = BillSettingsBody),
        (status = BAD_REQUEST, response = inline(BillSettingsInvalid)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(BillSettingsWriteRefused)),
        (status = PAYLOAD_TOO_LARGE, response = PayloadTooLarge),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn update_bill_settings(
    principal: Principal,
    State(database): State<Database>,
    body: Result<ApiJson<BillSettingsUpdate>, Response>,
) -> Result<Json<BillSettingsBody>, Response> {
    principal.require(Permission::BillSettingsManage)?;
    let ApiJson(body) = body?;
    if !principal.session.has_all_outlets {
        return Err(ApiError::OutletOutOfScope.into());
    }
    let rate = body.pbjt_rate.as_deref().map(parse_rate).transpose()?;

    let tx = TenantTx::begin(&database, principal.session.tenant_id)
        .await
        .map_err(database_error)?;
    ensure_writable(&tx).await?;
    let row = tenant_row(&tx, Some(LockType::NoKeyUpdate)).await?;

    let mut changes = Changes::default();
    let mut active = row.clone().into_active_model();
    if let Some(rate) = rate.filter(|rate| *rate != row.pbjt_rate_bp) {
        changes.record("pbjtRate", rate_text(row.pbjt_rate_bp), rate_text(rate));
        active.pbjt_rate_bp = Set(rate);
    }
    if let Some(switch) = body
        .is_tax_inclusive
        .filter(|switch| *switch != row.is_tax_inclusive)
    {
        changes.record("isTaxInclusive", row.is_tax_inclusive, switch);
        active.is_tax_inclusive = Set(switch);
    }

    let settings = if changes.is_empty() {
        row
    } else {
        let updated = active.update(&tx).await.map_err(database_error)?;
        changes
            .write(
                &tx,
                Actor::Staff(principal.session.staff_id),
                "bill_settings.update",
                "bill_settings",
                tx.tenant_id(),
            )
            .await
            .map_err(database_error)?;
        // Every outlet body holds the tenant values, so each outlet that still exists is stamped.
        // The stamp is the last statement.
        let outlet_ids: Vec<Uuid> = outlet::Entity::find()
            .select_only()
            .column(outlet::Column::Id)
            .filter(outlet::Column::ArchivedAt.is_null())
            .into_tuple()
            .all(&tx)
            .await
            .map_err(database_error)?;
        stamp_outlets(&tx, &outlet_ids)
            .await
            .map_err(database_error)?;
        updated
    };
    tx.commit().await.map_err(database_error)?;
    Ok(Json(BillSettingsBody::new(
        settings.into(),
        Meta::default(),
    )))
}

#[utoipa::path(
    get,
    path = "/outlets/{outletId}/bill-settings",
    operation_id = "getOutletBillSettings",
    tag = super::BILL_SETTINGS_TAG,
    summary = "Get the bill settings of an outlet",
    description = "Returns what the outlet changes in the bill settings of the tenant, with null where it uses the tenant value. It needs `selling-settings.view`, and the outlet must be one the user works in. An archived outlet is returned as well. An outlet that exists but is not among the outlets the user works in answers 403 `E-180002`, and an unknown outlet, or one of another tenant, answers 404 `E-180001`.",
    params(("outletId" = String, Path, format = "uuid", description = "The outlet.", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca0")),
    security(("session" = [])),
    responses(
        (status = OK, description = "The bill settings of the outlet.", body = OutletBillSettingsBody),
        (status = BAD_REQUEST, response = inline(InvalidQueryRequest)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(OutletReadRefused)),
        (status = NOT_FOUND, response = inline(OutletMissing)),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn get_outlet_bill_settings(
    principal: Principal,
    State(database): State<Database>,
    Path(outlet_id): Path<String>,
) -> Result<Json<OutletBillSettingsBody>, Response> {
    principal.require(Permission::SellingSettingsView)?;
    let outlet_id = path_uuid(&outlet_id, "outletId")?;
    let tx = TenantTx::begin(&database, principal.session.tenant_id)
        .await
        .map_err(database_error)?;
    find_in_scope(&tx, &principal.session, outlet_id, false).await?;
    let row = outlet_row(&tx, outlet_id).await?;
    tx.commit().await.map_err(database_error)?;
    Ok(Json(OutletBillSettingsBody::new(
        row.into(),
        Meta::default(),
    )))
}

#[utoipa::path(
    patch,
    path = "/outlets/{outletId}/bill-settings",
    operation_id = "updateOutletBillSettings",
    tag = super::BILL_SETTINGS_TAG,
    summary = "Change the bill settings of an outlet",
    description = "Sets or clears the PBJT rate of one outlet. It needs `bill-settings.manage`, and the outlet must be one the user works in. An archived outlet answers 409 `E-180004`. A `pbjtRate` above 10 is refused as `E-140006`. The switch `isTaxInclusive` has no override: it is the same for every outlet. The change reaches the tills of the outlet at their next pull, and a sale that exists keeps the rate it was billed with. A body that changes nothing records no audit entry. The write is recorded as `outlet_bill_settings.update`, with the changed field only.",
    params(("outletId" = String, Path, format = "uuid", description = "The outlet.", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca0")),
    request_body(
        content = OutletBillSettingsUpdate,
        description = "The new rate of the outlet, or null to clear it.",
        example = json!({"pbjtRate": "8.5"}),
    ),
    security(("session" = [], "csrf" = [])),
    responses(
        (status = OK, description = "The bill settings of the outlet after the change.", body = OutletBillSettingsBody),
        (status = BAD_REQUEST, response = inline(OutletBillSettingsInvalid)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(OutletWriteRefused)),
        (status = NOT_FOUND, response = inline(OutletMissing)),
        (status = CONFLICT, response = inline(UpdateOutletConflict)),
        (status = PAYLOAD_TOO_LARGE, response = PayloadTooLarge),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn update_outlet_bill_settings(
    principal: Principal,
    State(database): State<Database>,
    Path(outlet_id): Path<String>,
    body: Result<ApiJson<OutletBillSettingsUpdate>, Response>,
) -> Result<Json<OutletBillSettingsBody>, Response> {
    principal.require(Permission::BillSettingsManage)?;
    let ApiJson(body) = body?;
    let outlet_id = path_uuid(&outlet_id, "outletId")?;
    let rate = body.pbjt_rate.as_deref().map(parse_rate).transpose()?;

    let tx = TenantTx::begin(&database, principal.session.tenant_id)
        .await
        .map_err(database_error)?;
    ensure_writable(&tx).await?;
    let outlet = find_in_scope(&tx, &principal.session, outlet_id, true).await?;
    if outlet.archived_at.is_some() {
        return Err(ApiError::OutletArchived.into());
    }
    let row = outlet_row(&tx, outlet_id).await?;

    let settings = if rate == row.pbjt_rate_bp {
        row
    } else {
        let mut changes = Changes::default();
        changes.record(
            "pbjtRate",
            row.pbjt_rate_bp.map(rate_text),
            rate.map(rate_text),
        );
        let mut active = row.into_active_model();
        active.pbjt_rate_bp = Set(rate);
        let updated = active.update(&tx).await.map_err(database_error)?;
        changes
            .write(
                &tx,
                Actor::Staff(principal.session.staff_id),
                "outlet_bill_settings.update",
                "outlet_bill_settings",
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
    Ok(Json(OutletBillSettingsBody::new(
        settings.into(),
        Meta::default(),
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_rate_is_read_in_hundredths() {
        for (raw, expected) in [
            ("0", 0),
            ("10", 1000),
            ("10.0", 1000),
            ("10.00", 1000),
            ("8.5", 850),
            ("8.05", 805),
            ("0.25", 25),
            ("0.5", 50),
            ("9", 900),
            ("99.99", 9999),
        ] {
            assert_eq!(hundredths(raw), Some(expected), "{raw}");
        }
    }

    #[test]
    fn a_rate_that_is_not_written_as_the_schema_says_is_refused() {
        for raw in [
            "", ".", "5.", ".5", "-1", "+1", "01", "00", "007", "100", "1.234", "1,5", "1e1", " 1",
            "1 ", "1.2.3", "０", "NaN",
        ] {
            assert_eq!(hundredths(raw), None, "{raw:?}");
        }
    }

    #[test]
    fn a_rate_is_written_without_trailing_zeros() {
        for (hundredths, text) in [
            (0, "0"),
            (5, "0.05"),
            (25, "0.25"),
            (50, "0.5"),
            (100, "1"),
            (805, "8.05"),
            (850, "8.5"),
            (1000, "10"),
            (1050, "10.5"),
        ] {
            assert_eq!(rate_text(hundredths), text);
        }
    }

    #[test]
    fn every_rate_survives_the_round_trip() {
        for rate in 0..=MAX_RATE {
            assert_eq!(hundredths(&rate_text(rate)), Some(rate));
        }
    }
}
