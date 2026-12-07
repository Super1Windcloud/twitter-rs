#!/usr/bin/env python3
"""Compare offline CLI behavior against the original without account credentials."""

from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import stat
import subprocess
import sys
import tempfile
import time
from dataclasses import dataclass

try:
    import yaml
except ImportError:
    sys.exit("PyYAML is required. Run `uv run --locked python rust/verify_parity.py`.")


REPO = Path(__file__).resolve().parent.parent
STAMP = "Sat Mar 08 12:00:00 +0000 2026"
EXPORT = "export.json"
FIXTURE = "tweets.json"
TWEETS = [
    {
        "id": "1850000000000000001",
        "author": {"id": "42", "name": "艾丽丝", "screenName": "alice", "viewerFollowing": False},
        "text": "第一行 🐦\n" + "鸟" * 140,
        "createdAt": STAMP,
        "metrics": {"likes": 12, "views": 1000},
        "lang": "zh",
        "urls": ["https://example.com"],
        "media": [{"type": "photo", "url": "https://example.com/photo", "width": "640"}],
        "quotedTweet": {"id": "72", "author": {"screenName": "bob"}, "text": "quoted"},
        "conversationId": "71",
    },
    {"id": 83, "text": "equal score A", "metrics": {"likes": 40}, "lang": "en", "score": 1.5},
    {"id": "84", "text": "equal score B", "metrics": {"likes": "40"}, "lang": "en"},
    {
        "id": "85",
        "text": "a retweet",
        "isRetweet": True,
        "retweetedBy": "bob",
        "metrics": {"likes": 82, "bookmarks": 2},
        "lang": "en",
        "isPromoted": True,
    },
    {
        "id": "86",
        "text": "yes",
        "possiblySensitive": True,
        "createdAt": "2026-03-08",
        "urls": ["12:34"],
    },
    {"text": "intentionally absent ID"},
    False,
    None,
]


@dataclass(frozen=True)
class Case:
    name: str
    args: tuple[str, ...]
    exit_code: int = 0
    stdout: str = "json"
    output_env: str = "auto"
    input_json: str = json.dumps(TWEETS, ensure_ascii=False)
    config: str | None = None
    cache: str | None = None
    writes_cache: bool = False
    writes_export: bool = False
    error_prefix: str | None = None
    stderr_contains: str | None = None
    stdin: str | None = None


def feed(*options: str) -> tuple[str, ...]:
    return ("feed", "--input", FIXTURE, *options)


def cases() -> tuple[Case, ...]:
    return (
        Case("JSON list input", feed("--json"), writes_cache=True),
        Case("YAML strings and timestamps", feed("--yaml"), stdout="yaml", writes_cache=True),
        Case("piped output defaults to YAML", feed(), stdout="yaml", writes_cache=True),
        Case("OUTPUT selects JSON", feed(), output_env="json", writes_cache=True),
        Case("JSON flag overrides OUTPUT", feed("--json"), output_env="yaml", writes_cache=True),
        Case(
            "YAML flag overrides OUTPUT",
            feed("--yaml"),
            stdout="yaml",
            output_env="json",
            writes_cache=True,
        ),
        Case(
            "structured envelope input",
            feed("--json"),
            writes_cache=True,
            input_json=json.dumps({"ok": True, "schema_version": "1", "data": TWEETS}),
        ),
        Case(
            "raw export file",
            feed("--json", "--output", EXPORT),
            writes_cache=True,
            writes_export=True,
        ),
        Case(
            "negative limit ignored for input file",
            feed("--json", "--max", "-2"),
            writes_cache=True,
        ),
        Case("following with input file", feed("--type", "following", "--json"), writes_cache=True),
        Case("default ranking", feed("--json", "--filter"), writes_cache=True),
        Case(
            "config ranking and stable ties",
            feed("--json", "--filter"),
            writes_cache=True,
            config="filter: {mode: all, lang: [en], excludeRetweets: true, weights: {likes: 2.5}}",
        ),
        Case(
            "top N config",
            feed("--json", "--filter"),
            writes_cache=True,
            config="filter: {mode: topN, topN: 2, weights: {likes: 0, views_log: 1.5}}",
        ),
        Case(
            "legacy plain YAML off keeps reposts",
            feed("--json", "--filter"),
            writes_cache=True,
            config="filter: {mode: all, excludeRetweets: off}",
        ),
        Case(
            "legacy quoted YAML off still excludes reposts",
            feed("--json", "--filter"),
            writes_cache=True,
            config="filter: {mode: all, excludeRetweets: 'off'}",
        ),
        Case(
            "score cutoff config",
            feed("--json", "--filter"),
            writes_cache=True,
            config="filter: {mode: score, minScore: '40'}",
        ),
        Case(
            "malformed config falls back",
            feed("--json", "--filter"),
            writes_cache=True,
            config="filter: [",
        ),
        Case("empty input array", feed("--json"), input_json="[]", writes_cache=True),
        Case("compact Unicode output", ("--compact", *feed()), stdout="json"),
        Case("compact output wins over format flags", ("--compact", *feed("--json", "--yaml"))),
        Case("compact export without cache", ("-c", *feed("-o", EXPORT)), writes_export=True),
        Case(
            "human feed writes to stderr",
            feed(),
            output_env="rich",
            stdout="empty",
            stderr_contains="tweets",
            writes_cache=True,
        ),
        Case(
            "exported metrics accept Python decimal spellings",
            feed("--json"),
            input_json=json.dumps([{"id": "17", "metrics": {"likes": "１_000"}}]),
            writes_cache=True,
        ),
        Case("missing input", ("feed", "-i", "missing.json", "--json"), exit_code=1),
        Case("non-list input", feed("--json"), input_json="{}", exit_code=1),
        Case(
            "malformed JSON input",
            feed("--json"),
            input_json="[invalid]",
            exit_code=1,
            error_prefix=f"Invalid tweet JSON file {FIXTURE}:",
        ),
        Case(
            "conflicting formats",
            feed("--json", "--yaml"),
            exit_code=2,
            stdout="empty",
            stderr_contains="Use only one of --json or --yaml.",
        ),
        Case("zero feed count", ("feed", "--max", "0", "--json"), exit_code=1),
        Case("negative feed count", ("feed", "--max", "-2", "--json"), exit_code=1),
        Case(
            "empty search",
            ("search",),
            exit_code=2,
            stdout="empty",
            stderr_contains="Provide a QUERY or at least one advanced filter",
        ),
        Case(
            "invalid search language",
            ("search", "tweet", "--lang", "NOT_ENG"),
            exit_code=2,
            stdout="empty",
            stderr_contains="--lang must be an ISO language code",
        ),
        Case(
            "invalid search date",
            ("search", "tweet", "--since", "bad-date"),
            exit_code=2,
            stdout="empty",
            stderr_contains="--since must be in YYYY-MM-DD format",
        ),
        Case(
            "reversed search dates",
            ("search", "tweet", "--since", "2026-03-08", "--until", "2026-03-07"),
            exit_code=2,
            stdout="empty",
            stderr_contains="--since must be on or before --until",
        ),
        Case(
            "show with empty cache",
            ("show", "99"),
            exit_code=2,
            stdout="empty",
            stderr_contains="No cached results found.",
        ),
        Case(
            "show with expired cache",
            ("show", "99"),
            exit_code=2,
            stdout="empty",
            cache="expired",
            stderr_contains="No cached results found.",
        ),
        Case(
            "show with malformed cache",
            ("show", "99"),
            exit_code=2,
            stdout="empty",
            cache="corrupt",
            stderr_contains="No cached results found.",
        ),
        Case(
            "show outside a fresh cache",
            ("show", "99"),
            exit_code=2,
            stdout="empty",
            cache="fresh",
            stderr_contains="Index 99 is out of range (cache has 1 tweets).",
        ),
        Case(
            "invalid tweet ID for write action", ("like", "not-a-valid-id", "--json"), exit_code=1
        ),
        Case(
            "unsupported media is a usage error",
            ("post", "test", "--image", FIXTURE, "--json"),
            exit_code=2,
            stdout="empty",
            stderr_contains="Unsupported image format for --image",
        ),
        Case(
            "declined delete preserves prompt and abort streams",
            ("delete", "17", "--json"),
            exit_code=1,
            stdout="delete_prompt",
            stderr_contains="Aborted!",
            stdin="n\n",
        ),
    )


def observe(binary: Path, case: Case) -> dict[str, object]:
    with tempfile.TemporaryDirectory(prefix="twitter-parity-") as scratch_name:
        scratch = Path(scratch_name)
        home, cwd = scratch / "home", scratch / "work"
        home.mkdir()
        cwd.mkdir()
        cache = home / ".twitter-cli/last_results.json"
        if case.cache is not None:
            cache.parent.mkdir()
            created = time.time() if case.cache == "fresh" else 0
            entries = [{"index": 1, "id": "14", "author": "test", "text": "previous"}]
            seed = (
                "{bad cache"
                if case.cache == "corrupt"
                else json.dumps({"created_at": created, "tweets": entries})
            )
            cache.write_text(seed, encoding="utf-8")
        else:
            seed = None
        if case.config:
            (cwd / "config.yaml").write_text(case.config, encoding="utf-8")
        (cwd / FIXTURE).write_text(case.input_json, encoding="utf-8")
        env = {
            key: os.environ[key]
            for key in ("PATH", "SystemRoot", "WINDIR", "PATHEXT", "TMPDIR", "TMP", "TEMP")
            if key in os.environ
        }
        env.update(
            HOME=str(home),
            USERPROFILE=str(home),
            OUTPUT=case.output_env,
            TZ="UTC",
            PYTHONUTF8="1",
            PYTHONIOENCODING="utf-8",
            NO_COLOR="1",
            COLUMNS="120",
        )
        started = time.time()
        proc = subprocess.run(
            [str(binary), *case.args],
            cwd=cwd,
            env=env,
            stdin=subprocess.DEVNULL if case.stdin is None else None,
            input=case.stdin,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            encoding="utf-8",
            timeout=15,
            check=False,
        )
        assert proc.returncode == case.exit_code, (
            f"exit code {proc.returncode}, expected {case.exit_code}\n"
            f"stdout: {proc.stdout[:500]}\nstderr: {proc.stderr[:500]}"
        )
        if case.stderr_contains:
            assert case.stderr_contains in proc.stderr, (
                f"stderr missing {case.stderr_contains!r}: {proc.stderr!r}"
            )
        if case.stdout == "empty":
            assert not proc.stdout.strip(), f"expected no stdout, got {proc.stdout[:300]!r}"
            payload = None
        elif case.stdout == "delete_prompt":
            payload = proc.stdout.strip()
            assert payload == "Are you sure you want to delete this tweet? [y/N]:"
        else:
            load = yaml.safe_load if case.stdout == "yaml" else json.loads
            payload = load(proc.stdout)
            if case.error_prefix:
                message = payload["error"]["message"]
                assert message.startswith(case.error_prefix), (
                    f"unexpected parser error: {message!r}"
                )
                payload["error"]["message"] = case.error_prefix

        export = cwd / EXPORT
        assert export.exists() == case.writes_export, "unexpected output file state"
        output_file = json.loads(export.read_text(encoding="utf-8")) if case.writes_export else None
        if case.writes_cache:
            assert cache.exists(), "missing last-results cache"
            cache_payload = json.loads(cache.read_text(encoding="utf-8"))
            created = cache_payload.pop("created_at")
            assert started - 1 <= created <= time.time() + 1, (
                "cache timestamp outside invocation time"
            )
            if os.name == "posix":
                assert stat.S_IMODE(cache.stat().st_mode) == 0o600, (
                    "cache file permissions differ from 0600"
                )
                assert stat.S_IMODE(cache.parent.stat().st_mode) == 0o700, (
                    "cache directory permissions differ from 0700"
                )
        else:
            actual = cache.read_text(encoding="utf-8") if cache.exists() else None
            assert actual == seed, "unexpected change to last-results cache"
            cache_payload = None
        return {"stdout": payload, "export": output_file, "cache": cache_payload}


def difference(expected: object, actual: object, path: str = "result") -> str | None:
    if type(expected) is not type(actual):
        return f"{path}: Python {expected!r}, Rust {actual!r}"
    if isinstance(expected, dict):
        assert isinstance(actual, dict)
        if expected.keys() != actual.keys():
            return f"{path}: Python keys {list(expected)}, Rust keys {list(actual)}"
        for key in expected:
            mismatch = difference(expected[key], actual[key], f"{path}.{key}")
            if mismatch:
                return mismatch
    elif isinstance(expected, list):
        assert isinstance(actual, list)
        if len(expected) != len(actual):
            return f"{path}: Python length {len(expected)}, Rust length {len(actual)}"
        for index, (left, right) in enumerate(zip(expected, actual)):
            mismatch = difference(left, right, f"{path}[{index}]")
            if mismatch:
                return mismatch
    elif expected != actual:
        return f"{path}: Python {expected!r}, Rust {actual!r}"
    return None


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    legacy_path = REPO / (".venv/Scripts/twitter.exe" if os.name == "nt" else ".venv/bin/twitter")
    rust_path = REPO / ("target/debug/twitter.exe" if os.name == "nt" else "target/debug/twitter")
    parser.add_argument("--legacy", type=Path, default=legacy_path, help="original CLI executable")
    parser.add_argument("--rust", type=Path, default=rust_path, help="Rust CLI executable")
    parser.add_argument(
        "--source-only", action="store_true", help="check that offline cases run against Python"
    )
    options = parser.parse_args()
    legacy = options.legacy.resolve()
    rust = options.rust.resolve()
    for binary in (legacy,) if options.source_only else (legacy, rust):
        if not binary.is_file():
            parser.error(f"CLI executable not found: {binary}")

    suite = cases()
    count = 0
    for case in suite:
        try:
            expected = observe(legacy, case)
        except (
            AssertionError,
            ValueError,
            KeyError,
            yaml.YAMLError,
            subprocess.SubprocessError,
        ) as exc:
            print(f"FAIL {case.name} (Python): {exc}")
            continue
        if not options.source_only:
            try:
                actual = observe(rust, case)
                mismatch = difference(expected, actual)
            except (
                AssertionError,
                ValueError,
                KeyError,
                yaml.YAMLError,
                subprocess.SubprocessError,
            ) as exc:
                print(f"FAIL {case.name} (Rust): {exc}")
                continue
            if mismatch:
                print(f"FAIL {case.name}: {mismatch}")
                continue
        count += 1
    kind = "Legacy baselines" if options.source_only else "Offline CLI parity"
    print(f"{kind}: {count}/{len(suite)} cases passed")
    return 0 if count == len(suite) else 1


if __name__ == "__main__":
    sys.exit(main())
