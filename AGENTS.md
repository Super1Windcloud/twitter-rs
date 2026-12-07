# Agent Developer Guide for twitter-cli

The product is the native Rust `twitter` CLI. The Cargo workspace is at the repository root and the binary crate is in `rust/app`. Preserve the existing command, option, envelope, exported JSON and cache contracts. Coordinate any intentional external behavior change with tests and the migration notes.

## Validation

```sh
cargo fmt --all -- --check
cargo check --locked
cargo clippy --locked --all-targets --all-features -- -D warnings
cargo test --locked
```

Use fixtures and loopback HTTP for routine verification. Keep credentials out of fixtures, test output and logs. Do not run authenticated mutations during acceptance unless authorized.

## Reference implementation

The Python source and tests describe legacy behavior. They are available for local parity checks with `uv run --locked --extra dev pytest -q`. Cargo and the Rust binaries do not invoke Python. See [PORTING.md](PORTING.md) for the command and authentication migration.
