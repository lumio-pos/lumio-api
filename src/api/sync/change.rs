// The writers' side of the change log that a till pulls: every write of an outlet, a role, a staff
// profile, a discount, a category, an item, an ingredient, a modifier group or a modifier stamps the
// records it changed in its own transaction.

use sea_orm::{ConnectionTrait, DbBackend, DbErr, Statement, prelude::Uuid};
use serde::Serialize;
use utoipa::ToSchema;

use crate::db::{TenantTx, entity::staff};

/// Whether the record exists in the copy of the device (`upsert`) or is gone from it (`delete`).
// The writer says what it saw, and the pull says it again from the current record. A delete
// means the record was deleted, archived or deactivated, or the device lost access to it.
#[derive(Clone, Copy, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[schema(examples("upsert"))]
pub(in crate::api) enum SyncChangeAction {
    Upsert,
    Delete,
}

impl SyncChangeAction {
    fn name(self) -> &'static str {
        match self {
            Self::Upsert => "upsert",
            Self::Delete => "delete",
        }
    }
}

/// The kind of record a change is about: an outlet, a role, a staff profile, a discount, a category, an item, a modifier group, a modifier, a cash refund, an ingredient or a refund of a sale. Only the desktop cashier gets an ingredient. A client skips a kind that it does not know.
// The value is also the `entity` column of `sync_change`.
// The order of the variants is the order of a snapshot. A new entity goes last, and a parent comes
// before its children.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[schema(examples("outlet"))]
pub(in crate::api) enum SyncEntityType {
    Outlet,
    Role,
    StaffProfile,
    Discount,
    Category,
    Item,
    ModifierGroup,
    Modifier,
    CashRefund,
    Ingredient,
    SaleRefund,
}

impl SyncEntityType {
    // Every entity, in the order a snapshot pages through them.
    pub(super) const ALL: [Self; 11] = [
        Self::Outlet,
        Self::Role,
        Self::StaffProfile,
        Self::Discount,
        Self::Category,
        Self::Item,
        Self::ModifierGroup,
        Self::Modifier,
        Self::CashRefund,
        Self::Ingredient,
        Self::SaleRefund,
    ];

    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Outlet => "outlet",
            Self::Role => "role",
            Self::StaffProfile => "staff_profile",
            Self::Discount => "discount",
            Self::Category => "category",
            Self::Item => "item",
            Self::ModifierGroup => "modifier_group",
            Self::Modifier => "modifier",
            Self::CashRefund => "cash_refund",
            Self::Ingredient => "ingredient",
            Self::SaleRefund => "sale_refund",
        }
    }

    pub(super) fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|entity| entity.name() == name)
    }
}

struct Change {
    entity: SyncEntityType,
    record_id: Uuid,
    // The outlet whose devices get the change, or the nil UUID for every device of the tenant.
    scope_outlet_id: Uuid,
    action: SyncChangeAction,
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
    action: SyncChangeAction,
) -> Result<(), DbErr> {
    stamp(
        tx,
        &[Change {
            entity: SyncEntityType::Outlet,
            record_id: outlet_id,
            scope_outlet_id: outlet_id,
            action,
        }],
    )
    .await
}

/// Stamps a change of several outlets that still exist, each in its own scope, in the one statement
/// that takes their versions. An empty list takes no version. Call it after the last write of the
/// transaction.
pub(in crate::api) async fn stamp_outlets(tx: &TenantTx, outlet_ids: &[Uuid]) -> Result<(), DbErr> {
    let mut outlet_ids = outlet_ids.to_vec();
    outlet_ids.sort();
    outlet_ids.dedup();
    let changes: Vec<Change> = outlet_ids
        .into_iter()
        .map(|outlet_id| Change {
            entity: SyncEntityType::Outlet,
            record_id: outlet_id,
            scope_outlet_id: outlet_id,
            action: SyncChangeAction::Upsert,
        })
        .collect();
    stamp(tx, &changes).await
}

/// Stamps what a till pulls of refunds, `cash_refund` and `sale_refund`, each in the scope of the
/// outlet of its sale, in the one statement that takes their versions, in the order given. An empty
/// list takes no version. Call it after the last write of the transaction.
pub(in crate::api) async fn stamp_refunds(
    tx: &TenantTx,
    records: &[(SyncEntityType, Uuid, Uuid)],
) -> Result<(), DbErr> {
    let changes: Vec<Change> = records
        .iter()
        .map(|&(entity, record_id, scope_outlet_id)| Change {
            entity,
            record_id,
            scope_outlet_id,
            action: SyncChangeAction::Upsert,
        })
        .collect();
    stamp(tx, &changes).await
}

/// Stamps a change of a record that every device of the tenant pulls (the nil scope).
pub(in crate::api) async fn stamp_tenant_wide(
    tx: &TenantTx,
    entity: SyncEntityType,
    record_id: Uuid,
    action: SyncChangeAction,
) -> Result<(), DbErr> {
    stamp_tenant_wide_many(tx, &[(entity, record_id, action)]).await
}

/// Stamps a change of several records that every device of the tenant pulls (the nil scope), in
/// the one statement that takes their versions, in the order given. An empty list takes no version.
/// The records must be distinct, as `stamp` says. Call it after the last write of the transaction.
pub(in crate::api) async fn stamp_tenant_wide_many(
    tx: &TenantTx,
    records: &[(SyncEntityType, Uuid, SyncChangeAction)],
) -> Result<(), DbErr> {
    let changes: Vec<Change> = records
        .iter()
        .map(|&(entity, record_id, action)| Change {
            entity,
            record_id,
            scope_outlet_id: Uuid::nil(),
            action,
        })
        .collect();
    stamp(tx, &changes).await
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
            entity: SyncEntityType::StaffProfile,
            record_id: staff_id,
            scope_outlet_id,
            action: if after.reaches(scope_outlet_id) {
                SyncChangeAction::Upsert
            } else {
                SyncChangeAction::Delete
            },
        })
        .collect();
    stamp(tx, &changes).await
}

// tests/it/sync_stamps.rs copies the statement below, so a change to it changes that test too.
//
// Gives each change the next version of the tenant and replaces the row of its record and scope.
// All the versions are taken in one statement, so the counter row is updated once.
//
// The statement locks the counter row of the tenant until the transaction commits. Every reference
// write of the tenant waits there, so versions commit in order and the committed ones are always
// a prefix, which is what the gap-free cursor of the pull relies on. So a writer calls this after
// its last write, and the lock is held as short as it can be.
//
// The changes must name distinct records and scopes: one statement cannot update a row twice.
async fn stamp(tx: &TenantTx, changes: &[Change]) -> Result<(), DbErr> {
    if changes.is_empty() {
        return Ok(());
    }
    tx.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "with c as (
             select * from unnest($2::text[], $3::uuid[], $4::uuid[], $5::text[])
                 with ordinality as c (entity, record_id, scope_outlet_id, action, n)
         ),
         next as (
             insert into tenant_change_seq (tenant_id, v) values ($1, $6::bigint)
             on conflict (tenant_id) do update set v = tenant_change_seq.v + $6::bigint
             returning v
         )
         insert into sync_change (tenant_id, entity, record_id, scope_outlet_id, action, version)
         select $1, c.entity, c.record_id, c.scope_outlet_id, c.action, next.v - $6::bigint + c.n
         from c, next
         on conflict (tenant_id, entity, record_id, scope_outlet_id)
         do update set action = excluded.action, version = excluded.version, changed_at = now()",
        [
            tx.tenant_id().into(),
            changes
                .iter()
                .map(|change| change.entity.name().to_owned())
                .collect::<Vec<_>>()
                .into(),
            changes
                .iter()
                .map(|change| change.record_id)
                .collect::<Vec<_>>()
                .into(),
            changes
                .iter()
                .map(|change| change.scope_outlet_id)
                .collect::<Vec<_>>()
                .into(),
            changes
                .iter()
                .map(|change| change.action.name().to_owned())
                .collect::<Vec<_>>()
                .into(),
            (changes.len() as i64).into(),
        ],
    ))
    .await?;
    Ok(())
}
