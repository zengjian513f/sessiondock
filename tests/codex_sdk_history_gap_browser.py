#!/usr/bin/env python3
"""Join a full active Codex replay to real paginated history without moving old input."""
import argparse
from pathlib import Path
import tempfile
from types import SimpleNamespace

from playwright.sync_api import expect, sync_playwright
from codex_sdk_browser import THREAD, build, server
from codex_sdk_status_browser import StatusDaemon
from history_fixtures import BINARY, codex_row, encoded
from hub_fixtures import Hub, free_port
from node_auth_fixtures import TOKEN, node_env
from sdk_selection_fixtures import snapshots
from sdk_ui_fixtures import start_sdk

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
            extra = node_env(root, free_port(), '127.0.0.0/8')
            with StatusDaemon(root/'app.sock', corpus.paths['sdk'], THREAD), server(corpus, args.binary, root/'app.sock', extra) as base, snapshots() as events:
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
            run(browser, repeated_input_rows(), exercise_repeated_input)
            rows, items = corpus_rows()
            run(browser, rows, lambda b, base, events, shots, label, _: exercise(b, base, events, items, shots, label))
            run(browser, rows, exercise_tail_streaming)
        finally:
            browser.close()


if __name__ == '__main__': main()
