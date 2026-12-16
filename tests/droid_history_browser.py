#!/usr/bin/env python3
"""Droid history and SDK replay show only user-visible conversation records."""
import argparse
import json
import tempfile
from pathlib import Path
from types import SimpleNamespace
from urllib.parse import quote, urlencode

from playwright.sync_api import expect, sync_playwright
from claude_sdk_browser import open_sdk
from droid_sdk_fixtures import DroidFixture
from history_fixtures import BINARY
from hub_fixtures import Hub
from node_auth_fixtures import TOKEN, free_port, node_env


def reminder(suffix):
    return {'type': 'message', 'id': '__internal__system-reminder__' + suffix,
            'timestamp': '2026-11-09T01:00:01Z',
            'message': {'role': 'user', 'visibility': 'llm_only',
                        'content': [{'type': 'text', 'text':
                                     '<system-reminder>InternalReminderOnlyNeedle</system-reminder>'}]}}


def seed(f):
    rows = list(map(json.loads, f.path.read_text().splitlines()))
    rows[-1]['message']['openaiPhase'] = 'final_answer'
    rows[-1]['message']['content'].insert(0, {
        'type': 'thinking', 'thinking': '', 'signature': 'OpaqueHistorySignature',
        'signatureProvider': 'anthropic', 'durationMs': 200,
    })
    # Unknown records still have a visible fallback, before the replay boundary.
    rows.insert(1, {'type': 'future_native_record', 'text': 'UnknownRecordPreserved'})
    rows.insert(3, {'type': 'todo_state', 'id': 'todo-1',
                    'todos': {'todos': [{'id': '1', 'status': 'completed',
                                         'content': 'BookkeepingOnlyNeedle'}]}, 'messageIndex': 1})
    rows.append({'type': 'agent_turn_outcome', 'turnId': 'turn-1',
                 'reason': 'completed', 'resultKind': 'text'})
    rows.append(reminder('seed'))
    for mid, visibility, text in [
        ('context', 'llm_only', 'OrdinaryContextPreserved'),
        ('literal', 'visible', 'Quoted <system-reminder>LiteralReminderPreserved</system-reminder>'),
        ('__internal__system-reminder__literal', 'visible', 'VisibleIdentityPreserved'),
    ]:
        rows.append({'type': 'message', 'id': mid, 'timestamp': '2026-11-09T01:00:01Z',
                     'message': {'role': 'user', 'visibility': visibility,
                                 'content': [{'type': 'text', 'text': text}]}})
    rows.append({'type': 'message', 'id': 'droid-notice', 'timestamp': '2026-11-09T01:00:02Z',
                 'message': {'role': 'user', 'systemNotice': True, 'visibility': 'user_only',
                             'content': [{'type': 'text', 'text': 'Droid system notice'}]}})
    f.path.write_text(''.join(json.dumps(row) + '\n' for row in rows))
    ask_rows = [
        {'type': 'session_start', 'id': 'droid-anthropic-askuser',
         'title': 'Droid Anthropic AskUser session', 'owner': 'synthetic',
         'version': 2, 'cwd': str(f.cwd)},
        {'type': 'message', 'id': 'ask-u1', 'timestamp': '2026-11-08T01:00:00Z',
         'message': {'role': 'user',
                     'content': [{'type': 'text', 'text': 'Check config and ask before deploying'}]}},
        {'type': 'message', 'id': 'ask-a1', 'timestamp': '2026-11-08T01:00:01Z',
         'message': {'role': 'assistant', 'modelId': 'claude-sonnet-5-5',
                     'content': [
                         {'type': 'thinking', 'thinking': 'Inspecting config before asking user.'},
                         {'type': 'text', 'text': 'Let me inspect the configuration first.'},
                         {'type': 'tool_use', 'id': 'toolu_read_1', 'name': 'Read',
                          'input': {'file_path': '/synthetic/config.toml'}},
                     ]}},
        {'type': 'message', 'id': 'ask-tr1', 'timestamp': '2026-11-08T01:00:02Z',
         'message': {'role': 'user',
                     'content': [{'type': 'tool_result', 'tool_use_id': 'toolu_read_1',
                                  'content': 'mode = "staging"'}]}},
        {'type': 'message', 'id': 'ask-a2', 'timestamp': '2026-11-08T01:00:03Z',
         'message': {'role': 'assistant', 'modelId': 'claude-sonnet-5-5',
                     'content': [
                         {'type': 'tool_use', 'id': 'toolu_ask_1', 'name': 'AskUser',
                          'input': {'questions': [{
                              'header': 'Environment',
                              'question': 'Which target should we deploy to?',
                              'options': [
                                  {'label': 'Staging', 'description': 'Pre-prod'},
                                  {'label': 'Production', 'description': 'Live'},
                              ],
                          }]}},
                     ]}},
        {'type': 'message', 'id': 'ask-tr2', 'timestamp': '2026-11-08T01:00:04Z',
         'message': {'role': 'user',
                     'content': [{'type': 'tool_result', 'tool_use_id': 'toolu_ask_1',
                                  'content': 'User answered:\n- Environment: Staging\n- Note: verify smoke checks first'}]}},
        {'type': 'message', 'id': 'ask-final', 'timestamp': '2026-11-08T01:00:05Z',
         'message': {'role': 'assistant', 'modelId': 'claude-sonnet-5-5',
                     'content': [{'type': 'text',
                                  'text': 'Non-OpenAI Droid final conclusion stays visible outside folded process.'}]}},
        {'type': 'agent_turn_outcome', 'turnId': 'turn-ask-1',
         'reason': 'completed', 'resultKind': 'text'},
    ]
    f.ask_path = f.path.parent / 'droid-anthropic-askuser.jsonl'
    f.ask_path.write_text(''.join(json.dumps(row) + '\n' for row in ask_rows))
    (f.root / 'replay-history').touch()


def check(browser, base, f, label, shots):
    page = browser.new_page(viewport={'width': 1280, 'height': 900}, color_scheme='light')
    errors = []
    page.on('pageerror', lambda error: errors.append(str(error)))
    page.goto(base, wait_until='networkidle')
    pane = page.locator('.native-sdk-pane')

    # Non-OpenAI Droid session (no openaiPhase): final conclusion stays visible
    # outside the folded process, while AskUser emits structured question/answer
    # bubbles revealed when expanding the turn process.
    ask_card = page.locator('#side .item').filter(has_text='Droid Anthropic AskUser session').first
    expect(ask_card).to_be_visible()
    ask_uid = ask_card.get_attribute('data-uid')
    ask_card.click()
    final_text = 'Non-OpenAI Droid final conclusion stays visible outside folded process.'
    expect(pane).to_contain_text(final_text)
    assert page.evaluate('S.compactTurns') is True
    fold_toggle = pane.get_by_role('button', name='展开本轮过程')
    expect(fold_toggle).to_have_count(1)
    expect(fold_toggle).to_have_attribute('aria-expanded', 'false')
    expect(pane.get_by_text(final_text, exact=True)).to_be_visible()
    expect(pane.locator('.turn-process-body')).to_be_hidden()
    expect(pane.locator('.msg[data-role="question"]')).to_have_count(0)
    fold_toggle.click()
    expect(pane.locator('.turn-process-body')).to_be_visible()
    q_bubble = pane.locator('.msg[data-role="question"]')
    expect(q_bubble).to_have_count(1)
    expect(q_bubble).to_be_visible()
    expect(q_bubble).to_contain_text('Which target should we deploy to?')
    a_bubble = pane.locator('.msg[data-role="answer"]')
    expect(a_bubble).to_have_count(1)
    expect(a_bubble).to_be_visible()
    expect(a_bubble).to_contain_text('Environment: Staging')
    expect(a_bubble).to_contain_text('verify smoke checks first')
    expect(pane.get_by_text(final_text, exact=True)).to_have_count(1)
    expect(pane.get_by_text(final_text, exact=True)).to_be_visible()
    ask_wire = page.request.get(base + '/api/messages/' + quote(ask_uid, safe='')).json()
    ask_msgs = ask_wire['messages']
    q_msg = next(m for m in ask_msgs if m['role'] == 'question')
    assert q_msg['name'] == 'AskUser' and q_msg['questions'][0]['question'] == 'Which target should we deploy to?', q_msg
    a_msg = next(m for m in ask_msgs if m['role'] == 'answer')
    assert 'Environment: Staging' in a_msg['text'] and 'verify smoke checks first' in a_msg['text'], a_msg
    final_idx, final_msg = next((i, m) for i, m in enumerate(ask_msgs) if m.get('text') == final_text)
    assert final_msg['role'] == 'assistant' and final_msg.get('phase') is None, final_msg
    span_complete = ask_wire['presentation']['spans'][0]['complete']
    folded_items = [idx for item in span_complete if 'turn' in item for idx in item['turn']['items']]
    assert final_idx not in folded_items, (final_idx, span_complete)
    assert any(item.get('m', {}).get('index') == final_idx for item in span_complete), span_complete

    card = page.locator('#side .item').filter(has_text='Droid isolated browser session').first
    expect(card).to_be_visible()
    uid = card.get_attribute('data-uid')
    card.click()
    expect(pane).to_contain_text('earlier Droid answer')
    page.locator('#a-turns').click()

    def assert_history():
        expect(pane.locator('.msg[data-role="thinking"]')).to_have_count(0)
        expect(pane).not_to_contain_text('OpaqueHistorySignature')
        expect(pane).not_to_contain_text('agent_turn_outcome')
        expect(pane).not_to_contain_text('todo_state')
        expect(pane).not_to_contain_text('InternalReminderOnlyNeedle')
        for text in ('OrdinaryContextPreserved', 'LiteralReminderPreserved', 'VisibleIdentityPreserved'):
            expect(pane).to_contain_text(text)
        expect(pane).to_contain_text('UnknownRecordPreserved')
        notice = pane.locator('.msg[data-role="system"]').filter(has_text='Droid system notice')
        expect(notice).to_have_count(1)
        expect(notice.get_by_role('button', name='回退对话与文件')).to_have_count(0)
        expect(pane.get_by_text('earlier Droid answer', exact=True)).to_have_count(1)
        expect(pane.get_by_text('earlier Droid answer', exact=True)).to_be_visible()

    assert_history()
    endpoint = '/api/messages/' + quote(uid, safe='')
    history = page.request.get(base + endpoint).json()
    assert [m['role'] for m in history['messages']] == [
        'system', 'user', 'assistant', 'system', 'user', 'user', 'system',
    ], history
    # Internal-only appends advance the physical cursor without new content.
    with f.path.open('a') as stream:
        stream.write(json.dumps({'type': 'agent_turn_outcome', 'turnId': 'turn-2',
                                 'reason': 'cancelled', 'resultKind': 'text'}) + '\n')
        stream.write(json.dumps(reminder('append')) + '\n')
    query = urlencode({'start': history['end'], 'head': history['version']['head'],
                       'anchor': history['anchor'], 'window': 1})
    delta = page.request.get(base + endpoint + '?' + query).json()
    assert not delta['reset'] and not delta['messages'] and delta['end'] > history['end'], delta
    hits = page.request.get(base + '/api/search?q=BookkeepingOnlyNeedle').json()
    assert not hits['results'], hits
    hits = page.request.get(base + '/api/search?q=InternalReminderOnlyNeedle').json()
    assert not hits['results'], hits
    open_sdk(page, f, expect, uid=uid)
    page.wait_for_function('NativeSdkView.items.some(i => i.role === "assistant")')
    assert not page.evaluate('NativeSdkView.raw.items.some(i => (i.text || "").includes("InternalReminderOnlyNeedle"))')
    assert not page.evaluate('NativeSdkView.raw.items.some(i => i.role === "thinking")')
    assert_history()

    # Hold the transport on both cold reload and warm cached re-open. History
    # must remain useful during connection, rather than hiding the entire pane.
    for width, theme in [(1280, 'light'), (390, 'dark')]:
        page.set_viewport_size({'width': width, 'height': 900 if width == 1280 else 844})
        page.emulate_media(color_scheme=theme)
        held = []
        page.route('**/api/native-sdk/events?*', lambda route: held.append(route))
        for mode in ('reload', 'cached'):
            if mode == 'reload':
                page.reload(wait_until='domcontentloaded')
            else:
                if width == 390:
                    page.locator('#detail .mobile-back').click()
                page.locator(f'#side .item[data-uid="{uid}"]').click()
            page.wait_for_function('NativeSdkView.historyData?.messages?.length > 0 && !NativeSdkView.connected')
            expect(pane).to_contain_text('earlier Droid answer')
            page.wait_for_timeout(150)
            assert held, 'SDK transport was not held'
            assert_history()
            page.screenshot(path=str(shots / f'{label}-{width}-{mode}-connecting.png'), full_page=True)
            for route in held:
                route.continue_()
            held.clear()
            page.wait_for_function('NativeSdkView.connected && NativeSdkView.items.some(i => i.role === "assistant")')
            assert_history()
            page.screenshot(path=str(shots / f'{label}-{width}-{mode}-connected.png'), full_page=True)
        page.unroute('**/api/native-sdk/events?*')
    assert not errors, errors
    page.close()
    print(f'PASS {label}: history/replay, cached re-open, internal reminder append/search, literal/context preservation, wide/light and narrow/dark', flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--screenshots', type=Path, default=Path(tempfile.gettempdir()) / 'sd-droid-history')
    args = parser.parse_args()
    args.screenshots.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix='sd-droid-history-') as root, sync_playwright() as pw:
        f = DroidFixture(root)
        seed(f)
        port = free_port()
        with f.server(BINARY, node_env(Path(root), port, '127.0.0.0/8')) as base:
            browser = pw.chromium.launch(headless=True)
            check(browser, base, f, 'node', args.screenshots)
            hubroot = Path(root) / 'hub'
            hubroot.mkdir()
            hub = Hub(BINARY.with_name('sessiondock-hub'), hubroot,
                      [SimpleNamespace(name='DroidNode', token=TOKEN, port=port)])
            hub.start()
            try:
                check(browser, f'http://127.0.0.1:{hub.port}', f, 'hub', args.screenshots)
            finally:
                hub.stop()
                browser.close()


if __name__ == '__main__':
    main()
