# Run the local release checks.
check:
    cargo fmt --all -- --check
    cargo clippy --locked --all-targets --all-features -- -D warnings
    cargo test --locked --all-features

# Open the interactive timeline from an X browser tab.
interactive:
    cargo run --locked -- feed --from-browser --interactive

# Bump, publish, commit the version files, and push the release. Use dry-run to preview.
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
        rm -f "$release_dir/Cargo.toml" "$release_dir/Cargo.lock" "$release_dir/next.toml" "$release_dir/version"
        rmdir "$release_dir"
    }
    trap cleanup EXIT
    trap 'exit 129' HUP
    trap 'exit 130' INT
    trap 'exit 143' TERM

    if [ "$mode" = release ]; then
        # Run Cargo's package cleanliness check before making the release edits.
        cargo package --list --locked --registry crates-io >/dev/null
        git ls-files --error-unmatch -- Cargo.toml Cargo.lock >/dev/null
        if [ -n "$(git status --porcelain -- Cargo.toml Cargo.lock)" ]; then
            printf '%s\n' 'Commit existing version file changes before publishing.' >&2
            exit 1
        fi
        branch_ref=$(git symbolic-ref --quiet HEAD) || {
            printf '%s\n' 'Check out a branch with a remote upstream before publishing.' >&2
            exit 1
        }
        remote=$(git for-each-ref --format='%(upstream:remotename)' "$branch_ref")
        upstream_ref=$(git for-each-ref --format='%(upstream:remoteref)' "$branch_ref")
        if [ -z "$remote" ] || [ "$remote" = . ] || [ -z "$upstream_ref" ]; then
            printf '%s\n' 'Set a remote upstream for the current branch before publishing.' >&2
            exit 1
        fi
        release_head=$(git rev-parse HEAD)
        git push --dry-run -- "$remote" "$release_head:$upstream_ref"
    fi

    cp Cargo.toml "$release_dir/Cargo.toml"
    cp Cargo.lock "$release_dir/Cargo.lock"
    awk -v version_file="$release_dir/version" '
        /^[[:space:]]*\[/ { in_package = ($0 ~ /^[[:space:]]*\[package\][[:space:]]*$/) }
        in_package && /^[[:space:]]*version[[:space:]]*=/ {
            if (match($0, /"[0-9]+\.[0-9]+\.[0-9]+"/) == 0) exit 1
            version = substr($0, RSTART + 1, RLENGTH - 2)
            split(version, parts, "[.]")
            next_version = sprintf("%s.%s.%.0f", parts[1], parts[2], parts[3] + 1)
            if (next_version == version) exit 1
            $0 = substr($0, 1, RSTART) next_version substr($0, RSTART + RLENGTH - 1)
            print next_version > version_file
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
        if [ "$(git symbolic-ref --quiet HEAD || :)" != "$branch_ref" ] || [ "$(git rev-parse HEAD)" != "$release_head" ]; then
            printf '%s\n' 'The release branch changed during checks. Run just publish again.' >&2
            exit 1
        fi
        cargo publish --locked --registry crates-io --allow-dirty
        restore=no
        version=$(cat "$release_dir/version")
        if [ "$(git symbolic-ref --quiet HEAD || :)" != "$branch_ref" ] || [ "$(git rev-parse HEAD)" != "$release_head" ] ||
            ! git commit --only -m "chore(release): 发布 v$version" -- Cargo.toml Cargo.lock; then
            printf 'v%s 已发布，版本文件已保留。请在发布分支提交这两个文件后推送。\n' "$version" >&2
            exit 1
        fi
        release_commit=$(git rev-parse HEAD)
        if ! git push -- "$remote" "$release_commit:$upstream_ref"; then
            printf 'v%s 已发布，本地提交 %s 已保留。请直接重试推送到 %s 的 %s。\n' "$version" "$release_commit" "$remote" "$upstream_ref" >&2
            exit 1
        fi
    fi
