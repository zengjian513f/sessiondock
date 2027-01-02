#!/usr/bin/env python3
"""Join a full active Codex replay to real paginated history without moving old input."""
import argparse
import asyncio
import time
from base64 import b64encode
from pathlib import Path
from struct import pack
import tempfile
from types import SimpleNamespace
import zlib

from playwright.sync_api import expect, sync_playwright
from codex_sdk_browser import THREAD, build, server
from codex_sdk_status_browser import StatusDaemon
from history_fixtures import BINARY, codex_message, codex_row, encoded
from hub_fixtures import Hub, free_port
from media_browser import PNG, image
from node_auth_fixtures import TOKEN, node_env
from sdk_selection_fixtures import snapshots
from sdk_ui_fixtures import reveal_sdk_tool, start_sdk

OLD = '不是，你要进行系统复核。这是很早的输入，必须留在历史缺口里面。'
TURN = 'long-active-turn'


def repeated_input_rows():
    rows = [codex_row('session_meta', {'id': THREAD, 'cwd': '/synthetic/sdk-gap'})]
    for turn, prompt, reply in [('old-same-text', '继续', '旧回复必须保留'),
                                ('old-next-turn', '新问题', '后续历史也必须保留')]:
        for role, text in [('user', prompt), ('assistant', reply)]:
            if turn == 'old-next-turn' and role == 'assistant':
                rows.append(codex_row('response_item', {'type': 'reasoning', 'id': 'old-thinking',
                    'turn_id': turn, 'summary': [{'type': 'summary_text', 'text': '尚未写入结束事件'}]}))
            rows.append(codex_row('response_item', {'type': 'message', 'role': role,
                'id': f'{turn}-{role}', 'turn_id': turn,
                'phase': ('commentary' if turn == 'old-next-turn' else 'final_answer')
                    if role == 'assistant' else None,
                'content': [{'type': 'input_text' if role == 'user' else 'output_text', 'text': text}]}))
    rows.append(codex_row('event_msg', {'type': 'task_started', 'turn_id': 'old-next-turn'}))
    return rows


def exercise_repeated_input(browser, base, events, shots, label, _corpus):
    for width, theme in [(1440, 'dark'), (390, 'light')]:
        context = browser.new_context(viewport={'width': width, 'height': 960}, color_scheme=theme,
                                      service_workers='block')
        page = context.new_page()
        active = {'turn': {'id': 'new-turn', 'status': 'inProgress'}, 'requests': [],
            'items': [{'id': 'new-user', 'type': 'userMessage', 'content': [{'type': 'text', 'text': '继续'}]},
                      {'id': 'new-answer', 'type': 'agentMessage', 'text': '新的实时回复'}],
            'summary': {'settings': {}, 'queue': [], 'status': {'type': 'active'}}}
        events.packet = {'type': 'snapshot', 'seq': 0, 'raw': active}
        context.route('**/api/codex-sdk/open', lambda r: r.fulfill(json={'ok': True, 'raw': {}}))
        context.route('**/api/codex-sdk/events?*', lambda r: r.continue_(url=events.url))
        for endpoint in ('models', 'limits'):
            context.route(f'**/api/codex-sdk/{endpoint}*', lambda r: r.fulfill(json={'ok': True, 'raw': {}}))
        page.goto(base, wait_until='domcontentloaded')
        page.wait_for_function('T.listLoaded')
        page.locator('#side .item[data-uid^="codex:"]').first.click()
        if page.locator('.sdk-pane').count() == 0: page.locator('#a-sdk').click()
        start_sdk(page)
        history = page.locator('.sdk-history')
        expect(page.locator('.sdk-live')).to_contain_text('新的实时回复')
        expect(history).to_contain_text('旧回复必须保留')
        expect(history).to_contain_text('后续历史也必须保留')
        expect(page.locator('.sdk-msgs .msg[data-role="user"]').filter(has_text='继续')).to_have_count(2)
        if shots: page.screenshot(path=str(shots/f'{label}-{width}-{theme}-repeated.png'), full_page=True)
        page.wait_for_function("CodexSdkView.historyData?.activity?.state === 'working'")
        events.publish({'type': 'snapshot', 'seq': 1, 'raw': {**active, 'turn': None, 'items': [],
            'summary': {**active['summary'], 'status': {'type': 'idle'},
                        'last_turn': {'id': 'old-next-turn', 'status': 'interrupted'}}}})
        status = page.locator('.sdk-pane .sdk-status')
        expect(status.locator('[role="status"]')).to_have_text('就绪')
        expect(status).to_have_attribute('title', '就绪\n上一回合已中断')
        expect(history.locator('.turn-process.folded')).to_have_count(1)
        history.locator('.turn-process.folded .fold-toggle').first.click()
        expect(history.get_by_text('后续历史也必须保留', exact=True)).to_be_visible()
        context.close()
        print(f'PASS {label} {width} {theme}: same-text input keeps prior history and interrupted status folds the tail', flush=True)


def corpus_rows():
    rows = [codex_row('session_meta', {'id': THREAD, 'cwd': '/synthetic/sdk-gap'})]
    items = []
    def message(role, text, identity, turn):
        rows.append(codex_row('response_item', {'type': 'message', 'role': role,
            'id': identity, 'turn_id': turn, 'phase': 'commentary',
            'content': [{'type': 'input_text' if role == 'user' else 'output_text', 'text': text}]}))
    for i in range(6): message('user' if i == 0 else 'assistant', f'最早一轮记录 {i}', f'early-{i}', 'early-turn')
    message('user', OLD, 'native-user', TURN)
    items.append({'id': 'sdk-user', 'type': 'userMessage', 'content': [{'type': 'text', 'text': OLD}]})
    for i in range(450):
        rows.extend([
            codex_row('response_item', {'type': 'function_call', 'id': f'native-tool-{i}',
                'turn_id': TURN, 'name': 'exec', 'call_id': f'call-{i}', 'arguments': '{"command":"check"}'}),
            codex_row('response_item', {'type': 'function_call_output', 'turn_id': TURN,
                'call_id': f'call-{i}', 'output': f'检查结果 {i}\n' + 'synthetic result\n' * 500})])
        items.append({'id': f'exec-{i}', 'type': 'commandExecution', 'command': f'check-step-{i}',
                      'status': 'completed', 'aggregatedOutput': f'检查结果 {i}\n' * 20})
        if i % 20 == 0:
            # Repeated prose is intentional: identity, not text, locates overlap.
            message('assistant', '继续逐项复核，尚未完成。', f'answer-{i}', TURN)
            items.append({'id': f'answer-{i}', 'type': 'agentMessage', 'text': '继续逐项复核，尚未完成。'})
    message('assistant', '当前尾部进度', 'tail-answer', TURN)
    items.append({'id': 'tail-answer', 'type': 'agentMessage', 'text': '当前尾部进度'})
    rows.append(codex_row('event_msg', {'type': 'task_started', 'turn_id': TURN}))
    return rows, items


class PreviewDaemon(StatusDaemon):
    async def _handle(self, writer, message):
        if message.get('method') == 'turn/steer':
            self.turn = TURN
            return await super()._handle(writer, message)
        if message.get('method') == 'turn/interrupt':
            self.turn = TURN
            await asyncio.sleep(11)  # Beyond the ordinary Hub response deadline.
            return await super()._handle(writer, message)
        if message.get('method') == 'thread/resume':
            result = {'thread': {'id': THREAD, 'status': {'type': 'active'}, 'turns': []},
                      'model': 'fake-sol', 'reasoningEffort': 'low'}
        elif message.get('method') == 'thread/turns/list':
            # One recovered native turn crosses both the default WebSocket
            # frame and message limits before any browser projection runs.
            output = 'synthetic tool output\n' * 1100
            items = [{'id': f'cmd-{i}', 'type': 'commandExecution', 'command': f'check {i}',
                      'status': 'completed', 'aggregatedOutput': output} for i in range(3090)]
            items.extend([{'id': 'saved', 'type': 'agentMessage', 'text': '已写入的尾部回复', 'sdk_active': False},
                          {'id': 'stream', 'type': 'agentMessage', 'text': '正在回复', 'sdk_active': True}])
            result = {'data': [{'id': TURN, 'status': 'inProgress', 'items': items}], 'nextCursor': None}
        else:
            return await super()._handle(writer, message)
        await self.send(writer, {'id': message['id'], 'result': result})

    def emit(self, method, **raw):
        asyncio.run_coroutine_threadsafe(self.notify(method, {'turnId': TURN, **raw}), self.loop).result(timeout=5)


def exercise_preview(browser, base, daemon, shots, label, corpus):
    for width, theme in [(1440, 'dark'), (675, 'light')]:
        context = browser.new_context(viewport={'width': width, 'height': 515 if width == 675 else 960},
                                      color_scheme=theme, service_workers='block')
        page = context.new_page()
        if label == 'hub':
            page.route('**/api/codex-sdk/events?*', lambda route: route.fulfill(status=502), times=1)
        reads = []
        page.on('request', lambda r: reads.append(r.url) if '/api/messages/' in r.url else None)
        page.goto(base, wait_until='domcontentloaded')
        page.wait_for_function('T.listLoaded')
        page.locator('#side .item[data-uid^="codex:"]').first.wait_for()
        started = time.monotonic()
        page.locator('#side .item[data-uid^="codex:"]').first.click()
        if page.locator('.sdk-pane').count() == 0: page.locator('#a-sdk').click()
        status = page.locator('.sdk-pane .sdk-status [role="status"]')
        if label == 'hub':
            expect(status).to_have_text('重连中')
            if shots: page.screenshot(path=str(shots/f'{label}-{width}-{theme}-retry.png'))
        start_sdk(page)
        history = page.locator('.sdk-history .msg')
        expect(history).to_have_count(200, timeout=20000)
        assert len(reads) == 1 and 'preview_batch=1' in reads[0], reads
        live = page.locator('.sdk-live .msg')
        expect(live.last).to_contain_text('正在回复', timeout=20000)
        assert page.evaluate("!CodexSdkView.items.has('cmd-0') && !CodexSdkView.turn.items")
        print(f'{label} {width}: click to history + live {time.monotonic()-started:.2f}s', flush=True)
        expect(live).to_have_count(1)
        page.wait_for_function('atBottom(CodexSdkView.box)')
        expect(live).to_be_in_viewport()
        daemon.emit('item/agentMessage/delta', itemId='stream', delta=f'，增量可见 {label}-{width}')
        expect(live).to_contain_text(f'增量可见 {label}-{width}')
        expect(live).to_be_in_viewport()
        new = {'id': 'new', 'type': 'agentMessage', 'text': '后续实时消息'}
        daemon.emit('item/started', item=new)
        expect(live.last).to_contain_text('后续实时消息')
        expect(live).to_have_count(2)
        page.wait_for_function('atBottom(CodexSdkView.box)')
        if shots: page.screenshot(path=str(shots/f'{label}-{width}-{theme}-preview.png'), full_page=True)
        daemon.emit('item/completed', item=new)
        tool_id = f'large-{label}-{width}'
        output = '仅全文可见' + '工具的输出行\n' * 500 + '失败原因'
        command = {'id': tool_id, 'type': 'commandExecution', 'command': 'check-output'}
        daemon.emit('item/started', item={**command, 'status': 'inProgress'})
        daemon.emit('item/completed', item={**command, 'status': 'failed', 'exitCode': 7,
                                            'aggregatedOutput': output})
        tool = page.locator(f'[data-sdk-item="{tool_id}"]')
        expect(tool).to_contain_text('exit 7')
        tail = page.evaluate("id => CodexSdkView.items.get(id).aggregatedOutput", tool_id)
        assert 4092 <= len(tail.encode()) <= 4096 and output.endswith(tail)
        reveal_sdk_tool(tool)
        expect(tool).not_to_contain_text('仅全文可见')
        more = tool.get_by_text('展开全文', exact=True)
        more.scroll_into_view_if_needed()
        if shots: page.screenshot(path=str(shots/f'{label}-{width}-{theme}-tool.png'))
        more.click()
        expect(tool.locator('pre.tool-out')).to_have_text(output)
        tool.get_by_text('收起', exact=True).click()
        expect(tool.locator('pre.tool-out')).to_have_text(tail)
        diff_id = f'diff-{label}-{width}'
        patch = {'id': diff_id, 'type': 'fileChange', 'changes': [
            {'kind': {'type': 'update'}, 'path': 'sample.txt', 'diff': '@@ -1 +1 @@\n-before\n+after'}]}
        daemon.emit('item/started', item={**patch, 'status': 'inProgress', 'changes': []})
        daemon.emit('item/completed', item={**patch, 'status': 'completed'})
        card = page.locator(f'[data-sdk-item="{diff_id}"]')
        expect(card).to_contain_text('sample.txt')
        reveal_sdk_tool(card)
        expect(card).not_to_contain_text('+after')
        card.get_by_text('查看差异', exact=True).click()
        expect(card.locator('pre.tool-out')).to_contain_text('+after')
        if shots: page.screenshot(path=str(shots/f'{label}-{width}-{theme}-diff.png'))
        # The rollout message id differs from the SDK completion id. A tail
        # refresh must keep each live input in place exactly once, even for repeats.
        prompt = f'继续复核 {label}-{width}'
        bubbles = page.locator('.sdk-msgs .msg[data-role="user"]').filter(has_text=prompt)
        for n in (1, 2):
            item_id = f'input-{label}-{width}-{n}'
            item = {'type': 'userMessage', 'id': item_id, 'content': [{'type': 'text', 'text': prompt}]}
            daemon.emit('item/completed', item=item)
            expect(bubbles).to_have_count(n)
            row = codex_message('user', prompt)
            row['payload']['id'] = f'msg-{item_id}'
            with corpus.paths['sdk'].open('ab') as stream:
                stream.write(encoded(row) + encoded(codex_row('event_msg', {
                    'type': 'item_completed', 'turn_id': TURN, 'item': {**item, 'type': 'UserMessage'}})))
            page.wait_for_function('atBottom(CodexSdkView.box)')
            page.wait_for_function('id => CodexSdkView.historyData.messages.some(m => m.sdk_user_item_id === id)',
                                   arg=item_id, timeout=20000)
            expect(bubbles.last).to_be_in_viewport()
            expect(bubbles).to_have_count(n)
            daemon.emit('item/started', item=item)
            daemon.emit('item/completed', item=item)
            daemon.emit('item/agentMessage/delta', itemId='stream', delta=f' 已收到 {n}')
            expect(live.first).to_contain_text(f'已收到 {n}')
            expect(bubbles).to_have_count(n)
        if shots: page.screenshot(path=str(shots/f'{label}-{width}-{theme}-inputs.png'))
        if width == 675:
            # The rollout keeps growing while the user steers the active turn.
            box = page.locator('#sdk-input')
            text = f'继续检查 {label}'
            box.fill(text)
            before = len(daemon.methods('turn/steer'))
            with corpus.paths['sdk'].open('ab', buffering=0) as stream:
                progress = encoded(codex_row('event_msg', {'type': 'token_count'}))
                stream.write(progress)
                with page.expect_response('**/api/codex-sdk/turn', timeout=5000) as response:
                    page.locator('#sdk-send').click()
                    while not response.is_done():
                        stream.write(progress)
                        page.wait_for_timeout(50)
            assert response.value.ok, response.value.text()
            expect(box).to_have_value('')
            body = response.value.request.post_data_json
            receipt = page.request.get(base + '/api/session/submission', params={
                'uid': body['uid'], 'request_id': body['request_id']})
            assert receipt.ok and receipt.json()['turn_id'] == TURN, receipt.text()
            calls = daemon.methods('turn/steer')[before:]
            assert len(calls) == 1
            params = calls[0]['params']
            assert params['threadId'] == THREAD and params['expectedTurnId'] == TURN
            assert params['input'][0]['text'] == text
        if label == 'hub' and width == 675:
            stop = page.locator('#sdk-stop')
            with page.expect_response('**/api/codex-sdk/interrupt') as response:
                stop.click()
                expect(stop).to_be_disabled()
                daemon.wait_for(lambda: daemon.methods('turn/interrupt'), timeout=5)
                if shots: page.screenshot(path=str(shots/f'{label}-{width}-{theme}-stopping.png'))
            assert response.value.ok, response.value.status
            assert [m['params'] for m in daemon.methods('turn/interrupt')] == [
                {'threadId': THREAD, 'turnId': TURN}]
            page.wait_for_function('!CodexSdkView.turn')
            expect(status).to_have_text('就绪')
            assert not daemon.methods('turn/start')
            if shots: page.screenshot(path=str(shots/f'{label}-{width}-{theme}-ready.png'))
        context.close()
        print(f'PASS {label} {width} {theme}: sparse preview and active SDK replay', flush=True)


def exercise(browser, base, events, items, shots, label):
    for width, theme in [(1440, 'dark'), (390, 'light')]:
        context = browser.new_context(viewport={'width': width, 'height': 960}, color_scheme=theme,
                                      service_workers='block')
        page = context.new_page()
        page.set_default_timeout(20000)
        errors = []
        page.on('pageerror', lambda e: errors.append(str(e)))
        raw = {'turn': {'id': TURN, 'status': 'inProgress'}, 'items': items,
               'requests': [], 'summary': {'settings': {}, 'queue': [], 'status': {'type': 'active'}}}
        events.packet = {'type': 'snapshot', 'seq': 0, 'raw': raw}
        context.route('**/api/codex-sdk/open', lambda r: r.fulfill(json={'ok': True, 'raw': {}}))
        context.route('**/api/codex-sdk/events?*', lambda r: r.continue_(url=events.url))
        for endpoint in ('models', 'limits'):
            context.route(f'**/api/codex-sdk/{endpoint}*', lambda r: r.fulfill(json={'ok': True, 'raw': {}}))
        page.goto(base, wait_until='domcontentloaded')
        page.wait_for_function('T.listLoaded')
        page.locator('#side .item[data-uid^="codex:"]').first.click()
        if page.locator('.sdk-pane').count() == 0: page.locator('#a-sdk').click()
        start_sdk(page)
        expect(page.locator('.sdk-msgs')).to_contain_text('当前尾部进度')
        page.wait_for_function('CodexSdkView.turn !== null')
        expect(page.locator('.sdk-history .history-gap-load')).to_have_count(1)
        expect(page.locator('.sdk-msgs')).not_to_contain_text(OLD)
        expect(page.locator('[data-sdk-item="tail-answer"]')).to_have_count(1)
        checkpoint = page.evaluate('({end:CodexSdkView.historyData.end,head:CodexSdkView.historyData.head})')
        # The native prefix before the first shared ID stays ahead of the replay.
        assert page.evaluate('CodexSdkView.historyData.partial.omitted > 0')
        assert page.evaluate('CodexSdkView.replayOmitted.has("sdk-user")')
        page.locator('.sdk-msgs').hover(); page.mouse.wheel(0, -100000)
        if shots: page.screenshot(path=str(shots/f'{label}-{width}-{theme}-gap.png'), full_page=True)
        # Streaming does not resurrect hidden replay items, even if their body changes.
        events.packet = {'seq': 1, 'method': 'item/agentMessage/delta',
                         'raw': {'itemId': 'tail-answer', 'delta': '，实时更新仍可见'}}
        events.publish()
        expect(page.locator('[data-sdk-item="tail-answer"]')).to_contain_text('实时更新仍可见')
        expect(page.locator('.sdk-msgs')).not_to_contain_text(OLD)
        # Legacy records/snapshots without shared IDs retain native history;
        # a later identifiable snapshot restores the live suffix in order.
        events.packet = {'type': 'snapshot', 'seq': 2, 'raw': {**raw,
            'items': [{**item, 'id': 'unmatched-' + item['id']} for item in items]}}
        events.publish()
        expect(page.locator('.sdk-live .msg')).to_have_count(0)
        expect(page.locator('.sdk-history')).to_contain_text('当前尾部进度')
        expect(page.locator('.sdk-msgs')).not_to_contain_text(OLD)
        events.packet = {'type': 'snapshot', 'seq': 3, 'raw': raw}
        events.publish()
        expect(page.locator('[data-sdk-item="tail-answer"]')).to_have_count(1)
        page.locator('.sdk-history .history-gap-load').click()
        expect(page.locator('.sdk-history .history-gap-load')).to_have_count(0)
        expect(page.locator('.sdk-msgs .msg[data-role="user"]').filter(has_text=OLD)).to_have_count(1)
        assert page.evaluate("""() => !!(document.querySelector('[data-sdk-item="sdk-user"]')
            .compareDocumentPosition(document.querySelector('[data-sdk-item="tail-answer"]'))
            & Node.DOCUMENT_POSITION_FOLLOWING)""")
        assert page.evaluate('({end:CodexSdkView.historyData.end,head:CodexSdkView.historyData.head})') == checkpoint
        page.locator('.sdk-msgs').hover(); page.mouse.wheel(0, -100000)
        if shots: page.screenshot(path=str(shots/f'{label}-{width}-{theme}-loaded.png'), full_page=True)
        events.packet = {'type': 'snapshot', 'seq': 0, 'raw': raw}
        page.reload(wait_until='domcontentloaded')
        start_sdk(page)
        expect(page.locator('[data-sdk-item="tail-answer"]')).to_have_count(1)
        expect(page.locator('.sdk-msgs')).not_to_contain_text(OLD)
        assert not errors, errors
        context.close()
        print(f'PASS {label} {width} {theme}: gap/replay ordering, repeated prose, stream, load, checkpoint, reload', flush=True)


def exercise_tail_streaming(browser, base, events, shots, label, corpus):
    for width, theme in [(1440, 'dark'), (390, 'light')]:
        context = browser.new_context(viewport={'width': width, 'height': 960}, color_scheme=theme,
                                      service_workers='block')
        page = context.new_page()
        turn = f'new-{label}-{width}'
        native_user, answer = f'msg_{turn}-user', f'msg_{turn}-answer'
        prompt = f'接着处理新一轮（{label} {width}）'
        opening = '先核对这批材料的原始记录'
        full = opening + '，再整理可以直接使用的结果，并列出需要补核的条目。'
        summary = {'settings': {}, 'queue': [], 'status': {'type': 'idle'}}
        events.packet = {'type': 'snapshot', 'seq': 0, 'raw': {'items': [], 'summary': summary}}
        context.route('**/api/codex-sdk/open', lambda r: r.fulfill(json={'ok': True, 'raw': {}}))
        context.route('**/api/codex-sdk/events?*', lambda r: r.continue_(url=events.url))
        for endpoint in ('models', 'limits'):
            context.route(f'**/api/codex-sdk/{endpoint}*', lambda r: r.fulfill(json={'ok': True, 'raw': {}}))
        page.goto(base, wait_until='domcontentloaded')
        page.locator('#side .item[data-uid^="codex:"]').first.click()
        if page.locator('.sdk-pane').count() == 0: page.locator('#a-sdk').click()
        start_sdk(page)
        history = page.locator('.sdk-history')
        expect(history.locator('.history-gap-load')).to_have_count(1)

        def emit(method, **raw):
            events.publish({'seq': events.packet['seq'] + 1, 'method': method, 'raw': {'turnId': turn, **raw}})

        def append(*rows):
            with corpus.paths['sdk'].open('ab') as file:
                file.write(b''.join(encoded(row) for row in rows))

        def message(role, identity, body):
            return codex_row('response_item', {'type': 'message', 'role': role, 'id': identity,
                'turn_id': turn, 'phase': 'final_answer' if role == 'assistant' else None,
                'content': [{'type': 'input_text' if role == 'user' else 'output_text', 'text': body}]})

        user = {'id': f'{turn}-sdk-user', 'type': 'userMessage', 'content': [{'type': 'text', 'text': prompt}]}
        reply = {'id': answer, 'type': 'agentMessage', 'phase': 'final_answer', 'text': ''}
        emit('turn/started', turn={'id': turn, 'status': 'inProgress'})
        emit('item/completed', item=user)
        emit('item/started', item=reply)
        emit('item/agentMessage/delta', itemId=answer, delta=opening)
        bubble = page.locator(f'[data-sdk-item="{answer}"] .mb')
        expect(bubble).to_have_text(opening)
        bubble.evaluate('node => { window.replyBody = node; }')

        # Codex assigns different IDs to the SDK user item and its rollout message.
        append(codex_row('event_msg', {'type': 'task_started', 'turn_id': turn}),
               message('user', native_user, prompt))
        page.wait_for_function('id => CodexSdkView.historyData?.messages.some(m => m.native_item_id === id)',
                               arg=native_user)
        expect(bubble).to_be_visible(timeout=1500)
        emit('item/agentMessage/delta', itemId=answer, delta=full[len(opening):])
        expect(bubble).to_have_text(full)
        assert bubble.evaluate('node => node === replyBody')
        expect(page.locator('.sdk-msgs .msg[data-role="user"]').filter(has_text=prompt)).to_have_count(1)
        expect(history.locator('.history-gap-load')).to_have_count(1)
        if shots:
            page.screenshot(path=str(shots/f'{label}-{width}-{theme}-stream.png'))
            bubble.screenshot(path=str(shots/f'{label}-{width}-{theme}-bubble.png'))

        append(message('assistant', answer, full),
               codex_row('event_msg', {'type': 'task_complete', 'turn_id': turn, 'last_agent_message': full}))
        emit('item/completed', item={**reply, 'text': full})
        emit('turn/completed', turn={'id': turn, 'status': 'completed'})
        expect(history.get_by_text(full, exact=True).last).to_be_visible()
        expect(bubble).to_have_count(0)
        if shots: page.screenshot(path=str(shots/f'{label}-{width}-{theme}-settled.png'))
        context.close()
        print(f'PASS {label} {width} {theme}: reply stays mounted across mismatched rollout user ID and grows in place', flush=True)


def generated_png():
    def chunk(kind, data):
        return pack('>I', len(data)) + kind + data + pack('>I', zlib.crc32(kind + data))

    palette = bytes.fromhex('f1f5f9 dbeafe ccfbf1 ede9fe')
    bands = ((64, 0), (488, 1), (24, 0), (392, 2), (24, 0), (480, 3), (64, 0))
    panel = b'\0' + b''.join(bytes([color]) * width for width, color in bands)
    margin = bytes(1537)
    pixels = margin * 80 + panel * 864 + margin * 80
    # Keep a large physical result string, as in a native generation record.
    return b64encode(b'\x89PNG\r\n\x1a\n'
                     + chunk(b'IHDR', pack('>IIBBBBB', 1536, 1024, 8, 3, 0, 0, 0))
                     + chunk(b'PLTE', palette)
                     + chunk(b'IDAT', zlib.compress(pixels, level=0))
                     + chunk(b'IEND', b'')).decode()


def exercise_generated_image(browser, base, events, shots, label, corpus):
    png = generated_png()
    path = corpus.paths['sdk']
    for width, theme in [(1440, 'light'), (1440, 'dark'), (390, 'light'), (390, 'dark')]:
        turn = f'image-{label}-{width}-{theme}'
        result_id = f'exec-{turn}'
        prompt = f'画一张网络结构对比图 · {label} {width} {theme}'
        reply = f'三种网络共享输入，分别提取不同长度的历史特征。 · {label} {width} {theme}'
        context = browser.new_context(viewport={'width': width, 'height': 960},
                                      color_scheme=theme, service_workers='block')
        page = context.new_page()
        events.packet = {'type': 'snapshot', 'seq': 0, 'raw': {
            'items': [], 'summary': {'settings': {}, 'queue': [], 'status': {'type': 'idle'}}}}
        context.route('**/api/codex-sdk/open', lambda r: r.fulfill(json={'ok': True, 'raw': {}}))
        context.route('**/api/codex-sdk/events?*', lambda r: r.continue_(url=events.url))
        page.goto(base, wait_until='domcontentloaded')
        page.locator('#side .item[data-uid^="codex:"]').first.click()
        start_sdk(page)
        history = page.locator('.sdk-history')
        previous_images = history.locator('.generated-image img').count()

        def emit(method, **raw):
            events.publish({'seq': events.packet['seq'] + 1, 'method': method, 'raw': {'turnId': turn, **raw}})

        def append(*rows):
            with path.open('ab') as native:
                native.write(b''.join(encoded(row) for row in rows))

        def message(role, text, phase=None):
            return codex_row('response_item', {'type': 'message', 'role': role, 'turn_id': turn, 'phase': phase,
                'content': [{'type': 'input_text' if role == 'user' else 'output_text', 'text': text}]})

        def completed(**fields):
            return codex_row('event_msg', {'type': 'item_completed', 'turn_id': turn,
                'item': {'type': 'Extension', 'kind': 'image_gen.generation', 'status': 'completed', **fields}})

        emit('turn/started', turn={'id': turn, 'status': 'inProgress'})
        emit('item/completed', item={'id': f'{turn}-sdk-u', 'type': 'userMessage',
                                   'content': [{'type': 'text', 'text': prompt}]})
        append(codex_row('event_msg', {'type': 'task_started', 'turn_id': turn}),
               message('user', prompt), message('assistant', '我先核对实盘配置。', 'commentary'),
               codex_row('response_item', {'type': 'custom_tool_call', 'turn_id': turn, 'name': 'exec',
                                          'call_id': 'draw', 'input': 'synthetic drawing request'}),
               completed(id=result_id, result=png, savedPath='/synthetic/missing-generated.png'),
               codex_row('response_item', {'type': 'custom_tool_call_output', 'turn_id': turn, 'call_id': 'draw',
                   'output': [{'type': 'input_text', 'text': 'Script completed'}, image('codex', png)]}))
        emit('item/completed', item={'id': result_id, 'type': 'imageGeneration', 'status': 'completed',
                                    'savedPath': '/synthetic/missing-generated.png'})
        live = page.locator('.sdk-live .generated-image img')
        expect(live).to_be_visible()
        live.scroll_into_view_if_needed()
        page.wait_for_function("document.querySelector('.sdk-live .generated-image img')?.naturalWidth === 1536")
        if shots: page.screenshot(path=str(shots/f'{label}-{width}-{theme}-image-live.png'))

        append(completed(id=f'{turn}-small', result=PNG),
               completed(id='failed-image', status='failed', result=PNG),
               completed(id='other-extension', kind='synthetic.other', result=PNG),
               message('assistant', reply, 'final_answer'),
               codex_row('event_msg', {'type': 'task_complete', 'turn_id': turn, 'last_agent_message': reply}))
        emit('turn/completed', turn={'id': turn, 'status': 'completed'})

        def visible_image(box):
            panel = box.locator('.generated-image img')
            expect(panel).to_have_count(previous_images + 2)
            first = panel.nth(previous_images)
            first.scroll_into_view_if_needed()
            expect(first).to_be_visible()
            assert first.evaluate("img => img.closest('.turn-process') === null")
            page.wait_for_function("img => img.naturalWidth === 1536 && img.naturalHeight === 1024",
                                   arg=first.element_handle())
            small = panel.last
            small.scroll_into_view_if_needed()
            page.wait_for_function("img => img.naturalWidth === 2", arg=small.element_handle())
            assert small.evaluate("img => img.getBoundingClientRect().width <= img.naturalWidth + 2")
            first.evaluate("img => img.closest('.generated-image').previousElementSibling?.scrollIntoView()")
            return first

        expect(history.get_by_text(reply, exact=True)).to_be_visible()
        expect(history.locator('.turn-process.folded')).to_have_count(previous_images // 2 + 1)
        visible_image(history)
        expect(live).to_have_count(0)
        if shots: page.screenshot(path=str(shots/f'{label}-{width}-{theme}-image-sdk.png'))

        page.reload(wait_until='domcontentloaded')
        visible_image(history)
        page.locator('#a-chat').click()
        first = visible_image(page.locator('#msgs'))
        if shots: page.screenshot(path=str(shots/f'{label}-{width}-{theme}-image-chat.png'))
        with page.expect_popup() as opened:
            first.click()
        full_image = opened.value
        full_image.wait_for_load_state()
        assert '/api/' in full_image.url and '/media/' in full_image.url
        assert full_image.locator('img').evaluate('img => img.naturalWidth') == 1536
        full_image.close()
        context.close()
        print(f'PASS {label} {width} {theme}: generated image loads live, with folded tools, after reload and in chat', flush=True)


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument('--binary', type=Path, default=BINARY)
    ap.add_argument('--screenshots', type=Path)
    args = ap.parse_args()
    if args.screenshots: args.screenshots.mkdir(parents=True, exist_ok=True)
    def run(browser, rows, check):
        with tempfile.TemporaryDirectory(prefix='sd-codex-history-') as tmp:
            root = Path(tmp); corpus = build(root)
            corpus.paths['sdk'].write_bytes(b''.join(encoded(row) for row in rows))
            if check is exercise_preview:
                # Sparse tool output: only two texts in the last range and
                # over a hundred 8 MiB ranges to reach the 200th text.
                padding = encoded(codex_row('response_item', {
                    'type': 'custom_tool_call_output', 'output': 'x' * 65536}))
                with corpus.paths['sdk'].open('ab') as stream:
                    for i in range(100):
                        for j in range(2):
                            stream.write(encoded(codex_message('assistant', f'检查进度 {2*i+j}')))
                        for _ in range(144): stream.write(padding)
                    stream.write(encoded(codex_message('user', '继续检查')))
                    stream.write(encoded(codex_message('assistant', '已写入的尾部回复')))
            extra = node_env(root, free_port(), '127.0.0.0/8')
            if check is exercise_preview:
                extra['SESSIONDOCK_CODEX_APP_SERVER_TOKEN'] = 'synthetic-preview-token'
                fake = PreviewDaemon('ws://127.0.0.1:0', corpus.paths['sdk'], THREAD,
                                     token=extra['SESSIONDOCK_CODEX_APP_SERVER_TOKEN'])
            else:
                fake = StatusDaemon(root/'app.sock', corpus.paths['sdk'], THREAD)
            with fake as daemon, server(corpus, args.binary, daemon.socket_path, extra) as base, snapshots() as events:
                if check is exercise_preview: events = daemon
                check(browser, base, events, args.screenshots, 'node', corpus)
                hub_root = root/'hub'; hub_root.mkdir()
                hub = Hub(args.binary.resolve().with_name('sessiondock-hub'), hub_root,
                          [SimpleNamespace(name='GapNode', token=TOKEN, port=int(extra['SESSIONDOCK_NODE_BIND'].rsplit(':',1)[1]))])
                hub.start()
                try: check(browser, f'http://127.0.0.1:{hub.port}', events, args.screenshots, 'hub', corpus)
                finally: hub.stop()
    with sync_playwright() as pw:
        browser = pw.chromium.launch(headless=True)
        try:
            run(browser, repeated_input_rows()[:1], exercise_preview)
            run(browser, repeated_input_rows()[:1], exercise_generated_image)
            run(browser, repeated_input_rows(), exercise_repeated_input)
            rows, items = corpus_rows()
            run(browser, rows, lambda b, base, events, shots, label, _: exercise(b, base, events, items, shots, label))
            run(browser, rows, exercise_tail_streaming)
        finally:
            browser.close()


if __name__ == '__main__': main()
