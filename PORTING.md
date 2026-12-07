# Rust migration

The shipped interface is the standalone `twitter` process. Its compatibility contract covers argv, exit codes, structured data, saved files and the index cache. JSON and YAML are compared as data. Console layout, help and completion script text can differ. The Python package, fixtures and original tests remain available in the checkout for comparison. Cargo builds and releases use the Rust implementation.

| Python implementation | Rust implementation | Verification |
| --- | --- | --- |
| `cli.py`, `output.py`, `formatter.py` | `args.rs`, `main.rs`, `output.rs` | Command tree inspection, completion tests, executable integration tests and offline differential corpus |
| `config.py`, `filter.py`, `search.py`, `timeutil.py`, `cache.py` | `local.rs` and `local/` | Local unit tests, cache permissions, export round-trip and differential corpus |
| `parser.py`, `models.py`, `serialization.py` | `parser.rs` and `local/tweet.rs` | Original GraphQL response fixtures and public API fixtures |
| `article.py`, `text.py` | `article.rs`, `text.rs` | Markdown round-trip, weighted character cases and article request sequence |
| `client.py`, `auth.py`, `graphql.py` | `client.rs`, `web.rs`, `error.rs` | Loopback HTTP, pagination, response normalization, multipart request and authentication error tests |

## Observable differences

- The native client uses OAuth 2.0 via `TWITTER_API_TOKEN` for the documented X API routes. Explicit web credentials support the personalized feed, Explore News, bookmarks and folders, list timelines, tweet details, and articles when the OAuth token is unset. [X authentication](https://docs.x.com/fundamentals/authentication/overview)
- OAuth feeds use reverse chronology. OAuth news uses News Search. Post search uses the recent window by default and full-archive search when dates are supplied. Engagement thresholds use the API's `min_likes:` and `min_reposts:` operators. Search relies on the API's supported query operators and access tier. [Timelines](https://docs.x.com/x-api/posts/timelines/introduction) · [News Search](https://docs.x.com/x-api/news/search-news) · [Post search operators](https://docs.x.com/x-api/posts/search/integrate/operators)
- With OAuth, thread replies come from recent search, with direct replies targeted for non-root posts. The web detail route retains the Python focal-post and cursor behavior. Resume with a cursor from the same provider. [Recent search](https://docs.x.com/x-api/posts/search-recent-posts)
- Article drafts use the public Draft.js payload, which supports two heading levels. Publishing returns a post URL. Media is uploaded through the public initialize, append and finalize flow. [Draft creation](https://docs.x.com/x-api/articles/create-draft-article) · [Article publishing](https://docs.x.com/x-api/articles/publish-article) · [Media upload](https://docs.x.com/x-api/media/quickstart/media-upload-chunked)
- Web query IDs resolve from explicit overrides, the existing disk cache, bundled defaults and the public metadata source. The Rust doctor reports native dependencies and credential presence. Requests forward credentials only to the intended origin and use a redirect policy of none.
- Execution through the old importable Python API stays available through the reference package. The Rust project exposes its CLI as its integration surface. GitHub Releases replaces the automatic PyPI publication workflow for the Rust product.
- Configuration preserves common legacy YAML boolean forms such as plain `off` and quoted strings. Some uncommon scalar spellings still follow the Rust YAML parser's broader YAML 1.1 interpretation. Malformed data can produce a structured Rust error where Python emitted a traceback.

## Reproduce the local checks

```sh
cargo fmt --all -- --check
cargo clippy --locked --all-targets --all-features -- -D warnings
cargo test --locked --all-features
cargo build --locked
uv run --locked --extra dev pytest -q
uv run --locked --extra dev python rust/verify_parity.py
cargo build --locked --release
```

On macOS arm64, formatting, Clippy and the release build passed. Rust passed 60 tests. The offline corpus passed 40/40 against the release executable. The Python baseline passed 363 tests with 8 smoke tests excluded. During the initial migration, query ID refresh retrieved 117 IDs from public metadata and wrote the isolated cache with mode `0600`.

On the same machine, 12 paired launches filtering 250 offline tweets measured median wall time of 110.56 ms with the Python CLI and 5.27 ms with the release binary, after two warmups. Both produced equivalent compact JSON.

The rust-anything analyzer supplied the source inventory. The standalone binary was verified with the fixtures, loopback and differential checks above. Authenticated live X requests and the GitHub release workflow remain unverified.
