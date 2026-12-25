use axum::{
    Json,
    http::{HeaderValue, StatusCode, header::RETRY_AFTER},
    response::{IntoResponse, Response},
};
use sea_orm::{DbErr, RuntimeErr};
use serde::Serialize;
use sqlx::error::DatabaseError;
use std::{borrow::Cow, time::Duration};
use utoipa::{
    ToResponse, ToSchema,
    openapi::{
        ComponentsBuilder, ContentBuilder, ObjectBuilder, Ref, RefOr, Response as OpenApiResponse,
        Schema, Type, example::ExampleBuilder, header::HeaderBuilder, response::ResponseBuilder,
        schema::ArrayBuilder,
    },
};

use super::envelope::{Meta, meta, no_result, success_false};
use crate::identity::{HashError, IdentityError};

const ALLOW: &str = "Allow";
const NOT_FOUND_COMPONENT: &str = "NotFound";
const METHOD_NOT_ALLOWED_COMPONENT: &str = "MethodNotAllowed";
const INTERNAL_COMPONENT: &str = "Internal";
const CROSS_SITE_COMPONENT: &str = "CrossSiteRequest";
const PAYLOAD_TOO_LARGE_COMPONENT: &str = "PayloadTooLarge";
const DATABASE_UNAVAILABLE_COMPONENT: &str = "DatabaseUnavailable";
const EXPORT_UNAVAILABLE_COMPONENT: &str = "ExportUnavailable";
const STREAM_UNAVAILABLE_COMPONENT: &str = "StreamUnavailable";
const NOT_SIGNED_IN_COMPONENT: &str = "NotSignedIn";
const RATE_LIMITED_COMPONENT: &str = "RateLimited";
const RATE_LIMITED_OR_BUSY_COMPONENT: &str = "RateLimitedOrBusy";
// The wait the documented examples show.
const EXAMPLE_RETRY_AFTER_SECONDS: u64 = 30;
// core's ROOT_FIELD: the reason is not about one request field.
pub(super) const ROOT_FIELD: &str = "_root";

// The format follows the core API. The numbers are Lumio's own and are not shared with core. A code
// is never renumbered or reused.
/// Machine-readable error code, `E-` then a 2-digit feature block and a 4-digit serial. Block `10` holds the codes any route can return. The HTTP status is not part of the code. Clients branch on this value, never on `message`.
///
/// - `E-100001`: status 500. An unexpected error in the service. The cause is logged with the request id, never returned.
/// - `E-100002`: status 404. No route matches the path.
/// - `E-100003`: status 405. The path exists but not for this method. The `Allow` header lists the methods it accepts.
/// - `E-100004`: status 503. The database cannot serve the request now, a statement ran past its time limit, or the request was stopped to end a deadlock. Retry later.
/// - `E-100005`: status 400. The request body is not JSON, is not valid JSON, does not match the schema of the operation, breaks a rule of one field, or is JSON that took more than 30 seconds to arrive, except on `pushOperations`. `field` names the field, or is `_root` when the body as a whole is refused.
/// - `E-100006`: status 413. The request body is over the size limit of the operation.
/// - `E-100007`: status 429. A request budget is used up: one of the client, or one of the whole service where the operation says so. The `Retry-After` header gives the whole seconds to wait. Nothing of the request was done.
/// - `E-100008`: status 400. A query or path parameter is missing, malformed or out of range. `field` names the parameter, or is `_root` when the query cannot be read as a whole.
/// - `E-100009`: status 409. A create repeats the `id` of an existing record with other values, or an option of a modifier group has the `id` of an option of another group, and `field` names it. The same `id` with the same values answers like the first create.
/// - `E-100010`: status 403. The tenant is `read_only`, so the write is refused. Reads and the writes that keep the account in order stay open.
/// - `E-100011`: status 400, field `cursor`. The cursor is malformed. Take it from `meta.nextCursor` of the previous page and send it unchanged.
/// - `E-110001`: status 400, field `email`. Not a plain ASCII address `local@domain` of 3 to 254 characters: the local part is dot-separated atoms of letters, digits and the RFC 5322 symbols, 1 to 64 characters, and the domain has two or more labels of letters, digits and hyphens, none starting or ending with a hyphen.
/// - `E-110002`: status 400, field `password`, or `newPassword` on `changePassword`. Not 8 to 128 characters.
/// - `E-110003`: status 400, field `businessName`. Empty, over 100 characters, blank at either end, or holding a control character.
/// - `E-110004`: status 400, field `code`. The code is wrong, expired or tried too often.
/// - `E-110005`: status 401. Wrong email or password, locked account or deactivated profile. The causes are not told apart.
/// - `E-110006`: status 401. No live session: no cookie and no bearer token, both of them, or a credential that is unknown, of another kind, signed out, revoked or expired. Also a cashier device whose `x-lumio-staff` header is missing or does not fit, on an operation that needs the staff member.
/// - `E-110007`: status 403. A browser request that comes from another site, or an unsafe request whose `x-csrf-token` header is missing or does not match its session.
/// - `E-110008`: status 400, field `token`. The reset link is unknown, used or expired.
/// - `E-110009`: status 429. Too many password checks or PIN hashes at once. Retry after a few seconds.
/// - `E-110010`: status 400, field `currentPassword`. The current password is wrong, or the account is locked.
/// - `E-110011`: status 403. The signed-in user lacks the permission the operation needs.
/// - `E-110012`: status 401. The refresh token is unknown, expired or reused.
/// - `E-110013`: status 400, field `token`. The invitation link is malformed, unknown, used, cancelled or expired, or its staff profile is inactive. The causes are not told apart.
/// - `E-110014`: status 409. The email of the invitation already has an account.
/// - `E-110015`: status 404. The invitation is not found. An invitation of another tenant, or of a staff profile outside the outlets the caller works in, is not found either.
/// - `E-110016`: status 409. The staff profile cannot be invited: it is inactive, has an account, or has a pending invitation.
/// - `E-110017`: status 400, field `turnstileToken`. The Turnstile token is missing, too long, not valid, expired or used already. Get a new token from the widget and send the request again.
/// - `E-120001`: status 403. A billing operation is called with a bearer token or a device credential. Billing is for the web back office only.
/// - `E-120002`: status 404. The invoice is not found. An invoice of another tenant is not found either.
/// - `E-130001`: status 403. The Owner role cannot be edited or deleted.
/// - `E-130002`: status 409, field `name`. A role with this name exists, ignoring letter case.
/// - `E-130003`: status 404. The role is not found. A role of another tenant is not found either.
/// - `E-130004`: status 409. A staff profile holds the role, so it cannot be deleted.
/// - `E-130005`: status 403. The caller lacks a permission that the change would give to a role, or the staff profile it changes holds, or would hold, a role with a permission the caller lacks. A cashier device gets it too when it gives a profile with a back-office account a new role or deactivates it.
/// - `E-130007`: status 409. The change would leave the tenant without an active staff profile that holds the Owner role, works in all outlets and has a back-office account.
/// - `E-130008`: status 400, field `permissions.<n>`, `n` counting from 0. The list holds `roles.manage`, which the Owner role alone holds.
/// - `E-140001`: status 409, field `name`. A tender with this name exists, ignoring letter case.
/// - `E-140002`: status 400, field `kind`. A `cash` tender cannot be created, because every tenant has one.
/// - `E-140003`: status 404. The tender is not found. A tender of another tenant is not found either.
/// - `E-140004`: status 409, field `isActive`. The `cash` tender cannot be made inactive.
/// - `E-140005`: status 400, field `tenderIds`. The list of tenders of an outlet lacks the `cash` tender or holds an inactive or unknown tender.
/// - `E-140006`: status 400, field `pbjtRate`. The PBJT rate is above 10.
/// - `E-140007`: status 409, field `name`. A discount with this name exists, ignoring letter case.
/// - `E-140008`: status 400, the field that is wrong. A value does not fit the `kind` of the discount, or `percent` is 0.
/// - `E-140009`: status 404. The discount is not found. A discount of another tenant is not found either.
/// - `E-140010`: status 409. The device already holds the most printers it may, which is 5.
/// - `E-140011`: status 404. The printer is not found on this device. A printer of another device or tenant is not found either.
/// - `E-150001`: status 404. The shift is not found. A shift of another tenant, or in an outlet outside the outlets the caller works in, is not found either.
/// - `E-150003`: status 409. The shift is closed already, so it cannot be closed again.
/// - `E-160001`: status 404. The staff profile is not found. A profile of another tenant, or outside the outlets the caller works in, is not found either.
/// - `E-160002`: status 400, field `pin`. The PIN is not exactly 6 digits.
/// - `E-160003`: status 400, field `pin`. The PIN is too easy. The rule that matched is not told.
/// - `E-160004`: status 409. The staff profile cannot be deleted, because a record names it.
/// - `E-160005`: status 403. The staff PIN of a device call is wrong. An unknown profile, a profile with no PIN and a profile that is deactivated or does not work in the outlet of the device are not told apart from a wrong PIN.
/// - `E-160006`: status 403. The staff profile is locked, for a while or until a manager sets a new PIN. The right PIN does not help.
/// - `E-160007`: status 403. The staff member that a device names in `x-lumio-staff` is unknown, deactivated, without a PIN or not in the outlet of the device. The causes are not told apart. `createRefund` answers it when the PIN was right and the profile stopped being active in that outlet before the refund was written.
/// - `E-170001`: status 404. The device is not found. A device of another tenant, or in an outlet outside the outlets the caller works in, is not found either.
/// - `E-170002`: status 400, field `code`. The enrolment code is unknown, expired, used or ended, or its device is not the one the till names. The causes are not told apart.
/// - `E-170003`: status 400, field `publicKey`. Not a P-256 public key in the format of `publicKey` in `enrolDevice`, or the proof does not verify with it.
/// - `E-170004`: status 401. The device proof is invalid, or the refresh token is unknown, expired or reused. The causes are not told apart.
/// - `E-170005`: status 403. The device is revoked.
/// - `E-170006`: status 409. All 26 device letters of the outlet are in use.
/// - `E-180001`: status 404. The outlet is not found. An outlet of another tenant is not found either.
/// - `E-180002`: status 403. The outlet is outside the outlets the caller works in, or the operation needs a caller who works in all of them.
/// - `E-180003`: status 409. The outlet has a device that is not revoked, so it cannot be archived.
/// - `E-180004`: status 409. The outlet is archived, so it cannot be changed or given to a staff profile.
/// - `E-180005`: status 404. The legal entity is not found.
/// - `E-200001`: status 409. The `deviceEpoch` of the request is not the current enrolment of the device, so it was reset or enrolled again. Nothing is done. The device asks for a new enrolment.
/// - `E-210003`: status 409, field `name`. A category with this name exists, ignoring letter case.
/// - `E-210004`: status 404. The category is not found. A category of another tenant is not found either.
/// - `E-210005`: status 409, field `isActive` or `categoryId`, or field `categoryName` of a row that `importItems` skipped. The category cannot be archived while it holds an active item, and an active item cannot be put in an archived category.
/// - `E-210006`: status 409, field `barcode`. Another active item has this barcode.
/// - `E-210007`: status 400, the field names which. A category, outlet, modifier group, item or ingredient that the body names does not exist, the ingredient is not an ingredient, or the item is not sold as goods.
/// - `E-210009`: status 404. The item is not found. An item of another tenant is not found either.
/// - `E-210010`: status 415, field `content-type`. The content type of the photo is not `image/jpeg`, `image/png` or `image/webp`.
/// - `E-210011`: status 400. The bytes are not a readable JPEG, PNG or WebP image.
/// - `E-210012`: status 400, field `minChoices`. `minChoices` is above `maxChoices`.
/// - `E-210013`: status 400, field `options`. An active modifier group has fewer active options than the larger of `minChoices` and 1.
/// - `E-210014`: status 400, the field names which. An option or a recipe names the same ingredient twice.
/// - `E-210015`: status 404. The modifier group is not found. A group of another tenant is not found either.
/// - `E-210017`: status 400, the field names which. A recipe quantity is zero or negative.
/// - `E-210018`: status 400. The image is more than 8000 pixels on a side or more than 16 megapixels.
/// - `E-210019`: status 503. The photo storage cannot take the file now, or is not set up, or as many uploads as the service allows are in progress: 8 in all, 6 of one tenant and 4 of one user. Only the last one sends the `Retry-After` header with the whole seconds to wait. Nothing is stored. Retry later.
/// - `E-220001`: status 404, the field names which. An item that a stock operation names does not exist in the tenant, or has no stock level in the outlet where `getStockLevel` asks for it, or a stock count that is asked for is not in the outlet. An item or a count of another tenant is not found either.
/// - `E-220002`: status 409, the field names which. The item is not stocked, so it has no stock to change. A recipe does not change this.
/// - `E-220003`: status 400, the field names which. A quantity is zero or negative where it must be above 0, a quantity change is zero, a threshold is negative, or the change would take the quantity on hand out of the range the API keeps, or a cost worked out from a count is too large to keep.
/// - `E-220004`: status 400, the field names which. A unit cost is negative.
/// - `E-220005`: status 400, field `reason` or `note`. The reason does not fit the operation or is `refund`, or the reason is `other` and there is no note.
/// - `E-220006`: status 400, field `lines`, or the position of the line. The lines are empty, more than the operation takes (200 for goods in, 500 for a count), or name an item twice.
/// - `E-400001`: status 404. The sale is not found. A sale of another tenant, or in an outlet outside the outlets the caller works in, is not found either.
/// - `E-400002`: status 404. The refund is not found. A refund of another tenant, or in an outlet outside the outlets the caller works in, is not found either.
/// - `E-400003`: status 400, field `lines.<n>.saleLineId`. A refund line names a line that is not on the sale, or names a line twice.
/// - `E-400004`: status 409, field `lines.<n>.quantity`. The quantity is above what remains refundable on the line.
/// - `E-400005`: status 400, field `tenderId`. The tender is unknown, is off, or is not accepted at the outlet of the sale.
/// - `E-400006`: status 400, field `shiftId`. The refund names no shift, and its tender is cash or a cashier device makes it.
/// - `E-400007`: status 409, field `shiftId`. The shift is unknown, is closed, or is not a shift of the outlet of the sale.
/// - `E-400008`: status 400, field `note`. The reason is `other` and there is no note.
/// - `E-600001`: status 400, field `businessDateFrom`. The first business date is after the last.
/// - `E-600002`: status 400, field `businessDateTo`. The range is longer than 93 days.
/// - `E-600003`: status 503. Another export holds the one export slot of the service, and it did not come free in 30 seconds. Nothing of the request was done. The `Retry-After` header gives the whole seconds to wait.
/// - `E-600004`: status 503. The service already holds as many open owner dashboard streams as it allows: 50 in all, 10 of one tenant and 5 of one sign-in of the app. Nothing of the request was done. The `Retry-After` header gives the whole seconds to wait.
/// - `E-600005`: status 404. The expense is not found. One of another tenant, or outside the outlets the caller works in, is not found either.
/// - `E-700001`: status 401. The email, the password or the code of a member of the Lumio staff is wrong, or the account is locked.
/// - `E-700002`: status 400, field `token`. The set-up link is malformed, unknown, used, replaced or past its 24 hours.
/// - `E-700003`: status 400, field `code`. The code does not belong to the latest secret of the set-up link, or its 30 seconds are over.
/// - `E-700004`: status 404. The member of the Lumio staff is not found.
/// - `E-700005`: status 409. The change would leave the console without an Owner who has finished the set-up.
/// - `E-700006`: status 409, field `email`. A member of the Lumio staff with this email exists.
/// - `E-700007`: status 404. The role of the Lumio staff is not found.
/// - `E-700008`: status 409, field `name`. A role of the Lumio staff with this name exists, ignoring letter case.
/// - `E-700009`: status 409. A member of the Lumio staff has the role, so it cannot be deleted.
/// - `E-700010`: status 403. The Owner role of the Lumio staff cannot be changed or deleted.
/// - `E-700011`: status 404. The tenant is not found. A deleted tenant is not found either.
/// - `E-700012`: status 404. The invoice is not found. An invoice of a deleted tenant is not found either.
/// - `E-700013`: status 409. The invoice is already paid.
/// - `E-700014`: status 409, field `total`. The total of the invoice is not the total that was sent. Nothing is paid.
/// - `E-700015`: status 400, field `paidOn`. The date is after today in WIB.
/// - `E-700016`: status 400, field `paidOn`. The date is before the WIB date the invoice was issued.
/// - `E-700017`: status 409. The date gives a period that has already ended. Nothing is paid.
/// - `E-700018`: status 409, field `shownPermissions`. The permissions of the role are not the ones that were sent as shown. Nothing is changed.
/// - `E-700019`: status 409. Neither an unpaid trial nor a grace period of the tenant runs, so there is nothing to extend.
/// - `E-700020`: status 409, field `stateEndsAt`. The trial or the grace period does not end at the instant that was sent. Nothing is changed.
/// - `E-700021`: status 403. The tenant was extended before, and only the Owner role of the Lumio staff extends it again.
/// - `E-700022`: status 403, field `days`. More days than a role may give. Only the Owner role of the Lumio staff gives more.
/// - `E-700023`: status 409. The tenant is suspended.
/// - `E-700024`: status 409. The tenant is not suspended, or its suspension is not the one that was sent. Nothing is changed.
/// - `E-700025`: status 409, field `days`. The grace period would end too late for the tenant to pay its invoice. Nothing is changed.
#[derive(Serialize, ToSchema)]
#[schema(examples("E-100002"))]
pub enum ApiError {
    #[serde(rename = "E-100001")]
    Internal,
    #[serde(rename = "E-100002")]
    NotFound,
    #[serde(rename = "E-100003")]
    MethodNotAllowed,
    #[serde(rename = "E-100004")]
    DatabaseUnavailable,
    #[serde(rename = "E-100005")]
    InvalidBody,
    #[serde(rename = "E-100006")]
    PayloadTooLarge,
    #[serde(rename = "E-100007")]
    RateLimited,
    #[serde(rename = "E-100008")]
    InvalidQuery,
    #[serde(rename = "E-100009")]
    IdConflict,
    #[serde(rename = "E-100010")]
    TenantReadOnly,
    #[serde(rename = "E-100011")]
    InvalidCursor,
    #[serde(rename = "E-110001")]
    InvalidEmail,
    #[serde(rename = "E-110002")]
    InvalidPassword,
    #[serde(rename = "E-110003")]
    InvalidBusinessName,
    #[serde(rename = "E-110004")]
    InvalidCode,
    #[serde(rename = "E-110005")]
    WrongCredentials,
    #[serde(rename = "E-110006")]
    NotSignedIn,
    #[serde(rename = "E-110007")]
    CrossSiteRequest,
    #[serde(rename = "E-110008")]
    InvalidResetToken,
    #[serde(rename = "E-110009")]
    TooManyPasswordChecks,
    #[serde(rename = "E-110010")]
    InvalidCurrentPassword,
    #[serde(rename = "E-110011")]
    PermissionDenied,
    #[serde(rename = "E-110012")]
    InvalidRefreshToken,
    #[serde(rename = "E-110013")]
    InvalidInvitation,
    #[serde(rename = "E-110014")]
    AccountExists,
    #[serde(rename = "E-110015")]
    InvitationNotFound,
    #[serde(rename = "E-110016")]
    StaffNotInvitable,
    #[serde(rename = "E-110017")]
    InvalidTurnstileToken,
    #[serde(rename = "E-120001")]
    BillingWebOnly,
    #[serde(rename = "E-120002")]
    InvoiceNotFound,
    #[serde(rename = "E-130001")]
    RoleIsOwner,
    #[serde(rename = "E-130002")]
    RoleNameTaken,
    #[serde(rename = "E-130003")]
    RoleNotFound,
    #[serde(rename = "E-130004")]
    RoleInUse,
    #[serde(rename = "E-130005")]
    RoleExceedsOwnPermissions,
    #[serde(rename = "E-130007")]
    LastOwner,
    #[serde(rename = "E-130008")]
    RolePermissionForbidden,
    #[serde(rename = "E-140001")]
    TenderNameTaken,
    #[serde(rename = "E-140002")]
    CashTenderCreate,
    #[serde(rename = "E-140003")]
    TenderNotFound,
    #[serde(rename = "E-140004")]
    CashTenderInactive,
    #[serde(rename = "E-140005")]
    OutletTendersInvalid,
    #[serde(rename = "E-140006")]
    PbjtRateTooHigh,
    #[serde(rename = "E-140007")]
    DiscountNameTaken,
    #[serde(rename = "E-140008")]
    DiscountValueInvalid,
    #[serde(rename = "E-140009")]
    DiscountNotFound,
    #[serde(rename = "E-140010")]
    PrinterLimitReached,
    #[serde(rename = "E-140011")]
    PrinterNotFound,
    #[serde(rename = "E-150001")]
    ShiftNotFound,
    #[serde(rename = "E-150003")]
    ShiftClosed,
    #[serde(rename = "E-160001")]
    StaffNotFound,
    #[serde(rename = "E-160002")]
    InvalidPin,
    #[serde(rename = "E-160003")]
    PinTooEasy,
    #[serde(rename = "E-160004")]
    StaffHasRecords,
    #[serde(rename = "E-160005")]
    WrongStaffPin,
    #[serde(rename = "E-160006")]
    StaffPinLocked,
    #[serde(rename = "E-160007")]
    StaffNotInOutlet,
    #[serde(rename = "E-170001")]
    DeviceNotFound,
    #[serde(rename = "E-170002")]
    InvalidEnrolmentCode,
    #[serde(rename = "E-170003")]
    InvalidPublicKey,
    #[serde(rename = "E-170004")]
    InvalidDeviceProof,
    #[serde(rename = "E-170005")]
    DeviceRevoked,
    #[serde(rename = "E-170006")]
    DeviceLettersUsed,
    #[serde(rename = "E-180001")]
    OutletNotFound,
    #[serde(rename = "E-180002")]
    OutletOutOfScope,
    #[serde(rename = "E-180003")]
    OutletHasDevices,
    #[serde(rename = "E-180004")]
    OutletArchived,
    #[serde(rename = "E-180005")]
    LegalEntityNotFound,
    #[serde(rename = "E-200001")]
    StaleDeviceEpoch,
    #[serde(rename = "E-210003")]
    CategoryNameTaken,
    #[serde(rename = "E-210004")]
    CategoryNotFound,
    #[serde(rename = "E-210005")]
    CategoryHoldsActiveItem,
    #[serde(rename = "E-210006")]
    BarcodeTaken,
    #[serde(rename = "E-210007")]
    CatalogueReferenceMissing,
    #[serde(rename = "E-210009")]
    ItemNotFound,
    #[serde(rename = "E-210010")]
    PhotoTypeNotAllowed,
    #[serde(rename = "E-210011")]
    PhotoUnreadable,
    #[serde(rename = "E-210012")]
    MinChoicesAboveMax,
    #[serde(rename = "E-210013")]
    TooFewActiveOptions,
    #[serde(rename = "E-210014")]
    IngredientRepeated,
    #[serde(rename = "E-210015")]
    ModifierGroupNotFound,
    #[serde(rename = "E-210017")]
    RecipeQuantityNotPositive,
    #[serde(rename = "E-210018")]
    PhotoTooLarge,
    #[serde(rename = "E-210019")]
    PhotoStorageUnavailable,
    #[serde(rename = "E-220001")]
    StockItemNotFound,
    #[serde(rename = "E-220002")]
    ItemNotStocked,
    #[serde(rename = "E-220003")]
    StockQuantityInvalid,
    #[serde(rename = "E-220004")]
    StockCostInvalid,
    #[serde(rename = "E-220005")]
    StockReasonInvalid,
    #[serde(rename = "E-220006")]
    StockLinesInvalid,
    #[serde(rename = "E-400001")]
    SaleNotFound,
    #[serde(rename = "E-400002")]
    RefundNotFound,
    #[serde(rename = "E-400003")]
    RefundLineInvalid,
    #[serde(rename = "E-400004")]
    RefundQuantityTooHigh,
    #[serde(rename = "E-400005")]
    RefundTenderInvalid,
    #[serde(rename = "E-400006")]
    RefundShiftRequired,
    #[serde(rename = "E-400007")]
    RefundShiftNotOpen,
    #[serde(rename = "E-400008")]
    RefundNoteRequired,
    #[serde(rename = "E-600001")]
    ReportRangeReversed,
    #[serde(rename = "E-600002")]
    ReportRangeTooLong,
    #[serde(rename = "E-600003")]
    ExportBusy,
    #[serde(rename = "E-600004")]
    DashboardStreamsFull,
    #[serde(rename = "E-600005")]
    ExpenseNotFound,
    #[serde(rename = "E-700001")]
    PlatformSignInRefused,
    #[serde(rename = "E-700002")]
    InvalidSetupLink,
    #[serde(rename = "E-700003")]
    InvalidSetupCode,
    #[serde(rename = "E-700004")]
    PlatformStaffNotFound,
    #[serde(rename = "E-700005")]
    PlatformLastOwner,
    #[serde(rename = "E-700006")]
    PlatformStaffEmailTaken,
    #[serde(rename = "E-700007")]
    PlatformRoleNotFound,
    #[serde(rename = "E-700008")]
    PlatformRoleNameTaken,
    #[serde(rename = "E-700009")]
    PlatformRoleInUse,
    #[serde(rename = "E-700010")]
    PlatformRoleIsOwner,
    #[serde(rename = "E-700011")]
    PlatformTenantNotFound,
    #[serde(rename = "E-700012")]
    PlatformInvoiceNotFound,
    #[serde(rename = "E-700013")]
    InvoiceAlreadyPaid,
    #[serde(rename = "E-700014")]
    InvoiceTotalChanged,
    #[serde(rename = "E-700015")]
    PaidOnInFuture,
    #[serde(rename = "E-700016")]
    PaidOnBeforeIssue,
    #[serde(rename = "E-700017")]
    PaidPeriodOver,
    #[serde(rename = "E-700018")]
    PlatformRolePermissionsChanged,
    #[serde(rename = "E-700019")]
    TenantNothingToExtend,
    #[serde(rename = "E-700020")]
    TenantStateEndChanged,
    #[serde(rename = "E-700021")]
    TenantExtendedBefore,
    #[serde(rename = "E-700022")]
    TenantExtensionTooLong,
    #[serde(rename = "E-700023")]
    TenantSuspended,
    #[serde(rename = "E-700024")]
    TenantNotSuspended,
    #[serde(rename = "E-700025")]
    TenantGraceTooLong,
}

/// One reason the request failed.
#[derive(Serialize, ToSchema)]
pub(super) struct ErrorDetail {
    #[schema(inline)]
    code: ApiError,
    /// Name of the request field this reason is about, or `_root` when it is not about one field.
    #[schema(min_length = 1, examples("_root"))]
    field: Cow<'static, str>,
    /// Explanation in English for developers. Not meant to be shown to end users.
    #[schema(min_length = 1, examples("No route matches this path."))]
    message: Cow<'static, str>,
}

/// Body of every error response.
#[derive(Serialize, ToSchema)]
pub(super) struct ErrorBody {
    #[schema(schema_with = success_false)]
    success: bool,
    /// Explanation in English for developers. Not meant to be shown to end users.
    #[schema(min_length = 1, examples("No route matches this path."))]
    message: Cow<'static, str>,
    #[schema(schema_with = meta)]
    meta: Meta,
    #[schema(schema_with = error_details)]
    errors: Vec<ErrorDetail>,
    #[schema(schema_with = no_result)]
    result: (),
}

impl ApiError {
    fn parts(self) -> (StatusCode, ErrorBody) {
        let (status, message) = match self {
            Self::NotFound => (StatusCode::NOT_FOUND, "No route matches this path."),
            Self::MethodNotAllowed => (
                StatusCode::METHOD_NOT_ALLOWED,
                "This path does not accept this method. The Allow header lists the methods it does accept.",
            ),
            Self::DatabaseUnavailable => (
                StatusCode::SERVICE_UNAVAILABLE,
                "The database cannot serve the request now. Retry later.",
            ),
            Self::Internal => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "An unexpected error stopped this request. Quote the x-request-id when reporting it.",
            ),
            Self::InvalidBody => (
                StatusCode::BAD_REQUEST,
                "The request body is not valid JSON or does not match the schema of this operation.",
            ),
            Self::PayloadTooLarge => (
                StatusCode::PAYLOAD_TOO_LARGE,
                "The request body is over the size limit of this operation.",
            ),
            Self::RateLimited => (
                StatusCode::TOO_MANY_REQUESTS,
                "Too many requests. Retry after the time in the Retry-After header.",
            ),
            Self::InvalidQuery => (
                StatusCode::BAD_REQUEST,
                "A query or path parameter is missing, malformed or out of range.",
            ),
            Self::IdConflict => (
                StatusCode::CONFLICT,
                "A record with this id exists with other values. Use a new id, or repeat the first request unchanged.",
            ),
            Self::TenantReadOnly => (
                StatusCode::FORBIDDEN,
                "The subscription of the tenant is read-only, so this write is refused. Reads stay open.",
            ),
            Self::InvalidCursor => (
                StatusCode::BAD_REQUEST,
                "The cursor is malformed. Send the `meta.nextCursor` of the previous page unchanged.",
            ),
            Self::InvalidEmail => (
                StatusCode::BAD_REQUEST,
                "The email is not a plain ASCII address of 3 to 254 characters.",
            ),
            Self::InvalidPassword => (
                StatusCode::BAD_REQUEST,
                "The password is not 8 to 128 characters.",
            ),
            Self::InvalidBusinessName => (
                StatusCode::BAD_REQUEST,
                "The business name is empty, over 100 characters, blank at either end, or holds a control character.",
            ),
            Self::InvalidCode => (
                StatusCode::BAD_REQUEST,
                "The code is wrong, expired or tried too often. Ask for a new code.",
            ),
            Self::InvalidTurnstileToken => (
                StatusCode::BAD_REQUEST,
                "The sign-up check failed. Get a new token from the widget and send the request again.",
            ),
            Self::WrongCredentials => (
                StatusCode::UNAUTHORIZED,
                "The email or the password is wrong, or the account cannot sign in.",
            ),
            Self::NotSignedIn => (
                StatusCode::UNAUTHORIZED,
                "There is no live session. Sign in again.",
            ),
            Self::CrossSiteRequest => (
                StatusCode::FORBIDDEN,
                "This request comes from another site or lacks the CSRF token of its session and is refused.",
            ),
            Self::InvalidResetToken => (
                StatusCode::BAD_REQUEST,
                "The reset link is unknown, used or expired. Ask for a new link.",
            ),
            Self::TooManyPasswordChecks => (
                StatusCode::TOO_MANY_REQUESTS,
                "Too many passwords are being checked at once. Retry in a few seconds.",
            ),
            Self::InvalidCurrentPassword => (
                StatusCode::BAD_REQUEST,
                "The current password is wrong, or the account is locked.",
            ),
            Self::PermissionDenied => (
                StatusCode::FORBIDDEN,
                "The signed-in user lacks the permission this operation needs.",
            ),
            Self::InvalidRefreshToken => (
                StatusCode::UNAUTHORIZED,
                "The refresh token is unknown, expired or reused. Sign in again.",
            ),
            Self::InvalidInvitation => (
                StatusCode::BAD_REQUEST,
                "The invitation link is unknown, used, cancelled or expired. Ask for a new invitation.",
            ),
            Self::AccountExists => (
                StatusCode::CONFLICT,
                "The email of the invitation already has an account. Sign in, or reset the password.",
            ),
            Self::InvitationNotFound => (StatusCode::NOT_FOUND, "The invitation is not found."),
            Self::StaffNotInvitable => (
                StatusCode::CONFLICT,
                "The staff profile is inactive, has an account, or has a pending invitation.",
            ),
            Self::RoleIsOwner => (
                StatusCode::FORBIDDEN,
                "The Owner role cannot be edited or deleted.",
            ),
            Self::RoleNameTaken => (
                StatusCode::CONFLICT,
                "A role with this name exists. Names are compared ignoring letter case.",
            ),
            Self::RoleNotFound => (StatusCode::NOT_FOUND, "The role is not found."),
            Self::RoleInUse => (
                StatusCode::CONFLICT,
                "A staff profile holds the role. Change the role of those staff first.",
            ),
            Self::RoleExceedsOwnPermissions => (
                StatusCode::FORBIDDEN,
                "The change involves a role that holds a permission the caller lacks, or a cashier device may not make it for a profile with a back-office account.",
            ),
            Self::LastOwner => (
                StatusCode::CONFLICT,
                "The change would leave the tenant without an active staff profile that holds the Owner role, works in all outlets and has a back-office account.",
            ),
            Self::RolePermissionForbidden => (
                StatusCode::BAD_REQUEST,
                "`roles.manage` is held by the Owner role only, so no other role can list it.",
            ),
            Self::TenderNameTaken => (
                StatusCode::CONFLICT,
                "A tender with this name exists. Names are compared ignoring letter case.",
            ),
            Self::CashTenderCreate => (
                StatusCode::BAD_REQUEST,
                "A cash tender cannot be created, because every tenant has one.",
            ),
            Self::TenderNotFound => (StatusCode::NOT_FOUND, "The tender is not found."),
            Self::CashTenderInactive => (
                StatusCode::CONFLICT,
                "The cash tender cannot be made inactive.",
            ),
            Self::OutletTendersInvalid => (
                StatusCode::BAD_REQUEST,
                "The list must hold the cash tender and only active tenders of the tenant.",
            ),
            Self::PbjtRateTooHigh => (
                StatusCode::BAD_REQUEST,
                "The PBJT rate is above 10 percent, the statutory maximum.",
            ),
            Self::DiscountNameTaken => (
                StatusCode::CONFLICT,
                "A discount with this name exists. Names are compared ignoring letter case.",
            ),
            Self::DiscountValueInvalid => (
                StatusCode::BAD_REQUEST,
                "A percent discount needs a `percent` above 0. An amount discount needs an `amount` of 1 or more. A buy_get discount needs `buyQuantity`, `getQuantity` and `itemIds`, the scope `line` and no beneficiary. No kind takes the values of another.",
            ),
            Self::DiscountNotFound => (StatusCode::NOT_FOUND, "The discount is not found."),
            Self::PrinterLimitReached => (
                StatusCode::CONFLICT,
                "The device holds 5 printers already. Delete one before adding another.",
            ),
            Self::PrinterNotFound => (StatusCode::NOT_FOUND, "The printer is not found."),
            Self::ShiftNotFound => (StatusCode::NOT_FOUND, "The shift is not found."),
            Self::ShiftClosed => (
                StatusCode::CONFLICT,
                "The shift is closed already, so it cannot be closed again.",
            ),
            Self::StaffNotFound => (StatusCode::NOT_FOUND, "The staff profile is not found."),
            Self::InvalidPin => (StatusCode::BAD_REQUEST, "The PIN must be exactly 6 digits."),
            Self::PinTooEasy => (
                StatusCode::BAD_REQUEST,
                "The PIN is too easy to guess. Choose another one.",
            ),
            Self::StaffHasRecords => (
                StatusCode::CONFLICT,
                "A record names the staff profile, so it cannot be deleted. Deactivate it instead.",
            ),
            Self::WrongStaffPin => (StatusCode::FORBIDDEN, "The staff PIN is wrong."),
            Self::StaffPinLocked => (
                StatusCode::FORBIDDEN,
                "The staff profile is locked. Try again later or ask a manager.",
            ),
            Self::StaffNotInOutlet => (
                StatusCode::FORBIDDEN,
                "The staff member cannot act on this device: unknown, deactivated, without a PIN or not in its outlet.",
            ),
            Self::BillingWebOnly => (
                StatusCode::FORBIDDEN,
                "Billing is for the web back office only. Sign in with the session cookie.",
            ),
            Self::InvoiceNotFound => (StatusCode::NOT_FOUND, "The invoice is not found."),
            Self::DeviceNotFound => (StatusCode::NOT_FOUND, "The device is not found."),
            Self::InvalidEnrolmentCode => (
                StatusCode::BAD_REQUEST,
                "The enrolment code is wrong, expired or used. Ask a manager for a new code.",
            ),
            Self::InvalidPublicKey => (
                StatusCode::BAD_REQUEST,
                "The public key is not an EC P-256 key as a 91-byte X.509 SubjectPublicKeyInfo in base64, or the proof does not verify with it.",
            ),
            Self::InvalidDeviceProof => (
                StatusCode::UNAUTHORIZED,
                "The device proof is invalid, or the refresh token is unknown, expired or reused. Try once more after a minute, then enrol the device again.",
            ),
            Self::DeviceRevoked => (StatusCode::FORBIDDEN, "The device is revoked."),
            Self::DeviceLettersUsed => (
                StatusCode::CONFLICT,
                "All 26 device letters of the outlet are in use. Revoke a device of the outlet first.",
            ),
            Self::OutletNotFound => (StatusCode::NOT_FOUND, "The outlet is not found."),
            Self::OutletOutOfScope => (
                StatusCode::FORBIDDEN,
                "The outlet is outside the outlets the caller works in, or the operation needs a caller who works in all outlets.",
            ),
            Self::OutletHasDevices => (
                StatusCode::CONFLICT,
                "The outlet has a device that is not revoked. Revoke its devices first.",
            ),
            Self::OutletArchived => (
                StatusCode::CONFLICT,
                "The outlet is archived and cannot be changed or given to a staff profile.",
            ),
            Self::LegalEntityNotFound => (StatusCode::NOT_FOUND, "The legal entity is not found."),
            Self::StaleDeviceEpoch => (
                StatusCode::CONFLICT,
                "The device epoch is not the current enrolment of the device. Ask for a new enrolment.",
            ),
            Self::CategoryNameTaken => (
                StatusCode::CONFLICT,
                "A category with this name exists. Names are compared ignoring letter case.",
            ),
            Self::CategoryNotFound => (StatusCode::NOT_FOUND, "The category is not found."),
            Self::CategoryHoldsActiveItem => (
                StatusCode::CONFLICT,
                "A category cannot be archived while it holds an active item, and an active item cannot be in an archived category.",
            ),
            Self::BarcodeTaken => (
                StatusCode::CONFLICT,
                "Another active item has this barcode.",
            ),
            Self::CatalogueReferenceMissing => (
                StatusCode::BAD_REQUEST,
                "A category, outlet, modifier group, item or ingredient that the body names does not exist, the ingredient is not an ingredient, or the item is not sold as goods.",
            ),
            Self::ItemNotFound => (StatusCode::NOT_FOUND, "The item is not found."),
            Self::PhotoTypeNotAllowed => (
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "The content type must be image/jpeg, image/png or image/webp.",
            ),
            Self::PhotoUnreadable => (
                StatusCode::BAD_REQUEST,
                "The bytes are not a readable JPEG, PNG or WebP image.",
            ),
            Self::MinChoicesAboveMax => (
                StatusCode::BAD_REQUEST,
                "`minChoices` is above `maxChoices`.",
            ),
            Self::TooFewActiveOptions => (
                StatusCode::BAD_REQUEST,
                "An active group needs at least as many active options as the larger of `minChoices` and 1.",
            ),
            Self::IngredientRepeated => (
                StatusCode::BAD_REQUEST,
                "An option or a recipe names an ingredient more than once.",
            ),
            Self::ModifierGroupNotFound => {
                (StatusCode::NOT_FOUND, "The modifier group is not found.")
            }
            Self::RecipeQuantityNotPositive => (
                StatusCode::BAD_REQUEST,
                "A recipe quantity must be above 0.",
            ),
            Self::PhotoTooLarge => (
                StatusCode::BAD_REQUEST,
                "The image must be at most 8000 pixels on a side and 16 megapixels.",
            ),
            Self::PhotoStorageUnavailable => (
                StatusCode::SERVICE_UNAVAILABLE,
                "The photo storage cannot take the file now or is not set up. Nothing is stored. Retry later.",
            ),
            Self::StockItemNotFound => (
                StatusCode::NOT_FOUND,
                "The item or the stock count is not found, or the item has no stock level to read in this outlet.",
            ),
            Self::ItemNotStocked => (
                StatusCode::CONFLICT,
                "The item is not stocked, so it has no stock to change.",
            ),
            Self::StockQuantityInvalid => (
                StatusCode::BAD_REQUEST,
                "The quantity, the change or the threshold is not a value this operation accepts.",
            ),
            Self::StockCostInvalid => (StatusCode::BAD_REQUEST, "A unit cost must be 0 or more."),
            Self::StockReasonInvalid => (
                StatusCode::BAD_REQUEST,
                "The reason does not fit this operation, or `other` has no note.",
            ),
            Self::StockLinesInvalid => (
                StatusCode::BAD_REQUEST,
                "The lines are empty, more than the operation takes, or name an item twice.",
            ),
            Self::SaleNotFound => (StatusCode::NOT_FOUND, "The sale is not found."),
            Self::RefundNotFound => (StatusCode::NOT_FOUND, "The refund is not found."),
            Self::RefundLineInvalid => (
                StatusCode::BAD_REQUEST,
                "A refund line names a line that is not on the sale, or names a line twice.",
            ),
            Self::RefundQuantityTooHigh => (
                StatusCode::CONFLICT,
                "The quantity is above what remains refundable on the line.",
            ),
            Self::RefundTenderInvalid => (
                StatusCode::BAD_REQUEST,
                "The tender is unknown, is off, or is not accepted at the outlet of the sale.",
            ),
            Self::RefundShiftRequired => (
                StatusCode::BAD_REQUEST,
                "A cash refund and a refund from a device need a shift.",
            ),
            Self::RefundShiftNotOpen => (
                StatusCode::CONFLICT,
                "The shift is not an open shift of the outlet of the sale.",
            ),
            Self::RefundNoteRequired => (
                StatusCode::BAD_REQUEST,
                "A refund for the reason `other` needs a note.",
            ),
            Self::ReportRangeReversed => (
                StatusCode::BAD_REQUEST,
                "`businessDateFrom` is after `businessDateTo`.",
            ),
            Self::ReportRangeTooLong => (
                StatusCode::BAD_REQUEST,
                "A report covers at most 93 days, from `businessDateFrom` to `businessDateTo` included.",
            ),
            Self::ExportBusy => (
                StatusCode::SERVICE_UNAVAILABLE,
                "Another export is running. Retry after the time in the Retry-After header.",
            ),
            Self::DashboardStreamsFull => (
                StatusCode::SERVICE_UNAVAILABLE,
                "The owner dashboard has as many open streams as the service allows. Retry after the time in the Retry-After header.",
            ),
            Self::ExpenseNotFound => (StatusCode::NOT_FOUND, "The expense is not found."),
            Self::PlatformSignInRefused => (
                StatusCode::UNAUTHORIZED,
                "The email, the password or the code is wrong, or the account is locked.",
            ),
            Self::InvalidSetupLink => (
                StatusCode::BAD_REQUEST,
                "The set-up link is unknown, used, replaced or expired. Ask an Owner for a new link.",
            ),
            Self::InvalidSetupCode => (
                StatusCode::BAD_REQUEST,
                "The code is wrong or its 30 seconds are over. Type the code the app shows now.",
            ),
            Self::PlatformStaffNotFound => {
                (StatusCode::NOT_FOUND, "The staff member is not found.")
            }
            Self::PlatformLastOwner => (
                StatusCode::CONFLICT,
                "This is the last Owner who has finished the set-up. Another one must finish it first.",
            ),
            Self::PlatformStaffEmailTaken => (
                StatusCode::CONFLICT,
                "A staff member with this email exists.",
            ),
            Self::PlatformRoleNotFound => (StatusCode::NOT_FOUND, "The role is not found."),
            Self::PlatformRoleNameTaken => (
                StatusCode::CONFLICT,
                "A role with this name exists. Names are compared ignoring letter case.",
            ),
            Self::PlatformRoleInUse => (
                StatusCode::CONFLICT,
                "A staff member has the role. Give those staff another role first.",
            ),
            Self::PlatformRoleIsOwner => (
                StatusCode::FORBIDDEN,
                "The Owner role cannot be changed or deleted.",
            ),
            Self::PlatformTenantNotFound => (StatusCode::NOT_FOUND, "The tenant is not found."),
            Self::PlatformInvoiceNotFound => (StatusCode::NOT_FOUND, "The invoice is not found."),
            Self::InvoiceAlreadyPaid => (StatusCode::CONFLICT, "The invoice is already paid."),
            Self::InvoiceTotalChanged => (
                StatusCode::CONFLICT,
                "The total of the invoice is not the total that was sent. Read the invoice again.",
            ),
            Self::PaidOnInFuture => (
                StatusCode::BAD_REQUEST,
                "The date of the transfer is after today in WIB.",
            ),
            Self::PaidOnBeforeIssue => (
                StatusCode::BAD_REQUEST,
                "The date of the transfer is before the invoice was issued.",
            ),
            Self::PaidPeriodOver => (
                StatusCode::CONFLICT,
                "The date of the transfer gives a period that has already ended.",
            ),
            Self::PlatformRolePermissionsChanged => (
                StatusCode::CONFLICT,
                "The permissions of the role have changed since they were shown. Read the role again.",
            ),
            Self::TenantNothingToExtend => (
                StatusCode::CONFLICT,
                "Neither an unpaid trial nor a grace period of the tenant runs.",
            ),
            Self::TenantStateEndChanged => (
                StatusCode::CONFLICT,
                "The trial or the grace period does not end at the instant that was sent. Read the tenant again.",
            ),
            Self::TenantExtendedBefore => (
                StatusCode::FORBIDDEN,
                "The tenant was extended before. Only the Owner role extends it again.",
            ),
            Self::TenantExtensionTooLong => (
                StatusCode::FORBIDDEN,
                "A role gives at most 30 days on a trial and 14 on a grace period. Only the Owner role gives more.",
            ),
            Self::TenantSuspended => (
                StatusCode::CONFLICT,
                "The tenant is suspended. Read the tenant again.",
            ),
            Self::TenantNotSuspended => (
                StatusCode::CONFLICT,
                "The tenant is not suspended, or its suspension is another one. Read the tenant again.",
            ),
            Self::TenantGraceTooLong => (
                StatusCode::CONFLICT,
                "The grace period would end too late for the tenant to pay its invoice.",
            ),
        };
        (status, self.body(Cow::Borrowed(message)))
    }

    // The request field a code is about. Every other code is about the request as a whole.
    fn field(&self) -> &'static str {
        match self {
            Self::InvalidEmail => "email",
            Self::InvalidPassword => "password",
            Self::InvalidBusinessName => "businessName",
            Self::InvalidTurnstileToken => "turnstileToken",
            Self::InvalidCode | Self::InvalidEnrolmentCode | Self::InvalidSetupCode => "code",
            Self::InvalidPublicKey => "publicKey",
            Self::InvalidResetToken | Self::InvalidInvitation | Self::InvalidSetupLink => "token",
            Self::InvalidCurrentPassword => "currentPassword",
            Self::InvalidCursor => "cursor",
            Self::InvalidPin | Self::PinTooEasy => "pin",
            Self::RoleNameTaken => "name",
            Self::TenderNameTaken => "name",
            Self::CashTenderCreate => "kind",
            Self::CashTenderInactive => "isActive",
            Self::OutletTendersInvalid => "tenderIds",
            Self::PbjtRateTooHigh => "pbjtRate",
            Self::DiscountNameTaken => "name",
            Self::DiscountValueInvalid => "percent",
            Self::CategoryNameTaken => "name",
            Self::CategoryHoldsActiveItem => "isActive",
            Self::BarcodeTaken => "barcode",
            // The header that holds the type, as the pull names `x-lumio-app`.
            Self::PhotoTypeNotAllowed => "content-type",
            Self::MinChoicesAboveMax => "minChoices",
            Self::TooFewActiveOptions => "options",
            // The handler names an outlet by its position, as `unavailableOutletIds.2`.
            Self::CatalogueReferenceMissing => "categoryId",
            // The handler names the position, as `permissions.2`.
            Self::RolePermissionForbidden => "permissions",
            // The handler names the position, as `lines.2.quantity`, when the item is in a list.
            Self::StockQuantityInvalid => "quantity",
            Self::StockCostInvalid => "unitCostAmount",
            Self::StockReasonInvalid => "reason",
            Self::StockLinesInvalid => "lines",
            Self::StockItemNotFound | Self::ItemNotStocked => "itemId",
            // The handler names the position, as `lines.2.saleLineId`, for the two that name a line.
            Self::RefundLineInvalid => "lines",
            Self::RefundQuantityTooHigh => "quantity",
            Self::RefundTenderInvalid => "tenderId",
            Self::RefundShiftRequired | Self::RefundShiftNotOpen => "shiftId",
            Self::RefundNoteRequired => "note",
            Self::ReportRangeReversed => "businessDateFrom",
            Self::ReportRangeTooLong => "businessDateTo",
            Self::PlatformStaffEmailTaken => "email",
            Self::PlatformRoleNameTaken => "name",
            Self::InvoiceTotalChanged => "total",
            Self::PaidOnInFuture | Self::PaidOnBeforeIssue => "paidOn",
            Self::PlatformRolePermissionsChanged => "shownPermissions",
            Self::TenantStateEndChanged => "stateEndsAt",
            Self::TenantExtensionTooLong | Self::TenantGraceTooLong => "days",
            _ => ROOT_FIELD,
        }
    }

    fn body(self, message: Cow<'static, str>) -> ErrorBody {
        ErrorBody {
            success: false,
            message: message.clone(),
            meta: Meta::default(),
            errors: vec![ErrorDetail {
                field: Cow::Borrowed(self.field()),
                code: self,
                message,
            }],
            result: (),
        }
    }
}

impl ApiError {
    /// The response of an error that names another request field than its code usually does, such
    /// as `newPassword` for `E-110002`, which is about `password` elsewhere.
    pub(super) fn into_response_in_field(self, field: impl Into<Cow<'static, str>>) -> Response {
        let (status, mut body) = self.parts();
        let field = field.into();
        for detail in &mut body.errors {
            detail.field = field.clone();
        }
        (status, Json(body)).into_response()
    }

    /// The reason for one part of a request that is refused while the rest is served, such as a row
    /// of an import.
    pub(super) fn detail(self, field: &'static str, message: &'static str) -> ErrorDetail {
        ErrorDetail {
            code: self,
            field: field.into(),
            message: message.into(),
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, body) = self.parts();
        (status, Json(body)).into_response()
    }
}

// So a handler that can also fail with a named field returns `Response` and still uses `?` on an `ApiError`.
impl From<ApiError> for Response {
    fn from(error: ApiError) -> Self {
        error.into_response()
    }
}

// A response of `ApiError::RateLimited` alone has no wait to tell, so this is the only way to send it.
pub(super) fn rate_limited(wait: Duration) -> Response {
    // Rounded up and at least 1: a 0 would tell the client to retry at once and be refused again.
    let seconds = (wait.as_secs() + u64::from(wait.subsec_nanos() > 0)).max(1);
    let (status, body) = rate_limited_body(seconds);
    (
        status,
        [(RETRY_AFTER, HeaderValue::from(seconds))],
        Json(body),
    )
        .into_response()
}

// The 503 of an export that found the one export slot taken and waited for it in vain.
pub(super) fn export_busy(wait: Duration) -> Response {
    busy(ApiError::ExportBusy, wait)
}

// The 503 of an owner dashboard stream that found every place taken.
pub(super) fn dashboard_streams_full(wait: Duration) -> Response {
    busy(ApiError::DashboardStreamsFull, wait)
}

// The 503 of a photo upload that found every place taken.
pub(super) fn photo_uploads_full(wait: Duration) -> Response {
    busy(ApiError::PhotoStorageUnavailable, wait)
}

fn busy(error: ApiError, wait: Duration) -> Response {
    let (status, body) = error.parts();
    (
        status,
        [(RETRY_AFTER, HeaderValue::from(wait.as_secs().max(1)))],
        Json(body),
    )
        .into_response()
}

fn rate_limited_body(retry_after_seconds: u64) -> (StatusCode, ErrorBody) {
    let (status, mut body) = ApiError::RateLimited.parts();
    body.meta.retry_after_seconds = Some(retry_after_seconds);
    (status, body)
}

// The caller's own text says what is wrong with this body, so it replaces the generic message.
pub(super) fn invalid_body(message: String) -> Response {
    invalid_field(ROOT_FIELD, message)
}

// The caller's own text says what is wrong with this query or path parameter, and `field` names it.
pub(super) fn invalid_query(field: impl Into<Cow<'static, str>>, message: String) -> Response {
    field_error(ApiError::InvalidQuery, field.into(), message)
}

// A rule of the body that one field breaks, which the schema alone cannot say.
pub(super) fn invalid_field(field: impl Into<Cow<'static, str>>, message: String) -> Response {
    field_error(ApiError::InvalidBody, field.into(), message)
}

fn field_error(error: ApiError, field: Cow<'static, str>, message: String) -> Response {
    let mut body = error.body(Cow::Owned(message));
    for detail in &mut body.errors {
        detail.field = field.clone();
    }
    (StatusCode::BAD_REQUEST, Json(body)).into_response()
}

// A documented error response of one route: a named component whose example is the error.
macro_rules! response_type {
    ($vis:vis $name:ident, $error:expr, $text:expr) => {
        $vis struct $name;

        impl<'r> ::utoipa::ToResponse<'r> for $name {
            fn response() -> (&'r str, ::utoipa::openapi::RefOr<::utoipa::openapi::Response>) {
                let response = $crate::api::error::error_response($error, $text);
                (stringify!($name), ::utoipa::openapi::RefOr::T(response.build()))
            }
        }
    };
}
pub(super) use response_type;

// A response whose status more than one code can fill, with one named example for each. A 403 of a
// route that a till calls for its staff member ends with `staff_on_till`, which adds what the route
// refuses such a call for (`StaffPrincipal`).
macro_rules! response_examples {
    ($vis:vis $name:ident, $text:literal, [$($example:tt),+ $(,)?], staff_on_till) => {
        $crate::api::error::response_examples!(
            $vis $name,
            concat!(
                $text,
                " A cashier device gets it too when it is revoked (`E-170005`), and when the staff member it calls for cannot sign in on it (`E-160007`) or is locked (`E-160006`).",
            ),
            [
                $($example,)+
                (
                    "deviceRevoked",
                    "The device is revoked.",
                    $crate::api::error::ApiError::DeviceRevoked
                ),
                (
                    "staffNotInOutlet",
                    "The staff member is unknown, deactivated, without a PIN or not in the outlet of the device.",
                    $crate::api::error::ApiError::StaffNotInOutlet
                ),
                (
                    "staffPinLocked",
                    "The staff member is locked.",
                    $crate::api::error::ApiError::StaffPinLocked
                ),
            ]
        );
    };
    ($vis:vis $name:ident, $text:expr, [$(($key:literal, $summary:literal, $error:expr)),+ $(,)?]) => {
        $vis struct $name;

        impl<'r> ::utoipa::ToResponse<'r> for $name {
            fn response() -> (&'r str, ::utoipa::openapi::RefOr<::utoipa::openapi::Response>) {
                let response = $crate::api::error::error_examples_response(
                    $text,
                    [$(($key, $summary, $error)),+],
                );
                (stringify!($name), ::utoipa::openapi::RefOr::T(response.build()))
            }
        }
    };
}
pub(super) use response_examples;

response_type!(
    pub(super) InvalidBodyRequest,
    ApiError::InvalidBody,
    "The body is not valid JSON, does not match the schema, or breaks a rule of one field (`E-100005`). A field rule names the field."
);

response_type!(
    pub(super) IdConflictRefused,
    ApiError::IdConflict,
    "The `id` belongs to a record with other values (`E-100009`)."
);

response_type!(
    pub(super) InvalidQueryRequest,
    ApiError::InvalidQuery,
    "A query or path parameter is missing, malformed or out of range (`E-100008`)."
);

response_examples!(
    pub(super) InvalidQueryOrCursorRequest,
    "A query or path parameter is missing, malformed or out of range (`E-100008`), or the cursor is malformed (`E-100011`).",
    [
        ("invalidQuery", "A query parameter is refused.", ApiError::InvalidQuery),
        ("invalidCursor", "The cursor is malformed.", ApiError::InvalidCursor),
    ]
);

response_examples!(
    pub(super) InvalidBodyOrPathRequest,
    "The body is not valid JSON, does not match the schema, or breaks a rule of one field (`E-100005`, which names the field), or a path parameter is malformed (`E-100008`).",
    [
        ("invalidBody", "The body is refused.", ApiError::InvalidBody),
        ("invalidPath", "A path parameter is malformed.", ApiError::InvalidQuery),
    ]
);

response_type!(
    pub(super) PermissionRefused,
    ApiError::PermissionDenied,
    "The signed-in user lacks the permission the operation needs (`E-110011`)."
);

response_examples!(
    pub(super) StaffReadRefused,
    "The signed-in user or the staff member of a cashier device lacks the permission the operation needs (`E-110011`).",
    [(
        "permission",
        "The user or the staff member lacks the permission.",
        ApiError::PermissionDenied
    )],
    staff_on_till
);

response_examples!(
    pub(super) WriteRefused,
    "A request from another site or without a matching CSRF token (`E-110007`), a user who lacks the permission the operation needs (`E-110011`), or a tenant whose subscription is read-only (`E-100010`).",
    [
        ("crossSite", "The request comes from another site.", ApiError::CrossSiteRequest),
        ("permission", "The user lacks the permission.", ApiError::PermissionDenied),
        ("readOnly", "The tenant is read-only.", ApiError::TenantReadOnly),
    ]
);

response_examples!(
    pub(super) TenantSettingWriteRefused,
    "A request from another site or without a matching CSRF token (`E-110007`), a user who lacks the permission the operation needs (`E-110011`), a user who does not work in all outlets (`E-180002`), or a tenant whose subscription is read-only (`E-100010`).",
    [
        ("crossSite", "The request comes from another site.", ApiError::CrossSiteRequest),
        ("permission", "The user lacks the permission.", ApiError::PermissionDenied),
        ("outOfScope", "The user does not work in all outlets.", ApiError::OutletOutOfScope),
        ("readOnly", "The tenant is read-only.", ApiError::TenantReadOnly),
    ]
);

response_examples!(
    pub(super) StaffTenantWriteRefused,
    "A request from another site or without a matching CSRF token (`E-110007`), a user or a staff member of a cashier device who lacks the permission the operation needs (`E-110011`) or does not work in all outlets (`E-180002`), or a tenant whose subscription is read-only (`E-100010`).",
    [
        (
            "crossSite",
            "The request comes from another site.",
            ApiError::CrossSiteRequest
        ),
        (
            "permission",
            "The user or the staff member lacks the permission.",
            ApiError::PermissionDenied
        ),
        (
            "outOfScope",
            "The user or the staff member does not work in all outlets.",
            ApiError::OutletOutOfScope
        ),
        (
            "readOnly",
            "The tenant is read-only.",
            ApiError::TenantReadOnly
        ),
    ],
    staff_on_till
);

fn error_details() -> Schema {
    let (_, body) = ApiError::NotFound.parts();
    ArrayBuilder::new()
        .items(Ref::from_schema_name(ErrorDetail::name()))
        .min_items(Some(1))
        .description(Some(
            "Why the request failed, never empty. A reason that is not about one request field has the field `_root`.",
        ))
        .examples([serde_json::to_value(body.errors).expect("error details serialise to JSON")])
        .into()
}

// The examples are serialised from the bodies the service really sends, so they cannot drift.
pub(super) fn error_response(error: ApiError, description: &str) -> ResponseBuilder {
    let (_, body) = error.parts();
    ResponseBuilder::new().description(description).content(
        "application/json",
        ContentBuilder::new()
            .schema(Some(Ref::from_schema_name(ErrorBody::name())))
            .example(Some(
                serde_json::to_value(body).expect("an error body serialises to JSON"),
            )),
    )
}

fn retry_after_header() -> HeaderBuilder {
    HeaderBuilder::new()
        .description(Some(
            "Only with `E-100007`. Whole seconds to wait before the same request can pass, at least 1. The same number is in `meta.retryAfterSeconds`.",
        ))
        .schema(Some(
            ObjectBuilder::new()
                .schema_type(Type::Integer)
                .minimum(Some(1))
                .examples([EXAMPLE_RETRY_AFTER_SECONDS]),
        ))
}

// The header of a 503 that says to wait, which has no `meta.retryAfterSeconds`.
pub(super) fn busy_retry_after_header(code: &str) -> HeaderBuilder {
    HeaderBuilder::new()
        .description(Some(format!(
            "Only with `{code}`. Whole seconds to wait before the same request can pass, at least 1."
        )))
        .schema(Some(
            ObjectBuilder::new()
                .schema_type(Type::Integer)
                .minimum(Some(1))
                .examples([EXAMPLE_RETRY_AFTER_SECONDS]),
        ))
}

fn rate_limited_example() -> serde_json::Value {
    let (_, body) = rate_limited_body(EXAMPLE_RETRY_AFTER_SECONDS);
    serde_json::to_value(body).expect("an error body serialises to JSON")
}

fn rate_limited_response() -> ResponseBuilder {
    ResponseBuilder::new()
        .description("A request budget is used up: one of the client, or one of the whole service where the operation says so. Nothing of the request was done. Retry after `Retry-After` seconds.")
        .header(RETRY_AFTER.as_str(), retry_after_header().build())
        .content(
        "application/json",
        ContentBuilder::new()
            .schema(Some(Ref::from_schema_name(ErrorBody::name())))
            .example(Some(rate_limited_example())),
    )
}

// The same 429 status also carries `E-110009` on the operations that hash a password, and one
// operation response has only one entry per status, so that response shows both.
fn rate_limited_or_busy_response() -> ResponseBuilder {
    let (_, busy) = ApiError::TooManyPasswordChecks.parts();
    let example = |summary: &str, value| {
        ExampleBuilder::new()
            .summary(summary)
            .value(Some(value))
            .build()
    };
    ResponseBuilder::new()
        .description("Either a request budget of the client is used up (`E-100007`), or two passwords or PINs are already being hashed (`E-110009`). In both nothing of the request was done and the code, token, password or PIN is unchanged. The first has `Retry-After` and `meta.retryAfterSeconds`. The second says to retry in a few seconds.")
        .header(RETRY_AFTER.as_str(), retry_after_header().build())
        .content(
            "application/json",
            ContentBuilder::new()
                .schema(Some(Ref::from_schema_name(ErrorBody::name())))
                .examples_from_iter([
                    (
                        "rateLimited",
                        example("A request budget is used up.", rate_limited_example()),
                    ),
                    (
                        "busy",
                        example(
                            "Two passwords or PINs are already being hashed.",
                            serde_json::to_value(busy).expect("an error body serialises to JSON"),
                        ),
                    ),
                ]),
        )
}

pub(super) fn error_examples_response<const N: usize>(
    description: &str,
    examples: [(&str, &str, ApiError); N],
) -> ResponseBuilder {
    ResponseBuilder::new().description(description).content(
        "application/json",
        ContentBuilder::new()
            .schema(Some(Ref::from_schema_name(ErrorBody::name())))
            .examples_from_iter(examples.map(|(key, summary, error)| {
                let (_, body) = error.parts();
                let example = ExampleBuilder::new()
                    .summary(summary)
                    .value(Some(
                        serde_json::to_value(body).expect("an error body serialises to JSON"),
                    ))
                    .build();
                (key, example)
            })),
    )
}

fn cross_site_response() -> ResponseBuilder {
    error_response(
        ApiError::CrossSiteRequest,
        "A browser on another site sent a request with a method other than GET, HEAD, OPTIONS or TRACE, or any request to a path under `/platform`, or a request with such a method came with a session cookie and an `x-csrf-token` header that is missing or does not match the session.",
    )
}

fn payload_too_large_response() -> ResponseBuilder {
    error_response(
        ApiError::PayloadTooLarge,
        "The request body is over the size limit of the operation.",
    )
}

// A layer sends the 403 before any route runs, and every unsafe operation can return it, as can
// every operation under `/platform`. Routes name it with `response = CrossSiteRequest`, which
// references the component of `document`.
pub(super) struct CrossSiteRequest;

impl<'r> ToResponse<'r> for CrossSiteRequest {
    fn response() -> (&'r str, RefOr<OpenApiResponse>) {
        (CROSS_SITE_COMPONENT, cross_site_response().build().into())
    }
}

// A layer sends the 429 before any route runs, so every operation of a limited route can return it.
pub(super) struct RateLimited;

impl<'r> ToResponse<'r> for RateLimited {
    fn response() -> (&'r str, RefOr<OpenApiResponse>) {
        (
            RATE_LIMITED_COMPONENT,
            rate_limited_response().build().into(),
        )
    }
}

// For the operations that can also answer `E-110009`.
pub(super) struct RateLimitedOrBusy;

impl<'r> ToResponse<'r> for RateLimitedOrBusy {
    fn response() -> (&'r str, RefOr<OpenApiResponse>) {
        (
            RATE_LIMITED_OR_BUSY_COMPONENT,
            rate_limited_or_busy_response().build().into(),
        )
    }
}

fn internal_response() -> ResponseBuilder {
    error_response(
        ApiError::Internal,
        "An unexpected error stopped the request. The cause is logged, never returned.",
    )
}

// For an operation that can send the 500 itself, not only through the panic handler.
pub(super) struct Internal;

impl<'r> ToResponse<'r> for Internal {
    fn response() -> (&'r str, RefOr<OpenApiResponse>) {
        (INTERNAL_COMPONENT, internal_response().build().into())
    }
}

fn database_unavailable_response() -> ResponseBuilder {
    error_response(
        ApiError::DatabaseUnavailable,
        "PostgreSQL could not be reached or ended the connection, no pooled connection was free in time, a statement ran past its time limit, or PostgreSQL stopped the request to end a deadlock.",
    )
}

// The 503 of `exportReport`, which is the database or another export that holds the one slot.
pub(super) struct ExportUnavailable;

impl<'r> ToResponse<'r> for ExportUnavailable {
    fn response() -> (&'r str, RefOr<OpenApiResponse>) {
        let response = error_examples_response(
            "PostgreSQL could not be reached or ended the connection, no pooled connection was free in time, or a statement ran past its time limit (`E-100004`), or another export holds the one export slot and it did not come free in 30 seconds (`E-600003`, with `Retry-After`).",
            [
                (
                    "databaseUnavailable",
                    "The database cannot serve the request.",
                    ApiError::DatabaseUnavailable,
                ),
                (
                    "exportBusy",
                    "Another export holds the one export slot.",
                    ApiError::ExportBusy,
                ),
            ],
        )
        .header(RETRY_AFTER.as_str(), busy_retry_after_header("E-600003").build());
        (EXPORT_UNAVAILABLE_COMPONENT, response.build().into())
    }
}

// The 503 of `streamOwnerDashboard`, which is the database or the cap on open streams.
pub(super) struct StreamUnavailable;

impl<'r> ToResponse<'r> for StreamUnavailable {
    fn response() -> (&'r str, RefOr<OpenApiResponse>) {
        let response = error_examples_response(
            "PostgreSQL could not be reached or ended the connection, no pooled connection was free in time, or a statement ran past its time limit (`E-100004`), or a limit on open streams is reached: 50 in all, 10 of one tenant or 5 of one sign-in of the app (`E-600004`, with `Retry-After`).",
            [
                (
                    "databaseUnavailable",
                    "The database cannot serve the request.",
                    ApiError::DatabaseUnavailable,
                ),
                (
                    "streamsFull",
                    "Every place for a stream is taken.",
                    ApiError::DashboardStreamsFull,
                ),
            ],
        )
        .header(RETRY_AFTER.as_str(), busy_retry_after_header("E-600004").build());
        (STREAM_UNAVAILABLE_COMPONENT, response.build().into())
    }
}

// Every operation that touches the database can return the 503.
pub(super) struct DatabaseUnavailable;

impl<'r> ToResponse<'r> for DatabaseUnavailable {
    fn response() -> (&'r str, RefOr<OpenApiResponse>) {
        (
            DATABASE_UNAVAILABLE_COMPONENT,
            database_unavailable_response().build().into(),
        )
    }
}

fn not_signed_in_response() -> ResponseBuilder {
    error_response(
        ApiError::NotSignedIn,
        "The request has no session cookie and no bearer token, or both, or its credential is unknown, of another kind, signed out, revoked or expired. A route that takes only the cookie refuses a bearer token. A cashier device gets it too when the operation needs its `x-lumio-staff` header and the header is missing or does not fit.",
    )
}

// The session extractor sends the 401 for every operation that needs a session.
pub(super) struct NotSignedIn;

impl<'r> ToResponse<'r> for NotSignedIn {
    fn response() -> (&'r str, RefOr<OpenApiResponse>) {
        (
            NOT_SIGNED_IN_COMPONENT,
            not_signed_in_response().build().into(),
        )
    }
}

// The body extractor sends the 413 for every operation that takes a body.
pub(super) struct PayloadTooLarge;

impl<'r> ToResponse<'r> for PayloadTooLarge {
    fn response() -> (&'r str, RefOr<OpenApiResponse>) {
        (
            PAYLOAD_TOO_LARGE_COMPONENT,
            payload_too_large_response().build().into(),
        )
    }
}

// The 404 and 405 come from the router's fallbacks and the 500 from the panic handler, not from
// any one route, so no operation can declare them. They are reusable responses that clients and
// tools can reference by name.
pub(super) fn document(components: ComponentsBuilder) -> ComponentsBuilder {
    let allow = ObjectBuilder::new()
        .schema_type(Type::String)
        .examples(["GET,HEAD"]);
    components
        .schema_from::<ErrorBody>()
        .schema_from::<ErrorDetail>()
        .response(
            NOT_FOUND_COMPONENT,
            error_response(ApiError::NotFound, "No route matches the request path."),
        )
        .response(
            METHOD_NOT_ALLOWED_COMPONENT,
            error_response(
                ApiError::MethodNotAllowed,
                "The path exists but does not accept the request method.",
            )
            .header_ref(ALLOW, Ref::new(format!("#/components/headers/{ALLOW}"))),
        )
        .response(INTERNAL_COMPONENT, internal_response())
        .response(CROSS_SITE_COMPONENT, cross_site_response())
        .response(NOT_SIGNED_IN_COMPONENT, not_signed_in_response())
        .response(RATE_LIMITED_COMPONENT, rate_limited_response())
        .response(
            RATE_LIMITED_OR_BUSY_COMPONENT,
            rate_limited_or_busy_response(),
        )
        .response(PAYLOAD_TOO_LARGE_COMPONENT, payload_too_large_response())
        .response(
            DATABASE_UNAVAILABLE_COMPONENT,
            database_unavailable_response(),
        )
        .header(
            ALLOW,
            HeaderBuilder::new()
                .description(Some("Comma-separated methods this path accepts."))
                .schema(Some(allow))
                .build(),
        )
}

pub(super) fn identity_error(error: IdentityError) -> ApiError {
    match error {
        IdentityError::WrongCode => ApiError::InvalidCode,
        IdentityError::ResetTokenRefused => ApiError::InvalidResetToken,
        IdentityError::CurrentPasswordRefused => ApiError::InvalidCurrentPassword,
        IdentityError::RefreshTokenRefused => ApiError::InvalidRefreshToken,
        IdentityError::InvitationRefused => ApiError::InvalidInvitation,
        IdentityError::AccountExists => ApiError::AccountExists,
        IdentityError::Hash(HashError::Busy) => ApiError::TooManyPasswordChecks,
        IdentityError::Database(error) => database_error(error),
        error => {
            tracing::error!(%error, "identity operation failed");
            ApiError::Internal
        }
    }
}

fn raised_by_database(error: &DbErr) -> Option<&dyn DatabaseError> {
    let (DbErr::Query(RuntimeErr::SqlxError(error)) | DbErr::Exec(RuntimeErr::SqlxError(error))) =
        error
    else {
        return None;
    };
    error.as_database_error()
}

/// The SQLSTATE of an error that the database raised.
pub(super) fn sqlstate(error: &DbErr) -> Option<String> {
    raised_by_database(error)?.code().map(Cow::into_owned)
}

/// The constraint that an error from the database names, if any.
pub(super) fn constraint(error: &DbErr) -> Option<String> {
    raised_by_database(error)?.constraint().map(str::to_owned)
}

// No connection could be had, or the network or PostgreSQL ended it under a statement. SQLSTATE
// class 08 is a connection exception, 57P01 to 57P03 are a shutdown, a crash or a start of the
// server, and 25P03 is the idle-in-transaction timeout.
fn database_unavailable(error: &DbErr) -> bool {
    match error {
        DbErr::ConnectionAcquire(_) | DbErr::Conn(_) => true,
        DbErr::Query(RuntimeErr::SqlxError(error)) | DbErr::Exec(RuntimeErr::SqlxError(error)) => {
            match &**error {
                sqlx::Error::Io(_) => true,
                sqlx::Error::Database(error) => error.code().is_some_and(|code| {
                    code.starts_with("08")
                        || matches!(&*code, "57P01" | "57P02" | "57P03" | "25P03")
                }),
                _ => false,
            }
        }
        _ => false,
    }
}

pub(super) fn database_error(error: DbErr) -> ApiError {
    match error {
        // A commit that lost its answer may be stored, so a client repeats a write with the same id
        // (docs/contract/conventions.md, "Shared failures").
        error if database_unavailable(&error) => {
            tracing::error!(%error, "database unavailable");
            ApiError::DatabaseUnavailable
        }
        // A statement past its `statement_timeout` (SQLSTATE 57014), such as a report on a very
        // large day. It cannot be served now, and the same request can succeed once the load is
        // lower, which is what E-100004 tells a client.
        error if sqlstate(&error).as_deref() == Some("57014") => {
            tracing::error!(%error, "statement timed out");
            ApiError::DatabaseUnavailable
        }
        // PostgreSQL stopped this transaction to end a deadlock (SQLSTATE 40P01), and the same
        // request works when it is sent again. It is no `ERROR`, because every `ERROR` calls a
        // person (docs/runbook.md, "Alerts").
        error if sqlstate(&error).as_deref() == Some("40P01") => {
            tracing::warn!(%error, "stopped to end a deadlock");
            ApiError::DatabaseUnavailable
        }
        error => {
            tracing::error!(%error, "database operation failed");
            ApiError::Internal
        }
    }
}

// A value that the API does not know, read from a column that holds one of its names, is a fault of
// the server: it is logged and answered as `E-100001`, and never passed on.
pub(super) fn internal(what: &str, value: &str) -> ApiError {
    tracing::error!(value, "a stored {what} is not one the API knows");
    ApiError::Internal
}

#[cfg(test)]
mod tests {
    use std::{error::Error, fmt, sync::Arc};

    use sqlx::error::ErrorKind;

    use super::*;

    #[derive(Debug)]
    struct Raised(&'static str);

    impl fmt::Display for Raised {
        fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("raised by the database")
        }
    }

    impl Error for Raised {}

    impl DatabaseError for Raised {
        fn message(&self) -> &str {
            "raised by the database"
        }

        fn code(&self) -> Option<Cow<'_, str>> {
            Some(Cow::Borrowed(self.0))
        }

        fn as_error(&self) -> &(dyn Error + Send + Sync + 'static) {
            self
        }

        fn as_error_mut(&mut self) -> &mut (dyn Error + Send + Sync + 'static) {
            self
        }

        fn into_error(self: Box<Self>) -> Box<dyn Error + Send + Sync + 'static> {
            self
        }

        fn kind(&self) -> ErrorKind {
            ErrorKind::Other
        }
    }

    fn query(error: sqlx::Error) -> DbErr {
        DbErr::Query(RuntimeErr::SqlxError(Arc::new(error)))
    }

    fn raised(code: &'static str) -> DbErr {
        query(sqlx::Error::Database(Box::new(Raised(code))))
    }

    fn broken() -> sqlx::Error {
        sqlx::Error::Io(std::io::ErrorKind::UnexpectedEof.into())
    }

    #[test]
    fn a_timeout_and_a_deadlock_are_the_unavailable_database_and_any_other_failure_is_internal() {
        for code in ["57014", "40P01"] {
            assert!(matches!(
                database_error(raised(code)),
                ApiError::DatabaseUnavailable
            ));
        }
        assert!(matches!(
            database_error(raised("23505")),
            ApiError::Internal
        ));
    }

    #[test]
    fn a_connection_that_broke_under_a_statement_is_the_unavailable_database() {
        let errors = [
            query(broken()),
            DbErr::Exec(RuntimeErr::SqlxError(Arc::new(broken()))),
            raised("08006"),
            raised("57P01"),
            raised("57P02"),
            raised("57P03"),
            raised("25P03"),
        ];
        for error in errors {
            let shown = format!("{error:?}");
            assert!(
                matches!(database_error(error), ApiError::DatabaseUnavailable),
                "{shown}"
            );
        }
    }
}
