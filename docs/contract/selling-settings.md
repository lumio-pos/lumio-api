# Selling settings contract draft

Release 1, built. Paths follow `conventions.md`, "Path prefix".

## Scope

- Tenders: cash plus configurable non-cash tenders (EDC card, EDC QRIS, static QRIS, bank transfer) that the cashier confirms, with an optional reference number. No payment gateway. Basis: owner decision 10 December 2026 and `CLAUDE.md` "Fixed". The per-outlet tender list is a proposal (`client-needs.md`, "Tenancy and configuration").
- PBJT rate per tenant with an outlet override. Basis: owner decision 17 December 2026.
- One tenant switch says whether item prices include PBJT or PBJT is added on top of them. The switch is per tenant and an outlet cannot override it. Basis: owner decision of 18 December 2026 (C4). The formulas for each mode and the initial value are proposals (C96, C97, C98).
- Release 1 has no service charge. Proposal (C5).
- Release 1 has no cash rounding. Proposal (Q21).
- The bill calculation order, as far as settings need it. Proposal (C97).
- Discounts: no ceiling, a manager creates them, a cashier picks from them, a manual discount is a role permission. Basis: owner decision 17 December 2026. The record fields are a proposal (O1.SEL). The employee discount is a proposal (O6): `requiresBeneficiary` on the discount.
- Receipt settings per outlet (header, footer, paper width), the order ticket switch per outlet, and printer records per device. No printing on the server. Basis: owner decision 11 December 2026 for the ticket and its switch. The settings shape is assessment (`client-needs.md`, "Receipt and printer settings"), so a proposal (O1.SEL).
- Promotions in release 1 are the discounts that a manager creates and a cashier picks. Basis: owner decision of 18 December 2026 (C8), on top of the decision of 17 December 2026. A discount can have a first and a last day (owner decision, 24 December 2026, LUM-235), and the till gives a buy 2 get 1 offer by itself (LUM-236). Other automatic promotions, such as hours of the day, wait for a later phase.
- PBJT is set per item. Each item has the flag `isTaxed`, on by default and off for a service (`ItemSaleKind` in `catalogue.md`), and the bill applies PBJT only to lines whose item is taxed. Basis: owner decision of 18 December 2026 (C107). The flag lives in the catalogue area.
- Settings are edited online, in the web back office or on a till for its staff member. The desktop cashier does so by role. Decided by the owner on 24 December 2026 (LUM-288). Devices sell with the settings of their sync pull. The device computes the bill and the server stores it as sent. `sync.md` flags a sale whose totals differ from the server's own sum.

## Resources

Types, formats, money, percent strings and enum naming follow `conventions.md`, "Money, quantities, dates and names". The outlets area creates `OutletBillSettings`, `ReceiptSettings` and the tender list (cash only) with each new outlet. Sign-up creates the `cash` tender, named `Tunai`, and the `BillSettings` of the tenant, in the same transaction as the tenant. `createOutlet` creates the `OutletBillSettings` of the new outlet, with no override, and its tender list, the `cash` tender only. The tenant can rename `Tunai` but not turn it off. Settled by the session on 20 December 2026 (LUM-50). The name was `Cash` until 24 December 2026, and a tenant made before keeps it (LUM-246). `DevicePrinter` hangs off a device of the devices area.

### Tender

A way a customer can pay, defined once per tenant. Basis: owner decision 10 December 2026 and proposal (O1.SEL).

| Field | Type and format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| `id` | string, uuid | required | read-only | Tender id. |
| `kind` | string, enum `TenderKind` | required | cannot change after create | Kind of tender. |
| `name` | string | required | 1 to 40 chars, unique per tenant | Label the cashier and the day-close report show, such as "BCA EDC". |
| `isActive` | boolean | required | | An inactive tender is hidden from new sales and kept for old ones. |
| `sortOrder` | integer, int32 | required | 0 or more | Position in the tenant's own list of tenders in the back office, lowest first. The order a cashier sees is the array position of `replaceOutletTenders` for that outlet (`OutletTenderSelection`), not this field. Settled by the session on 20 December 2026 (LUM-50). |
| `createdAt` | string, date-time | required | read-only | |
| `updatedAt` | string, date-time | required | read-only | |

Enum `TenderKind`:

- `cash`: cash. One per tenant, created with the tenant.
- `edc_card`: card paid on an EDC terminal that the cashier confirms.
- `edc_qris`: QRIS paid on an EDC terminal that the cashier confirms.
- `static_qris`: the merchant's printed static QRIS code that the cashier confirms.
- `bank_transfer`: bank transfer that the cashier confirms.

There is no kind for an exchange (owner decision of 23 December 2026, LUM-129).

The reference number is not a tender field. It belongs to the payment on the sale (`sync.md`, `SaleTender`) and is always optional.

### OutletTenderSelection (request body)

| Field | Type and format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| `tenderIds` | array of string, uuid | required | 1 to 20 items, unique, each an active tender of the tenant, must include the `cash` tender | Tenders this outlet accepts, in cashier order (array position). |

### BillSettings

Tenant-wide settings for how a bill is built. One per tenant.

| Field | Type and format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| `pbjtRate` | string, decimal | required | pattern `^(0\|[1-9][0-9]?)(\.[0-9]{1,2})?$`, 0 to 10 | PBJT percent. The tenant enters it. Initial value `"0"`, which applies no PBJT. The ceiling of 10 is the statutory maximum in `indonesia-payments-and-tax.md`. Basis: owner decision 17 December 2026 for the setting, proposal for the range. A response writes it without trailing zeros (`10`, `8.5`, `0.05`), and a request may write `10.00` or `8.50`, which are the same values. A value that does not match the pattern is `E-100005` on `pbjtRate`, and a JSON number is `E-100005` on the body, so `100` and `1.234` are not rates. A value that matches and is above 10, such as `10.01` or `99`, is `E-140006`. Settled by the session on 20 December 2026 (LUM-50). |
| `isTaxInclusive` | boolean | required | | `true` when item prices already contain PBJT, `false` when PBJT is added on top. One switch for the tenant, so every outlet bills the same way. Decided: owner, 18 December 2026. The initial value `false` is a proposal (C96). |
| `updatedAt` | string, date-time | required | read-only | |

### OutletBillSettings

Overrides of `BillSettings` for one outlet. A null field means "use the tenant value". Only fields that an outlet can override are listed.

| Field | Type and format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| `outletId` | string, uuid | required | read-only | The outlet. |
| `pbjtRate` | string, decimal | nullable | same as tenant `pbjtRate` | PBJT override. Decided: owner, 17 December 2026. |
| `updatedAt` | string, date-time | required | read-only | |

### Bill calculation order (not a schema)

The two price modes come from the owner decision of 18 December 2026 (C4). The steps and formulas are proposals (C97). The device computes the bill and the server stores it as sent.

1. Line amount: item price as the tenant entered it, or the price typed for an `open_price` item, plus modifiers, 0 when that is below 0, times quantity (items area).
2. Discounts: line discounts, then order discounts, one after another, each on what the earlier ones left (discounts have no ceiling, so a bill can reach 0). An order discount is spread before tax across all lines, so lines of items that are not taxed take their share too. The money that only passes through (`isPassThrough`) is neither in the amount the order discount is worked out on nor in the split. The split rule is in `sync.md`, "SaleLine". A line carries at most 5 discounts, its shares of order discounts included, so the till lets a cashier pick no more.
3. PBJT, by `isTaxInclusive`, on the lines whose item has `isTaxed` true. A line of an item with `isTaxed` false carries no tax and adds nothing to the base. The amount after discounts below means the sum over the taxed lines only:
   - `false`, PBJT on top: the base is the amount after discounts. PBJT is the base times `pbjtRate`. It is added, so the bill total is the untaxed lines plus the base plus PBJT.
   - `true`, PBJT inside the price: the amount after discounts already contains PBJT. PBJT is that amount times `pbjtRate` divided by 100 plus `pbjtRate`, and the base is the amount less PBJT. Nothing is added, so PBJT does not change the bill total.

A line discount is rounded half up to whole rupiah on its line, and an order discount and PBJT are rounded once for the bill (Proposal, `conventions.md`, "Money, quantities, dates and names"). How an order discount and the tax are split across lines is defined in `sync.md`. The device reads `isTaxed` from the item it last pulled, and the sale line keeps the answer (`taxRatePercent` null, `sync.md`). Discount and PBJT are each stored as their own amount on the sale. The sale carries the mode that applied (`isTaxInclusive` on the sale, `sync.md`), also when it has no tax line, so a later change of the switch never changes a sale that exists.

### Discount

A discount a manager creates. A cashier picks it, except a `buy_get` one, which the till gives by itself. Basis: owner decision 17 December 2026 for who creates and picks, no ceiling and the manual permission. Fields are a proposal (O1.SEL).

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
| `startsOn` | string, date | nullable | | First day the discount can be picked. Null has no first day. |
| `endsOn` | string, date | nullable | not before `startsOn` | Last day the discount can be picked, included. Null has no last day. |
| `buyQuantity` | integer, int32 | nullable | 1 to 99. Set only when `kind` is `buy_get`. | Units to pay for in each group, 2 in buy 2 get 1. |
| `getQuantity` | integer, int32 | nullable | 1 to 99. Set only when `kind` is `buy_get`. | Free units in each group, 1 in buy 2 get 1. |
| `itemIds` | array of uuid | nullable | 1 to 200, each once. Set only when `kind` is `buy_get`. | The items the offer is for, in the order of their ids. |
| `createdAt` | string, date-time | required | read-only | |
| `updatedAt` | string, date-time | required | read-only | |

Enum `DiscountKind`:

- `percent`: a percent of the base.
- `amount`: a fixed amount of rupiah.
- `buy_get`: free units of an item, such as buy 2 get 1. Its `scope` is `line` and its `requiresBeneficiary` is false. A discount on a sale never has this kind (`sync.md`, "SaleLineDiscount").

Enum `DiscountOrigin` (stored on the sale line discount, `sync.md`):

- `preset`: a discount a manager created, which the cashier picked or the till gave by itself.
- `manual`: a discount typed by staff whose role has the manual discount permission.

Enum `DiscountScope` (Proposal, C11):

- `line`: applies to one sale line.
- `order`: applies to the whole order and is allocated to lines on the sale.

Settled by the session on 20 December 2026 (LUM-51): the server keeps `percent` in hundredths of a percent and writes it back with no trailing zero, so `10.50` is read back as `10.5` and `100` as `100`. The pattern of `percent` is the pattern of a bill rate plus the one value `100`, so `100.0` and `100.00` do not match it. A discount whose `isActive` is false stays in the list of `listDiscounts`, and its name stays taken. A discount is never deleted, because a sale line names it.

The period of a discount (owner decision, 24 December 2026, LUM-235). The rules below are settled by the session:

- `startsOn` and `endsOn` are business dates of the outlet that sells, with its time zone and cut-off. An offer starts at the start of that business day in each outlet, not at one instant for all.
- The till offers a discount only while `isActive` is true and the business date of the sale is not before `startsOn` and not after `endsOn`. It checks this itself, also offline.
- The server refuses and flags no sale for its day: the clock of a till can be wrong, and the sale is paid.
- A period that starts or ends writes nothing and stamps nothing. The tills hold a discount before it starts and after it ends, until it is turned off.
- There are no hours of the day and no days of the week.

Buy some, get some free (owner decision, 24 December 2026, LUM-236). The rules below are settled by the session. The till works the offer out, also offline:

1. An offer counts while it is on and the business date of the sale is in its period. The cashier does not pick it, so the till leaves it out of the list of discounts.
2. Units are counted for each item apart: the `quantity` of every line of the sale with that `itemId`. Two items of one offer never fill a group together. A line that is not sold as goods is left out.
3. The free units of an item are `getQuantity` for each whole group of `buyQuantity` plus `getQuantity` units. A group that is not full gives nothing.
4. The free units are the ones with the lowest unit price, which is the price plus the modifiers, 0 when that is below 0. On the same price the line with the lowest `position` goes first.
5. Each line with free units gets one line discount, before any that the cashier picks: `kind` `amount`, `scope` `line`, `origin` `preset`, the id and the name of the offer, an `applicationId` of its own, and an `amount` of its free units times its unit price. An amount of 0 is not sent. It counts for the 5 discounts of a line. When a line would get a sixth, the till takes off the discount that the cashier picked last for that line or the order, and says so, because the server does not take a sale with more than 5.
6. When an item is in more than one offer, only the one that takes off the most counts for it. When they take off the same, it is the one with the lowest id.

Buy 2 get 1 on a coffee of 20000, without PBJT:

| Lines | Free units | Discount |
|---|---|---|
| 2 coffees | 0 | none |
| 3 coffees | 1 | 20000, so the customer pays 40000 |
| 5 coffees | 1 | 20000, so the customer pays 80000 |
| 6 coffees | 2 | 40000, so the customer pays 80000 |
| 2 coffees with an extra shot of 2000, and 1 coffee | 1 | 20000 on the second line, so the customer pays 44000 |
| 3 coffees, and an order discount of 10 percent | 1 | 20000, then 4000 of the 40000 that is left, so the customer pays 36000 |

The server does not work an offer out again. It stores the sale as sent and checks the sums, as for every discount. The free units leave the stock and count as a discount in the reports. A refund gives back what the line cost after the discount.

A discount applies in every outlet. It has no outlet list (Proposal, C11). The employee discount is a discount with `requiresBeneficiary` (Proposal, O6). The manager sets the value, the cashier picks the staff member, and nothing limits who or how often.

A manual discount (an amount or percent the cashier types) is not a `Discount` record. It is a permission in the role (owner decision, 17 December 2026). The name `sales.manual-discount` is a proposal, and the roles PRD LUM-A-32 settles the list. It is recorded on the sale line by `sync.md`.

### ReceiptSettings

Receipt and order ticket settings of one outlet. One per outlet, created with the outlet.

| Field | Type and format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| `outletId` | string, uuid | required | read-only | The outlet. |
| `headerText` | string | nullable | max 300 chars, line breaks allowed | Text printed above the receipt body. Null prints nothing. |
| `footerText` | string | nullable | max 300 chars, line breaks allowed | Text printed below the receipt body. Null prints nothing. |
| `paperWidth` | string, enum `PaperWidth` | required | | Width of the paper the counter printer uses. |
| `orderTicketEnabled` | boolean | required | | Whether the order ticket prints as a second slip after the receipt. Initial value `true`. Decided: owner, 11 December 2026 (an outlet can switch it off). The initial value is assessment. The lines of a service are not on the ticket, and a sale of services alone prints none. Settled by the session on 23 December 2026 (LUM-139). |
| `updatedAt` | string, date-time | required | read-only | |

Enum `PaperWidth` (values are a proposal, O1.SEL):

- `mm58`: 58 mm roll.
- `mm80`: 80 mm roll.

Settled by the session on 20 December 2026 (LUM-52): `headerText` and `footerText` are null or 1 to 300 characters, and the only control character they may hold is the line break `\n`. An empty text is `invalid_body` on that field, because null is how to print nothing, and the database keeps the same limit. A new outlet gets its `ReceiptSettings` in `createOutlet`, so `getOutletReceiptSettings` always finds one.

### DevicePrinter

A printer a cashier device prints to. Proposal (O1.SEL).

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

Cable printing on Windows comes with the desktop cashier after release 1, so `usb` is for Android only in release 1.

Settled by the session on 20 December 2026 (LUM-52): the database keeps at most one default printer per device. That one exists while any printer does is a rule the code keeps, under the lock of the device row that every printer write takes, and the database does not check it. `name` and `address` have the rules of a name (no blank at either end, no control character), and neither is unique. The pulled `DevicePrinter` is this schema with its raw `paperWidth`.

Settled by the session on 20 December 2026 (LUM-52): a user with the permission can still list, add, change and delete the printers of a revoked device. The device cannot pull them, so the write only keeps the record in order, and it is audited and stamped like any other.

## Operations

Rules for every operation below, unless the operation says otherwise:

- Paths, envelope and error body: `conventions.md`, "Path prefix" and "Envelope, errors and request id". Shared failures (`invalid_body`, `invalid_query`, `id_conflict`, `tenant_read_only`) and the 401 and 403 cases: "Shared failures". Lists: "Paging and sorting". Creates: "Creating a record" (the three creates here take a client-made `id`). Read-only tenant: "Read-only tenant". Outlet scope: "Outlet scope". An unknown outlet answers with the outlet-not-found code of the outlets area.
- Caller: web back office with a session and, on unsafe methods, the CSRF header (`conventions.md`, "Credentials and permissions"). The printer operations also accept the device token of the device itself, and name it below. The tender, discount and receipt settings operations, `getOutletBillSettings` and `updateOutletBillSettings` also serve a till for its staff member. `getBillSettings` and `updateBillSettings` stay in the back office. Settled by the session on 25 December 2026 (LUM-297).
- Tags: `tenders`, `bill-settings`, `discounts`, `receipt-settings`, `printers`, as the operation groups below.
- Permission names are proposals for the roles area to settle: `selling-settings.view` for reads, and `tenders.manage`, `bill-settings.manage`, `discounts.manage`, `receipt-settings.manage`, `printers.manage` for writes.
- Error block for this area: `14`, "Selling settings".
- A write that changes a setting is audited in the same transaction. It never changes a sale that already exists, because sale lines hold snapshots. Devices see the change at their next sync.

### listTenders

- Method and path: `GET /tenders`
- Permission: `selling-settings.view`.
- Request: query `page`, `pageSize`, `sort` (`sortOrder`, `name`, `createdAt`, default `sortOrder`), `isActive` (boolean filter), `kind` (`TenderKind` filter).
- Response: 200, `result` is an array of `Tender`, offset paging.
- Rules: returns inactive tenders unless `isActive=true`. A till sells with the tenders of the outlet pull entity and not with this list. The order is `sort` and then `id`, so tenders with one value never skip or repeat across pages. A `sort` or `kind` that is not in the lists above is `invalid_query`. Settled by the session on 20 December 2026 (LUM-50).
- Status: Proposal (O1.SEL, 20).

### createTender

- Method and path: `POST /tenders`
- Permission: `tenders.manage`.
- Request: body `TenderCreate`: `id` (uuid, client-made), `kind` (not `cash`), `name`, `isActive` (default true), `sortOrder` (default last).
- Response: 201, `result` is `Tender`. 200 on a repeat of the same `id` and body.
- Errors: 409 `E-140001` a tender with this name exists. 400 `E-140002` kind `cash` cannot be created, because one exists per tenant.
- Rules: the tender is not enabled at any outlet until `replaceOutletTenders` adds it. The four non-cash kinds are the only ones. No gateway kinds exist in release 1. Settled by the session on 20 December 2026 (LUM-50): `kind` is read as one of the five values, so `cash` reaches `E-140002` on the field `kind` and an unknown kind is `E-100005`. The checks run in this order: permission, body (`id`, then `kind`, then `name`, then `sortOrder`), scope, read-only. A user who does not work in all outlets is refused with `E-180002`, because a tender belongs to the tenant. `E-140001` is on the field `name`, and the name is compared ignoring letter case. `isActive` defaults to true. `sortOrder` defaults to the highest value of the tenant plus one (0 when there is none, never above 2147483647). A repeat is the same `id` with the same `kind`, `name`, `isActive` and `sortOrder` as sent, so a repeat still matches after another create moved the default. The cash tender is made at sign-up and has no create hash, so its `id` is always `E-100009`. A new tender writes the audit entry `tender.create` and stamps nothing, because no outlet holds it.
- Status: Proposal (O1.SEL). The kinds are decided (10 December 2026).

### updateTender

- Method and path: `PATCH /tenders/{tenderId}`
- Permission: `tenders.manage`.
- Request: path `tenderId` (uuid). Body `TenderUpdate`: any of `name`, `isActive`, `sortOrder`. `kind` cannot change.
- Response: 200, `result` is `Tender`.
- Errors: 404 `E-140003` tender not found. 409 `E-140001` name taken. 409 `E-140004` the `cash` tender cannot be made inactive.
- Rules: a till does not turn a tender on or off: `isActive` in its body is `E-100005` on that field, because off takes the tender out of every outlet and on does not bring it back. `null` counts as left out. Making a tender inactive removes it from the outlet tender list at once and from devices at their next sync (`DeviceOutletConfig`, `sync.md`). A sale a device made offline with it is still accepted at ingest. In the same transaction the tender leaves the selection of every outlet. Making it active again does not select it again. Proposal (C120). Settled by the session on 20 December 2026 (LUM-50): a field that is absent or null stays as it is, and a body that changes nothing writes no audit entry and stamps nothing. A user who does not work in all outlets is refused with `E-180002`. `E-140001` is on the field `name`, `E-140004` on `isActive` and `E-140003` on the body. The write locks the tender row first, so a list of an outlet that names the tender at the same moment either comes first, and the turn-off removes it from that outlet, or comes second and is refused with `E-140005`. The audit entry is `tender.update`, with the changed fields. A rename, and a turn-off, stamp the outlets that hold the tender and are not archived. The turn-off removes the tender from archived outlets too. Turning on, and a new `sortOrder`, stamp nothing.
- Status: Proposal (O1.SEL, C12).

### listOutletTenders

- Method and path: `GET /outlets/{outletId}/tenders`
- Permission: `selling-settings.view`.
- Request: path `outletId` (uuid). Query `page`, `pageSize`.
- Response: 200, `result` is an array of `Tender`, in cashier order. It never returns an inactive tender (`updateTender`). Offset paging.
- Rules: a new outlet starts with the `cash` tender only. The cashier order is the position the list was saved in, not `Tender.sortOrder`. The outlet must be one the user works in (`E-180002`, and `E-180001` when it does not exist), and an archived outlet can be read. Settled by the session on 20 December 2026 (LUM-50).
- Status: Proposal (O1.SEL). Per-outlet tenders are marked "First slice is a proposal" in `client-needs.md`.

### replaceOutletTenders

- Method and path: `PUT /outlets/{outletId}/tenders`
- Permission: `tenders.manage`.
- Request: path `outletId`. Body `OutletTenderSelection`.
- Response: 200, `result` is an array of `Tender` with the new selection.
- Errors: 400 `E-140005` the list lacks the `cash` tender or holds an inactive or unknown tender.
- Rules: replaces the whole list. Order of the array is the cashier order. Settled by the session on 20 December 2026 (LUM-50): the shape is checked first: 1 to 20 items, each a UUID and none twice, else `E-100005` on `tenderIds` or on `tenderIds.<n>`. Then, after the outlet and the tenders are locked, a list with an unknown, inactive or other tenant's tender, or without the `cash` tender, is `E-140005` on `tenderIds`. A tender that is being turned off at the same moment cannot slip into the list: the list either comes first, and the turn-off then removes the tender from the outlet, or comes second and is refused with `E-140005`. An archived outlet answers 409 `E-180004`, and an outlet the user does not work in `E-180002`. The same list in the same order changes nothing, writes no audit entry and stamps nothing. A change writes the audit entry `outlet_tenders.replace` on the entity `outlet_tenders`, whose id is the outlet, with the ids before and after as `tenderIds`, and stamps that outlet. The response is an array of `Tender` in the new order, without paging.
- Status: Proposal (O1.SEL, C12).

### getBillSettings

- Method and path: `GET /bill-settings`
- Permission: `selling-settings.view`.
- Request: none.
- Response: 200, `result` is `BillSettings`.
- Rules: always exists. A new tenant has `pbjtRate` `"0"` and `isTaxInclusive` false.
- Status: Decided for `pbjtRate` per tenant (17 December 2026) and for the `isTaxInclusive` switch (18 December 2026). Proposal for the rest, the initial value of the switch included (O1.SEL, C96).

### updateBillSettings

- Method and path: `PATCH /bill-settings`
- Permission: `bill-settings.manage`.
- Request: body `BillSettingsUpdate` with any of the `BillSettings` fields except `updatedAt`.
- Response: 200, `result` is `BillSettings`.
- Errors: 400 `E-140006` `pbjtRate` above 10.
- Rules: affects bills made after devices sync. Past sales are unchanged, because each sale carries the mode it was billed with. Changing `isTaxInclusive` changes no item price: prices stay as typed and the web back office warns (Proposal, C98). the body fields are optional, and a field that is absent or null stays as it is. A body that changes nothing writes no audit entry and stamps no outlet. A caller who does not work in all outlets is refused with `E-180002`, because a change reaches every outlet. The write is audited as `bill_settings.update` on the entity `bill_settings`, whose id is the tenant, with the changed fields only. It stamps every outlet that is not archived for the pull (`sync.md`, `DeviceOutletConfig`). Settled by the session on 20 December 2026 (LUM-50).
- Status: Decided for the PBJT rate and for `isTaxInclusive`. Proposal for the rest (O1.SEL, C96, C97, C98).

### getOutletBillSettings

- Method and path: `GET /outlets/{outletId}/bill-settings`
- Permission: `selling-settings.view`.
- Request: path `outletId`.
- Response: 200, `result` is `OutletBillSettings`.
- Rules: shows the raw overrides, with nulls. The web form shows the tenant value next to a null.
- Status: Decided for the PBJT override (17 December 2026).

### updateOutletBillSettings

- Method and path: `PATCH /outlets/{outletId}/bill-settings`
- Permission: `bill-settings.manage`.
- Request: path `outletId`. Body `OutletBillSettingsUpdate` with `pbjtRate`. Sending null clears the override.
- Response: 200, `result` is `OutletBillSettings`.
- Errors: 400 `E-140006` `pbjtRate` above 10.
- Rules: an outlet in another region can hold another rate. There is no override of `isTaxInclusive`: the tenant switch applies to every outlet (owner decision of 18 December 2026). Past sales are unchanged. `pbjtRate` must be in the body, and a body without it is `E-100005`, so a client never clears the override by leaving the key out. A JSON null clears it, and the outlet uses the tenant rate again. An override of `0` is a rate and applies no PBJT. An archived outlet answers 409 `E-180004`, as `updateOutlet` does, and a read of it works. The write is audited as `outlet_bill_settings.update` on the entity `outlet_bill_settings`, whose id is the outlet, with `pbjtRate` as it was and as it is. It stamps that outlet for the pull. A body that changes nothing writes no audit entry and stamps nothing. Settled by the session on 20 December 2026 (LUM-50).
- Status: Decided for the PBJT override.

### listDiscounts

Settled by the session on 20 December 2026 (LUM-51): the choices in the four operations below, the sync rule they link to and the error codes `E-140007` to `E-140009` are the session's, and the owner can overturn them.

- Method and path: `GET /discounts`
- Permission: `selling-settings.view`.
- Request: query `page`, `pageSize`, `sort` (`name`, `createdAt`, default `name`), `isActive` (boolean), `kind`, `scope`.
- Response: 200, `result` is an array of `Discount`, offset paging.
- Rules: a till sells with the discounts of its sync pull and not with this list. Returns inactive discounts unless `isActive=true`. The order is `sort` and then `id`, so discounts with one value never skip or repeat across pages. A `sort`, `kind` or `scope` that is not in the lists above is `invalid_query`. A user who works in some outlets only can read it.
- Status: Proposal (O1.SEL, C11).

### createDiscount

- Method and path: `POST /discounts`
- Permission: `discounts.manage` (a manager creates discounts, owner decision 17 December 2026).
- Request: body `DiscountCreate`: `id` (uuid, client-made), `name`, `kind`, the value of the kind (`percent`, `amount`, or `buyQuantity`, `getQuantity` and `itemIds`), `scope`, `requiresBeneficiary`, `isActive`, `startsOn`, `endsOn`.
- Response: 201, `result` is `Discount`. 200 on a repeat of the same `id` and body.
- Errors: 409 `E-140007` a discount with this name exists. 400 `E-140008` `kind` and the value fields do not match, or `percent` is 0. 400 `E-210007` an item of `itemIds` does not exist or is not sold as goods.
- Rules:
  - There is no ceiling on the value beyond the validity rule on `percent`. No approval step exists (owner decision 17 December 2026).
  - The checks run in this order: permission, body (`id`, then `name`, then `percent`, `amount`, `buyQuantity`, `getQuantity` and `itemIds`, then `kind` against the values, then `startsOn` and `endsOn`), scope, read-only, the items.
  - A user who does not work in all outlets is refused with `E-180002`, because a discount applies in every outlet.
  - A JSON value of the wrong type is `E-100005` on `_root`: a number in `percent`, or `12.5` or `"5000"` in `amount`. An `amount` beyond the 64-bit range is `E-100005` on `_root` too.
  - A text in `percent` that does not match the pattern of `Discount` is `E-100005` on `percent`. That covers a value above 100, `100.0` and `1.234`. An `amount` below 1 is `E-100005` on `amount`.
  - `percent` `0`, `0.0` and `0.00` match the pattern and are `E-140008` on `percent`.
  - `E-140008` names the field that is wrong. Kind `percent` with an `amount` is on `amount`, and without a `percent` on `percent`. Kind `amount` with a `percent` is on `percent`, and without an `amount` on `amount`. A null counts as absent.
  - A `buyQuantity` or `getQuantity` outside 1 to 99 is `E-100005` on that field. So is an `itemIds` that is empty, holds more than 200 ids or holds one twice. For `buy_get`, a value that is missing is `E-140008` on that value, a `scope` of `order` on `scope`, and a `requiresBeneficiary` of true on `requiresBeneficiary`.
  - An item that does not exist, is an ingredient, or has another `saleKind` than `goods` is `E-210007` on its place, such as `itemIds.1`. An archived item is accepted.
  - `requiresBeneficiary` defaults to false and `isActive` to true.
  - A `startsOn` or `endsOn` that is not a date written `YYYY-MM-DD` is `E-100005` on that field. An `endsOn` before the `startsOn` is `E-100005` on `endsOn`. A date in the past is allowed.
  - `E-140007` is on `name`, compared ignoring letter case, a discount that is off included.
  - A repeat is the same `id` with the same `kind`, `name`, `percent` (as a number, so `10` and `10.00` match), `amount`, `scope`, `requiresBeneficiary`, `isActive`, `startsOn`, `endsOn`, `buyQuantity`, `getQuantity` and `itemIds` in any order, with the defaults filled in. It answers 200 with the stored discount, also after a later change, and writes and stamps nothing.
  - A new discount writes the audit entry `discount.create`, with its values, and stamps `discount` for the pull when it is on (`sync.md`, "pullChanges"). One that is created off stamps nothing, because no device holds it.
- Status: Decided for who creates and no ceiling. Proposal for the fields (O1.SEL, C11).

### getDiscount

- Method and path: `GET /discounts/{discountId}`
- Permission: `selling-settings.view`.
- Request: path `discountId` (uuid).
- Response: 200, `result` is `Discount`.
- Errors: 404 `E-140009` discount not found.
- Rules: returns a discount that is off as well. A discount of another tenant is not found. A user who works in some outlets only can read it.
- Status: Proposal (O1.SEL).

### updateDiscount

- Method and path: `PATCH /discounts/{discountId}`
- Permission: `discounts.manage`.
- Request: path `discountId`. Body `DiscountUpdate`: any of `name`, `percent`, `amount`, `scope`, `requiresBeneficiary`, `isActive`, `startsOn`, `endsOn`, `buyQuantity`, `getQuantity`, `itemIds`. `kind` cannot change.
- Response: 200, `result` is `Discount`.
- Errors: 404 `E-140009`. 409 `E-140007` name taken. 400 `E-140008` value does not match the kind. 400 `E-210007` as in `createDiscount`.
- Rules: there is no delete. A manager sets `isActive` to false. Sale lines already made keep their snapshot. A change reaches devices at their next sync, and an offline sale that used the old values is still accepted. A field that is absent or null stays as it is, except that a null `startsOn` or `endsOn` removes that day. After the change `endsOn` must not be before `startsOn`, or it is `E-100005` on `endsOn`, also when the body names `startsOn` only. That check comes after the one of the value against the `kind`. A `kind` in the body is ignored. The body is checked first (`name`, the values, `startsOn`, `endsOn`, with the rules of `createDiscount`), then the scope of the user (`E-180002`, as in `createDiscount`), then read-only, then the row is locked and read. A value that the `kind` does not have is `E-140008` on that value, and so are a `scope` and a `requiresBeneficiary` that a `buy_get` discount cannot have. A new `itemIds` replaces the list. A `percent` of `0` is `E-140008` on `percent`. An unknown discount, or one of another tenant, is `E-140009` after those checks. A name in use is `E-140007` on `name`, and a case-only change of its own name is a change. A body that changes nothing writes no audit entry and stamps nothing. The audit entry is `discount.update`, with the changed fields as `name`, `percent` (as text), `amount`, `scope`, `requiresBeneficiary`, `isActive`, `startsOn`, `endsOn`, `buyQuantity`, `getQuantity` and `itemIds`. The write stamps `discount` for the pull when the discount was on before or is on after: an `upsert` when it is on after, and a `delete` when it was turned off. A change to a discount that is off and stays off stamps nothing.
- Status: Proposal (O1.SEL, C11).

### getOutletReceiptSettings

- Method and path: `GET /outlets/{outletId}/receipt-settings`
- Permission: `selling-settings.view`.
- Request: path `outletId`.
- Response: 200, `result` is `ReceiptSettings`.
- Rules: always exists, with `orderTicketEnabled` true, null header and footer, and `paperWidth` `mm58` for a new outlet (the default width is a proposal). Settled by the session on 20 December 2026 (LUM-52): `createOutlet` makes the record, so a missing one is an internal error and not a default made on the fly. The outlet must be one the user works in (`E-180002`, and an unknown outlet is `E-180001`). An archived outlet is read as well.
- Status: Decided for the order ticket switch (11 December 2026). Proposal for header, footer and paper width (O1.SEL).

### updateOutletReceiptSettings

- Method and path: `PUT /outlets/{outletId}/receipt-settings`
- Permission: `receipt-settings.manage`.
- Request: path `outletId`. Body `ReceiptSettingsUpdate`: `headerText`, `footerText`, `paperWidth`, `orderTicketEnabled`, all required. The body replaces the whole record.
- Response: 200, `result` is `ReceiptSettings`.
- Rules: devices apply the new text and the ticket switch from their next sync. A switch off stops the second slip. The switch does not touch the daily order number that each order gets (owner decision 11 December 2026). Settled by the session on 20 December 2026 (LUM-52): the record exists from `createOutlet`, so the update changes it and creates nothing. The checks run in this order: permission, body and path, read-only, the outlet (`E-180001`, `E-180002`), then `E-180004` for an archived outlet. A change stamps the outlet for the pull as the last statement. A body that changes nothing writes no audit entry and stamps nothing. The audit entry is `receipt_settings.update`, with the changed fields as `headerText`, `footerText`, `paperWidth` and `orderTicketEnabled`, and no other field of the outlet is written.
- Status: Decided for `orderTicketEnabled`. Proposal for the rest (O1.SEL).

### listDevicePrinters

- Method and path: `GET /devices/{deviceId}/printers`
- Caller: web back office, or the cashier device itself.
- Permission: `selling-settings.view`, or the device token of that device. A device may only read its own records. An unknown device answers 404 `E-170001`.
- Request: path `deviceId` (uuid). Query `page`, `pageSize`.
- Response: 200, `result` is an array of `DevicePrinter`, offset paging.
- Rules: the device states that may call it are in `conventions.md`, "Credentials and permissions". Settled by the session on 20 December 2026 (LUM-52): the caller is a user of the back office with the session cookie, or a cashier device with its access token as a bearer. The owner-app token is not a user here, because the owner app is read-only at launch, so it is refused as any token that is no device's. A request with a cookie and a bearer token is 401. The permission is checked first, then the path. A device whose id is not the one in the path gets 404 `E-170001`, like an unknown device. A user sees the devices of the outlets the user works in, and another device is 404 `E-170001` too. The order is oldest first, then `id`. A printer call is not a sync contact, so a locked device stays locked.
- Status: Proposal (O1.SEL, C58).

### createDevicePrinter

- Method and path: `POST /devices/{deviceId}/printers`
- Caller: web back office, or the cashier device itself.
- Permission: `printers.manage`, or the device token of that device.
- Request: path `deviceId`. Body `DevicePrinterCreate`: `id` (uuid, client-made), `name`, `connection`, `address`, `paperWidth`, `isDefault`.
- Response: 201, `result` is `DevicePrinter`. 200 on a repeat of the same `id` and body.
- Errors: 409 `E-140010` a device holds at most 5 printer records.
- Rules: a cashier device stores a new printer record on itself first and sends this call when it is online, so a new printer prints while the device is offline (Proposal, C58). The client-made `id` makes the retry safe. The first record of a device becomes the default. Setting `isDefault` true clears it on the others in the same transaction. Printing happens on the device, never on the server. Settled by the session on 20 December 2026 (LUM-52): the write locks the device row, so two creates of one device cannot both pass the limit. A device's credential is read again under that lock, and a re-enrolment or a revoke that committed in between answers 401 `E-110006` or 403 `E-170005`. A repeat is told by what was sent: `deviceId` of the path, `name`, `connection`, `address`, `paperWidth` (absent as null) and `isDefault` (absent as false). It is not told by the stored record, so a first printer that was made the default still repeats a body that left `isDefault` out, and a printer id of another device is `E-100009`. A repeat is answered before the limit is checked, so a retry of the fifth create is 200. `E-140010` has no field. A create that changes the default writes `device_printer.create` and, for the printer that lost the default, `device_printer.update` with `isDefault` from true to false. The caller of the write is the actor of the audit entry: the staff member, or the device. The write stamps the outlet of the device as the last statement.
- Status: Proposal (O1.SEL, C58). The limit of 5 is a proposal.

### updateDevicePrinter

- Method and path: `PATCH /devices/{deviceId}/printers/{printerId}`
- Caller: web back office, or the cashier device itself.
- Permission: as `createDevicePrinter`.
- Request: path `deviceId`, `printerId` (uuid). Body `DevicePrinterUpdate`: any of `name`, `connection`, `address`, `paperWidth`, `isDefault`.
- Response: 200, `result` is `DevicePrinter`.
- Errors: 404 `E-140011` printer not found.
- Rules: setting `isDefault` false on the only default is refused with `invalid_body` (400), so a default always exists while records do. Settled by the session on 20 December 2026 (LUM-52): the refusal names the field `isDefault`, and it holds for any printer that is the default, because there is one default only. `isDefault` false on a printer that is not the default changes nothing. `isDefault` true on a printer that is not the default takes the default from the printer that has it, as two writes in the transaction, and each printer gets its own `device_printer.update` entry. In the body a null `paperWidth` clears the override and an absent key leaves it. A null `name`, `connection`, `address` or `isDefault` is `invalid_body` on that field. A body that changes nothing writes no audit entry and stamps nothing.
- Status: Proposal (O1.SEL, C58).

### deleteDevicePrinter

- Method and path: `DELETE /devices/{deviceId}/printers/{printerId}`
- Caller: web back office, or the cashier device itself.
- Permission: as `createDevicePrinter`.
- Request: path `deviceId`, `printerId`.
- Response: 200, `result` is `null` (`EmptySuccessBody`).
- Errors: 404 `E-140011` printer not found.
- Rules: when the default is deleted, the oldest remaining record becomes the default. A printer record is referenced by no sale, so a real delete is safe. Settled by the session on 20 December 2026 (LUM-52): oldest is by `createdAt`, then `id`. The delete writes `device_printer.delete` with the record as `before`, and the printer that becomes the default gets `device_printer.update`. The write stamps the outlet of the device as the last statement.
- Status: Proposal (O1.SEL, C58).

### Error codes for block 14

- `E-140001`: status 409, field `name`. A tender with this name exists, ignoring letter case. The field is settled by the session on 20 December 2026 (LUM-50).
- `E-140002`: status 400, field `kind`. A `cash` tender cannot be created. The field is settled by the session on 20 December 2026 (LUM-50).
- `E-140003`: status 404. Tender not found. A tender of another tenant is not found either. Settled by the session on 20 December 2026 (LUM-50).
- `E-140004`: status 409, field `isActive`. The `cash` tender cannot be made inactive. The field is settled by the session on 20 December 2026 (LUM-50).
- `E-140005`: status 400, field `tenderIds`. An outlet tender list lacks `cash` or holds an inactive or unknown tender. The field is settled by the session on 20 December 2026 (LUM-50).
- `E-140006`: status 400, field `pbjtRate`. `pbjtRate` is above 10. The field is settled by the session on 20 December 2026 (LUM-50).
- `E-140007`: status 409, field `name`. A discount with this name exists, ignoring letter case. The field is settled by the session on 20 December 2026 (LUM-51).
- `E-140008`: status 400, the field that is wrong. A discount `kind` does not match its fields, or `percent` is 0. A `percent` above 100 is `E-100005`, because it cannot match the pattern. The field is settled by the session on 20 December 2026 (LUM-51).
- `E-140009`: status 404. Discount not found. A discount of another tenant is not found either. Settled by the session on 20 December 2026 (LUM-51).
- `E-140010`: status 409. A device already holds the maximum of printer records. No field. Settled by the session on 20 December 2026 (LUM-52).
- `E-140011`: status 404. Printer not found. A printer of another device or another tenant is not found either. No field. Settled by the session on 20 December 2026 (LUM-52).

## Open questions

The questions and their proposed answers are in `questions.md`. This table maps the ids used above to its rows.

| Id here | Row in `questions.md` |
|---|---|
| O1 | O1.SEL |
| Q21 | Q21 |
| N10 | C96 |
| N11 | C97 |
| N12 | C98 |
| Inactive tender and outlet selections | C120 |
| O6 | O6 |
| N2 | C5 |
| N4 | C11 |
| N8 | C12 |
| N9 | C58 |
| Team 18, 19, 20 | 18, 19, 20 |
| Billing (writes by a read-only tenant) | C1 |
| Catalogue N11 (client-made id) | C86 |
