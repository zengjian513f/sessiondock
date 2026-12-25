#!/usr/bin/env python3
"""Environment tables from node/Hub configuration, plus runtime socket settings."""
# run_validation: skip
from __future__ import annotations

import argparse
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
CONFIG = ROOT / "crates/sessiondock/src/config.rs"
HUB_CONFIG = ROOT / "crates/sessiondock/src/hub_config.rs"
DOCS, OUT = ROOT / "docs", ROOT / "docs" / "environment.md"
OCC = re.compile(r'(?:env::var(?:_os)?|root)\(\s*"(SESSIONDOCK_[A-Z0-9_]+)"')
INTRO = """# Environment variables

The tables summarize settings read by [the node](../crates/sessiondock/src/config.rs)
and [the Hub](../crates/sessiondock/src/hub_config.rs). See [session roots](read-model.md#读取目录与默认值)
for discovery under `HOME` and explicit opt-outs. Settings are optional individually.
The [node listener](hub.md) needs bind, token, node ID and peer networks together.
[Bug reports](bug-report.md) need both directory and repository.
The Hub needs `SESSIONDOCK_HUB_NODES` when `HOME` is unset.

Regenerate with `python3 tests/env_reference.py --write`.
"""

def section(text, begin, end):
    start = text.find(begin)
    stop = text.find(end, start + len(begin)) if start >= 0 else -1
    return "" if start < 0 or stop < 0 else text[start:stop]

def config_fields(body):
    found, docs = {}, []
    for line in body.splitlines():
        stripped = line.strip()
        if stripped.startswith("///"):
            docs.append(stripped[3:].strip())
            continue
        match = re.match(r"pub\s+(\w+)\s*:\s*(.+?)\s*,?\s*$", stripped)
        if match:
            found[match.group(1)] = " ".join(docs)
        if stripped and not stripped.startswith("///"):
            docs = []
    return found

def occurrences(from_env):
    matches, rows, seen = list(OCC.finditer(from_env)), [], set()
    for index, match in enumerate(matches):
        var = match.group(1)
        if var in seen:
            continue
        seen.add(var)
        start = from_env.rfind("\n", 0, match.start()) + 1
        # An assignment can wrap before its env::var call (for example cache_dir).
        preceding = from_env[:start].rstrip()
        if re.search(r"config\.\w+\s*=\s*$", preceding):
            start = preceding.rfind("\n") + 1
        end = matches[index + 1].start() if index + 1 < len(matches) else len(from_env)
        window = from_env[start:end]
        # Native roots are bound as local variables before SessionRoots is built.
        binding = re.search(r'let (\w+) = (?:match env::var_os|root)\("' + re.escape(var) + r'"', window)
        cfg = re.search(r"config\.((?:pools\.|roots\.)?\w+)", window)
        if binding and var.endswith("_ROOT"):
            field = "roots." + binding.group(1)
            if field == "roots.kiro":
                field = "kiro_native_root"
        elif cfg:
            field = cfg.group(1)
        else:
            raise ValueError(f"Cannot locate configuration field for {var}")
        rows.append((var, field, match.group(0).startswith("root")))
    return rows

def collect():
    return rows_of(CONFIG.read_text(encoding="utf-8"), "pub struct Config")

def collect_hub():
    return rows_of(HUB_CONFIG.read_text(encoding="utf-8"), "pub struct HubConfig")

def rows_of(src, struct):
    from_env = section(src, "pub fn from_env", "\n    pub fn validate")
    notes = config_fields(section(src, struct, "\n}"))
    pools = config_fields(section(src, "pub struct Pools", "\n}"))
    notes.update({f"pools.{name}": value for name, value in pools.items()})
    occ = occurrences(from_env)
    docs = {var: [] for var, *_ in occ}
    for path in sorted(DOCS.glob("*.md")):
        if path.name not in {
            OUT.name, "error-codes.md", "history-incidents.md", "sdk-feature-history.md",
            "performance.md", "perf-methodology.md", "process-launch-audit.md",
        }:
            text = path.read_text(encoding="utf-8")
            for var in docs:
                if var in text:
                    docs[var].append(path.name)
    rows = []
    for var, field, uses_root in occ:
        doc = notes.get(field, "")
        if struct == "pub struct Config":
            doc = {
                "audit_dir": "Directory for browser diagnostics JSONL",
                "bug_report_dir": "Directory for bug-report bundles",
                "bind": "Loopback address, default `127.0.0.1:8741`",
                "web_dir": "Asset directory, default `web`",
            }.get(field, doc)
        parts = [doc.split(". ")[0].rstrip(".")] if doc else []
        if field.startswith("roots.") or field == "kiro_native_root":
            if var == "SESSIONDOCK_KIRO_PROJECTION_ROOT":
                parts = ["Defaults to `kiro-catalog` under the private state directory"]
            else:
                optional = field == "kiro_native_root" or not uses_root
                parts = ["Empty disables discovery" if optional else "Nonempty when set",
                         "missing directory allowed"]
        elif uses_root:
            parts.append("must point to an existing directory")
        rows.append({
            "var": var, "field": field,
            "validation": ", ".join(parts) or "—",
            "docs": ", ".join(f"[{n}]({n})" for n in docs[var]),
            "doc_files": docs[var],
        })
    return rows

def table(rows):
    lines = ["| Variable | Field | Configuration notes | Docs |",
             "| --- | --- | --- | --- |"]
    for row in rows:
        cells = [f"`{row['var']}`", f"`{row['field']}`", row["validation"], row["docs"] or "—"]
        lines.append("| " + " | ".join(c.replace("|", "\\|") for c in cells) + " |")
    return lines

def render(rows, hub_rows):
    lines = [INTRO.rstrip(), "", "## Node service (`sessiondock`, `Config::from_env`)", ""]
    lines += table(rows)
    lines += ["", "## Hub (`sessiondock-hub`, `HubConfig::from_env`)", ""]
    lines += table(hub_rows)
    lines += ["", "## Optional browser integrations (node and Hub)", "",
              "Read by `integrations.rs`; an unset or empty URL disables the integration.", "",
              "| Variable | Default | Behavior |", "| --- | --- | --- |",
              "| `SESSIONDOCK_LABDESK_URL` | unset | Research panel API and deep-link base; see [metadata](metadata.md). |",
              "| `SESSIONDOCK_FILEDOCK_URL` | unset | External directory browser base; builtin single-file reads remain available; see [files](files.md). |", ""]
    lines += ["", "## Resource collector runtime", "",
              "These settings are read by `runtime/process_links.rs` and the shared",
              "`process-links` client. They do not start or configure the collector service.", "",
              "| Variable | Default / precedence | Behavior |",
              "| --- | --- | --- |",
              "| `SESSIONDOCK_RESOURCE_AGENT_SOCKET` | Overrides `RESOURCE_AGENT_SOCKET` | Node-specific Unix socket path; used when process discovery is configured and the path exists. |",
              "| `RESOURCE_AGENT_SOCKET` | `/run/resource-agent/agent.sock` | Shared client socket path when no SessionDock override is set. |", "",
              "With a synthetic proc root, the adapter does not contact the default",
              "production collector unless one of these paths is explicitly configured.",
              "An unavailable collector retains the polling attribution path; see",
              "[process links](process-links.md#independent-linux-service).",
              "", "## Cleanup counts", "",
              "Read by `cleanup.rs` in both binaries; see [Hub cleanup counts](hub.md#定期清扫计数).", "",
              "| Variable | Default | Behavior |",
              "| --- | --- | --- |",
              "| `SESSIONDOCK_CLEANUP_INTERVAL_SECS` | `10800` | Delay between numeric cleanup summaries; positive seconds, other values use the default. No candidate-list persistence. |",
              "", "## Server log", "",
              "Read once by `log.rs` in both binaries; see [logging](logging.md).", "",
              "| Variable | Default | Behavior |",
              "| --- | --- | --- |",
              "| `SESSIONDOCK_LOG_REQUESTS` | `errors` | `all`: one line per `/api` request; `errors`: only 5xx answers and requests of 2 s or more; `off`: none. Any other value is `errors`. |"]
    return "\n".join(lines).rstrip() + "\n"

def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--write", action="store_true", help="write docs/environment.md")
    parser.add_argument("--check", action="store_true", help="exit 1 if undocumented")
    args = parser.parse_args(argv)
    rows, hub_rows = collect(), collect_hub()
    missing = [row["var"] for row in rows + hub_rows if not row["doc_files"]]
    if args.check:
        for var in missing:
            print(f"used in config.rs/hub_config.rs but mentioned in no docs/*.md: {var}")
        code = 1 if missing else 0
    else:
        try:
            sys.stdout.write(render(rows, hub_rows))
        except BrokenPipeError:
            return 0
        code = 0
    if args.write:
        OUT.write_text(render(rows, hub_rows), encoding="utf-8")
    return code

if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except BrokenPipeError:
        raise SystemExit(0)
