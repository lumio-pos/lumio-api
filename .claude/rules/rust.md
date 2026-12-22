---
paths:
  - 'src/**/*.rs'
  - 'tests/**/*.rs'
  - 'examples/**/*.rs'
---

# Rust

These add to `.claude/rules/code-quality.md`, which already covers unwraps and typed errors.

- An error type derives `thiserror::Error`, as `ConfigError` does. No other error crate. `ApiError` is the exception: it is the `code` of each entry in an error body's `errors`, not a Rust error.
- No `todo!`, `unimplemented!` or `dbg!`.
- Never drop a `Result` with `let _ =`. Handle the error or return it.
- The service logs through `tracing` spans and events, never `println!` or `eprintln!`. A command-line program, such as `examples/openapi.rs`, prints its output and errors instead.
