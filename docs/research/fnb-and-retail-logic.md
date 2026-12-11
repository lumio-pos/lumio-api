# F&B and retail business logic

What the research says about the stock and sales rules that shape the data model: recipes and
prep items, units, yield, costing, when stock is deducted, voids and waste, stock counts,
shifts and cash, retail prices and promotions, and scale barcodes.

The owner decided the F&B rules on 10 December 2026 (Q20): stock is deducted at payment,
negative stock is allowed and flagged, costing uses a moving average, and recipes are versioned.
The owner decided on 11 December 2026 that retail in release 1 is simple (Q22), that release 1
has recipes mixed per order only, and how shifts and till close work. Each decision is in the
section it settles.

How to read this file. Each bullet under "Findings" is a sourced fact: the link and the check
date at the end of the bullet cover every sentence in it. "Search summary" means only a
search-engine summary of the page was seen. A bullet that starts with "Assessment" is a
judgement, not a sourced fact.

## Recipes, prep items and versions

Decided by the owner on 11 December 2026: release 1 has recipes mixed per order only. Stocked prep
items and production batches are phase 2.

### Findings

- majoo stores an ingredient list per product and lowers ingredient stock automatically when the product sells. A recipe may use a different unit from the stock unit, and each variant can have its own recipe. ([majoo: aplikasi inventori](https://majoo.id/aplikasi-inventori), checked 2026-12-09)
- Toast holds stock at the ingredient level, and each sale depletes each ingredient by the recipe quantity. When a prep item is used in another recipe, Toast depletes the prep item itself, not its raw components. ([Toast: inventory stock depletion](https://support.toasttab.com/en/article/Toast-InventoryStock-Depletion), checked 2026-12-09)
- In Toast, a recipe only depletes stock once it is marked complete, not draft. ([Toast IQ inventory overview](https://support.toasttab.com/en/article/Toast-IQ-Inventory-Overview), checked 2026-12-09)
- Zonal calculates stock for a past period from recipe versions with start and end dates, not from the current recipe (search summary). ([Zonal: versions based stock calculation](https://product.zonal.co.uk/customer/Content/Order%20Inventory%20and%20Menu%20Management/Enterprise/How%20To/Stock%20Admin/Versions%20based%20stock%20calculation.htm), checked 2026-12-09)

### Assessment

- Assessment: a recipe version has a valid-from time, and a sale line stores the recipe version it used. Editing a recipe creates a new version, so past costs and stock movements stay as they were.
- Assessment: a prep item is either made per order (its ingredients are deducted directly) or stocked (it has its own stock and a production event moves stock from ingredients to it).
- Assessment: the head bar interview should still check whether the first cafes need stocked batches from day one.

## Units without drift

### Findings

- Odoo users report unit ratios drifting through floating point, for example 6 stored as 5.999999999988. ([Odoo forum 81030](https://www.odoo.com/forum/help-1/question/uom-ratio-rounding-issue-enter-6-what-gets-saved-is-5-999999999988-v8-81030), checked 2026-12-09)
- Odoo's rounding precision makes each computed quantity a multiple of that value, and precision below 0.01 needs decimal-accuracy changes that "might cause inconsistencies". ([Odoo 14: units of measure](https://www.odoo.com/documentation/user/14.0/purchase/products/uom.html), checked 2026-12-09)

### Assessment

- Assessment: store each item's stock in one base unit with a fixed decimal type, and conversions as exact integer or decimal ratios to that base unit (1 kg = 1000 g, 1 dus = 24 pcs). Never store a float ratio.

## Yield and costing

### Findings

- Meez lists missing yield and prep loss among data causes of the gap between actual and theoretical food cost, and over-portioning, waste and theft among operational causes. Its variance bands: under 2 % of sales is well managed, 2 to 3 % acceptable, 3 to 5 % needs improvement, over 5 % calls for investigation. ([Meez: actual vs theoretical food costs](https://getmeez.com/blog/actual-vs-theoretical-food-costs), checked 2026-12-09)
- Restaurant365 offers cost update methods per item and location: a weighted average from the last count, a weighted average of the last three costing transactions, and the last received cost. ([Restaurant365: cost update method](https://docs.restaurant365.com/docs/purchased-item-record-cost-update-method), checked 2026-12-09)
- Odoo's AVCO recomputes the average cost on each receipt, and outgoing moves do not change it. FIFO keeps a valuation layer per incoming move. ([Odoo 19: valuation cheat sheet](https://www.odoo.com/documentation/19.0/applications/inventory_and_mrp/inventory/inventory_valuation/cheat_sheet.html), checked 2026-12-09)

### Assessment

- Assessment: with moving average (Q20), each goods receipt updates the item's average cost per outlet, and each sale line stores the cost at the time of sale. Reports then never recompute history.
- Assessment: a yield percentage per ingredient (edible weight over purchased weight) is a later addition. Without it, theoretical cost reads low.

## When stock is deducted, voids and negative stock

### Findings

- Toast IQ decrements inventory when the order fires to the kitchen, and says modifier selections have no effect on inventory depletion (search summary). ([Toast IQ inventory overview](https://support.toasttab.com/en/article/Toast-IQ-Inventory-Overview), checked 2026-12-09)
- In Toast, when calculated stock reaches zero the item shows as out, and a new physical count overrides the calculated figure. ([Toast: inventory stock depletion](https://support.toasttab.com/en/article/Toast-InventoryStock-Depletion), checked 2026-12-09)
- Oracle Simphony's back office treats a void as an item never made, so the prep count falls, and a return as an item made and then refunded, so the prep count stays (search summary). ([Oracle: voids vs returns](https://docs.oracle.com/en/industries/food-beverage/back-office/20.1/rarrg/c_common_calc_void_return.htm), checked 2026-12-09)
- Lightspeed Restaurant 7.23 added custom void reasons and lets the operator restore stock for a voided item depending on the reason (search summary). ([Lightspeed Restaurant 7.23 release notes](https://lightspeedhq.com/release-notes/restaurant/lightspeed-restaurant-7-23), checked 2026-12-09)

### Assessment

- Assessment: with deduction at payment (Q20), stock moves only when a sale is paid, as delta events in an append-only stock ledger. Deltas from several offline devices commute, so the server applies them in any order.
- Assessment: negative stock is allowed and flagged, never blocked, because an offline device cannot know the true count.
- Assessment: a void after payment is an online refund (refunds are online-only), and its reason decides whether stock returns or is booked as waste.
- Assessment: modifiers that use ingredients (extra shot, no sugar) need their own stock effect, which Toast does not provide.

## Waste and stock counts

### Findings

- majoo records stock in and out, stock counts (opname), waste and transfers between outlets, and a count can be full, partial or uploaded as a spreadsheet. ([majoo: minimarket and grosir](https://majoo.id/bisnis/aplikasi-kasir-dan-point-of-sale-minimarket-dan-grosir), checked 2026-12-09)

### Assessment

- Assessment: waste, opname adjustments, transfers and receipts are all ledger events with a type and a reason. An opname records the counted quantity and the computed difference at count time, so later sales that sync late do not change the recorded difference.

## Shifts and cash

Decided by the owner on 11 December 2026: a shift belongs to the till (the cashier device), not to
a person, and records who opened it and who closed it. Selling needs an open shift. Till close in
release 1 is the shift close, a day-close report per outlet and business date with totals per
tender, and manual matching of non-cash tenders by reference number against the bank statement or
the EDC slip. A day lock that blocks later edits and automatic matching against gateway data come
later.

### Findings

- Loyverse opens a shift with an opening cash amount, records pay-ins and pay-outs, computes expected cash from cash sales, refunds and pay-ins and pay-outs, and shows expected, counted and difference at close. A blind close hides the expected amount from cashiers. ([Loyverse: shift management](https://help.loyverse.com/help/shift-management-loyverse-pos), checked 2026-12-09)
- Shopify POS register sessions use the same ideas of expected and counted cash and cash movements. ([Shopify: register sessions](https://help.shopify.com/en/manual/sell-in-person/shopify-pos/cash-register-management/register-sessions-in-shopify-pos), checked 2026-12-09)

### Assessment

- Assessment: shift open, pay-in, pay-out and close are ops that sync like sales. The server recomputes expected cash from synced ops, so a device clock or a lost op shows up as a difference rather than hiding it.
- Assessment: with a shift per till, people who swap on one till stay in the same shift, so each sale should name the staff member signed in.

## Retail prices, units and promotions

Decided by the owner on 11 December 2026 (Q22): retail in release 1 has single items with one
unit and one barcode each, and no variants, multiple units, price levels or customer debt
(kasbon). The findings below on units and quantity tiers do not apply to release 1.

### Findings

- majoo lets one product be sold in several units with the price worked out per unit. ([majoo prime retail](https://majoo.id/prime/retail), checked 2026-12-09)
- majoo sets wholesale (grosir) prices by quantity tier, for example 1 to 10, 11 to 50 and 51 or more, and can apply the tier price automatically. ([majoo: minimarket and grosir](https://majoo.id/bisnis/aplikasi-kasir-dan-point-of-sale-minimarket-dan-grosir), checked 2026-12-09)
- Microsoft Dynamics 365 Commerce discounts compete within a priority level and compound across levels, and within one level the best deal wins. ([Microsoft Learn: discount prioritization](https://learn.microsoft.com/en-us/learn/modules/manage-retail-pricing/06-discounts-prioritization), checked 2026-12-09)

### Assessment

- Assessment: a fixed price resolution order (base price, then outlet override, then quantity tier, then promotions) computed on the device, with the result snapshot stored on each sale line. The server accepts the device's price as a fact and never recomputes it.
- Assessment: in release 1 this order is the base price, then promotions, because the retail scope has no quantity tiers and outlet overrides are a later addition (`backend-architecture.md`).

## Scale barcodes

### Findings

- GS1 prefixes 20 to 29 are for restricted circulation, and each GS1 member organisation defines their layout. ([GS1: summary of prefixes 20 to 29](https://www.gs1.org/docs/barcodes/SummaryOfGS1MOPrefixes20-29.pdf), checked 2026-12-09)

### Assessment

- Assessment: if scales are supported, the barcode layout (prefix, item digits, weight or price digits) is a setting per tenant, because no single Indonesian layout was found.
