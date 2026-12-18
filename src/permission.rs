// The permissions of `docs/contract/roles.md` and the grants of its three role templates. A role
// stores these names as text. The Owner role is recognised by its `is_owner` flag, never by its list.

#[derive(Clone, Copy, PartialEq, Eq)]
enum Permission {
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

// Every permission with its name, in the order of the table in `docs/contract/roles.md`.
const NAMED: [(Permission, &str); 35] = [
    (Permission::SalesSell, "sales.sell"),
    (Permission::SalesManualDiscount, "sales.manual-discount"),
    (Permission::SalesView, "sales.view"),
    (Permission::SalesRefund, "sales.refund"),
    (Permission::ShiftsOpen, "shifts.open"),
    (Permission::ShiftsClose, "shifts.close"),
    (Permission::ShiftsCashMovement, "shifts.cash-movement"),
    (Permission::ShiftsView, "shifts.view"),
    (Permission::ShiftsForceClose, "shifts.force-close"),
    (Permission::DayCloseReportsView, "day-close-reports.view"),
    (Permission::CatalogueView, "catalogue.view"),
    (Permission::CatalogueManage, "catalogue.manage"),
    (Permission::RecipesManage, "recipes.manage"),
    (Permission::StockView, "stock.view"),
    (Permission::StockManage, "stock.manage"),
    (Permission::CostsView, "costs.view"),
    (Permission::SellingSettingsView, "selling-settings.view"),
    (Permission::TendersManage, "tenders.manage"),
    (Permission::BillSettingsManage, "bill-settings.manage"),
    (Permission::DiscountsManage, "discounts.manage"),
    (Permission::ReceiptSettingsManage, "receipt-settings.manage"),
    (Permission::PrintersManage, "printers.manage"),
    (Permission::ReportsView, "reports.view"),
    (Permission::ReportsExport, "reports.export"),
    (Permission::StaffView, "staff.view"),
    (Permission::StaffManage, "staff.manage"),
    (Permission::DevicesView, "devices.view"),
    (Permission::DevicesManage, "devices.manage"),
    (Permission::OutletsView, "outlets.view"),
    (Permission::OutletsManage, "outlets.manage"),
    (Permission::RolesView, "roles.view"),
    (Permission::RolesManage, "roles.manage"),
    (Permission::BillingView, "billing.view"),
    (Permission::BillingManage, "billing.manage"),
    (Permission::AuditView, "audit.view"),
];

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
    NAMED
        .into_iter()
        .filter(|&(permission, _)| keep(permission))
        .map(|(_, name)| name.to_owned())
        .collect()
}
