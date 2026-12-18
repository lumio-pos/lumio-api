# Selling settings contract draft

Draft for owner review. Release 1 only. All paths take the `/api` prefix (team item 22, working default, the owner still decides the prefix with `lumio-web` O3). No code is written.

## Scope

- Tenders: cash plus configurable non-cash tenders (EDC card, EDC QRIS, static QRIS, bank transfer) that the cashier confirms, with an optional reference number. No payment gateway. Basis: owner decision 10 December 2026 (Q8) and `CLAUDE.md` "Fixed". The per-outlet tender list is a first slice that is a proposal (`client-needs.md`, "Tenancy and configuration").
- PBJT rate per tenant with an outlet override. Basis: owner decision 17 December 2026.
- One tenant switch says whether item prices include PBJT or PBJT is added on top of them. The switch is per tenant and an outlet cannot override it. Basis: owner decision of 18 December 2026 (C4). The formulas for each mode and the initial value are proposals (N10, N11, N12).
- Release 1 has no service charge. Basis: assessment (C5), because no owner decision or release 1 list names it.
- Release 1 has no cash rounding. Basis: assessment (Q21).
- The bill calculation order, as far as settings need it. Basis: proposal (N11).
- Discounts: no ceiling, a manager creates them, a cashier picks from them, a manual discount is a role permission. Basis: owner decision 17 December 2026. The record fields are a proposal (O1). The employee discount waits on O6. `requiresBeneficiary` on the discount is a proposal for it.
- Receipt settings per outlet (header, footer, paper width), the order ticket switch per outlet, and printer records per device. No printing on the server. Basis: owner decision 11 December 2026 for the ticket and its switch. The settings shape is assessment (`client-needs.md`, "Receipt and printer settings"), so a proposal (O1).
- Promotions in release 1 are the discounts that a manager creates and a cashier picks. Basis: owner decision of 18 December 2026 (C8), on top of the decision of 17 December 2026. Automatic promotions, such as time windows or buy-two-get-one rules, wait for a later phase.
- PBJT is set per item. Each item has the flag `isTaxed`, on by default, and the bill applies PBJT only to lines whose item is taxed. Basis: owner decision of 18 December 2026 (C107). The flag lives in the catalogue area.
- Settings are edited online in the web back office. Devices read them through sync. The server never recomputes a bill, because the device price and amounts are accepted as facts (`fnb-and-retail-logic.md`, assessment).

## Resources

IDs are UUID strings. Times are RFC 3339 instants. A percent or rate is a decimal string (team item 18, fractions travel as strings). Money is whole rupiah as `integer` with `format: int64`. Enum values are snake_case. A list result is the array itself, and paging facts travel in `meta`.

### Tender

A way a customer can pay, defined once per tenant. Basis: Q8 and proposal (O1).

| Field | Type and format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| `id` | string, uuid | required | read-only | Tender id. |
| `kind` | string, enum `TenderKind` | required | cannot change after create | Kind of tender. |
| `name` | string | required | 1 to 40 chars, unique per tenant | Label the cashier and the day-close report show, such as "BCA EDC". |
| `isActive` | boolean | required | | An inactive tender is hidden from new sales and kept for old ones. |
| `sortOrder` | integer, int32 | required | 0 or more | Position in the cashier list, lowest first. |
| `createdAt` | string, date-time | required | read-only | |
| `updatedAt` | string, date-time | required | read-only | |

Enum `TenderKind`:

- `cash`: cash. One per tenant, created with the tenant.
- `edc_card`: card paid on an EDC terminal that the cashier confirms.
- `edc_qris`: QRIS paid on an EDC terminal that the cashier confirms.
- `static_qris`: the merchant's printed static QRIS code that the cashier confirms.
- `bank_transfer`: bank transfer that the cashier confirms.

The reference number is not a tender field. It belongs to the payment on the sale (sale area) and is always optional (Q8).

### OutletTenderSelection (request body)

| Field | Type and format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| `tenderIds` | array of string, uuid | required | 1 to 20 items, unique, each an active tender of the tenant, must include the `cash` tender | Tenders this outlet accepts, in cashier order (array position). |

### BillSettings

Tenant-wide settings for how a bill is built. One per tenant.

| Field | Type and format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| `pbjtRate` | string, decimal | required | pattern `^(0\|[1-9][0-9]?)(\.[0-9]{1,2})?$`, 0 to 10 | PBJT percent. The tenant enters it. Initial value `"0"`, which applies no PBJT. The ceiling of 10 is the statutory maximum in `indonesia-payments-and-tax.md`. Basis: owner decision 17 December 2026 for the setting, proposal for the range. |
| `isTaxInclusive` | boolean | required | | `true` when item prices already contain PBJT, `false` when PBJT is added on top. One switch for the tenant, so every outlet bills the same way. Decided: owner, 18 December 2026. The initial value `false` is a proposal (N10). |
| `updatedAt` | string, date-time | required | read-only | |

### OutletBillSettings

Overrides of `BillSettings` for one outlet. A null field means "use the tenant value". Only fields that an outlet can override are listed.

| Field | Type and format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| `outletId` | string, uuid | required | read-only | The outlet. |
| `pbjtRate` | string, decimal | nullable | same as tenant `pbjtRate` | PBJT override. Decided: owner, 17 December 2026. |
| `updatedAt` | string, date-time | required | read-only | |

### Bill calculation order (not a schema)

The two price modes come from the owner decision of 18 December 2026 (C4). The steps, the formulas and the rest are proposals that wait on N11 and the rounding rule of team item 18. The device computes the bill and the server stores it as sent.

1. Line amount: item price as the tenant entered it, plus modifiers, times quantity (items area).
2. Discounts: line discounts, then order discounts (discounts have no ceiling, so a bill can reach 0). An order discount is spread before tax across all lines in proportion to each line's `netAmount`, so lines of items that are not taxed take their share too (C97).
3. PBJT, by `isTaxInclusive`, on the lines whose item has `isTaxed` true. A line of an item with `isTaxed` false carries no tax and adds nothing to the base. The amount after discounts below means the sum over the taxed lines only:
   - `false`, PBJT on top: the base is the amount after discounts. PBJT is the base times `pbjtRate`. It is added, so the bill total is the untaxed lines plus the base plus PBJT.
   - `true`, PBJT inside the price: the amount after discounts already contains PBJT. PBJT is that amount times `pbjtRate` divided by 100 plus `pbjtRate`, and the base is the amount less PBJT. Nothing is added, so PBJT does not change the bill total.

Each percent amount is rounded half up to whole rupiah per bill, not per line (team item 18, working default). An order discount is split across all lines, and the tax across the taxed lines, in proportion to each line's `netAmount`, rounded half up, and the last line takes the remainder (N11). The device reads `isTaxed` from the item it last pulled, and the sale line keeps the answer (`taxRatePercent` null, sync area). Discount and PBJT are each stored as their own amount on the sale. The sale carries the mode that applied (`isTaxInclusive` on the sale, sync area), also when it has no tax line, so a later change of the switch never changes a sale that exists.

### Discount

A discount a manager creates and a cashier picks. Basis: owner decision 17 December 2026 for who creates and picks, no ceiling and the manual permission. Fields are a proposal (O1).

| Field | Type and format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| `id` | string, uuid | required | read-only | Discount id. |
| `name` | string | required | 1 to 60 chars, unique per tenant | Label shown to the cashier and snapshotted on the sale line. |
| `kind` | string, enum `DiscountKind` | required | cannot change after create | How the value is read. |
| `percent` | string, decimal | nullable | pattern `^(0\|[1-9][0-9]?)(\.[0-9]{1,2})?$\|^100$`, greater than 0, at most 100. Set only when `kind` is `percent`. | Percent off. 100 makes the base free. This is a validity rule, not a ceiling on what a role may give. |
| `amount` | integer, int64 | nullable | minimum 1. Set only when `kind` is `amount`. | Rupiah off. |
| `scope` | string, enum `DiscountScope` | required | | Where the discount applies. |
| `requiresBeneficiary` | boolean | required | | True when the cashier must pick a staff member as beneficiary when applying it, as for an employee discount. The sale line discount then carries `beneficiaryStaffId`. Proposal (O6). |
| `isActive` | boolean | required | | An inactive discount is hidden from new sales and kept for old ones. |
| `createdAt` | string, date-time | required | read-only | |
| `updatedAt` | string, date-time | required | read-only | |

Enum `DiscountKind`:

- `percent`: a percent of the base. `percent` is set, `amount` is null.
- `amount`: a fixed rupiah amount. `amount` is set, `percent` is null.

Enum `DiscountScope` (proposal, waits on N4):

- `line`: applies to one sale line.
- `order`: applies to the whole order and is allocated to lines on the sale.

A discount applies in every outlet. It has no outlet list (C11). Employee discount rules (which staff, how much, how often) wait on O6. `requiresBeneficiary` only says that a beneficiary is picked.

A manual discount (an amount or percent the cashier types) is not a `Discount` record. It is a permission in the role (owner decision, 17 December 2026, the name `sales.manual-discount` is a proposal, roles PRD LUM-A-32) and is recorded on the sale line by the sale area.

### ReceiptSettings

Receipt and order ticket settings of one outlet. One per outlet, created with the outlet.

| Field | Type and format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| `outletId` | string, uuid | required | read-only | The outlet. |
| `headerText` | string | nullable | max 300 chars, line breaks allowed | Text printed above the receipt body. Null prints nothing. |
| `footerText` | string | nullable | max 300 chars, line breaks allowed | Text printed below the receipt body. Null prints nothing. |
| `paperWidth` | string, enum `PaperWidth` | required | | Width of the paper the counter printer uses. |
| `orderTicketEnabled` | boolean | required | | Whether the order ticket prints as a second slip after the receipt. Initial value `true`. Decided: owner, 11 December 2026 (an outlet can switch it off). The initial value is assessment. |
| `updatedAt` | string, date-time | required | read-only | |

Enum `PaperWidth` (values are a proposal, O1):

- `mm58`: 58 mm roll.
- `mm80`: 80 mm roll.

### DevicePrinter

A printer a cashier device prints to. Proposal (O1).

| Field | Type and format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| `id` | string, uuid | required | read-only | Printer record id. |
| `deviceId` | string, uuid | required | read-only | The device that owns it. |
| `name` | string | required | 1 to 40 chars | Label, such as "Counter". |
| `connection` | string, enum `PrinterConnection` | required | | How the device reaches the printer. |
| `address` | string | required | 1 to 100 chars | Bluetooth MAC address, or `host:port` for a network printer, or the USB identifier the device reports. |
| `paperWidth` | string, enum `PaperWidth` | nullable | | Overrides the outlet paper width for this printer. Null uses the outlet value. |
| `isDefault` | boolean | required | at most one true per device | The printer for receipts and order tickets. |
| `createdAt` | string, date-time | required | read-only | |
| `updatedAt` | string, date-time | required | read-only | |

Enum `PrinterConnection`:

- `bluetooth`: Bluetooth thermal printer.
- `usb`: printer on a USB cable.
- `network`: printer on the local network by IP address.

Cable printing on Windows comes with the desktop cashier after release 1, so `usb` is for Android only now.

### Paging

For list operations (team item 20, working default C: bounded lists use offset paging with a total). Query parameters `page` (integer, from 1, default 1), `pageSize` (integer, 1 to 200, default 50) and `sort`. `meta` carries `page`, `pageSize` and `total`. The names are a proposal for the team, because item 20 leaves them open. `result` is the array of rows. `sort` is a field name, with a leading `-` for descending.

## Operations

Common to every operation below, unless the operation says otherwise.

- Path prefix: `/api`.
- Credential: back-office session cookie with the CSRF header on unsafe methods (team items 3 and 23), or the device token where an operation names the cashier device.
- Tenant comes from the credential. No tenant id in any path.
- Permission names are proposals for the roles area to settle, in the form `<area>.<action>`: `selling-settings.view` for reads, and `tenders.manage`, `bill-settings.manage`, `discounts.manage`, `receipt-settings.manage`, `printers.manage` for writes.
- Common errors, all with the `ErrorBody` envelope:
  - 401: a block 11 code, no valid credential.
  - 403: a block 11 code, the role lacks the permission, or the outlet is outside the caller's scope.
  - 404: `E-100002` for an unknown route.
  - 400: shared block 10 code, not assigned yet, for a bad body or an invalid query parameter. One `errors` entry per bad field. The status is a team point (Team 19).
  - 500: `E-100001`.
  - 503: `E-100004`.
- Error block for this area: `14`, "Selling settings".
- A write that changes a setting is audited in the same transaction (roles area). It never changes a sale that already exists, because sale lines hold snapshots. Devices see the change at their next sync.
- Read-only tenant (lapsed): reads stay allowed. Whether writes are refused waits on the billing area's question on writes by a read-only tenant. If refused, the code is shared block 10 code, not assigned yet.
- Every create takes a client-made `id` (C86, working default). A repeat with the same `id` and the same body returns the stored record with status 200. A repeat with another body is 409 with a shared block 10 code, not assigned yet. The unique name rule still applies.

### listTenders

- Method and path: `GET /api/tenders`
- Tag: `tenders`
- Caller: web back office.
- Auth and permission: session. `selling-settings.view`.
- Request: query `page`, `pageSize`, `sort` (`sortOrder`, `name`, `createdAt`, default `sortOrder`), `isActive` (boolean filter), `kind` (`TenderKind` filter).
- Response: 200, `result` is an array of `Tender`. Offset paging with `total` in `meta`.
- Errors: common set.
- Rules: returns inactive tenders unless `isActive=true`. Cashier devices do not call it. They get tenders from the outlet pull entity.
- Status: Working default for paging (team item 20). The tender list is a Proposal (O1).

### createTender

- Method and path: `POST /api/tenders`
- Tag: `tenders`
- Caller: web back office.
- Auth and permission: session with CSRF. `tenders.manage`.
- Request: body `TenderCreate`: `id` (uuid, client-made, C86), `kind` (not `cash`), `name`, `isActive` (default true), `sortOrder` (default last).
- Response: 201, `result` is `Tender`. 200 on a repeat of the same `id` and body.
- Errors: 409 shared block 10 code, not assigned yet: `id` used with another body. 409 `E-140001` a tender with this name exists. 400 `E-140002` kind `cash` cannot be created, because one exists per tenant. 400 shared block 10 code, not assigned yet, otherwise.
- Rules: the tender is not enabled at any outlet until `replaceOutletTenders` adds it. The four non-cash kinds are the only ones (Q8). No gateway kinds exist in release 1.
- Status: Proposal (O1). The kinds are Decided (Q8).

### updateTender

- Method and path: `PATCH /api/tenders/{tenderId}`
- Tag: `tenders`
- Caller: web back office.
- Auth and permission: session with CSRF. `tenders.manage`.
- Request: path `tenderId` (uuid). Body `TenderUpdate`: any of `name`, `isActive`, `sortOrder`. `kind` cannot change.
- Response: 200, `result` is `Tender`.
- Errors: 404 `E-140003` tender not found. 409 `E-140001` name taken. 409 `E-140004` the `cash` tender cannot be made inactive. 400 shared block 10 code, not assigned yet.
- Rules: making a tender inactive removes it from the outlet tender list at once and from devices at their next sync (`DeviceOutletConfig`, sync). A sale a device made offline with it is still accepted at ingest. Outlet selections keep the id and ignore it while inactive.
- Status: Proposal (O1, N8).

### listOutletTenders

- Method and path: `GET /api/outlets/{outletId}/tenders`
- Tag: `tenders`
- Caller: web back office.
- Auth and permission: session. `selling-settings.view`.
- Request: path `outletId` (uuid). Query `page`, `pageSize`.
- Response: 200, `result` is an array of `Tender`, in cashier order, including inactive tenders still selected. Offset paging with `total`.
- Errors: common set. 404 with the outlet-not-found code of the outlets area.
- Rules: a new outlet starts with the `cash` tender only (proposal).
- Status: Proposal (O1). Per-outlet tenders are marked "First slice is a proposal" in `client-needs.md`.

### replaceOutletTenders

- Method and path: `PUT /api/outlets/{outletId}/tenders`
- Tag: `tenders`
- Caller: web back office.
- Auth and permission: session with CSRF. `tenders.manage`.
- Request: path `outletId`. Body `OutletTenderSelection`.
- Response: 200, `result` is an array of `Tender` with the new selection.
- Errors: 404 outlet-not-found code of the outlets area. 400 `E-140005` the list lacks the `cash` tender or holds an inactive or unknown tender. 400 shared block 10 code, not assigned yet.
- Rules: replaces the whole list. Order of the array is the cashier order.
- Status: Proposal (O1, N8).

### getBillSettings

- Method and path: `GET /api/bill-settings`
- Tag: `bill-settings`
- Caller: web back office.
- Auth and permission: session. `selling-settings.view`.
- Request: none.
- Response: 200, `result` is `BillSettings`.
- Errors: common set.
- Rules: always exists. A new tenant has `pbjtRate` `"0"` and `isTaxInclusive` false.
- Status: Decided for `pbjtRate` per tenant (17 December 2026) and for the `isTaxInclusive` switch (owner decision of 18 December 2026). Proposal for the rest, the initial value of the switch included (O1, N10).

### updateBillSettings

- Method and path: `PATCH /api/bill-settings`
- Tag: `bill-settings`
- Caller: web back office.
- Auth and permission: session with CSRF. `bill-settings.manage`.
- Request: body `BillSettingsUpdate` with any of the `BillSettings` fields except `updatedAt`.
- Response: 200, `result` is `BillSettings`.
- Errors: 400 `E-140006` `pbjtRate` above 10. 400 shared block 10 code, not assigned yet. Common set.
- Rules: affects bills made after devices sync. Past sales are unchanged, because each sale carries the mode it was billed with. Changing `isTaxInclusive` changes no item price (N12).
- Status: Decided for the PBJT rate and for `isTaxInclusive`. Proposal for the rest (O1, N10, N11, N12).

### getOutletBillSettings

- Method and path: `GET /api/outlets/{outletId}/bill-settings`
- Tag: `bill-settings`
- Caller: web back office.
- Auth and permission: session. `selling-settings.view`.
- Request: path `outletId`.
- Response: 200, `result` is `OutletBillSettings`.
- Errors: 404 outlet-not-found code of the outlets area. Common set.
- Rules: shows the raw overrides, with nulls. The web form shows the tenant value next to a null.
- Status: Decided for the PBJT override (17 December 2026).

### updateOutletBillSettings

- Method and path: `PATCH /api/outlets/{outletId}/bill-settings`
- Tag: `bill-settings`
- Caller: web back office.
- Auth and permission: session with CSRF. `bill-settings.manage`.
- Request: path `outletId`. Body `OutletBillSettingsUpdate` with `pbjtRate`. Sending null clears the override.
- Response: 200, `result` is `OutletBillSettings`.
- Errors: 404 outlet-not-found code of the outlets area. 400 `E-140006` `pbjtRate` above 10. 400 shared block 10 code, not assigned yet.
- Rules: an outlet in another region can hold another rate. There is no override of `isTaxInclusive`: the tenant switch applies to every outlet (owner decision of 18 December 2026). Past sales are unchanged.
- Status: Decided for the PBJT override.

### listDiscounts

- Method and path: `GET /api/discounts`
- Tag: `discounts`
- Caller: web back office.
- Auth and permission: session. `selling-settings.view`.
- Request: query `page`, `pageSize`, `sort` (`name`, `createdAt`, default `name`), `isActive` (boolean), `kind`, `scope`.
- Response: 200, `result` is an array of `Discount`. Offset paging with `total`.
- Errors: common set.
- Rules: cashier devices get discounts through sync, not through this route.
- Status: Proposal (O1, N4).

### createDiscount

- Method and path: `POST /api/discounts`
- Tag: `discounts`
- Caller: web back office.
- Auth and permission: session with CSRF. `discounts.manage` (a manager creates discounts, owner decision 17 December 2026).
- Request: body `DiscountCreate`: `id` (uuid, client-made, C86), `name`, `kind`, `percent` or `amount`, `scope`, `requiresBeneficiary`, `isActive`.
- Response: 201, `result` is `Discount`. 200 on a repeat of the same `id` and body.
- Errors: 409 shared block 10 code, not assigned yet: `id` used with another body. 409 `E-140007` a discount with this name exists. 400 `E-140008` `kind` and the value fields do not match, or `percent` is 0 or above 100. 400 shared block 10 code, not assigned yet.
- Rules: there is no ceiling on the value beyond the validity rule on `percent`. No approval step exists (owner decision 17 December 2026).
- Status: Decided for who creates and no ceiling. Proposal for the fields (O1, N4).

### getDiscount

- Method and path: `GET /api/discounts/{discountId}`
- Tag: `discounts`
- Caller: web back office.
- Auth and permission: session. `selling-settings.view`.
- Request: path `discountId` (uuid).
- Response: 200, `result` is `Discount`.
- Errors: 404 `E-140009` discount not found. Common set.
- Rules: none.
- Status: Proposal (O1).

### updateDiscount

- Method and path: `PATCH /api/discounts/{discountId}`
- Tag: `discounts`
- Caller: web back office.
- Auth and permission: session with CSRF. `discounts.manage`.
- Request: path `discountId`. Body `DiscountUpdate`: any of `name`, `percent`, `amount`, `scope`, `requiresBeneficiary`, `isActive`. `kind` cannot change.
- Response: 200, `result` is `Discount`.
- Errors: 404 `E-140009`. 409 `E-140007` name taken. 400 `E-140008` value does not match the kind. 400 shared block 10 code, not assigned yet.
- Rules: there is no delete. A manager sets `isActive` to false. Sale lines already made keep their snapshot. A change reaches devices at their next sync, and an offline sale that used the old values is still accepted.
- Status: Proposal (O1, N4).

### getOutletReceiptSettings

- Method and path: `GET /api/outlets/{outletId}/receipt-settings`
- Tag: `receipt-settings`
- Caller: web back office.
- Auth and permission: session. `selling-settings.view`.
- Request: path `outletId`.
- Response: 200, `result` is `ReceiptSettings`.
- Errors: 404 outlet-not-found code of the outlets area. Common set.
- Rules: always exists, with `orderTicketEnabled` true, null header and footer, and `paperWidth` `mm58` for a new outlet (the default width is a proposal).
- Status: Decided for the order ticket switch (11 December 2026). Proposal for header, footer and paper width (O1).

### updateOutletReceiptSettings

- Method and path: `PUT /api/outlets/{outletId}/receipt-settings`
- Tag: `receipt-settings`
- Caller: web back office.
- Auth and permission: session with CSRF. `receipt-settings.manage`.
- Request: path `outletId`. Body `ReceiptSettingsUpdate`: `headerText`, `footerText`, `paperWidth`, `orderTicketEnabled`, all required. The body replaces the whole record.
- Response: 200, `result` is `ReceiptSettings`.
- Errors: 404 outlet-not-found code of the outlets area. 400 shared block 10 code, not assigned yet.
- Rules: devices apply the new text and the ticket switch from their next sync. A switch off stops the second slip. The switch does not touch the daily order number that each order gets (owner decision 11 December 2026).
- Status: Decided for `orderTicketEnabled`. Proposal for the rest (O1).

### listDevicePrinters

- Method and path: `GET /api/devices/{deviceId}/printers`
- Tag: `printers`
- Caller: web back office, cashier device (its own device).
- Auth and permission: session with `selling-settings.view`, or the device token of that device.
- Request: path `deviceId` (uuid). Query `page`, `pageSize`.
- Response: 200, `result` is an array of `DevicePrinter`. Offset paging with `total`.
- Errors: 403 a block 11 code when a device asks for another device or its credential is revoked. 404 device-not-found code of the devices area. Common set.
- Rules: a locked device and a device of a read-only tenant may still call it. A revoked device gets 403 (a revoked credential is accepted by `pushOperations` only).
- Status: Proposal (O1, N9).

### createDevicePrinter

- Method and path: `POST /api/devices/{deviceId}/printers`
- Tag: `printers`
- Caller: web back office, cashier device (its own device).
- Auth and permission: session with CSRF and `printers.manage`, or the device token of that device.
- Request: path `deviceId`. Body `DevicePrinterCreate`: `id` (uuid, client-made, C86), `name`, `connection`, `address`, `paperWidth`, `isDefault`.
- Response: 201, `result` is `DevicePrinter`. 200 on a repeat of the same `id` and body.
- Errors: 403 a block 11 code for another device or a revoked device credential. 404 device-not-found code of the devices area. 409 shared block 10 code, not assigned yet: `id` used with another body. 409 `E-140010` a device holds at most 5 printer records. 400 shared block 10 code, not assigned yet.
- Rules: a cashier device stores a new printer record on itself first and sends this call when it is online, so a new printer prints while the device is offline. The client-made `id` makes the retry safe. The first record of a device becomes the default. Setting `isDefault` true clears it on the others in the same transaction. Printing happens on the device, never on the server.
- Status: Proposal (O1, N9). The limit of 5 is a proposal.

### updateDevicePrinter

- Method and path: `PATCH /api/devices/{deviceId}/printers/{printerId}`
- Tag: `printers`
- Caller: web back office, cashier device (its own device).
- Auth and permission: as `createDevicePrinter`.
- Request: path `deviceId`, `printerId` (uuid). Body `DevicePrinterUpdate`: any of `name`, `connection`, `address`, `paperWidth`, `isDefault`.
- Response: 200, `result` is `DevicePrinter`.
- Errors: 403 for another device or a revoked device credential. 404 `E-140011` printer not found. 400 shared block 10 code, not assigned yet.
- Rules: setting `isDefault` false on the only default is refused with the shared block 10 code, not assigned yet (400), so a default always exists while records do.
- Status: Proposal (O1, N9).

### deleteDevicePrinter

- Method and path: `DELETE /api/devices/{deviceId}/printers/{printerId}`
- Tag: `printers`
- Caller: web back office, cashier device (its own device).
- Auth and permission: as `createDevicePrinter`.
- Request: path `deviceId`, `printerId`.
- Response: 200, `result` is `null` (`EmptySuccessBody`).
- Errors: 403 for another device or a revoked device credential. 404 `E-140011` printer not found.
- Rules: when the default is deleted, the oldest remaining record becomes the default. A printer record is referenced by no sale, so a real delete is safe.
- Status: Proposal (O1, N9).

### Error codes proposed for block 14

- `E-140001`: status 409. A tender with this name exists.
- `E-140002`: status 400. A `cash` tender cannot be created.
- `E-140003`: status 404. Tender not found.
- `E-140004`: status 409. The `cash` tender cannot be made inactive.
- `E-140005`: status 400. An outlet tender list lacks `cash` or holds an inactive or unknown tender.
- `E-140006`: status 400. `pbjtRate` is above 10.
- `E-140007`: status 409. A discount with this name exists.
- `E-140008`: status 400. A discount `kind` does not match its value fields, or `percent` is outside 0 to 100.
- `E-140009`: status 404. Discount not found.
- `E-140010`: status 409. A device already holds the maximum of printer records.
- `E-140011`: status 404. Printer not found.

## Open questions

| Id | Question | Who decides | Operations that wait on it |
|---|---|---|---|
| O1 | First slice of each release 1 feature. Every tender, receipt, printer and discount field above beyond the decided points is a proposal until the owner or the team reviews it. | Owner | All 19 operations in part. `listTenders`, `createTender`, `updateTender`, `listOutletTenders`, `replaceOutletTenders`, the discount, receipt and printer operations wait on it entirely. |
| Q21 | Cash rounding. This draft has none in release 1 (assessment). If the owner adds it, a rounding mode and step join the bill settings and the sale. | Owner to confirm | `getBillSettings`, `updateBillSettings`. |
| N10 | What is the initial value of `isTaxInclusive` for a new tenant? Proposal: `false`. The initial PBJT rate is 0, so the switch changes nothing until the tenant sets the rate. | Owner to confirm | `getBillSettings`, `updateBillSettings`. |
| N11 | How is PBJT split out of an inclusive price, and how are an order discount and the tax shared across lines? Proposal: PBJT is the amount after discounts times rate over 100 plus rate, rounded half up per bill (team item 18). The order discount is split across all lines, and the tax across the taxed lines, in proportion to each line's `netAmount`, rounded half up, and the last line takes the remainder. A line's `totalAmount` takes its share of the bill tax in exclusive mode and equals `netAmount` in inclusive mode (C97). | Owner to confirm | `getBillSettings`, `updateBillSettings`, the sale `taxes` and line `totalAmount`. |
| N12 | When the tenant flips the switch, are the item prices left as typed or converted? Proposal: left as typed, with a warning in the web back office, because the API cannot know the intended shelf price. | Owner to confirm | `updateBillSettings`, `createItem`, `updateItem`. |
| O6 | Employee discount rules. Which staff, how much, how often. Proposal: a manager creates the discount with `requiresBeneficiary`, and the cashier picks the staff member. | Owner to confirm | `createDiscount`, `updateDiscount`, `listDiscounts`. |
| Team 18 | The rounding rule for percent discounts and PBJT when computed to whole rupiah. Working default: half up, per bill. | Team | `updateBillSettings`, the bill order. |
| Team 20 | Names of paging in `meta` (`page`, `pageSize`, `total`) and the sort syntax. | Team | Every list operation. |
| Team 19 | The shared code for a bad body, the field path style for nested fields, and the status for field validation (the draft uses 400 to match LUM-A-29, with 409 for state conflicts). | Team | Every operation with a body. |
| N2 | Is a service charge part of release 1? No decision names it. This draft has none (assessment, C5). | Owner to confirm | none. |
| N4 | Do discounts apply to a line, to a whole order, or to both? The draft has both scopes and no outlet limit (C11). | Owner to confirm | `createDiscount`, `updateDiscount`, `listDiscounts`. |
| Billing | Writes by a read-only tenant. Owned by the billing area. This draft refuses nothing until it is answered. | Owner | Every write operation. |
| Catalogue N11 | Does a create take a client-made `id`, with a repeat returning the same record? One team point for catalogue, stock and selling settings. Working default: yes (C86), applied to the three creates here. | Team | `createTender`, `createDiscount`, `createDevicePrinter`. |
| N8 | Must every outlet always accept `cash`? The draft says yes and seeds it. | Owner | `updateTender`, `replaceOutletTenders`, `createTender`. |
| N9 | Does the cashier device create its own printer records (Bluetooth pairing happens on the device), or only the back office? The draft allows both, and the device stores a new record first and sends it when online. | Team | The four printer operations. |

## Overlaps

- Outlet resource, outlet creation and the outlet-not-found code (outlets or tenancy area). This area adds the per-outlet records `OutletBillSettings`, `ReceiptSettings` and the tender list, which must be created with the outlet.
- Device resource and the device-not-found code (devices area). `DevicePrinter` hangs off a device. Device-token scoping rules belong to the identity area.
- Outlet pull entity. The sync area defines `DeviceOutletConfig` (proposal) from what this area says a till needs: the PBJT rate that applies to the outlet, `isTaxInclusive`, the receipt settings, the order ticket switch, the tenders of the outlet and the `DevicePrinter` records of the device. The outlets area owns the outlet itself. `Discount` records travel in the pull as the discount entity.
- Payment on the sale (sale area): the reference number, the fee field per payment, `tenderId` and `kind` stored on the payment, the stored discount and PBJT amounts, the `isTaxInclusive` mode on the sale, and the discount snapshot on the sale line. The manual discount permission is applied there.
- Roles and permissions area: names of the permissions above and the role templates (Cashier has no manual discount, `sales.manual-discount`, a Manager manages discounts).
- Items area: the item price, which the tenant types in the mode of `isTaxInclusive`, and the flag `isTaxed` that says whether PBJT applies to the item (decided 18 December 2026).
- Shifts and till close, tender matching: the day-close report lists tenders by `Tender.id` and name. Team item 26 working default A means no matched flag lives on the tender.
- Billing area: the one question on writes by a read-only tenant, and the grace and read-only timings (Q4b). The refusal code is a shared block 10 code, not assigned yet.
- Legal entity and PPN: a PKP tenant needs a PPN base and amount on receipts (`indonesia-payments-and-tax.md`, assessment). No decision puts that in release 1, so it is left out. The legal entity resource, if drafted elsewhere, holds the PKP status.
