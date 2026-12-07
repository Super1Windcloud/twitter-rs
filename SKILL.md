---
name: twitter-cli
description: Use the twitter CLI to read and manage X posts, profiles, bookmarks, lists and articles with explicit X credentials.
---

# twitter-cli

Use `twitter <command> --help` to discover flags. Install from this checkout with `cargo install --locked --path rust/app`. Prefer `--json` for structured output and handle `ok`, `error.code` and `pagination.nextCursor` as documented in [SCHEMA.md](SCHEMA.md).

## Read commands

- `twitter feed --type following --max 20 --json`
- `twitter feed --input exported.json --filter --output ranked.json` works offline.
- `twitter bookmarks --json` and `twitter bookmarks folders --json` list bookmarks and folders.
- `twitter search "query" --type Latest --json` searches posts.
- `twitter tweet ID --json` and `twitter show 1 --json` display a conversation.
- `twitter user HANDLE --json` and `twitter user-posts HANDLE --json` use a handle or account ID.
- `twitter article ID --markdown` renders an article.
- `twitter whoami --json` verifies the account in use.

## Write commands

Use post, reply, quote, delete, article-publish, follow, like, retweet and bookmark when the user has authorized the action. `delete` normally prompts for confirmation. `article-publish FILE --title TITLE --draft` creates a draft. Media arguments are `--image FILE` and `--video FILE`.

Provide OAuth authorization through `TWITTER_API_TOKEN` in the execution environment. Keep credential values out of chat, process arguments, files and logs. Local `twitter doctor --json` reports credential presence. See [README.md](README.md) for supported scopes and read-only web compatibility for feed and news.
