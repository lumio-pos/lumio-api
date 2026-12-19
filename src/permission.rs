// The permissions of `docs/contract/roles.md` and the grants of its three role templates. A role
// stores these names as text. The Owner role is recognised by its `is_owner` flag, never by its list.

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Permission {
    SalesSell,
    SalesManualDiscount,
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

// Every permission, in the order of the table in `docs/contract/roles.md`.
const ALL: [Permission; 35] = [
    Permission::SalesSell,
    Permission::SalesManualDiscount,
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

impl Permission {
    /// The name a role stores for the permission.
    pub fn name(self) -> &'static str {
        match self {
            Self::SalesSell => "sales.sell",
            Self::SalesManualDiscount => "sales.manual-discount",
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
}

// What the Manager template lacks. It holds every other permission.
const MANAGER_LACKS: [Permission; 4] = [
    Permission::OutletsManage,
    Permission::RolesManage,
    Permission::BillingView,
    Permission::BillingManage,
];

const CASHIER_HOLDS: [Permission; 4] = [
    Permission::SalesSell,
    Permission::ShiftsOpen,
    Permission::ShiftsClose,
    Permission::ShiftsCashMovement,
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
