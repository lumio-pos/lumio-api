# Catalogue contract draft

Design draft for the owner. Nothing here is built. Paths use the `/api` prefix of team item 22. Error codes use block `21`.

## Scope

- Catalogue edits are online-only, made in the web back office. The cashier device never calls these routes. It gets the catalogue through the sync pull. Basis: owner decision 10 December 2026 (refunds, catalogue edits and staff management are online-only).
- Retail items have one unit, one barcode and one price. No variants, multiple units, price levels or customer debt. Basis: owner decision 11 December 2026 (Q22).
- PBJT is set per item with the flag `isTaxed`, on by default. Basis: owner decision of 18 December 2026 (C107).
- Counter-service F&B items sell with modifier groups (minimum and maximum choices) and a per-line note. Basis: modifiers and order notes are in release 1 (owner decision 11 December 2026). The group and option shapes are a proposal (O1).
- Recipes are versioned from the first release and mixed per order only. A new version is created on each edit and old versions are never changed. Stocked prep items and production batches are phase 2 and left out. Basis: owner decisions 10 December 2026 (Q20) and 11 December 2026.
- Item categories group items on the cashier grid and in the back office. Basis: proposal (O1). No decision mentions them, but the grid and reports need them.
- Product photos are stored in an Azure Blob container, and the API makes fixed small thumbnails at upload in a background job. A changed photo gets a new URL. Basis: working default of team item 25. Sizes, limits and the way clients fetch the file are still open.
- Ingredients: what an ingredient is in release 1 is not decided. See the Ingredient note under Resources and question N6.
- There is no business-type setting. Every tenant can use modifier groups and recipes, and a shop that needs none creates none. Basis: assessment (C18).
- Drink size (O4) is not decided here. The model draft supports both options and picks neither. See the O4 note under `createModifierGroup`.

Shapes follow team items 18 (money), 19 (envelope and field errors), 20 (paging) and 22 (prefix). Enum values are snake_case, booleans are written `isActive`, and a field error answers 400 (cross-area decisions of the review, a proposal for the team). The per-line note is free text on the sale line, so it belongs to the sync and sales areas, not to a catalogue resource.

## Resources

All ids are `string`, `format: uuid`. All timestamps are `string`, `format: date-time`, with offset. Money is a JSON integer with `format: int64`, whole rupiah (team item 18). A quantity that needs fractions is a decimal string with up to 3 decimals, as in stock and sync (team item 18).

### Category

| Field | Type and format | Required or nullable | Constraints | Meaning |
|---|---|---|---|---|
| `id` | `uuid` | required | | Category id. |
| `name` | `string` | required | 1 to 60 chars, unique per tenant, case-insensitive | Name shown on the grid. |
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
| `barcode` | `string` | nullable | 1 to 64 chars, no whitespace, unique among active items of the tenant | The one barcode of the item, scanned at the till. `null` means none. The API does not check an EAN checksum. |
| `price` | `integer`, `int64` | required | min 0 | List price in whole rupiah, as the tenant types it. Whether it includes PBJT is the tenant switch `isTaxInclusive` of the bill settings (owner decision of 18 December 2026, selling settings). The API stores the number and never converts it. |
| `unit` | `string` | required | 1 to 16 chars | The one unit the item is sold in, such as `pcs`. Free text in release 1. |
| `isStocked` | `boolean` | required | | `true` when the item keeps its own stock level. A sale of a stocked item that has no recipe deducts the item itself. An item with a recipe deducts its ingredients whatever this flag says (stock area). The flag is also kept for the prep items of phase 2. |
| `isTaxed` | `boolean` | required | default `true` | `true` when PBJT applies to the item, `false` for goods that PBJT does not cover. Decided: owner, 18 December 2026. The bill applies PBJT only to taxed lines (selling settings). The sale line keeps its own answer, so a later change of the flag does not change a sale that exists (sync area). |
| `isActive` | `boolean` | required | | `false` means archived: not sold, kept for history and reports. |
| `modifierGroupIds` | `array` of `uuid` | required | unique values | Modifier groups offered on this item, in display order. |
| `unavailableOutletIds` | `array` of `uuid` | required | unique values | Outlets where this item is not sold. Empty means it is sold in every outlet. |
| `currentRecipeVersionId` | `uuid` | nullable | read-only | The recipe version new sales use. `null` means the item has no recipe. |
| `photo` | `ItemPhoto` | nullable | read-only | The photo, or `null` when the item has none. Set by `uploadItemPhoto`. |
| `createdAt` | `date-time` | required | | |
| `updatedAt` | `date-time` | required | | |

### ItemInput

| Field | Type and format | Required or nullable | Constraints | Meaning |
|---|---|---|---|---|
| `name` | `string` | required | 1 to 120 chars | |
| `categoryId` | `uuid` | nullable | must exist | |
| `barcode` | `string` | nullable | 1 to 64 chars, no whitespace | |
| `price` | `integer`, `int64` | required | min 0 | |
| `unit` | `string` | required | 1 to 16 chars | |
| `isStocked` | `boolean` | required | | |
| `isTaxed` | `boolean` | required | default `true` | See `Item.isTaxed`. |
| `isActive` | `boolean` | required | | |
| `modifierGroupIds` | `array` of `uuid` | required | unique, each must exist | Modifier groups offered on this item, in display order. |
| `unavailableOutletIds` | `array` of `uuid` | required | unique, each must exist | |

### ItemPhoto

| Field | Type and format | Required or nullable | Constraints | Meaning |
|---|---|---|---|---|
| `status` | `string`, enum `PhotoStatus` | required | | State of the thumbnail job. |
| `originalUrl` | `string`, `uri` | required | | Where the uploaded file is served. Changes with every upload. Clients treat the URL as opaque. |
| `thumbnails` | `array` of `PhotoThumbnail` | required | empty until `status` is `ready` | Fixed small sizes, smallest first. The cashier apps prefetch these. |
| `updatedAt` | `date-time` | required | | When the photo was last replaced. |

Enum `PhotoStatus`: `processing` (upload stored, thumbnails not made yet), `ready` (all thumbnails made), `failed` (thumbnails could not be made, upload again).

### PhotoThumbnail

| Field | Type and format | Required or nullable | Constraints | Meaning |
|---|---|---|---|---|
| `width` | `integer`, `int32` | required | min 1 | Width in pixels. The set of sizes is open (team item 25). |
| `height` | `integer`, `int32` | required | min 1 | Height in pixels. |
| `url` | `string`, `uri` | required | | Where the thumbnail is served. Changes when the photo changes. |

### ModifierGroup

| Field | Type and format | Required or nullable | Constraints | Meaning |
|---|---|---|---|---|
| `id` | `uuid` | required | | |
| `name` | `string` | required | 1 to 80 chars | Name shown to the cashier, such as `Sugar level`. |
| `minChoices` | `integer`, `int32` | required | min 0 | Fewest options the cashier must pick. 0 means the group is optional. |
| `maxChoices` | `integer`, `int32` | required | min 1, at least `minChoices` | Most options the cashier may pick. 1 means pick one. |
| `isActive` | `boolean` | required | | `false` archives the group. It disappears from the grid and stays on past sales. |
| `options` | `array` of `ModifierOption` | required | in display order | The options of the group. |
| `createdAt` | `date-time` | required | | |
| `updatedAt` | `date-time` | required | | |

### ModifierOption

| Field | Type and format | Required or nullable | Constraints | Meaning |
|---|---|---|---|---|
| `id` | `uuid` | required | | |
| `name` | `string` | required | 1 to 80 chars | Name of the option, such as `Extra shot`. |
| `priceDelta` | `integer`, `int64` | required | may be negative | Whole rupiah added to the line price for each unit sold. 0 means free. A negative value lowers the price, as sync and sales allow. |
| `isActive` | `boolean` | required | | `false` archives the option. |
| `ingredientDeltas` | `array` of `IngredientQuantity` | required | | Change to the recipe when the option is picked. A negative quantity removes an ingredient, such as `No sugar`. Empty means no stock effect. Proposal (O1). |

### ModifierGroupInput

| Field | Type and format | Required or nullable | Constraints | Meaning |
|---|---|---|---|---|
| `name` | `string` | required | 1 to 80 chars | |
| `minChoices` | `integer`, `int32` | required | min 0 | |
| `maxChoices` | `integer`, `int32` | required | min 1, at least `minChoices` | |
| `isActive` | `boolean` | required | | |
| `options` | `array` of `ModifierOptionInput` | required | at least `max(minChoices, 1)` active options when the group is active | The full list of options. See the rules of `updateModifierGroup`. |

### ModifierOptionInput

| Field | Type and format | Required or nullable | Constraints | Meaning |
|---|---|---|---|---|
| `id` | `uuid` | nullable | must belong to this group | Id of an existing option to keep. `null` creates a new option. |
| `name` | `string` | required | 1 to 80 chars | |
| `priceDelta` | `integer`, `int64` | required | may be negative | |
| `isActive` | `boolean` | required | | |
| `ingredientDeltas` | `array` of `IngredientQuantity` | required | no repeated `ingredientId` | |

### IngredientQuantity

| Field | Type and format | Required or nullable | Constraints | Meaning |
|---|---|---|---|---|
| `ingredientId` | `uuid` | required | must exist | The ingredient. What it points to is open (see the Ingredient note and N6). |
| `quantity` | `string`, decimal | required | pattern `^-?\d+(\.\d{1,3})?$`. In a recipe it must be above 0 | Amount in the ingredient's base unit. A decimal string, never a float. Three places follow stock and sync (team item 18, option C). |

### RecipeVersion

| Field | Type and format | Required or nullable | Constraints | Meaning |
|---|---|---|---|---|
| `id` | `uuid` | required | | Version id. A sale line stores it. |
| `itemId` | `uuid` | required | | The item this recipe belongs to. |
| `versionNumber` | `integer`, `int32` | required | min 1 | 1 for the first recipe of the item, then +1 per version. |
| `validFrom` | `date-time` | required | | Server time when the version was created. |
| `lines` | `array` of `IngredientQuantity` | required | each quantity above 0, no repeated `ingredientId` | Ingredients mixed per unit of the item. Empty means the item uses no ingredients. |

### RecipeVersionInput

| Field | Type and format | Required or nullable | Constraints | Meaning |
|---|---|---|---|---|
| `lines` | `array` of `IngredientQuantity` | required | each quantity above 0, no repeated `ingredientId` | The ingredients of the new version. |

### Create bodies

A create body is the Input schema plus a required `id` (`uuid`), made by the client: `CategoryCreate`, `ItemCreate`, `ModifierGroupCreate` and `RecipeVersionCreate`. The record takes that id. A repeat with the same `id` and the same body returns the stored record with status 200 and changes nothing. A repeat with the same `id` and another body answers 409 with a shared block 10 code, not assigned yet. This follows stock (client-made ids). The name is a proposal for the team. Update bodies carry no `id`.

### Ingredient

An ingredient is what a recipe line or a modifier option delta points to with `ingredientId`. Nothing decides what it is in release 1. `docs/research/fnb-and-retail-logic.md` and `docs/research/client-needs.md` only say that stock is kept per ingredient, one ledger row per ingredient of the recipe, and that `is_stocked` is a flag per item. The draft does not pick (question N6). `stock.md` keeps one `itemId` field on its levels and movements that names either an item or an ingredient, so it works under both options. This draft calls the id `ingredientId`. What each option changes:

- Option A, an ingredient is an `Item` with a flag. `ingredientId` is an `Item.id`. Ingredients live in `/api/items`, need a flag such as `isIngredient` on `Item` and `ItemInput` that hides them from the cashier grid, carry a price and barcode they do not need, and use `Item.unit` as base unit. Stock needs no second resource, and `isStocked` covers them.
- Option B, an ingredient is a resource of its own. It needs `Ingredient` and `IngredientInput` schemas, list, create, get and update operations (name, base unit, active flag) and its own error codes, in the catalogue area (the review's Gaps list puts it there) or in stock. `Item` stays a sellable thing. Stock levels and the ledger keep the one `itemId` field, which then names either an item or an ingredient. Whether ids of the two never collide is part of N6.

Until N6 is answered, `IngredientQuantity.ingredientId` and the "must exist" checks wait on it.

### Paging meta

List responses add `meta.page`, `meta.pageSize` and `meta.total` to the envelope (team item 20, offset with a total for bounded lists). The query parameters are `page` and `pageSize`. The field names are the open part of item 20 and are a proposal.

### What the sync pull carries for the catalogue

Sync owns the pull. The catalogue gives it these records, as one row each. Order comes from the per-tenant change counter of `docs/research/sync.md` (never `updatedAt` alone). Each pull change carries the counter value (`version`) that stamped it, and every catalogue write below stamps its rows with it in the same transaction:

- Category: `id`, `name`, `sortOrder`, `isActive`.
- Item: `id`, `name`, `categoryId`, `barcode`, `price`, `unit`, `isStocked`, `isTaxed`, `isActive`, `modifierGroupIds`, `currentRecipeVersionId`, `photo.thumbnails` (not `originalUrl`). Only items not listed in `unavailableOutletIds` for the device's outlet.
- ModifierGroup: `id`, `name`, `minChoices`, `maxChoices`, `isActive`. Sync has a separate `modifier` entity, so each ModifierOption is its own record: `id`, `modifierGroupId`, `name`, `priceDelta`, `isActive`, `ingredientDeltas`.

The device does not need recipe lines. The sale line carries the version as `recipeVersionId` and the server works out stock from it. The sale line also copies the `ingredientDeltas` of each option picked, so a late sync never uses changed deltas (C62).

How a change reaches the device:

- Archived categories, items, modifier groups and modifier options (`isActive` false) travel as a `delete`, as sync's `SyncChangeAction.delete` covers archived rows. They are never deleted from the database (N2). An archived row that is made active again travels as an `upsert`.
- An item that becomes unavailable at an outlet arrives as a `delete` change for the devices of that outlet, because losing access is a delete in sync. When it is made available again it arrives as an `upsert`. Changing `unavailableOutletIds` therefore stamps the item once for each outlet it enters or leaves. A new item that is unavailable at an outlet is simply not sent to it.
- A device whose cursor is older than the tombstone horizon gets a reset and a full download, as sync describes.

## Operations

### Common to every operation

- Caller: web back office. The cashier device and the owner app do not call these routes.
- Auth: back-office session cookie, with the CSRF header on `POST`, `PUT` and `DELETE` (team item 23). Permissions are a proposal, named here `<area>.<action>` as `catalogue.view` for reads, `catalogue.manage` for writes and `recipes.manage` for recipe writes. The list waits on the roles first slice (O1) and on LUM-A-32. The Owner and Manager templates would hold them and the Cashier template would not.
- Common errors: `401` not signed in and `403` permission missing (block 11 codes of the auth area), `403` tenant is read-only on a write (shared block 10 code, not assigned yet; the owner question is the billing area's N5), `404` unknown path or method (`E-100002`, `E-100003`), `400` field shape wrong, bad body, invalid query parameter (shared block 10 code, not assigned yet), `500` (`E-100001`), `503` (`E-100004`). Specific errors below are added to these.
- Every write runs in one tenant transaction, writes an audit event with before and after values in the same transaction, and stamps the changed rows with the next change counter value for the sync pull in that same transaction (the gap-free counter of `docs/research/sync.md`, assessment).
- A price change reaches a device at its next sync. A sale made on a device before that keeps the price on the device, and the server accepts the device's price as the sale fact.
- Read-only (lapsed) tenant: reads still work. Whether writes are refused is the billing area's question N5 (what a read-only tenant may write). The draft assumes a refusal with a shared block 10 code, not assigned yet. A locked or revoked device is not a caller here.
- Creates are idempotent by a client-made `id` (see Create bodies). A double submit returns the same record. This follows stock and is a proposal for the team.

### listCategories

- Method and path: `GET /api/categories`
- Tag: `catalogue`
- Caller: web back office
- Auth and permission: session, `catalogue.view`
- Request: query `page` (integer, min 1, default 1), `pageSize` (integer, 1 to 200, default 50), `sort` (`sortOrder` default, `name`, `-sortOrder`, `-name`), `isActive` (boolean, omit for both).
- Response: `200`, `result` is an array of `Category`. Offset paging with `meta.total`.
- Errors: common only.
- Rules: archived categories are listed unless `isActive=true`. Names and the 1 to 200 range are proposals (team item 20 leaves names open).
- Status: Proposal (O1), paging follows team item 20.

### createCategory

- Method and path: `POST /api/categories`
- Tag: `catalogue`
- Caller: web back office
- Auth and permission: session, `catalogue.manage`
- Request: body `CategoryCreate`.
- Response: `201`, `result` is `Category`. `200` on a repeat of the same `id` and body.
- Errors: `409` `E-210003` the name is already used by another category. `409` the `id` was used with another body (shared block 10 code, not assigned yet).
- Rules: the name check ignores case and surrounding spaces.
- Status: Proposal (O1).

### getCategory

- Method and path: `GET /api/categories/{categoryId}`
- Tag: `catalogue`
- Caller: web back office
- Auth and permission: session, `catalogue.view`
- Request: path `categoryId` (`uuid`).
- Response: `200`, `result` is `Category`.
- Errors: `404` `E-210004` no category with this id in the tenant.
- Rules: another tenant's id also answers `E-210004`, so ids do not leak across tenants.
- Status: Proposal (O1).

### updateCategory

- Method and path: `PUT /api/categories/{categoryId}`
- Tag: `catalogue`
- Caller: web back office
- Auth and permission: session, `catalogue.manage`
- Request: path `categoryId`, body `CategoryInput`. The whole resource is replaced.
- Response: `200`, `result` is `Category`.
- Errors: `404` `E-210004`. `409` `E-210003` name used. `409` `E-210005` the category is archived while it still holds an active item.
- Rules: there is no delete route. Archive with `isActive: false` (proposal, N2).
- Status: Proposal (O1).

### listItems

- Method and path: `GET /api/items`
- Tag: `catalogue`
- Caller: web back office
- Auth and permission: session, `catalogue.view`
- Request: query `page`, `pageSize` (as in `listCategories`), `sort` (`name` default, `price`, `createdAt`, each with an optional `-`), `categoryId` (`uuid`), `isActive` (boolean), `search` (string, 1 to 120 chars, matches the name by prefix or part and the barcode by exact value), `barcode` (string, exact match).
- Response: `200`, `result` is an array of `Item`. Offset paging with `meta.total`.
- Errors: common only.
- Rules: with no `isActive` filter, archived items are listed. `categoryId` with a unknown id returns an empty list, not an error.
- Status: Proposal (O1), paging follows team item 20.

### createItem

- Method and path: `POST /api/items`
- Tag: `catalogue`
- Caller: web back office
- Auth and permission: session, `catalogue.manage`
- Request: body `ItemCreate`.
- Response: `201`, `result` is `Item`. `photo` and `currentRecipeVersionId` are `null`. `200` on a repeat of the same `id` and body.
- Errors: `409` `E-210006` the barcode is used by another active item. `400` `E-210007` a referenced category, modifier group or outlet does not exist (the `field` names which). `409` the `id` was used with another body (shared block 10 code, not assigned yet).
- Rules: the barcode rule applies only while the item is active. A new item can reuse the barcode of an archived one.
- Status: Proposal (O1). Scope fixed by Q22 (11 December 2026). `isTaxed` decided: owner, 18 December 2026.

### getItem

- Method and path: `GET /api/items/{itemId}`
- Tag: `catalogue`
- Caller: web back office
- Auth and permission: session, `catalogue.view`
- Request: path `itemId`.
- Response: `200`, `result` is `Item`.
- Errors: `404` `E-210009` no item with this id in the tenant.
- Rules: no side effects.
- Status: Proposal (O1).

### updateItem

- Method and path: `PUT /api/items/{itemId}`
- Tag: `catalogue`
- Caller: web back office
- Auth and permission: session, `catalogue.manage`
- Request: path `itemId`, body `ItemInput`. The whole resource is replaced. `photo` and `currentRecipeVersionId` are not touched.
- Response: `200`, `result` is `Item`.
- Errors: `404` `E-210009`. `409` `E-210006` and `400` `E-210007` as in `createItem`.
- Rules: a price change writes an audit event with the old and the new price. Setting `isActive` to `true` again runs the barcode check again. A change of `unavailableOutletIds` is sent to the devices as `delete` or `upsert` changes (see the sync section). There is no delete route (proposal, N2).
- Status: Proposal (O1).

### uploadItemPhoto

- Method and path: `PUT /api/items/{itemId}/photo`
- Tag: `catalogue`
- Caller: web back office
- Auth and permission: session, `catalogue.manage`
- Request: path `itemId`. The body is the raw image file with `Content-Type` `image/jpeg`, `image/png` or `image/webp`. No multipart. The route has its own body limit, separate from the JSON routes. The cap is open (team item 25).
- Response: `200`, `result` is `ItemPhoto` with `status` `processing`.
- Errors: `404` `E-210009`. `413` the file is larger than the cap (shared block 10 code, not assigned yet). `415` `E-210010` the content type is not allowed. `400` `E-210011` the bytes are not a readable image.
- Rules: the file goes to Azure Blob, and a bounded background job makes the thumbnails (team item 6 and item 25). A new upload replaces the old photo and gives a new URL. The item row is stamped for sync when the job finishes, so devices pull the thumbnails only when they exist. The formats and the cap are proposals. The way a client fetches the file is new question N5.
- Status: Working default (team item 25). Sizes, cap, formats and access are open parts.

### deleteItemPhoto

- Method and path: `DELETE /api/items/{itemId}/photo`
- Tag: `catalogue`
- Caller: web back office
- Auth and permission: session, `catalogue.manage`
- Request: path `itemId`.
- Response: `200`, `EmptySuccessBody`.
- Errors: `404` `E-210009`.
- Rules: succeeds when the item has no photo. The blobs are removed by a background job. The item row is stamped for sync.
- Status: Working default (team item 25).

### listModifierGroups

- Method and path: `GET /api/modifier-groups`
- Tag: `catalogue`
- Caller: web back office
- Auth and permission: session, `catalogue.view`
- Request: query `page`, `pageSize`, `sort` (`name` default, `-name`), `isActive`.
- Response: `200`, `result` is an array of `ModifierGroup`, each with its options. Offset paging with `meta.total`.
- Errors: common only.
- Rules: archived groups are listed unless `isActive=true`.
- Status: Proposal (O1).

### createModifierGroup

- Method and path: `POST /api/modifier-groups`
- Tag: `catalogue`
- Caller: web back office
- Auth and permission: session, `catalogue.manage`
- Request: body `ModifierGroupCreate`. Every option `id` is `null`.
- Response: `201`, `result` is `ModifierGroup`. `200` on a repeat of the same `id` and body.
- Errors: `400` `E-210012` `minChoices` is above `maxChoices`. `400` `E-210013` the group has fewer active options than `max(minChoices, 1)`. `400` `E-210007` an `ingredientId` does not exist. `400` `E-210014` an option repeats an `ingredientId`. `409` the `id` was used with another body (shared block 10 code, not assigned yet).
- Rules: the group is attached to items by `ItemInput.modifierGroupIds`. A group on no item is allowed.
- O4 (drink size): a size is a group such as `Size` with `minChoices` 1, `maxChoices` 1 and options with a `priceDelta` and `ingredientDeltas`. This is option A, a modifier. Option B, a separate variant item per size, uses plain items and needs nothing from this route. The draft does not pick. What waits on the choice: under A, nothing new. Under B, the owner must say how the sizes of one drink are grouped (a link field on `Item` that this draft does not have, or none), how reports group them, and how the recipe and price are kept per size. The sale line snapshot of the sales area also waits on it.
- Status: Proposal (O1). O4 stays open.

### getModifierGroup

- Method and path: `GET /api/modifier-groups/{modifierGroupId}`
- Tag: `catalogue`
- Caller: web back office
- Auth and permission: session, `catalogue.view`
- Request: path `modifierGroupId`.
- Response: `200`, `result` is `ModifierGroup`.
- Errors: `404` `E-210015` no modifier group with this id in the tenant.
- Rules: no side effects.
- Status: Proposal (O1).

### updateModifierGroup

- Method and path: `PUT /api/modifier-groups/{modifierGroupId}`
- Tag: `catalogue`
- Caller: web back office
- Auth and permission: session, `catalogue.manage`
- Request: path `modifierGroupId`, body `ModifierGroupInput`.
- Response: `200`, `result` is `ModifierGroup`.
- Errors: `404` `E-210015`. `400` `E-210012`, `E-210013`, `E-210007`, `E-210014` as in `createModifierGroup`. `400` `E-210016` an option `id` does not belong to this group.
- Rules: the body replaces the group. An option with an `id` is updated. An option with `id` `null` is created. An existing option missing from the list is archived, never deleted, because past sale lines refer to it. The order of `options` is the display order. A change to `ingredientDeltas` applies to sales made after the devices sync. How such a change is versioned is new question N4.
- Status: Proposal (O1).

### listRecipeVersions

- Method and path: `GET /api/items/{itemId}/recipe-versions`
- Tag: `catalogue`
- Caller: web back office
- Auth and permission: session, `catalogue.view`
- Request: path `itemId`. Query `page`, `pageSize`, `sort` (`-versionNumber` default, `versionNumber`).
- Response: `200`, `result` is an array of `RecipeVersion`, newest first by default, so the first row of page 1 is the current recipe. Offset paging with `meta.total`.
- Errors: `404` `E-210009`.
- Rules: every version ever made is kept and listed. An item with no recipe returns an empty list.
- Status: Proposal (O1). Versioned recipes are decided (Q20, 10 December 2026).

### createRecipeVersion

- Method and path: `POST /api/items/{itemId}/recipe-versions`
- Tag: `catalogue`
- Caller: web back office
- Auth and permission: session, `recipes.manage`
- Request: path `itemId`, body `RecipeVersionCreate`. Its `id` is the new version id.
- Response: `201`, `result` is `RecipeVersion`. `200` on a repeat of the same `id` and body, which makes no new version.
- Errors: `404` `E-210009`. `400` `E-210007` an `ingredientId` does not exist. `400` `E-210014` a line repeats an `ingredientId`. `400` `E-210017` a quantity is zero or negative. `409` the `id` was used with another body (shared block 10 code, not assigned yet).
- Rules: this is how a recipe is edited. A version is never changed after it is created. The new version gets `versionNumber` one above the last, `validFrom` is the server time, and `Item.currentRecipeVersionId` points to it in the same transaction. A sale line stores the version its device had when the sale happened, so a sale that syncs late still uses the version of its time. The server keeps every version for as long as the item exists. Empty `lines` is allowed and means the item uses no ingredients. A new version is live at once, with no draft state (proposal).
- Status: Proposal (O1). The versioning rule is decided (Q20).

## Open questions

| Id | Question | Who decides | Operations that wait on it |
|---|---|---|---|
| O1 | First slice of each release 1 feature: categories, item fields, modifier group shape, outlet availability, recipe versions, ingredient deltas on options. | Owner | All except the photo operations |
| O4 | Is a drink size a modifier or a separate variant item? | Owner | `createModifierGroup`, `updateModifierGroup`, `createItem`, `updateItem`, recipe operations (size recipes and prices). No operation is blocked, but the sale line snapshot and a possible link field on `Item` wait on it. |
| Team item 20 | Names of the paging fields (`page`, `pageSize`, `total`), the sort syntax and the default and maximum page size. | Team | `listCategories`, `listItems`, `listModifierGroups`, `listRecipeVersions` |
| Team item 25 | Thumbnail sizes, photo size cap, allowed formats, upload body limit and storage region (O10). | Team (region follows owner O10) | `uploadItemPhoto`, `deleteItemPhoto`, the photo fields of `Item` |
| Team item 18 | Range of a quantity string. Three decimals follow stock and sync. | Team | `createRecipeVersion`, `createModifierGroup`, `updateModifierGroup` |
| N2 (new) | Are catalogue rows archived with `isActive` and never deleted? Sync sends an archived row and an item made unavailable at an outlet as a `delete`, and an archived row made active again as an `upsert`. | Team | All update operations |
| N3 | Writes by a read-only tenant: one owner question, owned by the billing area (its N5). | Billing area | Every write operation |
| N4 (new) | Is an ingredient delta of a modifier option versioned like a recipe, or does the sale line copy it? Proposal: the sale line copies the deltas it used, and stock reads them from the line, so a sale that syncs late never uses changed deltas. A delta may be negative (`No sugar`). Working default C62. | Team for versioning, owner for the first slice (O1) | `createModifierGroup`, `updateModifierGroup` |
| N5 (new) | How do clients fetch a photo or thumbnail from Azure Blob: public container URL, a signed URL, or a route of this API? | Team | `uploadItemPhoto`, the sync pull of thumbnails |
| N6 (new) | What is an ingredient in release 1: an `Item` with a flag, or a resource of its own? The docs do not say. The Ingredient note under Resources shows what each option changes. This replaces the old question of which area owns it, and stock's N2 cites it. | Owner for the model, team for the owning area | `createRecipeVersion`, `createModifierGroup`, `updateModifierGroup`, `IngredientQuantity` |
| N7 (new) | Maximum length of the per-line note, and does the owner want preset quick notes? Free text only is assumed. | Owner for presets, team for the limit | Sale line ingest in the sync area, a possible catalogue resource |
| Selling settings N12 | When a tenant flips the tax-inclusive switch, are item prices left as typed or converted? Owned by the selling settings area. The switch itself is decided. | Owner to confirm | `createItem`, `updateItem`, `Item.price` |
| N9 (new) | Are weighed items (a decimal sale quantity, scale barcodes) in release 1? This draft leaves them out. | Owner | `createItem`, `updateItem` |
| N10 (new) | Which status and shared block 10 code does a field-shape failure return? The draft uses 400 to match LUM-A-29. | Team | Every write operation |
| N11 (new) | Does the team accept a client-made `id` on every create, with a repeat returning the same record? One team point for catalogue, stock and selling settings. | Team | `createCategory`, `createItem`, `createModifierGroup`, `createRecipeVersion`, and the create operations of `stock.md` and `selling-settings.md` |
| N12 (new) | Does the team allow action paths such as `PUT /api/items/{itemId}/photo` beside noun paths? One question for all drafts. | Team | `uploadItemPhoto`, `deleteItemPhoto` |
| O7 | Not blocking here. A blocked device still pushes its queue, and that is the sync area's rule. | Team | none |

## Overlaps

- Sync pull and reset: the device catalogue has no route of its own. The records under "What the sync pull carries" are the part the sync area needs, plus the rule that every catalogue write stamps its rows in the same transaction. The sync area owns the cursor, the reset and the minimum client version.
- Sales and sync push: the sale line snapshot stores the item name, price, modifiers, note and `recipeVersionId`. It uses `Item`, `ModifierOption` and `RecipeVersion` ids from here. The per-line note and its length (N7) live there.
- Stock: base units, the item's own stock record for retail, the ledger deltas and the deduction rule (an item with a recipe deducts its ingredients, a stocked item without a recipe deducts itself). `Item.isStocked` is set here and read there. What an ingredient is waits on N6, which stock's N2 cites. Units must agree: `Item.unit` is free text here, while ingredient base units come from the stock area.
- Outlets: `unavailableOutletIds` refers to outlet ids, and the outlet area owns their existence check.
- Tax settings: the tenant switch that says whether an item price includes PBJT, and the per-item flag `Item.isTaxed` (both decided 18 December 2026, selling settings). The bill applies PBJT only to taxed items.
- Discounts: a discount may target an item or a category. It would refer to `Item.id` and `Category.id`.
- Roles: the permission strings `catalogue.view`, `catalogue.manage` and `recipes.manage` are placeholders.
- Reports: sales by item and category read the snapshot, not the live catalogue, and need `Category.id` and `Item.id` as keys.
- Billing: the read-only write refusal (N3) uses the shared block 10 code, not assigned yet.
- Shared wire items: paging `meta`, the validation error code, the client id reuse code and the audit event shape are shared with every list and write route. `Cache-Control: no-store` is a global rule, not set here.
