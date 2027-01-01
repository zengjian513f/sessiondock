#!/usr/bin/env python3
"""Synthetic rich-tool contract over HTTP plus Chromium rendering checks.

Build the server first. All JSONL and summary files are generated in one new
temporary directory. No native home discovery, actual tool command execution,
media registration, production HTTP, or paid model invocation is permitted.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
from pathlib import Path
import random
import tempfile

from history_fixtures import BINARY, Corpus, claude_row, codex_row, encoded, get_json, isolated_server
from http_fixtures import api


def tool_cases():
    patch = ("*** Begin Patch\n*** Add File: new.rs\n+new file\n*** Update File: old.rs\n"
             "*** Move to: moved.rs\n@@\n-old value\n+new value\n*** Delete File: gone.rs\n-old\n*** End Patch")
    cases = [
        ("Bash", {"command": "/usr/bin/zsh -lc 'printf synthetic'"}),
        ("functions.exec_command", {"cmd": ["bash", "-lc", "rg synthetic src"]}),
        ("functions.exec", 'text(await tools.exec_command({cmd: "one"})); text(await tools.exec_command({"cmd": "two"}));'),
        ("Read", {"file_path": "src/read.rs", "offset": 12, "limit": 20}),
        ("Grep", {"pattern": "needle", "glob": "*.rs"}),
        ("Glob", {"pattern": "src/**/*.rs"}),
        ("WebFetch", {"url": "https://example.test/synthetic"}),
        ("WebSearch", {"query": "synthetic tool fixture"}),
        ("Agent", {"description": "Pure fixture review", "subagent_type": "reviewer"}),
        ("TodoWrite", {"todos": [{"subject": "Inspect"}, {"content": "Test"}, {"subject": "Report"}]}),
        ("functions.update_plan", {"plan": [{"step": "read"}, {"step": "test"}]}),
        ("functions.exec", 'tools.update_plan({plan:[{step:"read"},{step:"test"}]});'),
        ("functions.exec", 'tools.one({}); tools.two({}); tools.one({});'),
        ("unknown_named_tool", {"z": "first", "a": False, "r": 4, "b": "last", "extra": "omitted"}),
        ("Write", {"file_path": "created.rs", "content": "one\r\ntwo\u2028"}),
        ("Edit", {"file_path": "edited.rs", "old_string": "old value\nkeep", "new_string": "new value\nkeep"}),
        ("MultiEdit", {"path": "multi.rs", "edits": [{"old_string": "a", "new_string": "b"}, {}, None]}),
        ("functions.apply_patch", patch),
        ("functions.exec", "text(await tools.apply_patch(" + json.dumps(patch) + "));"),
        ("AskUserQuestion", {"questions": {"header": "Select", "question": "Which fixture?", "multiple": True,
                                         "options": ["A", {"label": "B", "description": "second"}, None]}}),
        ("AskUserQuestion", {"questions": []}),  # Invalid questions fall back to a normal tool.
    ]
    # Deterministic line-diff corpus checks tie breaks, grouping, EOF and popular
    # line autojunk against difflib, not merely superficial + / - counts.
    rng = random.Random(711)
    alphabet = ["a", "b", "c", "", "中文", "++++", "---"]
    for index in range(64):
        before = [rng.choice(alphabet) for _ in range(rng.randrange(0, 55))]
        after = before.copy()
        for _ in range(rng.randrange(1, 8)):
            position = rng.randrange(len(after) + 1)
            after[position:position + rng.randrange(0, 5)] = [rng.choice(alphabet) for _ in range(rng.randrange(0, 5))]
        cases.append(("Edit", {"path": f"random-{index}.txt", "old_string": "\n".join(before), "new_string": "\n".join(after)}))
    popular = ["same"] * 220
    changed = popular.copy()
    changed[110] = "changed"
    cases.append(("Edit", {"path": "autojunk.txt", "old_string": "\n".join(popular), "new_string": "\n".join(changed)}))
    return cases


def build_corpus(root):
    corpus = Corpus(root)
    for source in ("claude", "codex", "grok"):
        (root / source).mkdir()
    cases = tool_cases()
    sid = "claude-tools"
    rows = [claude_row(sid, "user", "u", None, "Synthetic rich tools")]
    parent = "u"
    for index, (name, arguments) in enumerate(cases):
        uid = f"a{index}"
        rows.append(claude_row(sid, "assistant", uid, parent,
            [{"type": "tool_use", "id": f"c{index}", "name": name, "input": arguments}]))
        parent = uid
        if name == "AskUserQuestion" and arguments["questions"]:
            uid = f"r{index}"
            rows.append(claude_row(sid, "user", uid, parent, [{"type": "tool_result", "tool_use_id": f"c{index}",
                "is_error": True, "content": "The user doesn't want to proceed with this tool use. fixture"}]))
            parent = uid
    rows.append(claude_row(sid, "assistant", "final", parent, "Synthetic tools complete"))
    corpus.put(sid, "claude", rows, [])

    sid = "codex-tools"
    rows = [codex_row("session_meta", {"id": sid, "cwd": "/synthetic/tools", "timestamp": "2026-09-11T10:00:00Z"}),
            codex_row("response_item", {"type": "message", "role": "user", "turn_id": "turn-tools",
                                       "content": [{"type": "input_text", "text": "Synthetic rich tools"}]})]
    for index, (name, arguments) in enumerate(cases):
        rows.append(codex_row("response_item", {"type": "function_call", "name": name,
                    "arguments": json.dumps(arguments, ensure_ascii=False), "call_id": f"c{index}", "turn_id": "turn-tools"}))
        if name == "AskUserQuestion" and arguments["questions"]:
            rows.append(codex_row("response_item", {"type": "function_call_output", "call_id": f"c{index}", "turn_id": "turn-tools",
                        "output": {"answers": {"first": {"answers": ["A", " ", "B"]}, "empty": {"answers": []}, "third": " C "}}}))
    rows.append(codex_row("response_item", {"type": "function_call_output", "call_id": "large",
        "turn_id": "turn-tools", "output": "仅全文可见" + "测试行\n" * 900 + "工具末行"}))
    for index, result in enumerate([
        [{"type": "text", "text": "Script completed\nOutput:\n" + json.dumps({"output": "actual command failed", "exit_code": 2, "wall_time_seconds": .25})},
         {"type": "text", "text": "extra wrapper tail"}],
        {"output": "business JSON, not command envelope"},
        {"text": "plain object text"},
        "Output:\n" + json.dumps({"output": "still running", "session_id": 42, "wall_time_seconds": 1}),
    ]):
        rows.append(codex_row("response_item", {"type": "function_call_output", "call_id": f"out{index}", "turn_id": "turn-tools", "output": result}))
    rows.append(codex_row("response_item", {"type": "message", "role": "assistant", "phase": "final_answer", "turn_id": "turn-tools",
                "content": [{"type": "output_text", "text": "Synthetic tools complete"}]}))
    corpus.put(sid, "codex", rows, [])

    sid = "grok-tools"
    path = root / "grok/project-tools" / sid
    path.mkdir(parents=True)
    rows = [{"type": "user", "content": "Synthetic rich tools", "prompt_index": 1}]
    for index, (name, arguments) in enumerate(cases):
        rows.append({"type": "assistant", "content": "", "tool_calls": [{"id": f"c{index}", "name": name, "arguments": json.dumps(arguments, ensure_ascii=False)}]})
    rows.append({"type": "tool_result", "tool_call_id": "c0", "content": "synthetic shell output"})
    rows.append({"type": "assistant", "content": "Synthetic tools complete"})
    (path / "chat_history.jsonl").write_bytes(b"".join(encoded(row) for row in rows))
    (path / "summary.json").write_text(json.dumps({"info": {"id": sid, "name": "Synthetic rich tools", "cwd": "/synthetic/tools"}}))
    corpus.paths[sid] = path
    return corpus


def uid(corpus, source):
    return source + ":" + hashlib.sha1(str(corpus.paths[source + "-tools"]).encode()).hexdigest()[:16]


def verify(corpus, base, opener):
    listed = get_json(opener, base, "/api/sessions?force=1")
    assert len(listed["sessions"]) == 3
    for source in ("claude", "codex", "grok"):
        response = api(opener, base, uid(corpus, source))
        messages = response["messages"]
        assert response["meta"].get("supported", True) is not False
        tools = [row for row in messages if row["role"] == "tool"]
        assert any(row.get("summary") == "$ printf synthetic" for row in tools)
        assert any(row.get("summary") == "z=first a=False r=4 b=last" for row in tools)
        files = [change for row in tools for change in row.get("changes") or []]
        assert any(change.get("new_path") == "moved.rs" for change in files)
        assert len(files) >= 74
        assert all(not row.get("changes_unavailable_reason") for row in tools)
        if source == "codex":
            assert any(row["text"] == "actual command failed" and row.get("error") and row.get("duration_s") == .25 for row in messages)
            assert any(row["role"] == "answer" and row["text"] == "A、B\nC" for row in messages)
        print(f"PASS {source}: {len(messages)} messages, {len(files)} rich file changes")


def browser_check(corpus, base, screenshots=None):
    from playwright.sync_api import expect, sync_playwright

    with sync_playwright() as playwright:
        launch = {"headless": True}
        if os.environ.get("PLAYWRIGHT_CHROMIUM_EXECUTABLE"):
            launch["executable_path"] = os.environ["PLAYWRIGHT_CHROMIUM_EXECUTABLE"]
        browser = playwright.chromium.launch(**launch)
        try:
            context = browser.new_context(viewport={"width": 1280, "height": 900}, service_workers="block")
            context.route("**/*", lambda route: route.continue_() if route.request.url.startswith(base + "/") else route.abort())
            page = context.new_page()
            def expand_tool_process():
                # Both frontends lazily create the nested tool group only after
                # the outer completed-turn process has been opened.
                outer = page.locator('#msgs > .turn-process.folded > .turn-toolbar .fold-toggle')
                while count := outer.count():
                    outer.first.click()
                    expect(outer).to_have_count(count - 1)
                expect(page.locator('#msgs .turn-process-body > .grp').first).to_be_visible()
                inner = page.locator('#msgs .grp.folded > .group-preview > .fold-toggle')
                while count := inner.count():
                    inner.first.click()
                    expect(inner).to_have_count(count - 1)

            errors = []
            page.on("pageerror", lambda error: errors.append(str(error)))
            page.goto(base, wait_until="networkidle")
            for source in ("claude", "codex", "grok"):
                page.locator(f'#side .item[data-uid="{uid(corpus, source)}"]').click()
                expect(page.locator("#msgs")).to_contain_text("Synthetic tools complete")
                expand_tool_process()
                expect(page.locator("#msgs")).to_contain_text("z=first a=False r=4 b=last")
                expect(page.locator("#msgs .file-change-card").first).to_be_visible()
                expect(page.locator("#msgs")).to_contain_text("old.rs → moved.rs")
                card = page.locator("#msgs .file-change-card").filter(has_text="edited.rs").first
                expect(card).to_contain_text("片段")
                if source == 'codex':
                    expect(card).not_to_contain_text("new value")
                    output = page.locator('#msgs .tool-entry').filter(has_text='工具末行').first
                    expect(output).not_to_contain_text('仅全文可见')
                    tail = output.locator('.tool-out').text_content()
                    assert 4092 <= len(tail.encode()) <= 4096 and '�' not in tail
                    if screenshots:
                        output.scroll_into_view_if_needed()
                        page.screenshot(path=str(screenshots/'history-tail.png'))
                    output.get_by_text('展开全文', exact=True).click()
                    expect(output).to_contain_text('仅全文可见')
                    output.get_by_text('收起', exact=True).click()
                    expect(output).not_to_contain_text('仅全文可见')
                    card.locator('.file-diff-load').click()
                expect(card).to_contain_text("new value")
                card.locator('[data-diff-view="split"]').click()
                expect(card.locator('[data-diff-view="split"]')).to_have_attribute("aria-pressed", "true")
                expect(page.locator("#a-term")).to_be_visible()
                expect(page.locator("#a-term")).to_have_attribute("aria-disabled", "true")
                expect(page.locator("#migration-read-error")).to_have_count(0)
                if screenshots:
                    card.scroll_into_view_if_needed()
                    page.screenshot(path=str(screenshots / f"{source}-1280-light.png"), full_page=True)
                print(f"PASS Chromium {source}: existing legacy diff cards and split view")
            page.set_viewport_size({"width": 390, "height": 844})
            page.emulate_media(color_scheme='dark')
            page.locator(f'#side .item[data-uid="{uid(corpus, "codex")}"]').click()
            expand_tool_process()
            card = page.locator("#msgs .file-change-card").filter(has_text="edited.rs").first
            expect(card.locator('.file-change-toolbar')).not_to_be_visible()
            card.scroll_into_view_if_needed()
            if screenshots: page.screenshot(path=str(screenshots/'history-mobile.png'))
            card.locator('.file-diff-load').click()
            expect(card).to_contain_text("new value")
            if screenshots: page.screenshot(path=str(screenshots/'history-mobile-open.png'))
            page.locator('.mobile-back').click()
            page.emulate_media(color_scheme='light')
            # Crossing the breakpoint intentionally opens the mobile list;
            # enter detail using its normal visible session navigation.
            page.locator(f'#side .item[data-uid="{uid(corpus, "grok")}"]').click()
            expand_tool_process()
            expect(page.locator("#msgs .file-change-card").first).to_be_visible()
            if screenshots:
                page.locator("#msgs .file-change-card").first.scroll_into_view_if_needed()
                page.screenshot(path=str(screenshots / "grok-390-light.png"), full_page=True)
            expect(page.locator("#a-term")).to_be_visible()
            assert not errors, errors
            context.close()
        finally:
            browser.close()


def oversize_browser(root, binary):
    """A separate fixture checks an intentional bounded-display delta from Python."""
    from playwright.sync_api import expect, sync_playwright

    root.mkdir()
    for source in ("claude", "codex", "grok"):
        (root / source).mkdir()
    corpus = Corpus(root)
    content = "OVERSIZE START " + "x" * (512 * 1024) + " OVERSIZE END"
    corpus.put("codex-tools", "codex", [
        codex_row("session_meta", {"id":"codex-tools", "cwd":"/synthetic/oversize"}),
        codex_row("response_item", {"type":"message", "role":"user", "turn_id":"oversize", "content":"Synthetic oversize"}),
        codex_row("response_item", {"type":"function_call", "name":"Write", "call_id":"oversize", "turn_id":"oversize",
                                    "arguments":{"file_path":"oversize.txt", "content":content}}),
        codex_row("response_item", {"type":"message", "role":"assistant", "phase":"final_answer", "turn_id":"oversize", "content":"Oversize fixture complete"}),
    ], [])
    with isolated_server(corpus, binary) as (base, opener), sync_playwright() as playwright:
        messages = api(opener, base, uid(corpus, "codex"))["messages"]
        tool = next(row for row in messages if row["role"] == "tool")
        assert "512 KiB" in tool["changes_unavailable_reason"]
        assert tool["changes"] is None and json.loads(tool["text"])["content"] == content
        launch = {"headless": True}
        if os.environ.get("PLAYWRIGHT_CHROMIUM_EXECUTABLE"):
            launch["executable_path"] = os.environ["PLAYWRIGHT_CHROMIUM_EXECUTABLE"]
        browser = playwright.chromium.launch(**launch)
        try:
            context = browser.new_context(viewport={"width":1280, "height":900}, service_workers="block")
            context.route("**/*", lambda route: route.continue_() if route.request.url.startswith(base + "/") else route.abort())
            page = context.new_page()
            errors = []
            page.on("pageerror", lambda error: errors.append(str(error)))
            page.goto(base, wait_until="networkidle")
            page.locator(f'#side .item[data-uid="{uid(corpus, "codex")}"]').click()
            expect(page.locator("#msgs")).to_contain_text("Oversize fixture complete")
            for toggle in page.locator('#msgs .turn-process.folded .fold-toggle').all():
                toggle.click()
            # A tool group also has its own ordinary disclosure button.
            for toggle in page.locator('#msgs .grp.folded .fold-toggle').all():
                toggle.click()
            expect(page.locator("#msgs .tool-change-warning")).to_be_visible()
            expect(page.locator("#msgs .tool-change-warning")).to_contain_text("512 KiB")
            entry = page.locator("#msgs .tool-entry").filter(has=page.locator(".tool-change-warning"))
            entry.locator(".tool-toggle").click()
            expect(entry.locator(".tool-args")).to_be_visible()
            assert json.loads(entry.locator(".tool-args").text_content())["content"] == content
            page.set_viewport_size({"width":390, "height":844})
            page.locator(f'#side .item[data-uid="{uid(corpus, "codex")}"]').click()
            for toggle in page.locator('#msgs .turn-process.folded .fold-toggle').all():
                toggle.click()
            for toggle in page.locator('#msgs .grp.folded .fold-toggle').all():
                toggle.click()
            expect(page.locator("#msgs .tool-change-warning")).to_be_visible()
            assert not errors, errors
            context.close()
            print("PASS Chromium oversize: visible budget warning and exact complete raw arguments; desktop and mobile")
        finally:
            browser.close()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=BINARY)
    parser.add_argument("--screenshots", type=Path)
    args = parser.parse_args()
    if args.screenshots: args.screenshots.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="sessiondock-tool-parity-") as temporary:
        corpus = build_corpus(Path(temporary))
        with isolated_server(corpus, args.binary) as (base, opener):
            verify(corpus, base, opener)
            browser_check(corpus, base, args.screenshots)
        oversize_browser(Path(temporary) / "oversize-fixture", args.binary)


if __name__ == "__main__":
    main()
