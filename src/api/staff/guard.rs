use sea_orm::{
    ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter, QuerySelect, sea_query::LockType,
};

use super::scope::Target;
use crate::{
    api::{
        error::{ApiError, database_error},
        roles,
    },
    db::{
        TenantTx,
        entity::{role, staff},
    },
    identity::Session,
    permission,
};

/// Refuses a caller who lacks a permission that `role` holds. The Owner role holds every one, as
/// `roles::held` computes, so only a user with every permission passes for it
/// (`docs/contract/roles.md`, "Scope").
pub(super) fn ensure_within_rights(session: &Session, role: &role::Model) -> Result<(), ApiError> {
    if permission::exceeds(&roles::held(role), &session.permissions) {
        Err(ApiError::RoleExceedsOwnPermissions)
    } else {
        Ok(())
    }
}

/// Refuses a caller who does not work in every outlet of `target`, because its role and its login
/// hold in all of them.
pub(super) fn ensure_within_outlets(session: &Session, target: &Target) -> Result<(), ApiError> {
    if !session.has_all_outlets()
        && target
            .outlet_ids
            .iter()
            .any(|outlet_id| !session.outlet_ids.contains(outlet_id))
    {
        Err(ApiError::OutletOutOfScope)
    } else {
        Ok(())
    }
}

/// Refuses a change that takes an active profile out of the Owner role, out of use or out of all
/// outlets, when no other active profile that holds the Owner role has an account. A profile that
/// works in all outlets is replaced only by one that does too, because the catalogue, the settings
/// and the outlets need all outlets. The Owner role row is locked until the commit, so of two such
/// changes made at the same time the second counts after the first has committed.
pub(super) async fn ensure_owner_stays(tx: &TenantTx, target: &Target) -> Result<(), ApiError> {
    // Only a profile that can sign in to the back office keeps the tenant owned: the work of the
    // Owner role, roles and billing, is done there.
    if !target.role.is_owner
        || target.row.deactivated_at.is_some()
        || target.row.account_id.is_none()
    {
        return Ok(());
    }
    role::Entity::find_by_id((tx.tenant_id(), target.role.id))
        .lock(LockType::NoKeyUpdate)
        .one(tx)
        .await
        .map_err(database_error)?;
    let mut others = staff::Entity::find()
        .filter(staff::Column::RoleId.eq(target.role.id))
        .filter(staff::Column::DeactivatedAt.is_null())
        .filter(staff::Column::AccountId.is_not_null())
        .filter(staff::Column::Id.ne(target.row.id));
    if target.row.has_all_outlets {
        others = others.filter(staff::Column::HasAllOutlets.eq(true));
    }
    let others = others.count(tx).await.map_err(database_error)?;
    if others == 0 {
        Err(ApiError::LastOwner)
    } else {
        Ok(())
    }
}
