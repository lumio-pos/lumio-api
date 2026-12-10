# lumio-api

The stateless HTTP API of Lumio, a multi-tenant cloud point of sale.

## Run

```
cargo run
```

The service listens on `127.0.0.1:8080` and writes one JSON log object per line to stdout.

```
curl -i http://127.0.0.1:8080/health/live
```

This answers `204 No Content`.

| Variable | Default | Meaning |
|---|---|---|
| `LUMIO_BIND_ADDR` | `127.0.0.1:8080` | Address to listen on, as `ip:port`. Hostnames are not accepted. |
| `RUST_LOG` | `info` | Log filter. It replaces the default `info`, so include `info` to keep request logs, for example `info,lumio_api=debug`. |
| `TOKIO_WORKER_THREADS` | one per CPU | Number of async worker threads. |

## Test

```
cargo test
```

CI also checks formatting, lints and dependencies, as `.github/workflows/ci.yml` lists.

## OpenAPI

`openapi.json` is the route reference. The service also serves it at `GET /openapi.json`.
It is generated. After changing a route or a schema, regenerate and commit it:

```
cargo run --example openapi > openapi.json
```

A test fails when the committed file differs from the generated one.
