// The permissions of `docs/contract/roles.md` and the grants of its three role templates. A role
// stores these names as text. The Owner role is recognised by its `is_owner` flag, never by its list.

use utoipa::{
    PartialSchema, ToSchema,
    openapi::{ObjectBuilder, RefOr, Schema, Type},
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Permission {
    SalesSell,
    SalesManualDiscount,
    SalesManualPrice,
    SalesView,
    SalesRefund,
    ShiftsOpen,
    ShiftsClose,
    ShiftsCashMovement,
    ShiftsView,
    ShiftsForceClose,
    DayCloseReportsView,
    CatalogueView,
    CatalogueManage,
    RecipesManage,
    StockView,
    StockManage,
    CostsView,
    SellingSettingsView,
    TendersManage,
    BillSettingsManage,
    DiscountsManage,
    ReceiptSettingsManage,
    PrintersManage,
    ReportsView,
    ReportsExport,
    ExpensesManage,
    StaffView,
    StaffManage,
    DevicesView,
    DevicesManage,
    OutletsView,
    OutletsManage,
    RolesView,
    RolesManage,
    BillingView,
    BillingManage,
    AuditView,
}

/// Every permission, in the order of the table in `docs/contract/roles.md`.
pub const ALL: [Permission; 37] = [
    Permission::SalesSell,
    Permission::SalesManualDiscount,
    Permission::SalesManualPrice,
    Permission::SalesView,
    Permission::SalesRefund,
    Permission::ShiftsOpen,
    Permission::ShiftsClose,
    Permission::ShiftsCashMovement,
    Permission::ShiftsView,
    Permission::ShiftsForceClose,
    Permission::DayCloseReportsView,
    Permission::CatalogueView,
    Permission::CatalogueManage,
    Permission::RecipesManage,
    Permission::StockView,
    Permission::StockManage,
    Permission::CostsView,
    Permission::SellingSettingsView,
    Permission::TendersManage,
    Permission::BillSettingsManage,
    Permission::DiscountsManage,
    Permission::ReceiptSettingsManage,
    Permission::PrintersManage,
    Permission::ReportsView,
    Permission::ReportsExport,
    Permission::ExpensesManage,
    Permission::StaffView,
    Permission::StaffManage,
    Permission::DevicesView,
    Permission::DevicesManage,
    Permission::OutletsView,
    Permission::OutletsManage,
    Permission::RolesView,
    Permission::RolesManage,
    Permission::BillingView,
    Permission::BillingManage,
    Permission::AuditView,
];

/// The permissions a role gives: every one for the Owner role, even one added after its list was
/// stored, and the ones it lists for any other role.
pub(crate) fn held(is_owner: bool, listed: Vec<String>) -> Vec<String> {
    if is_owner { all_names() } else { listed }
}

/// Whether a role holds the permission: the Owner role holds every one, even one added after its
/// list was stored, and any other role holds the ones it lists.
pub(crate) fn role_holds(is_owner: bool, listed: &[String], permission: Permission) -> bool {
    is_owner || listed.iter().any(|held| held == permission.name())
}

impl Permission {
    /// The name a role stores for the permission.
    pub fn name(self) -> &'static str {
        match self {
            Self::SalesSell => "sales.sell",
            Self::SalesManualDiscount => "sales.manual-discount",
            Self::SalesManualPrice => "sales.manual-price",
            Self::SalesView => "sales.view",
            Self::SalesRefund => "sales.refund",
            Self::ShiftsOpen => "shifts.open",
            Self::ShiftsClose => "shifts.close",
            Self::ShiftsCashMovement => "shifts.cash-movement",
            Self::ShiftsView => "shifts.view",
            Self::ShiftsForceClose => "shifts.force-close",
            Self::DayCloseReportsView => "day-close-reports.view",
            Self::CatalogueView => "catalogue.view",
            Self::CatalogueManage => "catalogue.manage",
            Self::RecipesManage => "recipes.manage",
            Self::StockView => "stock.view",
            Self::StockManage => "stock.manage",
            Self::CostsView => "costs.view",
            Self::SellingSettingsView => "selling-settings.view",
            Self::TendersManage => "tenders.manage",
            Self::BillSettingsManage => "bill-settings.manage",
            Self::DiscountsManage => "discounts.manage",
            Self::ReceiptSettingsManage => "receipt-settings.manage",
            Self::PrintersManage => "printers.manage",
            Self::ReportsView => "reports.view",
            Self::ReportsExport => "reports.export",
            Self::ExpensesManage => "expenses.manage",
            Self::StaffView => "staff.view",
            Self::StaffManage => "staff.manage",
            Self::DevicesView => "devices.view",
            Self::DevicesManage => "devices.manage",
            Self::OutletsView => "outlets.view",
            Self::OutletsManage => "outlets.manage",
            Self::RolesView => "roles.view",
            Self::RolesManage => "roles.manage",
            Self::BillingView => "billing.view",
            Self::BillingManage => "billing.manage",
            Self::AuditView => "audit.view",
        }
    }

    /// One English sentence on what the permission allows.
    pub fn description(self) -> &'static str {
        match self {
            Self::SalesSell => "Take a sale on a cashier device. Checked on the device.",
            Self::SalesManualDiscount => {
                "Type a discount amount or percent. Preset discounts need no permission beyond `sales.sell`."
            }
            Self::SalesManualPrice => {
                "Type the price of an item whose sale kind is `open_price`. Checked on the device."
            }
            Self::SalesView => "List and read synced sales.",
            Self::SalesRefund => "Refund a sale, in the back office or on a cashier device.",
            Self::ShiftsOpen => "Open a shift. Checked on the device.",
            Self::ShiftsClose => "Close a shift. Checked on the device.",
            Self::ShiftsCashMovement => {
                "Record a cash in or cash out inside a shift. Checked on the device."
            }
            Self::ShiftsView => "List and read shifts and the shift report.",
            Self::ShiftsForceClose => "Close a shift from the back office.",
            Self::DayCloseReportsView => "Read day-close reports and the non-cash payment lists.",
            Self::CatalogueView => "Read categories, items and modifier groups.",
            Self::CatalogueManage => {
                "Create and edit categories, items, photos and modifier groups."
            }
            Self::RecipesManage => "Create recipe versions.",
            Self::StockView => "Read stock levels, the ledger and counts.",
            Self::StockManage => "Record goods in, adjustments, waste and stock counts.",
            Self::CostsView => {
                "See cost and margin fields, and type the cost of an item. Without it every cost field is null and the net profit report is refused."
            }
            Self::SellingSettingsView => {
                "Read tenders, bill settings, discounts, receipt settings and printers."
            }
            Self::TendersManage => "Create and edit tenders and the tenders of an outlet.",
            Self::BillSettingsManage => "Edit the PBJT rate, the price mode and the outlet rate.",
            Self::DiscountsManage => "Create and edit preset discounts.",
            Self::ReceiptSettingsManage => "Edit receipt and order ticket settings.",
            Self::PrintersManage => "Create, edit and delete printer records of a device.",
            Self::ReportsView => {
                "Read the reports of the back office and the owner dashboard. The net profit needs `costs.view` and `expenses.manage` too."
            }
            Self::ReportsExport => "Export a report.",
            Self::ExpensesManage => {
                "Enter, list and delete the costs of the shop that were not paid from the drawer."
            }
            Self::StaffView => "Read staff profiles.",
            Self::StaffManage => {
                "Create, edit, deactivate and delete staff profiles, set PINs, assign roles and outlets, invite to the back office."
            }
            Self::DevicesView => "Read devices.",
            Self::DevicesManage => "Create enrolment codes, rename and revoke devices.",
            Self::OutletsView => "Read outlets and legal entities.",
            Self::OutletsManage => {
                "Create, edit and archive outlets and legal entities, rename the tenant."
            }
            Self::RolesView => "Read permissions and roles.",
            Self::RolesManage => "Create, edit and delete roles. Held by the Owner role only.",
            Self::BillingView => "Read the subscription, the price and invoices. Web only.",
            Self::BillingManage => "Change the billing interval. Web only.",
            Self::AuditView => "Read the audit log of the tenant, all outlets.",
        }
    }

    /// The permission a name stands for, or none for a name Lumio does not define.
    pub fn from_name(name: &str) -> Option<Self> {
        ALL.into_iter().find(|permission| permission.name() == name)
    }

    /// The part of the name before the dot, such as `sales`.
    pub fn area(self) -> &'static str {
        let name = self.name();
        name.split_once('.').map_or(name, |(area, _)| area)
    }
}

// One schema for the name in every request, response and session, so a client has one enum. It
// is written here because the meanings of the values are the `description` text of each one.
impl PartialSchema for Permission {
    fn schema() -> RefOr<Schema> {
        let meanings = ALL
            .iter()
            .map(|permission| format!("- `{}`: {}", permission.name(), permission.description()))
            .collect::<Vec<_>>()
            .join("\n");
        ObjectBuilder::new()
            .schema_type(Type::String)
            .enum_values(Some(ALL.map(Permission::name)))
            .description(Some(format!(
                "The name of one permission, `<area>.<action>`. A new permission comes with a release of the API, never from a tenant. A client skips a name it does not know.\n\n{meanings}"
            )))
            .examples(["sales.sell"])
            .into()
    }
}

impl ToSchema for Permission {}

/// Whether `requested` holds a permission that `held` lacks: the rule of `docs/contract/roles.md`,
/// "Never above your own rights".
pub fn exceeds(requested: &[String], held: &[String]) -> bool {
    requested.iter().any(|name| !held.contains(name))
}

// What the Manager template lacks. It holds every other permission.
const MANAGER_LACKS: [Permission; 4] = [
    Permission::OutletsManage,
    Permission::RolesManage,
    Permission::BillingView,
    Permission::BillingManage,
];

const CASHIER_HOLDS: [Permission; 7] = [
    Permission::SalesSell,
    Permission::SalesRefund,
    Permission::ShiftsOpen,
    Permission::ShiftsClose,
    Permission::ShiftsCashMovement,
    Permission::StockView,
    Permission::StockManage,
];

/// The permission names of each template, as the sign-up function takes them.
pub struct RoleTemplates {
    pub owner: Vec<String>,
    pub manager: Vec<String>,
    pub cashier: Vec<String>,
}

impl RoleTemplates {
    pub fn release_1() -> Self {
        Self {
            owner: all_names(),
            manager: names(|permission| !MANAGER_LACKS.contains(&permission)),
            cashier: names(|permission| CASHIER_HOLDS.contains(&permission)),
        }
    }
}

/// Every permission name, which the Owner role holds.
pub fn all_names() -> Vec<String> {
    names(|_| true)
}

fn names(keep: impl Fn(Permission) -> bool) -> Vec<String> {
    ALL.into_iter()
        .filter(|&permission| keep(permission))
        .map(|permission| permission.name().to_owned())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|name| (*name).to_owned()).collect()
    }

    #[test]
    fn a_request_exceeds_the_held_permissions_only_when_it_holds_one_more() {
        let held = names(&["sales.sell", "audit.view"]);
        assert!(!exceeds(&[], &held));
        assert!(!exceeds(&names(&["audit.view"]), &held));
        assert!(!exceeds(&names(&["audit.view", "sales.sell"]), &held));
        assert!(exceeds(&names(&["audit.view", "stock.view"]), &held));
        assert!(exceeds(&names(&["sales.sell"]), &[]));
    }

    #[test]
    fn every_name_finds_its_permission_and_nothing_else_does() {
        for permission in ALL {
            assert!(Permission::from_name(permission.name()) == Some(permission));
        }
        assert!(Permission::from_name("sales").is_none());
        assert!(Permission::from_name("Sales.Sell").is_none());
        assert!(Permission::from_name("").is_none());
    }

    #[test]
    fn the_area_is_the_part_before_the_dot() {
        assert_eq!(Permission::SalesManualDiscount.area(), "sales");
        assert_eq!(Permission::DayCloseReportsView.area(), "day-close-reports");
    }
}
