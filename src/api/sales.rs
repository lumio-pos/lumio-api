// The sales area (`docs/contract/sales-refunds.md`): `listSales` and `getSale`, the reads of the
// sales that the cashier devices push (`sync/sale.rs`). A sale is never changed through these
// routes. The back office, the owner app and an online till read them, and a till reads only the
// sales of its own outlet. A sale of an outlet the caller does not work in is not found, as one of
// another tenant is (C110).

use std::collections::{BTreeSet, HashMap};

use axum::{
    extract::{FromRef, FromRequestParts},
    http::request::Parts,
};
use sea_orm::{ColumnTrait, Condition, EntityTrait, QueryFilter, QueryOrder, prelude::Uuid};
use serde::{Deserialize, Serialize};
use serde_json::json;
use utoipa::{ToSchema, openapi::Schema};

use super::{
    envelope::array_result,
    error::{ApiError, database_error, internal},
    fields::stored_name,
    principal::{AnyPrincipal, UserOrDevice, user_or_device},
    shifts::{device_names, staff_names},
    stock::Costs,
};
use crate::{
    db::{
        TenantTx,
        entity::{sale, sale_tender},
    },
    identity::{DeviceSession, Identity},
    permission::Permission,
};

pub(super) mod detail;
pub(super) mod list;

/// A fact about a sale that the server accepted and that the owner should look at.
///
/// - `unknown_reference`: the sale names an item, a tender, a staff member or a shift that the server does not know, or a shift of another till.
/// - `receipt_number_reused`: another sale of the same till has this receipt number already.
/// - `totals_mismatch`: the amounts of the sale do not add up. The server adds up what the till sent and never works out a price or a tax itself. It is also set when the stock the sale takes out, or the cost of a line, is more than the records can hold, and then the sale takes no stock out and has no costs.
/// - `staff_lacked_permission`: the role of the staff member lacks a permission the sale needed, such as selling or giving a manual discount. The role is the one the staff member holds when the server receives it, so a role changed since can cause the flag.
/// - `clock_out_of_range`: the time the till gave for the sale is more than 5 minutes after the server received it, or more than 7 days before.
// Declared in alphabetical order, so a set of them is stored in the order that the flags of a shift
// are stored in.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[schema(examples("totals_mismatch"))]
pub(super) enum SaleFlag {
    ClockOutOfRange,
    ReceiptNumberReused,
    StaffLackedPermission,
    TotalsMismatch,
    UnknownReference,
}

impl SaleFlag {
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::ClockOutOfRange => "clock_out_of_range",
            Self::ReceiptNumberReused => "receipt_number_reused",
            Self::StaffLackedPermission => "staff_lacked_permission",
            Self::TotalsMismatch => "totals_mismatch",
            Self::UnknownReference => "unknown_reference",
        }
    }
}

/// The refund state of a sale.
///
/// - `paid`: no line of the sale is refunded.
/// - `partially_refunded`: at least one line quantity is refunded and some quantity remains refundable.
/// - `refunded`: every line quantity is refunded.
#[derive(Clone, Copy, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[schema(examples("paid"))]
pub(super) enum SaleStatus {
    Paid,
    PartiallyRefunded,
    Refunded,
}

impl SaleStatus {
    fn name(self) -> &'static str {
        match self {
            Self::Paid => "paid",
            Self::PartiallyRefunded => "partially_refunded",
            Self::Refunded => "refunded",
        }
    }
}

/// Who calls a sale read: a signed-in user of the back office or the owner app, or the cashier
/// device itself, which finds a sale of its outlet to refund. The back office reads with the
/// session cookie and the owner app with its bearer token, as `AnyPrincipal` takes them.
pub(super) enum SaleCaller {
    User(AnyPrincipal),
    Device(DeviceSession),
}

impl<S> FromRequestParts<S> for SaleCaller
where
    S: Send + Sync,
    Identity: FromRef<S>,
{
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, ApiError> {
        Ok(
            match user_or_device::<AnyPrincipal, _>(parts, state).await? {
                UserOrDevice::User(principal) => Self::User(principal),
                UserOrDevice::Device(session) => Self::Device(session),
            },
        )
    }
}

impl SaleCaller {
    fn tenant_id(&self) -> Uuid {
        match self {
            Self::User(principal) => principal.session.tenant_id,
            Self::Device(session) => session.tenant_id,
        }
    }

    /// Refuses with 403 `E-110011` a user whose role lacks `sales.view`. A device needs none,
    /// because it reads only what its outlet sold.
    fn require_view(&self) -> Result<(), ApiError> {
        match self {
            Self::User(principal) => principal.require(Permission::SalesView),
            Self::Device(_) => Ok(()),
        }
    }

    /// A device sees no cost of a sale (`docs/contract/conventions.md`, "Cost fields").
    fn costs(&self) -> Costs {
        match self {
            Self::User(principal) => Costs::of(&principal.session),
            Self::Device(_) => Costs::none(),
        }
    }

    // The outlet list of a caller who works in all outlets holds every outlet, an archived one
    // included, so it answers for both kinds of user.
    fn works_in(&self, outlet_id: Uuid) -> bool {
        match self {
            Self::User(principal) => principal.session.outlet_ids.contains(&outlet_id),
            Self::Device(session) => session.outlet_id == outlet_id,
        }
    }

    fn in_scope(&self) -> Condition {
        match self {
            Self::User(principal) => principal.session.outlet_filter(sale::Column::OutletId),
            Self::Device(session) => {
                Condition::all().add(sale::Column::OutletId.eq(session.outlet_id))
            }
        }
    }
}

fn flags_schema() -> Schema {
    array_result(
        "SaleFlag",
        "What the server found odd about the sale when it took it, in a fixed order. Empty when nothing.",
        json!(["totals_mismatch"]),
    )
}

fn status_of(row: &sale::Model) -> Result<SaleStatus, ApiError> {
    stored_name("sale status", &row.status)
}

fn flags_of(row: &sale::Model) -> Result<Vec<SaleFlag>, ApiError> {
    let flags: BTreeSet<SaleFlag> = row
        .flags
        .iter()
        .map(|name| stored_name("sale flag", name))
        .collect::<Result<_, _>>()?;
    Ok(flags.into_iter().collect())
}

// The names of the tills and the staff members of sales as they are now, one query each for a page.
struct SaleNames {
    devices: HashMap<Uuid, String>,
    staff: HashMap<Uuid, String>,
}

impl SaleNames {
    async fn of(tx: &TenantTx, rows: &[sale::Model]) -> Result<Self, ApiError> {
        Ok(Self {
            devices: device_names(tx, rows.iter().map(|row| row.device_id)).await?,
            staff: staff_names(tx, rows.iter().map(|row| row.staff_id)).await?,
        })
    }

    // A sale comes from an enrolled till and a till is never deleted, unlike the staff id, which is
    // whatever the till sent.
    fn device(&self, row: &sale::Model) -> Result<String, ApiError> {
        self.devices
            .get(&row.device_id)
            .cloned()
            .ok_or_else(|| internal("device", &row.device_id.to_string()))
    }
}

async fn tenders_of(
    tx: &TenantTx,
    sale_ids: Vec<Uuid>,
) -> Result<HashMap<Uuid, Vec<sale_tender::Model>>, ApiError> {
    if sale_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let rows = sale_tender::Entity::find()
        .filter(sale_tender::Column::TenantId.eq(tx.tenant_id()))
        .filter(sale_tender::Column::SaleId.is_in(sale_ids))
        .order_by_asc(sale_tender::Column::SaleId)
        .order_by_asc(sale_tender::Column::Position)
        .order_by_asc(sale_tender::Column::Id)
        .all(tx)
        .await
        .map_err(database_error)?;
    let mut by_sale: HashMap<Uuid, Vec<sale_tender::Model>> = HashMap::new();
    for row in rows {
        by_sale.entry(row.sale_id).or_default().push(row);
    }
    Ok(by_sale)
}
