#!/usr/bin/env python3
"""Message headers, raw copy and user-bubble revert/fork actions and restored drafts through node/Hub Chromium."""
from __future__ import annotations
import argparse
import asyncio
import json
from pathlib import Path
import tempfile
from types import SimpleNamespace
from playwright.sync_api import expect, sync_playwright
from codex_sdk_actions_browser import ActionsServer, THREAD, TURN1, TURN2, build, environment
from codex_sdk_browser import server
from codex_sdk_compose_browser import saved
from history_fixtures import BINARY, codex_row, encoded
from hub_fixtures import Hub, free_port
from node_auth_fixtures import TOKEN, node_env
from sdk_ui_fixtures import start_sdk

TURN3 = '01a1a000-0000-7000-8000-000000000003'
LATER_QUESTION = '第三轮：这是分支点之后的对话，不能进入新分支'
LATER_ANSWER = '第三轮回答 Later conversation must remain only in the source'
STEER = '执行中追加：继续检查，但保留前面的对话'
BEFORE_STEER = '追加前的进度'
BOOTSTRAP = 'Synthetic startup context before the first input'

TEXT = ('[报告链接](https://example.test/report?x=1&y=2#section) · [源码](/synthetic/project/main.rs:42)\n'
        '第二轮 remove this question · 请检查真实长度的项目路径 /workspace/projects/sessiondock/long-project-name\n保留中文、换行及 `quoted code`，重新编辑后发送。'
        + '\n\n'.join(f'\n第 {i} 段：检查多行绿气泡的消息顶部操作在展开和收起后仍然可用。' for i in range(16)))
FORK = '01a1adc0-0000-7000-8000-000000000099'
FORK_ASSIST = '01a1adc0-0000-7000-8000-000000000098'
ROLLOUT = '01a1adc0-0000-7000-8000-000000000100'


def aligned(bubble):
    header = bubble.locator('.message-header')
    header.get_by_role('button', name='复制消息原文').hover()
    expect(header).to_be_visible()
    header_box, body_box = header.bounding_box(), bubble.locator('.mb').bounding_box()
    assert header_box['y'] + header_box['height'] <= body_box['y'] + 1
    assert header_box['x'] >= 0
    for button in header.get_by_role('button').all():
        bounds = button.bounding_box()
        assert bounds['x'] >= header_box['x'] and bounds['x'] + bounds['width'] <= header_box['x'] + header_box['width'] + 1


class MessageServer(ActionsServer):
    async def _handle(self, writer, message):
        method, params = message.get('method'), message.get('params') or {}
        if method == 'thread/fork':
            assert params == {'threadId': THREAD, 'excludeTurns': True, 'lastTurnId': TURN2}
            fork_id = FORK_ASSIST if getattr(self, 'use_assist_fork', False) else FORK
            rows = [json.loads(line) for line in self.source_path.read_text().splitlines()]
            fork_path = self.source_path.parent / f'rollout-2026-10-17T12-00-00-{fork_id}.jsonl'
            meta = codex_row('session_meta', {'id': fork_id, 'forked_from_id': THREAD,
                'cwd': '/synthetic/sdk-actions/项目-long-workspace', 'timestamp': '2026-10-17T12:00:00Z',
                'history_mode': 'paginated', 'history_base': {'thread_id': THREAD,
                    'end_byte_offset': self.source_path.stat().st_size, 'end_ordinal_exclusive': len(rows)}}, len(rows))
            fork_path.write_bytes(encoded(meta))
            if fork_id == FORK:
                self.fork_path = fork_path
            self.paths[fork_id] = fork_path
            await self.send(writer, {'id': message['id'], 'result': {'thread': {
                'id': fork_id, 'path': str(fork_path), 'cwd': meta['payload']['cwd'],
                'createdAt': 1792238400, 'status': {'type': 'idle'}, 'turns': []},
                'model': 'fake-sol', 'reasoningEffort': 'high'}})
            return
        if method == 'thread/revert' and params.get('threadId') in {FORK, FORK_ASSIST}:
            fork_id = params['threadId']
            assert params['beforeTurnId'] == TURN2
            rows = [json.loads(line) for line in self.source_path.read_text().splitlines()]
            stop = next(i for i, row in enumerate(rows) if row.get('type') == 'turn_context' and row['payload']['turn_id'] == TURN2)
            # Codex 0.163 reverts inside inherited history by rotating this
            # same thread to a shorter prefix of the same physical ancestor.
            base_fork = self.paths[fork_id]
            meta = json.loads(base_fork.read_text())
            meta['ordinal'] = stop
            meta['payload']['timestamp'] = '2026-10-17T12:00:00.100Z'
            meta['payload']['history_base'].update(end_byte_offset=len(b''.join(encoded(row) for row in rows[:stop])),
                                                  end_ordinal_exclusive=stop)
            path = base_fork.with_name(f'rollout-2026-10-17T12-00-00-{fork_id}_{ROLLOUT}.jsonl')
            path.write_bytes(encoded(meta))
            self.paths[fork_id] = path
            await self.notify('thread/reverted', {'threadId': fork_id})
            await self.send(writer, {'id': message['id'], 'result': {'thread': {
                'id': fork_id, 'path': str(path), 'cwd': meta['payload']['cwd'],
                'createdAt': 1792238400, 'status': {'type': 'idle'}, 'turns': []}}})
            return
        if method == 'thread/revert' and params.get('threadId') == THREAD:
            assert params['beforeTurnId'] == TURN2
            self.revert_count = getattr(self, 'revert_count', 0) + 1
            minute = self.revert_count - 1
            rows = [json.loads(line) for line in self.source_path.read_text().splitlines()]
            stop = next(i for i, row in enumerate(rows) if row.get('type') == 'turn_context' and row['payload']['turn_id'] == TURN2)
            meta = json.loads(json.dumps(rows[0]))
            meta['ordinal'] = stop
            meta['payload'].update(timestamp=f'2026-10-18T12:{minute:02}:00Z', history_mode='paginated',
                history_base={'thread_id': THREAD, 'end_byte_offset': len(self.retained), 'end_ordinal_exclusive': stop})
            path = self.source_path.with_name(f'rollout-2026-10-18T12-{minute:02}-00-{THREAD}_{ROLLOUT}.jsonl')
            path.write_bytes(encoded(meta))
            self.paths[THREAD] = path
            await self.notify('thread/reverted', {'threadId': THREAD})
            await self.send(writer, {'id': message['id'], 'result': {'thread': {
                'id': THREAD, 'path': str(path), 'cwd': meta['payload']['cwd'],
                'createdAt': 1792324800, 'status': {'type': 'idle'}, 'turns': []}}})
            return
        await super()._handle(writer, message)


def exercise(browser, base, fake, width, theme, screenshots, label):
    context = browser.new_context(viewport={'width': width, 'height': 844}, color_scheme=theme, service_workers='block')
    context.route('**/*', lambda route: route.continue_() if route.request.url.startswith(base + '/') else route.abort())
    page = context.new_page(); errors = []
    page.on('pageerror', lambda error: errors.append(str(error)))
    page.goto(base, wait_until='networkidle')
    page.locator('#side .item').filter(has_text='第一轮 retained question').first.click()
    start_sdk(page)
    page.wait_for_function('CodexSdkView.connected && !!CodexSdkView.historyData')
    source = page.evaluate('S.sel')
    source_title = page.locator('.dhead h2').inner_text()
    context.grant_permissions(['clipboard-read', 'clipboard-write'])

    def check_steer():
        initial = page.locator('.sdk-history .msg[data-role="user"]').filter(has_text='第一轮 retained question')
        steer = page.locator('.sdk-history .msg[data-role="user"]').filter(has_text=STEER)
        aligned(initial)
        expect(initial.locator('.sdk-bubble-menu')).to_be_visible()
        expect(page.locator('.sdk-history')).not_to_contain_text(BOOTSTRAP)
        initial.get_by_role('button', name='回退', exact=True).click()
        page.locator('dialog[open]').get_by_role('button', name='取消', exact=True).click()
        assert not fake.methods('thread/revert')
        steer.get_by_role('button', name='复制消息原文').hover()
        expect(steer.locator('.sdk-bubble-menu')).to_have_count(0)
        steer.get_by_role('button', name='复制消息原文').click()
        assert page.evaluate('navigator.clipboard.readText()') == STEER
        expect(page.locator('.sdk-history .msg[data-role="assistant"]').filter(has_text=BEFORE_STEER)
               .get_by_role('button', name='从此处创建分支', exact=True)).to_have_count(0)
        if screenshots: page.screenshot(path=str(screenshots/f'{label}-steer.png'))
    check_steer()
    page.reload(wait_until='networkidle')
    check_steer()
    page.locator('#sdk-input').fill('/revert')
    page.locator('#sdk-send').click()
    choices = page.locator('#sdk-revert-turn option')
    expect(choices).to_have_count(3)
    assert choices.evaluate_all('(options) => options.map(option => option.value)') == [TURN3, TURN2, TURN1]
    if screenshots: page.screenshot(path=str(screenshots/f'{label}-revert-list.png'))
    page.locator('#sdk-action-dialog').get_by_role('button', name='取消', exact=True).click()
    assert not fake.methods('thread/revert')
    def bubble():
        return page.locator('.sdk-history .msg[data-role="user"]').filter(has_text='第二轮 remove this question')
    def menu():
        aligned(bubble())
        actions = bubble().locator('.sdk-bubble-menu')
        expect(actions).to_be_visible()
        return actions
    bubble().get_by_role('button', name='复制消息原文').click()
    assert page.evaluate('navigator.clipboard.readText()') == TEXT
    expect(bubble().locator('time')).to_have_attribute('datetime', '2026-09-11T10:00:00.000Z')
    aligned(page.locator('.sdk-history .msg[data-role="user"]').first)
    aligned(bubble())
    if screenshots: page.screenshot(path=str(screenshots/f'{label}-collapsed.png'))
    bubble().get_by_role('button', name='展开全文', exact=False).click()
    aligned(bubble())
    if screenshots: page.screenshot(path=str(screenshots/f'{label}-expanded.png'))
    bubble().get_by_role('button', name='收起', exact=True).click()
    aligned(bubble())
    popup = menu()
    if screenshots: page.screenshot(path=str(screenshots/f'{label}-menu.png'))
    original = fake.source_path.read_bytes()
    requests = []
    page.on('request', lambda request: requests.append(request.url)
            if request.url.endswith(('/api/codex-sdk/fork', '/api/codex-sdk/revert')) else None)
    page.locator('#sdk-input').fill('取消分支时保留的草稿')
    popup.get_by_role('button', name='分支', exact=True).click()
    confirmation = page.locator('dialog.app-popup[open]')
    expect(confirmation).to_contain_text('原会话保持不变')
    assert not requests and fake.source_path.read_bytes() == original
    if screenshots: page.screenshot(path=str(screenshots/f'{label}-fork-confirm.png'))
    confirmation.get_by_role('button', name='取消', exact=True).click()
    expect(page.locator('#sdk-input')).to_have_value('取消分支时保留的草稿')
    assert page.evaluate('S.sel') == source and not requests
    page.locator('#sdk-input').fill('')
    with page.expect_response(lambda response: response.url.endswith('/api/codex-sdk/fork')) as fork_response:
        popup.get_by_role('button', name='分支', exact=True).click()
        confirmation.get_by_role('button', name='分支', exact=True).click()
    fork_result = fork_response.value.json()
    assert fork_result['raw']['thread']['path'] == str(fake.paths[FORK]), fork_result
    page.wait_for_function('uid => S.sel !== uid', arg=source)
    branch = page.evaluate('S.sel')
    assert branch.endswith(fork_result['uid'].split(':', 1)[1]), (branch, fork_result)
    assert len(fake.methods('thread/fork')) == 1
    assert fake.source_path.read_bytes() == original
    assert fake.fork_path.is_file() and fake.paths[FORK].is_file()
    expect(page.locator('#side .item')).to_have_count(2)
    expect(page.locator('#sdk-input')).to_have_value(TEXT)
    expect(page.locator('.sdk-history')).to_contain_text('retained answer')
    expect(page.locator('.sdk-history')).not_to_contain_text('remove this answer')
    expect(page.locator('.sdk-history')).not_to_contain_text(LATER_QUESTION)
    expect(page.locator('.sdk-history')).not_to_contain_text(LATER_ANSWER)
    if screenshots: page.screenshot(path=str(screenshots/f'{label}-forked.png'))
    assert fake.methods('thread/fork')[-1]['params']['lastTurnId'] == TURN2
    assert fake.methods('thread/revert')[-1]['params'] == {'threadId': FORK, 'beforeTurnId': TURN2}
    saved(page, branch, TEXT)
    page.reload(wait_until='networkidle')
    expect(page.locator('#side .item')).to_have_count(2)
    expect(page.locator('#sdk-input')).to_have_value(TEXT)
    expect(page.locator('.sdk-history')).to_contain_text('retained answer')
    expect(page.locator('.sdk-history')).not_to_contain_text('remove this answer')
    expect(page.locator('.sdk-history')).not_to_contain_text(LATER_QUESTION)
    expect(page.locator('.sdk-history')).not_to_contain_text(LATER_ANSWER)
    if width < 500: page.get_by_role('button', name='返回会话列表', exact=True).click()
    page.locator(f'#side .item[data-uid="{source}"]').click()
    expect(page.locator('.sdk-history')).to_contain_text('remove this answer')
    expect(page.locator('.sdk-history')).to_contain_text(LATER_QUESTION)
    expect(page.locator('.sdk-history')).to_contain_text(LATER_ANSWER)
    assistant_bubble = page.locator('.sdk-history .msg[data-role="assistant"]').filter(has_text='retained answer')
    aligned(assistant_bubble)
    fake.use_assist_fork = True
    with page.expect_response(lambda response: response.url.endswith('/api/codex-sdk/fork')) as assist_fork_resp:
        assistant_bubble.locator('.sdk-bubble-menu').get_by_role('button', name='从此处创建分支', exact=True).click()
        expect(page.locator('dialog.app-popup[open]')).to_contain_text('保留到此回复创建分支')
        page.locator('dialog.app-popup[open]').get_by_role('button', name='分支', exact=True).click()
    assist_result = assist_fork_resp.value.json()
    fake.use_assist_fork = False
    page.wait_for_function('uid => S.sel !== uid', arg=source)
    assert page.evaluate('S.sel').endswith(assist_result['uid'].split(':', 1)[1])
    expect(page.locator('#sdk-input')).to_have_value('')
    expect(page.locator('.sdk-history')).to_contain_text('retained answer')
    expect(page.locator('.sdk-history')).not_to_contain_text('remove this answer')
    expect(page.locator('.sdk-history')).not_to_contain_text(LATER_QUESTION)
    if width < 500: page.get_by_role('button', name='返回会话列表', exact=True).click()
    page.locator(f'#side .item[data-uid="{source}"]').click()
    expect(page.locator('.sdk-history')).to_contain_text('remove this answer')
    page.locator('#sdk-input').fill('原本尚未发送的草稿')
    before_cancel = len(requests)
    popup = menu(); popup.get_by_role('button', name='回退', exact=True).click()
    page.locator('dialog[open]').get_by_role('button', name='取消', exact=True).click()
    expect(page.locator('#sdk-input')).to_have_value('原本尚未发送的草稿')
    expect(bubble()).to_be_visible()
    assert len(requests) == before_cancel and fake.source_path.read_bytes() == original
    popup = menu(); popup.get_by_role('button', name='回退', exact=True).click()
    page.locator('dialog[open]').get_by_role('button', name='回退', exact=True).click()
    expect(page.locator('#sdk-input')).to_have_value('原本尚未发送的草稿\n\n' + TEXT)
    reverted = page.evaluate('S.sel')
    assert reverted != source, 'text was restored to the old rollout before timeline navigation'
    expect(page.locator('.dhead h2')).to_have_text(source_title)
    # The explicit fork remains the visible leaf while its parent is hidden;
    # its inherited sidebar title must agree with the selected parent's title.
    expect(page.locator('#side .item .t').first).to_have_text(source_title)
    expect(page.locator('.sdk-history')).to_contain_text('retained answer')
    expect(page.locator('.sdk-history')).to_contain_text(STEER)
    expect(page.locator('.sdk-history')).not_to_contain_text('remove this answer')
    page.wait_for_function("""() => {
      const last = [...document.querySelectorAll('.sdk-history .msg[data-role="assistant"]')].at(-1);
      const receipt = document.querySelector('.sdk-operation-log');
      return last && receipt && (last.compareDocumentPosition(receipt) & Node.DOCUMENT_POSITION_FOLLOWING);
    }""")
    expect(page.locator('#sdk-input')).to_be_focused()
    editor = page.locator('#sdk-input').element_handle()
    page.locator('#sdk-input').press('End')
    page.locator('#sdk-input').press_sequentially(' 回退后继续编辑，不应被刷新打断', delay=180)
    assert editor.evaluate('(node) => node.isConnected && node === document.activeElement'), 'delayed follow replaced the focused editor'
    expect(page.locator('#sdk-input')).to_have_value('原本尚未发送的草稿\n\n' + TEXT + ' 回退后继续编辑，不应被刷新打断')
    assert page.evaluate('S.sel') == reverted
    assert not fake.methods('turn/start'), 'restoring a message sent it without user action'
    if screenshots: page.screenshot(path=str(screenshots/f'{label}-restored.png'))
    saved(page, reverted, '原本尚未发送的草稿\n\n' + TEXT + ' 回退后继续编辑，不应被刷新打断')
    page.reload(wait_until='networkidle')
    expect(page.locator('#sdk-input')).to_have_value('原本尚未发送的草稿\n\n' + TEXT + ' 回退后继续编辑，不应被刷新打断')
    expect(page.locator('.dhead h2')).to_have_text(source_title)
    # An explicit native name still takes precedence over the original prompt
    # title, including subsequent rotations with no local user messages.
    explicit_title = '项目核查进度 · 回退后保留的原生名称'
    fake.name_index.write_text(json.dumps({'id': THREAD, 'thread_name': explicit_title}) + '\n')
    expect(page.locator('.dhead h2')).to_have_text(explicit_title, timeout=10000)
    # Command revert follows the rotated identity too, without migrating the
    # successfully executed command into the destination draft.
    page.locator('#sdk-input').fill('/revert ' + TURN2)
    page.locator('#sdk-send').click()
    page.locator('dialog[open]').get_by_role('button', name='回退', exact=True).click()
    page.wait_for_function('uid => S.sel !== uid && CodexSdkView.connected', arg=reverted)
    expect(page.locator('#sdk-input')).to_have_value('')
    expect(page.locator('.dhead h2')).to_have_text(explicit_title)
    command_uid = page.evaluate('S.sel')
    # /revert without argument selects a native turn via dialog and clears the command.
    page.locator('#sdk-input').fill('/revert')
    page.locator('#sdk-send').click()
    # The rewound tail has no bubble and disappears from the chooser too.
    expect(page.locator('#sdk-revert-turn')).to_have_value(TURN1)
    expect(page.locator('#sdk-revert-turn option')).to_have_count(1)
    page.locator('#sdk-action-dialog').get_by_role('button', name='取消', exact=True).click()
    assert page.evaluate('S.sel') == command_uid
    page.locator('#sdk-input').fill('')
    expect(page.locator('.dhead h2')).to_have_text(explicit_title)
    # A user message started by another client uses the same menu on a live bubble.
    async def live_message():
        await fake.notify('turn/started', {'threadId': THREAD, 'turn': {'id': 'alignment-live', 'status': 'inProgress', 'items': []}})
        await fake.notify('item/completed', {'threadId': THREAD, 'turnId': 'alignment-live', 'item': {
            'id': 'alignment-user', 'type': 'userMessage', 'content': [{'type': 'text', 'text': '实时绿气泡 Live message'}]}})
        await fake.notify('item/completed', {'threadId': THREAD, 'turnId': 'alignment-live', 'item': {
            'id': 'alignment-steer', 'type': 'userMessage', 'content': [{'type': 'text', 'text': STEER}]}})
    asyncio.run_coroutine_threadsafe(live_message(), fake.loop).result(timeout=5)
    live = page.locator('.sdk-live .msg[data-role="user"]').filter(has_text='实时绿气泡')
    expect(live).to_contain_text('实时绿气泡')
    aligned(live)
    expect(live.locator('.sdk-bubble-menu')).to_be_visible()
    live_steer = page.locator('.sdk-live .msg[data-role="user"]').filter(has_text=STEER)
    live_steer.get_by_role('button', name='复制消息原文').hover()
    expect(live_steer.locator('.sdk-bubble-menu')).to_have_count(0)
    if screenshots: page.screenshot(path=str(screenshots/f'{label}-live.png'))
    assert branch != source and not errors, errors
    context.close()
    print('PASS ' + label + ': branch/source preservation, revert/cancel, rotated bubble/command/toolbar revert, focused typing across polls, drafts/reload', flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--binary', type=Path, default=BINARY)
    parser.add_argument('--screenshots', type=Path)
    args = parser.parse_args()
    if args.screenshots: args.screenshots.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix='sd-sdk-bubbles-') as tmp, sync_playwright() as p:
        browser = p.chromium.launch(headless=True)
        try:
            for mode, width, theme in [('node', 1280, 'light'), ('node', 390, 'dark'), ('hub', 1280, 'dark'), ('hub', 390, 'light'), ('node', 3406, 'dark')]:
                label = f'{mode}-{width}-{theme}'; root = Path(tmp)/label; root.mkdir()
                corpus, retained = build(root)
                path = corpus.paths['sdk']
                rows = [json.loads(line) for line in path.read_text().splitlines()]
                turn = None
                for ordinal, row in enumerate(rows):
                    row['ordinal'] = ordinal
                    if row['type'] == 'turn_context': turn = row['payload']['turn_id']
                    elif row['type'] == 'response_item': row['payload']['turn_id'] = turn
                for row in rows:
                    if row.get('payload', {}).get('role') == 'user' and turn:
                        for part in row['payload']['content']:
                            if part.get('text') == '第二轮 remove this question': part['text'] = TEXT
                rows[4:4] = [
                    codex_row('response_item', {'type': 'message', 'role': 'assistant', 'turn_id': TURN1,
                        'content': [{'type': 'output_text', 'text': BEFORE_STEER}]}),
                    codex_row('response_item', {'type': 'message', 'role': 'user',
                        'internal_chat_message_metadata_passthrough': {'turn_id': TURN1},
                        'content': [{'type': 'input_text', 'text': STEER}]}),
                ]
                rows += [codex_row('turn_context', {'turn_id': TURN3}),
                         codex_row('response_item', {'type': 'message', 'role': 'user', 'turn_id': TURN3,
                             'content': [{'type': 'input_text', 'text': LATER_QUESTION}]}),
                         codex_row('response_item', {'type': 'message', 'role': 'assistant', 'turn_id': TURN3,
                             'content': [{'type': 'output_text', 'text': LATER_ANSWER}]})]
                rows[2:2] = [
                    codex_row('event_msg', {'type': 'task_started', 'turn_id': TURN1}),
                    codex_row('response_item', {'type': 'message', 'role': 'user',
                        'internal_chat_message_metadata_passthrough': {'turn_id': TURN1,
                            'content_item_kinds': ['agents_md.instructions', 'environments.environment_context']},
                        'content': [
                            {'type': 'input_text', 'text': f'# AGENTS.md instructions for /synthetic/sdk-actions\n{BOOTSTRAP}'},
                            {'type': 'input_text', 'text': f'<environment_context>{BOOTSTRAP}</environment_context>'},
                        ]}),
                ]
                stop = next(i for i, row in enumerate(rows)
                            if row['type'] == 'turn_context' and row['payload']['turn_id'] == TURN2)
                rows.insert(stop, codex_row('event_msg', {'type': 'task_complete', 'turn_id': TURN1}))
                stop += 1
                for ordinal, row in enumerate(rows): row['ordinal'] = ordinal
                path.write_bytes(b''.join(encoded(row) for row in rows))
                retained = b''.join(encoded(row) for row in rows[:stop])
                port = free_port(); env = {**environment(root, args.binary), **node_env(root, port, '127.0.0.0/8')}
                env['SESSIONDOCK_CODEX_INDEX'] = str(root/'session_index.jsonl')
                with MessageServer(root/'app.sock', path, retained) as fake, server(corpus, args.binary, root/'app.sock', env) as base:
                    fake.name_index = root/'session_index.jsonl'
                    if mode == 'hub':
                        hub_root = root/'hub'; hub_root.mkdir()
                        hub = Hub(args.binary.with_name('sessiondock-hub').resolve(), hub_root, [SimpleNamespace(name='MessageNode', token=TOKEN, port=port)])
                        hub.start()
                        try: exercise(browser, f'http://127.0.0.1:{hub.port}', fake, width, theme, args.screenshots, label)
                        finally: hub.stop()
                    else: exercise(browser, base, fake, width, theme, args.screenshots, label)
        finally: browser.close()


if __name__ == '__main__': main()
