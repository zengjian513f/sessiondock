#!/usr/bin/env python3
"""Claude native presence and stopped SDK receipts through node/Hub Chromium."""
import argparse
import json
from pathlib import Path
import re
import shutil
import sys
import tempfile
from types import SimpleNamespace

from playwright.sync_api import expect, sync_playwright
from claude_sdk_fixtures import ClaudeFixture, native_uid, project_key
from history_fixtures import BINARY, REPO
from hub_fixtures import Hub, scoped
from new_session_model_browser import open_dialog
from node_auth_fixtures import TOKEN
from popups import on_popup
from sdk_start_stop_fixtures import provider
from send_browser import xterm_includes
from spawned_by_fixtures import START, proc_pid


def external(page, base, peer, node_id, screenshots, label):
    other_sid = "11111111-2222-4333-8444-555555555555"
    other_path = peer.path.with_name(other_sid + ".jsonl")
    other_path.write_text(peer.path.read_text().replace(peer.sid, other_sid)
                          .replace("seed-", "other-").replace("earlier synthetic", "other synthetic"))
    uid = scoped(node_id, peer.uid) if node_id else peer.uid
    other_uid = scoped(node_id, native_uid(other_path)) if node_id else native_uid(other_path)
    proc = peer.root / "proc"
    proc_pid(proc, 601, "claude", ["claude"], 1, cwd=str(peer.cwd),
             env=[("HOME", str(peer.home))])
    records = peer.home / ".claude/sessions"
    records.mkdir(exist_ok=True)
    record_path = records / "601.json"

    def presence(sid, **fields):
        record_path.write_text(json.dumps({"pid": 601, "sessionId": sid,
                                          "procStart": str(START[601]), **fields}))

    def refresh():
        page.evaluate("refreshLive(true)")

    def running(expected):
        page.wait_for_function("([uid, expected]) => S.live.has(uid) === expected", arg=[uid, expected])

    presence(peer.sid)
    page.goto(base, wait_until="networkidle")
    page.locator(f'#side .item[data-uid="{uid}"]').click()
    running(True)
    page.wait_for_function("uid => !S.live.has(uid)", arg=other_uid)
    badge = page.locator(f'#side .item[data-uid="{uid}"] > .ico > .item-status')
    expect(badge).to_have_class(re.compile(r"\bvisible\b"))
    expect(badge).not_to_have_class(re.compile(r"\b(?:sdk|tmux)\b"))
    expect(page.locator("#dlive")).to_have_class(re.compile(r"\bvisible\b"))
    page.screenshot(path=str(screenshots / f"{label}-external.png"), full_page=True)

    (proc / "601/environ").write_bytes(
        f"HOME={peer.home}\0CLAUDE_CODE_SESSION_ID={other_sid}\0".encode())
    refresh()
    running(True)
    page.wait_for_function("uid => !S.live.has(uid)", arg=other_uid)
    presence(other_sid)
    refresh()
    running(False)
    page.wait_for_function("uid => S.live.has(uid)", arg=other_uid)
    (proc / "601/environ").write_bytes(("CLAUDE_CONFIG_DIR=" + str(peer.home / ".claude")).encode() + b"\0")
    presence(peer.sid)
    refresh()
    running(True)
    for fields in ({"pid": 600}, {"procStart": str(START[601] - 1)}):
        presence(peer.sid, **fields)
        refresh()
        running(False)
    presence(peer.sid)
    stat = proc / "601/stat"
    stat.write_text(stat.read_text().replace(") S ", ") Z "))
    refresh()
    running(False)
    shutil.rmtree(proc / "601")
    refresh()
    running(False)
    page.screenshot(path=str(screenshots / f"{label}-exited.png"), full_page=True)
    print(f"PASS {label}: bare Claude exact identity, native switch, inherited SID, reused/dead PID", flush=True)


def stop_empty_sdk(page, base, peer, node_id):
    dialogs = []
    def answer(dialog):
        dialogs.append(dialog.message)
        if dialog.message.startswith("停止会话"):
            dialog.accept()
        else:
            dialog.dismiss()
    on_popup(page, answer)
    page.goto(base, wait_until="networkidle")
    if page.locator("#detail .mobile-back").is_visible():
        page.locator("#detail .mobile-back").click()
    open_dialog(page)
    page.locator('input[name="new-source"][value="claude"]').check()
    if node_id:
        page.locator("#new-node").select_option(node_id)
    page.locator("#new-cwd").fill(str(peer.cwd))
    with page.expect_response("**/api/native-sdk/create") as creation:
        page.locator("#new-session-go").click()
    sid = creation.value.json()["session_id"]
    native_path = peer.projects / project_key(peer.cwd) / f"{sid}.jsonl"
    assert not native_path.exists()
    page.wait_for_function("SdkView.connected && !SdkView.discovering")
    uid = page.evaluate("S.sel")
    expect(page.locator("#sdk-send")).to_be_enabled()
    busy = page.request.post(base + "/api/term/takeover", data={"uid": uid, "force": True})
    assert busy.status == 409 and busy.json()["code"] == "sdk_session_busy", busy.text()
    with page.expect_response(lambda reply: reply.url.endswith("/api/session/conversation")
                              and reply.request.method == "POST") as saved:
        page.locator("#sdk-input").fill("停止后保留的草稿")
    assert saved.value.ok and saved.value.json()["draft"]["value"]["text"] == "停止后保留的草稿", saved.value.text()
    if not page.locator("#a-session-toggle").is_visible():
        page.locator("#a-more").click()
    with page.expect_response("**/api/native-sdk/stop") as stopped:
        page.locator("#a-session-toggle").click()
    assert stopped.value.ok and stopped.value.json()["stopped"], stopped.value.text()
    page.wait_for_function("!ConsoleUI.busy.has(S.sel) && !S.liveSdk.has(S.sel) && SdkView.readOnly")
    page.wait_for_function("uid => T.sdkSessions.some(row => row.uid === uid)", arg=uid)
    expect(page.locator("#sdk-input")).to_have_value("停止后保留的草稿")
    return uid, sid, native_path, dialogs


def discard_stopped(page, base, peer, uid, native_path, screenshots, label, *, header=False):
    row = page.locator(f'#side .item[data-uid="{uid}"]')
    if header:
        action = page.locator("#a-session-action")
        if not action.is_visible():
            page.locator("#a-more").click()
        expect(action).to_have_attribute("aria-label", "丢弃当前会话")
    else:
        if page.locator("#detail .mobile-back").is_visible():
            page.locator("#detail .mobile-back").click()
        row.click(button="right")
        action = page.locator('#item-menu [data-act="delete"]')
        expect(action).to_have_text("丢弃会话")
    page.screenshot(path=str(screenshots / f"{label}-discard-menu.png"), full_page=True)
    frames = len(peer.frames())
    with page.expect_response("**/api/native-sdk/discard") as discarded:
        action.click()
    result = discarded.value.json()
    assert discarded.value.ok and result["discarded"] and result["native_history_preserved"], result
    expect(row).to_have_count(0)
    expect(page.locator("#detail .empty")).to_have_text("已丢弃会话")
    page.screenshot(path=str(screenshots / f"{label}-discarded.png"), full_page=True)
    page.reload(wait_until="networkidle")
    pending = page.request.get(base + "/api/term/list").json()
    assert not any(row["uid"] == uid for row in pending["sdk_sessions"]), pending
    expect(row).to_have_count(0)
    assert not native_path.exists() and len(peer.frames()) == frames
    print(f"PASS {label}: stopped empty SDK is discarded without starting Claude", flush=True)


def stopped(page, base, peer, node_id, screenshots, label):
    uid, sid, native_path, dialogs = stop_empty_sdk(page, base, peer, node_id)
    if page.locator("#detail .mobile-back").is_visible():
        page.locator("#detail .mobile-back").click()
    row = page.locator(f'#side .item[data-uid="{uid}"]')
    row.click(button="right")
    expect(page.locator('#item-menu [data-run-mode="sdk"]')).to_have_text("启动SDK模式")
    page.screenshot(path=str(screenshots / f"{label}-stopped-menu.png"), full_page=True)
    with page.expect_response("**/api/term/takeover") as response:
        page.locator('#item-menu [data-act="start-cli"]').click()
    result = response.value.json()
    assert response.value.ok and result["running"] and result["declared_sid"] == sid, result
    assert result["initializes_claude"], result
    expect(page.locator("#termpane")).to_be_visible()
    page.wait_for_function("T.ws?.readyState === WebSocket.OPEN")
    xterm_includes(page, "❯" if page.viewport_size["width"] < 600 else f"FAKE_CLAUDE_READY sid=[{sid}]")
    assert page.evaluate("S.sel") == uid and not native_path.exists()
    retry = page.request.post(base + "/api/term/takeover", data={"uid": uid}).json()
    assert retry["instance_id"] == result["instance_id"], retry
    blocked = page.request.post(base + "/api/native-sdk/open", data={"uid": uid})
    assert blocked.status == 409, blocked.text()
    page.screenshot(path=str(screenshots / f"{label}-cli-connected.png"), full_page=True)
    editor = page.locator("#termpane .xterm-helper-textarea")
    editor.press_sequentially("first input in CLI")
    editor.press("Enter")
    xterm_includes(page, "> first input in CLI")
    page.locator("#a-chat").click()
    expect(page.locator("#msgs")).to_contain_text("OK: first input in CLI")
    rows = [json.loads(line) for line in native_path.read_text().splitlines()]
    assert sum(row.get("message", {}).get("content") == "first input in CLI" for row in rows) == 1
    assert all(row["sessionId"] == sid for row in rows)
    draft = page.request.get(base + "/api/session/conversation", params={"uid": uid}).json()
    assert draft["draft"]["value"]["text"] == "停止后保留的草稿", draft
    try:
        expect(page.locator("#cinput")).to_have_value("停止后保留的草稿")
    except AssertionError:
        print(page.evaluate("uid => ({composerUid, owner:composerDraftOwner(uid), text:composerDrafts.get(uid)?.text, mode:T.mode, kind:SessionContentView.kind})", uid), flush=True)
        raise
    assert page.evaluate("S.sel") == uid
    page.wait_for_function("!ConsoleUI.busy.has(S.sel)")
    assert all(message.startswith("停止会话") for message in dialogs), dialogs
    page.screenshot(path=str(screenshots / f"{label}-cli-history.png"), full_page=True)
    print(f"PASS {label}: stopped empty SDK opens CLI with original SID, draft and first input", flush=True)


def discard_after_restart(browser, binary, root, screenshots):
    peer = ClaudeFixture(root)
    context = browser.new_context(viewport={"width": 1280, "height": 900}, service_workers="block")
    try:
        page = context.new_page()
        with peer.server(binary) as base:
            uid, _, native_path, _ = stop_empty_sdk(page, base, peer, None)
        with peer.server(binary) as base:
            page.goto(base, wait_until="networkidle")
            page.locator(f'#side .item[data-uid="{uid}"]').click()
            discard_stopped(page, base, peer, uid, native_path, screenshots, "node-after-restart")
    finally:
        context.close()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=BINARY)
    parser.add_argument("--screenshots", type=Path, default=Path(tempfile.gettempdir()) / "sessiondock-claude-ownership")
    parser.add_argument("--case", choices=("external", "stopped", "discard", "all"), default="all")
    args = parser.parse_args()
    args.screenshots.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="sd-claude-ownership-") as temporary, sync_playwright() as playwright:
        root = Path(temporary)
        browser = playwright.chromium.launch(headless=True)
        try:
            pty_argv = ["/usr/bin/env", f"SESSIONDOCK_TEST_CLAUDE_ROOT={root / 'cli-home/.claude/projects'}",
                        f"SESSIONDOCK_TEST_CLAUDE_PROJECT={project_key(root / 'workspace')}",
                        sys.executable, str(REPO / "tests/fake_claude_cli.py"), "--reply"]
            file_roots = {"SESSIONDOCK_FILE_ROOTS": str(root), "SESSIONDOCK_FILE_WRITE_ROOTS": str(root)}
            with provider("claude", root, args.binary, cli="shared", pty_argv=pty_argv,
                          extra_env=file_roots) as (base, peer, extra):
                hub_root = root / "ownership-hub"
                hub_root.mkdir()
                hub = Hub(args.binary.resolve().with_name("sessiondock-hub"), hub_root,
                          [SimpleNamespace(name="ClaudeNode", token=TOKEN,
                                           port=int(extra["SESSIONDOCK_NODE_BIND"].rsplit(":", 1)[1]))])
                hub.start()
                try:
                    node_id = (root / "ids/node-id").read_text().strip()
                    for through_hub in (False, True):
                        for width, theme in ((1280, "light"), (1280, "dark"), (390, "light"), (390, "dark")):
                            label = f'{"hub" if through_hub else "node"}-{width}-{theme}'
                            context = browser.new_context(viewport={"width": width, "height": 900},
                                                          color_scheme=theme, service_workers="block")
                            context.set_default_timeout(15000)
                            errors = []
                            context.on("weberror", lambda event: errors.append(event.error.stack or str(event.error)))
                            page = context.new_page()
                            url = f"http://127.0.0.1:{hub.port}" if through_hub else base
                            scope = node_id if through_hub else None
                            try:
                                test_args = (page, url, peer, scope, args.screenshots, label)
                                if args.case in ("external", "all"):
                                    external(*test_args)
                                if args.case in ("stopped", "all"):
                                    stopped(*test_args)
                                if args.case in ("discard", "all"):
                                    if args.case == "all":
                                        page.close()
                                        page = context.new_page()
                                    uid, _, native_path, _ = stop_empty_sdk(page, url, peer, scope)
                                    discard_stopped(page, url, peer, uid, native_path, args.screenshots, label,
                                                    header=theme == "dark")
                                assert not errors, errors
                            except BaseException:
                                page.screenshot(path=str(args.screenshots / f"{label}-failed.png"), full_page=True)
                                print(page.evaluate("({uid:S.sel, sdk:SdkView.connected, busy:[...ConsoleUI.busy], live:[...S.live], sdkLive:[...S.liveSdk], receipt:T.sdkSessions, popup:document.querySelector('dialog.app-popup[open]')?.textContent})"), flush=True)
                                raise
                            finally:
                                context.close()
                finally:
                    hub.stop()
            if args.case in ("discard", "all"):
                discard_after_restart(browser, args.binary, root / "restart", args.screenshots)
        finally:
            browser.close()


if __name__ == "__main__":
    main()
