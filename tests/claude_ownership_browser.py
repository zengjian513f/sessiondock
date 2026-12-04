#!/usr/bin/env python3
"""Claude native presence and stopped SDK receipts through node/Hub Chromium."""
import argparse
import json
from pathlib import Path
import re
import shutil
import tempfile
from types import SimpleNamespace

from playwright.sync_api import expect, sync_playwright
from claude_sdk_fixtures import native_uid
from history_fixtures import BINARY
from hub_fixtures import Hub, scoped
from new_session_model_browser import open_dialog
from node_auth_fixtures import TOKEN
from popups import on_popup
from sdk_start_stop_fixtures import provider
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


def stopped(page, base, peer, node_id, screenshots, label):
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
    with page.expect_response("**/api/native-sdk/create"):
        page.locator("#new-session-go").click()
    page.wait_for_function("SdkView.connected && !SdkView.discovering")
    uid = page.evaluate("S.sel")
    expect(page.locator("#sdk-send")).to_be_enabled()
    page.locator("#sdk-input").fill("停止后保留的草稿")
    if not page.locator("#a-session-toggle").is_visible():
        page.locator("#a-more").click()
    with page.expect_response("**/api/native-sdk/stop"):
        page.locator("#a-session-toggle").click()
    page.wait_for_function("!ConsoleUI.busy.has(S.sel) && !S.liveSdk.has(S.sel) && SdkView.readOnly")
    page.wait_for_function("uid => T.sdkSessions.some(row => row.uid === uid)", arg=uid)
    expect(page.locator("#sdk-input")).to_have_value("停止后保留的草稿")
    if page.locator("#detail .mobile-back").is_visible():
        page.locator("#detail .mobile-back").click()
    row = page.locator(f'#side .item[data-uid="{uid}"]')
    row.click(button="right")
    expect(page.locator('#item-menu [data-run-mode="sdk"]')).to_have_text("启动SDK模式")
    page.screenshot(path=str(screenshots / f"{label}-stopped-menu.png"), full_page=True)
    with page.expect_response("**/api/term/takeover") as response:
        page.locator('#item-menu [data-act="start-cli"]').click()
    assert response.value.status == 404, response.value.text()
    page.wait_for_function("!ConsoleUI.busy.has(S.sel)")
    assert any("原生会话身份缺失" in message for message in dialogs), dialogs
    assert not any("先停止当前SDK模式" in message for message in dialogs), dialogs
    page.screenshot(path=str(screenshots / f"{label}-empty-native.png"), full_page=True)
    print(f"PASS {label}: stopped empty SDK receipt keeps draft, no SDK-switch warning or second stop", flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=BINARY)
    parser.add_argument("--screenshots", type=Path, default=Path(tempfile.gettempdir()) / "sessiondock-claude-ownership")
    parser.add_argument("--case", choices=("external", "stopped", "all"), default="all")
    args = parser.parse_args()
    args.screenshots.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="sd-claude-ownership-") as temporary, sync_playwright() as playwright:
        root = Path(temporary)
        browser = playwright.chromium.launch(headless=True)
        try:
            with provider("claude", root, args.binary, cli="shared") as (base, peer, extra):
                hub_root = root / "ownership-hub"
                hub_root.mkdir()
                hub = Hub(args.binary.resolve().with_name("sessiondock-hub"), hub_root,
                          [SimpleNamespace(name="ClaudeNode", token=TOKEN,
                                           port=int(extra["SESSIONDOCK_NODE_BIND"].rsplit(":", 1)[1]))])
                hub.start()
                try:
                    node_id = (root / "ids/node-id").read_text().strip()
                    for through_hub in (False, True):
                        for width, theme in ((1280, "light"), (390, "dark")):
                            label = f'{"hub" if through_hub else "node"}-{width}-{theme}'
                            context = browser.new_context(viewport={"width": width, "height": 900},
                                                          color_scheme=theme, service_workers="block")
                            page = context.new_page()
                            page.set_default_timeout(15000)
                            errors = []
                            page.on("pageerror", lambda error: errors.append(str(error)))
                            url = f"http://127.0.0.1:{hub.port}" if through_hub else base
                            try:
                                for name, test in (("external", external), ("stopped", stopped)):
                                    if args.case in (name, "all"):
                                        test(page, url, peer, node_id if through_hub else None, args.screenshots, label)
                                assert not errors, errors
                            except BaseException:
                                page.screenshot(path=str(args.screenshots / f"{label}-failed.png"), full_page=True)
                                print(page.evaluate("({uid:S.sel, sdk:SdkView.connected, busy:[...ConsoleUI.busy], live:[...S.live], sdkLive:[...S.liveSdk], receipt:T.sdkSessions, popup:document.querySelector('dialog.app-popup[open]')?.textContent})"), flush=True)
                                raise
                            finally:
                                context.close()
                finally:
                    hub.stop()
        finally:
            browser.close()


if __name__ == "__main__":
    main()
