use std::collections::HashSet;

use sea_orm::{
    ActiveModelTrait, ColumnTrait, DbErr, EntityTrait, IntoActiveModel, PrimaryKeyTrait,
    QueryFilter, QuerySelect, Select, SqlErr, TryInsertResult,
    prelude::Uuid,
    sea_query::{LockType, OnConflict},
};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::error::{ApiError, database_error};
use crate::db::{
    TenantTx,
    entity::{legal_entity, outlet},
};

/// What a create did.
pub(super) enum Created<T> {
    /// The record is new.
    New(T),
    /// The `id` and the values repeat an earlier create, which is answered again and changes nothing.
    Repeat(T),
}

impl<T> Created<T> {
    pub(super) fn into_row(self) -> T {
        match self {
            Self::New(row) | Self::Repeat(row) => row,
        }
    }
}

/// A row that keeps the hash of the request that created it.
pub(super) trait CreateHash {
    fn create_hash(&self) -> Option<&[u8]>;

    /// The answer to an insert of this row that the database refused. A table whose insert can hit
    /// a key to another table overrides it, because that is not an unexpected error.
    fn insert_error(error: DbErr) -> ApiError {
        database_error(error)
    }

    /// The answer when a unique index besides the key skipped the insert. A table with such an
    /// index overrides it, because a taken name or barcode is not an unexpected error.
    fn taken() -> ApiError {
        tracing::error!("a record that blocked an insert is not there");
        ApiError::Internal
    }
}

impl CreateHash for outlet::Model {
    fn create_hash(&self) -> Option<&[u8]> {
        self.create_hash.as_deref()
    }
}

impl CreateHash for legal_entity::Model {
    fn create_hash(&self) -> Option<&[u8]> {
        self.create_hash.as_deref()
    }
}

/// The record `id` of the tenant, or `missing`. Row-level security hides another tenant's row.
/// With `lock`, the row is locked `FOR NO KEY UPDATE` until commit, so two writes of one record
/// run one after the other and rows that point at it can still be inserted.
pub(super) async fn find_locked<E>(
    tx: &TenantTx,
    id: Uuid,
    lock: bool,
    missing: ApiError,
) -> Result<E::Model, ApiError>
where
    E: EntityTrait,
    (Uuid, Uuid): Into<<E::PrimaryKey as PrimaryKeyTrait>::ValueType>,
{
    let mut select = E::find_by_id((tx.tenant_id(), id));
    if lock {
        select = select.lock(LockType::NoKeyUpdate);
    }
    select.one(tx).await.map_err(database_error)?.ok_or(missing)
}

/// The ids among `ids` that name a row of `select` in the tenant. `select` narrows the rows that
/// count, such as the items that are ingredients, and a caller finds the first id that is not in
/// the answer to name its position in the body.
pub(super) async fn existing_ids<E>(
    tx: &TenantTx,
    select: Select<E>,
    id_column: E::Column,
    ids: &[Uuid],
) -> Result<HashSet<Uuid>, ApiError>
where
    E: EntityTrait,
{
    if ids.is_empty() {
        return Ok(HashSet::new());
    }
    let found: Vec<Uuid> = select
        .select_only()
        .column(id_column)
        .filter(id_column.is_in(ids.iter().copied()))
        .into_tuple()
        .all(tx)
        .await
        .map_err(database_error)?;
    Ok(found.into_iter().collect())
}

/// An update that a unique index refused is `taken`.
pub(super) fn name_taken(error: DbErr, taken: ApiError) -> ApiError {
    match error.sql_err() {
        Some(SqlErr::UniqueConstraintViolation(_)) => taken,
        _ => database_error(error),
    }
}

/// The hash of the values of a create request, written as JSON by the code, so neither the key
/// order nor a field the schema does not know changes it. The `id` is left out: a repeat names it.
pub(super) fn hash(values: &Value) -> Vec<u8> {
    Sha256::digest(values.to_string().as_bytes()).to_vec()
}

/// The stored record of `id` when a create repeats it: the record if it came from the same values,
/// `id_conflict` if it came from other values, and none when the `id` is free.
pub(super) async fn find<E>(
    tx: &TenantTx,
    id: Uuid,
    hash: &[u8],
) -> Result<Option<E::Model>, ApiError>
where
    E: EntityTrait,
    E::Model: CreateHash,
    (Uuid, Uuid): Into<<E::PrimaryKey as PrimaryKeyTrait>::ValueType>,
{
    let Some(stored) = E::find_by_id((tx.tenant_id(), id))
        .one(tx)
        .await
        .map_err(database_error)?
    else {
        return Ok(None);
    };
    if stored.create_hash() == Some(hash) {
        Ok(Some(stored))
    } else {
        Err(ApiError::IdConflict)
    }
}

/// Inserts a record whose `id` the client made (`docs/contract/conventions.md`, "Creating a
/// record"). When the `id` is taken, the stored record answers if it came from the same values,
/// and `id_conflict` answers if not. The row must carry `hash` as its `create_hash`.
pub(super) async fn insert<E>(
    tx: &TenantTx,
    id: Uuid,
    row: E::ActiveModel,
    hash: &[u8],
) -> Result<Created<E::Model>, ApiError>
where
    E: EntityTrait,
    E::Model: CreateHash + IntoActiveModel<E::ActiveModel>,
    E::ActiveModel: ActiveModelTrait<Entity = E> + Send,
    (Uuid, Uuid): Into<<E::PrimaryKey as PrimaryKeyTrait>::ValueType>,
{
    // No conflict target: a target names only the key, so a twin that is still in flight passes it
    // and then fails on another unique index, such as the name. Without one, every unique index
    // waits for the other transaction and the twin is skipped.
    let inserted = E::insert(row)
        .on_conflict(OnConflict::new().do_nothing().to_owned())
        .try_insert()
        .exec_with_returning_many(tx)
        .await
        .map_err(E::Model::insert_error)?;
    if let TryInsertResult::Inserted(rows) = inserted
        && let Some(stored) = rows.into_iter().next()
    {
        return Ok(Created::New(stored));
    }
    // Nothing came back, so a row blocked the insert. With this id, the stored record decides
    // between a repeat and a conflict. With none, another unique index did.
    find::<E>(tx, id, hash)
        .await?
        .map(Created::Repeat)
        .ok_or_else(E::Model::taken)
}
