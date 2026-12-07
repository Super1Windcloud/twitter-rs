# Agent Developer Guide for tweetctl

The product is the native Rust `tweetctl` CLI. The package manifest is at the repository root and the application source is in `rust/app/src`. Preserve the existing command, option, envelope, exported JSON and cache contracts. Coordinate any intentional external behavior change with tests and the migration notes.

## Validation

```sh
cargo fmt --all -- --check
cargo check --locked
cargo clippy --locked --all-targets --all-features -- -D warnings
cargo test --locked
```

Use fixtures and loopback HTTP for routine verification. Keep credentials out of fixtures, test output and logs. Do not run authenticated mutations during acceptance unless authorized.

## Compatibility fixtures

The Rust suite uses the legacy GraphQL response fixtures in `tests/fixtures`. The previous implementation and differential harness are available in Git at `24bf967`. See [PORTING.md](PORTING.md) for the command and authentication migration.
