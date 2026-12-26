// The permissions a role of Lumio staff can hold (`docs/contract/platform.md`, "Permission list").
// A role stores these names as text. The Owner role is recognised by its `is_owner` flag, never by
// its list, and what belongs to it alone, the staff and the roles, has no name here.

use utoipa::{
    PartialSchema, ToSchema,
    openapi::{ObjectBuilder, RefOr, Schema, Type},
};

#[derive(Clone, Copy)]
pub(crate) enum PlatformPermission {
    InvoicesView,
    InvoicesMarkPaid,
    TenantsExtend,
    AuditView,
    TillsView,
}

// In the order of the table in `docs/contract/platform.md`.
const ALL: [PlatformPermission; 5] = [
    PlatformPermission::InvoicesView,
    PlatformPermission::InvoicesMarkPaid,
    PlatformPermission::TenantsExtend,
    PlatformPermission::AuditView,
    PlatformPermission::TillsView,
];

impl PlatformPermission {
    /// The name a role stores for the permission.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::InvoicesView => "invoices.view",
            Self::InvoicesMarkPaid => "invoices.mark-paid",
            Self::TenantsExtend => "tenants.extend",
            Self::AuditView => "audit.view",
            Self::TillsView => "tills.view",
        }
    }

    /// The permission a name stands for. What belongs to the Owner role alone has no name, so no
    /// role can be given it.
    pub(crate) fn from_name(name: &str) -> Option<Self> {
        ALL.into_iter().find(|permission| permission.name() == name)
    }

    fn description(self) -> &'static str {
        match self {
            Self::InvoicesView => "See the invoices of every shop, with their amounts.",
            Self::InvoicesMarkPaid => {
                "Mark an invoice paid. It works only together with `invoices.view`, because the dialog shows the invoice."
            }
            Self::TenantsExtend => {
                "Extend a trial or a grace period, within the limit of `extendPlatformTenant`. It works only together with `invoices.view`, because the dialog shows the open invoice."
            }
            Self::AuditView => {
                "Read the log of staff actions. It works only together with `invoices.view`, because the entry of a payment shows its total."
            }
            Self::TillsView => {
                "See the state of the tills of every shop, with the time and the code of their failed operations."
            }
        }
    }
}

/// The names a role holds, in the order of `ALL`. The Owner role holds them all.
pub(crate) fn held(is_owner: bool, listed: &[String]) -> Vec<&'static str> {
    ALL.into_iter()
        .map(PlatformPermission::name)
        .filter(|name| is_owner || listed.iter().any(|listed| listed == name))
        .collect()
}

// Written here for the meaning of each value, as the schema of `Permission` is.
impl PartialSchema for PlatformPermission {
    fn schema() -> RefOr<Schema> {
        let meanings = ALL
            .iter()
            .map(|permission| format!("- `{}`: {}", permission.name(), permission.description()))
            .collect::<Vec<_>>()
            .join("\n");
        ObjectBuilder::new()
            .schema_type(Type::String)
            .enum_values(Some(ALL.map(PlatformPermission::name)))
            .description(Some(format!(
                "The name of one permission of Lumio staff. A new permission comes with a release of the API. Every signed-in staff member sees the shops, and only the Owner role manages staff and roles, so neither has a name here.\n\n{meanings}"
            )))
            .examples(["invoices.view"])
            .into()
    }
}

impl ToSchema for PlatformPermission {}
