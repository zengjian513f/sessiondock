#!/usr/bin/env python3
"""OMP read-model, SDK mode, and CLI mode end-to-end browser verification through Chromium."""
import argparse
import json
import tempfile
import uuid
from pathlib import Path
from types import SimpleNamespace
from urllib.parse import quote

from claude_sdk_browser import open_sdk, post, send, snapshot, wait_snapshot
from sdk_send_gesture_fixtures import click_native_steer
from history_fixtures import BINARY
from hub_fixtures import Hub
from new_session_model_browser import open_dialog
from node_auth_fixtures import TOKEN, free_port, node_env
from omp_sdk_fixtures import GATEWAY_MODELS, MODELS, OmpFixture, native_uid
from sdk_usage_fixtures import close_more, reveal


def check_model_picker(browser, fixture, base, screenshots):
    from playwright.sync_api import expect

    model = GATEWAY_MODELS[1]
    for width, theme in [(1793, 'dark'), (1793, 'light'), (390, 'light'), (390, 'dark')]:
        page = browser.new_page(viewport={'width': width, 'height': 900}, color_scheme=theme)
        page.goto(base, wait_until='domcontentloaded')
        open_sdk(page, fixture, expect)
        expect(page.locator('html')).to_have_attribute('data-theme', theme)
        trigger = reveal(page, '#sdk-model-pick')
        trigger.click()
        menu = page.locator('#sdk-model-menu')
        search = page.locator('#sdk-model-search')
        choices = page.locator('#sdk-model-options')
        expect(search).to_be_focused()
        expect(menu.get_by_role('button', name='刷新模型列表')).to_be_visible()
        search.press_sequentially('vercel')
        expect(choices.get_by_role('option')).to_have_count(len(GATEWAY_MODELS))
        row = choices.locator(f'[title="{model["selector"]}"]')
        expect(row.locator('span')).to_have_text(f'{model["name"]} ({model["provider"]})')
        expect(row.locator('small')).to_have_text(model['selector'])
        if screenshots:
            prefix = screenshots / f'omp-model-{width}-{theme}'
            page.screenshot(path=f'{prefix}-page.png')
            menu.screenshot(path=f'{prefix}-menu.png')
        name, identifier = row.locator('span'), row.locator('small')
        name_box, id_box = name.bounding_box(), identifier.bounding_box()
        assert id_box['y'] >= name_box['y'] + name_box['height'], (name_box, id_box)
        for label in (name, identifier):
            assert label.evaluate('el => el.scrollWidth <= el.clientWidth'), label.text_content()
        assert choices.evaluate('el => el.scrollHeight > el.clientHeight && el.scrollWidth === el.clientWidth')
        expect(choices).to_have_css('scrollbar-width', 'thin')
        menu_box = menu.bounding_box()
        assert 0 <= menu_box['x'] and menu_box['x'] + menu_box['width'] <= width
        search.press('ArrowUp')
        expect(choices.get_by_role('option').last).to_have_class('new-model-option active')
        assert choices.evaluate('el => el.scrollTop > 0')
        search.press('Escape')
        expect(menu).to_be_hidden()
        expect(trigger).to_be_focused()
        close_more(page)
        page.close()


def check_model_refresh(page, fixture, expect, screenshots):
    trigger = reveal(page, '#sdk-model-pick')
    trigger.click()
    menu = page.locator('#sdk-model-menu')
    search = menu.get_by_role('searchbox')
    refresh = menu.get_by_role('button', name='刷新模型列表')
    status = menu.get_by_role('status')
    current = page.locator('#sdk-model').input_value()
    model = {
        'provider': 'openai-codex', 'kind': 'chat', 'id': 'gpt-6.3-astra',
        'selector': 'openai-codex/gpt-6.3-astra', 'name': 'GPT-6.3 Astra',
        'thinking': ['low', 'medium', 'high'],
    }
    new_choice = menu.locator(f'[title="{model["selector"]}"]')
    search.fill('openai')
    expect(new_choice).to_have_count(0)
    expect(menu.get_by_role('option').first).to_be_visible()

    intercepted = []
    page.route('**/api/native-sdk/models', lambda route: intercepted.append(route), times=1)
    search.press('Tab')
    expect(refresh).to_be_focused()
    refresh.press('Enter')
    expect(refresh).to_have_attribute('aria-busy', 'true')
    expect(status).to_have_text('正在刷新…')
    expect(menu.get_by_role('option').first).to_be_visible()
    assert intercepted[0].request.post_data_json == {'agent': '', 'uid': fixture.uid, 'refresh': True}
    intercepted[0].fulfill(status=503, json={'error': 'fixture catalog unavailable'})
    expect(status).to_have_text('刷新失败，可重试')
    expect(search).to_have_value('openai')
    expect(menu.get_by_role('option').first).to_be_visible()
    if screenshots:
        menu.screenshot(path=screenshots / 'omp-model-refresh-error.png')

    fixture.model_catalog.write_text(json.dumps({'models': [*MODELS, model]}))
    with page.expect_response('**/api/native-sdk/models') as response:
        refresh.click()
    catalog = response.value.json()
    assert response.value.ok and catalog.get('ok'), catalog
    assert model['selector'] in [row['id'] for row in catalog['raw']['models']], catalog
    expect(status).to_have_text('已刷新')
    expect(menu).to_be_visible()
    expect(search).to_have_value('openai')
    expect(page.locator('#sdk-model')).to_have_value(current)
    expect(new_choice).to_be_visible()
    if screenshots:
        menu.screenshot(path=screenshots / 'omp-model-refresh-success.png')
    new_choice.click()
    expect(page.locator('#sdk-model')).to_have_value(model['selector'])
    expect(page.locator('#sdk-send')).to_be_enabled()
    assert any(row.get('type') == 'set_model' and row.get('provider') == model['provider']
               and row.get('modelId') == model['id']
               for row in map(json.loads, fixture.received.read_text().splitlines()))
    close_more(page)


def seed_readmodel_cases(fixture):
    # Non-session <session_dir>/changes.jsonl alongside subagents must be ignored.
    change_row = json.dumps({'type': 'change', 'file': 'README.md', 'timestamp': '2026-12-10T08:01:04.000Z'}) + '\n'
    (fixture.subagent_path.parent / 'changes.jsonl').write_text(change_row)

    # Top-level forkTrigger="task" subagent must attach to its parent rather than appearing as a standalone session.
    task_sub_sid = '22222222-2222-4222-8222-222222222222'
    task_sub_path = fixture.path.parent / f'2026-12-10T08-01-04-000Z_{task_sub_sid}.jsonl'
    task_sub_rows = [
        {'type': 'title', 'v': 1, 'title': 'TaskForkWorker', 'updatedAt': '2026-12-10T08:01:04.000Z'},
        {'type': 'session', 'version': 3, 'id': task_sub_sid, 'timestamp': '2026-12-10T08:01:04.000Z',
         'cwd': str(fixture.cwd), 'parentSession': str(fixture.path), 'forkTrigger': 'task'},
        {'type': 'session_init', 'id': 'tsi1', 'parentId': None, 'timestamp': '2026-12-10T08:01:04.100Z',
         'agent': 'researcher', 'task': 'Verify top-level task fork subagent',
         'resolvedModel': 'google-ai-ultra/gemini-4-neon'},
        {'type': 'message', 'id': 'tsu1', 'parentId': 'tsi1', 'timestamp': '2026-12-10T08:01:04.200Z',
         'message': {'role': 'user', 'content': [{'type': 'text', 'text': 'Verify top-level task fork subagent'}],
                     'attribution': 'user'}},
        {'type': 'message', 'id': 'tsa1', 'parentId': 'tsu1', 'timestamp': '2026-12-10T08:01:04.500Z',
         'message': {'role': 'assistant', 'provider': 'google-ai-ultra', 'model': 'gemini-4-neon',
                     'stopReason': 'stop',
                     'content': [{'type': 'text', 'text': 'Top-level task subagent report ready.'}]}},
    ]
    task_sub_path.write_text(''.join(json.dumps(r) + '\n' for r in task_sub_rows))

    # Multi-segment provider/model + mid-turn steering + aborted with errorMessage.
    edge_sid = '33333333-3333-4333-8333-333333333333'
    edge_path = fixture.path.parent / f'2026-12-10T07-50-00-000Z_{edge_sid}.jsonl'
    full_model = 'vercel-ai-gateway/deepseek/deepseek-v4.1-flash-1017-ultrafast'
    edge_rows = [
        {'type': 'title', 'v': 1, 'title': 'OMP ReadModel Edge Session', 'updatedAt': '2026-12-10T07:55:00.000Z'},
        {'type': 'session', 'version': 3, 'id': edge_sid, 'timestamp': '2026-12-10T07:50:00.000Z',
         'cwd': str(fixture.cwd)},
        {'type': 'message', 'id': 'eu1', 'parentId': None, 'timestamp': '2026-12-10T07:50:01.000Z',
         'message': {'role': 'user', 'content': [{'type': 'text', 'text': 'Investigate gateway model truncation'}],
                     'attribution': 'user', 'timestamp': 1796889001000}},
        {'type': 'message', 'id': 'ea1', 'parentId': 'eu1', 'timestamp': '2026-12-10T07:50:02.000Z',
         'message': {'role': 'assistant', 'provider': 'vercel-ai-gateway',
                     'model': 'deepseek/deepseek-v4.1-flash-1017-ultrafast', 'stopReason': 'toolUse',
                     'content': [
                         {'type': 'text', 'text': 'Narration before steering should stay progress'},
                         {'type': 'toolCall', 'id': 'tc_edge_1', 'name': 'read', 'arguments': {'path': 'config.yml'}},
                     ],
                     'timestamp': 1796889002000}},
        {'type': 'message', 'id': 'etr1', 'parentId': 'ea1', 'timestamp': '2026-12-10T07:50:03.000Z',
         'message': {'role': 'toolResult', 'toolCallId': 'tc_edge_1', 'toolName': 'read',
                     'content': [{'type': 'text', 'text': 'gateway ok'}], 'isError': False,
                     'timestamp': 1796889003000}},
        {'type': 'message', 'id': 'eu_steer', 'parentId': 'etr1', 'timestamp': '2026-12-10T07:50:04.000Z',
         'message': {'role': 'user', 'steering': True,
                     'content': [{'type': 'text', 'text': 'Mid-turn steering nudge'}],
                     'attribution': 'user', 'timestamp': 1796889004000}},
        {'type': 'message', 'id': 'ea2', 'parentId': 'eu_steer', 'timestamp': '2026-12-10T07:50:05.000Z',
         'message': {'role': 'assistant', 'provider': 'vercel-ai-gateway',
                     'model': 'deepseek/deepseek-v4.1-flash-1017-ultrafast', 'stopReason': 'stop',
                     'content': [{'type': 'text', 'text': 'Steered turn final conclusion'}],
                     'timestamp': 1796889005000}},
        {'type': 'message', 'id': 'eu2', 'parentId': 'ea2', 'timestamp': '2026-12-10T07:52:00.000Z',
         'message': {'role': 'user', 'content': [{'type': 'text', 'text': 'Start long run then abort'}],
                     'attribution': 'user', 'timestamp': 1796889120000}},
        {'type': 'message', 'id': 'ea3', 'parentId': 'eu2', 'timestamp': '2026-12-10T07:52:05.000Z',
         'message': {'role': 'assistant', 'provider': 'vercel-ai-gateway',
                     'model': 'deepseek/deepseek-v4.1-flash-1017-ultrafast', 'stopReason': 'aborted',
                     'errorMessage': 'Request was aborted by user',
                     'content': [{'type': 'text', 'text': 'Partial aborted OMP output'}],
                     'timestamp': 1796889125000}},
    ]
    edge_path.write_text(''.join(json.dumps(r) + '\n' for r in edge_rows))
    return {
        'task_sub_sid': task_sub_sid,
        'task_sub_uid': native_uid(task_sub_path),
        'edge_sid': edge_sid,
        'edge_uid': native_uid(edge_path),
        'full_model': full_model,
    }


def verify_readmodel_cases(page, base, fixture, cases, expect):
    listed = page.request.get(base + '/api/sessions').json()['sessions']
    assert all(
        row.get('sid') != 'changes' and not str(row.get('path', '')).endswith('changes.jsonl')
        for row in listed
    ), listed
    assert all(
        item.get('id') != 'changes' and not str(item.get('path', '')).endswith('changes.jsonl')
        for row in listed for item in (row.get('agent_items') or [])
    ), listed
    expect(page.locator('#side')).not_to_contain_text('changes')

    # Top-level forkTrigger="task" subagent attaches under parent rather than standing alone.
    assert all(row['uid'] != cases['task_sub_uid'] for row in listed), listed
    expect(page.locator(f'#side .item[data-uid="{cases["task_sub_uid"]}"]')).to_have_count(0)
    owner = next(row for row in listed if row['uid'] == fixture.uid)
    agents = {item['id']: item for item in (owner.get('agent_items') or [])}
    assert 'ScoutWorker' in agents and cases['task_sub_sid'] in agents, agents
    assert agents[cases['task_sub_sid']]['type'] == 'researcher', agents[cases['task_sub_sid']]

    page.locator(f'#side .item[data-uid="{fixture.uid}"]').click()
    expect(page.locator('.native-sdk-pane')).to_contain_text('earlier OMP answer')
    page.locator('#a-view-switch').click()
    task_btn = page.locator(f'#session-view-menu button[data-agent="{cases["task_sub_sid"]}"]')
    expect(task_btn).to_be_visible()
    task_btn.click()
    expect(page.locator('#msgs')).to_contain_text('Top-level task subagent report ready.')
    page.locator('#a-view-switch').click()
    page.locator('#session-view-menu button[data-agent=""]').click()
    expect(page.locator('.native-sdk-pane')).to_contain_text('earlier OMP answer')

    # Multi-segment model, mid-turn steering, and aborted turn without duplicate error bubble.
    edge_row = next(row for row in listed if row['uid'] == cases['edge_uid'])
    assert edge_row['model'] == cases['full_model'], edge_row
    edge_wire = page.request.get(base + '/api/messages/' + quote(cases['edge_uid'], safe='')).json()
    assert edge_wire['meta']['model'] == cases['full_model'], edge_wire['meta']
    msgs = edge_wire['messages']
    u1 = next(m for m in msgs if m.get('text') == 'Investigate gateway model truncation')
    a1 = next(m for m in msgs if m.get('text') == 'Narration before steering should stay progress')
    u_steer = next(m for m in msgs if m.get('text') == 'Mid-turn steering nudge')
    a2 = next(m for m in msgs if m.get('text') == 'Steered turn final conclusion')
    a3 = next(m for m in msgs if m.get('text') == 'Partial aborted OMP output')
    assert u1['turn_id'] == a1['turn_id'] == u_steer['turn_id'] == a2['turn_id'], (u1, a1, u_steer, a2)
    assert u_steer.get('steering') is True, u_steer
    assert a1.get('phase') == 'progress', a1
    assert a2.get('phase') == 'final', a2
    assert a3.get('phase') == 'progress' and a3.get('interrupted') is True and a3.get('interrupt_reason') == 'aborted', a3
    assert not any('[OMP 错误]' in (m.get('text') or '') for m in msgs), msgs

    page.locator(f'#side .item[data-uid="{cases["edge_uid"]}"]').click()
    pane = page.locator('.native-sdk-pane')
    expect(pane).to_contain_text('Steered turn final conclusion')
    expect(pane).not_to_contain_text('[OMP 错误]')
    expect(page.locator('#detail')).to_contain_text(cases['full_model'])
    toggles = pane.get_by_role('button', name='展开本轮过程')
    assert toggles.count() >= 1
    for idx in range(toggles.count()):
        toggles.first.click()
    expect(pane).to_contain_text('Mid-turn steering nudge')
    expect(pane).to_contain_text('Narration before steering should stay progress')
    expect(pane).to_contain_text('Partial aborted OMP output')
    expect(pane).not_to_contain_text('[OMP 错误]')


def verify_sdk_and_cli(fixture, base, screenshots, readmodel=None, browser=None):
    from playwright.sync_api import expect

    context = browser.new_context(viewport={'width': 1280, 'height': 900}, color_scheme='light')
    try:
        page = context.new_page()
        page.goto(base, wait_until='networkidle')

        # 1. Seeded OMP session & subagent appear in sidebar with OMP icon
        row = page.locator(f'#side .item[data-uid="{fixture.uid}"]')
        expect(row).to_be_visible()
        expect(row.locator('.source-icon[data-source="omp"]')).to_be_visible()

        if readmodel:
            verify_readmodel_cases(page, base, fixture, readmodel, expect)

        # 2. Open SDK view, verify seeded history (thinking + tool + final answer + sleek system-reminder cards)
        open_sdk(page, fixture, expect)
        expect(page.locator('.sdk-history')).to_contain_text('earlier OMP prompt')
        expect(page.locator('.sdk-history')).to_contain_text('earlier OMP answer')
        reminder_card = page.locator('.sdk-history .msg.system-card[data-system-tag="system-reminder"]')
        expect(reminder_card).to_be_visible()
        expect(reminder_card.locator('.system-card-badge')).to_have_text('系统提醒')
        expect(reminder_card.locator('.system-card-preview')).to_contain_text('Eval runtime state is host-retained')
        expect(reminder_card).not_to_contain_text('<system-reminder>')
        expect(reminder_card.locator('.system-card-body')).to_be_hidden()
        notice_card = page.locator('.sdk-history .msg.system-card[data-system-tag="system-notice"]')
        expect(notice_card).to_be_visible()
        expect(notice_card.locator('.system-card-badge')).to_have_text('后台任务通知')
        if screenshots:
            page.screenshot(path=str(screenshots / 'omp-system-card-collapsed-light.png'), full_page=True)
        reminder_card.locator('.system-card-toggle').click()
        expect(reminder_card.locator('.system-card-body')).to_be_visible()
        expect(reminder_card.locator('.system-card-body')).to_contain_text('No retained eval runtime is registered')
        if screenshots:
            page.screenshot(path=str(screenshots / 'omp-system-card-expanded-light.png'), full_page=True)
        reminder_card.locator('.system-card-toggle').click()
        expect(reminder_card.locator('.system-card-body')).to_be_hidden()
        # 3. Model, thinking effort, and Fast mode settings work live via RPC
        check_model_picker(browser, fixture, base, screenshots)
        check_model_refresh(page, fixture, expect, screenshots)
        reveal(page, '#sdk-model-pick').click()
        page.locator('#sdk-model-search').fill('luna openai')
        page.locator('#sdk-model-options').get_by_role('option').click()
        expect(page.locator('#sdk-model')).to_have_value('openai/gpt-6-luna')
        close_more(page)
        expect(page.locator('#sdk-send')).to_be_enabled()
        page.locator('#sdk-effort').select_option('medium')
        expect(page.locator('#sdk-send')).to_be_enabled()
        page.locator('#native-sdk-fast_mode').select_option('true')
        expect(page.locator('#sdk-send')).to_be_enabled()

        # 3b. Direct shell has one entry: the `!` prefix. No footer button/dialog.
        expect(page.locator('[data-sdk-action="shell"]')).to_have_count(0)
        page.locator('#sdk-input').fill('!echo hi')
        page.locator('#sdk-send').click()
        page.wait_for_function(
            """() => [...document.querySelectorAll('.sdk-live .msg[data-role="tool"]')]
              .some(node => (node.textContent || '').includes('omp-shell-ok'))"""
        )
        expect(page.locator('#sdk-input')).to_have_value('')
        assert any(f.get('type') == 'bash' and f.get('command') == 'echo hi' for f in fixture.frames()), \
            'OMP shell did not use native bash'
        assert not any(f.get('type') == 'prompt' and 'echo hi' in f.get('message', '') for f in fixture.frames())

        # 4. Ordinary SDK turn + streaming thinking + text + usage
        send(page, 'hello from omp sdk')
        raw = wait_snapshot(
            page,
            fixture.uid,
            lambda r: not r['running']
            and any(item.get('text') == 'OMP final hello from omp sdk' for item in r['items']),
        )['raw']
        assert raw['model'] == 'openai/gpt-6-luna', raw
        expect(page.locator('.native-sdk-pane')).to_contain_text('OMP final hello from omp sdk')
        # Force a history refresh and assert NO duplicate user bubbles exist across history + live!
        page.evaluate("() => NativeSdkView.refreshHistory(NativeSdkView.generation, true)")
        page.wait_for_timeout(400)
        expect(page.locator('.native-sdk-pane .msg[data-role="user"]').filter(has_text='hello from omp sdk')).to_have_count(1)

        # 5. Tool execution streaming
        send(page, 'tool')
        raw = wait_snapshot(
            page,
            fixture.uid,
            lambda r: not r['running']
            and any(item.get('text') == 'OMP final tool' for item in r['items']),
        )['raw']
        assert any(i.get('role') == 'tool' and i.get('name') == 'bash' and i.get('status') == 'done' for i in raw['items']), raw

        # 6. Interactive approval card (extension_ui_request -> extension_ui_response)
        send(page, 'approval')
        req = wait_snapshot(page, fixture.uid, lambda r: bool(r['requests']))['raw']['requests'][0]
        assert req['type'] == 'approval', req
        card = page.locator(f'[data-sdk-request="{req["key"]}"]')
        expect(card).to_be_visible()
        card.get_by_role('button', name='Approve', exact=True).click()
        raw = wait_snapshot(
            page,
            fixture.uid,
            lambda r: not r['running']
            and any(item.get('text') == 'OMP final approval:Approve' for item in r['items']),
        )['raw']
        assert not raw['requests'], raw

        # 7. Rename & Compact via native RPC
        renamed = post(page, 'rename', {'uid': fixture.uid, 'title': 'Renamed OMP Session', 'request_id': 'omp-rename-1'})
        assert renamed.get('renamed') is True, renamed
        compacted = post(page, 'compact', {'uid': fixture.uid, 'request_id': 'omp-compact-1'})
        assert compacted.get('compacted') is True, compacted
        usage = post(page, 'usage', {'uid': fixture.uid})
        assert usage['usage']['total_tokens'] > 0, usage

        # 8. Error turn reporting
        send(page, 'error')
        raw = wait_snapshot(
            page,
            fixture.uid,
            lambda r: not r['running'] and (r.get('last_turn') or {}).get('status') == 'error',
        )['raw']
        assert raw['error'] == 'Synthetic OMP failure', raw

        # 9. Hold -> Steer -> Completed, and Hold -> Interrupt -> Aborted
        send(page, 'hold')
        wait_snapshot(page, fixture.uid, lambda r: r['running'])
        steered = click_native_steer(page, 'pivot now', screenshots).json()
        assert steered.get('steered') is True, steered
        wait_snapshot(
            page,
            fixture.uid,
            lambda r: not r['running']
            and any(item.get('text') == 'OMP steered pivot now' for item in r['items']),
        )

        send(page, 'hold')
        wait_snapshot(page, fixture.uid, lambda r: r['running'])
        page.locator('#sdk-stop').click()
        raw = wait_snapshot(page, fixture.uid, lambda r: not r['running'])['raw']
        assert (raw.get('last_turn') or {}).get('status') == 'interrupted', raw

        if screenshots:
            page.screenshot(path=str(screenshots / 'omp-sdk-wide-light.png'), full_page=True)

        # 10. Create new OMP SDK session via New Session dialog
        if not page.locator('#new-session').is_visible():
            page.locator('#header-more-btn').click()
        page.locator('#new-session').click()
        page.locator('#new-session-form label:has(input[value="omp"])').click()
        page.locator('#new-cwd').fill(str(fixture.cwd))
        if screenshots:
            page.screenshot(path=str(screenshots / 'omp-new-modal-light.png'), full_page=True)
        with page.expect_response(lambda r: r.url.endswith('/api/native-sdk/create')) as creation:
            page.locator('#new-session-go').click()
        assert creation.value.ok, creation.value.text()
        created = creation.value.json()
        sid_obj = uuid.UUID(created['session_id'])
        assert str(sid_obj) == created['session_id'] and sid_obj.version == 4, created
        post(page, 'turn', {'uid': created['uid'], 'request_id': 'omp-new-turn-1', 'text': 'first new omp msg'})
        wait_snapshot(
            page,
            created['uid'],
            lambda r: not r['running']
            and any(item.get('text') == 'OMP final first new omp msg' for item in r['items']),
        )

        # 11. Mobile dark theme check (390x844)
        page.set_viewport_size({'width': 390, 'height': 844})
        page.emulate_media(color_scheme='dark')
        open_sdk(page, fixture, expect)
        if screenshots:
            page.screenshot(path=str(screenshots / 'omp-sdk-mobile-dark.png'), full_page=True)

        # 12. Verify OMP CLI mode launch (switch OMP start mode to CLI via API & create PTY session)
        page.set_viewport_size({'width': 1280, 'height': 900})
        page.emulate_media(color_scheme='light')
        cli_launch = page.evaluate(
            """async (cwd) => {
              const r = await fetch('api/term/create', {
                method: 'POST',
                headers: {'Content-Type': 'application/json'},
                body: JSON.stringify({
                  source: 'omp',
                  cwd,
                  request_id: 'omp-cli-launch-1',
                  model: 'openai/gpt-6-luna',
                  effort: 'low',
                }),
              });
              return {ok: r.ok, status: r.status, body: await r.json()};
            }""",
            str(fixture.cwd),
        )
        assert cli_launch['ok'], cli_launch
        rec = cli_launch['body']
        assert rec.get('running') is True, rec
        assert rec.get('declared_sid'), rec
        # Wait until fake OMP CLI prints its `π ... ──` + `╰─ ` composer and verify conversation/check detects ready!
        check_ok = page.evaluate(
            """async (host) => {
              const build = document.querySelector('meta[name="sessiondock-build"]')?.content || '';
              const deadline = Date.now() + 8000;
              let last = null;
              while (Date.now() < deadline) {
                const r = await fetch('api/session/conversation/check', {
                  method: 'POST',
                  headers: {'Content-Type': 'application/json'},
                  body: JSON.stringify({uid: 'tmux:' + host, name: host, _build: build}),
                });
                last = await r.json();
                if (last && last.input && last.input.state === 'ready') return last;
                await new Promise(res => setTimeout(res, 150));
              }
              return {timeout: true, last};
            }""",
            rec['name'],
        )
        assert check_ok and not check_ok.get('timeout'), f'OMP CLI composer not ready: {check_ok}'
        frames = fixture.frames('cli_start')
        assert frames, 'OMP CLI did not launch'
        assert '--session-id' in frames[-1]['args'] and '--model' in frames[-1]['args'] and '--thinking' in frames[-1]['args'], frames[-1]
    finally:
        context.close()


def verify_sdkhost_restart(fixture, browser):
    from playwright.sync_api import expect

    with fixture.server(BINARY, preserve_sdkhosts=True) as base:
        context = browser.new_context()
        try:
            page = context.new_page()
            page.goto(base, wait_until='networkidle')
            open_sdk(page, fixture, expect)
            send(page, 'hold')
            wait_snapshot(page, fixture.uid, lambda r: r['running'])
        finally:
            context.close()
    with fixture.server(BINARY) as base:
        context = browser.new_context()
        try:
            page = context.new_page()
            page.goto(base, wait_until='networkidle')
            open_sdk(page, fixture, expect)
            spawns = fixture.frames('spawn')
            assert len(spawns) == 1, f'Expected sdkhost reuse across restart, got {len(spawns)} spawns'
            assert snapshot(page, fixture.uid)['raw']['running']
            page.locator('#sdk-stop').click()
            wait_snapshot(page, fixture.uid, lambda r: not r['running'])
        finally:
            context.close()


def verify_native_cwd_reopen(page, base, fixture, expect, screenshots, node_id=None):
    page.goto(base, wait_until='networkidle')
    open_dialog(page)
    page.locator('input[name="new-source"][value="omp"]').check()
    if node_id:
        page.locator('#new-node').select_option(node_id)
    page.locator('#new-cwd').fill(str(fixture.cwd))
    spawns_before = len(fixture.frames('spawn'))
    prompts_before = len(fixture.frames('prompt'))
    with page.expect_response('**/api/native-sdk/create') as creation:
        page.locator('#new-session-go').click()
    assert creation.value.ok, creation.value.text()
    created = creation.value.json()
    uid = created['uid']
    assert created['session']['cwd'] == str(fixture.cwd), created['session']
    editor = page.locator('#sdk-input')
    page.wait_for_function('uid => NativeSdkView.uid === uid && NativeSdkView.connected', arg=uid)
    first_prompt = 'persist OMP history after changing directories'
    send(page, first_prompt)
    transcript = page.locator('.sdk-history, .sdk-live')
    answer = transcript.get_by_text(f'OMP final {first_prompt}', exact=True).last
    expect(answer).to_be_visible()
    page.wait_for_function('''async ([uid, cwd]) => {
        await loadSessions(true);
        return S.sessions.some(row => row.uid === uid && row.cwd === cwd && row.size > 0)
            && !T.sdkSessions.some(row => row.uid === uid);
    }''', arg=[uid, str(fixture.tmp)])
    editor.fill('keep this unsent draft')

    back = page.locator('#detail .mobile-back')
    if back.is_visible():
        back.click()
    page.locator(f'#side .item[data-uid$="{fixture.uid.split(":")[1]}"]').click()
    expect(page.locator('.sdk-history')).to_contain_text('earlier OMP answer')
    if back.is_visible():
        back.click()
    with page.expect_response('**/api/native-sdk/open') as reopened:
        page.locator(f'#side .item[data-uid="{uid}"]').click()
    assert reopened.value.ok, reopened.value.text()
    assert reopened.value.json()['cwd'] == str(fixture.tmp)
    page.wait_for_function('uid => NativeSdkView.uid === uid && NativeSdkView.connected', arg=uid)
    expect(editor).to_have_value('keep this unsent draft')
    expect(page.locator('#sdk-send')).to_be_enabled()
    expect(answer).to_be_visible()
    spawns = fixture.frames('spawn')[spawns_before:]
    assert len(spawns) == 1 and spawns[0]['cwd'] == str(fixture.tmp), spawns
    if screenshots:
        entry = 'hub' if node_id else 'node'
        page.screenshot(path=screenshots / f'omp-native-cwd-reopen-{entry}.png', full_page=True)
    followup = 'continue on the same OMP process'
    send(page, followup)
    expect(transcript.get_by_text(f'OMP final {followup}', exact=True).last).to_be_visible()
    assert fixture.frames('spawn')[spawns_before:] == spawns
    assert [frame['message'] for frame in fixture.frames('prompt')[prompts_before:]] == [first_prompt, followup]


def stop_new_sdk(page, base, fixture, expect, node_id=None):
    page.goto(base, wait_until='networkidle')
    open_dialog(page)
    page.locator('input[name="new-source"][value="omp"]').check()
    if node_id:
        page.locator('#new-node').select_option(node_id)
    page.locator('#new-cwd').fill(str(fixture.cwd))
    with page.expect_response('**/api/native-sdk/create') as creation:
        page.locator('#new-session-go').click()
    assert creation.value.ok, creation.value.text()
    created = creation.value.json()
    uid = created['uid']
    page.wait_for_function('uid => NativeSdkView.connected && S.liveSdk.has(uid)', arg=uid)
    expect(page.locator('#sdk-send')).to_be_enabled()
    toggle = page.locator('#a-session-toggle')
    if not toggle.is_visible():
        page.locator('#a-more').click()
    expect(toggle).to_have_attribute('data-run-intent', 'stop')
    with page.expect_response('**/api/native-sdk/stop') as stopped:
        toggle.click()
        confirm = page.locator('dialog.app-popup[open]')
        if confirm.is_visible():
            confirm.get_by_role('button', name='确定', exact=True).click()
    assert stopped.value.ok and stopped.value.json()['stopped'], stopped.value.text()
    page.wait_for_function('uid => !S.liveSdk.has(uid) && !ConsoleUI.busy.has(uid)', arg=uid)
    return uid, created['session_id']


def discard_new_sdk(page, base, fixture, uid, sid, expect, screenshots, label, *, header=False):
    row = page.locator(f'#side .item[data-uid="{uid}"]')
    if header:
        page.locator('#a-more').click()
        action = page.locator('#a-session-action')
        expect(action).to_have_attribute('aria-label', '丢弃当前会话')
    else:
        row.click(button='right')
        action = page.locator('#item-menu [data-act="delete"]')
        expect(action).to_have_text('丢弃会话')
    if screenshots:
        page.screenshot(path=screenshots / f'omp-{label}-action.png')
    spawns = fixture.frames('spawn')
    with page.expect_response('**/api/native-sdk/discard') as discard:
        action.click()
    result = discard.value.json()
    assert discard.value.ok and result['discarded'] and result['native_history_preserved'], result
    expect(row).to_have_count(0)
    expect(page.locator('#detail .empty')).to_have_text('已丢弃会话')
    if screenshots:
        page.screenshot(path=screenshots / f'omp-{label}-success.png')
    page.reload(wait_until='networkidle')
    assert all(row['uid'] != uid for row in page.request.get(base + '/api/term/list').json()['sdk_sessions'])
    expect(row).to_have_count(0)
    assert fixture.frames('spawn') == spawns, 'Discard reopened OMP'
    assert not list(fixture.path.parent.glob(f'*_{sid}.jsonl'))


def verify_stopped_discard(fixture, screenshots, browser):
    from playwright.sync_api import expect

    port = free_port()
    with fixture.server(BINARY, node_env(fixture.root, port, '127.0.0.0/8')) as base:
        hub_root = fixture.root / 'hub'
        hub_root.mkdir()
        hub = Hub(BINARY.resolve().with_name('sessiondock-hub'), hub_root,
                  [SimpleNamespace(name='OMP Node', token=TOKEN, port=port)])
        hub.start()
        try:
            hub_base = f'http://127.0.0.1:{hub.port}'
            node_id = (fixture.root / 'ids/node-id').read_text().strip()
            context = browser.new_context(viewport={'width': 1793, 'height': 948}, color_scheme='dark')
            try:
                page = context.new_page()
                uid, sid = stop_new_sdk(page, hub_base, fixture, expect, node_id)
                discard_new_sdk(page, hub_base, fixture, uid, sid, expect, screenshots, 'hub-stopped-sidebar')
            finally:
                context.close()
        finally:
            hub.stop()
        context = browser.new_context()
        try:
            page = context.new_page()
            uid, sid = stop_new_sdk(page, base, fixture, expect)
        finally:
            context.close()
    with fixture.server(BINARY) as base:
        context = browser.new_context(viewport={'width': 390, 'height': 844}, color_scheme='light')
        try:
            page = context.new_page()
            page.goto(base, wait_until='networkidle')
            page.locator(f'#side .item[data-uid="{uid}"]').click()
            discard_new_sdk(page, base, fixture, uid, sid, expect, screenshots, 'restarted-header', header=True)
        finally:
            context.close()


def verify_native_cwd_reopen_entries(fixture, screenshots, browser):
    from playwright.sync_api import expect

    port = free_port()
    with fixture.server(BINARY, node_env(fixture.root, port, '127.0.0.0/8')) as base:
        hub_root = fixture.root / 'hub'
        hub_root.mkdir()
        hub = Hub(BINARY.resolve().with_name('sessiondock-hub'), hub_root,
                  [SimpleNamespace(name='OMP Node', token=TOKEN, port=port)])
        hub.start()
        try:
            node_id = (fixture.root / 'ids/node-id').read_text().strip()
            for url, node, width, theme in [
                (base, None, 1280, 'light'),
                (f'http://127.0.0.1:{hub.port}', node_id, 390, 'dark'),
            ]:
                page = browser.new_page(viewport={'width': width, 'height': 900}, color_scheme=theme)
                try:
                    verify_native_cwd_reopen(page, url, fixture, expect, screenshots, node)
                finally:
                    page.context.close()
        finally:
            hub.stop()


def main():
    from playwright.sync_api import sync_playwright
    parser = argparse.ArgumentParser()
    parser.add_argument('--screenshots', type=Path)
    args = parser.parse_args()
    if args.screenshots:
        args.screenshots.mkdir(parents=True, exist_ok=True)
    with sync_playwright() as p:
        browser = p.chromium.launch(headless=True, ignore_default_args=['--hide-scrollbars'])
        try:
            with tempfile.TemporaryDirectory(prefix='sessiondock-omp-cwd-') as tmp:
                verify_native_cwd_reopen_entries(OmpFixture(Path(tmp), redirect_create_cwd=True), args.screenshots, browser)
            with tempfile.TemporaryDirectory(prefix='sessiondock-omp-discard-') as tmp:
                verify_stopped_discard(OmpFixture(Path(tmp)), args.screenshots, browser)
            with tempfile.TemporaryDirectory(prefix='sessiondock-omp-test-') as tmp:
                fixture = OmpFixture(Path(tmp))
                readmodel = seed_readmodel_cases(fixture)
                with fixture.server(BINARY) as base:
                    verify_sdk_and_cli(fixture, base, args.screenshots, readmodel=readmodel, browser=browser)
            with tempfile.TemporaryDirectory(prefix='sessiondock-omp-restart-') as tmp:
                fixture = OmpFixture(Path(tmp))
                verify_sdkhost_restart(fixture, browser)
        finally:
            browser.close()
    print('omp_browser: PASS')


if __name__ == '__main__':
    main()
