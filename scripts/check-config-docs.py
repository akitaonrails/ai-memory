#!/usr/bin/env python3
"""Fail if a shipped `config.toml` key is missing from its reference table.

AGENTS.md makes documentation part of the change: every key ai-memory accepts
from `config.toml` lands in `crates/ai-memory-cli/templates/config.default.toml`
(either active or as a commented `# key = ...` / `#   key = ...` example) and
in `docs/config-properties.md`, and a change that skips either file is
incomplete. The template's own grammar is already tested in Rust; this script
checks that every key in `config.default.toml` reached the reference table.

The check is intentionally one-directional. The reference documents keys the
template omits by design (`data_dir`, retired keys) and init-managed `[auth]`
keys, so a template key missing from the doc is the defect, not the other way
round.
"""

import argparse
import pathlib
import re
import sys
import tomllib
import unittest

SECTION = re.compile(r"^\[\[?([A-Za-z0-9_.]+)\]\]?\s*$")
DOC_SECTION = re.compile(r"^##\s+`?\[\[?([A-Za-z0-9_.<>]+)\]\]?`?\s*$")
DOC_ROW_KEY = re.compile(r"^\|\s*`([A-Za-z0-9_.<>]+)`\s*\|")

RUN_PROFILE_ENV = re.compile(r"^run\.profiles\.[^.]+\.env$")
LLM_TASK_FALLBACKS = re.compile(r"^llm\.[^.]+\.fallbacks$")
LLM_TASK = re.compile(r"^llm\.[^.]+$")


def normalize_pair(section: str, key: str) -> tuple[str, str]:
    """Map concrete example subtables onto their documented placeholder rows."""
    if RUN_PROFILE_ENV.match(section):
        return ("run", "profiles.<name>.env")
    if LLM_TASK_FALLBACKS.match(section):
        return ("llm_fallbacks", key)
    if LLM_TASK.match(section):
        return ("llm.<task>", key)
    return (section, key)


def _extract_single_assignment_key(toml_snippet: str) -> str | None:
    """The assigned key, as its full dotted path (`oauth.issuer`)."""
    try:
        parsed = tomllib.loads(toml_snippet)
    except tomllib.TOMLDecodeError:
        return None
    if len(parsed) != 1:
        return None
    key, value = next(iter(parsed.items()))
    # Ignore accidental prose parses that produce nested tables from `[...]`.
    if isinstance(value, dict) and "=" not in toml_snippet:
        return None
    # A dotted key parses as nested tables, like an inline table value does.
    # Only the left-hand side tells them apart: follow it while it names the
    # next level, so `x = { a = 1 }` stays `x` and `oauth.issuer = 1` is
    # `oauth.issuer`.
    path = [key]
    segments = [part.strip() for part in toml_snippet.split("=", 1)[0].split(".")]
    for segment in segments[1:]:
        if not (isinstance(value, dict) and len(value) == 1 and segment in value):
            break
        value = value[segment]
        path.append(segment)
    return ".".join(path)


def template_keys(path: pathlib.Path) -> list[tuple[str, str]]:
    """Extract unique `(section, key)` pairs in appearance order.

    Covers:
    1. Uncommented TOML headers and assignments.
    2. Single-space `# <toml>` commented headers and assignments (matching the
       `line.strip_prefix("# ")` grammar enforced by `config.rs`).
    3. Contiguous `#   <toml>` 3-space indented example blocks, scoping any
       indented `[section]` / `[[section]]` header strictly to that contiguous
       indented block so top-level `# key = ...` lines after the block do not
       inherit the example block's table.
    """
    keys: list[tuple[str, str]] = []
    seen: set[tuple[str, str]] = set()
    section = ""
    indented_section: str | None = None

    def record(raw_section: str, raw_key: str) -> None:
        # A dotted key belongs to the subtable its prefix names.
        *prefix, leaf = raw_key.split(".")
        if prefix:
            raw_section = ".".join(([raw_section] if raw_section else []) + prefix)
            raw_key = leaf
        pair = normalize_pair(raw_section, raw_key)
        if pair not in seen:
            seen.add(pair)
            keys.append(pair)

    for raw in path.read_text(encoding="utf-8").splitlines():
        if raw.startswith("#   "):
            code = raw[4:]
            header = SECTION.match(code.strip())
            if header:
                indented_section = header.group(1)
                continue
            key = _extract_single_assignment_key(code)
            if key is not None:
                effective = indented_section if indented_section is not None else section
                record(effective, key)
            continue

        indented_section = None

        if raw.startswith("# ") and not raw.startswith("#  "):
            code = raw[2:]
            header = SECTION.match(code.strip())
            if header:
                section = header.group(1)
                continue
            key = _extract_single_assignment_key(code)
            if key is not None:
                record(section, key)
            continue

        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        header = SECTION.match(line)
        if header:
            section = header.group(1)
            continue
        key = _extract_single_assignment_key(line)
        if key is not None:
            record(section, key)

    return keys


def documented_keys(path: pathlib.Path) -> dict[str, set[str]]:
    documented: dict[str, set[str]] = {}
    section = ""
    for raw in path.read_text(encoding="utf-8").splitlines():
        if raw.startswith("## "):
            stripped = raw.strip()
            if "Top-level keys" in stripped:
                section = ""
            else:
                header = DOC_SECTION.match(stripped)
                section = header.group(1) if header else ""
            continue
        row = DOC_ROW_KEY.match(raw.strip())
        if row:
            documented.setdefault(section, set()).add(row.group(1))
    return documented


def format_doc_path(doc: pathlib.Path, root: pathlib.Path) -> str:
    try:
        return str(doc.resolve().relative_to(root.resolve()))
    except ValueError:
        return str(doc)


def check_files(
    template_path: pathlib.Path,
    doc_path: pathlib.Path,
    root: pathlib.Path,
    stderr=sys.stderr,
    stdout=sys.stdout,
) -> int:
    extracted = template_keys(template_path)
    if not extracted:
        print(
            f"check-config-docs: extracted 0 keys from {template_path}",
            file=stderr,
        )
        return 1

    documented = documented_keys(doc_path)
    missing = [
        f"{section + '.' if section else ''}{key}"
        for section, key in extracted
        if key not in documented.get(section, set())
    ]

    if missing:
        display_doc = format_doc_path(doc_path, root)
        for item in missing:
            print(
                f"check-config-docs: {item} ships in the template but is missing "
                f"from {display_doc}",
                file=stderr,
            )
        print(
            "Add the key to its reference table (key, default, env equivalent, purpose).",
            file=stderr,
        )
        return 1

    print(
        f"check-config-docs: every shipped config key is documented ({len(extracted)} keys checked)",
        file=stdout,
    )
    return 0


def main(argv: list[str] | None = None) -> int:
    root = pathlib.Path(__file__).resolve().parent.parent
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--template",
        type=pathlib.Path,
        default=root / "crates/ai-memory-cli/templates/config.default.toml",
    )
    parser.add_argument(
        "--doc",
        type=pathlib.Path,
        default=root / "docs/config-properties.md",
    )
    parser.add_argument(
        "--self-test",
        action="store_true",
        help="Run the unit test suite in tests/test_check_config_docs.py.",
    )
    args = parser.parse_args(argv)

    if args.self_test:
        suite = unittest.defaultTestLoader.discover(
            str(root / "tests"), pattern="test_check_config_docs.py"
        )
        result = unittest.TextTestRunner(verbosity=2).run(suite)
        return 0 if result.wasSuccessful() else 1

    return check_files(args.template, args.doc, root)


if __name__ == "__main__":
    sys.exit(main())
