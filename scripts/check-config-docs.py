#!/usr/bin/env python3
"""Fail if a shipped `config.toml` key is missing from its reference table.

AGENTS.md makes documentation part of the change: every key ai-memory accepts
from `config.toml` lands in `crates/ai-memory-cli/templates/config.default.toml`
and in `docs/config-properties.md`, and a change that skips either file is
incomplete. The template's own grammar is already tested in Rust; nothing
checked that a newly shipped key reached the reference table.

The check is intentionally one-directional. The reference documents keys the
template omits by design (`data_dir`) and init-managed `[auth]` keys, so a
template key missing from the doc is the defect, not the other way round.
"""

import argparse
import pathlib
import re
import sys

SECTION = re.compile(r"^\[\[?([A-Za-z0-9_.]+)\]\]?\s*$")
ASSIGNMENT = re.compile(r"^([A-Za-z0-9_]+)\s*=")
DOC_SECTION = re.compile(r"^##\s+`?\[\[?([A-Za-z0-9_.]+)\]\]?`?\s*$")
DOC_ROW_KEY = re.compile(r"^\|\s*`([A-Za-z0-9_]+)`\s*\|")


def template_keys(path):
    keys = []
    section = ""
    for raw in path.read_text(encoding="utf-8").splitlines():
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        header = SECTION.match(line)
        if header:
            section = header.group(1)
            continue
        assignment = ASSIGNMENT.match(line)
        if assignment:
            keys.append((section, assignment.group(1)))
    return keys


def documented_keys(path):
    documented = {}
    section = ""
    for raw in path.read_text(encoding="utf-8").splitlines():
        if raw.startswith("## "):
            header = DOC_SECTION.match(raw.strip())
            section = header.group(1) if header else ""
            if "Top-level keys" in raw:
                section = ""
            continue
        row = DOC_ROW_KEY.match(raw.strip())
        if row and section:
            documented.setdefault(section, set()).add(row.group(1))
        elif row:
            documented.setdefault("", set()).add(row.group(1))
    return documented


def main():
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
    args = parser.parse_args()

    documented = documented_keys(args.doc)
    missing = []
    for section, key in template_keys(args.template):
        if key not in documented.get(section, set()):
            missing.append(f"{section + '.' if section else ''}{key}")

    if missing:
        for item in missing:
            print(
                f"check-config-docs: {item} ships in the template but is missing "
                f"from {args.doc.relative_to(root)}",
                file=sys.stderr,
            )
        print(
            "Add the key to its reference table (key, default, env equivalent, purpose).",
            file=sys.stderr,
        )
        return 1
    print("check-config-docs: every shipped config key is documented")
    return 0


if __name__ == "__main__":
    sys.exit(main())