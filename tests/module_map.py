#!/usr/bin/env python3
"""Map the Rust crate src trees as linked directories for onboarding.

Walks every member's src tree from the workspace Cargo.toml.
Prints Markdown to stdout. With --write, writes
docs/module-map.md as the last step. Requires Python 3.11+ (stdlib tomllib).
"""
# run_validation: skip
from __future__ import annotations

import argparse
import sys
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
OUT = ROOT / "docs" / "module-map.md"


def workspace_crates():
    workspace = tomllib.loads((ROOT / "Cargo.toml").read_text())["workspace"]
    excluded = {path for pattern in workspace.get("exclude", []) for path in ROOT.glob(pattern)}
    crates = []
    seen = set()
    for pattern in workspace["members"]:
        for member in sorted(ROOT.glob(pattern)):
            if member in excluded or member in seen:
                continue
            seen.add(member)
            manifest = tomllib.loads((member / "Cargo.toml").read_text())
            crates.append((manifest["package"]["name"], (member / "src").relative_to(ROOT).as_posix()))
    return crates


INTRO = """# Module map

Each workspace member links to its Rust sources, grouped by directory.
Start at the [node router](../crates/sessiondock/src/api/mod.rs) for HTTP handlers. Regenerate with `python3 tests/module_map.py --write`.
"""


def render() -> str:
    parts = [INTRO.rstrip(), ""]
    for title, rel in workspace_crates():
        parts.extend([f"## {title}", "", "| Directory | Rust sources |", "| --- | --- |"])
        files = {}
        for path in sorted((ROOT / rel).rglob("*.rs")):
            if path.is_file():
                files.setdefault(path.parent, []).append(path)
        for folder, paths in sorted(files.items()):
            directory = folder.relative_to(ROOT).as_posix()
            label = folder.relative_to(ROOT / rel).as_posix()
            sources = " · ".join(f"[`{path.name}`](../{directory}/{path.name})" for path in paths)
            parts.append(f"| [`{label}/`](../{directory}) | {sources} |")
        parts.append("")
    return "\n".join(parts).rstrip() + "\n"


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--write", action="store_true", help="write docs/module-map.md")
    args = parser.parse_args(argv)
    markdown = render()
    try:
        sys.stdout.write(markdown)
    except BrokenPipeError:
        return 0
    if args.write:
        OUT.write_text(markdown, encoding="utf-8")
    return 0


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except BrokenPipeError:
        raise SystemExit(0)
