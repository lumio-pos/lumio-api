// The cashier device's side of identity: the enrolment code, the token pair and the bearer lookup.
// The functions behind them are in `migrations/20261220000001_enrol_devices.sql`, and the rules of
// the tokens in `migrations/20261225000002_refresh_device_after_lost_answer.sql`.

use sea_orm::{
    ConnectionTrait, DbBackend, DbErr, Statement,
    prelude::{TimeDateTimeWithTimeZone, Uuid},
};

use super::{
    DeviceAccessToken, DevicePublicKey, DeviceRefreshToken, Identity, IdentityError, enrolment_code,
};
use crate::db::TenantTx;

/// A live enrolment code whose secret was right: where it enrols a device, and which device.
pub struct EnrolmentTarget {
    pub tenant_id: Uuid,
    pub code_id: Uuid,
    pub outlet_id: Uuid,
    /// The device the code enrols again, or none for a new device.
    pub device_id: Option<Uuid>,
}

/// A new pair of tokens of a device, with the times they end, as text in UTC.
#[derive(Debug)]
pub struct DeviceTokens {
    pub access_token: DeviceAccessToken,
    pub access_expires_at: String,
    pub refresh_token: DeviceRefreshToken,
    /// Goes into the proof of the next refresh.
    pub refresh_token_id: Uuid,
    pub refresh_expires_at: String,
}

/// The device a refresh token was issued to, with what its proof is checked against.
pub struct DeviceRefreshKey {
    pub device_id: Uuid,
    pub refresh_token_id: Uuid,
    pub public_key: DevicePublicKey,
}

/// The device a live access token belongs to, with what a route needs to decide on it.
pub struct DeviceSession {
    pub tenant_id: Uuid,
    pub device_id: Uuid,
    /// The outlet the device is enrolled for.
    pub outlet_id: Uuid,
    /// The enrolment the token belongs to.
    pub epoch: Uuid,
    /// Set when a manager revoked the device (`revokeDevice`). Enrolling it again does not set it.
    pub revoked_at: Option<TimeDateTimeWithTimeZone>,
    /// Set when a revoked device confirmed an empty queue (`pushOperations`).
    pub drained_at: Option<TimeDateTimeWithTimeZone>,
}

pub enum DeviceRefreshOutcome {
    Refreshed(DeviceTokens),
    /// The token is unknown or expired, or a newer pair was used. More than a minute after that it
    /// is a reuse, which has revoked the family.
    Refused,
    /// The device is revoked and may not push any more.
    Revoked,
}

impl Identity {
    /// Looks a typed code up and checks its secret, before any tenant is known. A wrong secret for
    /// a live code is counted, and the count is kept whatever happens next. A code of the wrong
    /// shape, an unknown handle and a wrong secret give the same answer.
    /// Nothing is spent: the enrolment spends the code in its own transaction.
    pub async fn check_enrolment_code(
        &self,
        typed: &str,
    ) -> Result<Option<EnrolmentTarget>, IdentityError> {
        let (handle, hash) = enrolment_code::lookup(typed);
        let Some(row) = self
            .call_row(
                "select tenant_id, code_id, outlet_id, device_id
                 from identity_check_enrolment_code($1, $2, $3)",
                [
                    handle.into(),
                    hash.into(),
                    TimeDateTimeWithTimeZone::now_utc().into(),
                ],
            )
            .await?
        else {
            return Ok(None);
        };
        Ok(Some(EnrolmentTarget {
            tenant_id: row.try_get("", "tenant_id")?,
            code_id: row.try_get("", "code_id")?,
            outlet_id: row.try_get("", "outlet_id")?,
            device_id: row.try_get("", "device_id")?,
        }))
    }

    /// The device and key a refresh token belongs to, whatever the state of the token, so the
    /// proof can be checked before anything is spent.
    pub async fn find_device_refresh(
        &self,
        token: &DeviceRefreshToken,
    ) -> Result<Option<DeviceRefreshKey>, IdentityError> {
        let Some(row) = self
            .call_row(
                "select device_id, refresh_token_id, public_key
                 from identity_find_device_refresh($1)",
                [token.hash().into()],
            )
            .await?
        else {
            return Ok(None);
        };
        // The database holds only keys that passed `DevicePublicKey::from_der`.
        let Some(public_key) = DevicePublicKey::from_der(row.try_get("", "public_key")?) else {
            return Ok(None);
        };
        Ok(Some(DeviceRefreshKey {
            device_id: row.try_get("", "device_id")?,
            refresh_token_id: row.try_get("", "refresh_token_id")?,
            public_key,
        }))
    }

    /// The device of an access token, revoked or not, before any tenant is known. None for a token
    /// that is unknown or expired, or of an epoch the device has left. The first call with a token
    /// shows that the device has the pair, so it ends the refresh tokens exchanged before. It waits
    /// for the row of the device, so a request looks its token up before it opens a transaction.
    pub async fn find_device_session(
        &self,
        token: &DeviceAccessToken,
    ) -> Result<Option<DeviceSession>, IdentityError> {
        let Some(row) = self
            .call_row(
                "select tenant_id, device_id, outlet_id, epoch, revoked_at, drained_at
                 from identity_find_device_session($1)",
                [token.hash().into()],
            )
            .await?
        else {
            return Ok(None);
        };
        Ok(Some(DeviceSession {
            tenant_id: row.try_get("", "tenant_id")?,
            device_id: row.try_get("", "device_id")?,
            outlet_id: row.try_get("", "outlet_id")?,
            epoch: row.try_get("", "epoch")?,
            revoked_at: row.try_get("", "revoked_at")?,
            drained_at: row.try_get("", "drained_at")?,
        }))
    }

    /// Swaps a refresh token for a new pair of its family, after the proof was checked. One call
    /// decides and writes under a lock on the device. The reuse of a token revokes the family before
    /// this returns, so the revocation is kept.
    pub async fn refresh_device(
        &self,
        token: &DeviceRefreshToken,
    ) -> Result<DeviceRefreshOutcome, IdentityError> {
        let access_token = DeviceAccessToken::generate()?;
        let refresh_token = DeviceRefreshToken::generate()?;
        let row = self
            .call_row(
                "select status, access_expires_at, refresh_expires_at, refresh_token_id
                 from identity_refresh_device_credential($1, $2, $3)",
                [
                    token.hash().into(),
                    access_token.hash().into(),
                    refresh_token.hash().into(),
                ],
            )
            .await?
            .ok_or_else(|| {
                DbErr::RecordNotFound("an identity function returned no row".to_owned())
            })?;
        let status: String = row.try_get("", "status")?;
        match status.as_str() {
            "refreshed" => Ok(DeviceRefreshOutcome::Refreshed(DeviceTokens {
                access_token,
                access_expires_at: row.try_get("", "access_expires_at")?,
                refresh_token,
                refresh_token_id: row.try_get("", "refresh_token_id")?,
                refresh_expires_at: row.try_get("", "refresh_expires_at")?,
            })),
            "refused" => Ok(DeviceRefreshOutcome::Refused),
            "revoked" => Ok(DeviceRefreshOutcome::Revoked),
            _ => Err(IdentityError::UnknownStatus(status)),
        }
    }
}

/// Whether no live code of any tenant holds the handle. It also locks the handle until the end of
/// the transaction, so two codes made at the same time cannot share one.
pub async fn claim_enrolment_handle(
    tx: &TenantTx,
    handle: &str,
    now: TimeDateTimeWithTimeZone,
) -> Result<bool, DbErr> {
    let row = tx
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "select identity_claim_enrolment_handle($1, $2)",
            [handle.into(), now.into()],
        ))
        .await?
        .ok_or_else(|| DbErr::RecordNotFound("an identity function returned no row".to_owned()))?;
    row.try_get_by_index(0)
}

/// Makes the first token pair of an enrolment in the transaction of the enrolment, and deletes
/// the earlier tokens of the device, so they stop at once.
pub async fn issue_device_credentials(
    tx: &TenantTx,
    device_id: Uuid,
    epoch: Uuid,
) -> Result<DeviceTokens, IdentityError> {
    let access_token = DeviceAccessToken::generate()?;
    let refresh_token = DeviceRefreshToken::generate()?;
    let row = tx
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "select access_expires_at, refresh_expires_at, refresh_token_id
             from identity_issue_device_credentials($1, $2, $3, $4)",
            [
                device_id.into(),
                epoch.into(),
                access_token.hash().into(),
                refresh_token.hash().into(),
            ],
        ))
        .await?
        .ok_or_else(|| {
            DbErr::RecordNotFound("the device of an enrolment is not in its tenant".to_owned())
        })?;
    Ok(DeviceTokens {
        access_token,
        access_expires_at: row.try_get("", "access_expires_at")?,
        refresh_token,
        refresh_token_id: row.try_get("", "refresh_token_id")?,
        refresh_expires_at: row.try_get("", "refresh_expires_at")?,
    })
}
