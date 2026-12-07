---
name: tweetctl
description: Use the tweetctl CLI to read and manage X posts, profiles, bookmarks, lists and articles with explicit X credentials.
---

# tweetctl

Use `tweetctl <command> --help` to discover flags. Install from this checkout with `cargo install --locked --path .`. Prefer `--json` for structured output and handle `ok`, `error.code` and `pagination.nextCursor` as documented in [SCHEMA.md](SCHEMA.md).

## Read commands

- `tweetctl feed --type following --max 20 --json`
- `tweetctl feed --input exported.json --filter --output ranked.json` works offline.
- `tweetctl bookmarks --json` and `tweetctl bookmarks folders --json` list bookmarks and folders.
- `tweetctl search "query" --type Latest --json` searches posts.
- `tweetctl tweet ID --json` and `tweetctl show 1 --json` display a conversation.
- `tweetctl user HANDLE --json` and `tweetctl user-posts HANDLE --json` use a handle or account ID.
- `tweetctl article ID --markdown` renders an article.
- `tweetctl whoami --json` verifies the account in use.

## Write commands

Use post, reply, quote, delete, article-publish, follow, like, retweet and bookmark when the user has authorized the action. `delete` normally prompts for confirmation. `article-publish FILE --title TITLE --draft` creates a draft. Media arguments are `--image FILE` and `--video FILE`.

Provide OAuth authorization through `TWITTER_API_TOKEN` in the execution environment. Keep credential values out of chat, process arguments, files and logs. Local `tweetctl doctor --json` reports credential presence. See [README.md](README.md) for supported scopes and the commands with read-only web compatibility.
