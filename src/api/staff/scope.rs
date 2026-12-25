// Who sees which staff profile, and which outlets a caller may give one
// (`docs/contract/staff.md`, "Operations", Visibility).

use std::collections::HashMap;

use axum::response::Response;
use sea_orm::{
    ColumnTrait, Condition, EntityTrait, QueryFilter, QueryOrder, QuerySelect,
    prelude::Uuid,
    sea_query::{LockType, Query, SelectStatement},
};

use crate::{
    api::error::{ApiError, database_error, invalid_field},
    db::{
        TenantTx,
        entity::{outlet, role, staff, staff_outlet},
    },
    identity::Session,
};

/// A staff profile with what a write needs to decide on it.
pub(super) struct Target {
    pub(super) row: staff::Model,
    /// Every outlet of the profile, also the ones the caller does not work in.
    pub(super) outlet_ids: Vec<Uuid>,
    pub(super) role: role::Model,
}

// A caller who works in all outlets sees every profile. One who works in some outlets sees a
// profile that does not work in all of them and shares an outlet with the caller (C125).
fn sees(session: &Session, row: &staff::Model, outlet_ids: &[Uuid]) -> bool {
    session.has_all_outlets()
        || (!row.has_all_outlets
            && outlet_ids
                .iter()
                .any(|outlet_id| session.outlet_ids.contains(outlet_id)))
}

/// The profiles `sees` lets the caller see, as a condition of a query. It is always true for a
/// caller who works in all outlets.
pub(super) fn visible_to(session: &Session) -> Condition {
    if session.has_all_outlets() {
        return Condition::all();
    }
    let shared = Query::select()
        .column(staff_outlet::Column::StaffId)
        .from(staff_outlet::Entity)
        .and_where(staff_outlet::Column::OutletId.is_in(session.outlet_ids.iter().copied()))
        .to_owned();
    Condition::all()
        .add(staff::Column::HasAllOutlets.eq(false))
        .add(staff::Column::Id.in_subquery(shared))
}

/// The ids of the profiles `visible_to` lets the caller see, as a subquery, for a table with a key
/// to a profile.
pub(super) fn visible_ids(session: &Session) -> SelectStatement {
    Query::select()
        .column(staff::Column::Id)
        .from(staff::Entity)
        .cond_where(visible_to(session))
        .to_owned()
}

/// The profiles that work in `outlet_id`, those that work in all outlets included, as a condition
/// of a query.
pub(super) fn works_in(outlet_id: Uuid) -> Condition {
    let works_there = Query::select()
        .column(staff_outlet::Column::StaffId)
        .from(staff_outlet::Entity)
        .and_where(staff_outlet::Column::OutletId.eq(outlet_id))
        .to_owned();
    Condition::any()
        .add(staff::Column::HasAllOutlets.eq(true))
        .add(staff::Column::Id.in_subquery(works_there))
}

/// The outlets of a profile that the caller may be told about: all of them for a caller who works
/// in all outlets, else the ones the caller works in too, so the list can be sent back unchanged.
pub(super) fn shown(session: &Session, outlet_ids: &[Uuid]) -> Vec<Uuid> {
    outlet_ids
        .iter()
        .copied()
        .filter(|outlet_id| session.has_all_outlets() || session.outlet_ids.contains(outlet_id))
        .collect()
}

pub(super) async fn outlet_ids_of(tx: &TenantTx, staff_id: Uuid) -> Result<Vec<Uuid>, ApiError> {
    Ok(staff_outlet::Entity::find()
        .filter(staff_outlet::Column::StaffId.eq(staff_id))
        .order_by_asc(staff_outlet::Column::OutletId)
        .all(tx)
        .await
        .map_err(database_error)?
        .into_iter()
        .map(|link| link.outlet_id)
        .collect())
}

/// The outlets of each of the profiles, by profile id, in the order of outlet id.
pub(in crate::api) async fn outlet_ids_by_staff(
    tx: &TenantTx,
    staff_ids: &[Uuid],
) -> Result<HashMap<Uuid, Vec<Uuid>>, ApiError> {
    let links = staff_outlet::Entity::find()
        .filter(staff_outlet::Column::StaffId.is_in(staff_ids.iter().copied()))
        .order_by_asc(staff_outlet::Column::OutletId)
        .all(tx)
        .await
        .map_err(database_error)?;
    let mut by_staff: HashMap<Uuid, Vec<Uuid>> = HashMap::new();
    for link in links {
        by_staff
            .entry(link.staff_id)
            .or_default()
            .push(link.outlet_id);
    }
    Ok(by_staff)
}

/// The profile `id` as the caller sees it, with its outlets. A profile that does not exist, belongs
/// to another tenant or is out of the caller's sight is not found, so the answer tells nothing
/// about it. With `lock` the row is held until the commit, so two writes of one profile run one
/// after the other and every check after this reads what the first wrote. `NO KEY UPDATE` leaves
/// the inserts that point at the profile alone.
async fn find(
    tx: &TenantTx,
    session: &Session,
    id: Uuid,
    lock: bool,
) -> Result<(staff::Model, Vec<Uuid>), ApiError> {
    let mut select = staff::Entity::find_by_id((tx.tenant_id(), id));
    if lock {
        select = select.lock(LockType::NoKeyUpdate);
    }
    let row = select
        .one(tx)
        .await
        .map_err(database_error)?
        .ok_or(ApiError::StaffNotFound)?;
    let outlet_ids = outlet_ids_of(tx, id).await?;
    if sees(session, &row, &outlet_ids) {
        Ok((row, outlet_ids))
    } else {
        Err(ApiError::StaffNotFound)
    }
}

/// The profile `id` for a read.
pub(super) async fn read(
    tx: &TenantTx,
    session: &Session,
    id: Uuid,
) -> Result<(staff::Model, Vec<Uuid>), ApiError> {
    find(tx, session, id, false).await
}

/// The profile `id` for a write, locked until the commit, with its role. `begin_access_write` has
/// locked it already, in the order that keeps two writes from waiting on each other.
pub(super) async fn load(tx: &TenantTx, session: &Session, id: Uuid) -> Result<Target, ApiError> {
    let (row, outlet_ids) = find(tx, session, id, true).await?;
    let role = role::Entity::find_by_id((tx.tenant_id(), row.role_id))
        .one(tx)
        .await
        .map_err(database_error)?
        .ok_or_else(|| {
            tracing::error!(staff_id = %id, "a staff profile holds a role that is not there");
            ApiError::Internal
        })?;
    Ok(Target {
        row,
        outlet_ids,
        role,
    })
}

/// Checks the outlets a request names and holds their rows until the commit. An outlet the caller
/// does not work in is refused first, so an id of another tenant or an unknown one tells a caller
/// who works in some outlets nothing. For a caller who works in all of them, an outlet that does
/// not exist is a bad field. `FOR SHARE` conflicts with the `FOR NO KEY UPDATE` of `archiveOutlet`,
/// so an assignment cannot slip in while an archive is in flight, which the foreign key alone
/// (`KEY SHARE`) would not wait for.
pub(super) async fn lock_outlets(
    tx: &TenantTx,
    session: &Session,
    outlet_ids: &[Uuid],
) -> Result<Vec<outlet::Model>, Response> {
    if !session.has_all_outlets()
        && outlet_ids
            .iter()
            .any(|outlet_id| !session.outlet_ids.contains(outlet_id))
    {
        return Err(ApiError::OutletOutOfScope.into());
    }
    if outlet_ids.is_empty() {
        return Ok(Vec::new());
    }
    let rows = outlet::Entity::find()
        .filter(outlet::Column::Id.is_in(outlet_ids.iter().copied()))
        .order_by_asc(outlet::Column::Id)
        .lock(LockType::Share)
        .all(tx)
        .await
        .map_err(database_error)?;
    for (position, outlet_id) in outlet_ids.iter().enumerate() {
        if !rows.iter().any(|row| row.id == *outlet_id) {
            let field = format!("outletIds.{position}");
            let message = format!("`{field}` is not an outlet of the tenant.");
            return Err(invalid_field(field, message));
        }
    }
    Ok(rows)
}

/// Refuses an archived outlet among those the request adds. One the profile holds already may stay.
pub(super) fn refuse_archived_additions(
    outlets: &[outlet::Model],
    held: &[Uuid],
) -> Result<(), ApiError> {
    if outlets
        .iter()
        .any(|row| row.archived_at.is_some() && !held.contains(&row.id))
    {
        Err(ApiError::OutletArchived)
    } else {
        Ok(())
    }
}

/// The outlets a profile works in after a request: the part outside the caller's scope stays, and
/// the requested outlets, which are all inside it, replace the part inside it.
pub(super) fn merged(session: &Session, current: &[Uuid], requested: &[Uuid]) -> Vec<Uuid> {
    let mut outlet_ids: Vec<Uuid> = current
        .iter()
        .copied()
        .filter(|outlet_id| !session.has_all_outlets() && !session.outlet_ids.contains(outlet_id))
        .chain(requested.iter().copied())
        .collect();
    outlet_ids.sort();
    outlet_ids.dedup();
    outlet_ids
}

/// Makes the outlets of a profile `wanted`, by deleting the links that go and adding the new ones.
pub(super) async fn assign(
    tx: &TenantTx,
    staff_id: Uuid,
    current: &[Uuid],
    wanted: &[Uuid],
) -> Result<(), ApiError> {
    let removed: Vec<Uuid> = current
        .iter()
        .copied()
        .filter(|outlet_id| !wanted.contains(outlet_id))
        .collect();
    if !removed.is_empty() {
        staff_outlet::Entity::delete_many()
            .filter(staff_outlet::Column::StaffId.eq(staff_id))
            .filter(staff_outlet::Column::OutletId.is_in(removed))
            .exec(tx)
            .await
            .map_err(database_error)?;
    }
    let added: Vec<staff_outlet::ActiveModel> = wanted
        .iter()
        .filter(|outlet_id| !current.contains(outlet_id))
        .map(|outlet_id| staff_outlet::ActiveModel {
            tenant_id: sea_orm::Set(tx.tenant_id()),
            staff_id: sea_orm::Set(staff_id),
            outlet_id: sea_orm::Set(*outlet_id),
        })
        .collect();
    if !added.is_empty() {
        staff_outlet::Entity::insert_many(added)
            .exec(tx)
            .await
            .map_err(database_error)?;
    }
    Ok(())
}
