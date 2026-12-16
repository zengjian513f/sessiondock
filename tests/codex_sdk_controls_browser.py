#!/usr/bin/env python3
"""SDK modes, policies and native shell controls through Chromium.

Private fake app-server only: no shell, model, CLI, account or production data.
Exercises desktop/mobile, light/dark, actual controls and slash commands, live
settings notifications, separate goal controls, failures preserving drafts, reload and daemon reconnect.
"""
from __future__ import annotations

import argparse
import asyncio
import base64
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from playwright.sync_api import expect, sync_playwright

from codex_sdk_browser import THREAD, build, server
from sdk_ui_fixtures import start_sdk
from codex_sdk_fixtures import FakeAppServer
from history_fixtures import BINARY, REPO, codex_message, encoded


class ControlsServer(FakeAppServer):
    def __init__(self, *args):
        super().__init__(*args)
        self.settings.update(approvalPolicy="on-request", sandboxPolicy={"type": "readOnly", "networkAccess": False},
                             serviceTier="priority",
                             collaborationMode={"mode": "default", "settings": {"model": "fake-sol", "reasoning_effort": "high", "developer_instructions": None}})

    reject_policy = False

    async def _handle(self, writer, message):
        method, mid, params = message.get("method"), message.get("id"), message.get("params") or {}
        async def reply(result):
            await self.send(writer, {"id": mid, "result": result})
        if method == "thread/resume":
            await reply({"thread": {"id": self.thread_id, "status": {"type": "idle"}, "turns": []},
                         "model": self.settings["model"], "reasoningEffort": self.settings["effort"],
                         "approvalPolicy": self.settings["approvalPolicy"], "sandbox": self.settings["sandboxPolicy"],
                         "serviceTier": self.settings.get("serviceTier"),
                         "collaborationMode": self.settings["collaborationMode"]})
        elif method == "model/list":
            extra = [
                {"id": "fake-nova", "model": "fake-nova", "displayName": "Nova Spark Preview", "isDefault": False,
                 "supportedReasoningEfforts": [{"reasoningEffort": "medium"}],
                 "defaultReasoningEffort": "medium", "serviceTiers": []},
                *[
                    {"id": f"fake-extra-{i}", "model": f"fake-extra-{i}", "displayName": f"Fake Extra {i}", "isDefault": False,
                     "supportedReasoningEfforts": [{"reasoningEffort": "low"}],
                     "defaultReasoningEffort": "low", "serviceTiers": []}
                    for i in range(1, 9)
                ],
            ]
            await reply({"data": [
                {"id": "fake-sol", "model": "fake-sol", "displayName": "Fake Sol", "isDefault": True,
                 "supportedReasoningEfforts": [{"reasoningEffort": "low"}, {"reasoningEffort": "high"}],
                 "defaultReasoningEffort": "low", "defaultServiceTier": "ultrafast",
                 "serviceTiers": [{"id": "priority", "name": "Fast", "description": "Faster responses"},
                                  {"id": "ultrafast", "name": "Ultrafast", "description": "Fastest responses"}]},
                {"id": "fake-luna", "model": "fake-luna", "displayName": "Fake Luna", "isDefault": False,
                 "supportedReasoningEfforts": [{"reasoningEffort": "medium"}],
                 "defaultReasoningEffort": "medium", "serviceTiers": []},
                *extra], "nextCursor": None})
        elif method == "thread/settings/update":
            if self.reject_policy:
                await self.send(writer, {"id": mid, "error": {"code": -32000, "message": "Synthetic policy rejected"}})
                return
            self.settings.update({key: params[key] for key in ("model", "effort", "approvalPolicy", "sandboxPolicy", "collaborationMode", "serviceTier") if key in params})
            await self.notify("thread/settings/updated", {"threadSettings": self.settings.copy()})
            await reply({})
        elif method == "thread/shellCommand":
            if params["command"] == "synthetic-error":
                await self.send(writer, {"id": mid, "error": {"code": -32000, "message": "Synthetic shell failed"}})
                return
            await reply({})
            command = {"id": f"shell-{len(self.methods(method))}", "type": "commandExecution", "command": params["command"],
                       "status": "inProgress", "aggregatedOutput": "", "exitCode": None, "durationMs": None}
            await self.notify("item/started", {"turnId": "shell-turn", "item": command})
            await self.notify("item/commandExecution/outputDelta", {"turnId": "shell-turn", "itemId": command["id"], "delta": "synthetic shell output\n"})
            await self.notify("item/completed", {"turnId": "shell-turn", "item": {**command, "status": "completed", "aggregatedOutput": "synthetic shell output\n", "exitCode": 0, "durationMs": 10}})
        else:
            await super()._handle(writer, message)

    def external_settings(self):
        async def update():
            self.settings['approvalPolicy'] = 'on-request'
            await self.notify('thread/settings/updated', {'threadSettings': self.settings.copy()})
        asyncio.run_coroutine_threadsafe(update(), self.loop).result(timeout=5)

    def set_settings(self, model, effort):
        asyncio.run_coroutine_threadsafe(self.notify('thread/settings/updated', {
            'threadSettings': {**self.settings, 'model': model, 'effort': effort}}), self.loop).result(timeout=5)

    def disconnect(self):
        async def close():
            for writer in list(self.clients):
                writer.close()
                await writer.wait_closed()
        asyncio.run_coroutine_threadsafe(close(), self.loop).result(timeout=5)


def exercise(browser, base, corpus, fake, width, theme, screenshots):
    label = f"{width}-{theme}"
    print(label + ": mode / policies / shell / failures / reconnect", flush=True)
    context = browser.new_context(viewport={"width": width, "height": 844 if width < 500 else 900}, color_scheme=theme, service_workers="block")
    context.route("**/*", lambda route: route.continue_() if route.request.url.startswith(base + "/") else route.abort())
    page = context.new_page()
    page.set_default_timeout(10000)
    errors, uploads = [], []
    page.on("pageerror", lambda error: errors.append(str(error)))
    page.on("request", lambda request: uploads.append(request.url)
            if "/api/session/conversation/attachment" in request.url else None)
    page.goto(base, wait_until="domcontentloaded")
    page.locator(f'#side .item[data-uid="{corpus.uid("sdk")}"]').click()
    start_sdk(page)
    expect(page.locator("#sdk-input")).to_be_visible()
    mode, box = page.locator("#sdk-mode"), page.locator("#sdk-input")
    expect(mode).to_have_value(fake.settings["collaborationMode"]["mode"])
    shell = page.locator('.sdk-history .user-shell-command')
    expect(shell).to_have_count(1)
    expect(shell).to_contain_text('command not found')
    expect(shell).not_to_contain_text('<user_shell_command>')
    expect(shell).to_contain_text('127')
    if screenshots:
        page.screenshot(path=str(screenshots / (label + '-native-shell.png')))
    def check_mode_label():
        # Account for both text padding and the native dropdown arrow.
        assert mode.evaluate("""el => {
            const style = getComputedStyle(el);
            const ctx = document.createElement('canvas').getContext('2d');
            ctx.font = style.font;
            const textWidth = ctx.measureText(el.selectedOptions[0].textContent).width;
            return textWidth + parseFloat(style.paddingLeft) + parseFloat(style.paddingRight) + (style.appearance === "none" ? 0 : 24) <= el.clientWidth;
        }"""), 'selected collaboration mode must fit without an ellipsis'
        row = page.locator('.sdk-pane .sdk-status-row')
        assert row.evaluate('el => el.scrollWidth <= el.clientWidth && el.offsetHeight <= 30')

    starts = len(fake.methods("turn/start"))
    tier = page.locator('#sdk-tier')
    def choose_tier(value):
        if not tier.is_visible(): page.locator('#sdk-more').click()
        tier.select_option(value)
        expect(tier).to_have_value(value)
        expect(tier).to_be_enabled()
        assert fake.methods('thread/settings/update')[-1]['params'] == {'threadId': THREAD, 'serviceTier': value}
        page.keyboard.press('Escape')
    expect(tier).to_have_value(fake.settings['serviceTier'])
    expect(tier.locator('option:checked')).to_have_text('Fast')
    box.fill('尚未发送的草稿 / tier choice')
    for value in ('ultrafast', 'default', 'priority'):
        choose_tier(value)
        expect(box).to_have_value('尚未发送的草稿 / tier choice')
    assert len(fake.methods('turn/start')) == starts
    if screenshots:
        page.screenshot(path=str(screenshots / (label + '-tier.png')))
    fake.reject_policy = True
    if not tier.is_visible(): page.locator('#sdk-more').click()
    tier.select_option('ultrafast')
    expect(page.locator('.sdk-input-feedback')).to_contain_text('切换服务档位失败')
    expect(tier).to_have_value('priority')
    expect(tier).to_be_enabled()
    fake.reject_policy = False
    for value in ('future-tier', None, 'priority'):
        asyncio.run_coroutine_threadsafe(fake.notify('thread/settings/updated', {
            'threadSettings': {**fake.settings, 'serviceTier': value}}), fake.loop).result(timeout=5)
        expect(tier).to_have_value(value or 'default')
    page.keyboard.press('Escape')
    box.fill('')
    if not mode.is_visible(): page.locator('#sdk-more').click()
    check_mode_label()
    mode.select_option("plan")
    page.wait_for_function("CodexSdkView.summary?.settings?.collaborationMode?.mode === 'plan'")
    expect(mode).to_have_value("plan")
    check_mode_label()
    if screenshots:
        page.screenshot(path=str(screenshots / (label + "-mode-label.png")))
    changed = fake.methods("thread/settings/update")[-1]["params"]
    assert changed["collaborationMode"]["settings"] == {"model": "fake-sol", "reasoning_effort": "high", "developer_instructions": None}, changed
    assert "approvalPolicy" not in changed and "sandboxPolicy" not in changed

    def send(text):
        box.fill(text)
        page.locator("#sdk-send").click()

    send("/default")
    expect(mode).to_have_value("default")
    expect(box).to_have_value("")
    if not all(page.locator(f'#sdk-control-{kind}').is_visible() for kind in ('approval', 'sandbox')):
        page.locator('#sdk-more').click()
    dialog = page.locator("#sdk-permissions")
    expect(page.locator('#sdk-control-approval')).to_be_visible()
    expect(page.locator('#sdk-control-sandbox')).to_be_visible()
    expect(dialog.locator('#sdk-shell-command, #sdk-shell-run')).to_have_count(0)
    expect(dialog).not_to_contain_text('直接执行命令')
    expect(page.locator('#sdk-controls')).to_have_count(0)
    expect(page.locator('#sdk-goal')).to_be_visible()
    expect(dialog).not_to_contain_text('目标')
    expect(dialog.locator('#sdk-permission-save')).to_have_count(0)
    approval = page.locator('#sdk-control-approval')
    sandbox = page.locator('#sdk-control-sandbox')
    assert approval.evaluate('e => e instanceof HTMLSelectElement')
    assert sandbox.evaluate('e => e instanceof HTMLSelectElement')
    expect(page.locator('[id^="sdk-policy-"]')).to_have_count(0)
    approval.select_option('never')
    expect(approval).to_have_value('never')
    expect(approval).to_be_enabled()
    changed = fake.methods('thread/settings/update')[-1]['params']
    assert changed['approvalPolicy'] == 'never' and 'sandboxPolicy' not in changed
    fake.reject_policy = True
    if not approval.is_visible(): page.locator('#sdk-more').click()
    approval.select_option('untrusted')
    expect(page.locator('.sdk-input-feedback')).to_contain_text('Synthetic policy rejected')
    expect(approval).to_have_value('never')
    expect(approval).to_be_enabled()
    fake.reject_policy = False
    page.keyboard.press('Escape')
    if not sandbox.is_visible(): page.locator('#sdk-more').click()
    sandbox.select_option('workspaceWrite')
    expect(sandbox).to_have_value('workspaceWrite')
    expect(sandbox).to_be_enabled()
    assert fake.settings['sandboxPolicy'] == {'type': 'workspaceWrite'}
    fake.external_settings()
    expect(approval).to_have_value('on-request')
    if screenshots:
        page.screenshot(path=str(screenshots / (label + '-settings.png')))
    page.locator('#sdk-input').click()

    send('/unknown-goal-command')
    expect(page.locator('.sdk-input-feedback')).to_contain_text('不支持的命令')
    expect(box).to_have_value('/unknown-goal-command')
    assert not [row for row in fake.received if row.get('method', '').startswith('thread/goal/')
                and row['method'] != 'thread/goal/get']
    send('/help')
    expect(page.locator('.sdk-input-feedback')).to_contain_text('/goal resume')
    expect(page.locator('.sdk-input-feedback')).to_contain_text('/usage')
    expect(page.locator('.sdk-input-feedback')).to_contain_text('/context')

    # Model picker preserves displayName and supports multi-keyword search by displayName.
    model_pick = page.locator('#sdk-model-pick')
    if not model_pick.is_visible():
        page.locator('#sdk-more').click()
    expect(model_pick).to_contain_text('Fake Sol')
    model_pick.click()
    model_menu = page.locator('#sdk-model-menu')
    expect(model_menu).to_be_visible()
    model_search = model_menu.locator('.new-model-search')
    expect(model_search).to_be_visible()
    model_search.fill('preview nova')
    matches = model_menu.locator('.new-model-options [role="option"]')
    expect(matches).to_have_count(1)
    expect(matches.first).to_contain_text('Nova Spark Preview')
    expect(matches.first).to_contain_text('fake-nova')
    model_search.fill('')
    page.keyboard.press('Escape')
    if page.locator('#sdk-more-menu').is_visible():
        page.keyboard.press('Escape')

    # /usage and /context refresh limits without sending a turn or erroring.
    for cmd in ('/usage', '/context'):
        with page.expect_response(lambda r: '/api/codex-sdk/limits' in r.url) as limits_res:
            send(cmd)
        assert limits_res.value.ok, limits_res.value.text()
        expect(box).to_have_value('')
        expect(page.locator('.sdk-input-feedback')).not_to_contain_text('不支持的命令')

    # Slash commands execute before draft attachment upload and leave staged files untouched.
    page.route('**/api/session/conversation/attachment*', lambda route: route.fulfill(status=503, body='paused'))
    try:
        page.locator('#sdk-add').click()
        with page.expect_file_chooser() as chooser:
            page.locator('#sdk-attach-menu [data-attach=image]').click()
        pixel = base64.b64decode('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+jRZkAAAAASUVORK5CYII=')
        chooser.value.set_files({'name': 'slash-draft.png', 'mimeType': 'image/png', 'buffer': pixel})
        expect(page.locator('#sdk-compose-items')).to_contain_text('slash-draft.png')
        expect(page.locator('#sdk-compose-items .draft-card.failed')).to_have_count(1)
        page.evaluate("""() => {
            window.__collectCalls = 0;
            if (!CodexSdkCompose.__origCollect) CodexSdkCompose.__origCollect = CodexSdkCompose.collect;
            CodexSdkCompose.collect = function(...args) {
                window.__collectCalls++;
                return CodexSdkCompose.__origCollect.apply(this, args);
            };
        }""")
        uploads_before = len(uploads)
        send('/status')
        expect(box).to_have_value('')
        expect(page.locator('.sdk-input-feedback')).to_contain_text('模型：')
        assert len(uploads) == uploads_before, f'slash command uploaded staged draft attachment: {uploads[uploads_before:]}'
        assert page.evaluate('window.__collectCalls') == 0, 'slash command invoked CodexSdkCompose.collect'
        expect(page.locator('#sdk-compose-items')).to_contain_text('slash-draft.png')
        page.locator('#sdk-compose-items .draft-remove').first.click()
        expect(page.locator('#sdk-compose-items .draft-card')).to_have_count(0)
    finally:
        page.evaluate('() => { if (CodexSdkCompose.__origCollect) CodexSdkCompose.collect = CodexSdkCompose.__origCollect; }')
        page.unroute('**/api/session/conversation/attachment*')
    normal_color = box.evaluate('(el) => getComputedStyle(el).color')
    box.fill('!')
    expect(box).to_have_class('shell-mode')
    assert box.evaluate('(el) => getComputedStyle(el).color') != normal_color
    box.fill('ordinary text')
    expect(box).not_to_have_class('shell-mode')
    for empty in ["!", "/shell"]:
        send(empty)
        expect(page.locator(".sdk-input-feedback")).to_contain_text("用法")
        expect(box).to_have_value(empty)
        expect(page.locator("#sdk-controls-dialog")).to_have_count(0)
    send("!printf 'synthetic output' | cat")
    expect(box).to_have_value("")
    expect(page.locator(".sdk-live")).to_contain_text("synthetic shell output")
    assert fake.methods("thread/shellCommand")[-1]["params"]["command"] == "printf 'synthetic output' | cat"
    send("/shell synthetic-error")
    expect(page.locator(".sdk-input-feedback")).to_contain_text("Synthetic shell failed")
    expect(box).to_have_value("/shell synthetic-error")
    send("/unknown-control")
    expect(page.locator(".sdk-input-feedback")).to_contain_text("不支持的命令")
    expect(box).to_have_value("/unknown-control")
    assert len(fake.methods("turn/start")) == starts, "a control became a model message"
    if screenshots:
        page.screenshot(path=str(screenshots / (label + "-shell-error.png")))
    send("/permissions")
    expect(approval).to_be_focused()
    expect(box).to_have_value("")
    expect(approval).to_have_value('on-request')
    page.keyboard.press('Escape')
    page.wait_for_function("""uid => {
        const draft = typeof composerDrafts !== 'undefined' && composerDrafts.get(composerDraftOwner(uid));
        return !draft || (draft.text === '' && draft.editVersion === draft.savedVersion);
    }""", arg=corpus.uid("sdk"))
    page.reload(wait_until="domcontentloaded")
    expect(page.locator("#sdk-input")).to_be_visible()
    expect(page.locator("#sdk-mode")).to_have_value("default")
    expect(page.locator('#sdk-tier')).to_have_value('priority')
    expect(page.locator("#sdk-input")).to_have_value("")
    # A reset reconnects to this same thread and reads its current controls.
    resumed = len(fake.methods("thread/resume"))
    # A known SDK reconnects through its events endpoint without issuing open.
    with page.expect_response(lambda r: '/api/codex-sdk/events?' in r.url) as reopened:
        fake.disconnect()
    assert reopened.value.ok
    page.wait_for_function('CodexSdkView.connected')
    assert len(fake.methods("thread/resume")) > resumed
    expect(page.locator('#sdk-tier')).to_have_value('priority')
    expect(page.locator("#sdk-mode")).to_have_value("default")
    if not page.locator('#sdk-control-approval').is_visible(): page.locator('#sdk-more').click()
    expect(page.locator('#sdk-control-sandbox')).to_have_value('workspaceWrite')
    page.keyboard.press('Escape')
    assert not errors, errors
    context.close()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=BINARY)
    parser.add_argument("--screenshots", type=Path)
    args = parser.parse_args()
    if args.screenshots:
        args.screenshots.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="sd-sdk-controls-") as temporary:
        root = Path(temporary)
        corpus = build(root)
        envelope = "<user_shell_command>\n<command>\n命令为什么不让它直接在composer里，而要专门开一个窗口？\n</command>\n<result>\nExit code: 127\nDuration: 0.1262 seconds\nOutput:\nzsh:1: command not found: 命令为什么不让它直接在composer里，而要专门开一个窗口？\n</result>\n</user_shell_command>"
        with corpus.paths['sdk'].open('ab') as file:
            file.write(encoded(codex_message('user', envelope)))
        for name in ('state', 'host', 'ledger'):
            (root / name).mkdir(mode=0o700)
        config = root / 'launcher.json'
        config.write_text(json.dumps({
            'schema': 2,
            'host_binary': str(args.binary.resolve().with_name('ptyhost')),
            'host_dir': str(root / 'host'),
            'profiles': [{'id': 'codex-cli', 'source': 'codex', 'executable': sys.executable,
                          'args': [str(REPO / 'tests/fake_model_cli.py')]}],
        }))
        config.chmod(0o600)
        subprocess.run([str(args.binary.resolve()), '--initialize-lifecycle', str(root / 'ledger')],
                       check=True, capture_output=True, timeout=20)
        extra_env = {
            'SESSIONDOCK_STATE_DIR': str(root / 'state'),
            'SESSIONDOCK_PTYHOST_DIR': str(root / 'host'),
            'SESSIONDOCK_LIFECYCLE_DIR': str(root / 'ledger'),
            'SESSIONDOCK_LAUNCHER_CONFIG': str(config),
            'SESSIONDOCK_FILE_ROOTS': str(root),
            'SESSIONDOCK_FILE_WRITE_ROOTS': str(root),
        }
        app_socket = root / "app.sock"
        with ControlsServer(app_socket, corpus.paths["sdk"], THREAD) as fake, server(corpus, args.binary, app_socket, extra_env) as base:
            with sync_playwright() as playwright:
                browser = playwright.chromium.launch(headless=True)
                try:
                    for width, theme in ((1280, "light"), (390, "dark"), (1280, "dark"), (390, "light"), (320, "light"), (320, "dark")):
                        exercise(browser, base, corpus, fake, width, theme, args.screenshots)
                finally:
                    browser.close()
    print("PASS SDK controls: native mode/policy settings, flat action menu, separate goal controls, shell output, errors, reload and reconnect in desktop/mobile light/dark")


if __name__ == "__main__":
    main()
