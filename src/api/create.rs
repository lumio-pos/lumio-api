use sea_orm::{ActiveModelTrait, EntityTrait, PrimaryKeyTrait, TryInsertResult, prelude::Uuid};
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
    E::Model: CreateHash,
    E::ActiveModel: ActiveModelTrait<Entity = E> + Send,
    (Uuid, Uuid): Into<<E::PrimaryKey as PrimaryKeyTrait>::ValueType>,
{
    let inserted = E::insert(row)
        .on_conflict_do_nothing()
        .exec_without_returning(tx)
        .await
        .map_err(database_error)?;
    let stored = E::find_by_id((tx.tenant_id(), id))
        .one(tx)
        .await
        .map_err(database_error)?
        .ok_or_else(|| {
            tracing::error!(%id, "a created record is not there after its insert");
            ApiError::Internal
        })?;
    // On a taken id the statement still succeeds, with no row affected.
    match inserted {
        TryInsertResult::Inserted(1) => Ok(Created::New(stored)),
        _ if stored.create_hash() == Some(hash) => Ok(Created::Repeat(stored)),
        _ => Err(ApiError::IdConflict),
    }
}
