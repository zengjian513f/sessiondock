#!/usr/bin/env python3
"""SDK async questions: native item/history recovery, real choices and delivery."""
import argparse
import asyncio
from contextlib import ExitStack
import json
from pathlib import Path
import tempfile
from types import SimpleNamespace
from playwright.sync_api import sync_playwright, expect
from codex_sdk_browser import build, server, THREAD
from codex_sdk_fixtures import FakeAppServer
from history_fixtures import BINARY, codex_message, codex_row, encoded
from hub_fixtures import Hub, free_port
from node_auth_fixtures import TOKEN, node_env
from sdk_ui_fixtures import start_sdk

QUESTIONS = [
    {'title': '气泡折叠规则：助手正文完整显示，用户长输入和思考保留折叠。你希望采用哪种？',
     'options': ['采用上述规则', '用户输入也始终完整显示', '只让最终回答完整显示，过程说明仍折叠']},
    {'title': '补充说明 / Additional details'},
]

VERIFIED_TURN = 'verified-answer-turn'
VERIFIED_QUESTION = '本轮要验证哪组配置？'
VERIFIED_CHOICE = '只验证基础配置'
VERIFIED_REPLY = '我会按你选的配置继续。'


def append_verified_answer(rollout):
    def response(role, text, phase=None):
        row = codex_message(role, text)
        row['payload']['internal_chat_message_metadata_passthrough'] = {'turn_id': VERIFIED_TURN}
        if phase:
            row['payload']['phase'] = phase
        return row

    rows = [
        codex_row('event_msg', {'type': 'task_started', 'turn_id': VERIFIED_TURN}),
        response('user', '验证之前先确认配置。'),
        codex_row('response_item', {'type': 'custom_tool_call', 'name': 'exec',
            'call_id': 'outer-call', 'input': 'text(await tools.message_user__request_user_input(...))'}),
        codex_row('retained_context', {'type': 'verified_answer', 'turn_id': VERIFIED_TURN,
            'call_id': 'exec-inner-call', 'acceptance_order': 8, 'questions': [
                {'question': VERIFIED_QUESTION, 'answer': VERIFIED_CHOICE},
                {'question': '补充说明', 'answer': '保留上一次的结果。'},
            ]}),
        codex_row('response_item', {'type': 'custom_tool_call_output', 'call_id': 'outer-call',
            'output': json.dumps({'answers': {'config': {'answers': [VERIFIED_CHOICE]}}}, ensure_ascii=False)}),
        response('assistant', VERIFIED_REPLY, 'commentary'),
        response('assistant', '配置验证已完成。', 'final_answer'),
        codex_row('event_msg', {'type': 'task_complete', 'turn_id': VERIFIED_TURN}),
    ]
    with rollout.open('ab') as stream:
        stream.writelines(map(encoded, rows))


def check_verified_answer(page, pane, screenshot):
    turn = pane.locator(f'.turn-process[data-turn-id="{VERIFIED_TURN}"]')
    turn.locator('.turn-toolbar .fold-toggle').click()
    answer = turn.locator('.msg[data-role="answer"]')
    expect(answer).to_have_count(1)
    expect(answer).to_contain_text(VERIFIED_QUESTION)
    expect(answer).to_contain_text(VERIFIED_CHOICE)
    expect(answer).to_contain_text('保留上一次的结果。')
    expect(answer.locator('input, button[data-question-option]')).to_have_count(0)
    reply = turn.locator('.msg[data-role="assistant"]').get_by_text(VERIFIED_REPLY, exact=True)
    expect(reply).to_be_visible()
    assert answer.evaluate('(node, reply) => !!(node.compareDocumentPosition(reply) & Node.DOCUMENT_POSITION_FOLLOWING)',
                           reply.element_handle())
    answer.scroll_into_view_if_needed()
    page.screenshot(path=str(screenshot))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--binary', type=Path, default=BINARY)
    parser.add_argument('--screenshots', type=Path, required=True)
    args = parser.parse_args()
    args.screenshots.mkdir(parents=True, exist_ok=True)
    with sync_playwright() as p:
        browser = p.chromium.launch(headless=True)
        for target, theme, width in [(target, theme, width)
                for target in ('node', 'hub') for theme in ('light', 'dark') for width in (1440, 390)]:
            label = f'{target}-{theme}-{width}'
            with tempfile.TemporaryDirectory(prefix='sd-sdk-question-') as tmp:
                root = Path(tmp)
                corpus = build(root)
                append_verified_answer(corpus.paths['sdk'])
                port = free_port()
                extra = node_env(root, port, '127.0.0.0/8') if target == 'hub' else {}
                with FakeAppServer(root/'app.sock', corpus.paths['sdk'], THREAD) as fake, \
                        server(corpus, args.binary, root/'app.sock', extra) as base, ExitStack() as stack:
                    if target == 'hub':
                        hub_root = root / 'hub'
                        hub_root.mkdir()
                        hub = Hub(args.binary.resolve().with_name('sessiondock-hub'), hub_root,
                                  [SimpleNamespace(name='QuestionNode', token=TOKEN, port=port)])
                        stack.callback(hub.stop)
                        hub.start()
                        base = f'http://127.0.0.1:{hub.port}'
                    context = browser.new_context(viewport={'width': width, 'height': 900}, color_scheme=theme)
                    page = context.new_page()
                    errors = []
                    page.on('pageerror', lambda error: errors.append(str(error)))
                    page.goto(base, wait_until='networkidle')
                    uid_tail = corpus.uid('sdk').split(':', 1)[1]
                    session = page.locator(f'#side .item[data-uid$="{uid_tail}"]')
                    query = page.locator('#q')
                    query.fill(VERIFIED_CHOICE)
                    query.press('Enter')
                    expect(session.locator('.snip mark')).to_have_text(VERIFIED_CHOICE)
                    page.locator('#side-search-exit').click()
                    session.click()
                    check_verified_answer(page, page.locator('.sdk-history'),
                                          args.screenshots/f'{label}-verified-sdk.png')
                    page.locator('#a-chat').click()
                    check_verified_answer(page, page.locator('#msgs'),
                                          args.screenshots/f'{label}-verified-chat.png')
                    page.locator('#a-sdk').click()
                    start_sdk(page)
                    expect(page.locator('#sdk-input')).to_be_visible()
                    page.locator('#sdk-input').click()
                    page.wait_for_function('CodexSdkView.connected')
                    page.locator('#sdk-input').fill('question scenario')
                    page.locator('#sdk-send').click()
                    fake.wait_for(lambda: fake.turn)
                    expect(page.locator('.sdk-live')).to_contain_text('question scenario')
                    def notify(method, raw):
                        asyncio.run_coroutine_threadsafe(fake.notify(method, {'turnId': fake.turn, **raw}), fake.loop).result(timeout=5)
                    item = {'id': 'async-call-1', 'type': 'agentMessage', 'text': 'Question text fallback',
                            'delivery': 'async', 'phase': 'final_answer', 'questions': QUESTIONS}
                    notify('item/completed', {'item': item})
                    card = page.locator('[data-sdk-async-question="async-call-1"]')
                    expect(card).to_contain_text(QUESTIONS[0]['title'])
                    expect(card.locator('input:checked')).to_have_count(0)
                    card.get_by_role('button', name='提交回答').click()
                    expect(page.locator('.sdk-input-feedback')).to_contain_text('请回答每个问题')
                    assert not fake.methods('turn/steer')
                    card.get_by_label('只让最终回答完整显示，过程说明仍折叠', exact=True).check()
                    card.get_by_placeholder('输入答案', exact=True).fill('保留手动展开状态')
                    card_node = card.element_handle()
                    # Codex can start and finish more tools before the next history poll.
                    for index in range(3):
                        tool = {'id': f'continued-tool-{index}', 'type': 'commandExecution',
                                'command': f'python check_{index}.py', 'status': 'inProgress',
                                'aggregatedOutput': ''}
                        notify('item/started', {'item': tool})
                        node = page.locator(f'[data-sdk-item="{tool["id"]}"]')
                        expect(node).to_be_attached()
                        if index == 0:
                            page.screenshot(path=str(args.screenshots/f'{label}-continued-tool.png'))
                        assert node.evaluate(
                            '(tool, card) => !!(tool.compareDocumentPosition(card) & Node.DOCUMENT_POSITION_FOLLOWING)',
                            card_node), 'a new tool was inserted below the pending question'
                        notify('item/completed', {'item': {**tool, 'status': 'completed',
                                                          'aggregatedOutput': f'检查 {index} 完成'}})
                    group = page.locator('.sdk-live .sdk-tool-group').last
                    toggle = group.locator('.group-preview .fold-toggle')
                    expect(group.locator('.group-count')).to_have_text('🔧 ×3')
                    expect(group.locator('.tool-active-tail')).to_have_count(0)
                    toggle.click()
                    expect(group.locator('.tool-out:visible')).to_have_count(3)
                    page.evaluate('() => CodexSdkView.refreshHistory(CodexSdkView.generation, true)')
                    expect(group.locator('.tool-out:visible')).to_have_count(3)
                    assert group.evaluate('(group, card) => group.nextElementSibling === card', card_node)
                    toggle.click()
                    expect(group.locator('.tool-out:visible')).to_have_count(0)
                    # Continued work must preserve selected answers and typed text.
                    notify('item/started', {'item': {'id': 'progress', 'type': 'agentMessage', 'text': 'Continuing work'}})
                    progress = page.locator('[data-sdk-item="progress"]')
                    expect(progress).to_be_attached()
                    assert progress.evaluate('(message, card) => message.nextElementSibling === card', card_node)
                    expect(card.locator('input:checked')).to_have_count(1)
                    expect(card.get_by_placeholder('输入答案', exact=True)).to_have_value('保留手动展开状态')
                    card.scroll_into_view_if_needed()
                    page.screenshot(path=str(args.screenshots/f'{label}-selected.png'))
                    assert card.evaluate('(e) => e.scrollWidth <= e.clientWidth + 1')
                    # Snapshot recovery must restore the pending question.
                    page.reload(wait_until='networkidle')
                    expect(card).to_contain_text(QUESTIONS[0]['title'])
                    card.get_by_placeholder('其他答案').fill('自定义选择')
                    card.get_by_placeholder('输入答案', exact=True).fill('保留手动展开状态')
                    page.locator('#sdk-input').fill('草稿不应被回答覆盖')
                    # A failed HTTP submit retains answers and can be retried.
                    page.route('**/api/codex-sdk/turn', lambda route: route.fulfill(status=503, content_type='application/json', body='{"error":"synthetic failure"}'), times=1)
                    card.get_by_role('button', name='提交回答').click()
                    expect(page.locator('.sdk-input-feedback')).to_contain_text('回答失败')
                    expect(card.get_by_placeholder('其他答案')).to_have_value('自定义选择')
                    card.get_by_role('button', name='提交回答').click()
                    steer = fake.wait_for(lambda: fake.methods('turn/steer'))[-1]['params']
                    assert steer['threadId'] == THREAD and steer['expectedTurnId'] == fake.turn, steer
                    assert steer['input'][0]['text'] == QUESTIONS[0]['title']+'\n• 自定义选择\n\n'+QUESTIONS[1]['title']+'\n• 保留手动展开状态', steer
                    expect(page.locator('#sdk-input')).to_have_value('草稿不应被回答覆盖')
                    expect(card).to_have_count(0)
                    assert not fake.responses(), 'async question must not send a JSON-RPC server-request result'
                    # Cold history recovery, without an app-server item/snapshot.
                    page.locator('#sdk-stop').click()
                    expect(page.locator('#sdk-stop')).to_be_hidden()
                    with corpus.paths['sdk'].open('a') as f:
                        f.write(json.dumps(codex_row('response_item', {'type': 'function_call', 'name': 'request_user_input_async',
                            'call_id': 'async-history', 'arguments': json.dumps({'questions': QUESTIONS[:1]}, ensure_ascii=False)}))+'\n')
                        f.write(json.dumps(codex_row('response_item', {'type': 'function_call_output', 'call_id': 'async-history', 'output': '{"accepted":true}'}))+'\n')
                    page.reload(wait_until='networkidle')
                    history_card = page.locator('[data-sdk-async-question="async-history"]')
                    expect(history_card).to_be_visible()
                    history_card.get_by_label('采用上述规则', exact=True).check()
                    history_card.scroll_into_view_if_needed()
                    page.screenshot(path=str(args.screenshots/f'{label}-history.png'))
                    history_card.get_by_role('button', name='提交回答').click()
                    start = fake.wait_for(lambda: fake.methods('turn/start') if len(fake.methods('turn/start')) == 2 else None)[-1]['params']
                    assert start['input'][0]['text'] == QUESTIONS[0]['title']+'\n• 采用上述规则', start
                    assert len(fake.methods('turn/steer')) == 1
                    assert not errors, errors
                    context.close()
                    print(f'PASS {label}: verified answer history, live tool order, disclosure, reload, selection/free text, retry, steer/start, draft', flush=True)
        browser.close()


if __name__ == '__main__':
    main()
