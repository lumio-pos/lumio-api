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

impl Permission {
    const ALL: [Self; 35] = [
        Self::SalesSell,
        Self::SalesManualDiscount,
        Self::SalesView,
        Self::SalesRefund,
        Self::ShiftsOpen,
        Self::ShiftsClose,
        Self::ShiftsCashMovement,
        Self::ShiftsView,
        Self::ShiftsForceClose,
        Self::DayCloseReportsView,
        Self::CatalogueView,
        Self::CatalogueManage,
        Self::RecipesManage,
        Self::StockView,
        Self::StockManage,
        Self::CostsView,
        Self::SellingSettingsView,
        Self::TendersManage,
        Self::BillSettingsManage,
        Self::DiscountsManage,
        Self::ReceiptSettingsManage,
        Self::PrintersManage,
        Self::ReportsView,
        Self::ReportsExport,
        Self::StaffView,
        Self::StaffManage,
        Self::DevicesView,
        Self::DevicesManage,
        Self::OutletsView,
        Self::OutletsManage,
        Self::RolesView,
        Self::RolesManage,
        Self::BillingView,
        Self::BillingManage,
        Self::AuditView,
    ];

    const fn name(self) -> &'static str {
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

/// The permission names of each template, comma-separated, as the sign-up function takes them.
pub struct RoleTemplates {
    pub owner: String,
    pub manager: String,
    pub cashier: String,
}

impl RoleTemplates {
    pub fn release_1() -> Self {
        Self {
            owner: join(Permission::ALL),
            manager: join(
                Permission::ALL
                    .into_iter()
                    .filter(|permission| !MANAGER_LACKS.contains(permission)),
            ),
            cashier: join(CASHIER_HOLDS),
        }
    }
}

fn join(permissions: impl IntoIterator<Item = Permission>) -> String {
    permissions
        .into_iter()
        .map(Permission::name)
        .collect::<Vec<_>>()
        .join(",")
}
