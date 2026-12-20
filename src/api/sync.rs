// What a cashier device pulls and how it is kept in step (`docs/contract/sync.md`).

mod body;
pub(super) mod change;
mod cursor;
pub(super) mod pull;
mod state;

pub(super) use body::{DeviceOutletConfig, DeviceStaffProfile};
pub(super) use pull::{ClientApp, SyncPullChange, SyncPullResult};
pub(super) use state::SyncDeviceState;
