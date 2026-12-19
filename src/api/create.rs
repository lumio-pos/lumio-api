use sea_orm::{
    ActiveModelTrait, DbErr, EntityTrait, IntoActiveModel, PrimaryKeyTrait, TryInsertResult,
    prelude::Uuid,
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

    /// The answer to an insert of this row that the database refused. A table with a unique
    /// constraint besides its key overrides it, because that constraint is not an unexpected error.
    fn insert_error(error: DbErr) -> ApiError {
        database_error(error)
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

/// The hash of the values of a create request, written as JSON by the code, so neither the key
/// order nor a field the schema does not know changes it. The `id` is left out: a repeat names it.
pub(super) fn hash(values: &Value) -> Vec<u8> {
    Sha256::digest(values.to_string().as_bytes()).to_vec()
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
    let inserted = E::insert(row)
        .on_conflict_do_nothing()
        .exec_with_returning_many(tx)
        .await
        .map_err(E::Model::insert_error)?;
    if let TryInsertResult::Inserted(rows) = inserted
        && let Some(stored) = rows.into_iter().next()
    {
        return Ok(Created::New(stored));
    }
    // The id is taken, so nothing came back: the stored record decides between a repeat and a
    // conflict. The one-row form of the call fails on a taken id instead of reporting it.
    let stored = E::find_by_id((tx.tenant_id(), id))
        .one(tx)
        .await
        .map_err(database_error)?
        .ok_or_else(|| {
            tracing::error!(%id, "a record that blocked an insert is not there");
            ApiError::Internal
        })?;
    if stored.create_hash() == Some(hash) {
        Ok(Created::Repeat(stored))
    } else {
        Err(ApiError::IdConflict)
    }
}
