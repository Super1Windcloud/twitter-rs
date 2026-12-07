# twitter-cli

A native Rust CLI for X. The executable is named `twitter` and runs without a Python installation. See [the output schema](SCHEMA.md) for scripts and [the migration notes](PORTING.md) for compatibility details.

## Install

Run the following commands from a checkout with Rust 1.89 or later.

```sh
cargo install --locked --path rust/app
twitter --version
```

Release binaries are built by the GitHub Actions release workflow. For local development, run `cargo run -- --help` from the repository root.

## Authentication

Set `TWITTER_API_TOKEN` to a user access token obtained through your X app's OAuth 2.0 authorization flow. Use the scopes required for the commands you run. For example, account lookups need user read access, posting needs `tweet.write`, and bookmark changes need `bookmark.write`. Use `twitter status --json` to verify account access and `twitter doctor --json` to check local configuration. [X authentication documentation](https://docs.x.com/fundamentals/authentication/overview)

`feed`, `news`, `bookmarks`, `favorites`, `list`, `tweet`, `show`, and `article` support explicitly configured X web credentials when `TWITTER_API_TOKEN` is unset. Provide the web bearer via `TWITTER_WEB_BEARER_TOKEN` and the session via `TWITTER_COOKIE_STRING` or `TWITTER_AUTH_TOKEN` with `TWITTER_CT0`. With OAuth, `feed` uses the reverse-chronological home timeline and `news` uses X News Search with the query `news` (override it with `TWITTER_NEWS_QUERY`). `--include-promoted` requires the X web feed. [Home timeline](https://docs.x.com/x-api/posts/timelines/quickstart/reverse-chron-quickstart.md) · [News Search](https://docs.x.com/x-api/news/search-news)

Set `TWITTER_PROXY` to use an explicit HTTP or SOCKS5 proxy.

## Usage

```sh
twitter feed --type following --max 20 --json
twitter feed --input exported.json --filter --output ranked.json
twitter bookmarks --max 20 --yaml
twitter bookmarks folders --json
twitter bookmarks folders 12345 --since 2026-06-01
twitter search "Rust" --type Latest --lang en --has links --exclude retweets
twitter user @XDevelopers
twitter user-posts @XDevelopers --max 10
twitter followers @XDevelopers
twitter following @XDevelopers
twitter likes YOUR_HANDLE
twitter list 12345 --max 20
twitter tweet 12345
twitter show 1
twitter news --max 10
twitter article 12345 --markdown --output article.md
twitter article-publish article.md --title "An article" --draft
twitter whoami --json
twitter post "Hello" --image photo.png
twitter reply 12345 "Thanks"
twitter quote 12345 "Interesting"
twitter like 12345
twitter bookmark 12345
twitter retweet 12345
twitter follow @XDevelopers
twitter delete 12345
twitter completion zsh
twitter doctor
```

`unlike`, `unbookmark`, `unretweet`, and `unfollow` undo their corresponding actions. `favorite`/`unfavorite` are bookmark aliases and `favorites` lists bookmarks. `delete --yes` is available for scripted use. Structured timeline responses expose an available continuation as `pagination.nextCursor`. Pass it to the same command with `--cursor`. Cursors depend on the selected endpoint and credential mode.

`--json` and `--yaml` take precedence over `OUTPUT=json|yaml|rich|auto`. Terminal output is human-readable by default and piped output defaults to YAML. Put `--compact` before a timeline command to emit its reduced JSON array. `--time relative|absolute|iso` controls human-readable timestamps. `--output` writes full tweet data independently of the stdout format. `--input` works offline and reads JSON exported by the Python or Rust CLI.

The CLI reads `./config.yaml`, then `~/.twitter-cli/config.yaml`, then embedded defaults. The configuration includes fetch counts, display time, ranking weights and retry delays. Last-list indices used by `show` are stored in `~/.twitter-cli/last_results.json` with a one-hour TTL. See [config.yaml](config.yaml).

## Development

```sh
cargo fmt --all -- --check
cargo clippy --locked --all-targets --all-features -- -D warnings
cargo test --locked
cargo build --locked --release
```

The Python source and its tests are retained as a migration reference. Run `uv run --locked --extra dev pytest -q` to verify that baseline and `uv run --locked --extra dev python rust/verify_parity.py` to compare supported offline commands after building `target/debug/twitter`.

## 中文

`cargo install --locked --path rust/app` 安装原生 Rust 命令 `twitter`。联网命令默认使用 X OAuth 2.0 用户令牌 `TWITTER_API_TOKEN`。用 `twitter status --json` 核对实际账户，用 `twitter doctor --json` 查看本地配置和凭据是否已设置。

`twitter feed --input exported.json --filter --output ranked.json` 可以离线处理旧版导出的数据。支持 JSON、YAML、紧凑 JSON 和终端视图。发帖、媒体上传、文章草稿与发布通过 X API 执行，使用对应的 OAuth 权限。配置、缓存和已知兼容差异见[迁移说明](PORTING.md)。

## License

[Apache-2.0](LICENSE)
