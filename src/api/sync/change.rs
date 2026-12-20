// The writers' side of the change log that a till pulls: every write of an outlet, a role or a
// staff profile stamps the records it changed in its own transaction.

use sea_orm::{ConnectionTrait, DbBackend, DbErr, Statement, prelude::Uuid};

use crate::db::{TenantTx, entity::staff};

/// What a write did to a record, as the writer saw it.
#[derive(Clone, Copy)]
pub(in crate::api) enum Action {
    Upsert,
    Delete,
}

impl Action {
    fn name(self) -> &'static str {
        match self {
            Self::Upsert => "upsert",
            Self::Delete => "delete",
        }
    }
}

// The values of `sync_change.entity`, which are also the `SyncEntityType` of the pull.
#[derive(Clone, Copy)]
enum Entity {
    Outlet,
    Role,
    StaffProfile,
}

impl Entity {
    fn name(self) -> &'static str {
        match self {
            Self::Outlet => "outlet",
            Self::Role => "role",
            Self::StaffProfile => "staff_profile",
        }
    }
}

struct Change {
    entity: Entity,
    record_id: Uuid,
    // The outlet whose devices get the change, or the nil UUID for every device of the tenant.
    scope_outlet_id: Uuid,
    action: Action,
}

/// Where a staff profile is pulled from: every outlet, or the outlets listed. A deactivated or a
/// deleted profile is pulled nowhere.
pub(in crate::api) struct Reach {
    has_all_outlets: bool,
    outlet_ids: Vec<Uuid>,
}

impl Reach {
    pub(in crate::api) fn none() -> Self {
        Self {
            has_all_outlets: false,
            outlet_ids: Vec::new(),
        }
    }

    pub(in crate::api) fn of(row: &staff::Model, outlet_ids: &[Uuid]) -> Self {
        if row.deactivated_at.is_some() {
            return Self::none();
        }
        Self {
            has_all_outlets: row.has_all_outlets,
            outlet_ids: outlet_ids.to_vec(),
        }
    }

    // The nil scope is read by every device, so a profile is in it only when it works in all outlets.
    fn reaches(&self, scope_outlet_id: Uuid) -> bool {
        self.has_all_outlets
            || (!scope_outlet_id.is_nil() && self.outlet_ids.contains(&scope_outlet_id))
    }
}

/// Stamps a change of an outlet, which its own devices pull. Call it after the last write of the
/// transaction, as `stamp` says.
pub(in crate::api) async fn stamp_outlet(
    tx: &TenantTx,
    outlet_id: Uuid,
    action: Action,
) -> Result<(), DbErr> {
    stamp(
        tx,
        &[Change {
            entity: Entity::Outlet,
            record_id: outlet_id,
            scope_outlet_id: outlet_id,
            action,
        }],
    )
    .await
}

/// Stamps a change of a role, which every device of the tenant pulls.
pub(in crate::api) async fn stamp_role(
    tx: &TenantTx,
    role_id: Uuid,
    action: Action,
) -> Result<(), DbErr> {
    stamp(
        tx,
        &[Change {
            entity: Entity::Role,
            record_id: role_id,
            scope_outlet_id: Uuid::nil(),
            action,
        }],
    )
    .await
}

/// Stamps a change of a staff profile in every scope that it reached before or reaches after. A
/// scope that no longer reaches it gets a `delete`. A profile that works in all outlets is stamped
/// once in the nil scope, which a device of any outlet pulls, and not once per outlet.
pub(in crate::api) async fn stamp_staff(
    tx: &TenantTx,
    staff_id: Uuid,
    before: &Reach,
    after: &Reach,
) -> Result<(), DbErr> {
    let mut scopes: Vec<Uuid> = before
        .outlet_ids
        .iter()
        .chain(&after.outlet_ids)
        .copied()
        .collect();
    if before.has_all_outlets || after.has_all_outlets {
        scopes.push(Uuid::nil());
    }
    scopes.sort();
    scopes.dedup();
    let changes: Vec<Change> = scopes
        .into_iter()
        .map(|scope_outlet_id| Change {
            entity: Entity::StaffProfile,
            record_id: staff_id,
            scope_outlet_id,
            action: if after.reaches(scope_outlet_id) {
                Action::Upsert
            } else {
                Action::Delete
            },
        })
        .collect();
    stamp(tx, &changes).await
}

// Gives each change the next version of the tenant and replaces the row of its record and scope.
//
// The statement locks the counter row of the tenant until the transaction commits. Every reference
// write of the tenant waits there, so versions commit in order and the committed ones are always
// a prefix, which is what the gap-free cursor of the pull relies on. So a writer calls this after
// its last write, and the lock is held as short as it can be.
async fn stamp(tx: &TenantTx, changes: &[Change]) -> Result<(), DbErr> {
    for change in changes {
        tx.execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "with next as (
                 insert into tenant_change_seq (tenant_id, v) values ($1, 1)
                 on conflict (tenant_id) do update set v = tenant_change_seq.v + 1
                 returning v
             )
             insert into sync_change (tenant_id, entity, record_id, scope_outlet_id, action, version)
             select $1, $2, $3, $4, $5, next.v from next
             on conflict (tenant_id, entity, record_id, scope_outlet_id)
             do update set action = excluded.action, version = excluded.version, changed_at = now()",
            [
                tx.tenant_id().into(),
                change.entity.name().into(),
                change.record_id.into(),
                change.scope_outlet_id.into(),
                change.action.name().into(),
            ],
        ))
        .await?;
    }
    Ok(())
}
