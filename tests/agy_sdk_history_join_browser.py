#!/usr/bin/env python3
"""Agy persisted history survives delayed SDK replay, pagination and live writes."""
import argparse
from pathlib import Path
import re
import tempfile
from types import SimpleNamespace

from playwright.sync_api import expect, sync_playwright
from agy_history_browser import record, write_transcript
from agy_sdk_browser import resize_sdk, send as send_agy
from agy_sdk_fixtures import SID
from claude_sdk_browser import open_sdk, send, snapshot, wait_snapshot
from history_fixtures import BINARY, encoded
from hub_fixtures import Hub
from node_auth_fixtures import TOKEN
from sdk_mode_fixtures import provider
from sdk_selection_fixtures import snapshots
from sdkhost_fixtures import stop_private_sdkhosts


def expand_turns(page):
    while page.locator('.sdk-msgs .turn-process.folded').count():
        page.locator('.sdk-msgs .turn-process.folded > .turn-toolbar .fold-toggle').first.click()


def exercise_tool_join(browser, base, peer, label, screenshots):
    prompt = record(0, 'USER_INPUT', '请写入八份配置并核对结果。')
    planner = record(1, 'PLANNER_RESPONSE', '', thinking='先写入配置，再逐份核对。')
    calls = [{'name': 'write_file', 'args': {'Path': f'/synthetic/config-{index}.json',
                                           'Content': '{"enabled":true}', 'Overwrite': True}}
             for index in range(2, 10)]
    planner['tool_calls'] = calls
    results = [record(index, 'GENERIC', f'配置 {index} 已写入。') for index in range(2, 10)]
    followup = record(10, 'USER_INPUT', '另外，请检查输出目录。')

    def item(index, role, **fields):
        return {'id': f'agy:{SID}:step:{index}', 'native': {'step_index': index},
                'role': role, 'status': 'DONE', **fields}

    tools = [item(index, 'tool', name=call['name'], input=call['args'])
             for index, call in enumerate(calls, 2)]
    tools[-1]['status'] = 'ACTIVE'
    running_result = {**results[-1], 'status': 'RUNNING', 'content': '配置 9 写入中。'}
    initial_user = item(0, 'user', content='请写入八份配置并核对结果。', request_id='fixture-active')
    user = item(10, 'user', content='另外，请检查输出目录。')
    later_tool = item(11, 'tool', name='read_file', input={'Path': '/synthetic/output.txt'},
                      result='输出目录核对完成。')
    for width, theme in [(1280, 'light'), (390, 'dark')]:
        write_transcript(peer.native, SID, [prompt, planner, *results[:-1], running_result])
        with snapshots(replay=False) as events:
            raw = {'running': True, 'items': [initial_user, *tools], 'requests': [], 'capabilities': {},
                   'progress': {'request_id': 'fixture-active'}}
            events.packet = {'type': 'snapshot', 'seq': 0, 'raw': raw}
            context = browser.new_context(viewport={'width': width, 'height': 820}, color_scheme=theme)
            page = context.new_page()
            context.route('**/api/native-sdk/open', lambda route: route.fulfill(json={'ok': True, 'raw': {}}))
            context.route('**/api/native-sdk/events?*', lambda route: route.continue_(url=events.url))
            page.request.get(base + '/api/sessions?force=1')
            page.goto(base); page.wait_for_function('T.listLoaded')
            page.locator('#side .item[data-uid^="agy:"]').first.click()
            page.locator('#a-sdk').click()
            if page.evaluate('SdkView.readOnly'):
                if not page.locator('#a-session-toggle').is_visible():
                    page.locator('#a-more').click()
                page.locator('#a-session-toggle').click()
            history_users = page.locator('.sdk-history [data-role=user]')
            expect(history_users).to_have_count(1)
            expect(history_users).to_contain_text('八份配置')
            page.wait_for_function('NativeSdkView.es?.readyState === EventSource.OPEN')
            events.publish()
            box = page.locator('.sdk-msgs')
            expect(page.locator('#sdk-composer .sdk-status [role=status]')).to_have_text('执行工具')
            if screenshots:
                page.screenshot(path=str(screenshots / f'{label}-{width}-{theme}-active-tool.png'))
            expect(box.locator('.turn-process.folded')).to_have_count(0)
            expect(box.locator('.tool-active-tail').get_by_text('运行中…', exact=True)).to_be_visible()
            raw['items'].append(user)
            events.publish()
            expect(box.get_by_text('另外，请检查输出目录。', exact=True)).to_be_visible()
            group = box.locator('.grp')
            if screenshots:
                page.screenshot(path=str(screenshots / f'{label}-{width}-{theme}-tool-join.png'))
            expect(group).to_have_count(1)
            expect(group.locator('.group-count')).to_contain_text('7 项结果')
            group.get_by_role('button', name='展开工具调用组').click()
            expect(group.get_by_text('运行中…', exact=True)).to_be_visible()
            expect(group.get_by_text('配置 8 已写入。', exact=True)).to_be_visible()
            args = group.get_by_role('button', name='展开原始参数').first
            args.click()
            write_transcript(peer.native, SID, [prompt, planner, *results, followup])
            page.evaluate('NativeSdkView.refreshHistory(NativeSdkView.generation, true)')
            expect(history_users).to_have_count(2)
            expect(group.get_by_role('button', name='收起工具调用组')).to_be_visible()
            expect(group.get_by_role('button', name='收起原始参数').first).to_be_visible()
            expect(group.get_by_text('配置 9 已写入。', exact=True)).to_be_visible()
            expect(group.get_by_text('运行中…', exact=True)).to_have_count(0)
            expect(group.locator('.group-count')).to_contain_text('8 项结果')
            expect(group.locator('[data-role=tool_result]')).to_have_count(8)
            raw['items'].append(later_tool)
            events.publish()
            expect(group).to_have_count(2)
            expect(group.last.get_by_text('输出目录核对完成。', exact=True)).to_be_visible()
            assert group.last.evaluate('node => !!node.closest(".sdk-live")')
            if screenshots:
                box.evaluate('box => box.scrollTop = box.scrollHeight')
                page.screenshot(path=str(screenshots / f'{label}-{width}-{theme}-tool-next.png'))
            context.close()
            print(f'PASS {label} {width} {theme}: tool group spans the live join and retains native results', flush=True)


def exercise_idle_replay(browser, base, peer, label, screenshots):
    reasoning = '已落盘的核对过程，原生回合只有工具结果。'
    result = '已落盘的工具结果，实时快照只带工具通知。'
    records = [record(0, 'USER_INPUT', '请核对处理结果。'),
               record(1, 'PLANNER_RESPONSE', '', thinking=reasoning),
               record(2, 'GENERIC', result)]
    write_transcript(peer.native, SID, records)
    items = [{'id': f'agy:{SID}:step:{index}', 'role': role, 'content': body,
              'native': {'step_index': index}, 'status': 'DONE'}
             for index, role, body in [(0, 'user', '请核对处理结果。'), (2, 'tool', '稀疏工具通知')]]
    raw = {'running': False, 'items': items, 'requests': [], 'capabilities': {}}
    for width, theme in [(1280, 'light'), (472, 'dark')]:
        with snapshots(replay=False) as events:
            events.packet = {'type': 'snapshot', 'seq': 0, 'raw': raw}
            context = browser.new_context(viewport={'width': width, 'height': 588}, color_scheme=theme)
            page = context.new_page()
            context.route('**/api/native-sdk/open', lambda route: route.fulfill(json={'ok': True, 'raw': {}}))
            context.route('**/api/native-sdk/events?*', lambda route: route.continue_(url=events.url))
            page.goto(base)
            page.wait_for_function('T.listLoaded')
            page.locator('#side .item[data-uid^="agy:"]').first.click()
            page.locator('#a-sdk').click()
            history = page.locator('.sdk-history')
            thought = history.locator('.msg[data-role="thinking"]')
            persisted = thought.locator('.mb')
            if page.evaluate('SdkView.readOnly'):
                if not page.locator('#a-session-toggle').is_visible():
                    page.locator('#a-more').click()
                page.locator('#a-session-toggle').click()
            expect(thought.get_by_role('button', name='展开思考记录')).to_be_visible()
            expect(persisted).to_be_hidden()
            if screenshots:
                page.screenshot(path=str(screenshots / f'{label}-{width}-{theme}-loading.png'))
            thought.get_by_role('button', name='展开思考记录').click()
            expect(persisted).to_have_text(reasoning)
            expect(persisted).to_be_visible()
            page.wait_for_function('NativeSdkView.es?.readyState === EventSource.OPEN')
            # The delayed stream stays empty until the first idle replay.
            events.publish()
            page.wait_for_function('NativeSdkView.connected')
            if screenshots:
                page.screenshot(path=str(screenshots / f'{label}-{width}-{theme}-loaded.png'))
            expect(persisted).to_be_visible(timeout=2000)
            expect(page.locator('.sdk-live')).not_to_contain_text('稀疏工具通知')
            events.publish({'method': 'bridge/reset'})
            page.wait_for_function('!NativeSdkView.connected')
            expect(persisted).to_be_visible()
            page.wait_for_function('NativeSdkView.es?.readyState === EventSource.OPEN')
            events.publish()
            page.wait_for_function('NativeSdkView.connected')
            expect(persisted).to_be_visible()
            process = history.locator('.turn-process')
            if page.locator('#a-turns').is_visible():
                page.locator('#a-turns').click()
                expect(process).to_be_visible()
                expect(thought).to_be_visible()
                expect(persisted).to_have_text(reasoning)
                page.locator('#a-turns').click()
                expect(persisted).to_be_hidden()
            # A genuinely observed running-to-idle transition may fold its tail.
            events.publish({'type': 'snapshot', 'seq': 10, 'raw': {**raw, 'running': True}})
            page.wait_for_function('NativeSdkView.running')
            expect(thought).to_be_visible()
            events.publish()
            page.wait_for_function('!NativeSdkView.running')
            expect(history.locator('.turn-process.folded')).to_have_count(1)
            process.locator('.fold-toggle').first.click()
            if not persisted.is_visible():
                thought.get_by_role('button', name='展开思考记录').click()
            expect(persisted).to_be_visible()
            live_thought = {'id': f'agy:{SID}:step:3:thinking', 'role': 'thinking',
                            'content': '实时思考记录先于回复到达。', 'native_type': 'PLANNER_RESPONSE'}
            events.publish({'type': 'snapshot', 'seq': 11,
                            'raw': {**raw, 'running': True, 'items': [*items, live_thought]}})
            thought = page.locator('.sdk-live .msg[data-role="thinking"]')
            expect(thought.get_by_role('button', name='展开思考记录')).to_be_visible()
            expect(thought.locator('.mb')).to_be_hidden()
            thought.get_by_role('button', name='展开思考记录').click()
            expect(thought.locator('.mb')).to_be_visible()
            expect(thought.locator('.mb')).to_have_text(live_thought['content'])
            if screenshots:
                page.screenshot(path=str(screenshots / f'{label}-{width}-{theme}-thinking.png'))
            context.close()
            print(f'PASS {label} {width} {theme}: idle replay keeps the history visible, observed completion folds', flush=True)


def exercise(browser, base, peer, label, screenshots):
    for width, theme in [(1280, 'light'), (390, 'dark')]:
        records = [record(0, 'USER_INPUT', '首条输入：核对完整历史。')]
        records[0]['content'] += '\n<USER_SETTINGS_CHANGE>保留模型设置说明</USER_SETTINGS_CHANGE>'
        for index in range(1, 521):
            if index % 2:
                value = record(index, 'PLANNER_RESPONSE', '', thinking=f'思考步骤 {index}')
                value['tool_calls'] = [{'name': 'read_file', 'args': {'AbsolutePath': f'/synthetic/item-{index}.txt'}}]
            else:
                value = record(index, 'GENERIC', f'完整工具结果 {index}：实时通知没有这段正文。' + '\n' + 'native output\n' * 800)
            records.append(value)
        records.extend([record(521, 'PLANNER_RESPONSE', '第一轮的完整结论。'),
                        record(522, 'USER_INPUT', '相同追问'),
                        record(523, 'PLANNER_RESPONSE', '后续结论：连接后仍须保留。'),
                        record(524, 'USER_INPUT', '相同追问'),
                        record(525, 'PLANNER_RESPONSE', '最新结论：不能回退到旧回复。')])
        path = write_transcript(peer.native, SID, records)
        raw = {'running': True, 'items': [], 'requests': [], 'capabilities': {}}
        def item(role, index, content):
            return {'id': f'agy:{SID}:step:{index}', 'role': role, 'content': content,
                    'native': {'step_index': index}, 'status': 'DONE'}
        # Replay is intentionally sparse and behind the already persisted history.
        raw['items'] = [item('user', 0, '首条输入：核对完整历史。'),
                        item('tool', 520, '稀疏工具通知'),
                        item('assistant', 521, '第一轮的完整结论。'),
                        item('user', 522, '相同追问'), item('user', 524, '相同追问')]
        with snapshots(replay=False) as events:
            events.packet = {'type': 'snapshot', 'seq': 0, 'raw': raw}
            context = browser.new_context(viewport={'width': width, 'height': 900}, color_scheme=theme)
            page = context.new_page(); errors = []
            page.on('pageerror', lambda error: errors.append(str(error)))
            context.route('**/api/native-sdk/open', lambda route: route.fulfill(json={'ok': True, 'raw': {}}))
            context.route('**/api/native-sdk/events?*', lambda route: route.continue_(url=events.url))
            for endpoint in ('models', 'usage', 'agents'):
                context.route(f'**/api/native-sdk/{endpoint}*', lambda route: route.fulfill(json={'ok': True, 'raw': {}}))
            page.wait_for_timeout(1100)
            page.request.get(base + '/api/sessions?force=1')
            page.goto(base); page.wait_for_function('T.listLoaded')
            page.locator('#side .item[data-uid^="agy:"]').first.click()
            page.locator('#a-sdk').click()
            expect(page.locator('.sdk-history')).to_contain_text('最新结论：不能回退到旧回复。', timeout=20000)
            expect(page.locator('.sdk-history .history-gap')).to_have_count(1)
            page.wait_for_function('NativeSdkView.historyData.messages[0].native_step_index === 0')
            page.locator('.sdk-history .fold-toggle').first.click()
            before = page.locator('.sdk-history').text_content()
            page.evaluate('window.joinFirst = NativeSdkView.history.querySelector("[data-role=user]")')
            if page.evaluate('SdkView.readOnly'):
                if not page.locator('#a-session-toggle').is_visible(): page.locator('#a-more').click()
                page.locator('#a-session-toggle').click()
            # Exercise a genuinely delayed first snapshot, as in the report.
            page.wait_for_timeout(3100)
            assert page.locator('.sdk-history').text_content() == before
            events.publish()
            page.wait_for_function('NativeSdkView.connected')
            assert page.locator('.sdk-history').text_content() == before
            assert page.evaluate('window.joinFirst === NativeSdkView.history.querySelector("[data-role=user]")')
            expect(page.locator('.sdk-live [data-role=user]')).to_have_count(0)
            expect(page.locator('.sdk-history [data-role=user]')).to_have_count(3)
            expect(page.locator('.sdk-history')).to_contain_text('保留模型设置说明')
            assert page.evaluate('''() => NativeSdkView.history.querySelector('[data-role=user]').compareDocumentPosition(NativeSdkView.history.querySelector('.history-gap')) & Node.DOCUMENT_POSITION_FOLLOWING''')
            # Step-less bridge notices belong to the preceding native step,
            # including a head notice before the pagination gap. An SSE replay
            # alone (no history change) must invalidate the history rendering.
            def notice(name):
                return {'id': 'agy:error:' + name, 'role': 'system', 'error': True,
                        'content': name, 'received_at': '2026-10-04T00:00:00Z'}
            raw['items'].insert(1, notice('headnotice'))
            raw['items'].insert(-1, notice('cancelnotice'))
            events.publish()
            expect(page.locator('.sdk-history')).to_contain_text('cancelnotice')
            expect(page.locator('.sdk-live')).not_to_contain_text('cancelnotice')
            expand_turns(page)
            assert page.evaluate('''() => {
              const rows = [...NativeSdkView.history.querySelectorAll('[data-role=system]')];
              const head = rows.find(node => node.textContent.includes('headnotice'));
              const cancel = rows.find(node => node.textContent.includes('cancelnotice'));
              const users = NativeSdkView.history.querySelectorAll('[data-role=user]');
              return !!(head.compareDocumentPosition(NativeSdkView.history.querySelector('.history-gap')) & Node.DOCUMENT_POSITION_FOLLOWING)
                && !!(users[1].compareDocumentPosition(cancel) & Node.DOCUMENT_POSITION_FOLLOWING)
                && !!(cancel.compareDocumentPosition(users[2]) & Node.DOCUMENT_POSITION_FOLLOWING);
            }''')
            # Fill the middle via the real history pagination endpoint.
            page.locator('.sdk-history .history-gap-load').click()
            expect(page.locator('.sdk-history .history-gap')).to_have_count(0, timeout=30000)
            if page.locator('.sdk-history .turn-process.folded').count():
                page.locator('.sdk-history .turn-process.folded .fold-toggle').first.click()
            page.locator('.sdk-history .grp .fold-toggle').first.click()
            page.locator('.sdk-history .tool-toggle').first.click()
            expect(page.locator('.sdk-history')).to_contain_text('完整工具结果 2：')
            expect(page.locator('.sdk-history .tool-toggle').first).to_have_attribute('aria-expanded', 'true')
            raw['items'] += [item('assistant', 526, '尚未落盘的实时回复')]
            raw['items'][-1]['status'] = 'RUNNING'
            raw['items'] += [{'id': 'pending-user', 'role': 'user', 'content': '尚未回显的输入', 'status': 'queued'}]
            events.publish()
            expect(page.locator('.sdk-live')).to_contain_text('尚未落盘的实时回复')
            expect(page.locator('.sdk-live')).to_contain_text('尚未回显的输入')
            raw['items'][-2]['content'] += '，继续增长。'
            events.publish()
            expect(page.locator('.sdk-live')).to_contain_text('继续增长。')
            # Native writes can arrive without another SDK event. Use the actual
            # history poll path; the stale replay must not overwrite the answer.
            with path.open('ab') as output:
                output.write(encoded(record(526, 'PLANNER_RESPONSE', '完整落盘后的实时回复。')))
            page.evaluate('NativeSdkView.refreshHistory(NativeSdkView.generation, true)')
            expect(page.locator('.sdk-history')).to_contain_text('完整落盘后的实时回复。', timeout=30000)
            expect(page.locator('.sdk-live')).not_to_contain_text('尚未落盘的实时回复')
            expect(page.locator('.sdk-live')).to_contain_text('尚未回显的输入')
            events.publish()
            expect(page.locator('.sdk-history')).to_contain_text('完整落盘后的实时回复。')
            if screenshots:
                page.locator('.sdk-msgs').evaluate('box => box.scrollTop = box.scrollHeight')
                page.screenshot(path=str(screenshots / f'{label}-{width}-{theme}-joined.png'), full_page=True)
            page.reload(); page.wait_for_function('T.listLoaded')
            if not page.locator('.sdk-pane').count(): page.locator('#a-sdk').click()
            expect(page.locator('.sdk-history')).to_contain_text('完整落盘后的实时回复。')
            if page.evaluate('SdkView.readOnly'):
                if not page.locator('#a-session-toggle').is_visible(): page.locator('#a-more').click()
                page.locator('#a-session-toggle').click()
            page.wait_for_timeout(300); events.publish()
            page.wait_for_function('NativeSdkView.connected')
            expect(page.locator('.sdk-history')).to_contain_text('最新结论：不能回退到旧回复。', timeout=20000)
            expect(page.locator('.sdk-history [data-role=user]')).to_have_count(3)
            assert not errors, errors
            context.close()
            print(f'PASS {label} {width} {theme}: delayed connect, sparse replay, stable first input, native tools, gap fill, live append, history catchup, reload', flush=True)


def exercise_native_tool_batch(page, peer, uid, label, screenshots):
    if label == 'hub':
        resize_sdk(page, uid, 390)
        page.emulate_media(color_scheme='dark')
    send(page, '__TOOL_BATCH__ ' + label)
    box = page.locator('.sdk-msgs')
    group = box.locator('.grp').filter(has_text='verify.txt').last
    expect(group).to_be_visible(timeout=12000)
    toggle = group.get_by_role('button', name='展开工具调用组')
    if toggle.is_visible():
        toggle.click()
    rows = group.locator(':scope > .tool-entry')
    expect(rows).to_have_count(2)
    rows.first.get_by_role('button', name='展开原始参数').click()
    for index in (1, 2):
        row = rows.nth(index - 1)
        uid_call = f'fixture-{label}-{index}'
        stamp = f'2026-10-18T00:00:0{4 + index}.000Z'
        peer.release(f'tool-batch-{label}-active-{index}')
        expect(row.get_by_text('运行中…', exact=True)).to_be_visible()
        raw = wait_snapshot(page, uid, lambda raw: any(
            item.get('call_id') == uid_call and item.get('status') == 'ACTIVE' for item in raw['items']))
        live = next(item for item in raw['raw']['items'] if item.get('call_id') == uid_call)
        assert live['ts'] == stamp and live['received_at'] != stamp, live
        expect(row.locator('time')).to_have_attribute('datetime', stamp)
        expect(row.locator('time')).to_have_attribute('title', re.compile('^原生步骤创建时间'))
        expect(box.get_by_text('运行中…', exact=True)).to_have_count(1)
        expect(rows).to_have_count(2)
        if screenshots:
            page.screenshot(path=str(screenshots / f'{label}-native-call-{index}-active.png'))
        peer.release(f'tool-batch-{label}-done-{index}')
        expect(row.get_by_text(f'暂存结果 {index}', exact=True)).to_be_visible()
        peer.release(f'tool-batch-{label}-persist-{index}')
        expect(row.get_by_text(f'完整原生结果 {index}', exact=True)).to_be_visible(timeout=12000)
        expect(row.locator('time')).to_have_attribute('datetime', stamp)
        expect(rows).to_have_count(2)
        expect(box.get_by_text(f'完整原生结果 {index}', exact=True)).to_have_count(1)
        expect(box.get_by_text(f'暂存结果 {index}', exact=True)).to_have_count(0)
        expect(rows.first.get_by_role('button', name='收起原始参数')).to_be_visible()
    wait_snapshot(page, uid, lambda raw: not raw['running'])
    if screenshots:
        page.screenshot(path=str(screenshots / f'{label}-native-calls-done.png'))
    resize_sdk(page, uid, 1280)
    page.emulate_media(color_scheme='light')
    page.locator('#a-chat').click()
    conversation = page.locator('#msgs')
    if conversation.locator('.turn-process.folded > .turn-toolbar .fold-toggle').count():
        conversation.locator('.turn-process.folded > .turn-toolbar .fold-toggle').last.click()
    tool_group = conversation.locator('.grp').filter(has_text='verify.txt').last
    expect(tool_group).to_be_visible()
    collapsed = tool_group.get_by_role('button', name='展开工具调用组')
    if collapsed.is_visible():
        collapsed.click()
    for index in (1, 2):
        row = tool_group.locator(':scope > .tool-entry').nth(index - 1)
        expect(row.get_by_text(f'完整原生结果 {index}', exact=True)).to_be_visible()
        expect(row.locator('time')).to_have_attribute('datetime', f'2026-10-18T00:00:0{4 + index}.000Z')
    if screenshots:
        tool_group.scroll_into_view_if_needed()
        page.screenshot(path=str(screenshots / f'{label}-native-calls-chat.png'))
    open_sdk(page, peer, expect, uid=uid)
    print(f'PASS {label}: two native calls with identical arguments retain position and native timestamps', flush=True)


def exercise_transport(browser, base, peer, screenshots):
    (peer.root / 'native-echo-store').touch()
    context = browser.new_context(viewport={'width': 1280, 'height': 900})
    page = context.new_page()
    page.goto(base); page.wait_for_function('T.listLoaded')
    uid = page.locator('#side .item[data-uid^="agy:"]').first.get_attribute('data-uid')
    text = 'verify persisted join ' + ('hub' if '~' in uid else 'node')
    opens = []
    page.on('request', lambda request: opens.append(request.url) if request.url.endswith('/api/native-sdk/open') else None)
    open_sdk(page, peer, expect, uid=uid)
    # Subscription observes an attached runtime. It must not repeat the full
    # native writer scan from /open (nor grant permission to send).
    peer.occupy()
    try:
        assert snapshot(page, uid)['type'] == 'snapshot'
        blocked = page.request.post(base + '/api/native-sdk/open', data={'uid': uid})
        assert blocked.status == 409, blocked.text()
    finally: peer.unoccupy()
    send(page, text)
    expect(page.locator('.sdk-msgs')).to_contain_text('Synthetic Agy reply: ' + text)
    wait_snapshot(page, uid, lambda raw: not raw['running'])
    page.evaluate('NativeSdkView.refreshHistory(NativeSdkView.generation, true)')
    expect(page.locator('.sdk-history')).to_contain_text('Synthetic Agy reply: ' + text)
    expect(page.locator('.sdk-live [data-role=user]')).to_have_count(0)
    opens.clear()
    page.reload(); page.wait_for_function('T.listLoaded')
    open_sdk(page, peer, expect, uid=uid)
    expect(page.locator('.sdk-msgs')).to_contain_text('Synthetic Agy reply: ' + text)
    assert not opens, ('re-entry must subscribe without reopening', opens)
    assert len(peer.inputs(text)) == 1
    exercise_native_tool_batch(page, peer, uid, text.split()[-1], screenshots)
    exercise_skipped_question(page, peer, uid, text.split()[-1], screenshots)
    # Reproduce the report through the real bridge: cancel a turn, then send
    # new work and let native history advance past the bridge-only notice.
    expand_turns(page)
    notices = page.locator('.sdk-msgs [data-role=system]').filter(has_text='agy_sdk_interrupted:')
    notice_count = notices.count() + 1
    send(page, 'hold:join-cancel')
    expect(page.locator('#sdk-stop')).to_be_visible()
    page.locator('#sdk-stop').click()
    wait_snapshot(page, uid, lambda raw: not raw['running'])
    notice = notices.last
    expect(notices).to_have_count(notice_count)
    for index in range(2):
        followup = f'after cancellation {text} {index}'
        send(page, followup)
        wait_snapshot(page, uid, lambda raw: not raw['running'])
        page.evaluate('NativeSdkView.refreshHistory(NativeSdkView.generation, true)')
        answer = page.locator('.sdk-history [data-role=assistant]').filter(has_text='Synthetic Agy reply: ' + followup)
        expect(answer).to_have_count(1)
        expand_turns(page)
        expect(notices).to_have_count(notice_count)
        user = page.locator('.sdk-history [data-role=user]').filter(has_text=followup)
        expect(user).to_have_count(1)
        assert notice.evaluate('(node, next) => !!(node.compareDocumentPosition(next) & Node.DOCUMENT_POSITION_FOLLOWING)', user.element_handle()), page.evaluate('''() => ({
          raw: NativeSdkView.raw.items.map(m => [m.id, m.role, nativeSdkAgyStep(m)]),
          history: NativeSdkView.historyData.messages.map(m => [m.role, m.native_step_index, m.text]),
          notices: [...nativeSdkAgyHistoryJoin(NativeSdkView).notices.values()]
        })''')
        assert notice.evaluate('(node, next) => !!(node.compareDocumentPosition(next) & Node.DOCUMENT_POSITION_FOLLOWING)', answer.element_handle())
    page.reload(); page.wait_for_function('T.listLoaded')
    open_sdk(page, peer, expect, uid=uid)
    expand_turns(page)
    expect(notices).to_have_count(notice_count)
    expect(answer).to_have_count(1)
    assert notice.evaluate('(node, next) => !!(node.compareDocumentPosition(next) & Node.DOCUMENT_POSITION_FOLLOWING)', answer.element_handle())
    # BUG-20261115-234238-df94ad: native DB/transcript already contain a
    # steered user step while headless output waits for an older background
    # tool. Confirm consumption by clientMessageId before releasing NDJSON.
    send(page, 'hold:delayed-echo-' + text.split()[-1])
    wait_snapshot(page, uid, lambda raw: raw['running'])
    echo_gate = peer.root / 'steer-echo-delay'
    echo_gate.touch()
    repeated = '相同文字的独立引导 ' + text.split()[-1]
    ids = []
    for count in (1, 2):
        page.locator('#sdk-input').fill(repeated)
        with page.expect_response(lambda response: response.url.endswith('/api/native-sdk/steer')) as response:
            page.locator('#sdk-input').press('Control+Enter')
        assert response.value.ok, response.value.text()
        request_id = response.value.json()['request_id']
        ids.append(request_id)
        page.evaluate('NativeSdkView.refreshHistory(NativeSdkView.generation, true)')
        expect(page.locator('.sdk-history [data-role=user]').filter(has_text=repeated)).to_have_count(count)
        expect(page.locator('.sdk-msgs [data-role=user]').filter(has_text=repeated)).to_have_count(count)
        wait_snapshot(page, uid, lambda raw: any(item.get('request_id') == request_id and item.get('native_echo') for item in raw['items']))
        expect(page.locator('.sdk-live [data-role=user]').filter(has_text=repeated)).to_have_count(0)
    assert len(set(ids)) == 2
    assert len(peer.steers(repeated)) == 2
    page.reload(); page.wait_for_function('T.listLoaded')
    open_sdk(page, peer, expect, uid=uid)
    expect(page.locator('.sdk-msgs [data-role=user]').filter(has_text=repeated)).to_have_count(2)
    echo_gate.unlink()
    wait_snapshot(page, uid, lambda raw: sum(item.get('role') == 'user' and item.get('content') == repeated for item in raw['items']) == 2
                  and all(any(item.get('request_id') == ident and item.get('native', {}).get('conversation_id') for item in raw['items']) for ident in ids))
    expect(page.locator('.sdk-msgs [data-role=user]').filter(has_text=repeated)).to_have_count(2)
    peer.release('delayed-echo-' + text.split()[-1])
    wait_snapshot(page, uid, lambda raw: not raw['running'])
    # Whitespace-only chunks must preserve indentation for later text, allow
    # transcript hydration, and leave room for a result-only native reply.
    for prompt, expected in [
        ('__WHITESPACE_REPLY__', ['\n\n    分块回复保留 Markdown 缩进', '从原生记录补齐正文。']),
        ('__WHITESPACE_RESULT__', ['最终回执中的回复补齐正文。']),
    ]:
        request = send_agy(page, prompt)['request_id']
        final = wait_snapshot(page, uid, lambda raw: (raw.get('last_turn') or {}).get('id') == request)
        raw = final['raw']
        assert raw['last_turn']['status'] == 'completed', raw['last_turn']
        replies = [item['content'] for item in raw['items'] if item['role'] == 'assistant'
                   and (item.get('request_id') == request or item['id'] == f'agy:result:{request}')]
        assert replies == expected, replies
        for reply in expected:
            expect(page.locator('.sdk-msgs')).to_contain_text(reply.strip())
    if screenshots:
        for width, theme in [(1280, 'light'), (390, 'dark')]:
            page.set_viewport_size({'width': width, 'height': 900})
            page.emulate_media(color_scheme=theme)
            page.evaluate('() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)))')
            if not page.locator('.sdk-pane').is_visible():
                page.locator(f'#side .item[data-uid="{uid}"]').click()
            expect(page.locator('.sdk-pane')).to_be_visible()
            page.locator('.sdk-msgs').evaluate('box => box.scrollTop = box.scrollHeight')
            page.screenshot(path=str(screenshots / f'cancel-{text.split()[-1]}-{width}-{theme}.png'), full_page=True)
    context.close()
    print(text, 'PASS fake CLI transport: open, send, cancel, reconnect, delayed native echoes and identical independent steers', flush=True)


def exercise_skipped_question(page, peer, uid, label, screenshots):
    card = page.locator('[data-agy-question]')
    send(page, '__QUESTIONS__ answered')
    wait_snapshot(page, uid, lambda raw: not raw['running'])
    page.wait_for_function("""() => NativeSdkView.historyData?.messages?.some(
        item => item.role === 'tool_result' && item.text.includes('A1: 已确认'))""")
    expect(card).to_have_count(0)

    if label == 'hub':
        resize_sdk(page, uid, 390)
        page.emulate_media(color_scheme='dark')
    send(page, '__QUESTIONS__ ' + ('skipped' if label == 'hub' else 'blank'))
    expect(card).to_have_count(1)
    expect(card).to_be_visible()
    page.reload()
    page.wait_for_function('T.listLoaded')
    open_sdk(page, peer, expect, uid=uid)
    expect(card).to_have_count(1)
    editor = page.locator('#sdk-input')
    editor.fill('后续补充草稿')
    submit = card.get_by_role('button', name='发送回答')
    expect(submit).to_be_disabled()
    if screenshots:
        card.get_by_text('回答 Agy 的问题', exact=True).scroll_into_view_if_needed()
        page.screenshot(path=str(screenshots / f'{label}-agy-question-top.png'))
    single = card.get_by_role('radio', name=re.compile('^共享随机抽取两个采样点'))
    coverage = card.get_by_role('checkbox', name=re.compile('^样本覆盖率'))
    time = card.get_by_role('checkbox', name=re.compile('^运行耗时'))
    for option in (single, coverage, time):
        option.check()
    write_in = '保留原始采样编号' if label == 'node' else '保留原始样本标记'
    card.get_by_role('textbox', name=re.compile('还要保留哪一项')).fill(write_in)
    expect(submit).to_be_enabled()
    if screenshots:
        submit.scroll_into_view_if_needed()
        page.screenshot(path=str(screenshots / f'{label}-agy-question.png'))
        card.screenshot(path=str(screenshots / f'{label}-agy-question-card.png'))
    with page.expect_response('**/api/native-sdk/turn') as sent:
        submit.click()
    assert sent.value.ok, sent.value.text()
    text = sent.value.request.post_data_json['text']
    assert re.search(r'\n• 共享随机抽取两个采样点[^\n]+\n\n[^\n]+'
                     r'\n• 样本覆盖率[^\n]+\n• 运行耗时[^\n]+\n\n[^\n]+\n• ' + write_in + '$', text), text
    reply = page.locator('.sdk-msgs [data-role=assistant]').filter(has_text=write_in)
    expect(reply).to_contain_text('Synthetic Agy reply:')
    wait_snapshot(page, uid, lambda raw: not raw['running'])
    assert len(peer.inputs(text)) == 1, peer.inputs(text)
    expect(editor).to_have_value('后续补充草稿')
    expect(card).to_have_count(0)
    editor.fill('')
    resize_sdk(page, uid, 1280)
    page.emulate_media(color_scheme='light')
    print(f'PASS {label}: skipped Agy questions reopen and submit once via the ordinary FIFO; the draft is preserved', flush=True)


def exercise_questions(browser, base, peer, label, screenshots):
    (peer.root / 'native-echo-store').touch()
    context = browser.new_context(viewport={'width': 1280, 'height': 900}, color_scheme='light')
    try:
        page = context.new_page()
        page.goto(base)
        page.wait_for_function('T.listLoaded')
        uid = page.locator('#side .item[data-uid^="agy:"]').first.get_attribute('data-uid')
        open_sdk(page, peer, expect, uid=uid)
        exercise_skipped_question(page, peer, uid, label, screenshots)
    finally:
        context.close()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--binary', type=Path, default=BINARY)
    parser.add_argument('--screenshots', type=Path)
    parser.add_argument('--questions-only', action='store_true', help='Validate Agy question recovery on node and Hub')
    args = parser.parse_args()
    if args.screenshots: args.screenshots.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix='sd-agy-history-join-') as tmp, sync_playwright() as pw:
        root = Path(tmp)
        with provider('agy', root, args.binary) as (base, peer, extra):
            browser = pw.chromium.launch(headless=True)
            try:
                if args.questions_only:
                    exercise_questions(browser, base, peer, 'node', args.screenshots)
                else:
                    exercise(browser, base, peer, 'node', args.screenshots)
                    exercise_idle_replay(browser, base, peer, 'node', args.screenshots)
                    exercise_tool_join(browser, base, peer, 'node', args.screenshots)
                hub_root = root / 'hub'; hub_root.mkdir()
                hub = Hub(args.binary.resolve().with_name('sessiondock-hub'), hub_root,
                          [SimpleNamespace(name='JoinNode', token=TOKEN,
                           port=int(extra['SESSIONDOCK_NODE_BIND'].rsplit(':', 1)[1]))])
                hub.start()
                try:
                    hub_base = f'http://127.0.0.1:{hub.port}'
                    if args.questions_only:
                        exercise_questions(browser, hub_base, peer, 'hub', args.screenshots)
                    else:
                        exercise(browser, hub_base, peer, 'hub', args.screenshots)
                        exercise_idle_replay(browser, hub_base, peer, 'hub', args.screenshots)
                        exercise_tool_join(browser, hub_base, peer, 'hub', args.screenshots)
                finally: hub.stop()
            finally:
                browser.close()
                if args.questions_only:
                    stop_private_sdkhosts(root)
        if args.questions_only:
            return
        transport_root = root / 'transport'; transport_root.mkdir()
        with provider('agy', transport_root, args.binary) as (base, peer, extra):
            browser = pw.chromium.launch(headless=True)
            try:
                exercise_transport(browser, base, peer, args.screenshots)
                hub_root = transport_root / 'hub'; hub_root.mkdir()
                hub = Hub(args.binary.resolve().with_name('sessiondock-hub'), hub_root,
                          [SimpleNamespace(name='TransportNode', token=TOKEN,
                           port=int(extra['SESSIONDOCK_NODE_BIND'].rsplit(':', 1)[1]))])
                hub.start()
                try: exercise_transport(browser, f'http://127.0.0.1:{hub.port}', peer, args.screenshots)
                finally: hub.stop()
            finally:
                browser.close()
                stop_private_sdkhosts(transport_root)


if __name__ == '__main__':
    main()
