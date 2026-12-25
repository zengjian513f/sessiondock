#!/usr/bin/env python3
"""Generate a categorized navigation index for current docs/*.md contracts.

Prints the index to stdout. With --write, also writes docs/README.md as
the last step. The generated README is excluded from the index.
"""
# run_validation: skip
from __future__ import annotations

import argparse
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
DOCS = ROOT / "docs"
OUT = DOCS / "README.md"
FENCE_RE = re.compile(r"^(\s{0,3})(`{3,}|~{3,})")
H1_RE = re.compile(r"^#\s+(.+?)\s*$")
LINK_RE = re.compile(r"!?\[([^\]]*)\]\([^)]*\)")
# Entries follow a reader's path within a topic. Keep published filenames stable.
GROUPS = {
    "入门与开发": "onboarding runbook-dev architecture glossary adding-a-cli delegation validation validation-suites",
    "操作会话与派发任务": "session-cli metadata cli-state conversation composer-input delivery-scope",
    "SDK 接入与交互": "native-sdk sdk-feature-audit sdk-ui sdkhost codex-commands quotas",
    "各来源的记录与协议": (
        "agy agy-sdk claude-sdk codebuddy codebuddy-sdk codex-names codex-sdk "
        "droid-sdk grok-metadata grok-sdk kiro kiro-sdk omp omp-sdk opencode opencode-sdk"
    ),
    "会话树与迁移": "session-move session-clone session-transport session-transfer-tool trash",
    "历史、文件与媒体": (
        "read-model native-input native-tags append-cache history-pages media "
        "media-pagination-design files external-links"
    ),
    "启动与绑定": (
        "lifecycle-integration lifecycle-http lifecycle-launcher lifecycle-service "
        "lifecycle-store lifecycle-binding host-launch-identity host-native-binding"
    ),
    "终端与进程": (
        "session-host terminal-identity terminal-ownership terminal-input host-output "
        "terminal-grid terminal-final-screen shell-env processes liveness process-links resource-agent"
    ),
    "服务与排障": "hub capabilities security-model bug-report diagnostics logging",
    "界面验收": "frontend-migration-surfaces nesting-regression-audit question-card-regression-audit",
    "构建与部署": (
        "release deployment network-topology deploy-hub deploy-macos deploy-windows "
        "replacement-checklist public-release"
    ),
    "接口与源码速查": "route-ledger environment error-codes module-map",
    "历史资料（按需查阅）": "history-incidents sdk-feature-history perf-methodology performance process-launch-audit",
}
INTRO = """# 文档索引

| 要做的事 | 从这里开始 | 需要核对时 |
| --- | --- | --- |
| 新建或接续会话 | [CLI 用法](session-cli.md) | [跨节点父子关系](session-cli.md#父子关系) · [HTTP 身份字段](metadata.md#创建时指定父会话) |
| 接入 SDK | [来源与协议](native-sdk.md) | [能力差异](sdk-feature-audit.md) · [公共界面](sdk-ui.md) |
| 查消息、历史或文件 | [读模型](read-model.md) | [分页](history-pages.md) · [附件与路径](files.md) |
| 定位故障 | [缺陷报告](bug-report.md) | [日志](logging.md) · [HTTP 接口](route-ledger.md) |
| 开发与交付 | [仓库规则](../AGENTS.md) · [开发手册](runbook-dev.md) | [选择验证](validation.md) · [部署](deployment.md) |

专题合同记录当前行为，[TODO](../TODO.md) 跟踪未完成工作。历史资料只供追溯。
新增或改名后更新 `tests/docs_index.py` 中的分组，运行 `python3 tests/docs_index.py --write`。
"""


def visible_lines(text: str):
    closing = None
    for line in text.splitlines():
        match = FENCE_RE.match(line)
        if match:
            marker = match.group(2)
            if closing is None:
                closing = (marker[0], len(marker))
                continue
            if marker[0] == closing[0] and len(marker) >= closing[1]:
                closing = None
                continue
        if closing is None:
            yield line


def plain(text: str) -> str:
    return LINK_RE.sub(r"\1", text)


def title_of(lines, fallback: str) -> str:
    for line in lines:
        match = H1_RE.match(line)
        if match:
            return plain(re.sub(r"\s+#+\s*$", "", match.group(1).strip()))
    return fallback


def render() -> str:
    docs = {path.stem: path for path in DOCS.glob("*.md") if path != OUT}
    parts = [INTRO.rstrip(), ""]
    for section, stems in GROUPS.items():
        parts.extend([f"## {section}", ""])
        for stem in stems.split():
            path = docs.pop(stem)
            title = title_of(visible_lines(path.read_text(encoding="utf-8")), stem)
            parts.append(f"- [{title}]({path.name})")
        parts.append("")
    if docs:
        raise ValueError("Add documents to GROUPS: " + ", ".join(sorted(docs)))
    return "\n".join(parts).rstrip() + "\n"


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--write", action="store_true", help="write docs/README.md")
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
