# Run the local release checks.
check:
    cargo fmt --all -- --check
    cargo clippy --locked --all-targets --all-features -- -D warnings
    cargo test --locked --all-features

# Check and publish the version in Cargo.toml to crates.io.
publish: check
    cargo publish --locked --registry crates-io
