---
paths:
  - 'src/**/*.rs'
  - 'openapi.json'
---

# Writing the OpenAPI document

utoipa builds `openapi.json` from the attributes and doc comments in `src/`, and clients are generated from it. The owner reviews it item by item, so it is complete and clear. `src/api/health.rs` is a complete operation. Rules marked (test) fail `tests/it/api.rs` when broken. Review checks the rest.

## Operations

Register every route with `OpenApiRouter::routes(routes!(..))`. `clippy.toml` rejects the other ways to add a route, so no route is left out of the document.

- `operation_id` is camelCase, starts with a verb and ends with the noun, such as `getLiveness` or `listOutlets`. It is unique (test). Set it by hand, because utoipa's default is the Rust name. Generated clients use it as the method name, so never rename it after the first release.
- Exactly one `tag`, declared with a description in the base document in `src/api.rs` (test: at least one tag, each declared and described).
- `summary` is one line: an imperative phrase in sentence case with no final period, such as `Check that the process is up` (test: present).
- `description` says what the summary cannot: order, filters, side effects, the permission needed and the errors the operation adds. Never the method, the path or the response shape (test: present).
- Every parameter and request body has a description and an example (test: reusable parameters and headers). A body is a named schema (test).
- The auth requirement is stated with `security` once authentication exists.
- `responses` lists every status the operation can return, 4xx and 5xx included (test: probing each route finds no undocumented status, and other methods get 405). Every 4xx and 5xx uses `ErrorBody` (test). Every 2xx is an envelope with `success` true and an empty `errors`, its data in `result`. A route that returns no data answers 200 with `EmptySuccessBody`. `GET /openapi.json`, the 200 of `exportReport`, a CSV file, and the 200 of `streamOwnerDashboard`, a stream of server-sent events, are the three exceptions (test). Errors the whole service sends, such as 404 and 405, are reusable responses in `src/api/error.rs`, and their examples match what the service really sends (test).
- Every response carries the `x-request-id` header, and every operation takes the `x-request-id` parameter (test).
- An error code is a variant of `ApiError` renamed to `E-<dd><nnnn>`, with a line in its doc comment (test: format, uniqueness and a doc line per code). Block `10` is shared. The numbers are Lumio's own, not core's, and a new code takes the next serial in its block. A code is never renumbered or reused.

## Schemas and fields

- A schema has a PascalCase name that starts with its noun, such as `Outlet` and `OutletSummary`. Avoid generic names such as `Error`, `Result` or `Data`.
- A schema's doc comment is one sentence on what the object is (test: present).
- Every field has a description and an example (test). The description says what the name and type cannot: the unit, the format, what a missing value means, where the value comes from.
- Constraints go in the schema, not the text: `format`, `minimum`, `maximum`, `min_length`, `max_length`, `pattern`, an enum. Write only limits the server enforces. A field that can be null says so with `Option`.
- An enum lists every value with what it means, as `ApiError` does.
- Example data is realistic but fake. Never a real name, phone number or tax id.

## Style

- Plain English, present tense, short sentences. Descriptions end with a period. Short labels do not.
- Backticks for names and values. No HTML, headings, tables or emoji in operation and field text.
- A `///` comment on a handler or on a `ToSchema` type is public text. Notes for developers go in `//` comments.
- No openers such as `This endpoint allows you to`. Start with the fact.

After a change to a route or a schema, regenerate `openapi.json` as `README.md`, "OpenAPI", says (test: the committed file matches the served one).
