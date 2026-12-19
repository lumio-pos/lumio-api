use sea_orm::{
    ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter, QuerySelect, sea_query::LockType,
};

use super::{super::roles, scope::Target};
use crate::{
    api::error::{ApiError, database_error},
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

/// Refuses a change that takes an active profile out of the Owner role, or out of use, when no
/// other active profile holds the Owner role. The Owner role row is locked until the commit, so
/// of two such changes made at the same time the second counts after the first has committed.
pub(super) async fn ensure_owner_stays(tx: &TenantTx, target: &Target) -> Result<(), ApiError> {
    if !target.role.is_owner || target.row.deactivated_at.is_some() {
        return Ok(());
    }
    role::Entity::find_by_id((tx.tenant_id(), target.role.id))
        .lock(LockType::NoKeyUpdate)
        .one(tx)
        .await
        .map_err(database_error)?;
    let others = staff::Entity::find()
        .filter(staff::Column::RoleId.eq(target.role.id))
        .filter(staff::Column::DeactivatedAt.is_null())
        .filter(staff::Column::Id.ne(target.row.id))
        .count(tx)
        .await
        .map_err(database_error)?;
    if others == 0 {
        Err(ApiError::LastOwner)
    } else {
        Ok(())
    }
}
