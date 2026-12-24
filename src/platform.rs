// What Lumio staff do on the platform side (`docs/contract/platform.md`). It runs as
// `lumio_operator`, outside every tenant.

pub(crate) mod audit;
mod owner_link;
pub(crate) mod setup_link;

pub use owner_link::{
    CreatedOwnerLink, InvalidOwnerLink, OwnerLink, OwnerLinkError, create_owner_link,
};
