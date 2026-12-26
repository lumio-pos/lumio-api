# Stock records contract draft

Release 1, built. Paths, envelope, errors, paging, money and quantity formats, record creation, credentials, outlet scope, the read-only tenant, cost fields and caching are in [conventions.md](conventions.md).

## Scope

- Stock is kept per outlet and per item, with an on-hand quantity, a moving-average cost and an optional low-stock threshold. Basis: owner decision Q20 (10 December 2026) and the release 1 scope (11 December 2026). The field set is a proposal (O1.STK).
- One append-only stock ledger holds every change. Movement types: `sale`, `refund_return`, `goods_in`, `adjustment`, `waste`, `count`. A row is never edited or deleted. Basis: Q20 and `client-needs.md`, "Stock ledger". The type list is a proposal (O1.STK).
- Stock is kept for an item or for an ingredient, under one `itemId`. Proposal (C52): an ingredient is an `Item` with a flag that hides it from the cashier grid, so stock needs no second resource.
- Moving-average cost: goods received at a price and a refund return recompute the average, other movements use it and never change it. Until goods are received the typed cost of the item counts ("Cost of a unit"). Basis: Q20 (moving-average cost) and C61. The formulas are a proposal (O1.STK).
- Goods in, manual adjustments, the waste log with reasons and the stock count are written in the back office, and on a till for the staff member who is signed in on it. The desktop cashier does so by role. Decided by the owner on 24 December 2026 (LUM-288). A till without internet keeps the record and sends it later ("Records that waited"). `pushOperations` holds no stock operation (C13).
- Stock is deducted at payment, through the recipe version when the item has a recipe. Negative stock is allowed and flagged, never refused. Basis: Q20 and release 1 recipes mixed per order (11 December 2026). The server effect is described below and has no HTTP operation of its own.
- Low-stock thresholds per outlet and item, a list of low and negative items for the owner, and one push event when an item falls to its threshold. Basis: `client-needs.md`, "Push alerts to the owner app", and team item 24.
- Transfers between outlets are not in release 1. Proposal (C40): record goods in at one outlet and an adjustment at the other.
- A lapsed tenant keeps reading stock and its ledger. Its stock writes are refused (`tenant_read_only`, conventions.md, "Read-only tenant"). A sale already made on a device and pushed later is still applied and still deducts stock, because sync never drops a sale (O7).
- Stock is not pulled to devices, and no sale waits for it. Proposal (C34). A till reads the levels of its own outlet with `listStockLevels` and `getStockLevel`, and may keep them to show them without internet. Settled by the session on 24 December 2026 (LUM-294).
- Built in LUM-57 (goods in, adjustments, waste, levels, thresholds, alerts and the ledger). The sale and refund writes come with their own issues and use the same locks. Settled by the session on 21 December 2026 (LUM-57), as the following points:
  - A quantity is kept as whole thousandths and a cost as whole ten-thousandths of a rupiah, both in a `bigint`, so no decimal type is needed. A request quantity or change has up to 9 whole digits and 3 decimals, a cost up to 9 whole digits and 4 decimals, and the quantity on hand stays within 12 whole digits and 3 decimals either way. A change that would leave that range is refused with `E-220003` on its quantity field, before anything is written.
  - The average and every total are worked out in 128-bit integers. A `totalCostAmount` is `quantityDelta` times `unitCostAmount`, rounded half away from zero to 4 decimals.
  - Every write needs `isStocked`, an ingredient or not. An archived item is accepted, because the leftovers of a delisted item are real. `unavailableOutletIds` of the catalogue is ignored. A write in an archived outlet answers 409 `E-180004`, and a read works.
  - An item whose `isStocked` is switched off keeps its level and its ledger, which the lists and the get still show. Writes, including the threshold, answer `E-220002` for it, and the alerts and the filters `low` and `negative` leave it out. A recipe that names such an ingredient can only take it down (LUM-60).
  - One write locks the levels it touches in ascending order of item, whatever the order of its lines, so two writes never wait on each other in a cycle. Goods in, adjustments, waste and the count, and later the sale and the refund, all go through the one helper that does it.
  - The ids of the `goods_in` movements are made by the server. The `id` of a receipt is only the anchor of a repeat, and its hash covers the outlet, the reference, the note, the lines in ascending order of item and `occurredAt` when it was sent. An adjustment and a waste entry keep a hash on the movement, so the same `id` under another type, outlet or value is `id_conflict`, and so is the id of a movement that a receipt wrote.
  - A repeat of a receipt is told from a new one by the unit costs too, so a user who holds `stock.manage` but not `costs.view` could find a price by resending the same `id` with guesses, 200 for the right one and 409 for the others. The contract wants those two answers, so this is accepted. A caller who knows an `id` made it or can read the ledger already knows the rest of the receipt.
  - A movement from a till has the time it happened there, so a till that was offline adds movements days back. A client that keeps a copy of the ledger reads the last days again, whatever the order.
  - A write is recorded in the audit log with the quantities and never a cost: `stock_receipt.create`, `stock_adjustment.create`, `waste_entry.create` and, when the threshold changes, `stock_level.update`.
  - An `opening_balance` adjustment costs the typed cost while no goods were received. The next receipt averages its price with that stock at its typed cost, or takes the price paid as the average when the cost is unknown.
- Built in LUM-58 (the stock count). Settled by the session on 21 December 2026 (LUM-58), as the following points:
  - A counted quantity is written as a request quantity, with up to 9 whole digits and 3 decimals, and it is 0 or more: a negative one is `E-220003` on `lines.<n>.countedQuantity`, and one that does not match the pattern is `E-100005`. A count of 0 records an empty shelf.
  - The lines are checked in body order before anything is written: the name, then the count of lines (`E-220006`), then each line in order: its item, a repeat of that item (`E-220006`), its quantity. An item that does not exist is 404 `E-220001` and one that is not stocked is 409 `E-220002`, each on `lines.<n>.itemId`, the first unknown one before the first unstocked one. An archived item is accepted.
  - The difference of a line must fit a movement, which is at most 999999999999 thousandths of a unit either way. A count that would need more is `E-220003` on that line. It can only happen when the quantity on hand is about a billion units or more, so it is a defined refusal and not a limit anyone meets.
  - A count locks the levels it names in ascending order of item, as every stock write does, and reads `expectedQuantity` from the locked rows. A line with no difference writes no movement and leaves its level alone. The header of the count is written after the levels, because it holds the total and the number of pending devices, which only the locked rows give. A twin request with the same `id` waits for the levels, finds the stored header and answers it, having written nothing.
  - `differenceCostAmount` is `difference` times the unit cost, `"0"` when that is unknown, rounded half away from zero to 4 decimals as `totalCostAmount` of a movement is. The total is the sum of the rounded lines, so it equals the sum of the lines shown. Both are stored, so a list shows the total without reading the lines. They are null without `costs.view`.
  - `itemName` of a line is the name when the count was made. A repeat and the get answer from the stored lines and never recompute, also when an item was unstocked since. The lines of a response are ordered by item name, then item id.
  - A repeat is told from a new count by the outlet, the name, `occurredAt` when it was sent and the lines in ascending order of item with the numbers as the API writes them, so the lines in another order or `1.50` for `1.5` are still a repeat.
  - `countedAt` and `businessDate` are those of the `count` movements, from the clock of the server after the locks, or the `occurredAt` of a count from a till. A count that waited for a lock or on a till can therefore commit after a count with a later `countedAt`, and a client that follows the list with an open cursor can miss it, as for the ledger.
  - `pendingDeviceCount` counts the devices that may still hold unsent operations and have been enrolled in the outlet: those with an unsent outbox at their last push (`pendingOperationCount` plus the operations the push skipped, sync.md), and those with an open shift of the outlet whose `lastSyncAt` is more than 30 minutes old, because an online till pushes at least every 15 minutes (settled by the session on 23 December 2026, LUM-124). So a till that moved to another outlet and still holds sales of this one is counted. A revoked device counts while its push window is open, and not after it drained or the window ended, because its operations can no longer arrive. A till that went offline less than 30 minutes ago with a drained outbox is not counted, and neither is one whose shift the server does not hold as open, because it was opened offline or force closed.
  - `E-220001` for a count that is not in the outlet names `stockCountId`. A count of another outlet of the tenant is not found either.
  - The write is recorded as `stock_count.create` with the counted quantities, the differences and the number of pending devices, and no cost.

- Opened to a till in LUM-294. Settled by the session on 24 December 2026 (LUM-294), as the following points:
  - A till calls goods in, adjustments, waste, the count, the threshold and the alerts for its staff member, whom it names in `x-lumio-staff` (`devices.md`, "The signed person"). The rules of each operation are the same as for the back office: the role of the person needs the permission, `staffId` of a movement and `countedBy` of a count are the person, and the audit entry names the person and the till.
  - The till itself reads the levels of its outlet, with no staff member and with the costs, because it keeps them for the time without internet and shows them by the role of whoever is signed in then.
  - `pendingDeviceCount` of a count from a till leaves that till out (`StockCount`). Settled by the session on 25 December 2026 (LUM-295).
  - The ledger and the list of the counts stay in the back office.

## Cost of a unit

One unit of an item costs the moving average of the outlet when that is above 0, else the typed cost of the item (`costAmount`, [catalogue.md](catalogue.md)), else it is unknown. An average of 0 counts as no average. An unknown cost is null and never profit. A cost of 0 is known. Goods received free on an empty shelf leave the average at 0, so the typed cost counts for them, and with no typed cost their cost is unknown. Type 0 to say they are free.

The cost of a sale line is worked out when the server stores the sale and never again:

| Line | Cost |
|---|---|
| Recipe with lines, with its modifiers | The sum of the ingredients, each at its unit cost. The typed cost of the sold item is not used. |
| Stocked item without a recipe | The quantity times its unit cost, plus the ingredients of its modifiers. |
| Item that is not stocked and has no recipe, goods or a service | The quantity times the typed cost, plus the ingredients of its modifiers. |
| Any part unknown, an ingredient that a modifier adds and the tenant does not hold included | Null for the whole line. |
| Quantity 0 or below, an item the tenant does not hold, or a line with `isPassThrough` true | Null. |
| Stock or a cost too large to keep | Null for every line of the sale (point 9 of "Sale deduction at payment"). |

- A sale below zero stock uses the same unit cost and does not change the average.
- Goods receipt: the unit cost of the level is the old average that is mixed with the price paid. So stock on hand from an opening balance or a count keeps its typed cost: 8 on hand at a typed cost of 2,800 and 5 received at 3,000 give an average of 2,876.9231. When the unit cost is unknown, or on hand is 0 or below, the price paid becomes the average.
- Goods received with no price (`unitCostAmount` null): the movement has the unit cost of the level, `"0"` when it is unknown, and the average stays as it is, also at 0. So the typed cost never becomes the average, and a person who does not know the price changes no cost. Settled by the session on 25 December 2026 (LUM-295).
- Refund line: its cost is its share of the cost of the sale line, for both stock actions and also when no stock row is written. With `C` the cost of the sale line, the refunds of the line so far plus this one have `floor((2 * C * k + Q) / (2 * Q))` for `k` of `Q` units, and this refund has the difference, so the refunds of a line add up to its cost. It is null when the cost of the sale line is null. A pushed refund moves stock only for the units that were left, at the time of the till (LUM-140).
- Return to stock: the average stays as it is when on hand is below 0, because the cost of the old sale would replace it (LUM-124), when the average is 0, because a return never gives an item its first average, and when the item had no average at the sale (`averageCostAfterAmount` of the `sale` row is 0), because its cost was typed or unknown and not the price of goods received. Else it is mixed in as goods received are.
- Goods sold before they were received keep the cost known at the sale. With a typed cost of 2,800, 5 sold from an empty shelf cost 14,000. When 10 then come in at 3,000, the 5 on hand are worth 15,000, and 1,000 of the 30,000 paid is in no profit figure.

Basis: owner decision of 23 December 2026 (LUM-129). The points on an average of 0, the receipt, the refund and the return are settled by the session on 23 December 2026 (LUM-135), and the return of goods sold without an average on 23 December 2026 (LUM-155).

## Sale deduction at payment (server effect, no operation)

sync.md owns the sale operation and its request. This is what the server does to stock when it applies a paid sale.

1. For each sale line the server writes movements in the same transaction as the sale. A line with a recipe version deducts its ingredients, whether or not the item itself is stocked. A line with no recipe version deducts the item itself when the item's `isStocked` is true. A recipe version with no lines means the item has no recipe, so a line that carries it deducts the item itself when `isStocked` is true (C119). A line with neither writes none. Built in LUM-60. Settled by the session on 21 December 2026 (LUM-60), as the following points:
   - A version that the server does not hold, that belongs to another item or that has no line is read as no recipe, and raises no flag. A till sends a version that it made without internet before the sale (`conventions.md`, "Creating a record"), and versions are never deleted, so only one that the server refused is unknown here.
   - A line of quantity 0 or below, which the sale flags `totals_mismatch`, takes nothing out, because a negative quantity times a negative change would put stock back. A line whose item the tenant does not hold (flagged `unknown_reference`) takes nothing out, options included, and a change whose ingredient the tenant does not hold is skipped: there is no level to take it from.
   - A line with `isPassThrough` true takes nothing out. It names the item of its fee line, which would count twice. Settled by the session on 23 December 2026 (LUM-139).
   - An unstocked item that is sold as itself writes nothing, because `isStocked` decides and is read when the sale is applied. An ingredient, whether named by the recipe or by a modifier change, is deducted whatever its `isStocked`, as the LUM-57 point says, so one switch later never stops a real ingredient from leaving the ledger. The cost is that an ingredient that is not tracked, such as ice or water, runs negative in the level list, and it cannot be corrected, because a write for it answers `E-220002`. So the alerts and the filters `low` and `negative` leave it out. Settled by the session on 25 December 2026 (LUM-326).
   - An archived item, an archived ingredient, an ingredient that is no longer flagged as one and an archived outlet are deducted by id, because sync never drops a sale.
2. An item without a recipe writes one `sale` movement of `-quantity`, and the ingredients of its modifiers are taken out too. An item with a recipe writes one `sale` movement per ingredient. The quantity is the ingredient quantity of the recipe version stored on the line, times the line quantity, plus or minus the ingredient effect of its modifiers. The movement stores the sale id, the sale line id and the recipe version id. The modifier ingredient deltas are read from the `ingredientDeltas` of the sale line modifiers, which copy the deltas the sale used, so a sale that syncs late never uses changed deltas. Proposal (C62). The line quantity is a whole number and a recipe or a change is in thousandths, so a deduction is exact and nothing is rounded. The net is per line and item, and a change that outweighs the recipe leaves nothing to take out and writes no row, never a positive `sale` row. `recipeVersionId` of a movement is the version the line was deducted by, and null for an item deducted as itself and for a line with an empty version. Settled by the session on 21 December 2026 (LUM-60).
3. The movement uses the unit cost at the moment it is applied ("Cost of a unit"), and stores it as `unitCostAmount`, `"0"` when it is unknown. The line cost on the sale snapshot is the sum of these costs, filled by the server at ingest. Proposal (C70). The cost of a movement is rounded half away from zero, so the cost of a line that takes stock out equals the sum of the rows the ledger shows. A line of an item that is not stocked has a cost and no movement. The cost is stored as whole ten-thousandths of a rupiah and shown as `costAmount` with the sale reads. Settled by the session on 21 December 2026 (LUM-60) and on 23 December 2026 (LUM-135).
4. If on-hand ends below zero, the movement is written anyway, `isNegativeAfter` is true and the level reads `isNegative` true. Nothing is refused and the sale is never rejected for stock. A sale writes its movements in the order of the receipt (`position`) and then of the item, and `isNegativeAfter` follows one running quantity per item through the whole sale, so two lines of one item show the shelf running out on the line that emptied it. Settled by the session on 21 December 2026 (LUM-60).
5. The triple (sale id, sale line id, item or ingredient id) is unique, so a sale pushed twice deducts once. The sale id is part of the key because a line id is unique only inside its sale, and a cloned till reuses them. The write is a plain insert: the claim of the sale already makes it happen once, so a conflict can only be a bug, and it parks the sale with an alert and never skips it silently. Settled by the session on 21 December 2026 (LUM-60).
6. A missing stock level row is created at zero on first use.
7. `occurredAt` and `businessDate` of the movement are those of the sale. The unit cost used is the one at apply time, so a sale that syncs late uses the cost of the day it syncs. A late sale therefore sits back in time in the ledger, while `isNegativeAfter` and the average follow the order it was applied in, and `createdAt` shows when.
8. A refund (sales-refunds.md) carries a `stockAction` per refund line, which sales-refunds.md owns.
   - `return_to_stock`: the server writes a `refund_return` movement for the refunded quantity at the unit cost of the `sale` row, and recomputes the average as `goods_in` does, so on-hand times average still equals the ledger sum, except in the cases that keep the average ("Cost of a unit"). Proposal (C61).
   - `waste`: the server writes one movement of type `waste` with reason `refund` and `quantityDelta` 0. The goods were deducted by the sale and do not come back, so on-hand and the average cost stay as they are. The row records the wasted quantity in `wastedQuantity` and its cost at the unit cost of the `sale` row, for the waste report. Proposal (C87, C116).
   - Settled by the session on 21 December 2026 (LUM-63): one row for each item of each refunded line, not one for the line. The rows come from the `sale` rows the line wrote and never from the recipe, so a recipe that changed since the sale changes nothing, and a line that took no stock out (an unknown item, an unstocked item with no recipe, a sale that took no stock out) writes no row, whatever its `stockAction`. A refund of `q` of `Q` units gives back the share of each sale row that the running total gives: with `D` the quantity the sale row took, the rows of the earlier refunds of the line plus this one give `floor((2 * D * k + Q) / (2 * Q))` for `k` units refunded, and this refund writes the difference. Today `D` is a whole multiple of `Q`, so the share is exactly `q * D / Q`, and any split of the line adds up to the whole row. The `unitCostAmount` of the row is the unit cost of the sale row. The cost of a refund line is not the sum of the rows but its share of the cost of the sale line ("Cost of a unit", LUM-135), so it can differ from that sum by at most one ten-thousandth of a rupiah for each row and one for the line. A line that is returned and one that is written off both show their cost. The levels of the items of a refund are locked once, with the stock lock of the outlet, as a sale does, and the rows of two lines that share an item run through the level in the order of the receipt.
   - For a recipe line both are written per ingredient.

9. A deduction above 999999999999 thousandths, a quantity on hand that would leave its range, or a line cost that does not fit the column cannot be stored. Stock never refuses a sale and the contract parks only an operation it cannot read, so the whole sale then takes no stock out, every line cost is null, and the sale is flagged `totals_mismatch` with the reason code `E-400014` (sales-refunds.md, "Error codes"). It is a flag of a sale that was stored, and the flags are the only thing of a sale that changes after it is stored. `E-220003` is an HTTP code and has no meaning there. Settled by the session on 21 December 2026 (LUM-60).
10. Every writer of stock takes one lock on the outlet before it locks its levels. A push carries up to 50 sales, each locking its levels on its own, and ascending order inside one call does not order two calls, so two tills that sold milk and beans in opposite orders, or a push and a count, would deadlock. With the lock they run one after another. A back-office write of the outlet therefore waits for a push that is draining, which is under the statement timeout. The load test of LUM-61 measured it (`docs/stack.md`, layer 3, Measured): with five tills draining at once on one core, a stock receipt waited 1.31 s at most and a push request took 1.52 s at most, against a statement timeout of 5 s. A request is held to 20,000 stock movements for this reason (`sync.md`, "pushOperations", Budget): without that, one request of the largest sales held the lock for 14.6 s. Settled by the session on 21 December 2026 (LUM-60), measured on 21 December 2026 (LUM-61). A write that waits for the lock can also be stopped to end a deadlock between two other requests (`sales-refunds.md`, "createRefund"). It answers 503 `E-100004` and is safe to repeat (LUM-323).
11. The movement names the staff member of the sale when the tenant holds the profile, a deactivated one included, and none otherwise, so a sale from an unknown profile is deducted and not parked. No audit entry is written for a movement: the `sale.create` entry of sync.md covers the sale and lists its flags. Settled by the session on 21 December 2026 (LUM-60).

Stock deltas that sync carries come from the sale and refund, never from a stock operation of the device.

## Records that waited

A till without internet keeps goods in, an adjustment, waste or a count and sends it later, with the time it happened. Settled by the session on 25 December 2026 (LUM-295), as the following points:

The time:

- A till sends `occurredAt` with every stock record, also with one that it sends at once, so the body is the same at every try. It is the time when the person saved the record, by the one clock of the till (`sync.md`, "Scope"): an instant in UTC, written as `soldAt` is. A record without it gets the time of the server. From the back office it is `invalid_body` on `occurredAt`.
- The server takes a time of at most 5 minutes ahead of its own. A count is at most 7 days back, the window outside of which a sale is flagged (C68). Goods in, an adjustment and waste are at most 14 days back: a till that is locked after 7 days without contact records no stock either, so nothing in its queue is more than 7 days older than a count in it. The movement gets that time and the business date that holds it.
- With any other time, goods in, an adjustment and a waste entry get the time of the server, which the answer shows. A count is refused with `invalid_body` on `occurredAt`, because at the time of the server it would wipe out what moved since. The shelf is counted again.
- The average cost and `isNegativeAfter` follow the order in which the records arrive, as point 7 of "Sale deduction at payment" says.

A count from a till:

- `expectedQuantity` is the quantity on hand at `occurredAt`: the one now less every movement of the item in the outlet after that time. `difference` is `countedQuantity` minus it, and it is added to the quantity on hand now, which can end below 0. Example: 10 are on hand. The count of 11:00 finds 8, a delivery of 13:00 brings 5, and the count arrives at 14:00, when 15 are on hand. It expects 15 - 5 = 10, the difference is -2, and 13 are on hand after it.
- A movement with the very same time counts as before the count, and so does one that the server held more than 5 minutes before the count, whatever its own time says.
- An item that has a count with a later `countedAt` in the outlet keeps its quantity on hand. Its line shows `expectedQuantity` and `difference`, `movementId` is null and `differenceCostAmount` is `"0"`, because the later count found the same loss.

The queue of the till:

- A till has one queue for its operations and its stock records, in the order things happened. It pushes the operations before a stock record, sends the record, and goes on with the push. A record made while others wait goes behind them. The order matters in two cases:
  - A sale that arrives before its delivery can keep an unknown cost for good ("Cost of a unit").
  - A sale or a stock record of 10:50 that arrives after the count of 11:00 counts twice until the next count.
- A record that gets no answer, a 401, a 429 or a 503 is sent again as any call is, before what is behind it. The exception is a record that got a 503 in 10 rounds in a row, in each of which another push or pull of the till got a normal answer (a round is one exchange on the normal timer of the till, not a quick retry): the till goes on as after a 500, or one record would stop every sale behind it (LUM-348). A 409 `E-100009` says that an earlier call was stored, and the record is done.
- Any other refusal but a 500 stores nothing of that call. The till takes the record out of the queue, so it does not hold up what is behind it, and keeps it. It never drops one by itself. The table below says what happens then.
- An earlier call that got no answer, a 500 or a 503 may have stored a refused record all the same. So before a person enters it in the back office under a new `id`, they look in the stock movements of that time.
- A count waits on the till while a refused receipt, adjustment or waste entry that was ahead of it and has one of its items is neither sent nor deleted. Else the count finds the loss of that waste, and the waste is taken off again when somebody sends it. Nothing else waits. The count is still right when it goes later, because it has its own time. Only when the refused record was older than 14 days by then, so that the server gave it another time, the till takes its items out of the counts that waited, and a person counts them again.
- The stock records in the queue count in `pendingOperationCount` of a push (`sync.md`). A refused one has left the queue and does not count, and neither does a count that waits for it, or no day would be complete (`isComplete`, `shifts-till-close.md`) before somebody looked at them.
- A till keeps a stored record for 14 days, as it keeps an operation. After a pull that answers `reset: true` it puts these records back into the queue with the operations ("Restore" in `sync.md`, "pullChanges"), because a restore of the database loses them too. A repeat of a record that the server still holds changes nothing. A repeat that is refused for its person goes again in the name of the next person on the till who may record stock, and the till asks nobody: the restore may have lost the person together with the record. One that is refused for its outlet is ignored.

| Answer | What the till does |
|---|---|
| 403 `E-160006`, `E-160007` or `E-110011`, for the person (`devices.md`, "The signed person") | The till sends the record again when a lock ends. Or a person on the till who may record stock looks at it and sends it in their own name: the same `id`, body and `occurredAt` with the header of that person. `staffId` is then the person who sent it, and the till writes the name of the first person into `note` when that field is free. |
| 403 `E-100010` | The tenant is read-only. The till sends the record again when the tenant may write. |
| 400, 404 or 409, such as `E-220002` for an item that is not stocked any more | A person on the till looks at the record, corrects it or takes the line out, and sends it with the same `id` and `occurredAt`, or deletes it. |
| 403 `E-170005` or `E-180002` | The till was revoked, or is enrolled to another outlet now, and can never send a record of the old outlet. It takes them all out of the queue, or a revoked till would never confirm an empty one, and shows them to a person, who can enter them in the back office at the time of the server, but not a count: the shelf is counted again. |
| 500, or a 503 in 10 rounds as above | The till sends the record again later, with the same `id`, body and `occurredAt`, because an earlier try may have been stored. |

## Resources

### StockLevel

Stock of one item in one outlet. A row exists once the item has had a movement, a count or a threshold.

| Field | Type and format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| `outletId` | string, uuid | required | | Outlet of the stock. |
| `itemId` | string, uuid | required | | Id of the stocked catalogue item or ingredient. |
| `itemName` | string | required | | Name from the catalogue now, not a snapshot. |
| `unit` | string | required | | Base unit label from the catalogue, such as `pcs`, `g`, `ml`. |
| `isStocked` | boolean | required | | False when the item keeps no stock any more: the level stays, and a write for it answers `E-220002`. Settled by the session on 25 December 2026 (LUM-117). |
| `onHand` | string, decimal | required | pattern `^-?[0-9]{1,12}(\.[0-9]{1,3})?$` | Quantity on hand in the base unit. Negative is allowed. |
| `averageCostAmount` | string, decimal | nullable | pattern `^[0-9]{1,9}(\.[0-9]{1,4})?$` | Moving-average cost per base unit, rupiah. `"0"` before the first receipt (C59). While it is 0, the typed cost of the item counts. Null without `costs.view`, but not for a till that reads the levels of its outlet. |
| `unitCostAmount` | string, decimal | nullable | pattern `^[0-9]{1,9}(\.[0-9]{1,4})?$` | What one unit costs in the outlet now, rupiah: `averageCostAmount`, or the typed cost of the item while the average is 0 ("Cost of a unit"). The value of the stock is `onHand` times this, and 0 for a level below 0 or with `isStocked` false. Null when no cost is known, and without `costs.view` as `averageCostAmount`. Settled by the session on 25 December 2026 (LUM-324). |
| `lowStockThreshold` | string, decimal | nullable | pattern `^[0-9]{1,9}(\.[0-9]{1,3})?$` | Alert level. Null means no alert level. |
| `isLow` | boolean | required | | True when a threshold is set and `onHand` is at or below it, so a negative level with a threshold is low. A negative level with no threshold has `isNegative` true and `isLow` false. |
| `isNegative` | boolean | required | | True when `onHand` is below zero. |
| `updatedAt` | string, date-time | required | RFC 3339 with offset | Time of the last movement or threshold change. |

### StockMovementType (enum)

- `sale`: a paid sale took stock out. Negative delta.
- `refund_return`: a refund put stock back. Positive delta. Recomputes the average cost as `goods_in` does, except in the three cases that keep it (C61).
- `goods_in`: goods received. Positive delta. Recomputes the average cost, but not when the line had no price.
- `adjustment`: a manual correction. Positive or negative delta.
- `waste`: stock lost. Negative delta. Always has a reason. A refund with `stockAction` `waste` writes it with reason `refund` and a delta of 0, because the sale already deducted the goods (C87).
- `count`: the difference found by a stock count. Positive or negative delta.

### StockReason (enum)

Used on `waste` and `adjustment` movements. A reason that does not fit the type is rejected (`E-220005`). The values `refund` and the movement types are owned here, the refund's `stockAction` is owned by sales-refunds.md. The list is a fixed enum, not editable per tenant. Proposal (C55).

- `expired`: waste. Past its date.
- `spoiled`: waste. Went bad before its date.
- `damaged`: waste. Broken or damaged in handling.
- `mistake`: waste. Made wrong or dropped.
- `staff_meal`: waste. Given to staff. Free staff meals are booked this way. Proposal (O6).
- `opening_balance`: adjustment. First stock entered for an item.
- `correction`: adjustment. A fix to a wrong figure.
- `refund`: waste. Written only by the server for a refunded line with `stockAction` `waste`. A client request that sends it is rejected (`E-220005`).
- `other`: waste or adjustment. Needs a `note`.

### StockMovement

One row of the ledger.

| Field | Type and format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| `id` | string, uuid | required | | Movement id. For `sale` and `goods_in` it is made by the server. For the others it is the client-made `id`. |
| `outletId` | string, uuid | required | | Outlet. |
| `itemId` | string, uuid | required | | Item or ingredient. |
| `itemName` | string | required | | Name from the catalogue now. |
| `unit` | string | required | | Unit of the item now, such as `pcs`, `g` or `ml`. |
| `type` | StockMovementType | required | | Why stock moved. |
| `quantityDelta` | string, decimal | required | non-zero except on the `waste` row of a refund, where it is `"0"`. Pattern `^-?[0-9]{1,9}(\.[0-9]{1,3})?$` | Signed change in the base unit. |
| `wastedQuantity` | string, decimal | nullable | greater than 0, up to 3 decimals | Quantity lost by a refund line with `stockAction` `waste`. Set only on that `waste` row, null on every other row. Proposal (C116). |
| `unitCostAmount` | string, decimal | nullable | pattern `^[0-9]{1,9}(\.[0-9]{1,4})?$` | Cost per base unit used for this movement, rupiah. For `goods_in` it is the price paid, or the unit cost at apply time when the line had no price. For `refund_return` and for the `waste` row of a refund it is the `unitCostAmount` of the `sale` row that took the goods out. For others it is the unit cost at apply time, `"0"` when it is unknown. |
| `totalCostAmount` | string, decimal | nullable | pattern `^-?[0-9]+(\.[0-9]{1,4})?$` | `quantityDelta` times `unitCostAmount`, rupiah, signed, rounded half away from zero to 4 decimals. A loss reads negative. On the `waste` row of a refund it is `wastedQuantity` times `unitCostAmount`, negative. |
| `averageCostAfterAmount` | string, decimal | nullable | | Average cost of the level after this movement. |
| `isNegativeAfter` | boolean | required | | True when on-hand was below zero after this movement was applied. |
| `reason` | StockReason | nullable | | Set for `waste` and `adjustment`. Null for other types. `refund` only on a `waste` row written for a refund. |
| `note` | string | nullable | max 500 | Free text. Required when `reason` is `other`. |
| `reference` | string | nullable | max 100 | Supplier invoice number on `goods_in`. |
| `documentId` | string, uuid | nullable | | Id of the receipt or the stock count that wrote it. |
| `saleId` | string, uuid | nullable | | Set on `sale`, `refund_return` and the `waste` row of a refund. |
| `saleLineId` | string, uuid | nullable | | Set on `sale`, `refund_return` and the `waste` row of a refund. |
| `soldItemName` | string | nullable | | Name of the product on the sale line, as it was sold, also on the row of an ingredient or of an option. Set on every row that has a `saleLineId`, null on every other row. |
| `recipeVersionId` | string, uuid | nullable | | Recipe version used, when the line had a recipe. |
| `staffId` | string, uuid | nullable | | Staff member who did it. Null for a system write. |
| `refundId` | string, uuid | nullable | | Refund that wrote the row, when one did. |
| `occurredAt` | string, date-time | required | RFC 3339 with offset | When it happened: the time that the till sent with a sale, a refund or a stock record, or server time for the back office. |
| `businessDate` | string, date | required | `YYYY-MM-DD` | Business day of the outlet for `occurredAt`. |
| `createdAt` | string, date-time | required | | When the transaction that wrote the row began. A write that waited for a lock shows a time before `occurredAt`, and a record that waited on a till one after it. |

### StockReceiptCreate

| Field | Type and format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| `id` | string, uuid | required | | Client-made receipt id. |
| `reference` | string | nullable | max 100 | Supplier invoice or delivery note number. |
| `note` | string | nullable | max 500 | Free text. |
| `occurredAt` | string, date-time | nullable | instant in UTC, only from a till | When the goods came in. A till sends it with every receipt ("Records that waited"). |
| `lines` | array of StockReceiptLineCreate | required | 1 to 200 items, one line per item | Goods received. |

### StockReceiptLineCreate

| Field | Type and format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| `itemId` | string, uuid | required | stocked item or ingredient | Item received. |
| `quantity` | string, decimal | required | greater than 0. Pattern `^-?[0-9]{1,9}(\.[0-9]{1,3})?$` | Received quantity in the base unit. |
| `unitCostAmount` | string, decimal | nullable | 0 or more. Pattern `^-?[0-9]{1,9}(\.[0-9]{1,4})?$` | Price paid per base unit, rupiah. Null or absent when it is not known, and `"0"` when the goods were free ("Cost of a unit"). |

### StockAdjustmentCreate

| Field | Type and format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| `id` | string, uuid | required | | Client-made id. It becomes the movement id. |
| `itemId` | string, uuid | required | stocked item or ingredient | Item to correct. |
| `quantityDelta` | string, decimal | required | non-zero. Pattern `^-?[0-9]{1,9}(\.[0-9]{1,3})?$` | Signed change. |
| `reason` | StockReason | required | `opening_balance`, `correction` or `other` | Why. |
| `note` | string | nullable | max 500 | Required for `other`. |
| `occurredAt` | string, date-time | nullable | instant in UTC, only from a till | When the stock was corrected. A till sends it with every adjustment ("Records that waited"). |

### WasteEntryCreate

| Field | Type and format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| `id` | string, uuid | required | | Client-made id. It becomes the movement id. |
| `itemId` | string, uuid | required | stocked item or ingredient | Item lost. |
| `quantity` | string, decimal | required | greater than 0. Pattern `^-?[0-9]{1,9}(\.[0-9]{1,3})?$` | Quantity lost, positive. Stored as a negative delta. |
| `reason` | StockReason | required | `expired`, `spoiled`, `damaged`, `mistake`, `staff_meal` or `other`. `refund` is not accepted. | Why. |
| `note` | string | nullable | max 500 | Required for `other`. |
| `occurredAt` | string, date-time | nullable | instant in UTC, only from a till | When the stock was lost. A till sends it with every waste entry ("Records that waited"). |

### StockCountCreate

| Field | Type and format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| `id` | string, uuid | required | | Client-made count id. |
| `name` | string | nullable | max 100 | Label, such as `Weekly count`. |
| `occurredAt` | string, date-time | nullable | instant in UTC, only from a till | When the shelf was counted. A till sends it with every count ("Records that waited"). |
| `lines` | array of StockCountLineCreate | required | 1 to 500 items, one line per item | Counted items. Items not listed are not counted and not changed (a partial count). |

### StockCountLineCreate

| Field | Type and format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| `itemId` | string, uuid | required | stocked item or ingredient | Item counted. |
| `countedQuantity` | string, decimal | required | 0 or more, up to 3 decimals | Quantity found on the shelf. |

### StockCount

A stored count. It is final once created.

| Field | Type and format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| `id` | string, uuid | required | | Count id. |
| `outletId` | string, uuid | required | | Outlet. |
| `name` | string | nullable | | Label. |
| `countedBy` | string, uuid | required | | Staff member who counted. |
| `countedAt` | string, date-time | required | | The `occurredAt` of a count from a till, else when the server applied it. |
| `businessDate` | string, date | required | | Business day of `countedAt`. |
| `totalDifferenceCostAmount` | string, decimal | nullable | | Sum of `differenceCostAmount` of the lines, rupiah, signed. |
| `pendingDeviceCount` | integer, int32 | required | min 0 | Devices of the outlet that may still have held unsynced ops when the count was applied: from the `pendingOperationCount` of their last push (sync.md), or an open shift and no sync for 30 minutes. A sale or a refund made on such a device before the count and synced after it changes the stock after the count, so the count may be off by it. The till that sends the count is left out, because what it still holds came after the count. The back office can warn. Proposal. |
| `lineCount` | integer, int32 | required | 1 to 500 | How many items the count holds, also in the list. |
| `lines` | array of StockCountLine | required | | Result per item. Empty in the list operation, full in the get and create operations. |

### StockCountLine

| Field | Type and format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| `itemId` | string, uuid | required | | Item. |
| `itemName` | string | required | | Name when counted. |
| `expectedQuantity` | string, decimal | required | | On-hand at `countedAt`. |
| `countedQuantity` | string, decimal | required | | Quantity entered. |
| `difference` | string, decimal | required | | `countedQuantity` minus `expectedQuantity`. Fixed at apply time. A sale or a refund that syncs later does not change it. |
| `differenceCostAmount` | string, decimal | nullable | | `difference` times the unit cost at apply time, `"0"` when it is unknown or no movement is written, rupiah, signed. |
| `movementId` | string, uuid | nullable | | The `count` movement. Null when no movement is written: `difference` is zero, or the item already had a count with a later `countedAt`. |

### LowStockThresholdUpdate

| Field | Type and format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| `lowStockThreshold` | string, decimal | nullable | 0 or more. Pattern `^-?[0-9]{1,9}(\.[0-9]{1,3})?$` | New alert level. Null or absent removes it. |

### StockAlert

| Field | Type and format | Required / nullable | Constraints | Meaning |
|---|---|---|---|---|
| `outletId` | string, uuid | required | | Outlet. |
| `itemId` | string, uuid | required | | Item or ingredient. |
| `itemName` | string | required | | Name from the catalogue now. |
| `isIngredient` | boolean | required | | True when the item is an ingredient. Added for LUM-165. |
| `unit` | string | required | | Unit of the item now, such as `pcs`, `g` or `ml`. Settled by the session on 25 December 2026 (LUM-117). |
| `onHand` | string, decimal | required | pattern `^-?[0-9]{1,12}(\.[0-9]{1,3})?$` | Quantity on hand in the base unit. |
| `lowStockThreshold` | string, decimal | nullable | pattern `^[0-9]{1,9}(\.[0-9]{1,3})?$` | Alert level. Null for a negative level that has none. |
| `isLow` | boolean | required | | True when a threshold is set and `onHand` is at or below it. |
| `isNegative` | boolean | required | | True when `onHand` is below zero. |

## Operations

All operations carry the tag `stock`. Envelope, `x-request-id`, 401, 403 and the unknown outlet (404) follow conventions.md, "Envelope, errors and request id", "Shared failures" and "Outlet scope". Cost fields follow "Cost fields": every response field whose name contains `Cost` is null without the cost permission `costs.view`. Where the caller is "a till for its staff member", the `x-lumio-staff` header names the person, whose role needs the permission, and the outlet is the one of the till. Permissions `stock.view`, `stock.manage` and `costs.view` follow "Credentials and permissions". An outlet in the path or the query must be in the caller's scope. The read operations work for a lapsed tenant. Every write is refused for a read-only tenant with `tenant_read_only`. Creates follow "Creating a record": the client sends the `id`, a repeat of the same body returns the stored result, the same `id` with another body is `id_conflict`. Lists follow "Paging and sorting".

### listStockLevels

- Method and path: `GET /outlets/{outletId}/stock-levels`
- Caller: web back office, owner app, a till for its own outlet
- Permission: `stock.view`, none for a till
- Request: path `outletId`. Query `search` (text in the item name), `status` (`all` default, `low`, `negative`), `page` (default 1), `pageSize` (default 50, max 200), `sort` (`itemName` default, `-itemName`, `onHand`, `-onHand`).
- Response: 200, `result` is an array of `StockLevel`. Offset paging with a total (the list is bounded by the catalogue).
- Errors: `invalid_query`. 403 `E-180002` for a till that names any other outlet than its own, an unknown one included.
- Rules: lists items that have a stock level row, including items with a threshold only. `status=low` includes negative items. `low` and `negative` list only active, stocked items, as `listStockAlerts` does. A till gets the costs and shows the levels only to a staff member with `stock.view`, and the costs only with `costs.view`.
- Status: Proposal (O1.STK).

### getStockLevel

- Method and path: `GET /outlets/{outletId}/stock-levels/{itemId}`
- Caller: web back office, owner app, a till for its own outlet
- Permission: `stock.view`, none for a till
- Request: path `outletId`, `itemId`.
- Response: 200, `result` is one `StockLevel`.
- Errors: 404 `E-220001` the item is not in the catalogue or has no stock level in this outlet. Only this operation needs a level. 403 `E-180002` for a till as in `listStockLevels`.
- Status: Proposal (O1.STK).

### setLowStockThreshold

- Method and path: `PUT /outlets/{outletId}/stock-levels/{itemId}/low-stock-threshold`
- Caller: web back office, a till for its staff member
- Permission: `stock.manage`
- Request: path `outletId`, `itemId`. Body `LowStockThresholdUpdate`.
- Response: 200, `result` is the updated `StockLevel`.
- Errors: 404 `E-220001`, 409 `E-220002` the item is not stocked, 400 `E-220003` the value is negative.
- Rules: creates the level row at zero when it does not exist. Setting a threshold at or above the current on-hand does not raise a push by itself. The push is raised only when a later movement crosses the threshold downward.
- Status: Proposal (O1.STK).

### listStockAlerts

- Method and path: `GET /stock-alerts`
- Caller: owner app, web back office, a till for its staff member
- Permission: `stock.view`. Returns only outlets in the caller's scope.
- Request: query `outletId` (optional filter), `isNegative` (optional: `true` lists the levels below 0, `false` those that are low and not below 0, absent both), `page`, `pageSize` (default 50, max 200).
- Response: 200, `result` is an array of `StockAlert`, offset paging with a total. Sorted by outlet name, then item name.
- Errors: `invalid_query`, 403 `E-180002` an `outletId` outside the caller's outlets, 404 `E-180001` an unknown `outletId` or one of another tenant.
- Rules: the levels that are `isLow` or `isNegative` across the caller's outlets, for items that are stocked and active, in outlets that are not archived. This is the list the owner opens after a low-stock push. Sorted by outlet name, item name, then ids.
- Status: Proposal (O1.STK, team item 24).

### listStockMovements

- Method and path: `GET /outlets/{outletId}/stock-movements`
- Caller: web back office
- Permission: `stock.view`
- Request: path `outletId`. Query `itemId`, `type` (a StockMovementType), `reason` (a StockReason), `businessDateFrom`, `businessDateTo` (`YYYY-MM-DD`, both inclusive), `cursor`, `limit` (default 50, max 200), `sort` (`-occurredAt` default, `occurredAt`).
- Response: 200, `result` is an array of `StockMovement`. Cursor paging with no total (the ledger grows without bound).
- Errors: `invalid_query`, `invalid_cursor`.
- Rules: this is also the waste log: `type=waste`, optionally with `reason`. Ties in `occurredAt` break on `id` so the cursor cannot skip a row.
- Status: Proposal (O1.STK).

### createStockReceipt

- Method and path: `POST /outlets/{outletId}/stock-receipts`
- Caller: web back office, a till for its staff member
- Permission: `stock.manage`
- Request: path `outletId`. Body `StockReceiptCreate`.
- Response: 201, `result` is an array of `StockMovement`, one per line, type `goods_in`. 200 with the stored movements on a repeat of the same `id`.
- Errors: `invalid_body`, `id_conflict`, 404 `E-220001` an item is unknown, 409 `E-220002` an item is not stocked, 400 `E-220003` bad quantity, 400 `E-220004` bad unit cost, 400 `E-220006` lines empty, duplicated or over 200.
- Rules: one transaction for all lines. Per line with a price, with the level row locked: if on-hand is above zero, new average = (onHand x unit cost + quantity x unitCostAmount) / (onHand + quantity), rounded half up to 4 decimals, where the unit cost is the old average or, while that is 0, the typed cost. If on-hand is zero or below, or the unit cost is unknown, new average = unitCostAmount. Proposal (C59). A line with no price leaves the average ("Cost of a unit"). Each movement stores `documentId` = the receipt `id`, and the `reference` and `note` of the receipt. All errors are field errors with a path such as `lines.0.quantity`. A repeat answers the stored movements in the order of this request's lines, and a repeat with the lines in another order or the numbers written another way (`1.50` for `1.5`) is still a repeat.
- Status: Proposal (O1.STK, C59).

### createStockAdjustment

- Method and path: `POST /outlets/{outletId}/stock-adjustments`
- Caller: web back office, a till for its staff member
- Permission: `stock.manage`
- Request: path `outletId`. Body `StockAdjustmentCreate`.
- Response: 201, `result` is one `StockMovement` of type `adjustment`. 200 on a repeat.
- Errors: `invalid_body`, `id_conflict`, 404 `E-220001`, 409 `E-220002`, 400 `E-220003` zero delta, 400 `E-220005` reason not allowed for an adjustment or `other` without a note.
- Rules: the movement uses the unit cost ("Cost of a unit") and does not change the average. When it is unknown the movement gets cost `"0"` (C59).
- Status: Proposal (O1.STK).

### createWasteEntry

- Method and path: `POST /outlets/{outletId}/waste-entries`
- Caller: web back office, a till for its staff member
- Permission: `stock.manage`
- Request: path `outletId`. Body `WasteEntryCreate`.
- Response: 201, `result` is one `StockMovement` of type `waste`, negative delta. 200 on a repeat.
- Errors: `invalid_body`, `id_conflict`, 404 `E-220001`, 409 `E-220002`, 400 `E-220003`, 400 `E-220005`.
- Rules: the cost is the unit cost at apply time, `"0"` when it is unknown, so `totalCostAmount` is the value lost. Waste may take on-hand below zero. It is written and flagged, not refused.
- Status: Proposal (O1.STK, O6).

### createStockCount

- Method and path: `POST /outlets/{outletId}/stock-counts`
- Caller: web back office, a till for its staff member
- Permission: `stock.manage`
- Request: path `outletId`. Body `StockCountCreate`.
- Response: 201, `result` is the `StockCount` with its lines. 200 on a repeat.
- Errors: `invalid_body`, also on `occurredAt` when it is too old or ahead, `id_conflict`, 404 `E-220001`, 409 `E-220002`, 400 `E-220003`, 400 `E-220006`.
- Rules: in one transaction, per line: read on-hand as `expectedQuantity`, which is 0 for a stocked item with no stock level in the outlet yet, so the first stock of an item can come in by a count, compute `difference` = counted minus expected, and write one `count` movement of that delta at the unit cost, `"0"` when it is unknown. The average does not change. A zero difference writes no movement. After the transaction on-hand equals the counted quantity. A count from a till compares with the on-hand of its own time instead, and leaves what moved since ("Records that waited"). The recorded difference is fixed: sales and refunds that sync late change the stock afterwards and do not alter it. A count is a single step with no saved draft (C71). `pendingDeviceCount` is the number of devices of the outlet that may still hold unsynced ops at that time, so the back office can warn that a sale or a refund made before the count and synced after it counts after it.
- Status: Proposal (O1.STK, C71).

### listStockCounts

- Method and path: `GET /outlets/{outletId}/stock-counts`
- Caller: web back office
- Permission: `stock.view`
- Request: path `outletId`. Query `businessDateFrom`, `businessDateTo`, `cursor`, `limit` (default 50, max 200). Sorted newest first.
- Response: 200, `result` is an array of `StockCount` with empty `lines`. Cursor paging, no total.
- Errors: `invalid_query`, `invalid_cursor`.
- Status: Proposal (O1.STK).

### getStockCount

- Method and path: `GET /outlets/{outletId}/stock-counts/{stockCountId}`
- Caller: web back office
- Permission: `stock.view`
- Request: path `outletId`, `stockCountId` (uuid).
- Response: 200, `result` is one `StockCount` with all its lines.
- Errors: 404 `E-220001` no such count in this outlet.
- Status: Proposal (O1.STK).

## Error codes (block 22)

| Code | Status | When |
|---|---|---|
| `E-220001` | 404 | The item, ingredient or count does not exist in this tenant and outlet. |
| `E-220002` | 409 | The item is not stocked: its `isStocked` is false. A recipe does not change the test. |
| `E-220003` | 400 | A quantity or threshold is zero where non-zero is needed, negative where not allowed, or the change would take the quantity on hand outside the range the API keeps. A value that is not written in the pattern, such as one with too many decimals, is `E-100005`. |
| `E-220004` | 400 | A unit cost is negative. A cost that is not written in the pattern is `E-100005`. |
| `E-220005` | 400 | The reason does not fit the operation, is `refund`, or `other` has no note. |
| `E-220006` | 400 | Lines are empty, over the limit, or name an item twice. |

## Events for the owner app

One push event, `low_stock`, goes with team item 24 (a push carries only the event type, the app loads the data after a tap). A movement raises it when it takes `onHand` from above the threshold to at or below it, and the level has a threshold. It is raised once per crossing and re-armed when on-hand rises above the threshold. The sender and the job are in the push area. Going negative with no threshold raises nothing. Proposal (C78). Settled by the session on 21 December 2026 (LUM-67): the crossing is detected where the levels are written, for a sale, receipt, adjustment, waste entry and count alike, only for an active, stocked item of an outlet that is not archived. Setting a threshold raises nothing, and a sale that is refused or quarantined raises nothing because the alert is written inside its savepoint. Who gets it is in `reports-owner-app.md`, `registerPushToken`.

## Open questions

Every question and its proposed answer is in [questions.md](questions.md). This file's ids map to its rows.

| Local id | Row in questions.md |
|---|---|
| O1 | O1.STK |
| O6 | O6 |
| O7 | O7 |
| Q4b | Q4b |
| Item 18 | 18 |
| Item 20 | 20 |
| N1 | C13 |
| N2 | C52 |
| N3 | C55 |
| N4 | C59 |
| N5 | C70 |
| N6 | C71 |
| N7 | C40 |
| Billing area, writes by a read-only tenant | C1 |
| N9 | C78 |
| N10 | C34 |
| N11 | C3 |
| N12 | C61 |
| N13 | C87 |
| N14 | C62 |
| Refund waste quantity | C116 |
| Recipe removed from an item | C119 |
