#!/usr/bin/env python3
"""Free Chromium check of advanced native history through the unchanged legacy UI.

Requires a prebuilt Rust server and Python Playwright/Chromium. All transcripts
are generated in temporary directories by history_fixtures; no real CLI state or
paid commands are accessed. No frontend private method is used to switch views.
"""


import argparse
import json
import os
from pathlib import Path
import tempfile
from datetime import datetime, timezone

from playwright.sync_api import expect, sync_playwright

from history_fixtures import batch35_meta, batch35_agent_meta, BINARY, build_corpus, claude_row, codex_message, encoded, get_json, isolated_server


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=BINARY)
    parser.add_argument("--screenshots", type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="sessiondock-history-browser-") as temporary:
        corpus = build_corpus(Path(temporary))
        # BUG-20260922-092750-387c1c: Claude 2.1.278 repeats the paste id
        # on both tags. Bodies are literal, including protocol-looking text.
        paste = lambda ident, text: f'<pasted_content id="{ident}">\n{text}\n</pasted_content id="{ident}">'
        paste_cases = [
            ("\n\n" + paste("a202", "Pasted needle 正文") + "\n", "Pasted needle 正文"),
            ("before " + paste("b", "  indented\n    body  ") + " after " + paste("c", "second"),
             "before   indented\n    body   after second"),
            (paste("d", "<system-reminder>literal user paste</system-reminder>"),
             "<system-reminder>literal user paste</system-reminder>"),
            ('<pasted_content id="x">unclosed', '<pasted_content id="x">unclosed'),
            ('<pasted_content id="x">mismatch</pasted_content id="y">',
             '<pasted_content id="x">mismatch</pasted_content id="y">'),
            ('discuss <unknown>literal</unknown>', 'discuss <unknown>literal</unknown>'),
        ]
        paste_rows = []
        parent = None
        for index, (raw, _) in enumerate(paste_cases):
            uid = f"paste-{index}"
            content = raw if index == 0 else [{"type": "text", "text": raw}]
            paste_rows.append(claude_row("claude-pasted", "user", uid, parent, content))
            parent = uid
        assistant_paste = paste("assistant", "assistant literal envelope")
        paste_rows.append(claude_row("claude-pasted", "assistant", "paste-answer", parent, assistant_paste))
        corpus.put("claude-pasted", "claude", paste_rows, [])
        # BUG-20260928-143324-af9aac: Claude 2.1.283 writes its transcript at
        # startup, before any prompt; the row keeps the new-session label.
        fresh = "4f0c2a91-5d3e-4b7a-9c61-2e8d7f0a3b15"
        corpus.put(fresh, "claude", [
            {"type": "last-prompt", "leafUuid": "fresh-hook", "sessionId": fresh},
            {"type": "mode", "mode": "normal", "sessionId": fresh},
            {"type": "attachment", "uuid": "fresh-hook", "parentUuid": None, "isSidechain": False,
             "attachment": {"type": "hook_success", "hookName": "SessionStart:startup"},
             "timestamp": "2026-09-11T10:00:00.000Z", "cwd": "/synthetic/history", "sessionId": fresh},
            {"type": "system", "subtype": "informational", "content": "Fresh startup notice", "isMeta": False,
             "uuid": "fresh-note", "parentUuid": "fresh-hook", "isSidechain": False, "level": "notice",
             "timestamp": "2026-09-11T10:00:01.000Z", "cwd": "/synthetic/history", "sessionId": fresh},
        ], [])
        # BUG-20260928-151831-4bbf09: a prompt queued while a tool runs is
        # written beside the rejected tool result, but the continuation that
        # answers it carries the prompt's promptId. It was accepted, not cut.
        queued = "claude-queued"
        now = lambda: datetime.now(timezone.utc).isoformat()
        running = claude_row(queued, "assistant", "q-a0", "q-u0", timestamp=now())
        running["message"] = {"role": "assistant", "stop_reason": "tool_use", "content": [
            {"type": "tool_use", "id": "toolu_queued", "name": "Bash",
             "input": {"command": "synthetic; never executed"}}]}
        corpus.put(queued, "claude", [
            claude_row(queued, "user", "q-u0", None, "Claude queued base question", promptId="p-old"),
            running,
        ], [])
        # Codex rotates a physical rollout but keeps the same native thread id.
        old_meta = batch35_meta("codex-rotation", "2026-09-11T08:00:00Z")
        old_meta["ordinal"] = 10
        old_meta["payload"]["synthetic_padding"] = "x" * 8000
        old_rows = [old_meta, codex_message("user", "Rotation inherited question", 11),
                    codex_message("assistant", "Rotation inherited answer", 12)]
        old = corpus.put("rotation-old", "codex", old_rows, [])
        cut = old.stat().st_size
        with old.open("ab") as stream:
            stream.write(encoded(codex_message("assistant", "Rotation excluded old tail", 13)))
        new_meta = batch35_meta("codex-rotation", "2026-09-11T09:00:00Z",
                               history_base={"thread_id": "codex-rotation", "end_byte_offset": cut,
                                             "end_ordinal_exclusive": 13})
        new_meta["ordinal"] = 13
        corpus.put("rotation-new", "codex", [new_meta, codex_message("user", "Rotation continued question", 14)], [])
        corpus.put("rotation-agent", "codex", [batch35_agent_meta("rotation-agent", "codex-rotation"),
                   codex_message("assistant", "Rotation attached agent answer", 15)], [])
        # Codex 0.159: history_base.thread_id is an immutable rollout UUID.
        # A fork of a reverted thread inherits the rotated file, not whichever
        # version currently represents that stable thread in the sidebar.
        native_sid = "00000000-0000-7000-8000-000000000001"
        middle_id = "00000000-0000-7000-8000-000000000002"
        latest_id = "00000000-0000-7000-8000-000000000003"
        fork_sid = "00000000-0000-7000-8000-000000000004"

        def native_file(key, sid, rollout, hour, rows, archived=False):
            path = corpus.put(key, "codex", rows, [])
            directory = corpus.root / "codex" / ("archived_sessions" if archived else "sessions")
            directory.mkdir(exist_ok=True)
            suffix = "" if sid == rollout else "_" + rollout
            renamed = directory / f"rollout-2026-09-11T{hour:02d}-00-00-{sid}{suffix}.jsonl"
            path.rename(renamed)
            corpus.paths[key] = renamed
            return renamed

        meta = batch35_meta(native_sid, "2026-09-11T06:00:00Z")
        meta["ordinal"] = 10
        original = native_file("native-original", native_sid, native_sid, 6, [meta,
            codex_message("user", "Native physical inherited question", 11),
            codex_message("assistant", "Native physical inherited answer", 12)], archived=True)
        first_cut = original.stat().st_size
        with original.open("ab") as stream:
            stream.write(encoded(codex_message("assistant", "Native discarded old tail", 13)))
        recovery = corpus.root / "codex/tmp/enospc-recovery.fixture" / original.name
        recovery.parent.mkdir(parents=True)
        recovery.write_bytes(encoded(meta) + encoded(codex_message("user", "ScratchRecoveryNeedle", 11)))
        meta = batch35_meta(native_sid, "2026-09-11T07:00:00Z", history_base={
            "thread_id": native_sid, "end_byte_offset": first_cut, "end_ordinal_exclusive": 13})
        meta["ordinal"] = 13
        middle = native_file("native-middle", native_sid, middle_id, 7, [meta,
            codex_message("user", "Native middle question", 14),
            codex_message("assistant", "Native middle answer NativeMiddleAnswerNeedle", 15)])
        middle_cut = middle.stat().st_size
        meta = batch35_meta(native_sid, "2026-09-11T08:00:00Z", history_base={
            "thread_id": middle_id, "end_byte_offset": middle_cut, "end_ordinal_exclusive": 16})
        meta["ordinal"] = 16
        native_file("native-latest", native_sid, latest_id, 8, [meta,
            codex_message("user", "Native latest version only", 17)])
        meta = batch35_meta(fork_sid, "2026-09-11T09:00:00Z", forked_from_id=native_sid,
            history_base={"thread_id": middle_id, "end_byte_offset": middle_cut,
                          "end_ordinal_exclusive": 16})
        meta["ordinal"] = 16
        native_file("native-fork", fork_sid, fork_sid, 9, [meta,
            codex_message("user", "Native fork of reverted thread", 17)])
        # Owners share a name prefix and one contains a dot. Their files and
        # sidecar directories must remain distinct filesystem entries, and a
        # sidecar without an owner file must stay unlisted.
        def claude_owner_transcript(sid, question, answer):
            corpus.put(sid, "claude", [
                claude_row(sid, "user", "u0", None, question),
                claude_row(sid, "assistant", "a0", "u0", answer),
            ], [question, answer])

        def claude_sidecar(owner, agent, question, answer, description):
            path = corpus.paths[owner].with_suffix("") / "subagents" / f"agent-{agent}.jsonl"
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(b"".join(encoded(row) for row in [
                claude_row(owner, "user", f"{agent}-u", None, question, isSidechain=True, agentId=agent),
                claude_row(owner, "assistant", f"{agent}-a", f"{agent}-u", answer, isSidechain=True, agentId=agent),
            ]))
            path.with_suffix(".meta.json").write_text(json.dumps({
                "description": description, "agentType": "reviewer"}, ensure_ascii=False))
            corpus.paths[agent] = path

        claude_owner_transcript("stem", "Stem owner question", "Stem owner answer")
        claude_owner_transcript("stem-more", "Stem-more owner question", "Stem-more owner answer")
        claude_owner_transcript("stem.extra", "Stem.extra owner question", "Stem.extra owner answer")
        claude_sidecar("stem", "stem-child-one", "Stem child one question", "Stem child one answer", "Stem child one")
        claude_sidecar("stem", "stem-child-two", "Stem child two question", "Stem child two answer", "Stem child two")
        claude_sidecar("stem-more", "stem-more-child", "Stem-more child question", "Stem-more child answer", "Stem-more child")
        claude_sidecar("stem.extra", "stem-jsonl-child", "Stem dot jsonl child question", "Stem dot jsonl child answer", "Stem dot jsonl child")
        ghost = corpus.root / "claude/project-history/unindexed-owner/subagents/agent-ghost.jsonl"
        ghost.parent.mkdir(parents=True)
        ghost.write_bytes(b"".join(encoded(row) for row in [
            claude_row("unindexed-owner", "user", "ghost-u", None, "Ghost sidecar question", isSidechain=True, agentId="ghost"),
            claude_row("unindexed-owner", "assistant", "ghost-a", "ghost-u", "Ghost sidecar must stay unlisted", isSidechain=True, agentId="ghost"),
        ]))
        ghost.with_suffix(".meta.json").write_text(json.dumps({
            "description": "Ghost child title", "agentType": "reviewer"}, ensure_ascii=False))

        # Track 2 zero-warning native records:
        # 1. Codex item_completed (Extension/image_gen.generation) + retained_context/verified_answer
        png_1x1 = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg=="
        codex_clean = "codex-clean-warnings"
        corpus.put(codex_clean, "codex", [
            batch35_meta(codex_clean, "2026-09-11T09:00:00.000Z"),
            {"type": "event_msg", "timestamp": "2026-09-11T09:00:01.000Z",
             "payload": {"type": "task_started", "turn_id": "t-clean-1"}},
            {"type": "response_item", "timestamp": "2026-09-11T09:00:01.500Z",
             "payload": {"type": "message", "role": "user", "turn_id": "t-clean-1",
                         "content": [{"type": "input_text", "text": "Generate a tiny icon and confirm"}]}},
            {"type": "event_msg", "timestamp": "2026-09-11T09:00:02.000Z",
             "payload": {"type": "item_completed", "turn_id": "t-clean-1",
                         "item": {"id": "ig-1", "type": "Extension", "kind": "image_gen.generation",
                                  "status": "completed", "result": png_1x1}}},
            {"type": "response_item", "timestamp": "2026-09-11T09:00:03.000Z",
             "payload": {"type": "message", "role": "assistant", "phase": "final_answer", "turn_id": "t-clean-1",
                         "content": [{"type": "output_text", "text": "Generated icon ready."}]}},
            {"type": "event_msg", "timestamp": "2026-09-11T09:00:04.000Z",
             "payload": {"type": "task_complete", "turn_id": "t-clean-1", "duration_ms": 12}},
            {"type": "retained_context", "timestamp": "2026-09-11T09:05:00.000Z",
             "payload": {"type": "verified_answer", "turn_id": "t-clean-1", "call_id": "call-va-1",
                         "questions": [{"question": "Proceed with migration?",
                                        "answer": "Yes, run zero-warning check"}]}},
        ], [])
        # 2. Claude session_cron_carry attachment
        claude_cron = "claude-cron-carry"
        corpus.put(claude_cron, "claude", [
            claude_row(claude_cron, "user", "cron-u0", None, "Keep nightly cron carried"),
            claude_row(claude_cron, "assistant", "cron-a0", "cron-u0", "Claude cron carry answer"),
            {"type": "attachment", "uuid": "cron-carry-1", "parentUuid": "cron-a0",
             "isSidechain": False, "timestamp": "2026-09-11T10:05:00.000Z",
             "cwd": "/synthetic/history", "sessionId": claude_cron,
             "attachment": {
                 "type": "session_cron_carry",
                 "wakeup": None,
                 "ended": ["old-cron-task"],
                 "tasks": [{
                     "id": "carry-cron-1",
                     "prompt": "Check nightly status",
                     "cron": "*/15 * * * *",
                     "recurring": True,
                     "createdAt": 1789120800000,
                 }],
             }},
        ], [])
        # 3. CodeBuddy session-meta native fork identity
        cb_root = corpus.root / "codebuddy"
        cb_path = cb_root / "synthetic-history" / "cb-session-meta.jsonl"
        cb_path.parent.mkdir(parents=True, exist_ok=True)
        cb_path.write_bytes(b"".join(encoded(row) for row in [
            {"type": "message", "id": "cb-u0", "parentId": None, "sessionId": "cb-parent-old",
             "cwd": "/synthetic/history", "timestamp": "2026-09-11T10:00:00.000Z", "role": "user",
             "content": [{"type": "input_text", "text": "CodeBuddy session-meta question"}]},
            {"type": "message", "id": "cb-a0", "parentId": "cb-u0", "sessionId": "cb-parent-old",
             "cwd": "/synthetic/history", "timestamp": "2026-09-11T10:00:01.000Z", "role": "assistant",
             "content": [{"type": "output_text", "text": "CodeBuddy session-meta answer"}],
             "providerData": {"model": "gpt-6.1-sol"}},
            {"type": "session-meta", "sessionId": "cb-session-meta",
             "cwd": "/synthetic/history", "timestamp": "2026-09-11T10:00:02.000Z",
             "forkedFrom": "cb-parent-old"},
        ]))
        with isolated_server(corpus, args.binary, extra_env={"SESSIONDOCK_CODEBUDDY_ROOT": str(cb_root)}) as (base, opener), sync_playwright() as playwright:
            launch = {"headless": True}
            if os.environ.get("PLAYWRIGHT_CHROMIUM_EXECUTABLE"):
                launch["executable_path"] = os.environ["PLAYWRIGHT_CHROMIUM_EXECUTABLE"]
            browser = playwright.chromium.launch(**launch)
            try:
                context = browser.new_context(viewport={"width": 1280, "height": 900}, service_workers="block")
                context.route("**/*", lambda route: route.continue_()
                              if route.request.url.startswith(base + "/") else route.abort())
                # Observe actual SSE traffic, including reset, without invoking
                # application methods or replacing the production transport.
                context.add_init_script("""(() => {
                  window.__historyEvents = [];
                  const Native = window.EventSource;
                  window.EventSource = class extends Native {
                    constructor(url, options) {
                      super(url, options);
                      this.addEventListener('message', event => {
                        try { window.__historyEvents.push({url: String(url), data: JSON.parse(event.data)}); }
                        catch {}
                        if (window.__historyEvents.length > 200) window.__historyEvents.shift();
                      });
                    }
                  };
                })();""")
                page = context.new_page()
                errors, requests = [], []
                page.on("pageerror", lambda error: errors.append(str(error)))
                page.on("request", lambda request: requests.append(request.url))
                response = page.goto(base, wait_until="networkidle")
                assert response.status == 200
                expect(page.locator("#backend-notice")).to_be_hidden()  # no standing banner

                def select(sid, text):
                    page.locator(f'#side .item[data-uid="{corpus.uid(sid)}"]').click()
                    expect(page.locator("#msgs")).to_contain_text(text)
                    expect(page.locator("#a-term")).to_be_visible()
                    # This private read-only fixture has no terminal service.
                    # Keep the reason discoverable on a focusable unavailable control.
                    expect(page.locator("#a-term")).to_have_attribute("aria-disabled", "true")
                    expect(page.locator("#a-term")).not_to_have_attribute("disabled", "")
                    expect(page.locator("#migration-read-error")).to_have_count(0)

                def agent(sid, text):
                    page.locator("#a-view-switch").click()
                    page.locator(f'#session-view-menu button[data-agent="{sid}"]').click()
                    expect(page.locator("#msgs")).to_contain_text(text)
                    expect(page.locator("#a-term")).to_be_visible()
                    expect(page.locator("#a-term")).to_have_attribute("aria-disabled", "true")
                    expect(page.locator("#a-term")).not_to_have_attribute("disabled", "")

                fresh_item = page.locator(f'#side .item[data-uid="{corpus.uid(fresh)}"]')
                expect(fresh_item.locator(".t")).to_have_text("新建 Claude 会话")
                select(fresh, "Fresh startup notice")
                expect(page.locator(".dtitle h2")).to_contain_text("新建 Claude 会话")
                expect(page.locator(".dtitle h2")).not_to_contain_text(fresh[:8])
                select("rotation-new", "Rotation continued question")
                expect(page.locator('.dtitle h2 span').last).to_have_text('Rotation inherited question')
                expect(page.locator("#msgs")).to_contain_text("Rotation inherited question")
                expect(page.locator("#msgs")).to_contain_text("Rotation inherited answer")
                expect(page.locator("#msgs")).not_to_contain_text("Rotation excluded old tail")
                rows = get_json(opener, base, "/api/sessions")["sessions"]
                rotated = next(row for row in rows if row["uid"] == corpus.uid("rotation-new"))
                assert rotated["supported"] and {a["id"] for a in rotated["agent_items"]} == {"rotation-agent"}
                agent("rotation-agent", "Rotation attached agent answer")
                # One native thread is one list entry: the older generation
                # names its successor and stays readable by uid only.
                previous = next(row for row in rows if row["uid"] == corpus.uid("rotation-old"))
                assert previous["continued_in"] == corpus.uid("rotation-new"), previous
                expect(page.locator(f'#side .item[data-uid="{corpus.uid("rotation-old")}"]')).to_have_count(0)
                old_wire = get_json(opener, base, "/api/messages/" + corpus.uid("rotation-old"))
                assert any("Rotation excluded old tail" in m.get("text", "") for m in old_wire["messages"])
                select("rotation-new", "Rotation continued question")
                with corpus.paths["rotation-new"].open("ab") as stream:
                    stream.write(encoded(codex_message("assistant", "Rotation live appended answer", 15)))
                expect(page.locator("#msgs")).to_contain_text("Rotation live appended answer", timeout=15000)
                # An unrelated duplicate is still a real conflict; removing it
                # restores the explicit continuation without touching transcripts.
                duplicate = corpus.put("rotation-conflict", "codex", [
                    batch35_meta("codex-rotation", "2026-09-11T07:00:00Z"),
                    codex_message("user", "Unrelated duplicate")], [])
                page.reload(wait_until="networkidle")
                page.locator(f'#side .item[data-uid="{corpus.uid("rotation-new")}"]').click()
                # A fresh page has no cached conversation: its read error is
                # in the body; an already loaded view uses the retained banner.
                expect(page.locator("#detail")).to_contain_text("父线程 ID 在已配置索引中存在歧义", timeout=15000)
                duplicate.unlink()
                page.reload(wait_until="networkidle")
                select("rotation-new", "Rotation live appended answer")
                next_meta = batch35_meta("codex-rotation", "2026-09-11T10:00:00Z",
                    history_base={"thread_id": "codex-rotation", "end_ordinal_exclusive": 16,
                                  "end_byte_offset": corpus.paths["rotation-new"].stat().st_size})
                next_meta["ordinal"] = 16
                corpus.put("rotation-next", "codex", [next_meta,
                    codex_message("user", "Rotation second continuation", 17)], [])
                page.reload(wait_until="networkidle")
                select("rotation-next", "Rotation second continuation")
                expect(page.locator(f'#side .item[data-uid="{corpus.uid("rotation-new")}"]')).to_have_count(0)
                expect(page.locator(f'#side .item[data-uid="{corpus.uid("rotation-old")}"]')).to_have_count(0)
                expect(page.locator("#msgs")).to_contain_text("Rotation inherited answer")
                expect(page.locator("#msgs")).to_contain_text("Rotation live appended answer")
                expect(page.locator("#msgs")).not_to_contain_text("Rotation excluded old tail")
                print("PASS Codex same-ID rollout rotation: one list row, inherited prefix, excluded old tail, agent ownership, live append, titles, duplicate conflict and recovery")
                select("native-latest", "Native latest version only")
                expect(page.locator('.dtitle h2 span').last).to_have_text('Native physical inherited question')
                expect(page.locator("#msgs")).to_contain_text("Native physical inherited answer")
                expect(page.locator("#msgs")).to_contain_text("Native middle answer")
                expect(page.locator("#msgs")).not_to_contain_text("Native discarded old tail")
                for key in ("native-original", "native-middle"):
                    expect(page.locator(f'#side .item[data-uid="{corpus.uid(key)}"]')).to_have_count(0)
                expect(page.locator('#side .item').filter(has_text="ScratchRecoveryNeedle")).to_have_count(0)
                assert not get_json(opener, base, "/api/search?q=ScratchRecoveryNeedle")["results"]
                select("native-fork", "Native fork of reverted thread")
                expect(page.locator("#msgs")).to_contain_text("Native physical inherited answer")
                expect(page.locator("#msgs")).to_contain_text("Native middle answer")
                expect(page.locator("#msgs")).not_to_contain_text("Native latest version only")
                expect(page.locator("#msgs")).not_to_contain_text("Native discarded old tail")
                hits = get_json(opener, base, "/api/search?q=Native%20middle%20answer")["results"]
                assert any(hit["uid"] == corpus.uid("native-fork") for hit in hits), hits
                # Missing and ambiguous immutable IDs fail consistently in the
                # list and open, then recover without editing any transcript.
                hidden = corpus.root / "saved-native-middle.jsonl"
                middle.rename(hidden)
                page.reload(wait_until="networkidle")
                page.locator(f'#side .item[data-uid="{corpus.uid("native-fork")}"]').click()
                expect(page.locator("#detail")).to_contain_text("父线程不在已配置索引中", timeout=15000)
                hidden.rename(middle)
                duplicate = original.parent / middle.name
                duplicate.write_bytes(middle.read_bytes())
                page.reload(wait_until="networkidle")
                page.locator(f'#side .item[data-uid="{corpus.uid("native-fork")}"]').click()
                expect(page.locator("#detail")).to_contain_text("父线程 ID 在已配置索引中存在歧义", timeout=15000)
                duplicate.unlink()
                page.reload(wait_until="networkidle")
                select("native-fork", "Native fork of reverted thread")
                expect(page.locator("#msgs")).to_contain_text("Native middle answer")
                print("PASS Codex immutable rollout IDs: three versions, archived dependency, fork of revert, search, missing/duplicate dependency and recovery")
                # Several versions of one native thread remain after its
                # original vanishes, along with a worker and its review agent.
                worker_sid = "00000000-0000-7000-8000-000000000010"
                review_sid = "00000000-0000-7000-8000-000000000011"
                worker = batch35_agent_meta(worker_sid, native_sid)
                corpus.put("native-worker", "codex", [worker,
                    codex_message("assistant", "Native worker answer")], [])
                review = batch35_meta(review_sid, thread_source="guardian_review",
                    parent_thread_id=worker_sid, source={"subagent": {"other": "guardian"}})
                review["payload"]["session_id"] = native_sid
                corpus.put("native-review", "codex", [review,
                    codex_message("assistant", "Native guardian answer")], [])
                corpus.put("same-title-independent", "codex", [
                    batch35_meta("same-title-independent"),
                    codex_message("user", "Native middle question"),
                    codex_message("assistant", "Independent same-title answer")], [])
                original.rename(hidden)
                page.reload(wait_until="networkidle")
                latest_uid = corpus.uid("native-latest")
                latest_row = page.locator(f'#side .item[data-uid="{latest_uid}"]:not(.agent)')
                expect(latest_row.locator(".t")).to_have_text("Native middle question")
                for key in ("native-middle", "native-worker", "native-review"):
                    expect(page.locator(f'#side .item[data-uid="{corpus.uid(key)}"]')).to_have_count(0)
                select("same-title-independent", "Independent same-title answer")
                expect(page.locator("#a-fork-chain")).to_have_count(0)
                fork_row = page.locator(f'#side .item[data-uid="{corpus.uid("native-fork")}"]')
                fork_row.click()
                missing_initial = "Codex 最早的历史文件不在已配置索引中"
                expect(page.locator("#detail")).to_contain_text(missing_initial)
                latest_row.locator(".t").click()
                expect(page.locator("#detail")).to_contain_text(missing_initial)
                latest_row.locator(".nest-caret").click()
                for sid, answer in ((worker_sid, "Native worker answer"),
                                    (review_sid, "Native guardian answer")):
                    page.locator(f'#side .item.agent[data-owner="{latest_uid}"][data-agent="{sid}"]').click()
                    expect(page.locator("#msgs")).to_contain_text(answer)
                review_usage = f"{base}/api/codex-sdk/recorded-usage?uid={latest_uid}&agent={review_sid}"
                usage = page.request.get(review_usage)
                assert usage.status == 501 and "子代理只提供历史视图" in usage.json()["error"]
                if args.screenshots:
                    args.screenshots.mkdir(parents=True, exist_ok=True)
                    page.screenshot(path=args.screenshots / "codex-rollout-desktop.png")
                    mobile = browser.new_context(viewport={"width": 390, "height": 900},
                        color_scheme="dark", service_workers="block")
                    mobile.route("**/*", lambda route: route.continue_()
                                 if route.request.url.startswith(base + "/") else route.abort())
                    mobile.add_init_script('localStorage.setItem("sessiondock.theme", JSON.stringify("dark"))')
                    try:
                        narrow = mobile.new_page()
                        narrow.goto(base, wait_until="networkidle")
                        mobile_row = narrow.locator(f'#side .item[data-uid="{latest_uid}"]:not(.agent)')
                        mobile_row.locator(".nest-caret").click()
                        review_row = narrow.locator(f'#side .item.agent[data-agent="{review_sid}"]')
                        expect(review_row).to_be_visible()
                        narrow.screenshot(path=args.screenshots / "codex-rollout-mobile.png")
                        review_row.click()
                        expect(narrow.locator("#msgs")).to_contain_text("Native guardian answer")
                    finally:
                        mobile.close()
                hidden.rename(original)
                page.reload(wait_until="networkidle")
                select("native-latest", "Native physical inherited answer")
                assert page.request.get(review_usage).ok
                print("PASS Codex missing initial rollout: one thread, true fork preserved, same-title independent session, attached worker/review, history recovers")
                # Before-first-prompt rewind: a physical generation starts over
                # without inheriting any of the thread's previous history.
                reset_id = "00000000-0000-7000-8000-000000000005"
                reset_meta = batch35_meta(native_sid, "2026-09-11T10:00:00Z")
                reset = native_file("native-empty", native_sid, reset_id, 10, [reset_meta])
                page.reload(wait_until="networkidle")
                page.locator(f'#side .item[data-uid="{corpus.uid("native-empty")}"]').click()
                expect(page.locator('#msgs')).to_be_visible()
                expect(page.locator('#msgs .msg')).to_have_count(0)
                expect(page.locator('.dtitle h2 span').last).to_have_text('Native physical inherited question')
                for key in ('native-original', 'native-middle', 'native-latest'):
                    expect(page.locator(f'#side .item[data-uid="{corpus.uid(key)}"]')).to_have_count(0)
                # A nonzero reset is still an ordinary duplicate, not evidence
                # of a physical generation; recovering it needs no restart.
                reset_meta['ordinal'] = 1
                reset.write_bytes(encoded(reset_meta))
                page.reload(wait_until='networkidle')
                expect(page.locator(f'#side .item[data-uid="{corpus.uid("native-latest")}"]')).to_be_visible()
                reset_meta['ordinal'] = 0
                reset.write_bytes(encoded(reset_meta) + encoded(codex_message('user', 'After empty rewind', 1)))
                page.reload(wait_until='networkidle')
                select('native-empty', 'After empty rewind')
                expect(page.locator('.dtitle h2 span').last).to_have_text('Native physical inherited question')
                expect(page.locator('#msgs')).not_to_contain_text('Native physical inherited')
                meta = batch35_meta(native_sid, '2026-09-11T11:00:00Z', history_base={
                    'thread_id': reset_id, 'end_byte_offset': reset.stat().st_size, 'end_ordinal_exclusive': 2})
                meta['ordinal'] = 2
                native_file('native-after-empty', native_sid,
                    '00000000-0000-7000-8000-000000000006', 11,
                    [meta, codex_message('user', 'Inherited reset prefix only', 3)])
                page.reload(wait_until='networkidle')
                select('native-after-empty', 'Inherited reset prefix only')
                expect(page.locator('#msgs')).to_contain_text('After empty rewind')
                expect(page.locator('#msgs')).not_to_contain_text('Native physical inherited')
                hits = get_json(opener, base, '/api/search?q=Native%20middle%20answer')['results']
                assert not any(hit['uid'] == corpus.uid('native-after-empty') for hit in hits), hits
                select('native-fork', 'Native fork of reverted thread')
                expect(page.locator('#msgs')).to_contain_text('Native middle answer')
                print('PASS Codex empty reset: no inherited history, nonzero conflict/recovery, continuation/search, older fork preserved')
                # BUG-20261019-074243-f51db5: reverting a fork inside its
                # inherited prefix writes another version of the same thread,
                # with a shorter cut of the same ancestor (not a second fork).
                middle_rows = middle.read_bytes().splitlines(keepends=True)
                shorter_cut = len(b''.join(middle_rows[:2]))
                rewind_meta = batch35_meta(fork_sid, '2026-09-11T12:00:00Z', forked_from_id=native_sid,
                    history_base={'thread_id': middle_id, 'end_byte_offset': shorter_cut,
                                  'end_ordinal_exclusive': 15})
                rewind_meta['ordinal'] = 15
                native_file('native-fork-rewind', fork_sid,
                    '00000000-0000-7000-8000-000000000007', 12,
                    [rewind_meta, codex_message('user', 'Fork inherited prefix rewind', 16)])
                page.reload(wait_until='networkidle')
                select('native-fork-rewind', 'Fork inherited prefix rewind')
                expect(page.locator('#msgs')).to_contain_text('Native physical inherited answer')
                expect(page.locator('#msgs')).to_contain_text('Native middle question')
                expect(page.locator('#msgs')).not_to_contain_text('Native middle answer')
                expect(page.locator(f'#side .item[data-uid="{corpus.uid("native-fork")}"]')).to_have_count(0)
                rows = get_json(opener, base, '/api/sessions')['sessions']
                previous = next(row for row in rows if row['uid'] == corpus.uid('native-fork'))
                assert previous['continued_in'] == corpus.uid('native-fork-rewind'), previous
                hits = get_json(opener, base, '/api/search?q=NativeMiddleAnswerNeedle')['results']
                assert not any(hit['uid'] == corpus.uid('native-fork-rewind') for hit in hits), hits
                old_wire = get_json(opener, base, '/api/messages/' + corpus.uid('native-fork'))
                assert any('Native middle answer' in m.get('text', '') for m in old_wire['messages'])
                print('PASS Codex inherited prefix rewind: one branch, latest continuation, shorter history/search, immutable old version')
                select("claude-pasted", "Pasted needle 正文")
                # Assert the wire result too: a renderer-only fix is insufficient.
                wire = get_json(opener, base, "/api/messages/" + corpus.uid("claude-pasted"))
                users = [m["text"].strip() for m in wire["messages"] if m.get("role") == "user"]
                assert users == [expected for _, expected in paste_cases], users
                assert wire["meta"]["title"] == "Pasted needle 正文"
                expect(page.locator("#msgs")).not_to_contain_text('<pasted_content id="a202">')
                expect(page.locator("#msgs")).to_contain_text("literal user paste")
                expect(page.locator("#msgs")).to_contain_text(assistant_paste)
                page.wait_for_function("_es && _es.readyState === EventSource.OPEN")
                with corpus.paths["claude-pasted"].open("ab") as stream:
                    stream.write(encoded(claude_row("claude-pasted", "user", "paste-live", "paste-answer", paste("live", "Live pasted 正文"))))
                expect(page.locator("#msgs")).to_contain_text("Live pasted 正文", timeout=10000)
                expect(page.locator("#msgs")).not_to_contain_text('<pasted_content id="live">')
                matches = get_json(opener, base, "/api/search?q=Pasted%20needle")
                assert any("Pasted needle" in hit.get("snippet", "") for hit in matches["results"]), matches
                assert not get_json(opener, base, "/api/search?q=a202")["results"]
                listed = get_json(opener, base, "/api/sessions")["sessions"]
                assert next(row for row in listed if row["uid"] == corpus.uid("claude-pasted"))["title"] == "Pasted needle 正文"
                print("PASS Claude paste envelopes: wire, list title, search, browser, live append, literal bodies and malformed tags")

                select("claude-branch", "Claude selected answer")
                expect(page.locator("#msgs")).not_to_contain_text("Claude discarded completed")
                agent("claude-agent-one", "Claude agent answer")
                expect(page.locator("#msgs")).not_to_contain_text("Claude selected answer")
                agent("", "Claude selected answer")
                expect(page.locator("#msgs")).not_to_contain_text("Claude agent answer")
                # The server's cached main/agent views already exist. Refresh
                # only a sibling sidecar. Shared SSE must update the displayed
                # menu without a list refresh/reload or a leaf-byte change.
                page.wait_for_function("_es && _es.readyState === EventSource.OPEN")
                corpus.paths["claude-agent-one"].with_suffix(".meta.json").write_text(json.dumps({
                    "description": "Renamed synthetic Claude child", "agentType": "reviewer"}))
                expect(page.locator("#msgs")).to_contain_text("Claude selected answer")
                page.locator("#a-view-switch").click()
                renamed_agent = page.locator('#session-view-menu button[data-agent="claude-agent-one"]')
                expect(renamed_agent).to_contain_text("Renamed synthetic Claude child")
                if not renamed_agent.is_visible():
                    page.locator("#a-view-switch").click()
                expect(renamed_agent).to_be_visible()
                renamed_agent.click()
                expect(page.locator("#msgs")).to_contain_text("Claude agent answer")
                agent("", "Claude selected answer")

                # Several Claude owners with confusable paths. Open each owner
                # and each sidecar from the sidebar and the view menu; a child
                # stays on its own owner, and the ownerless sidecar stays out.
                owner_groups = (
                    ("stem", "Stem owner question", "Stem owner answer", (
                        ("stem-child-one", "Stem child one", "Stem child one answer"),
                        ("stem-child-two", "Stem child two", "Stem child two answer"),
                    )),
                    ("stem-more", "Stem-more owner question", "Stem-more owner answer", (
                        ("stem-more-child", "Stem-more child", "Stem-more child answer"),
                    )),
                    ("stem.extra", "Stem.extra owner question", "Stem.extra owner answer", (
                        ("stem-jsonl-child", "Stem dot jsonl child", "Stem dot jsonl child answer"),
                    )),
                )
                needles = ["Ghost sidecar must stay unlisted"]
                for _sid, _question, answer, agents in owner_groups:
                    needles.append(answer)
                    needles.extend(text for _agent, _title, text in agents)

                def only(text):
                    expect(page.locator("#msgs")).to_contain_text(text)
                    for other in needles:
                        if other != text:
                            expect(page.locator("#msgs")).not_to_contain_text(other)
                    expect(page.locator("#a-term")).to_be_visible()
                    expect(page.locator("#a-term")).to_have_attribute("aria-disabled", "true")
                    expect(page.locator("#migration-read-error")).to_have_count(0)

                listed = get_json(opener, base, "/api/sessions")["sessions"]
                by_uid = {row["uid"]: row for row in listed}
                assert all(row.get("title") != "Ghost child title" for row in listed)
                assert all(item.get("id") != "ghost" and item.get("title") != "Ghost child title"
                           and "agent-ghost" not in item.get("path", "")
                           for row in listed for item in row.get("agent_items") or [])
                if page.evaluate('S.childMode') == 'hidden':
                    page.locator("#nest-flat").click()
                    page.wait_for_function("S.childMode === 'shown' && S.sessions.some(s => (s.agent_items || []).length)")
                expect(page.locator("#side")).not_to_contain_text("Ghost child title")
                for sid, question, answer, agents in owner_groups:
                    row = by_uid[corpus.uid(sid)]
                    assert row["path"] == str(corpus.paths[sid])
                    assert {item["id"]: item["path"] for item in row["agent_items"]} == {
                        agent: str(corpus.paths[agent]) for agent, _title, _text in agents}
                    select(sid, answer)
                    expect(page.locator(".dtitle h2")).to_contain_text(question)
                    only(answer)
                    owner_uid = corpus.uid(sid)
                    for agent_id, title, text in agents:
                        side = page.locator(
                            f'#side .item.agent[data-owner="{owner_uid}"][data-agent="{agent_id}"]')
                        expect(side).to_have_count(1)
                        expect(page.locator(f'#side .item.agent[data-agent="{agent_id}"]')).to_have_count(1)
                        expect(side.locator(".t")).to_have_text(title)
                        side.locator(".t").click()
                        expect(page.locator(".dtitle h2")).to_contain_text(title)
                        only(text)
                    page.locator("#a-view-switch").click()
                    shown = page.locator("#session-view-menu button[data-agent]").evaluate_all(
                        "nodes => nodes.map(node => node.dataset.agent)")
                    assert shown[0] == "" and "ghost" not in shown and len(shown) == 1 + len(agents) and set(
                        shown[1:]) == {agent_id for agent_id, _title, _text in agents}, shown
                    for agent_id, title, text in agents:
                        if page.locator("#session-view-menu").is_hidden():
                            page.locator("#a-view-switch").click()
                        page.locator(f'#session-view-menu button[data-agent="{agent_id}"]').click()
                        expect(page.locator(".dtitle h2")).to_contain_text(title)
                        only(text)
                    page.locator("#a-view-switch").click()
                    page.locator('#session-view-menu button[data-agent=""]').click()
                    expect(page.locator(".dtitle h2")).to_contain_text(question)
                    only(answer)
                print("PASS Claude sidecar owners: prefix and nested-suffix paths stay apart, ownerless sidecar stays unlisted")

                select("claude-compact", "Claude post compact answer")
                expect(page.locator("#msgs")).to_contain_text("Claude selected answer")
                expect(page.locator("#msgs")).to_contain_text("已压缩")
                expect(page.locator("#msgs")).not_to_contain_text("INTERNAL COMPACT SUMMARY")
                expect(page.locator("#msgs")).not_to_contain_text("Claude discarded completed")
                select("claude-current-compact", "Claude post compact answer")
                expect(page.locator("#msgs")).to_contain_text("已压缩")
                select("claude-abandoned", "Claude replacement answer")
                expect(page.locator("#msgs")).to_contain_text("Claude fast Esc input")
                expect(page.locator("#msgs")).to_contain_text("已中断")

                # The queued prompt stays a live input: no interrupt badge, and
                # the turn keeps working after the native cancel record.
                select(queued, "Claude queued base question")
                page.wait_for_function("_es && _es.readyState === EventSource.OPEN")
                activity = "cache.get(viewKey(S.sel, S.agent))?.activity?.state"
                page.wait_for_function(f"{activity} === 'working'")
                rejected = [{"type": "tool_result", "tool_use_id": "toolu_queued", "is_error": True,
                             "content": "The user doesn't want to proceed with this tool use."}]
                with corpus.paths[queued].open("ab") as stream:
                    stream.write(encoded({"type": "queue-operation", "operation": "dequeue", "sessionId": queued}))
                    stream.write(encoded(claude_row(queued, "user", "q-u1", "q-a0", "Claude queued follow-up",
                                                    promptId="p-new", promptSource="queued",
                                                    origin={"kind": "human"}, timestamp=now())))
                    stream.write(encoded(claude_row(queued, "attachment", "q-hook", "q-u1", timestamp=now(),
                                                    attachment={"type": "hook_success"})))
                    stream.write(encoded(claude_row(queued, "user", "q-tr", "q-a0", rejected,
                                                    promptId="p-new", timestamp=now())))
                    stream.write(encoded(claude_row(queued, "user", "q-int", "q-tr",
                                                    [{"type": "text", "text": "[Request interrupted by user for tool use]"}],
                                                    promptId="p-new", interruptedMessageId="msg_queued",
                                                    timestamp=now())))
                    progress = claude_row(queued, "assistant", "q-a1", "q-int", "Claude queued continuation",
                                          timestamp=now())
                    progress["message"]["stop_reason"] = "tool_use"
                    stream.write(encoded(progress))
                expect(page.locator("#msgs")).to_contain_text("Claude queued continuation", timeout=10000)
                expect(page.locator("#msgs")).to_contain_text("Claude queued follow-up")
                expect(page.locator("#msgs .native-interrupted")).to_have_count(0)
                expect(page.locator("#msgs")).not_to_contain_text("已中断")
                page.wait_for_function(f"{activity} === 'working'")
                with corpus.paths[queued].open("ab") as stream:
                    stream.write(encoded(claude_row(queued, "assistant", "q-a2", "q-a1", "Claude queued final answer",
                                                    timestamp=now())))
                    stream.write(encoded(claude_row(queued, "system", "q-done", "q-a2", subtype="turn_duration",
                                                    durationMs=1200, timestamp=now())))
                expect(page.locator("#msgs")).to_contain_text("Claude queued final answer", timeout=10000)
                page.wait_for_function(f"{activity} === 'idle'")
                # A fresh full read reaches the same timeline as the appends.
                page.reload(wait_until="networkidle")
                select(queued, "Claude queued final answer")
                expect(page.locator("#msgs")).to_contain_text("Claude queued follow-up")
                expect(page.locator("#msgs .native-interrupted")).to_have_count(0)
                assert page.evaluate(activity) == "idle"

                # A last-prompt append retracts a completed branch. A proper SSE
                # reset must replace the already rendered timeline, not append.
                select("claude-branch", "Claude selected answer")
                page.wait_for_function("_es && _es.readyState === EventSource.OPEN")
                page.evaluate("window.__historyEvents = []")
                with corpus.paths["claude-branch"].open("ab") as stream:
                    stream.write(encoded(claude_row("claude-branch", "user", "new-u", "a0", "Claude browser new branch")))
                    stream.write(encoded(claude_row("claude-branch", "assistant", "new-a", "new-u", "Claude browser new answer")))
                expect(page.locator("#msgs")).to_contain_text("Claude browser new answer", timeout=10000)
                with corpus.paths["claude-branch"].open("ab") as stream:
                    stream.write(encoded({"type": "last-prompt", "leafUuid": "a0"}))
                expect(page.locator("#msgs")).not_to_contain_text("Claude browser new answer", timeout=10000)
                expect(page.locator("#msgs")).to_contain_text("Claude selected answer")
                page.wait_for_function("window.__historyEvents.some(e => e.data.reset === true)")

                select("codex-grandchild", "Codex nested fork answer")
                expect(page.locator("#msgs")).to_contain_text("Codex parent prefix OLD")
                expect(page.locator("#msgs")).not_to_contain_text("Codex discarded parent tail")
                page.locator("#a-fork-chain").click()
                expect(page.locator("#fork-chain-menu .chain-open")).to_have_count(2)
                page.locator(f'#fork-chain-menu .chain-row[data-uid="{corpus.uid("codex-parent")}"] .chain-open').click()
                expect(page.locator("#msgs")).to_contain_text("Codex discarded parent tail")
                expect(page.locator("#msgs")).not_to_contain_text("Codex fork answer")
                # The parent's own menu lists its branch so the reader can go
                # back the way they came.
                expect(page.locator("#a-fork-chain")).to_have_attribute("title", "子会话")
                page.locator("#a-fork-chain").click()
                expect(page.locator("#fork-chain-menu .chain-open")).to_have_count(1)
                page.locator(f'#fork-chain-menu .chain-row[data-uid="{corpus.uid("codex-fork")}"] .chain-open').click()
                expect(page.locator("#msgs")).to_contain_text("Codex fork answer")
                expect(page.locator("#msgs")).not_to_contain_text("Codex discarded parent tail")
                page.locator("#a-fork-chain").click()
                expect(page.locator("#fork-chain-menu .chain-open")).to_have_count(2)
                page.locator(f'#fork-chain-menu .chain-row[data-uid="{corpus.uid("codex-parent")}"] .chain-open').click()
                expect(page.locator("#msgs")).to_contain_text("Codex discarded parent tail")
                agent("codex-agent", "Synthetic codex-agent answer")
                expect(page.locator("#msgs")).not_to_contain_text("Codex parent prefix OLD")
                agent("codex-nested-agent", "Synthetic codex-nested-agent answer")
                expect(page.locator("#msgs")).not_to_contain_text("Synthetic codex-agent answer")
                agent("", "Codex parent prefix OLD")

                select("codex-fork", "Codex fork answer")
                expect(page.locator("#a-view-switch")).to_have_count(0)
                page.wait_for_function("_es && _es.readyState === EventSource.OPEN")
                page.evaluate("window.__historyEvents = []")
                parent = corpus.paths["codex-parent"]
                original = parent.read_bytes()
                changed = original.replace(b"Codex parent prefix OLD", b"Codex parent prefix NEW")
                assert len(changed) == len(original) and changed != original
                parent.write_bytes(changed)
                expect(page.locator("#msgs")).to_contain_text("Codex parent prefix NEW", timeout=10000)
                expect(page.locator("#msgs")).not_to_contain_text("Codex parent prefix OLD")
                expect(page.locator("#msgs")).not_to_contain_text("Codex discarded parent tail")
                page.wait_for_function("window.__historyEvents.some(e => e.data.reset === true)")
                with corpus.paths["codex-fork"].open("ab") as stream:
                    stream.write(encoded(codex_message("assistant", "Codex browser leaf append", 3)))
                expect(page.locator("#msgs")).to_contain_text("Codex browser leaf append", timeout=10000)
                assert page.locator("#msgs").inner_text().count("Codex parent prefix NEW") == 1
                assert page.locator("#msgs").inner_text().count("Codex browser leaf append") == 1
                expect(page.locator("#migration-read-error")).to_have_count(0)

                # The cached inherited transcript must still be correct after
                # leaving the view and using the ordinary sidebar to return.
                select("claude-branch", "Claude selected answer")
                select("codex-fork", "Codex browser leaf append")
                expect(page.locator("#msgs")).to_contain_text("Codex parent prefix NEW")

                # Track 2 zero-warning native records: Codex image_gen + retained_context
                # activity timestamp, Claude session_cron_carry, and CodeBuddy session-meta.
                listed = get_json(opener, base, "/api/sessions")["sessions"]
                by_uid = {row["uid"]: row for row in listed}
                codex_row = by_uid[corpus.uid(codex_clean)]
                assert codex_row["updated"] == "2026-09-11T09:05:00.000Z", codex_row
                assert not codex_row.get("migration_warnings"), codex_row
                select(codex_clean, "Generated icon ready.")
                expect(page.locator("#msgs")).to_contain_text("Proceed with migration?")
                expect(page.locator("#msgs")).to_contain_text("Yes, run zero-warning check")
                img = page.locator("#msgs img").first
                expect(img).to_be_visible()
                page.wait_for_function("() => { const i = document.querySelector('#msgs img'); return i && i.complete && i.naturalWidth > 0; }")
                codex_wire = get_json(opener, base, "/api/messages/" + corpus.uid(codex_clean))
                assert not codex_wire["meta"].get("migration_warnings"), codex_wire["meta"]
                assert any(m.get("role") == "event" and m.get("event_kind") == "generated_image" and m.get("media")
                           for m in codex_wire["messages"]), codex_wire["messages"]
                assert any(m.get("role") == "answer" and "Yes, run zero-warning check" in m.get("text", "")
                           for m in codex_wire["messages"]), codex_wire["messages"]
                page.wait_for_function("_es && _es.readyState === EventSource.OPEN")
                with corpus.paths[codex_clean].open("ab") as stream:
                    stream.write(encoded({
                        "type": "retained_context", "timestamp": "2026-09-11T09:06:30.000Z",
                        "payload": {"type": "verified_answer", "turn_id": "t-clean-1", "call_id": "call-va-2",
                                    "questions": [{"question": "Live append check?",
                                                   "answer": "Confirmed live append"}]},
                    }))
                # Two trailing verified_answer items fold into a process block in compact mode;
                # wait for the live SSE fold toggle and expand it to inspect the appended answer.
                fold_btn = page.locator("#msgs").get_by_role("button", name="展开本轮过程")
                expect(fold_btn).to_be_visible(timeout=10000)
                fold_btn.click()
                expect(page.locator("#msgs")).to_contain_text("Confirmed live append", timeout=10000)
                updated_rows = get_json(opener, base, "/api/sessions")["sessions"]
                codex_after = next(row for row in updated_rows if row["uid"] == corpus.uid(codex_clean))
                assert codex_after["updated"] == "2026-09-11T09:06:30.000Z", codex_after
                assert not codex_after.get("migration_warnings"), codex_after

                cron_row = by_uid[corpus.uid(claude_cron)]
                assert not cron_row.get("migration_warnings"), cron_row
                select(claude_cron, "Claude cron carry answer")
                cron_wire = get_json(opener, base, "/api/messages/" + corpus.uid(claude_cron))
                assert not cron_wire["meta"].get("migration_warnings"), cron_wire["meta"]
                timers = cron_wire.get("background_timers") or cron_wire.get("meta", {}).get("background_timers") or []
                assert any(t.get("task") == "carry-cron-1" and t.get("prompt") == "Check nightly status"
                           for t in timers), cron_wire

                cb_row = next(row for row in listed if row.get("source") == "codebuddy" and row.get("sid") == "cb-session-meta")
                assert not cb_row.get("migration_warnings"), cb_row
                page.locator(f'#side .item[data-uid="{cb_row["uid"]}"]').click()
                expect(page.locator("#msgs")).to_contain_text("CodeBuddy session-meta answer")
                expect(page.locator("#migration-read-error")).to_have_count(0)
                cb_wire = get_json(opener, base, "/api/messages/" + cb_row["uid"])
                assert cb_wire["meta"]["sid"] == "cb-session-meta", cb_wire["meta"]
                assert not cb_wire["meta"].get("migration_warnings"), cb_wire["meta"]
                print("PASS zero-warning native records: Codex image_gen + retained_context activity/live append, Claude session_cron_carry, CodeBuddy session-meta")

                assert not errors, errors
                assert all(url.startswith(base + "/") for url in requests), "browser escaped isolated loopback origin"
                for suffix in ("/api/audit/browser", "/api/session/outbox", "/api/session/resolve-files"):
                    assert not any(suffix in url for url in requests), suffix
                print("PASS advanced legacy browser: Claude branch/compact/interrupted/queued inputs, refreshed agent menus, parent-chain navigation, nested subagent views, ancestor-prefix SSE reset, cache re-entry")
            finally:
                browser.close()


if __name__ == "__main__":
    main()
