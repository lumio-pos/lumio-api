use sea_orm::{
    ColumnTrait, EntityTrait, QueryFilter, QuerySelect, Set, prelude::Uuid, sea_query::LockType,
};
use serde::Serialize;
use utoipa::ToSchema;

use super::error::{ApiError, database_error};
use crate::db::{
    TenantTx,
    entity::{outlet_tender, tender},
};

/// What kind of payment a tender stands for. Every kind but `cash` is one that the cashier confirms by hand.
///
/// - `cash`: cash. One per tenant, made with the tenant.
/// - `edc_card`: a card paid on an EDC terminal.
/// - `edc_qris`: a QRIS paid on an EDC terminal.
/// - `static_qris`: the merchant's printed QRIS code.
/// - `bank_transfer`: a bank transfer.
// The value is also the `kind` column of `tender`.
#[derive(Clone, Copy, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[schema(examples("edc_qris"))]
pub(super) enum TenderKind {
    Cash,
    EdcCard,
    EdcQris,
    StaticQris,
    BankTransfer,
}

impl TenderKind {
    const ALL: [Self; 5] = [
        Self::Cash,
        Self::EdcCard,
        Self::EdcQris,
        Self::StaticQris,
        Self::BankTransfer,
    ];

    fn name(self) -> &'static str {
        match self {
            Self::Cash => "cash",
            Self::EdcCard => "edc_card",
            Self::EdcQris => "edc_qris",
            Self::StaticQris => "static_qris",
            Self::BankTransfer => "bank_transfer",
        }
    }

    pub(super) fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.name() == name)
    }
}

/// Gives a new outlet the cash tender and nothing else. The cash row is read `FOR SHARE` first: a
/// change of its name that commits before this transaction waits here and is seen, and one that
/// comes later waits for this transaction and then finds the outlet, so either way the outlet is
/// stamped with the new name.
pub(super) async fn start_outlet(tx: &TenantTx, outlet_id: Uuid) -> Result<(), ApiError> {
    let cash = tender::Entity::find()
        .filter(tender::Column::Kind.eq(TenderKind::Cash.name()))
        .lock(LockType::Share)
        .one(tx)
        .await
        .map_err(database_error)?
        .ok_or_else(|| {
            tracing::error!("the tenant has no cash tender");
            ApiError::Internal
        })?;
    outlet_tender::Entity::insert(outlet_tender::ActiveModel {
        tenant_id: Set(tx.tenant_id()),
        outlet_id: Set(outlet_id),
        tender_id: Set(cash.id),
        position: Set(0),
    })
    .exec_without_returning(tx)
    .await
    .map_err(database_error)?;
    Ok(())
}
