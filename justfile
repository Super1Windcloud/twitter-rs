# Run the local release checks.
check:
    cargo fmt --all -- --check
    cargo clippy --locked --all-targets --all-features -- -D warnings
    cargo test --locked --all-features

# Bump the patch version, check it, and publish to crates.io. Use dry-run to preview.
publish mode="release":
    #!/bin/sh
    set -eu
    mode={{quote(mode)}}
    case "$mode" in
        release|dry-run) ;;
        *) printf '%s\n' 'Usage: just publish [dry-run]' >&2; exit 2 ;;
    esac

    release_dir=target/tweetctl-publish
    mkdir -p target
    if ! mkdir "$release_dir" 2>/dev/null; then
        printf 'Cannot acquire the release lock at %s.\n' "$release_dir" >&2
        exit 1
    fi

    restore=no
    cleanup() {
        if [ "$restore" = yes ]; then
            cp "$release_dir/Cargo.toml" Cargo.toml
            cp "$release_dir/Cargo.lock" Cargo.lock
        fi
        rm -f "$release_dir/Cargo.toml" "$release_dir/Cargo.lock" "$release_dir/next.toml"
        rmdir "$release_dir"
    }
    trap cleanup EXIT
    trap 'exit 129' HUP
    trap 'exit 130' INT
    trap 'exit 143' TERM

    if [ "$mode" = release ]; then
        # Run Cargo's package cleanliness check before making the release edits.
        cargo package --list --locked --registry crates-io >/dev/null
    fi

    cp Cargo.toml "$release_dir/Cargo.toml"
    cp Cargo.lock "$release_dir/Cargo.lock"
    awk '
        /^[[:space:]]*\[/ { in_package = ($0 ~ /^[[:space:]]*\[package\][[:space:]]*$/) }
        in_package && /^[[:space:]]*version[[:space:]]*=/ {
            if (match($0, /"[0-9]+\.[0-9]+\.[0-9]+"/) == 0) exit 1
            version = substr($0, RSTART + 1, RLENGTH - 2)
            split(version, parts, "[.]")
            next_version = sprintf("%s.%s.%.0f", parts[1], parts[2], parts[3] + 1)
            if (next_version == version) exit 1
            $0 = substr($0, 1, RSTART) next_version substr($0, RSTART + RLENGTH - 1)
            bumped++
        }
        { print }
        END { if (bumped != 1) exit 1 }
    ' Cargo.toml >"$release_dir/next.toml" || {
        printf '%s\n' 'Expected one stable [package] version (major.minor.patch) in Cargo.toml.' >&2
        exit 1
    }
    restore=yes
    cp "$release_dir/next.toml" Cargo.toml
    cargo update --workspace
    just check

    if [ "$mode" = dry-run ]; then
        cargo publish --locked --registry crates-io --allow-dirty --dry-run
    else
        cargo publish --locked --registry crates-io --allow-dirty
        restore=no
    fi
