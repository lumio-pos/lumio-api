# Catalogue contract draft

Release 1, built. Paths, the envelope, shared failures, paging, money and name rules, record creation, permissions, outlet scope, the read-only tenant and caching are in [conventions.md](conventions.md). Error codes use block `21`.

## Scope

- Catalogue edits are online-only (owner decision of 10 December 2026). They are made in the web back office, and on a till that is online, for the staff member who is signed in on it. The desktop cashier does so by role. Decided by the owner on 24 December 2026 (LUM-288). A till sells with the catalogue of its sync pull. `importItems` and the photos stay in the back office. Settled by the session on 25 December 2026 (LUM-296).
- Retail items have one unit, one barcode and one price. No variants, multiple units, price levels or customer debt. Basis: owner decision 11 December 2026 (Q22).
- Weighed items (a decimal sale quantity, scale barcodes) are not in release 1. Proposal (C19).
- PBJT is set per item with the flag `isTaxed`, on by default and off for a service (`ItemSaleKind`). Basis: owner decision of 18 December 2026 (C107).
- Counter-service F&B items sell with modifier groups (minimum and maximum choices) and a per-line note. Basis: modifiers and order notes are in release 1 (owner decision 11 December 2026). The group and option shapes are a proposal (O1.CAT). The note is free text on the sale line, so it belongs to the sync and sales areas. Proposal (C33, C54): no preset quick notes, and the note holds up to 200 characters.
- Recipes are versioned from the first release and mixed per order only. A new version is created on each edit and old versions are never changed. Stocked prep items and production batches are phase 2 and left out. Basis: owner decisions 10 December 2026 (Q20) and 11 December 2026.
- An ingredient is an `Item` with the flag `isIngredient`. Proposal (C52).
- A drink size is a modifier group with one choice. A tenant may still make one item per size. Proposal (O4).
- Item categories group items on the cashier grid and in the back office. Proposal (O1.CAT): no decision mentions them, but the grid and reports need them.
- Catalogue rows are archived with `isActive` and never deleted. Proposal (C53).
- Product photos are stored in an Azure Blob container, and the API makes fixed small thumbnails at upload in a background job. A changed photo gets a new URL. Basis: working default of team item 25. Built in LUM-55, with the limits and choices under "Item photos" below.
- There is no business-type setting. Every tenant can use modifier groups and recipes, and a shop that needs none creates none. Assessment.

## Resources

All ids are `string`, `format: uuid`. All timestamps are `string`, `format: date-time`, with offset. Money fields follow conventions.md, "Money, quantities, dates and names": `price` and `priceDelta` are whole rupiah, `format: int64`. A quantity that needs fractions is a decimal string with up to 3 decimals.

### Category

| Field | Type and format | Required or nullable | Constraints | Meaning |
|---|---|---|---|---|
| `id` | `uuid` | required | | Category id. |
| `name` | `string` | required | 1 to 60 chars, no space at either end, no control character, unique per tenant, case-insensitive | Name shown on the grid. An archived category keeps its name. |
| `sortOrder` | `integer`, `int32` | required | min 0 | Position on the cashier grid, lowest first. Ties sort by name. |
| `isActive` | `boolean` | required | | `false` means archived: hidden from the grid, kept for history. |
| `createdAt` | `date-time` | required | | |
| `updatedAt` | `date-time` | required | | |

### CategoryInput

| Field | Type and format | Required or nullable | Constraints | Meaning |
|---|---|---|---|---|
| `name` | `string` | required | 1 to 60 chars | Name shown on the grid. |
| `sortOrder` | `integer`, `int32` | required | min 0 | Position on the grid. |
| `isActive` | `boolean` | required | | `false` archives the category. Refused while it holds an active item. |

### Item

| Field | Type and format | Required or nullable | Constraints | Meaning |
|---|---|---|---|---|
| `id` | `uuid` | required | | Item id. |
| `name` | `string` | required | 1 to 120 chars | Name on the grid and the receipt. Not unique. |
| `categoryId` | `uuid` | nullable | | Category of the item. `null` means uncategorised. |
| `barcode` | `string` | nullable | 1 to 64 printable ASCII characters (`!` to `~`, so no space), unique among active items of the tenant, compared exactly (case counts) | The one barcode of the item, scanned at the till. `null` means none. The API does not check an EAN checksum. The character set is stricter than "no whitespace" so that a full-width or invisible character cannot make two barcodes that look the same. Settled by the session on 20 December 2026 (LUM-53). |
| `price` | `integer`, `int64` | nullable | 0 to 10000000000000. `null` only when `isIngredient` is `true` | List price in whole rupiah, as the tenant types it. Whether it includes PBJT is the tenant switch `isTaxInclusive` of the bill settings (owner decision of 18 December 2026, selling settings). The API stores the number and never converts it, also when the tenant flips the switch. Proposal (C98). |
| `costAmount` | `string`, decimal | nullable | pattern `^[0-9]{1,9}(\.[0-9]{1,4})?$` | The typed cost of one unit, rupiah. It counts until goods are received in the outlet, then the moving average counts ([stock.md](stock.md), "Cost of a unit"). For a service it is what the supplier charges for one. `0` is known to cost nothing. `null` means unknown, which keeps the fee of a service out of the profit, or that the caller lacks `costs.view` (C3). |
| `unit` | `string` | required | 1 to 16 chars | The one unit the item is sold in, such as `pcs`. For an ingredient it is the base unit of its quantities. Free text in release 1. |
| `isStocked` | `boolean` | required | | `true` when the item keeps its own stock level. A sale of a stocked item that has no recipe deducts the item itself. An item with a recipe, meaning a current recipe version with lines, deducts its ingredients whatever this flag says (stock area). The flag is also kept for the prep items of phase 2. |
| `isIngredient` | `boolean` | required | default `false` | `true` when the item is an ingredient that recipes and modifier options point to. It is hidden from the cashier grid, and only the desktop cashier pulls it, as `ingredient` (LUM-298). Proposal (C52). |
| `isTaxed` | `boolean` | required | default `true` | `true` when PBJT applies to the item, `false` for goods that PBJT does not cover. Decided: owner, 18 December 2026. The bill applies PBJT only to taxed lines (selling settings). The sale line keeps its own answer, so a later change of the flag does not change a sale that exists (sync area). |
| `isActive` | `boolean` | required | | `false` means archived: not sold, kept for history and reports. |
| `saleKind` | `string`, enum `ItemSaleKind` | required | default `goods` | How a till sells the item. |
| `modifierGroupIds` | `array` of `uuid` | required | unique values, at most 20 | Modifier groups offered on this item, in display order. An archived group stays on the list. |
| `unavailableOutletIds` | `array` of `uuid` | required | unique values | Outlets where this item is not sold. Empty means it is sold in every outlet. |
| `currentRecipeVersionId` | `uuid` | nullable | read-only | The recipe version new sales use. `null`, or a version with no lines, means the item has no recipe (C119). Set by `createRecipeVersion`, not in `ItemInput`. |
| `photo` | `ItemPhoto` | nullable | read-only | The photo, or `null` when the item has none. Set by `uploadItemPhoto`. |
| `createdAt` | `date-time` | required | | |
| `updatedAt` | `date-time` | required | | |

### ItemInput

| Field | Type and format | Required or nullable | Constraints | Meaning |
|---|---|---|---|---|
| `name` | `string` | required | 1 to 120 chars | |
| `categoryId` | `uuid` | nullable | must exist | |
| `barcode` | `string` | nullable | 1 to 64 printable ASCII characters, as `Item.barcode` | |
| `price` | `integer`, `int64` | nullable | 0 to 10000000000000. `null` only when `isIngredient` is `true` | |
| `costAmount` | `string`, decimal | required on update and may be `null`, optional on create | 0 or more, as `Item.costAmount` | It needs `costs.view`. |
| `unit` | `string` | required | 1 to 16 chars | |
| `isStocked` | `boolean` | required | | |
| `isIngredient` | `boolean` | required on update, optional on create | default `false` | See `Item.isIngredient`. |
| `isTaxed` | `boolean` | required on update, optional on create | default `true` | See `Item.isTaxed`. |
| `isActive` | `boolean` | required | | |
| `saleKind` | `string`, enum `ItemSaleKind` | required on update, optional on create | default `goods` | See `ItemSaleKind`. |
| `modifierGroupIds` | `array` of `uuid` | required on update, optional on create | unique, at most 20, each must exist | Modifier groups offered on this item, in display order. Left out of a create it means no group. An archived group is accepted, so a body that a client read back can be sent again. |
| `unavailableOutletIds` | `array` of `uuid` | required | unique, each must exist | |

A body that replaces an item (`PUT`) must carry every field, and a nullable field that is left out counts as `null`, so `price`, `categoryId` and `barcode` are cleared by leaving them out as well as by sending `null`. A create may leave out `isIngredient`, `isTaxed` and `saleKind`, and the defaults apply. `isTaxed` is then false for a service. A wrong JSON type, such as a string for `price`, is `E-100005` on `_root`. A `price` with no value for an item that is not an ingredient is `E-100005` on `price`. Settled by the session on 20 December 2026 (LUM-53).

`Item` has `photo` and `ItemInput` does not, because the photo is written by its own operation. `unavailableOutletIds` is sorted by id. `modifierGroupIds` keeps the order of the body. `Item.updatedAt` moves when a column of the item changes and does not move when only `unavailableOutletIds` or `modifierGroupIds` changes, and a new recipe version moves it, because the item then names another version. A photo change does not move it: the photo has its own `updatedAt`. Settled by the session on 20 December 2026 (LUM-53, LUM-54 and LUM-55).

A replace without `modifierGroupIds`, `saleKind` or `costAmount` is refused as `E-100005` on `_root`, so a client that does not know the field cannot remove the groups, turn a service into goods or clear the cost. A group id that does not exist is `E-210007` on `modifierGroupIds.<n>`, a malformed id is `E-100005` on `modifierGroupIds.<n>`, and a repeated id or more than 20 is `E-100005` on `modifierGroupIds`. Settled by the session on 20 December 2026 (LUM-54).

A `price` below 0 or over 10000000000000, the most a sale takes, is `E-100005` on `price`, and so is it on `rows.<n>.price` of an import. A stored price over it stays until the next save of the item. Settled by the session on 25 December 2026 (LUM-117).

A `costAmount` that is malformed or below 0 is `E-100005` on `costAmount`. A value from a caller without `costs.view` is 403 `E-110011`, checked right after the body is read. `null` from a caller with `costs.view` makes the cost unknown. `null` from a caller without it keeps the stored cost, because that caller reads `null` and cannot know it. A new cost changes no sale that is stored. The typed cost is decided by the owner on 23 December 2026 (LUM-129). These rules are settled by the session on 23 December 2026 (LUM-135).

### ItemSaleKind

How a till sells an item. The server keeps the value for the till and works out no amount from it.

- `goods`: at its `price`.
- `open_price`: the till asks for the price at the sale and suggests `price`, where 0 is no suggestion.
- `pass_through`: a service that hands money on, such as a top-up, a transfer or a cash deposit into a bank account. The till asks for the amount, and `price` is the fee it proposes.
- `cash_withdrawal`: a service that pays cash out of the drawer for money the customer sent. The till asks for the amount, and `price` is the fee it proposes.

Goods always sell at `price`, and a lower price is a discount. A till sells an `open_price` item only for a staff member whose role has `sales.manual-price`, checks it offline and refuses the item otherwise. Any staff member with `sales.sell` types the amount of a service, and may type its fee, for which `price` is the first proposal (owner decision of 24 December 2026, LUM-288). A service has `isTaxed`, `isStocked` and `isIngredient` false (`E-100005` on the field). A recipe of a service still takes its ingredients out of stock. Remove it with an empty recipe version. An outlet whose till does not know `saleKind` turns such items off with `unavailableOutletIds`. Decided by the owner on 23 December 2026 (LUM-129). The refusal to sell is settled by the session on 23 December 2026 (LUM-133).

### ItemImport

Request body of `importItems`.

| Field | Type and format | Required or nullable | Constraints | Meaning |
|---|---|---|---|---|
| `isDryRun` | `boolean` | required | | `true` answers what would happen and writes nothing. |
| `rows` | `array` of `ItemImportRow` | required | 1 to 500 | The rows of the file. |

### ItemImportRow

Every field but `name` is optional. Absent or `null` means that the file does not say: an item that exists keeps its value, and a new item gets the default.

| Field | Type and format | Constraints | Default of a new item |
|---|---|---|---|
| `name` | `string`, required | 1 to 120 chars, as `Item.name` | |
| `barcode` | `string` | 1 to 64 printable ASCII characters, as `Item.barcode` | none |
| `categoryName` | `string` | 1 to 60 chars, as `Category.name` | uncategorised |
| `price` | `integer`, `int64` | 0 to 10000000000000 | none: a new item needs it |
| `costAmount` | `string`, decimal | 0 or more, as `Item.costAmount` | unknown |
| `unit` | `string` | 1 to 16 chars | `pcs` |
| `saleKind` | `string`, enum `ItemSaleKind` | | `goods` |
| `isTaxed` | `boolean` | | `true`, and `false` for a service |
| `isStocked` | `boolean` | | `false` |

A `costAmount` of 0 is read as `null`, because another app can write 0 where nobody entered a cost, and a cost of 0 would count the whole price as profit. A cost that really is 0, as for a service, is typed in the item.

A row that turns a service into goods and does not say `isTaxed` gets the default of a new item, `true`. Settled by the session on 23 December 2026 (LUM-155).

A new item is active, is no ingredient, has no modifier group and is sold in every outlet.

### ItemImportOutcome

- `newCategories`: `array` of `string`, the categories the import makes, in the order of the rows, each as the first row that needs it writes it.
- `rows`: `array` of `ItemImportRowOutcome`, in the order of the request.

| Field of `ItemImportRowOutcome` | Type and format | Required or nullable | Meaning |
|---|---|---|---|
| `status` | `string`, enum `ItemImportStatus` | required | `created`, `updated`, `unchanged` or `skipped`. In a dry run it is what would happen. |
| `itemId` | `uuid` | nullable | `null` for a skipped row, and for `created` in a dry run. |
| `previousPrice` | `integer`, `int64` | nullable | The price before the import. `null` for a new item, a skipped row and an ingredient without a price. |
| `isBelowCost` | `boolean` | nullable | `true` when the price after the import is below the typed cost. It is only a warning. `false` for an `open_price` item with a price of 0, which has no suggested price. `null` for a skipped row and without `costs.view`. |
| `error` | `ErrorDetail` | nullable | Why the row was skipped. |

The client adds up the counts.

### ItemPhoto

| Field | Type and format | Required or nullable | Constraints | Meaning |
|---|---|---|---|---|
| `status` | `string`, enum `PhotoStatus` | required | | State of the thumbnail job. |
| `originalUrl` | `string`, `uri` | required | | Where the uploaded file is served. A public blob URL with a new name per version. Proposal (C63). Clients treat the URL as opaque. |
| `thumbnails` | `array` of `PhotoThumbnail` | required | empty until `status` is `ready` | Fixed small sizes, smallest first. The cashier apps prefetch these. |
| `updatedAt` | `date-time` | required | | When the photo was last replaced. The end of the thumbnail job does not move it. |

Enum `PhotoStatus`: `processing` (upload stored, thumbnails not made yet), `ready` (all thumbnails made), `failed` (thumbnails could not be made, upload again).

### PhotoThumbnail

| Field | Type and format | Required or nullable | Constraints | Meaning |
|---|---|---|---|---|
| `width` | `integer`, `int32` | required | min 1 | Width in pixels. The sizes are 160 and 320 (working default, team item 25), and never more than the photo is wide: a thumbnail is not enlarged. |
| `height` | `integer`, `int32` | required | min 1 | Height in pixels. |
| `url` | `string`, `uri` | required | | Where the thumbnail is served. Changes when the photo changes: a new upload has new URLs, and a URL never changes what it serves. |

### ModifierGroup

| Field | Type and format | Required or nullable | Constraints | Meaning |
|---|---|---|---|---|
| `id` | `uuid` | required | | |
| `name` | `string` | required | 1 to 80 chars | Name shown to the cashier, such as `Sugar level` or `Size`. |
| `minChoices` | `integer`, `int32` | required | min 0 | Fewest options the cashier must pick. 0 means the group is optional. |
| `maxChoices` | `integer`, `int32` | required | min 1, at least `minChoices` | Most options the cashier may pick. 1 means pick one. |
| `isActive` | `boolean` | required | | `false` archives the group. It disappears from the grid and stays on past sales. |
| `options` | `array` of `ModifierOption` | required | in display order | The options of the group, archived ones included. A read after many replaces can hold more than the 50 that a write takes, so a client leaves the archived ones out of a replace (see `updateModifierGroup`). |
| `createdAt` | `date-time` | required | | |
| `updatedAt` | `date-time` | required | | |

### ModifierOption

| Field | Type and format | Required or nullable | Constraints | Meaning |
|---|---|---|---|---|
| `id` | `uuid` | required | | |
| `name` | `string` | required | 1 to 80 chars | Name of the option, such as `Extra shot` or `Large`. |
| `priceDelta` | `integer`, `int64` | required | -10000000000000 to 10000000000000, may be negative | Whole rupiah added to the line price for each unit sold. 0 means free. A negative value lowers the price, as sync and sales allow. |
| `isActive` | `boolean` | required | | `false` archives the option. |
| `ingredientDeltas` | `array` of `IngredientQuantity` | required | | Change to the recipe when the option is picked, in ascending order of `ingredientId`. A negative quantity removes an ingredient, such as `No sugar`. Empty means no stock effect. Proposal (O1.CAT, C62). |

### ModifierGroupInput

| Field | Type and format | Required or nullable | Constraints | Meaning |
|---|---|---|---|---|
| `name` | `string` | required | 1 to 80 chars | |
| `minChoices` | `integer`, `int32` | required | min 0 | |
| `maxChoices` | `integer`, `int32` | required | min 1, at least `minChoices` | |
| `isActive` | `boolean` | required | | |
| `options` | `array` of `ModifierOptionInput` | required | at most 50. At least `max(minChoices, 1)` active options when the group is active | The full list of options. Archived options may be left out and stay archived. See the rules of `updateModifierGroup`. |

### ModifierOptionInput

| Field | Type and format | Required or nullable | Constraints | Meaning |
|---|---|---|---|---|
| `id` | `uuid` | nullable | once in a body, and not the id of an option of another group | Id of the option, made by the client. One that the group has keeps and changes that option, and a new one creates an option with this id. `null` or left out creates an option with an id that the server makes. |
| `name` | `string` | required | 1 to 80 chars | |
| `priceDelta` | `integer`, `int64` | required | -10000000000000 to 10000000000000, may be negative. Outside it: `E-100005` on `options.<n>.priceDelta`. Settled by the session on 25 December 2026 (LUM-117). | |
| `isActive` | `boolean` | required | | |
| `ingredientDeltas` | `array` of `IngredientQuantity` | required | no repeated `ingredientId` | |

The id of an option, settled by the session on 25 December 2026 (LUM-296):

- An id of an option of another group answers 409 `E-100009` on `options.<i>.id`, and one that the body repeats `E-100005` on the second one. Nothing is stored.
- A repeat of `createModifierGroup` is compared with the ids of the options too, and answers the group as it is now.
- A repeat of `updateModifierGroup` makes an option without an id again and archives the one before it.

### IngredientQuantity

| Field | Type and format | Required or nullable | Constraints | Meaning |
|---|---|---|---|---|
| `ingredientId` | `uuid` | required | must be the id of an `Item` of the tenant with `isIngredient` true | The ingredient. Proposal (C52): an ingredient is an `Item`, so stock keeps one `itemId` for goods and ingredients. |
| `quantity` | `string`, decimal | required | pattern `^-?\d{1,9}(\.\d{1,3})?$`. In a recipe it must be above 0 | Amount in the `unit` of the ingredient item. A decimal string, never a float. It has at most 9 whole digits and 3 decimals and is kept as whole thousandths, so the API writes it back without a trailing zero (`1.5`, `-0.25`, `0`). Settled by the session on 20 December 2026 (LUM-54). |

### RecipeVersion

| Field | Type and format | Required or nullable | Constraints | Meaning |
|---|---|---|---|---|
| `id` | `uuid` | required | | Version id. A sale line stores it. |
| `itemId` | `uuid` | required | | The item this recipe belongs to. |
| `versionNumber` | `integer`, `int32` | required | min 1 | 1 for the first recipe of the item, then +1 per version. |
| `validFrom` | `date-time` | required | | Server time when the version was created. |
| `lines` | `array` of `IngredientQuantity` | required | each quantity above 0, no repeated `ingredientId` | Ingredients mixed per unit of the item. Empty means the item has no recipe (C119). |

### RecipeVersionInput

| Field | Type and format | Required or nullable | Constraints | Meaning |
|---|---|---|---|---|
| `lines` | `array` of `IngredientQuantity` | required | each quantity above 0, no repeated `ingredientId` | The ingredients of the new version. |

### Create bodies

A create body is the Input schema plus a required `id` (`uuid`), made by the client, as conventions.md, "Creating a record", describes: `CategoryCreate`, `ItemCreate`, `ModifierGroupCreate` and `RecipeVersionCreate`. Update bodies carry no `id` of their own.

### A change that waits on a till

A till that holds a change of a product until it is online decides field by field, as conventions.md, "Replacing a record", describes. What is special for the catalogue, settled by the session on 25 December 2026 (LUM-296):

- It reads an item with `getItem`, a group with `getModifierGroup` and the categories with `listCategories`.
- `updatedAt` does not move for `unavailableOutletIds`, `modifierGroupIds` and the options of a group.
- The options of a group are compared one by one, by their id. A new option of the till is added to the list that it just read, with the id that the till made.
- A recipe has no fields of its own to compare: `currentRecipeVersionId` of the item says whether it is still the recipe that the till found. When it is another one, `updatedAt` of the item decides, and the till sends its recipe whole with `createRecipeVersion` or not at all.

### What the sync pull carries for the catalogue

Sync owns the pull. The catalogue gives it these records, as one row each. Order comes from the per-tenant change counter of `docs/research/sync.md` (never `updatedAt` alone). Each pull change carries the counter value (`version`) that stamped it, and every catalogue write below stamps its rows with it in the same transaction:

- Category: `id`, `name`, `sortOrder`, `isActive`, `createdAt`, `updatedAt` (the full `Category`).
- Item with `isIngredient` false: `id`, `name`, `categoryId`, `barcode`, `price`, `unit`, `isStocked`, `isTaxed`, `saleKind`, `isActive`, `modifierGroupIds`, `currentRecipeVersionId`, `thumbnails` (the array of the photo, not `originalUrl`). Only items not listed in `unavailableOutletIds` for the device's outlet. Built so far, as the `DeviceItem` of `pullChanges`: `id`, `name`, `categoryId`, `barcode`, `price`, `unit`, `isStocked`, `isTaxed`, `saleKind`, `isActive`, `modifierGroupIds` (in display order, an archived group included) `currentRecipeVersionId` and `thumbnails`. `thumbnails` is a flat array that is always present: empty when the item has no photo, when its thumbnails are not made yet, when the photo failed, and when the API has no photo storage. Settled by the session on 20 December 2026 (LUM-53, LUM-54 and LUM-55).
- ModifierGroup (`DeviceModifierGroup`): `id`, `name`, `minChoices`, `maxChoices`, `isActive`. Sync has a separate `modifier` entity, so each ModifierOption is its own record (`DeviceModifier`): `id`, `modifierGroupId`, `name`, `priceDelta`, `isActive`, `position` (an integer from 0 that gives the display order, new in the pull) and `ingredientDeltas` in ascending order of `ingredientId`. `isActive` is always true in a body, because an archived record is a delete. A till finds the groups of an item in its copy of the `modifier_group` records and skips an id it does not hold, because a group may arrive after the item. Settled by the session on 20 December 2026 (LUM-54).

`cashier-desktop` also gets `costAmount` and `recipeLines` of an item, and one `DeviceIngredient` for each ingredient that is on: `id`, `name`, `unit`, `isStocked` and `costAmount` (`sync.md`, "pullChanges"). It shows them without a connection. Settled by the session on 24 December 2026 (LUM-298).

A device does not need recipe lines to sell. The sale line carries the version as `recipeVersionId` and the server works out stock from it. The sale line also copies the `ingredientDeltas` of each option picked, so a late sync never uses changed deltas. Proposal (C62).

How a change reaches the device:

- Archived categories, items, modifier groups and modifier options (`isActive` false) travel as a `delete`, as sync's `SyncChangeAction.delete` covers archived rows. They are never deleted from the database (C53). An archived row that is made active again travels as an `upsert`.
- An item that becomes unavailable at an outlet arrives as a `delete` change for the devices of that outlet, because losing access is a delete in sync. When it is made available again it arrives as an `upsert`. A new item that is unavailable at an outlet is simply not sent to it.
- The log holds one row for each item and each category, for every outlet (the nil scope), never one for each outlet. The pull decides for each device what the row means: an `upsert` when the item is active, is not an ingredient and is not unavailable in the outlet of the device, and a `delete` otherwise. A write stamps the record once, and last, when the record was or is on sale (active and not an ingredient) and something about it changed, its typed cost and `unavailableOutletIds` included. An item that is made as archived is not stamped, and an item that stops being on sale is stamped once, which each device reads as a delete. A record that was or is an ingredient that is on is stamped as `ingredient` in the same way, for the desktop cashier, so an item that becomes an ingredient is stamped as both (LUM-298). A category is stamped when it was or is active. A write that changes nothing stamps nothing. The cursor prefix does not change for the new entities. Settled by the session on 20 December 2026 (LUM-53).
- A photo changes what a till holds only when its thumbnails exist, so an upload stamps nothing, and the thumbnail job stamps the item (nil scope, when it is on sale) when it ends, `ready` or `failed`. Until then a till keeps the thumbnails of the photo that was replaced, whose files stay in the storage for two hours after the replacement. A delete of a photo that existed stamps the item once, when it is on sale. The cursor prefix is `v5`, because the body of an item gained `thumbnails` and a device must download again to get it. Settled by the session on 20 December 2026 (LUM-55).
- Modifier groups and options are stamped in the nil scope too, in one statement after the writes, the group first and then the options in display order. A group is stamped when it was or is active and one of its own columns changed, an `upsert` when it is active after the write and a `delete` when it is not. An option is visible to a till when it and its group are active. It is stamped when it was or is visible and it changed or its visibility changed, an `upsert` when it is visible after the write and a `delete` when it is not. So archiving a group sends a delete for the group and for each option that was on, a change of one option stamps that option only, a moved option stamps the options whose position changed, and a write that changes nothing stamps nothing. A new recipe version stamps its item, an `upsert` when the item is on sale, because the body of the item names the version. An item whose list of groups changed is stamped by the rule of the item above. Archiving a group stamps no item, because the item still lists the group. The cursor prefix moved to `v4` because the item body gained two fields and the pull gained two entities. Settled by the session on 20 December 2026 (LUM-54).
- A device whose cursor is older than the tombstone horizon gets a reset and a full download, as sync describes.

### Item photos

How the photo of an item is stored and made, as built in LUM-55. Each point is settled by the session on 20 December 2026 (LUM-55), so the owner can overturn it.

- Blobs: `{tenantId}/{uploadId}/original`, `.../160.jpg` and `.../320.jpg` in one public container. The upload id is made by the database for each upload and never reused, so a name never changes what it serves, and the files are served with a one-year immutable cache header. The API signs only its own requests, with a container SAS. A public URL has no query.
- Write order: the first transaction records the upload in a cleanup table, due in two hours. The file is sent to the storage outside any transaction. The second transaction removes the cleanup row, replaces the photo row and queues the replaced upload for deletion. A crash in between leaves a cleanup row that the cleanup job turns into three deletes. A storage that refuses the file answers `503` `E-210019` and stores nothing.
- The bytes decide the type. The API reads the file, takes the format from its bytes and stores that as the content type, so a PNG declared as JPEG is stored as `image/png`. The declared type only has to be one of the three.
- Limits: 5 MiB a file, 8000 pixels on a side, 16,777,216 pixels in all, and a decoder allocation cap of 128 MiB. The size is read from the header before any pixel is decoded, so a small file that claims a huge image is refused as `E-210018` without being decoded.
- Thumbnails: JPEG at quality 80, 160 and 320 pixels wide (never wider than the photo), the height in proportion and rounded. The orientation of the file is applied, so a phone photo is upright, and transparency is flattened on white. The sizes in the API are computed from the stored size of the oriented photo.
- Job: the thumbnail job runs every minute, claims one photo at a time, and stops after 10 photos or 45 seconds. A storage that cannot be reached leaves the photo `processing` and the claim sets the wait before the next try: 1, 2, 4, 8, 16 and 32 minutes, and the photo ends `failed` after that. A file that cannot be decoded ends `failed` at once. Both end with a stamp of the item, so a till learns that no thumbnail is coming.
- Cleanup: a second job runs every minute and deletes the files of the uploads whose time is due and that no photo row holds. Replaced and deleted photos keep their files for two hours, so a till that still shows the old thumbnails can fetch them. A reserved upload that was never published is cleaned after the same two hours. A run stops after 45 seconds. A file the storage refuses to delete with a status (a lease, a legal hold) is logged and skipped, so it does not block the files after it, and a timeout or a lost connection ends the run. The wait for a decode ends after 30 seconds, and the photo is then tried again like after a storage failure.
- Setup: `LUMIO_PHOTO_CONTAINER_URL` and `LUMIO_PHOTO_CONTAINER_SAS` are set together. Production refuses to start without both and needs `https`. Development may leave both unset, which turns photos off: `Item.photo` is `null`, `DeviceItem.thumbnails` is empty, `uploadItemPhoto` answers `503` `E-210019` and `deleteItemPhoto` still works. The SAS must be a container SAS with read, create, write and delete, and an account SAS is refused at start.

## Operations

Every operation below:

- Tag `catalogue`. Caller: the web back office, and a till for its staff member where the table of conventions.md, "Credentials and permissions", says so. The owner app calls none.
- Auth: back-office session, or the device credential with the `x-lumio-staff` header, see conventions.md, "Credentials and permissions". Reads need `catalogue.view`, writes `catalogue.manage`, recipe writes `recipes.manage`. The Owner and Manager templates hold them and the Cashier template does not (`roles.md`). A till gets the answers that a user of the back office gets with the same role: archived records, the outlets where an item is not sold, and `costAmount` with `costs.view`. Settled by the session on 25 December 2026 (LUM-296).
- A write needs a person who works in all outlets, else 403 `E-180002`, because the catalogue applies in every outlet (conventions.md, "Outlet scope").
- Every write is refused with `tenant_read_only` in a read-only tenant (conventions.md, "Read-only tenant"). Reads still work.
- Shared failures by name (conventions.md, "Shared failures"): a field shape error is `invalid_body` or `invalid_query`, a create repeated with another body is `id_conflict`.
- Every write runs in one tenant transaction, writes an audit entry with before and after values in the same transaction, and stamps the changed rows with the next change counter value for the sync pull in that same transaction (the gap-free counter of `docs/research/sync.md`, assessment).
- A price change reaches a device at its next sync. A sale made on a device before that keeps the price on the device, and the server accepts the device's price as the sale fact.
- Lists use offset paging (conventions.md, "Paging and sorting"). A create answers `201`, and `200` on a repeat of the same `id` and body.

### listCategories

- Method and path: `GET /categories`
- Permission: `catalogue.view`
- Request: query `page`, `pageSize`, `sort` (`sortOrder` default, `name`, `-sortOrder`, `-name`), `isActive` (boolean, omit for both).
- Response: `200`, `result` is an array of `Category`.
- Rules: archived categories are listed unless `isActive=true`. The order is `sortOrder`, then `name`, then `id`, and a `sort` of `name` orders by name, then `id`.
- Status: Built (LUM-53).

### createCategory

- Method and path: `POST /categories`
- Permission: `catalogue.manage`
- Request: body `CategoryCreate`.
- Response: `201`, `result` is `Category`.
- Errors: `409` `E-210003` the name is already used by another category.
- Rules: the name check ignores case and covers archived categories too. A name with a space at either end is refused as `invalid_body`. Audit entry `category.create`. Like every create, it answers 200 with the stored category on a repeat and `E-100009` on the same `id` with other values.
- Status: Built (LUM-53). Settled by the session on 20 December 2026 (LUM-53).

### getCategory

- Method and path: `GET /categories/{categoryId}`
- Permission: `catalogue.view`
- Request: path `categoryId` (`uuid`).
- Response: `200`, `result` is `Category`.
- Errors: `404` `E-210004` no category with this id in the tenant.
- Rules: another tenant's id also answers `E-210004`, so ids do not leak across tenants.
- Status: Built (LUM-53).

### updateCategory

- Method and path: `PUT /categories/{categoryId}`
- Permission: `catalogue.manage`
- Request: path `categoryId`, body `CategoryInput`. The whole resource is replaced.
- Response: `200`, `result` is `Category`.
- Errors: `404` `E-210004`. `409` `E-210003` name used. `409` `E-210005` on `isActive`: the category is archived while it still holds an active item, an ingredient included.
- Rules: there is no delete route. Archive with `isActive: false` (C53). The archive locks the category and looks for an active item, and every item write reads its category under a shared lock first, so an archive and an item write never pass each other: the one that comes second is refused. A body that changes nothing is answered and writes no audit entry and no change. Audit entry `category.update` with the changed fields. A user who works in some outlets only is refused with `E-180002` on every write of a category.
- Status: Built (LUM-53). Settled by the session on 20 December 2026 (LUM-53).

### listItems

- Method and path: `GET /items`
- Permission: `catalogue.view`
- Request: query `page`, `pageSize`, `sort` (`name` default, `price`, `createdAt`, each with an optional `-`), `categoryId` (`uuid`), `isActive` (boolean), `isIngredient` (boolean), `search` (string, 1 to 120 chars, matches the name anywhere in it, in any letter case, and the barcode by exact value; `%`, `_` and `\` in it are only themselves), `barcode` (string, exact match).
- Response: `200`, `result` is an array of `Item`.
- Rules: with no `isActive` filter, archived items are listed. `categoryId` with an unknown id returns an empty list, not an error. The filters combine. An item with no price (an ingredient) sorts last when `sort` is `price` and first when it is `-price`. Every sort ends with `id`. A `search` that is empty or longer than 120 characters is `invalid_query`. A `categoryId` that is not a UUID is `invalid_query`.
- Status: Built (LUM-53). Settled by the session on 20 December 2026 (LUM-53).

### createItem

- Method and path: `POST /items`
- Permission: `catalogue.manage`
- Request: body `ItemCreate`.
- Response: `201`, `result` is `Item`. `photo` and `currentRecipeVersionId` are `null`.
- Errors: `409` `E-210006` the barcode is used by another active item. `400` `E-210007` a referenced category, modifier group or outlet does not exist (the `field` names which: `categoryId`, `unavailableOutletIds.<n>` or `modifierGroupIds.<n>`, with the position in the body). `409` `E-210005` on `categoryId`: the category is archived and the item is active. `price` that is `null` while `isIngredient` is `false` is `invalid_body`.
- Rules: the barcode rule applies only while the item is active. A new item can reuse the barcode of an archived one. The database holds the rule with a unique index on the active items, so two writes at once cannot both win. An archived outlet is still an outlet, so it is accepted in `unavailableOutletIds`. An outlet of another tenant is `E-210007`. The groups are checked after the outlets. A repeat of the same `id` reads the stored groups back. Audit entry `item.create`, without the cost. A user who works in some outlets only is refused with `E-180002`, because an item applies in every outlet.
- Status: Built (LUM-53). Scope fixed by Q22 (11 December 2026). `isTaxed` decided: owner, 18 December 2026. Settled by the session on 20 December 2026 (LUM-53).

### getItem

- Method and path: `GET /items/{itemId}`
- Permission: `catalogue.view`
- Request: path `itemId`.
- Response: `200`, `result` is `Item`.
- Errors: `404` `E-210009` no item with this id in the tenant.
- Status: Built (LUM-53).

### updateItem

- Method and path: `PUT /items/{itemId}`
- Permission: `catalogue.manage`
- Request: path `itemId`, body `ItemInput`. The whole resource is replaced. `photo` and `currentRecipeVersionId` are not touched.
- Response: `200`, `result` is `Item`.
- Errors: `404` `E-210009`. `409` `E-210006` and `400` `E-210007` as in `createItem`.
- Rules: a price change writes an audit entry with the old and the new price. Setting `isActive` to `true` again runs the barcode check again. A change of `unavailableOutletIds` is sent to the devices as `delete` or `upsert` changes (see the sync section). There is no delete route (C53). The audit entry `item.update` holds the changed fields with their old and new values, and for the outlets the old and new lists. A body that changes nothing is answered and writes no audit entry and no change. A change of the outlets or of `modifierGroupIds` alone does not move `updatedAt`, and a changed list is audited as `modifierGroupIds` with the old and the new list. A list that differs, in content or in order, is replaced whole. A changed cost is audited as `isCostChanged` with no amount, because `audit.view` does not need `costs.view`, and a change of the cost alone reaches the desktop cashier, the Android till getting the same item again (LUM-298). The writes read the category under a shared lock first, then lock the item, and an archived category is `E-210005` on `categoryId` while the item is active. Because of that order the category is checked before the item is looked up, so an unknown item sent with a category that does not exist or is archived answers `E-210007` or `E-210005`, not `E-210009`. `E-210007` on `unavailableOutletIds.<n>` and `modifierGroupIds.<n>` counts `n` in the order of the body, not in the sorted order. Settled by the session on 20 December 2026 (LUM-54).
- Status: Built (LUM-53). Settled by the session on 20 December 2026 (LUM-53).

### importItems

- Method and path: `POST /items/import`
- Permission: `catalogue.manage`, and `costs.view` when a row has a `costAmount` that is not `null`, 0 included (`403` `E-110011`).
- Request: body `ItemImport`.
- Response: `200`, `result` is `ItemImportOutcome`, also when rows were skipped.
- Errors: `403` `E-180002` for a user who does not work in every outlet, and `403` `E-100010` for a tenant in `read_only`, for a dry run too. `409` `E-210006` or `E-210003`: another person took a barcode or a category name while the import ran. Nothing is stored, and the same request can be sent again. It then finds that item or category.
- A fault of the request refuses all of it with `400` `E-100005`. The `field` counts the rows from 0: `rows` (none or over 500), `rows.3.barcode` or `rows.3.price` for a malformed value, and `rows.7.barcode` or `rows.7.name` for a row that repeats the barcode, or the name without a barcode, of an earlier row. A wrong JSON type is on `_root`.
- How a row finds its item:
  1. With a `barcode`: the active item with exactly that barcode.
  2. Without one: the active item that has no barcode and the same name, ignoring letter case.
  3. None found: a new item.
- An ingredient is found like any item, so its cost can be imported, but a row that gives it another price is skipped. Settled by the session on 23 December 2026 (LUM-155). An archived item is never found and never turned on. A row with a barcode does not find an item of the same name without one, and a row without a barcode does not find an item that has one, such as an item that got its barcode in Lumio after an earlier import. The row makes a second item, which the dry run shows as `created`.
- A clash with what is stored skips that row and leaves the others. The first that fits:

| Code | Field | When |
|---|---|---|
| `E-100005` | `name` | More than one active item without a barcode has this name. |
| `E-100005` | `price` | A new item has no price, or the item found is an ingredient and the row gives it another price. |
| `E-100005` | `isTaxed`, `isStocked` or `isIngredient` | The row makes a service of an item that has the flag, or sends the flag for a service. |
| `E-210005` | `categoryName` | The category is archived. |

- Rules: a category that does not exist is made with `sortOrder` 0, and a skipped row makes none. All writes of a call are one transaction, with one audit entry for each record (`category.create`, `item.create`, `item.update`), as if each was written by its own operation. The change log is stamped once, the new categories before the items. A changed ingredient and a change of the cost alone are stamped too, because the desktop cashier pulls them (LUM-298). The imports of a tenant run one after another, so a request that is sent again after a timeout makes nothing twice. One that waits over 5 seconds is `503` `E-100004`. Rows full of long names in other letters than ASCII can pass the 256 KiB of a body (`E-100006`), and the client then sends fewer rows.
- For the client:
  - The client sends one call after another, up to 500 rows each. A call does not see the rows of the others, so the client checks the whole file for repeated barcodes and names first.
  - It runs all calls as a dry run first and shows the skipped rows, the new categories, the old and the new price and the rows below their cost. This is the guard against a wrong column. It marks each `created` row whose name a present item already has, so that the user adds the barcode to the file or leaves the row out. Settled by the session on 23 December 2026 (LUM-155).
  - Before an import it offers the present items as a file with the same columns, made from `listItems`. That file is the way back for every value it holds. An empty value and a cost of 0 say nothing, so what a wrong import put there stays. The rest is done by hand, from a list that the client shows: such a cost or category is put back in the item, and the items and then the categories that the wrong import made are archived. Settled by the session on 23 December 2026 (LUM-155).
  - It asks whether PBJT applies to the goods of the file, because `isTaxed` is `true` for a new item when the row does not say.
- Status: Built (LUM-138). Settled by the session on 23 December 2026 (LUM-138).

### uploadItemPhoto

- Method and path: `PUT /items/{itemId}/photo`
- Permission: `catalogue.manage`
- Request: path `itemId`. The body is the raw image file with `Content-Type` `image/jpeg`, `image/png` or `image/webp`, up to 5 MiB. No multipart. The route has its own body limit of 6 MiB, separate from the JSON routes. Working default, team item 25.
- Response: `200`, `result` is `ItemPhoto` with `status` `processing`.
- Errors: `404` `E-210009`. `413` `E-100006` the file is larger than 5 MiB. From 6 MiB up the proxy refuses it with a 413 that has no body, so a client checks the size before it sends. `415` `E-210010`, `field` `content-type`: the content type is not `image/jpeg`, `image/png` or `image/webp`, or is missing. `400` `E-210011` the bytes are not a readable JPEG, PNG or WebP image. `400` `E-210018` the image is over 8000 pixels on a side or over 16,777,216 pixels. `503` `E-210019` the photo storage cannot take the file now, or is not set up, or a limit on uploads in progress is reached, which the API checks before it reads the body: 8 in all (settled by the session on 23 December 2026, LUM-114), 6 of one tenant and 4 of one user, so that one user with slow uploads cannot shut out the others (LUM-310). Only the limit sends `Retry-After`, and the client can send the file again after that time. `403` `E-180002` for a user who does not work in every outlet, and `403` `E-100010` for a tenant in `read_only`.
- Rules: the file goes to Azure Blob, and a bounded background job makes the thumbnails (team items 6 and 25). Before that the API takes out the metadata of the file (EXIF with the GPS position, XMP, IPTC, comments) and the bytes after the image, without encoding the picture again, and keeps the colour profile and the orientation (settled by the session on 24 December 2026, LUM-252). A new upload replaces the old photo and gives a new URL. The item row is stamped for sync when the job finishes, so devices pull the thumbnails only when they exist. Clients fetch the file from its public blob URL. Proposal (C63).
- Status: Built (LUM-55). Settled by the session on 20 December 2026 (LUM-55).

### deleteItemPhoto

- Method and path: `DELETE /items/{itemId}/photo`
- Permission: `catalogue.manage`
- Request: path `itemId`.
- Response: `200`, `EmptySuccessBody`.
- Errors: `404` `E-210009`. `403` `E-180002` and `E-100010` as in `uploadItemPhoto`.
- Rules: succeeds when the item has no photo, and then writes no audit entry and stamps nothing. The files are removed by a background job two hours later. The item is stamped for sync when it had a photo and is on sale. It works when the photo storage is not set up.
- Status: Built (LUM-55). Settled by the session on 20 December 2026 (LUM-55).

### listModifierGroups

- Method and path: `GET /modifier-groups`
- Permission: `catalogue.view`
- Request: query `page`, `pageSize`, `sort` (`name` default, `-name`), `isActive`.
- Response: `200`, `result` is an array of `ModifierGroup`, each with its options.
- Rules: archived groups are listed unless `isActive=true`. Each group lists all its options, archived ones included, in display order, and the order of the groups is the name, then the `id`.
- Status: Built (LUM-54). Settled by the session on 20 December 2026 (LUM-54).

### createModifierGroup

- Method and path: `POST /modifier-groups`
- Permission: `catalogue.manage`
- Request: body `ModifierGroupCreate`. At most 50 options and 20 `ingredientDeltas` for each option.
- Response: `201`, `result` is `ModifierGroup`.
- Errors: `400` `E-210012` `minChoices` is above `maxChoices`. `400` `E-210013` the group has fewer active options than `max(minChoices, 1)`. `400` `E-210007` an `ingredientId` does not exist or is not an ingredient. `400` `E-210014` an option repeats an `ingredientId`, named on the second one. `409` `E-100009` on `options.<i>.id` an option of another group has the id ("ModifierOptionInput").
- Rules: the group names are not unique. A user who works in some outlets only gets `E-180002`, because a group applies in every outlet. A repeat of the same `id` and body answers 200 and makes nothing. Audit entry `modifier_group.create`. Settled by the session on 20 December 2026 (LUM-54). The group is attached to items by `ItemInput.modifierGroupIds`. A group on no item is allowed. A drink size is a group such as `Size` with `minChoices` 1, `maxChoices` 1 and options that carry a `priceDelta` and `ingredientDeltas`. Proposal (O4): no link field between items, no size grouping in reports, and no size recipes per item are needed. A tenant that makes one item per size has its own recipe and price per item.
- Status: Built (LUM-54). Proposal (O4).

### getModifierGroup

- Method and path: `GET /modifier-groups/{modifierGroupId}`
- Permission: `catalogue.view`
- Request: path `modifierGroupId`.
- Response: `200`, `result` is `ModifierGroup`.
- Errors: `404` `E-210015` no modifier group with this id in the tenant.
- Status: Built (LUM-54).

### updateModifierGroup

- Method and path: `PUT /modifier-groups/{modifierGroupId}`
- Permission: `catalogue.manage`
- Request: path `modifierGroupId`, body `ModifierGroupInput`.
- Response: `200`, `result` is `ModifierGroup`.
- Errors: `404` `E-210015`. `400` `E-210012`, `E-210013`, `E-210007`, `E-210014` as in `createModifierGroup`. `409` `E-100009` on `options.<i>.id` an option of another group has the id ("ModifierOptionInput").
- Rules: the body replaces the group. An option whose `id` the group has is updated, and any other one is created. An existing option missing from the list is archived, never deleted, because past sale lines refer to it. So a client may leave the archived options out of a replace, and they stay archived, which keeps a body under the cap of 50 options when the read-back holds more. The order of `options` is the display order. A change to `ingredientDeltas` applies to sales made after the devices sync. It is not versioned: the sale line copies the deltas it used. Proposal (C62). Built as follows. An option that the body repeats is `E-100005` on `options.<i>.id`. The options of the body come first in its order and the ones it leaves out follow in their old order, archived, so the positions stay dense. A group reads back with every option it ever had. The `ingredientDeltas` of an option are replaced as a whole. A zero or negative delta is allowed. The group `updatedAt` moves when a column of the group changes and does not move when only an option changes. A write that changes nothing writes nothing and records no audit entry. A user who works in some outlets only gets `E-180002`. Audit entry `modifier_group.update` with the changed fields and, when the options changed, the options before and after. The checks run in this order: the shape of the body, the scope, the group (`E-210015`), the ingredients (`E-210007`), then the ids of new options (`E-100009`). Settled by the session on 20 December 2026 (LUM-54). An `ingredientId` that a stored option of the group already names is accepted after that item stops being an ingredient, so the group can still be saved as read back. Settled by the session on 23 December 2026 (LUM-122).
- Status: Built (LUM-54).

### listRecipeVersions

- Method and path: `GET /items/{itemId}/recipe-versions`
- Permission: `catalogue.view`
- Request: path `itemId`. Query `page`, `pageSize`, `sort` (`-versionNumber` default, `versionNumber`).
- Response: `200`, `result` is an array of `RecipeVersion`, newest first by default, so the first row of page 1 is the current recipe.
- Errors: `404` `E-210009`.
- Rules: every version ever made is kept and listed. An item with no recipe returns an empty list. The lines are in ascending order of `ingredientId`.
- Status: Built (LUM-54). Versioned recipes are decided (Q20, 10 December 2026).

### createRecipeVersion

- Method and path: `POST /items/{itemId}/recipe-versions`
- Permission: `recipes.manage`
- Request: path `itemId`, body `RecipeVersionCreate`. Its `id` is the new version id. At most 100 lines.
- Response: `201`, `result` is `RecipeVersion`. A repeat of the same `id` and body makes no new version.
- Errors: `404` `E-210009`. `400` `E-210007` an `ingredientId` does not exist or is not an ingredient. `400` `E-210014` a line repeats an `ingredientId`. `400` `E-210017` a quantity is zero or negative.
- Rules: this is how a recipe is edited. A version is never changed after it is created. The new version gets `versionNumber` one above the last, `validFrom` is the server time, and `Item.currentRecipeVersionId` points to it in the same transaction. A sale line stores the version its device had when the sale happened, so a sale that syncs late still uses the version of its time. The server keeps every version for as long as the item exists. A version with no lines is allowed and means the item has no recipe: it deducts its own stock when `isStocked` is true (stock area). This is how a recipe is removed from an item. Proposal (C119). A new version is live at once, with no draft state (proposal). Each line points to an ingredient item, and its quantity is in that item's `unit`. Proposal (C52). Built as follows. The item may be archived. A user who works in some outlets only gets `E-180002`. A quantity that does not match the pattern is `E-100005` on `lines.<j>.quantity`, and a zero or negative one is `E-210017` on the same field. At most 100 lines. A repeated ingredient is `E-210014` on the second `lines.<j>.ingredientId`. A repeat of the same `id`, item and lines answers 200 before the ingredients are read, and the same `id` with other lines or another item answers `E-100009`. Audit entry `recipe_version.create` with the lines. The version number is taken under a lock on the item, so two writers never make the same number. Turning an ingredient into a plain item or archiving it does not touch the recipes that use it. Settled by the session on 20 December 2026 (LUM-54).
- Status: Built (LUM-54). The versioning rule is decided (Q20).

## Open questions

The questions of this area are in [questions.md](questions.md), with the proposed answers. This table maps the local ids.

| Local id | Row in questions.md |
|---|---|
| O1 | O1.CAT, O1.OUT |
| O4 | O4 |
| Team item 20 | 20 |
| Team item 25 | 25, O10 |
| Team item 18 | 18 |
| N2 | C53 |
| N3 | C1 |
| N4 | C62 |
| N5 | C63 |
| N6 | C52 |
| N7 | C33, C54 |
| Selling settings N12 | C98 |
| N9 | C19 |
| N10 | 19 |
| N11 | C86 |
| N12 | C85 |
| O7 | O7 |
| Recipe removed from an item | C119 |
