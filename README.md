# tweetctl

A native Rust CLI for X. The executable is named `tweetctl` and runs without a Python installation. See [the output schema](SCHEMA.md) for scripts and [the migration notes](PORTING.md) for compatibility details.

## Install

Install from crates.io with Rust 1.90 or later.

```sh
cargo install --locked tweetctl
tweetctl --version
```

From a checkout, run `cargo install --locked --path .` to install the local source or `cargo run -- --help` to try it without installing.

## Authentication

Set `TWITTER_API_TOKEN` to a user access token obtained through your X app's OAuth 2.0 authorization flow. Use the scopes required for the commands you run. For example, account lookups need user read access, posting needs `tweet.write`, and bookmark changes need `bookmark.write`. Use `tweetctl status --json` to verify account access and `tweetctl doctor --json` to check local configuration. [X authentication documentation](https://docs.x.com/fundamentals/authentication/overview)

`feed`, `news`, `bookmarks`, `favorites`, `list`, `tweet`, `show`, and `article` support X web credentials when `TWITTER_API_TOKEN` is unset. The CLI checks the web credential environment variables first, then `~/.twitter-cli/web-session.json`. For environment configuration, provide `TWITTER_WEB_BEARER_TOKEN` with either `TWITTER_COOKIE_STRING` or both `TWITTER_AUTH_TOKEN` and `TWITTER_CT0`. With OAuth, `feed` uses the reverse-chronological home timeline and `news` uses X News Search with the query `news` (override it with `TWITTER_NEWS_QUERY`). `--include-promoted` requires the X web feed. [Home timeline](https://docs.x.com/x-api/posts/timelines/quickstart/reverse-chron-quickstart.md) · [News Search](https://docs.x.com/x-api/news/search-news)

Set `TWITTER_PROXY` to use an explicit HTTP or SOCKS5 proxy.

## Usage

```sh
tweetctl feed --type following --max 20 --json
tweetctl feed --input exported.json --filter --output ranked.json
tweetctl bookmarks --max 20 --yaml
tweetctl bookmarks folders --json
tweetctl bookmarks folders 12345 --since 2026-06-01
tweetctl search "Rust" --type Latest --lang en --has links --exclude retweets
tweetctl user @XDevelopers
tweetctl user-posts @XDevelopers --max 10
tweetctl followers @XDevelopers
tweetctl following @XDevelopers
tweetctl likes YOUR_HANDLE
tweetctl list 12345 --max 20
tweetctl tweet 12345
tweetctl show 1
tweetctl news --max 10
tweetctl article 12345 --markdown --output article.md
tweetctl article-publish article.md --title "An article" --draft
tweetctl whoami --json
tweetctl post "Hello" --image photo.png
tweetctl reply 12345 "Thanks"
tweetctl quote 12345 "Interesting"
tweetctl like 12345
tweetctl bookmark 12345
tweetctl retweet 12345
tweetctl follow @XDevelopers
tweetctl delete 12345
tweetctl completion zsh
tweetctl doctor
```

`unlike`, `unbookmark`, `unretweet`, and `unfollow` undo their corresponding actions. `favorite`/`unfavorite` are bookmark aliases and `favorites` lists bookmarks. `delete --yes` is available for scripted use. To act on a numbered result, use an explicit index such as `tweetctl like --index 2` or `tweetctl bookmark --index 2`. The index refers to the most recent cached list.

Timeline and search results print a continuation when one is available. Structured output supplies it as `pagination.nextCursor`. Pass it to the same query with `--cursor`. Cursors depend on the selected endpoint and credential mode. To continue the replies shown by `show`, use the `tweet` command printed with the cursor.

`--json` and `--yaml` take precedence over `OUTPUT=json|yaml|rich|auto`. Terminal output is human-readable by default and piped output defaults to YAML. Put `--compact` before a timeline command to emit its reduced JSON array. `--time relative|absolute|iso` controls human-readable timestamps. Use `--full-text` to keep all paragraphs in human-readable lists. Counts that the source omits are left out of the human-readable display. `--output` writes full tweet data independently of the stdout format.

`feed --input exported.json` reads an archive offline. `--max` limits the output and the cached list after filtering. `show N` opens the corresponding archive post from that list. The cache retains the imported post details on disk for offline reading and uses the regular one-hour lookup expiry.

### Interactive timeline

Run `tweetctl` in a terminal to open the home timeline. Web authentication opens For You, and OAuth opens the reverse-chronological timeline. Use `tweetctl feed` for one-shot output.

```sh
tweetctl
tweetctl feed --type following --interactive
tweetctl feed --interactive --input exported.json
```

Use the mouse wheel, arrow keys, or Page Up and Page Down to browse. As you scroll within one screen of the bottom, Tweetctl fetches the next batch when the server provides a continuation cursor. Scroll up past the top or press `r` to refresh, and press `q` or Esc to exit. If a request fails, press `r` to retry it. If a refreshed page has no overlap with the loaded posts, browsing resumes from that newer page.

Drag with the left mouse button to select timeline text. Press `Ctrl+Y` to copy the selection. Copy uses the macOS clipboard locally and requires terminal OSC 52 clipboard support on other systems.

Online and browser timelines download up to four images in parallel. Visible avatars, photos, and video posters take priority, and spare capacity preloads images up to one screen ahead. Avatars appear beside the author's handle when the terminal has room. `ratatui-image` detects Kitty, Sixel, or iTerm2 graphics where available and uses true-color half-blocks on terminals such as Zed. With `NO_COLOR`, previews use monochrome Braille dots. To enable color and graphics detection for one run, use `env -u NO_COLOR tweetctl`. The JSON-file timeline stays offline.

A playable video can be previewed in its thumbnail area for up to 30 seconds at 10 fps. Click the video or press `v` to start a muted preview. Press `v` again to stop it. Scrolling the video out of view stops the preview. Video decoding uses `ffmpeg` from `PATH`.

Press `i` to toggle author avatars, photos, and video posters. Playable videos keep a play prompt when images are hidden. Press `Shift+V` to toggle video previews and their posters and stop any active playback when hiding them. The timeline header shows both settings for the current session.

In an online timeline, click a post or use `Tab` / `Shift+Tab` to select it. Click the `[Like]`, `[Bookmark]`, and `[Reply]` buttons under each post, or use `f`, `b`, and `c`. When the current state is known, clicking `[Unlike]` or `[Unbookmark]` reverses it. Use `F` / `B` to remove a like or bookmark explicitly when the state is unknown. OAuth timeline responses may omit your previous like and bookmark state. In the reply editor, click `[Send]` or `[Cancel]`, or press `Enter` or `Esc`. Use `Alt+Enter` for a new line. A failed reply keeps the draft open.

Interactive actions use the same account as the timeline. Web sessions use X web requests. OAuth sessions need `like.write`, `bookmark.write`, and `tweet.write` for the respective actions. [X OAuth scope reference](https://docs.x.com/fundamentals/authentication/guides/v2-authentication-mapping)

An online timeline automatically opens the local X web session setup page if no credentials are configured. Paste the `auth_token` and `ct0` cookie values into their respective fields, then paste the token after `Bearer` from the `authorization` request header. Submitting saves the session to `~/.twitter-cli/web-session.json`, switches to the web timeline, and loads the first page. The file contains plaintext credentials with `0600` permissions on Unix. Press `l` to open the page again or replace an expired session.

The interactive view requires a terminal. `--max` controls the requested batch size for online loading, and `--filter` applies to each loaded batch. With `--input`, browsing stays within the exported file.

### Read from a signed-in browser tab

On macOS or Linux, run `tweetctl browser-setup` to prepare the extensions and register the local bridge. In Chrome, open `chrome://extensions`, enable Developer mode, and choose **Load unpacked** with `~/.twitter-cli/browser-extension`. In Firefox, open `about:debugging#/runtime/this-firefox`, choose **Load Temporary Add-on**, and select `~/.twitter-cli/browser-extension-firefox/manifest.json`. If Firefox already loaded the shared manifest, remove that temporary add-on and load the Firefox manifest. Firefox removes temporary add-ons when it restarts. If you move the `tweetctl` executable, run `tweetctl browser-setup` again.

```sh
tweetctl feed --from-browser --interactive
```

In the source checkout, `just interactive` opens the same timeline with the local build.

Open your signed-in X timeline and allow the extension to access `x.com` or `twitter.com`. The extension connects automatically when the terminal is waiting. If X is already open, the extension retries about every 30 seconds. Click **Tweetctl** in an X tab to choose that tab manually. When you scroll near the bottom in the terminal, Tweetctl appends a batch of posts. If it needs more posts, it advances the connected X tab in small steps. `--max` limits how many posts appear per batch. If X has not loaded more posts yet, scroll to the bottom to retry.

Press `r` to reload the connected X tab and start browsing from the refreshed posts. The current posts stay visible while the tab reloads.

The extension reads the connected tab's posts, including author names and avatars, repost or reply context, quotes, and visible counts for likes, replies, reposts, and views. Tweetctl uses exact counts when available and keeps compact labels such as `1.2K` otherwise. The terminal fetches thumbnails from X's image CDN and can play MP4 or HLS links available on X's video CDN. If a post only shows a poster, start the video in the X tab and click **Tweetctl** again so it can look for the stream URL. To update an already loaded extension from this checkout, run `cargo run --locked -- browser-setup` and reload the extension on the browser's extension management page.

The CLI reads `./config.yaml`, then `~/.twitter-cli/config.yaml`, then embedded defaults. The configuration includes fetch counts, display time, ranking weights and retry delays. Last-list indices used by `show` are stored in `~/.twitter-cli/last_results.json` with a one-hour TTL. See [config.yaml](config.yaml).

## Development

```sh
cargo fmt --all -- --check
cargo clippy --locked --all-targets --all-features -- -D warnings
cargo test --locked
cargo build --locked --release
```

Cargo tests cover the executable, exported JSON compatibility, response fixtures, and loopback HTTP requests. The pre-cleanup differential results are recorded in [the migration notes](PORTING.md).

### Release

Sign in to crates.io with `cargo login` if needed, then run `just publish` from a branch with a remote upstream. The recipe checks package cleanliness and the push target, increments the patch version in `Cargo.toml`, updates `Cargo.lock`, and runs `just check`. After the upload succeeds it commits `Cargo.toml` and `Cargo.lock` and pushes the release commit to the current branch's upstream.

Use `just publish dry-run` to validate and package the next version. A dry run restores the original version files and skips Git commits and pushes. A failure before a successful upload restores the version files. If the upload succeeds and the commit or push fails, the new version is retained. Complete the Git step directly to finish that release.

## 中文

`cargo install --locked --path .` 安装原生 Rust 命令 `tweetctl`。联网命令默认使用 X OAuth 2.0 用户令牌 `TWITTER_API_TOKEN`。用 `tweetctl status --json` 核对实际账户，用 `tweetctl doctor --json` 查看本地配置和凭据是否已设置。

`tweetctl feed --input exported.json --filter --output ranked.json` 可以离线处理旧版导出的数据。支持 JSON、YAML、紧凑 JSON 和终端视图。发帖、媒体上传、文章草稿与发布通过 X API 执行，使用对应的 OAuth 权限。配置、缓存和已知兼容差异见[迁移说明](PORTING.md)。

## License

[Apache-2.0](LICENSE)
