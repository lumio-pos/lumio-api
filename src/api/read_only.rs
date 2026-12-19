use super::{error::ApiError, subscription};
use crate::db::TenantTx;

/// Refuses a write of a tenant whose subscription is `read_only` (`docs/contract/conventions.md`,
/// "Read-only tenant"). It reads the row inside the transaction of the write, so the answer and
/// the write see the same row. It takes no lock: the app role cannot update the row, and a
/// payment only lifts the block.
pub(super) async fn ensure_writable(tx: &TenantTx) -> Result<(), ApiError> {
    if subscription::load_in(tx).await?.is_read_only() {
        return Err(ApiError::TenantReadOnly);
    }
    Ok(())
}
