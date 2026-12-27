#!/usr/bin/env python3
"""Sidebar and header turn state: working / waiting / idle while a CLI runs.

Two synthetic sessions (Claude and Codex) are resumed through the console
button with a fake CLI (a plain shell), so both are really live. Native
records appended to the session that is *not* open drive its sidebar dot
through the list row's `turn` (docs/read-model.md): working pulses, an open
question tool turns amber, a finished or interrupted turn is a still dot, and
`!` shell records start no turn, and a finished main turn whose background
subagent still runs keeps turning. For the open session the CLI state object's
`instance.busy` (docs/cli-state.md) wins: typing into the console makes the
fake CLI print Codex's busy footer, and the header and sidebar dots pulse
although the transcript says the turn is complete; Codex's live background
terminal status keeps both dots pulsing after task_complete, survives reload,
and clears when the terminals end (quoted status and editor text do not count).
With a quiet screen, a
finished Claude turn whose Monitor watch or backgrounded command still runs
keeps turning until its end notice or TaskStop, and a watchdog Monitor that
tails an ended command's output file no longer holds it. No model binary,
native CLI home or production host is touched.
"""

import argparse
from datetime import datetime, timezone
import json
import os
from pathlib import Path
import re
import signal
import subprocess
import sys
import tempfile
import threading
import uuid
from playwright.sync_api import sync_playwright, expect
from history_fixtures import REPO, BINARY, Corpus, claude_row, codex_row, codex_message, encoded, isolated_server
from private_hosts import private_hosts

# Fresh ids per run: a host left by an aborted run must not look like an
# outside instance of the next run's sessions.
CLAUDE_SID = str(uuid.uuid4())
CODEX_SID = str(uuid.uuid4())
CODEX_AGENT = str(uuid.uuid4())
FAKE_CLI = """#!/bin/sh
stty -echo 2>/dev/null
printf "RS_SHELL_READY\\n"
while IFS= read -r line; do
  case "$line" in
    busy) printf "Working (3s - esc to interrupt)\\n" ;;
    idle|idle-later)
      if [ "$line" = idle-later ]; then sleep 2; fi
      printf "\\033[2J\\033[HRS_IDLE\\n\\n› \\033[2mAsk Codex to do anything\\033[0m\\n\\n  GPT-6-Astra high · Context 73%% used\\n  ? for shortcuts\\n" ;;
    compacting|compact-quoted|compact-draft)
      printf "\\033[2J\\033[HRS_SHELL_READY\\nRS_SCREEN_%s\\nSynthetic answer\\n\\n" "$line"
      if [ "$line" = compact-draft ]; then printf "› "; fi
      printf "• Compacting context (1m 37s • esc to interrupt)\\n  └ Making room to continue.\\n"
      if [ "$line" = compact-quoted ]; then printf "\\nSynthetic tool output ends here\\n"; fi
      if [ "$line" != compact-draft ]; then printf "\\n› \\033[2mAsk Codex to do anything\\033[0m\\n"; fi
      printf "\\n  GPT-6-Astra medium · Context 89%% used\\n  ? for shortcuts\\n"
      ;;
    background|background-many|background-wrapped|background-quota|background-quota-wrapped|background-zero|quoted|quoted-quota|draft)
      printf "\\033[2J\\033[HRS_SHELL_READY\\nRS_SCREEN_%s\\nSynthetic completed answer\\n\\n" "$line"
      status="1 background terminal running · /ps to view · /stop to close"
      case "$line" in
        background-many) status="2 background terminals running · /ps to view · /stop to close" ;;
        background-wrapped) status="1 background terminal running · /ps to view
· /stop to close" ;;
        background-zero) status="0 background terminals running · /ps to view · /stop to close" ;;
      esac
      if [ "$line" = draft ]; then
        printf "› %s\\n" "$status"
      else
        printf "%s\\n" "$status"
        case "$line" in quoted|quoted-quota) printf "Synthetic quoted tool output ends here\\n" ;; esac
        case "$line" in
          background-quota|quoted-quota)
            printf "\\n  ⚠ weekly limit: 11%% left · resets at 11:26 PM on 7 Oct · /status\\n" ;;
          background-quota-wrapped)
            printf "\\n  ⚠ weekly limit: 11%% left · resets at 11:26 PM\\non 7 Oct · /status\\n" ;;
        esac
        printf "\\n› \\033[2mAsk Codex to do anything\\033[0m\\n"
      fi
      printf "\\n  GPT-6-Astra high · Context 73%% used · Main [default]\\n  ? for shortcuts\\n"
      ;;
    *) printf "RS_INPUT_OK\\n" ;;
  esac
done
"""
TURN = re.compile(r"\bturn-(working|waiting)\b")


def resize(page, width, height=900):
    page.set_viewport_size({'width': width, 'height': height})
    # Responsive navigation changes which pane can receive a real click.
    page.evaluate('() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)))')


def wait_xterm(page, text):
    page.wait_for_function(
        "text => [...T.views.values()].some(v => v.term?.buffer?.active && Array.from({length: v.term.buffer.active.length},"
        " (_, i) => v.term.buffer.active.getLine(i)?.translateToString() || '').join('\\n').includes(text))",
        arg=text, timeout=15000)


def wait_busy(page, uid, busy):
    try:
        page.wait_for_function("([uid, busy]) => cache.get(uid)?.cli?.instance?.busy === busy",
                               arg=[uid, busy], timeout=20000)
    except Exception:
        raise AssertionError(("cli", busy, page.evaluate("uid => cache.get(uid)?.cli ?? null", uid))) from None


def stop_hosts(host_dir):
    """Ends the ptyhost processes this run started (matched by their --dir)."""
    marker = f"--dir\0{host_dir}\0".encode()
    for entry in Path("/proc").iterdir():
        try:
            if entry.name.isdigit() and marker in (entry / "cmdline").read_bytes():
                os.kill(int(entry.name), signal.SIGTERM)
        except (OSError, ProcessLookupError):
            pass


def append(path, *rows):
    with path.open("ab") as stream:
        for row in rows:
            stream.write(encoded(row))


def row_turn(opener, base, uid, size):
    """The list row once the index has summarized the file at `size` bytes."""
    rows = json.loads(opener.open(base + "/api/sessions?force=1", timeout=10).read())["sessions"]
    row = next(row for row in rows if row["uid"] == uid)
    assert row["size"] == size, (row["size"], size)
    return row.get("turn")


def main(binary=BINARY, interrupt_only=False):
    if os.name != "posix":
        raise SystemExit("Real launch acceptance currently requires POSIX; no Windows/macOS claim.")
    with tempfile.TemporaryDirectory(prefix="sessiondock-turn-state-") as temporary, private_hosts(Path(temporary)):
        root = Path(temporary).resolve()
        for name in ["host", "work", "ledger", "state", "bin", "claude", "codex", "grok"]:
            (root / name).mkdir(mode=0o700)
        work = str(root / "work")
        corpus = Corpus(root)
        claude_path = corpus.put(CLAUDE_SID, "claude", [
            claude_row(CLAUDE_SID, "user", "u0", None, "Synthetic Claude turn target", cwd=work),
            claude_row(CLAUDE_SID, "assistant", "a0", "u0", "Synthetic answer", cwd=work)], [])
        codex_path = corpus.put(CODEX_SID, "codex", [
            codex_row("session_meta", {"id": CODEX_SID, "cwd": work}),
            codex_message("user", "Synthetic Codex turn target")], [])
        claude_uid, codex_uid = corpus.uid(CLAUDE_SID), corpus.uid(CODEX_SID)
        # Inherited closed turn in the head, resumed turn in the middle, and
        # one record larger than the tail window: reproduces the report's
        # active:false / detail activity:working disagreement on a cold index.
        agent_meta = codex_row("session_meta", {"id": CODEX_AGENT, "cwd": work,
            "thread_source": "subagent", "parent_thread_id": CODEX_SID,
            "source": {"subagent": {"thread_spawn": {
                "parent_thread_id": CODEX_SID, "agent_path": "/root/long_turn"}}}})
        padding = codex_row("world_state", {"padding": "x" * (1200 * 1024)})
        agent_rows = [agent_meta,
            codex_row("event_msg", {"type": "task_complete", "turn_id": "inherited"}),
            codex_row("world_state", {"padding": "x" * (110 * 1024)}),
            codex_row("event_msg", {"type": "task_started", "turn_id": "long-agent"}),
            codex_message("assistant", "Synthetic long agent working"), padding]
        (root / "bin/fake-cli").write_text(FAKE_CLI)
        (root / "bin/fake-cli").chmod(0o700)
        environment = {"PATH": "/usr/bin:/bin", "TERM": "xterm-256color"}
        configuration = root / "launcher.json"
        configuration.touch(mode=0o600)
        configuration.write_text(json.dumps({"schema": 2, "host_binary": str(REPO / "target/debug/ptyhost"),
            "host_dir": str(root / "host"), "adapters": [], "profiles": [
                {"id": "claude-cli-v1", "source": "claude", "executable": str(root / "bin/fake-cli"),
                 "args": [], "new_args": ["--session-id", "{session_id}"],
                 "resume_args": ["--resume", "{sid}"], "env": environment},
                {"id": "codex-cli-v1", "source": "codex", "executable": str(root / "bin/fake-cli"),
                 "args": [], "resume_args": ["resume", "{sid}"], "env": environment}]}))
        initialized = subprocess.run([str(binary), "--initialize-lifecycle", str(root / "ledger")],
            cwd=REPO, env={"PATH": "/usr/bin:/bin"}, capture_output=True, timeout=15)
        assert initialized.returncode == 0, initialized.stderr.decode()
        with sync_playwright() as playwright:
            options = {"headless": True}
            if os.environ.get("PLAYWRIGHT_CHROMIUM_EXECUTABLE"):
                options["executable_path"] = os.environ["PLAYWRIGHT_CHROMIUM_EXECUTABLE"]
            browser = playwright.chromium.launch(**options)
            try:
                with isolated_server(corpus, binary, host_dir=root / "host", lifecycle_dir=root / "ledger",
                                     launcher_config=configuration, state_dir=root / "state", log_path=root / 'server.log') as (base, opener):
                    errors = []
                    context = browser.new_context(viewport={"width": 1280, "height": 900}, service_workers="block")
                    context.add_init_script("localStorage.setItem('sessiondock.childMode', JSON.stringify('flat'))")
                    context.route("**/*", lambda route: route.continue_() if route.request.url.startswith(base + "/") else route.abort())
                    page = context.new_page()
                    page.on("pageerror", lambda error: errors.append(str(error)))
                    page.goto(base, wait_until="networkidle")
                    badge = lambda uid: page.locator(f'#side .item[data-uid="{uid}"] > .ico > .item-status')
                    header = page.locator("#dlive")

                    # Both sessions start with a finished turn and no process.
                    assert row_turn(opener, base, claude_uid, claude_path.stat().st_size) == "idle"
                    assert row_turn(opener, base, codex_uid, codex_path.stat().st_size) is None
                    for uid in [claude_uid, codex_uid]:
                        page.locator(f'#side .item[data-uid="{uid}"]').click()
                        expect(page.locator("#msgs")).to_contain_text("turn target")
                        with page.expect_response(lambda response: response.url.endswith("/api/term/takeover")) as taken:
                            page.locator("#a-term").click()
                        assert taken.value.status == 200, taken.value.text()
                        assert "needs_confirm" not in taken.value.json(), taken.value.text()
                        wait_xterm(page, "RS_SHELL_READY")
                        page.wait_for_function("uid => S.live.has(uid)", arg=uid, timeout=20000)
                    expect(badge(claude_uid)).to_be_visible()
                    expect(badge(claude_uid)).not_to_have_class(TURN)
                    expect(badge(claude_uid)).to_have_attribute("title", re.compile("空闲"))

                    # BUG-20261019-040722-bf9e08: Codex can return to a ready
                    # prompt without writing turn_aborted to its rollout.
                    started = codex_row("event_msg", {"type": "task_started", "turn_id": "missing-abort"})
                    started["timestamp"] = datetime.now(timezone.utc).isoformat()
                    append(codex_path, started)
                    page.locator("#xterm").click()
                    page.keyboard.type("busy")
                    page.keyboard.press("Enter")
                    wait_busy(page, codex_uid, True)
                    page.locator("#a-chat").click()
                    expect(page.locator("#conversation-status .sdk-status")).to_have_text(
                        re.compile(r"处理中|Working…"))
                    page.locator("#a-term").click()
                    page.locator("#xterm").click()
                    page.keyboard.type("idle-later")
                    page.keyboard.press("Enter")
                    page.locator("#a-chat").click()
                    wait_busy(page, codex_uid, False)
                    footer = page.locator("#conversation-status .sdk-status")
                    expect(footer).to_have_text("已中断", timeout=20000)
                    screenshots = os.environ.get("SESSIONDOCK_TEST_SCREENSHOTS")
                    if screenshots:
                        directory = Path(screenshots)
                        directory.mkdir(parents=True, exist_ok=True)
                        for width, theme in [(1280, "light"), (1280, "dark"),
                                             (390, "light"), (390, "dark")]:
                            resize(page, width)
                            page.evaluate("theme => document.documentElement.dataset.theme = theme", theme)
                            if not footer.is_visible():
                                page.locator(f'#side .item[data-uid="{codex_uid}"]').click()
                                page.locator("#a-chat").click()
                            expect(footer).to_be_visible()
                            page.screenshot(path=str(directory / f"interrupted-{width}-{theme}.png"))
                        resize(page, 1280)
                        page.evaluate("theme => document.documentElement.dataset.theme = theme", "light")
                    page.reload(wait_until="networkidle")
                    expect(page.locator("#conversation-status .sdk-status")).to_have_text("已中断", timeout=20000)
                    append(codex_path, codex_row("event_msg", {"type": "task_complete", "turn_id": "missing-abort"}))
                    expect(page.locator("#conversation-status .sdk-status")).to_have_text("就绪", timeout=20000)
                    if interrupt_only:
                        assert not errors, errors
                        print("PASS Codex interrupted footer: live CLI, watch update, reload and completion", flush=True)
                        return

                    # ---- Claude is not open: its dot follows the list row's turn.
                    append(claude_path, claude_row(CLAUDE_SID, "user", "u1", "a0", "Synthetic next input", cwd=work))
                    expect(badge(claude_uid)).to_have_class(re.compile(r"\bturn-working\b"), timeout=20000)
                    expect(badge(claude_uid)).to_have_attribute("title", re.compile("正在处理"))
                    ask = claude_row(CLAUDE_SID, "assistant", "a1", "u1", [{"type": "tool_use", "id": "toolu_ask",
                        "name": "AskUserQuestion", "input": {"questions": [{"question": "Pick one?",
                        "options": [{"label": "A"}, {"label": "B"}]}]}}], cwd=work)
                    ask["message"]["stop_reason"] = "tool_use"
                    append(claude_path, ask)
                    expect(badge(claude_uid)).to_have_class(re.compile(r"\bturn-waiting\b"), timeout=20000)
                    expect(badge(claude_uid)).to_have_attribute("title", re.compile("等待回答"))
                    expect(badge(claude_uid)).to_have_text(re.compile(r'^\?\d*$'))
                    expect(badge(claude_uid)).to_have_css('background-color', 'rgb(251, 191, 36)')
                    append(claude_path,
                        claude_row(CLAUDE_SID, "user", "u2", "a1", [{"type": "tool_result", "tool_use_id": "toolu_ask",
                                                                      "content": "A"}], cwd=work),
                        claude_row(CLAUDE_SID, "assistant", "a2", "u2", "Synthetic final answer", cwd=work),
                        claude_row(CLAUDE_SID, "system", "s2", "a2", subtype="turn_duration", durationMs=1200, cwd=work))
                    expect(badge(claude_uid)).not_to_have_class(TURN, timeout=20000)
                    expect(badge(claude_uid)).to_have_attribute("title", re.compile("空闲"))
                    # A `!` shell command runs no model turn.
                    append(claude_path,
                        claude_row(CLAUDE_SID, "user", "u3", "s2", "<bash-input>ls</bash-input>", cwd=work),
                        claude_row(CLAUDE_SID, "user", "u4", "u3", "<bash-stdout>file</bash-stdout><bash-stderr></bash-stderr>", cwd=work))
                    assert row_turn(opener, base, claude_uid, claude_path.stat().st_size) == "idle"
                    # Esc: the interrupt mark ends the turn it cut off.
                    append(claude_path, claude_row(CLAUDE_SID, "user", "u5", "u4", "Synthetic cut input", cwd=work))
                    expect(badge(claude_uid)).to_have_class(re.compile(r"\bturn-working\b"), timeout=20000)
                    append(claude_path, claude_row(CLAUDE_SID, "user", "u6", "u5", [{"type": "text",
                        "text": "[Request interrupted by user]"}], cwd=work))
                    assert row_turn(opener, base, claude_uid, claude_path.stat().st_size) == "aborted"
                    expect(badge(claude_uid)).not_to_have_class(TURN, timeout=20000)
                    # A finished main turn waiting on a background subagent is still turning.
                    agents = claude_path.parent / CLAUDE_SID / "subagents"
                    agents.mkdir(parents=True)
                    (agents / "agent-a1b2c3d4e5f6a7b8c.meta.json").write_text(
                        json.dumps({"agentType": "general-purpose", "description": "Synthetic background job"}))
                    sidecar = agents / "agent-a1b2c3d4e5f6a7b8c.jsonl"
                    append(sidecar, claude_row(CLAUDE_SID, "user", "b0", None, "Synthetic background job",
                                               isSidechain=True, agentId="a1b2c3d4e5f6a7b8c", cwd=work))
                    expect(badge(claude_uid)).to_have_class(re.compile(r"\bturn-working\b"), timeout=20000)
                    rows = json.loads(opener.open(base + "/api/sessions?force=1", timeout=10).read())["sessions"]
                    row = next(row for row in rows if row["uid"] == claude_uid)
                    assert row["turn"] == "working" and row["agent_items"][0]["active"] is True, row
                    append(sidecar, claude_row(CLAUDE_SID, "assistant", "b1", "b0", "Synthetic background result",
                                               isSidechain=True, agentId="a1b2c3d4e5f6a7b8c", cwd=work))
                    expect(badge(claude_uid)).not_to_have_class(TURN, timeout=20000)

                    # ---- Codex leaves the view (Claude opens): rollout boundaries drive it.
                    page.locator(f'#side .item[data-uid="{claude_uid}"]').click()
                    expect(page.locator("#msgs")).to_contain_text("Synthetic final answer")
                    append(codex_path, codex_row("event_msg", {"type": "task_started", "turn_id": "t1"}, 2))
                    append(codex_path, padding)
                    expect(badge(codex_uid)).to_have_class(re.compile(r"\bturn-working\b"), timeout=20000)
                    append(codex_path, codex_row("response_item", {"type": "function_call", "name": "request_user_input",
                        "call_id": "call_ask", "arguments": json.dumps({"questions": [{"question": "Go?",
                        "options": [{"label": "Yes"}]}]})}, 3))
                    expect(badge(codex_uid)).to_have_class(re.compile(r"\bturn-waiting\b"), timeout=20000)
                    append(codex_path,
                        codex_row("response_item", {"type": "function_call_output", "call_id": "call_ask", "output": "Yes"}, 4),
                        codex_row("event_msg", {"type": "task_complete", "turn_id": "t1"}, 5))
                    append(codex_path, padding)
                    expect(badge(codex_uid)).not_to_have_class(TURN, timeout=20000)
                    assert row_turn(opener, base, codex_uid, codex_path.stat().st_size) == "idle"

                    # ---- Long Codex subagent: native/list/detail agree and
                    # the sidebar breathes and the view menu displays its green dot.
                    agent_path = corpus.put(CODEX_AGENT, "codex", agent_rows, [], parent=CODEX_SID)
                    page.locator(f'#side .item[data-uid="{codex_uid}"]:not(.agent)').click()
                    expect(page.locator("#msgs")).to_contain_text("Synthetic Codex turn target")
                    agent_dot = page.locator(f'#side .item.agent[data-agent="{CODEX_AGENT}"] .item-status')
                    expect(agent_dot).to_have_class(re.compile(r"\bvisible\b"), timeout=20000)
                    expect(agent_dot).to_have_css("animation-name", "turn-pulse")
                    page.locator("#a-view-switch").click()
                    choice = page.locator(f'#session-view-menu button[data-agent="{CODEX_AGENT}"]')
                    expect(choice.locator(".view-live")).to_be_visible()
                    choice.click()
                    expect(page.locator("#msgs")).to_contain_text("Synthetic long agent working")
                    page.wait_for_function("cache.get(viewKey(S.sel,S.agent))?.activity?.state === 'working'")

                    def agent_visuals(state):
                        screenshots = os.environ.get("SESSIONDOCK_TEST_SCREENSHOTS")
                        if not screenshots:
                            return
                        directory = Path(screenshots)
                        directory.mkdir(parents=True, exist_ok=True)
                        for width, theme in [(1280, "light"), (1280, "dark"), (390, "light"), (390, "dark")]:
                            page.set_viewport_size({"width": width, "height": 900})
                            if width == 390 and page.locator(".mobile-back").is_visible():
                                page.locator(".mobile-back").click()
                            page.evaluate("theme => document.documentElement.dataset.theme = theme", theme)
                            expect(agent_dot.locator("xpath=..")).to_be_visible()
                            page.screenshot(path=str(directory / f"subagent-{state}-{width}-{theme}.png"))
                        page.set_viewport_size({"width": 1280, "height": 900})
                        page.evaluate("document.documentElement.dataset.theme = 'light'")

                    agent_visuals("working")
                    page.emulate_media(reduced_motion="reduce")
                    expect(agent_dot).to_have_css("animation-name", "none")
                    expect(agent_dot).to_have_class(re.compile(r"\bturn-working\b"))
                    page.emulate_media(reduced_motion="no-preference")
                    expect(agent_dot).to_have_css("animation-name", "turn-pulse")

                    def agent_active(expected):
                        rows = json.loads(opener.open(base + "/api/sessions?force=1", timeout=10).read())["sessions"]
                        row = next(row for row in rows if row["uid"] == codex_uid)
                        agent = next(item for item in row["agent_items"] if item["id"] == CODEX_AGENT)
                        assert agent["active"] is expected, agent

                    agent_active(True)
                    append(agent_path, codex_row("event_msg", {"type": "task_complete", "turn_id": "long-agent"}), padding)
                    agent_active(False)
                    expect(agent_dot).not_to_have_class(re.compile(r"\bvisible\b"), timeout=20000)
                    expect(agent_dot).not_to_have_class(TURN)
                    expect(agent_dot).to_have_css("animation-name", "none")
                    agent_visuals("idle")
                    page.locator("#a-view-switch").click()
                    expect(choice.locator(".view-live")).to_have_count(0)
                    page.locator('#session-view-menu button[data-agent=""]').click()
                    # A partial start record changes nothing until its LF is committed.
                    start = encoded(codex_row("event_msg", {"type": "turn_started", "turn_id": "wake"}))
                    with agent_path.open("ab") as stream:
                        stream.write(start[:-1])
                    agent_active(False)
                    with agent_path.open("ab") as stream:
                        stream.write(b"\n")
                    append(agent_path, padding)
                    agent_active(True)
                    expect(agent_dot).to_have_class(re.compile(r"\bvisible\b"), timeout=20000)
                    expect(agent_dot).to_have_css("animation-name", "turn-pulse")
                    # Replacing the inode resets the saved boundary, including
                    # when the replacement has a completion buried in its middle.
                    replacement = agent_path.with_suffix(".replacement")
                    replacement.write_bytes(encoded(agent_meta) + encoded(codex_row("world_state", {
                        "padding": "x" * (110 * 1024)})) + encoded(codex_row("event_msg", {
                            "type": "turn_aborted", "turn_id": "replacement"})) + encoded(padding))
                    replacement.replace(agent_path)
                    agent_active(False)
                    expect(agent_dot).not_to_have_class(re.compile(r"\bvisible\b"), timeout=20000)
                    # Same-size rewrites also invalidate the scalar cache.
                    original = agent_path.read_bytes()
                    rewritten = original.replace(b'"turn_aborted"', b'"task_started"')
                    assert len(rewritten) == len(original)
                    agent_path.write_bytes(rewritten)
                    agent_active(True)
                    expect(agent_dot).to_have_class(re.compile(r"\bvisible\b"), timeout=20000)
                    agent_path.write_bytes(original)
                    agent_active(False)
                    expect(agent_dot).not_to_have_class(re.compile(r"\bvisible\b"), timeout=20000)
                    # BUG-20261005-124541-c50fee: a restored collaboration
                    # agent has no closing JSONL boundary. Its parent's later
                    # list_agents result says pending_init, so the old turn
                    # must not keep the child, main list or header pulsing.
                    def timed(kind, payload, second):
                        record = codex_row(kind, payload)
                        record["timestamp"] = f"2026-09-11T12:00:{second:02d}Z"
                        return record

                    append(agent_path, timed("event_msg", {"type": "task_started", "turn_id": "stale"}, 10))
                    agent_active(True)
                    expect(header).to_have_class(re.compile(r"\bturn-working\b"), timeout=20000)
                    status_output = json.dumps({"agents": [{"agent_name": "/root/long_turn",
                                                            "agent_status": "pending_init"}]})
                    # An unrelated tool output with the same JSON is no proof.
                    append(codex_path, timed("response_item", {"type": "function_call_output",
                        "call_id": "unrelated", "output": status_output}, 20))
                    agent_active(True)
                    append(codex_path, timed("response_item", {"type": "function_call",
                        "namespace": "collaboration", "name": "list_agents", "arguments": "{}",
                        "call_id": "agent-status"}, 20))
                    agent_active(True)  # call and result may arrive in separate scans
                    status_record = timed("response_item", {"type": "function_call_output",
                        "call_id": "agent-status", "output": status_output}, 21)
                    with codex_path.open("ab") as stream:
                        stream.write(encoded(status_record)[:-1])
                    agent_active(True)
                    with codex_path.open("ab") as stream:
                        stream.write(b"\n")
                    append(codex_path, padding)  # result outside the tail window
                    agent_active(False)
                    expect(agent_dot).not_to_have_class(re.compile(r"\bvisible\b"), timeout=20000)
                    expect(header).not_to_have_class(TURN)
                    expect(badge(codex_uid)).not_to_have_class(TURN)
                    assert row_turn(opener, base, codex_uid, codex_path.stat().st_size) == "idle"
                    page.locator("#a-view-switch").click()
                    expect(choice.locator(".view-live")).to_have_count(0)
                    page.locator('#session-view-menu button[data-agent=""]').click()
                    page.reload(wait_until="networkidle")
                    wait_busy(page, codex_uid, False)
                    expect(header).not_to_have_class(TURN)
                    # Settings/token updates do not wake an unloaded agent.
                    append(agent_path, timed("event_msg", {"type": "thread_settings_applied"}, 30))
                    agent_active(False)
                    # A real new turn does; no age-based expiry hides work.
                    append(agent_path, timed("event_msg", {"type": "task_started", "turn_id": "resumed"}, 31))
                    agent_active(True)
                    expect(header).to_have_class(re.compile(r"\bturn-working\b"), timeout=20000)
                    append(agent_path, timed("event_msg", {"type": "task_complete", "turn_id": "resumed"}, 32))
                    agent_active(False)
                    expect(header).not_to_have_class(TURN, timeout=20000)
                    print("PASS restored Codex agent status, matched result, partial line, reload and real wake")
                    # A live CLI can append between metadata and scalar reads.
                    # Refresh the real sidebar while it grows: the main row must
                    # retain its native identity and committed open-turn state.
                    append(codex_path, codex_row("event_msg", {"type":"task_started", "turn_id":"append-race"}))
                    stop_append = threading.Event()
                    suffix = encoded(codex_row("world_state", {"padding":"x" * 16384}))
                    def grow_native():
                        with codex_path.open("ab", buffering=0) as stream:
                            for _ in range(2000):
                                if stop_append.is_set(): break
                                stream.write(suffix)
                                stop_append.wait(.003)
                    writer = threading.Thread(target=grow_native)
                    writer.start()
                    try:
                        for _ in range(30):
                            page.evaluate("async () => await loadSessions(true)")
                            expect(page.locator(f'#side .item[data-uid="{codex_uid}"]:not(.agent)')).to_have_count(1)
                            row = page.evaluate("uid => S.sessions.find(row => row.uid === uid)", codex_uid)
                            if not row or row.get('sid') != CODEX_SID or row.get('turn') != 'working':
                                print('NATIVE READ DIAGNOSTICS', '\n'.join(line for line in (root / 'server.log').read_text().splitlines()
                                    if 'native_state.read_failed' in line), flush=True)
                            assert row and row["sid"] == CODEX_SID and row["turn"] == "working", row
                    finally:
                        stop_append.set(); writer.join(timeout=5)
                    append(codex_path, codex_row("event_msg", {"type":"task_complete", "turn_id":"append-race"}))
                    page.locator(f'#side .item[data-uid="{claude_uid}"]:not(.agent)').click()

                    # ---- Claude open, quiet screen: a finished turn waiting on its background
                    # tasks (a Monitor watch, a backgrounded command) keeps turning.
                    wait_busy(page, claude_uid, False)
                    expect(header).not_to_have_class(TURN)

                    leaf = ["u6"]

                    def finished_turn(tag, *records):
                        """Appends the records, an answer and `turn_duration`, chained after the last leaf."""
                        answer = claude_row(CLAUDE_SID, "assistant", f"{tag}-a", None, "Synthetic wait", cwd=work)
                        done = claude_row(CLAUDE_SID, "system", f"{tag}-s", None, subtype="turn_duration",
                                          durationMs=900, cwd=work)
                        for record in (*records, answer, done):
                            if record["type"] == "queue-operation":
                                for key in ["uuid", "parentUuid", "isSidechain", "cwd"]:
                                    record.pop(key, None)
                                continue
                            record["parentUuid"], leaf[0] = leaf[0], record["uuid"]
                        append(claude_path, *records, answer, done)

                    def background_row():
                        rows = json.loads(opener.open(base + "/api/sessions?force=1", timeout=10).read())["sessions"]
                        row = next(row for row in rows if row["uid"] == claude_uid)
                        assert row["size"] == claude_path.stat().st_size, row
                        return row.get("turn"), row.get("background")

                    def notification(task, event, status=""):
                        return (f"<task-notification>\n<task-id>{task}</task-id>\n{status}"
                                f"<summary>Monitor event: \"Synthetic watch\"</summary>\n<event>{event}</event>\n"
                                "</task-notification>")

                    watch = claude_row(CLAUDE_SID, "assistant", "m0", None, [{"type": "tool_use", "id": "toolu_watch",
                        "name": "Monitor", "input": {"description": "Synthetic watch", "command": "true"}}], cwd=work)
                    watch["message"]["stop_reason"] = "tool_use"
                    finished_turn("m1", watch, claude_row(CLAUDE_SID, "user", "m0r", "m0", [{"type": "tool_result",
                        "tool_use_id": "toolu_watch", "content": "Monitor started (task bsynwatch1)"}],
                        toolUseResult={"taskId": "bsynwatch1", "timeoutMs": 1800000, "persistent": False}, cwd=work))
                    expect(header).to_have_class(re.compile(r"\bturn-working\b"), timeout=20000)
                    expect(header).to_have_attribute("title", re.compile("正在处理"))
                    expect(badge(claude_uid)).to_have_class(re.compile(r"\bturn-working\b"))
                    assert background_row() == ("working", 1)
                    # A progress event queued into the CLI does not end the watch.
                    event = notification("bsynwatch1", "outputs=10/40")
                    finished_turn("m2", claude_row(CLAUDE_SID, "queue-operation", "m2q", None, event, operation="enqueue"),
                                  claude_row(CLAUDE_SID, "user", "m2u", None, event, origin={"kind": "task-notification"},
                                             cwd=work))
                    assert background_row() == ("working", 1)
                    expect(header).to_have_class(re.compile(r"\bturn-working\b"))
                    # The stream-ended notice (it carries a status) ends it.
                    finished_turn("m3", claude_row(CLAUDE_SID, "user", "m3u", None,
                        notification("bsynwatch1", "done", "<status>completed</status>\n"), cwd=work))
                    expect(header).not_to_have_class(TURN, timeout=20000)
                    expect(badge(claude_uid)).not_to_have_class(TURN)
                    assert background_row() == ("idle", None)
                    # A backgrounded command runs until TaskStop stops it.
                    finished_turn("m4", claude_row(CLAUDE_SID, "user", "m4u", None, [{"type": "tool_result",
                        "tool_use_id": "toolu_bg", "content": "Command running in background with ID: bsynbash1."}],
                        toolUseResult={"stdout": "", "backgroundTaskId": "bsynbash1"}, cwd=work))
                    expect(header).to_have_class(re.compile(r"\bturn-working\b"), timeout=20000)
                    finished_turn("m5", claude_row(CLAUDE_SID, "user", "m5u", None, [{"type": "tool_result",
                        "tool_use_id": "toolu_stop", "content": "Successfully stopped task: bsynbash1"}],
                        toolUseResult={"message": "Successfully stopped task: bsynbash1", "task_id": "bsynbash1",
                                       "task_type": "local_bash"}, cwd=work))
                    expect(header).not_to_have_class(TURN, timeout=20000)
                    assert background_row() == ("idle", None)
                    # A watchdog Monitor tailing a backgrounded command's output file waits on
                    # nothing once that command ends, although its tail stays alive until expiry.
                    finished_turn("m6", claude_row(CLAUDE_SID, "user", "m6u", None, [{"type": "tool_result",
                        "tool_use_id": "toolu_bash2", "content": "Command running in background with ID: bsynbash2."}],
                        toolUseResult={"stdout": "", "backgroundTaskId": "bsynbash2"}, cwd=work))
                    dog = claude_row(CLAUDE_SID, "assistant", "m7", None, [{"type": "tool_use", "id": "toolu_dog",
                        "name": "Monitor", "input": {"description": "watchdog: synthetic run",
                        "command": "tail -F -n +1 /tmp/claude-1000/p/s/tasks/bsynbash2.output | grep --line-buffered PASS"}}],
                        cwd=work)
                    dog["message"]["stop_reason"] = "tool_use"
                    finished_turn("m8", dog, claude_row(CLAUDE_SID, "user", "m7r", "m7", [{"type": "tool_result",
                        "tool_use_id": "toolu_dog", "content": "Monitor started (task bsyndog1)"}],
                        toolUseResult={"taskId": "bsyndog1", "timeoutMs": 1800000, "persistent": False}, cwd=work))
                    expect(header).to_have_class(re.compile(r"\bturn-working\b"), timeout=20000)
                    assert background_row() == ("working", 2)
                    finished_turn("m9", claude_row(CLAUDE_SID, "user", "m9u", None,
                        notification("bsynbash2", "exit 0", "<status>completed</status>\n"), cwd=work))
                    expect(header).not_to_have_class(TURN, timeout=20000)
                    expect(badge(claude_uid)).not_to_have_class(TURN)
                    assert background_row() == ("idle", None)

                    # Parent console repaint must keep the subagent editor read-only
                    # and leave the parent's CLI input notice hidden.
                    if page.locator("#termpane").is_visible():
                        page.locator("#a-chat").click()
                    expect(page.locator("#composer")).to_be_visible()
                    page.locator('#side .item.agent[data-agent="a1b2c3d4e5f6a7b8c"]').click()
                    expect(page.locator("#msgs")).to_contain_text("Synthetic background result")
                    page.wait_for_function("S.agent === 'a1b2c3d4e5f6a7b8c'")
                    expect(page.locator("#a-term")).to_have_attribute("aria-disabled", "true")
                    expect(page.locator("#a-term")).to_have_attribute("aria-description", re.compile("子代理"))
                    page.evaluate("renderTakeoverBtn()")
                    expect(page.locator("#cinput")).to_be_disabled()
                    expect(page.locator("#csend")).to_be_disabled()
                    expect(page.locator("#composer-input-status")).to_be_hidden()
                    page.locator(f'#side .item[data-uid="{claude_uid}"]:not(.agent)').click()
                    expect(page.locator("#composer")).to_be_visible()

                    # ---- Codex open: the screen's busy footer outranks the finished transcript.
                    page.locator(f'#side .item[data-uid="{codex_uid}"]').click()
                    expect(page.locator("#msgs")).to_contain_text("Synthetic Codex turn target")
                    wait_busy(page, codex_uid, False)
                    expect(header).not_to_have_class(TURN)
                    if not page.locator("#termpane").is_visible():
                        page.locator("#a-term").click()
                    wait_xterm(page, "RS_SHELL_READY")
                    page.locator("#xterm").click()
                    page.keyboard.type("busy")
                    page.keyboard.press("Enter")
                    wait_xterm(page, "esc to interrupt")
                    wait_busy(page, codex_uid, True)
                    expect(header).to_have_class(re.compile(r"\bturn-working\b"))
                    expect(header).to_have_attribute("title", re.compile("正在处理"))
                    expect(badge(codex_uid)).to_have_class(re.compile(r"\bturn-working\b"))
                    page.keyboard.type("idle")
                    page.keyboard.press("Enter")
                    wait_xterm(page, "RS_IDLE")
                    wait_busy(page, codex_uid, False)
                    expect(header).not_to_have_class(TURN)
                    expect(badge(codex_uid)).not_to_have_class(TURN)
                    expect(badge(codex_uid)).to_have_attribute("title", re.compile("空闲"))
                    # The CLI state object carries the field for every observed session.
                    cli = page.evaluate("uid => cache.get(uid).cli", codex_uid)
                    assert cli["instance"] == {"running": True, "busy": False, "phase": None}, cli

                    # A live compaction has no JSONL start record. Exercise the
                    # real PTY observation, watch packet and conversation mode.
                    for command, phase in [("compacting", "compacting"),
                                           ("compact-quoted", None), ("compact-draft", None),
                                           ("compacting", "compacting"), ("idle", None)]:
                        if not page.locator("#termpane").is_visible():
                            page.locator("#a-term").click()
                        # Reloading the conversation detaches the previous
                        # terminal. Wait for the new input stream before typing.
                        page.wait_for_function("T.ws?.readyState === WebSocket.OPEN && currentTermViewObject()?.term?._firstPaint")
                        page.locator("#xterm").click()
                        page.keyboard.type(command)
                        page.keyboard.press("Enter")
                        wait_xterm(page, "RS_IDLE" if command == "idle" else "RS_SCREEN_" + command)
                        page.wait_for_function("([uid, phase]) => cache.get(uid)?.cli?.instance?.phase === phase",
                                               arg=[codex_uid, phase], timeout=20000)
                        page.locator("#a-chat").click()
                        if phase:
                            expect(page.locator("#activity")).to_have_text("压缩中")
                            for width, theme in [(1280, 'dark'), (1280, 'light'), (390, 'dark'), (390, 'light')]:
                                resize(page, width)
                                if width == 390 and not page.locator("#activity").is_visible():
                                    if page.locator('#termpane').is_visible() and page.locator('#a-chat').is_visible():
                                        page.locator('#a-chat').click()
                                    if not page.locator('#side').is_visible() and page.locator('#detail .mobile-back:visible').count():
                                        page.locator('#detail .mobile-back:visible').click()
                                    page.locator(f'#side .item[data-uid="{codex_uid}"]').click()
                                if width == 390 and page.locator("#termpane").is_visible():
                                    page.locator("#a-chat").click()
                                observed = page.evaluate("uid => cache.get(uid).cli.observed_at", codex_uid)
                                page.wait_for_function("([uid, at]) => cache.get(uid)?.cli?.observed_at > at && cache.get(uid)?.cli?.instance?.phase === 'compacting'",
                                                       arg=[codex_uid, observed], timeout=20000)
                                page.evaluate("theme => document.documentElement.dataset.theme = theme", theme)
                                expect(page.locator("#activity")).to_be_visible()
                                page.screenshot(path=f"/tmp/sessiondock-compacting-{width}-{theme}.png")
                            resize(page, 1280)
                            page.reload(wait_until="networkidle")
                            expect(page.locator("#activity")).to_have_text("压缩中", timeout=20000)
                        else:
                            expect(page.locator("#activity").filter(has_text="压缩中")).to_have_count(0)
                    if not page.locator("#termpane").is_visible():
                        page.locator("#a-term").click()
                    print("PASS compaction in conversation mode, reload, completion and quoted/draft isolation")

                    # BUG-20261001-133105-146ce9: detached work no longer
                    # appears in the TUI or below its CLI, but carries the
                    # native thread identity. It overrides a quiet screen for
                    # both dots; a permanent code-mode helper does not.
                    task_env = {"PATH": "/usr/bin:/bin", "CODEX_SESSION_ID": CODEX_SID,
                                "CODEX_THREAD_ID": CODEX_SID}
                    helper = subprocess.Popen(["/synthetic/codex-code-mode-host", "60"],
                                              executable="/bin/sleep", env=task_env)
                    try:
                        page.evaluate("refreshLive(true)")
                        expect(header).not_to_have_class(TURN)
                        task = subprocess.Popen(["/bin/sleep", "60"], env=task_env, start_new_session=True)
                        try:
                            page.evaluate("refreshLive(true)")
                            wait_busy(page, codex_uid, False)
                            expect(header).to_have_class(re.compile(r"\bturn-working\b"))
                            expect(badge(codex_uid)).to_have_class(re.compile(r"\bturn-working\b"))
                            page.reload(wait_until="networkidle")
                            page.wait_for_function("uid => S.sel === uid && S.live.has(uid)", arg=codex_uid)
                            wait_busy(page, codex_uid, False)
                            expect(header).to_have_class(re.compile(r"\bturn-working\b"))
                        finally:
                            task.terminate()
                            task.wait(timeout=5)
                        page.evaluate("refreshLive(true)")
                        expect(header).not_to_have_class(TURN)
                        expect(badge(codex_uid)).not_to_have_class(TURN)
                    finally:
                        helper.terminate()
                        helper.wait(timeout=5)
                    print("PASS quiet TUI with detached owned work and permanent helper isolation")

                    # BUG-20261001-082816-f14dc6: the turn is complete but
                    # Codex still owns a background terminal. Read the live
                    # footer through the host, CLI state and watch stream.
                    # BUG-20261001-100155-ba71d1: the quota banner between
                    # the live status and composer must not hide background work.
                    for command in ["background", "background-many", "background-wrapped",
                                    "background-quota", "background-quota-wrapped"]:
                        page.locator("#xterm").click()
                        page.keyboard.type(command)
                        page.keyboard.press("Enter")
                        wait_xterm(page, "background terminal")
                        wait_busy(page, codex_uid, True)
                        assert row_turn(opener, base, codex_uid, codex_path.stat().st_size) == "idle"
                        expect(header).to_have_class(re.compile(r"\bturn-working\b"))
                        expect(badge(codex_uid)).to_have_class(re.compile(r"\bturn-working\b"))
                        assert page.evaluate("getComputedStyle(document.querySelector('#dlive')).animationName") != "none"
                        page.reload(wait_until="networkidle")
                        page.wait_for_function("uid => S.sel === uid && S.live.has(uid)", arg=codex_uid)
                        wait_busy(page, codex_uid, True)
                        expect(header).to_have_class(re.compile(r"\bturn-working\b"))
                        if not page.locator("#termpane").is_visible():
                            page.locator("#a-term").click()
                        wait_xterm(page, "RS_SHELL_READY")
                        # A normal input remains writable while a background
                        # terminal runs; activity is not an input veto.
                        cli = page.evaluate("uid => cache.get(uid).cli", codex_uid)
                        assert cli["input"]["state"] == "ready", cli

                    # Phone terminal resizing wraps the model/context footer;
                    # both list and detail must retain the observed busy state.
                    for width in (608, 390, 320):
                        observed = page.evaluate("uid => cache.get(uid).cli.observed_at", codex_uid)
                        resize(page, width, 780)
                        if page.locator(".mobile-back").is_visible():
                            page.locator(".mobile-back").click()
                        expect(badge(codex_uid)).to_be_visible()
                        page.locator(f'#side .item[data-uid="{codex_uid}"]').click()
                        page.wait_for_function("([uid, at]) => cache.get(uid)?.cli?.observed_at > at",
                                               arg=[codex_uid, observed], timeout=20000)
                        wait_busy(page, codex_uid, True)
                        expect(header).to_be_visible()
                        expect(header).to_have_class(re.compile(r"\bturn-working\b"))
                        assert header.evaluate("e => getComputedStyle(e).animationName") == "turn-pulse"
                        assert header.evaluate("""e => {
                            const r = e.getBoundingClientRect();
                            return document.elementFromPoint(r.x + r.width / 2, r.y + r.height / 2) === e;
                        }""")
                        page.locator(".mobile-back").click()
                        expect(badge(codex_uid)).to_have_class(re.compile(r"\bturn-working\b"))
                    page.locator(f'#side .item[data-uid="{codex_uid}"]').click()
                    page.emulate_media(reduced_motion="reduce")
                    assert header.evaluate("e => getComputedStyle(e).animationName") == "none"
                    assert header.evaluate("e => getComputedStyle(e).boxShadow") != "none"
                    page.emulate_media(reduced_motion="no-preference")
                    resize(page, 1280)
                    if not page.locator("#termpane").is_visible():
                        page.locator("#a-term").click()
                    wait_xterm(page, "RS_SHELL_READY")

                    for command in ["quoted", "quoted-quota", "draft", "background-zero", "idle"]:
                        observed = page.evaluate("uid => cache.get(uid).cli.observed_at", codex_uid)
                        # Reloading the conversation detaches the previous
                        # terminal. Wait for the new input stream before typing.
                        page.wait_for_function("T.ws?.readyState === WebSocket.OPEN && currentTermViewObject()?.term?._firstPaint")
                        page.locator("#xterm").click()
                        page.keyboard.type(command)
                        page.keyboard.press("Enter")
                        wait_xterm(page, "RS_IDLE" if command == "idle" else "RS_SCREEN_" + command)
                        page.wait_for_function("([uid, at]) => cache.get(uid)?.cli?.observed_at > at",
                                               arg=[codex_uid, observed], timeout=20000)
                        wait_busy(page, codex_uid, False)
                        expect(header).not_to_have_class(TURN)
                        expect(badge(codex_uid)).not_to_have_class(TURN)
                    print("PASS Codex background terminal activity, reload, completion and quoted/draft/zero isolation")
                    assert not errors, errors
                    context.close()
                    stop_hosts(root / "host")
            finally:
                browser.close()
                stop_hosts(root / "host")
    print("turn state browser: ok")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=BINARY)
    parser.add_argument("--interrupt-only", action="store_true")
    args = parser.parse_args()
    sys.exit(main(args.binary, args.interrupt_only))
