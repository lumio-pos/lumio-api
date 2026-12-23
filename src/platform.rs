// What Lumio staff do on the platform side (`docs/contract/platform.md`). It runs as
// `lumio_operator`, outside every tenant.

pub(crate) mod audit;
mod owner_link;
pub(crate) mod key;
pub(crate) mod permission;
pub(crate) mod recovery;
pub(crate) mod session;
pub(crate) mod setup_link;
pub(crate) mod totp;

use crate::{config::WebOrigin, db::platform::PlatformDatabase};

pub use owner_link::{
    CreatedOwnerLink, InvalidOwnerLink, OwnerLink, OwnerLinkError, create_owner_link,
};

/// What the platform routes need. There is none while the console is off.
#[derive(Clone)]
pub struct Console {
    pub origin: WebOrigin,
    pub database: PlatformDatabase,
}
