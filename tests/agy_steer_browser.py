#!/usr/bin/env python3
"""Agy running-turn steering, queue_steer promotion, and restart recovery via Node/Hub Chromium UI."""
from __future__ import annotations

import argparse
from contextlib import ExitStack
from datetime import datetime, timezone
from itertools import product
import json
import os
import re
from pathlib import Path
import sys
import tempfile
import time
from types import SimpleNamespace
from unittest.mock import patch
from urllib.parse import quote

sys.dont_write_bytecode = True
from playwright.sync_api import expect, sync_playwright
from agy_effort_browser import choose
from agy_history_browser import execute, record, system_record, write_transcript
from agy_sdk_browser import check_startup_interrupt, resize_sdk, send
from agy_sdk_fixtures import AgyFixture, MODEL, SID, TITLE
from claude_sdk_browser import open_sdk, wait_snapshot
from history_fixtures import BINARY, REPO, Corpus, claude_row, isolated_server
from hub_fixtures import Hub
from node_auth_fixtures import TOKEN, free_port, node_env
from sdk_selection_fixtures import snapshots
from sdk_send_gesture_fixtures import exercise_idle_send_gestures, exercise_send_gestures
from sdkhost_fixtures import stop_private_sdkhosts
from send_browser import initialize

FIFO_SWITCH_MODEL = 'synthetic-relay-high'


def capture(page, shots: Path | None, name: str):
    if not shots:
        return
    page.screenshot(path=str(shots / f'{name}-full.png'), full_page=True)
    pane = page.locator('.native-sdk-pane')
    if pane.is_visible():
        pane.screenshot(path=str(shots / f'{name}-pane.png'))


def check_pending_cancel(page, base, fixture, uid, shots, label, restart_server):
    notice = page.locator('#sdk-composer .sdk-status')
    stop = page.locator('#sdk-stop')
    details = page.locator('#sdk-status-menu')
    mode = fixture.root / 'interrupt-mode'
    pid = fixture.inputs('hold:uncertain')[0]['pid']
    earlier_events = len(fixture.events())
    mode.write_text('pending')

    expect(notice.get_by_role('status')).to_have_text('生成回复')
    capture(page, shots, f'{label}-before-cancel')
    with page.expect_response('**/api/native-sdk/interrupt') as stopped:
        stop.click()
    assert stopped.value.ok, stopped.value.text()
    for width, theme in ((1280, 'light'), (390, 'dark')):
        page.emulate_media(color_scheme=theme)
        resize_sdk(page, uid, width)
        expect(notice).to_have_text('停止已受理')
        expect(stop).to_be_disabled()
        notice.click()
        expect(details).to_be_visible()
        expect(details).to_contain_text('子代理和后台任务会继续运行')
        capture(page, shots, f'{label}-cancel-pending-{width}-{theme}')
        page.keyboard.press('Escape')

    resize_sdk(page, uid, 1280)
    if restart_server:
        base = restart_server()
        page.goto(base, wait_until='domcontentloaded')
    else:
        page.reload(wait_until='domcontentloaded')
    open_sdk(page, fixture, expect, uid=uid)
    expect(notice).to_have_text('停止已受理')
    expect(stop).to_be_disabled()

    # Clicking rewind before the final receipt explains the conflict right away.
    message = page.locator('.sdk-msgs .msg[data-role="user"]').filter(has_text='hold:uncertain')
    revert = message.locator('.sdk-bubble-menu').get_by_role('button', name='回退到此处之前', exact=True)
    alert = page.get_by_role('dialog', name='暂时无法回退')
    draft = page.locator('#sdk-input')
    expect(revert).to_have_attribute('aria-description', re.compile('前台空闲'))
    for width, theme in ((1280, 'light'), (390, 'dark')):
        page.emulate_media(color_scheme=theme)
        resize_sdk(page, uid, width)
        if width == 1280:
            revert.click()
        else:
            revert.press('Enter')
        expect(alert).to_contain_text('前台空闲')
        capture(page, shots, f'{label}-revert-blocked-{width}-{theme}')
        alert.get_by_role('button', name='知道了').click()
        expect(alert).to_be_hidden()
        expect(draft).to_have_value('unknown steer')

    draft.fill('/revert')
    page.locator('#sdk-send').click()
    expect(alert).to_be_visible()
    alert.get_by_role('button', name='知道了').click()
    expect(draft).to_have_value('/revert')
    message_id = message.evaluate('node => NativeSdkControls.messageIdentity(NativeSdkView, node._messageData)')
    reverted = page.request.post(base + '/api/native-sdk/revert', data={'uid': uid, 'message_id': message_id,
                                 'request_id': 'guarded-revert-check'})
    assert reverted.status == 409, reverted.text()
    error = reverted.json()
    assert error['code'] == 'agy_sdk_history_busy' and '结束回执' in error['error'], error
    expect(message).to_have_count(1)
    assert not any(event['kind']=='revert' for event in fixture.events())

    fixture.release('uncertain')
    raw = wait_snapshot(page, uid, lambda raw: not raw['running'])['raw']
    assert raw['last_turn']['status'] == 'interrupted' and not raw['cancel_requested'], raw['last_turn']
    expect(stop).to_be_hidden()
    expect(notice).to_have_text('就绪')
    expect(notice).to_have_attribute('data-state', 'ready')
    expect(page.locator('#sdk-composer .sdk-background-status')).to_have_text('已停止')
    expect(revert).not_to_have_attribute('aria-description', re.compile('等待回合结束回执'))
    mode.unlink()
    assert len(fixture.inputs('hold:uncertain')) == 1
    cancels = [event for event in fixture.events()[earlier_events:]
               if event['kind'] == 'cancel' and event['pid'] == pid]
    assert len(cancels) == 1
    assert not any(event['kind'] == 'signal' for event in fixture.events())
    return base


def check_foreground_fifo(page, base, fixture, uid, shots, label, restart_server):
    root = fixture.root
    status = root / 'foreground-status'
    status.write_text('RUNNING')
    (root / 'native-echo-store').touch()
    child = 'a6000000-0000-4000-8000-000000000060'
    worker = 'b6700000-0000-4000-8000-000000000067'
    fixture.seed(child)
    fixture.seed(worker)
    execute(fixture.native / 'conversation_summaries.db',
            'UPDATE conversation_summaries SET parent_conversation_id=?, title=? WHERE conversation_id=?',
            (SID, 'Training monitor', child))
    execute(fixture.native / 'conversation_summaries.db',
            'UPDATE conversation_summaries SET parent_conversation_id=?, title=? WHERE conversation_id=?',
            (SID, 'Training monitor', worker))
    write_transcript(fixture.native, worker, [{**record(1, 'GENERIC',
        f'Tool is running as a background task with task id: {worker}/task-1\nTask Description: python train.py'),
        'status': 'RUNNING'}])

    def timer(index, delay, prompt, created_at=None):
        value = record(index, 'GENERIC',
                       'Created At: 2026-10-04T00:00:00Z\n'
                       f'Tool is running as a background task with task id: {child}/task-{index}\n'
                       f'Task Description: Timer: {delay}, Prompt: {prompt}\n'
                       'Task logs are available at: file:///private/timer.log')
        value['status'] = 'RUNNING'
        if created_at:
            value['created_at'] = created_at
        return value

    training = '核对训练进度，检查每个种子的最后一个分段，完成后导出预测并报告异常。'
    replay = '确认所有历史回放已运行完毕。'
    now = datetime.now(timezone.utc).isoformat()
    older = '旧巡检 8：核对上一次训练与导出日志。'
    elapsed = [timer(index, '2m30s', f'旧巡检 {index}：核对上一次训练与导出日志。')
               for index in range(8, 20)]
    tasks = [timer(2, '5m', 'already completed'), timer(3, '35m', training, now), timer(4, '1h 30m', replay, now),
             system_record(5, 'Timer fired', sender=f'{child}/task-2')]
    write_transcript(fixture.native, child, [*tasks, *elapsed])
    notice = page.locator('#sdk-composer .sdk-status')
    background = page.locator('#sdk-composer .sdk-background-status')
    send(page, '__UNRECOVERED_STREAM__')
    expect(notice).to_have_text('错误')
    # Like a long-lived Agy process, the host may persist this stdin input
    # without including its echo in the output later replayed by the node.
    omit_echo = root / 'omit-foreground-echo'
    if restart_server:
        omit_echo.touch()
    foreground = send(page, 'hold:foreground')['request_id']
    started = wait_snapshot(page, uid, lambda raw: any(
        item.get('native_echo') and item.get('content') == 'hold:foreground'
        for item in raw['items']))['raw']
    first_step = next(item['native_id'] for item in started['items'] if item.get('request_id') == foreground)
    omit_echo.unlink(missing_ok=True)
    pid = fixture.inputs('hold:foreground')[0]['pid']
    details = page.locator('#sdk-background-status-menu')
    expect(notice.get_by_role('status')).to_have_text('处理中')
    expect(background).to_have_text('后台运行')
    status.write_text('IDLE')
    expect(notice).to_have_text('就绪', timeout=20000)
    expect(notice).to_have_attribute('data-state', 'ready')
    expect(background).to_have_text('后台等待')
    expect(page.locator('#sdk-send')).to_have_text('发送')
    expect(page.locator(f'#side .item[data-uid="{uid}"] > .ico > .item-status')).to_have_attribute(
        'title', re.compile('前台就绪，等待回执'))
    raw = wait_snapshot(page, uid, lambda raw: raw['foreground_idle'])['raw']
    assert all(item['content'].strip() for item in raw['items'] if item['role'] == 'assistant')
    expect(page.locator('.sdk-msgs')).to_contain_text('Agy running foreground')
    footer = page.locator('#sdk-composer .sdk-status-row')
    def return_to_parent():
        page.locator('#a-view-switch').click()
        page.locator('#session-view-menu [data-agent=""]').click()
        page.locator('#a-sdk').click()
        expect(notice).to_have_text('就绪', timeout=20000)
        expect(background).to_have_text('后台等待')

    for width, theme in ((1280, 'light'), (390, 'dark')):
        page.emulate_media(color_scheme=theme)
        resize_sdk(page, uid, width)
        expect(footer.locator('.background-commands')).to_have_count(0)
        capture(page, shots, f'{label}-foreground-waiting-{width}-{theme}')
        background.press('Enter')
        expect(details).to_contain_text('Agy 前台已空闲')
        expect(details).not_to_contain_text(training)
        expect(details).not_to_contain_text(replay)
        expect(details).not_to_contain_text('python train.py')
        expect(details.get_by_role('button', name='Training monitor · b6700000')).to_be_visible()
        link = details.get_by_role('button', name='Training monitor · a6000000')
        expect(link).to_be_visible()
        capture(page, shots, f'{label}-task-agents-{width}-{theme}')
        link.click()
        page.wait_for_function('id => S.agent === id', arg=child)
        page.locator('#a-sdk').click()
        footer.get_by_role('button', name='后台任务 14', exact=True).click()
        tasks_menu = footer.get_by_role('dialog', name='后台任务')
        expect(tasks_menu.locator('.task-timers li')).to_have_count(2)
        expect(tasks_menu.locator('.task-timers')).to_contain_text(training)
        expect(tasks_menu.locator('.task-timers')).to_contain_text('35 分')
        expect(tasks_menu.locator('.task-timers')).to_contain_text('1 小时 30 分')
        expect(tasks_menu.locator('.task-timers')).to_contain_text(replay)
        expect(tasks_menu.locator('.task-overdue summary')).to_have_text('已到期，待回执 · 12')
        expect(tasks_menu.get_by_text(older, exact=True)).to_be_hidden()
        expect(tasks_menu).not_to_contain_text('already completed')
        expect(tasks_menu).not_to_contain_text('file:///')
        expect(tasks_menu.get_by_role('link')).to_have_count(0)
        bounds = tasks_menu.bounding_box()
        assert bounds['x'] >= 7 and bounds['x'] + bounds['width'] <= width - 7, bounds
        capture(page, shots, f'{label}-waiting-tasks-{width}-{theme}')
        page.keyboard.press('Escape')
        expect(tasks_menu).to_be_hidden()
        if width == 1280:
            return_to_parent()
    expiring = '即将到期的巡检任务。'
    many = [timer(20, '15s', expiring, datetime.now(timezone.utc).isoformat()),
            *(timer(step, '2h10m', f'第 {step} 项巡检：核对训练节点与导出任务进度。', now)
              for step in range(21, 30))]
    task_button = footer.locator('.background-commands')
    task_button.click()
    details = footer.get_by_role('dialog', name='后台任务')
    upcoming = details.locator('.task-timers')
    write_transcript(fixture.native, child, [*tasks, *elapsed, *many])
    expect(upcoming.get_by_text(expiring, exact=True)).to_be_visible(timeout=12000)
    assert details.bounding_box()['height'] <= 421
    assert details.locator('.sdk-timer-body').evaluate('body => body.scrollHeight > body.clientHeight')
    upcoming.get_by_text('第 29 项巡检：核对训练节点与导出任务进度。', exact=True).scroll_into_view_if_needed()
    expect(details.get_by_role('heading', name='后台任务')).to_be_in_viewport()
    capture(page, shots, f'{label}-timers-scroll-390-dark')
    expect(upcoming.get_by_text(expiring, exact=True)).to_have_count(0, timeout=18000)
    expect(details.locator('.task-overdue summary')).to_have_text('已到期，待回执 · 13')
    page.keyboard.press('Escape')
    return_to_parent()
    page.emulate_media(color_scheme='light')
    resize_sdk(page, uid, 1280)
    background.click()
    details = page.locator('#sdk-background-status-menu')
    write_transcript(fixture.native, worker, [system_record(2, 'Command exited', sender=f'{worker}/task-1')])
    expect(details.get_by_role('button', name='Training monitor', exact=True)).to_be_visible(timeout=20000)
    write_transcript(fixture.native, child, [*tasks, *elapsed, *many,
        *(system_record(n, 'Timer fired', sender=f'{child}/task-{step}')
          for n, step in enumerate([3, 4, *range(8, 30)], start=30))])
    expect(notice).to_have_text('就绪')
    expect(background).to_have_text('等待回执', timeout=20000)
    expect(details).to_be_visible()
    expect(details.get_by_role('button', name='Training monitor')).to_have_count(0)
    page.keyboard.press('Escape')
    status.write_text('RUNNING')
    expect(notice.get_by_role('status')).to_have_text('处理中', timeout=10000)
    expect(background).to_be_hidden()
    echo = root / 'steer-echo-delay'
    echo.touch()
    consume = root / 'steer-consume-delay'
    consume.touch()
    first = 'foreground FIFO first ' + label
    second = 'foreground FIFO second ' + label
    send(page, first)
    send(page, second)
    queued = page.locator('.sdk-queued').filter(has_text=second)
    expect(queued).to_be_visible()
    capture(page, shots, f'{label}-foreground-running-queue')
    assert not fixture.steers(first) and not fixture.steers(second)

    status.write_text('IDLE')
    wait_snapshot(page, uid, lambda raw: any(
        item.get('content') == first and item.get('fifo_control') and not item.get('native_echo')
        for item in raw['items']))
    assert not fixture.steers(second), 'a later FIFO input overtook the native echo'
    assert not (root / 'release/foreground').exists()
    if restart_server:
        base = restart_server()
        page.goto(base, wait_until='domcontentloaded')
        open_sdk(page, fixture, expect, uid=uid)
        expect(queued).to_be_visible()
        assert len(fixture.steers(first)) == 1
    consume.unlink()
    wait_snapshot(page, uid, lambda raw: any(
        item.get('content') == second and item.get('native_echo') and item.get('steered') is False
        for item in raw['items']))
    for text in (first, second):
        deliveries = fixture.steers(text)
        assert len(deliveries) == 1 and deliveries[0]['pid'] == pid
        assert not fixture.inputs(text)
    assert not (root / 'release/foreground').exists()
    expect(queued).to_have_count(0)
    capture(page, shots, f'{label}-foreground-fifo-delivered')

    def finish_foreground():
        fixture.release('foreground')
        deadline = time.monotonic() + 5
        while not (root / 'foreground-result-written').exists():
            assert time.monotonic() < deadline, 'fake Agy did not emit the final receipt'
            time.sleep(0.02)
        echo.unlink()

    if restart_server:
        # Rebuild both FIFO echoes from a burst of unkeyed native output
        # followed by the stale ERROR receipt after the service stopped.
        base = restart_server(finish_foreground)
        page.goto(base, wait_until='domcontentloaded')
        open_sdk(page, fixture, expect, uid=uid)
    else:
        finish_foreground()
    snapshot = wait_snapshot(page, uid, lambda raw: (raw.get('last_turn') or {}).get('id') == foreground)
    raw = snapshot['raw']
    assert raw['last_turn']['status'] == 'completed' and raw['error'] is None, (raw['last_turn'], raw['error'])
    assert 'prior turn; current native response completed' in raw['diagnostics']
    users = {item['request_id']: item for item in raw['items'] if item['role'] == 'user'}
    assert users[foreground]['native_id'] == first_step
    for text in (first, second):
        request = fixture.steers(text)[0]['request_id']
        assert users[request]['native']['client_message_id'] == request
    expect(notice).to_have_text('就绪', timeout=20000)
    messages = page.locator('.sdk-msgs')
    prompts = messages.locator('.msg[data-role=user]')
    page.evaluate('NativeSdkView.refreshHistory(NativeSdkView.generation, true)')
    stored = page.locator('.sdk-history .msg[data-role=user]').filter(has_text=second)
    expect(stored).to_have_count(1)
    for text in (first, second):
        expect(prompts.filter(has_text=text)).to_have_count(1)
    expect(prompts.filter(has_text=re.compile(r'hold:foreground'))).to_have_count(1)
    expect(messages).to_contain_text('Agy steered: '+second)
    earlier = prompts.filter(has_text=first)
    assert earlier.evaluate('(node, next) => !!(node.compareDocumentPosition(next) & Node.DOCUMENT_POSITION_FOLLOWING)',
                            stored.element_handle())
    assert all(len(fixture.steers(text)) == 1 for text in (first, second))
    capture(page, shots, f'{label}-foreground-fifo-completed')
    if shots:
        page.emulate_media(color_scheme='dark')
        resize_sdk(page, uid, 390)
        messages.evaluate('box => box.scrollTop = box.scrollHeight')
        capture(page, shots, f'{label}-foreground-fifo-completed-narrow')
        page.emulate_media(color_scheme='light')
        resize_sdk(page, uid, 1280)
    status.unlink()
    (root / 'native-echo-store').unlink()
    return base


def check_cancelled_fifo(page, base, fixture, uid, shots, label, restart_server):
    if label == 'hub':
        page.emulate_media(color_scheme='dark')
        resize_sdk(page, uid, 390)
    root = fixture.root
    status = root / 'foreground-status'
    mode = root / 'interrupt-mode'
    consume = root / 'steer-consume-delay'
    (root / 'native-echo-store').touch()
    status.write_text('RUNNING')
    mode.write_text('hold-result')
    notice = page.locator('#sdk-composer .sdk-status')
    stop = page.locator('#sdk-stop')
    anchor = send(page, 'hold:cancel-fifo')['request_id']
    wait_snapshot(page, uid, lambda raw: any(
        item.get('request_id') == anchor and item.get('native_echo') for item in raw['items']))
    pid = fixture.inputs('hold:cancel-fifo')[0]['pid']
    current = 'cancel this FIFO input ' + label
    follow_up = 'send before the headless result ' + label
    pending_steer = 'accepted steer waiting when cancelled ' + label
    redirected = 'send with Ctrl+Enter after stops ' + label
    cancels_before = sum(event['kind'] == 'cancel' for event in fixture.events())
    consume.touch()
    status.write_text('IDLE')
    send(page, current)
    wait_snapshot(page, uid, lambda raw: any(
        item.get('content') == current and item.get('fifo_control') and not item.get('native_echo')
        for item in raw['items']))
    status.write_text('RUNNING')
    with page.expect_response('**/api/native-sdk/interrupt') as stopped:
        stop.click()
    assert stopped.value.json()['pending'], stopped.value.text()
    expect(notice).to_have_text('等待接收输入')
    assert sum(event['kind'] == 'cancel' for event in fixture.events()) == cancels_before
    capture(page, shots, f'{label}-fifo-cancel-awaiting-input')
    consume.unlink()
    expect(notice).to_have_text('停止已受理', timeout=15000)
    expect(stop).to_be_disabled()
    capture(page, shots, f'{label}-fifo-cancel-accepted')

    if restart_server:
        base = restart_server()
        page.goto(base, wait_until='domcontentloaded')
    else:
        page.reload(wait_until='domcontentloaded')
    open_sdk(page, fixture, expect, uid=uid)
    expect(notice).to_have_text('停止已受理')
    assert sum(event['kind'] == 'cancel' for event in fixture.events()) == cancels_before + 1

    # A cascade can already be idle while its executor is still cancelling.
    status.write_text('IDLE,RUNNING,IDLE')
    send(page, follow_up)
    expect(page.locator('.sdk-queued').filter(has_text=follow_up)).to_be_visible()
    expect(page.locator('#sdk-send')).to_have_text('排队')
    expect(notice).to_have_text('停止已受理')
    assert not fixture.steers(follow_up)
    consume.touch()
    status.write_text('IDLE')
    wait_snapshot(page, uid, lambda raw: any(
        item.get('content') == follow_up and item.get('fifo_control') for item in raw['items']))
    status.write_text('RUNNING')
    assert not (root / 'release/cancel-fifo').exists()
    expect(stop).to_be_enabled()
    consume.unlink()
    expect(page.locator('.sdk-msgs')).to_contain_text('Agy steered: ' + follow_up)
    capture(page, shots, f'{label}-fifo-continued-before-result')

    if restart_server:
        base = restart_server()
        page.goto(base, wait_until='domcontentloaded')
        open_sdk(page, fixture, expect, uid=uid)
    wait_snapshot(page, uid, lambda raw: any(
        item.get('content') == follow_up and item.get('native_echo') for item in raw['items']))
    expect(stop).to_be_enabled()
    consume.touch()
    box = page.locator('#sdk-input')
    box.fill(pending_steer)
    with page.expect_response('**/api/native-sdk/steer') as steered:
        box.press('Control+Enter')
    assert steered.value.ok, steered.value.text()
    wait_snapshot(page, uid, lambda raw: any(
        item.get('content') == pending_steer and not item.get('native_echo') for item in raw['items']))
    held = []
    page.route('**/api/native-sdk/interrupt', lambda route: held.append(route), times=1)
    with page.expect_response('**/api/native-sdk/interrupt') as stopped:
        stop.click()
        expect(notice).to_have_text('正在请求停止')
        expect(stop).to_be_disabled()
        assert sum(event['kind'] == 'cancel' for event in fixture.events()) == cancels_before + 1
        capture(page, shots, f'{label}-fifo-cancel-requesting')
        held.pop().continue_()
    assert stopped.value.json()['interrupted'], stopped.value.text()
    expect(notice).to_have_text('停止已受理')
    assert sum(event['kind'] == 'cancel' for event in fixture.events()) == cancels_before + 2

    status.write_text('IDLE')
    background = page.locator('#sdk-composer .sdk-background-status')
    expect(notice).to_have_text('就绪', timeout=15000)
    expect(notice).to_have_attribute('data-state', 'ready')
    expect(background).to_have_text('等待回执')
    expect(stop).to_be_hidden()
    assert not fixture.inputs(pending_steer)
    assert len(fixture.steers(pending_steer)) == 1
    background.click()
    details = page.locator('#sdk-background-status-menu')
    expect(details).to_contain_text('Agy 已停止当前前台任务')
    expect(details).to_contain_text('后台任务可以继续运行')
    page.keyboard.press('Escape')
    capture(page, shots, f'{label}-fifo-cancel-foreground-idle')
    if restart_server:
        base = restart_server()
        page.goto(base, wait_until='domcontentloaded')
    else:
        page.reload(wait_until='domcontentloaded')
    open_sdk(page, fixture, expect, uid=uid)
    expect(notice).to_have_text('就绪')
    expect(background).to_have_text('等待回执')
    expect(page.locator('#sdk-send')).to_have_text('发送')
    expect(stop).to_be_hidden()
    wait_snapshot(page, uid, lambda raw: raw['foreground_idle'] and any(
        item.get('content') == pending_steer and not item.get('native_echo')
        and item.get('status') != 'unknown' for item in raw['items']))
    stopped_input = page.locator('.sdk-msgs .msg[data-role="user"]').filter(has_text=follow_up)
    expect(stopped_input).to_have_count(1)
    expect(stopped_input.get_by_role('button', name='回退到此处之前', exact=True)).not_to_have_attribute(
        'aria-description', re.compile('.+'))
    expect(stopped_input.get_by_role('button', name='从此处之前分支', exact=True)).to_have_attribute(
        'aria-description', re.compile('等待回合结束回执'))
    expect(stopped_input).to_have_count(1)
    duplicate = page.request.post(base + '/api/native-sdk/interrupt', data={'uid': uid})
    assert duplicate.status == 409 and duplicate.json()['code'] == 'agy_sdk_idle', duplicate.text()
    assert sum(event['kind'] == 'cancel' for event in fixture.events()) == cancels_before + 2
    consume.touch()
    box = page.locator('#sdk-input')
    box.fill(redirected)
    with page.expect_response('**/api/native-sdk/turn') as sent:
        box.press('Control+Enter')
    assert sent.value.ok, sent.value.text()
    wait_snapshot(page, uid, lambda raw: any(
        item.get('content') == redirected and item.get('fifo_control') for item in raw['items']))
    assert len(fixture.steers(redirected)) == 1
    status.write_text('RUNNING')
    consume.unlink()
    expect(page.locator('.sdk-msgs')).to_contain_text('Agy steered: ' + redirected)
    expect(page.locator('.sdk-msgs')).to_contain_text('Agy steered: ' + pending_steer)
    snapshot = wait_snapshot(page, uid, lambda raw: all(any(
        item.get('content') == text and item.get('native_echo') for item in raw['items'])
        for text in (pending_steer, redirected)))
    users = [item['content'] for item in snapshot['raw']['items'] if item.get('role') == 'user']
    assert users.index(pending_steer) < users.index(redirected), users
    assert not (root / 'release/cancel-fifo').exists()

    for text in (current, follow_up, pending_steer, redirected):
        deliveries = fixture.steers(text)
        assert len(deliveries) == 1 and deliveries[0]['pid'] == pid
        assert not fixture.inputs(text)
    assert len(fixture.inputs('hold:cancel-fifo')) == 1
    assert not any(event['kind'] == 'signal' for event in fixture.events())
    capture(page, shots, f'{label}-pending-steer-resumed')
    status.write_text('IDLE')
    fixture.release('cancel-fifo')
    snapshot = wait_snapshot(page, uid, lambda raw: not raw['running']
                             and (raw.get('last_turn') or {}).get('id') == anchor)
    assert snapshot['raw']['last_turn']['status'] == 'completed'
    assert 'prior turn; current native response completed' in snapshot['raw']['diagnostics']
    status.unlink()
    mode.unlink()
    (root / 'native-echo-store').unlink()
    if label == 'hub':
        page.emulate_media(color_scheme='light')
        resize_sdk(page, uid, 1280)
    return base


def check_model_switch(page, base, fixture, uid, shots, label):
    expect(page.locator('#sdk-model option[value="gemini-4-neon"]')).to_have_count(1)
    choose(page, 'model', 'gemini-4-neon')
    choose(page, 'effort', 'xhigh')
    send(page, 'hold:neon-capacity')
    expect(page.locator('.sdk-live')).to_contain_text('Agy running neon-capacity')
    old = fixture.inputs('hold:neon-capacity')[0]
    assert old['model'] == 'gemini-4-neon-xhigh'
    choose(page, 'model', 'gemini-4-carbon')
    expect(page.locator('#sdk-model')).to_have_value('gemini-4-carbon')

    box = page.locator('#sdk-input')
    button = page.locator('#sdk-send')
    note = page.locator('[data-agy-next-launch]')
    model_status = note.get_by_role('status')
    settings_text = '当前回合使用 Gemini 4 Neon (XHigh)。下一回合将使用 Gemini 4 Carbon (High)。'
    expect(box).to_have_value('')
    expect(model_status).to_have_text(settings_text)
    expect(page.locator('.sdk-queue')).to_be_hidden()
    assert fixture.inputs() == [old]
    for width, theme in product((1280, 390), ('light', 'dark')):
        resize_sdk(page, uid, width)
        page.emulate_media(color_scheme=theme)
        expect(model_status).to_be_in_viewport()
        capture(page, shots, f'{label}-model-pending-empty-{width}-{theme}')
    page.emulate_media(color_scheme='light')
    resize_sdk(page, uid, 1280)
    page.reload(wait_until='domcontentloaded')
    open_sdk(page, fixture, expect, uid=uid)
    expect(model_status).to_have_text(settings_text)
    expect(page.locator('.sdk-queue')).to_be_hidden()

    following = 'Continue with Carbon ' + label
    box.fill(following)
    with page.expect_response(lambda response: response.url.endswith(('/api/native-sdk/turn', '/api/native-sdk/steer'))) as sent:
        box.press('Control+Enter')
    assert sent.value.url.endswith('/api/native-sdk/turn'), sent.value.url
    receipt = sent.value.json()['raw']
    assert receipt['state'] == 'queued', receipt
    expect(box).to_have_value('')
    queued = page.locator('.sdk-queued').filter(has_text=following)
    expect(queued).to_be_visible()
    expect(queued.locator('.queued-send-state')).to_have_text('排队中')
    expect(queued.get_by_role('button', name='立即引导', exact=True)).to_have_count(0)
    expect(model_status).to_have_text(settings_text)
    expect(note.get_by_role('button', name='沿用当前设置', include_hidden=True)).to_be_hidden()
    capture(page, shots, f'{label}-model-switch-wide-light')

    # An old page or other API client can still request native steering.
    converted = page.request.post(base + '/api/native-sdk/queue_steer', data={
        'uid': uid, 'id': receipt['queue_id'], 'request_id': 'stale-queue-promotion'})
    assert converted.ok and converted.json()['raw']['state'] == 'queued', converted.text()
    fallback = 'Continue from stale page ' + label
    direct = page.request.post(base + '/api/native-sdk/steer', data={
        'uid': uid, 'request_id': 'stale-steer', 'text': fallback})
    assert direct.ok and direct.json()['raw']['state'] == 'queued', direct.text()
    expect(page.locator('.sdk-queued').filter(has_text=fallback)).to_be_visible()
    assert not fixture.steers() and fixture.inputs() == [old]

    page.emulate_media(color_scheme='dark')
    resize_sdk(page, uid, 390)
    page.reload(wait_until='domcontentloaded')
    open_sdk(page, fixture, expect, uid=uid)
    expect(model_status).to_have_text(settings_text)
    expect(button).to_have_text('排队')
    expect(queued).to_be_visible()
    capture(page, shots, f'{label}-model-switch-narrow-dark')

    fixture.release('neon-capacity')
    messages = page.locator('.sdk-msgs')
    expect(messages).to_contain_text('Synthetic Agy reply: ' + fallback)
    raw = wait_snapshot(page, uid, lambda raw: not raw['running'] and not raw.get('input_queue'))['raw']
    assert raw['model'] == 'gemini-4-carbon-high' and raw['last_turn']['status'] == 'completed', raw['last_turn']
    expect(note).to_be_hidden()
    expect(queued).to_have_count(0)
    expect(messages.get_by_text(following, exact=True)).to_have_count(1)
    error = 'HTTP 503: No capacity available for model gemini-4-neon-xhigh'
    assert any(error in (item.get('content') or '') for item in raw['items'])
    expect(page.locator('.sdk-history')).to_contain_text('Synthetic Agy reply: ' + fallback)
    failure = messages.locator('.turn-process').filter(has_text='调用报错')
    failure.get_by_role('button', name='展开本轮过程', exact=True).click()
    error_text = failure.locator('p:visible').filter(has_text=error).first
    expect(error_text).to_be_visible()
    error_text.scroll_into_view_if_needed()
    rows = fixture.inputs()
    assert [(row['text'], row['model']) for row in rows] == [
        ('hold:neon-capacity', 'gemini-4-neon-xhigh'),
        (following, 'gemini-4-carbon-high'), (fallback, 'gemini-4-carbon-high')], rows
    assert rows[1]['pid'] != old['pid'] and rows[1]['pid'] == rows[2]['pid'] and not fixture.steers()
    capture(page, shots, f'{label}-model-switch-completed-narrow-dark')


def check_settings_wait(page, base, fixture, uid, shots, label, restart_server):
    """Ready -> change effort -> Send must not wait for background tasks."""
    root = fixture.root
    (root / 'native-echo-store').touch()
    status = root / 'foreground-status'
    status.write_text('RUNNING')
    choose(page, 'model', 'gemini-4-neon')
    choose(page, 'effort', 'high')
    send(page, 'hold:settings-wait')
    expect(page.locator('.sdk-msgs')).to_contain_text('Agy running settings-wait')
    old = fixture.inputs('hold:settings-wait')[0]
    assert old['model'] == 'gemini-4-neon-high'
    status.write_text('IDLE')
    notice = page.locator('#sdk-composer .sdk-status').get_by_role('status')
    expect(notice).to_have_text('就绪', timeout=20000)
    choose(page, 'effort', 'xhigh')
    expect(notice).to_have_text('就绪')
    note = page.locator('[data-agy-next-launch]')
    expect(note).to_contain_text('下一条消息使用 Gemini 4 Neon (XHigh)')
    expect(note.get_by_role('button', name='沿用当前设置', include_hidden=True)).to_be_hidden()
    box = page.locator('#sdk-input')
    box.fill('Keep my later draft')
    for width, theme in product((1280, 390), ('light', 'dark')):
        resize_sdk(page, uid, width)
        page.set_viewport_size({'width': width, 'height': 588 if width == 390 else 900})
        page.emulate_media(color_scheme=theme)
        expect(notice).to_have_text('就绪')
        expect(box).to_be_in_viewport()
        capture(page, shots, f'{label}-settings-ready-{width}-{theme}')
    if restart_server:
        base = restart_server()
        page.goto(base, wait_until='domcontentloaded')
        open_sdk(page, fixture, expect, uid=uid)
        expect(notice).to_have_text('就绪', timeout=20000)
        expect(page.locator('#sdk-effort')).to_have_value('xhigh')
        expect(box).to_have_value('Keep my later draft')
    for effort in ('xhigh', 'high'):
        if effort == 'high':
            status.write_text('IDLE')
            expect(notice).to_have_text('就绪', timeout=20000)
            if restart_server:
                base = restart_server()
                page.goto(base, wait_until='domcontentloaded')
                open_sdk(page, fixture, expect, uid=uid)
                expect(notice).to_have_text('就绪', timeout=20000)
                raw = wait_snapshot(page, uid, lambda raw: raw.get('foreground_idle'))['raw']
                assert not raw.get('pending_launch'), raw.get('pending_launch')
            choose(page, 'effort', effort)
        text = f'Continue with {effort} while background runs {label}'
        receipt = send(page, text)
        box.fill('Keep my later draft')
        expect(page.locator('.sdk-msgs')).to_contain_text('Agy steered: ' + text)
        deliveries = fixture.steers(text)
        assert len(deliveries) == 1 and deliveries[0]['pid'] == old['pid'], deliveries
        assert deliveries[0]['request_id'] == receipt['request_id'], (deliveries, receipt)
        assert deliveries[0]['model'] == 'gemini-4-neon-' + effort, deliveries
        assert not fixture.inputs(text)
        expect(page.locator('.sdk-queued').filter(has_text=text)).to_have_count(0)
        expect(note).to_be_hidden()
        expect(box).to_have_value('Keep my later draft')
        assert not (root / 'release/settings-wait').exists()
        status.write_text('RUNNING')
        expect(page.locator('#sdk-stop')).to_be_visible(timeout=20000)
        for width, theme in ((1280, 'light'), (390, 'dark')):
            resize_sdk(page, uid, width)
            page.emulate_media(color_scheme=theme)
            capture(page, shots, f'{label}-settings-sent-{effort}-{width}-{theme}')
    assert not any(event['kind'] == 'signal' for event in fixture.events())
    status.write_text('IDLE')
    expect(notice).to_have_text('就绪', timeout=20000)
    mode = page.locator('#native-sdk-mode')
    if not mode.is_visible():
        page.locator('#sdk-more').click()
    with page.expect_response('**/api/native-sdk/settings') as settings:
        mode.select_option('plan')
    assert settings.value.ok, settings.value.text()
    page.keyboard.press('Escape')
    expect(notice).to_have_text('等待设置生效')
    expect(note.get_by_role('status')).to_have_text(
        '新设置将在下一回合生效。 后台任务仍在等待回合结束；沿用当前设置可继续发送。')
    expect(page.locator('.sdk-queue')).to_be_hidden()
    for width, theme in product((1280, 390), ('light', 'dark')):
        resize_sdk(page, uid, width)
        page.emulate_media(color_scheme=theme)
        notice.click()
        details = page.locator('#sdk-status-menu')
        expect(details).to_be_visible()
        expect(details).to_have_text(
            '等待设置生效\n当前没有可停止的前台任务；后台任务仍在等待回合结束回执。可沿用当前设置继续发送。')
        capture(page, shots, f'{label}-mode-pending-empty-{width}-{theme}')
        page.keyboard.press('Escape')
    note.get_by_role('button', name='沿用当前设置').click()
    expect(note).to_be_hidden()
    expect(box).to_have_value('Keep my later draft')
    fixture.release('settings-wait')
    wait_snapshot(page, uid, lambda raw: not raw['running'])
    status.unlink()
    (root / 'native-echo-store').unlink()


def check_waiting_steer(page, fixture, uid, shots, label):
    (fixture.root / 'native-echo-store').touch()
    gate = fixture.root / 'steer-consume-delay'
    gate.touch()
    send(page, 'hold:waiting-steer')
    wait_snapshot(page, uid, lambda raw: raw['running'])
    messages = page.locator('.sdk-msgs')
    for entry in ('direct', 'promoted'):
        text = f'等待当前步骤结束后处理这条补充要求 {entry} {label}'
        if entry == 'direct':
            page.locator('#sdk-input').fill(text)
            with page.expect_response('**/api/native-sdk/steer') as response:
                page.locator('#sdk-input').press('Control+Enter')
        else:
            send(page, text)
            queued = page.locator('.sdk-queued').filter(has_text=text)
            with page.expect_response('**/api/native-sdk/queue_steer') as response:
                queued.get_by_role('button', name='立即引导', exact=True).click()
        assert response.value.ok, response.value.text()
        receipt = page.locator('.sdk-queue .native-message-state').filter(
            has_text='引导已接收 · 等待当前步骤结束')
        expect(receipt).to_have_count(1 if entry == 'direct' else 2)
        expect(messages.get_by_text(text, exact=True)).to_have_count(1)
        assert not any(item.get('content') == text and item.get('native_echo')
                       for item in wait_snapshot(page, uid, lambda raw: raw['running'])['raw']['items'])
        for width, theme in product((1280, 390), ('light', 'dark')):
            resize_sdk(page, uid, width)
            page.emulate_media(color_scheme=theme)
            expect(receipt).to_have_count(1 if entry == 'direct' else 2)
            receipt.last.evaluate('node => node.scrollIntoView({block: "nearest"})')
            expect(receipt.last).to_be_visible()
            expect(receipt.last).to_be_in_viewport()
            expect(receipt.last).to_have_attribute('title', re.compile('不会立即中断当前工具'))
            capture(page, shots, f'{label}-waiting-{entry}-{width}-{theme}')
    page.reload(wait_until='domcontentloaded')
    open_sdk(page, fixture, expect, uid=uid)
    expect(receipt).to_have_count(2)
    gate.unlink()
    for entry in ('direct', 'promoted'):
        text = f'等待当前步骤结束后处理这条补充要求 {entry} {label}'
        expect(messages).to_contain_text('Agy steered: ' + text)
        expect(messages.get_by_text(text, exact=True)).to_have_count(1)
        assert len(fixture.steers(text)) == 1
    expect(receipt).to_have_count(0)
    fixture.release('waiting-steer')
    wait_snapshot(page, uid, lambda raw: not raw['running'])
    capture(page, shots, f'{label}-waiting-consumed')
    (fixture.root / 'native-echo-store').unlink()
    resize_sdk(page, uid, 1280)
    page.emulate_media(color_scheme='light')


def check_executor_rebuild(page, fixture, uid, shots, label, restart_server):
    root = fixture.root
    (root / 'init-model').write_text('Synthetic Agy (Low)')
    (root / 'native-echo-store').touch()
    status = root / 'foreground-status'
    status.write_text('RUNNING')
    needs_model = root / 'executor-needs-model'
    box = page.locator('#sdk-input')
    messages = page.locator('.sdk-msgs')

    def steer(text):
        box.fill(text)
        with page.expect_response('**/api/native-sdk/steer') as response:
            box.press('Control+Enter')
        return response.value

    send(page, 'hold:executor-steer')
    expect(messages).to_contain_text('Agy running executor-steer')
    assert fixture.inputs('hold:executor-steer')[0]['model'] is None
    needs_model.touch()
    text = '引导沿用原生默认模型'
    accepted = steer(text)
    assert accepted.ok, accepted.text()
    delivery, = fixture.steers(text)
    assert (delivery['model'], delivery['plan_model']) == (MODEL, 'MODEL_TEST_0'), delivery
    expect(messages).to_contain_text('Agy steered: ' + text)
    expect(box).to_have_value('')

    catalog_failure = root / 'model-catalog-truncated'
    catalog_failure.touch()
    text = '目录查询失败的引导'
    steer(text)
    catalog_failure.unlink()
    failure = page.locator('.sdk-queue [data-queue-origin="bridge"]').filter(has_text=text)
    expect(failure).to_contain_text('模型目录查询失败')
    assert not fixture.steers(text)
    expect(box).to_have_value(text)
    capture(page, shots, f'{label}-catalog-failed-wide-light')
    failure.get_by_role('button', name='撤销', exact=True).click()
    expect(failure).to_have_count(0)
    fixture.release('executor-steer')
    wait_snapshot(page, uid, lambda raw: not raw['running'])

    expect(page.locator('#sdk-model')).to_have_value('synthetic-agy')
    choose(page, 'effort', 'high')
    send(page, 'hold:executor-fifo')
    expect(messages).to_contain_text('Agy running executor-fifo')
    active, = fixture.inputs('hold:executor-fifo')
    assert active['model'] == 'synthetic-agy-high', active
    status.write_text('IDLE')
    wait_snapshot(page, uid, lambda raw: raw['foreground_idle'])
    expect(page.locator('#sdk-send')).to_have_text('发送')
    text = '后台等待时沿用已选择的模型'
    receipt = send(page, text)
    expect(messages).to_contain_text('Agy steered: ' + text)
    delivery, = fixture.steers(text)
    assert delivery['pid'] == active['pid'] and delivery['sid'] == active['sid'], delivery
    assert delivery['request_id'] == receipt['request_id'], (delivery, receipt)
    assert (delivery['model'], delivery['plan_model']) == ('synthetic-agy-high', 'MODEL_TEST_1'), delivery
    assert not fixture.inputs(text) and not (root / 'release/executor-fifo').exists()
    assert not any(row['kind'] == 'executor-error' for row in fixture.events())
    capture(page, shots, f'{label}-executor-fifo-delivered')

    settings = root / 'state' / 'sdk-adapters' / 'agy' / f'{SID}.settings.json'
    previous_settings = settings.read_text()
    previous_mtime = settings.stat().st_mtime_ns
    wait_snapshot(page, uid, lambda raw: raw['foreground_idle'])
    # A CLI client can supply the new model on the input itself, bypassing settings.
    turn_url = '**/api/native-sdk/turn'
    page.route(turn_url, lambda route: route.continue_(
        post_data={**route.request.post_data_json, 'model': FIFO_SWITCH_MODEL}))
    switch_text = 'Switch model in the existing Agy runtime'
    try:
        send(page, switch_text)
    finally:
        page.unroute(turn_url)
    expect(messages).to_contain_text('Agy steered: ' + switch_text)
    switched, = fixture.steers(switch_text)
    assert (switched['model'], switched['pid'], switched['sid']) == (FIFO_SWITCH_MODEL, active['pid'], active['sid'])
    expect(page.locator('#sdk-model')).to_have_value('synthetic-relay')
    expect(page.locator('#sdk-effort')).to_have_value('high')
    expect(page.locator('[data-agy-next-launch]')).to_be_hidden()
    assert json.loads(settings.read_text())['model'] == FIFO_SWITCH_MODEL
    for width, theme in product((1280, 390), ('light', 'dark')):
        resize_sdk(page, uid, width)
        page.emulate_media(color_scheme=theme)
        picker = page.get_by_role('button', name='模型：Synthetic Relay')
        if not picker.is_visible():
            page.locator('#sdk-more').click()
        expect(picker).to_be_visible()
        capture(page, shots, f'{label}-fifo-model-switched-{width}-{theme}')
        page.keyboard.press('Escape')
    resize_sdk(page, uid, 1280)
    page.emulate_media(color_scheme='light')

    def restore_old_settings():
        # Reproduce a pre-fix checkpoint in the private fixture.
        settings.write_text(previous_settings)
        os.utime(settings, ns=(previous_mtime, previous_mtime))

    page.goto(restart_server(restore_old_settings), wait_until='domcontentloaded')
    open_sdk(page, fixture, expect, uid=uid)
    expect(page.locator('#sdk-model')).to_have_value('synthetic-relay')
    expect(page.locator('[data-agy-next-launch]')).to_be_hidden()
    wait_snapshot(page, uid, lambda raw: raw['foreground_idle'])
    following = 'Keep using the switched model'
    send(page, following)
    expect(messages).to_contain_text('Agy steered: ' + following)
    continued, = fixture.steers(following)
    assert (continued['model'], continued['pid'], continued['sid']) == (FIFO_SWITCH_MODEL, active['pid'], active['sid'])

    # An actual setting saved after delivery still controls the next input.
    choose(page, 'model', 'synthetic-agy')
    page.goto(restart_server(), wait_until='domcontentloaded')
    open_sdk(page, fixture, expect, uid=uid)
    expect(page.locator('#sdk-model')).to_have_value('synthetic-agy')
    expect(page.locator('[data-agy-next-launch]')).to_contain_text('Synthetic Relay (High)')
    fixture.release('executor-fifo')
    wait_snapshot(page, uid, lambda raw: not raw['running'])


def check(page, base: str, fixture: AgyFixture, shots: Path | None, label: str,
          restart_server=None, stream_recovery_only=False, cancel_rewind_only=False, model_switch_only=False,
          waiting_only=False, executor_rebuild_only=False):
    errors = []
    page.set_default_timeout(15000)
    page.on('pageerror', lambda error: (print('PAGEERROR', error, flush=True), errors.append(error.stack or str(error))))
    page.on('response', lambda response: print('SDK HTTP error', response.status, response.url, flush=True) if '/api/native-sdk/' in response.url and response.status >= 400 else None)
    page.goto(base, wait_until='domcontentloaded')
    page.wait_for_function('T.listLoaded')
    row = page.locator('#side .item[data-uid]').filter(has_text=TITLE).first
    expect(row).to_be_visible()
    uid = row.get_attribute('data-uid')
    assert ('~' in uid) == (label == 'hub')
    open_sdk(page, fixture, expect, uid=uid)
    box = page.locator('#sdk-input')
    button = page.locator('#sdk-send')
    messages = page.locator('.sdk-msgs')
    expect(button).to_have_text('发送')

    if executor_rebuild_only:
        check_executor_rebuild(page, fixture, uid, shots, label, restart_server)
        assert not errors, errors
        return

    if waiting_only:
        check_waiting_steer(page, fixture, uid, shots, label)
        assert not errors, errors
        return

    if model_switch_only:
        check_model_switch(page, base, fixture, uid, shots, label)
        check_settings_wait(page, base, fixture, uid, shots, label, restart_server)
        assert not errors, errors
        return

    if cancel_rewind_only:
        base = check_cancelled_fifo(page, base, fixture, uid, shots, label, restart_server)
        send(page, 'hold:uncertain')
        box.fill('unknown steer')
        check_pending_cancel(page, base, fixture, uid, shots, label, restart_server)
        assert not errors, errors
        return

    def idle_done(text: str):
        expect(messages).to_contain_text('Synthetic Agy reply: ' + text)
        wait_snapshot(page, uid, lambda raw: not raw['running'])
        assert len(fixture.inputs(text)) == 1
        assert not fixture.steers(text)

    if not stream_recovery_only:
        exercise_idle_send_gestures(page, 'agy', label, idle_done)
        check_waiting_steer(page, fixture, uid, shots, label)

    # Restart reconciliation needs the native clientMessageId for each steered step.
    (fixture.root / 'native-echo-store').touch()
    send(page, 'hold:steer')
    wait_snapshot(page, uid, lambda raw: raw['running'])
    expect(button).to_have_text('引导')

    # Recall-edit check on a queued message, then FIFO + queue_steer conversion preserving draft.
    recall_text = 'recall edit ' + label
    recalled = page.locator('.sdk-queued').filter(has_text=recall_text)
    with snapshots() as stalled:
        # The browser receives an initial SDK snapshot, then the stream stays
        # open but silent. The real node still journals the real SEND request.
        stalled.packet = {'type': 'snapshot', 'seq': 1000000, 'raw': page.evaluate('NativeSdkView.raw')}
        page.route('**/api/native-sdk/events?*', lambda route: route.continue_(url=stalled.url), times=1)
        page.locator('#side .item[data-uid^="claude:"]').click()
        row.click()
        page.wait_for_function('NativeSdkView.seq === 1000000')
        calls = []

        def record_call(request):
            if request.url.endswith(('/api/native-sdk/open', '/api/native-sdk/turn')):
                calls.append(request.url.rsplit('/', 1)[1])

        page.on('request', record_call)
        box.fill(recall_text)
        with page.expect_response('**/api/native-sdk/turn') as sent:
            button.click(modifiers=['Shift'])
        receipt = sent.value.json()['raw']
        assert receipt['accepted'] and receipt['state'] == 'queued', receipt
        expect(box).to_have_value('')
        expect(recalled).to_be_visible(timeout=8000)
        expect(recalled.locator('.queued-send-state')).to_have_text('排队中')
        expect(messages.get_by_text(recall_text, exact=True)).to_have_count(1)
        page.remove_listener('request', record_call)
        assert calls == ['turn'], calls
        assert not fixture.inputs(recall_text) and not fixture.steers(recall_text)
        capture(page, shots, f'{label}-recovered-queue-wide-light')
    if stream_recovery_only:
        fixture.release('steer')
        idle_done(recall_text)
        expect(recalled).to_have_count(0)
        expect(messages.get_by_text(recall_text, exact=True)).to_have_count(1)
        assert not errors, errors
        return
    recalled.get_by_role('button', name='撤回编辑', exact=True).click()
    expect(recalled).to_have_count(0)
    expect(box).to_have_value('recall edit ' + label)
    box.fill('')

    send(page, 'ordinary FIFO ' + label)
    fifo = page.locator('.sdk-queued').filter(has_text='ordinary FIFO ' + label)
    expect(fifo).to_be_visible()
    assert not fixture.steers('ordinary FIFO ' + label)

    send(page, 'converted steer ' + label)
    converted = page.locator('.sdk-queued').filter(has_text='converted steer ' + label)
    expect(converted).to_be_visible()
    expect(converted.get_by_role('button', name='立即引导', exact=True)).to_be_visible()
    capture(page, shots, f'{label}-queued-actions-wide-light')

    # Selecting an attached Agy session observes it without calling /open.
    # The initial event snapshot must still expose the durable queue actions.
    opens = []

    def record_open(request):
        if request.url.endswith('/api/native-sdk/open'):
            opens.append(request.url)

    page.on('request', record_open)
    page.locator('#side .item[data-uid^="claude:"]').click()
    row.click()
    page.wait_for_function('uid => NativeSdkView.connected && NativeSdkView.uid === uid', arg=uid)
    assert not opens, opens
    converted.scroll_into_view_if_needed()
    capture(page, shots, f'{label}-switched-queue-wide-light')
    expect(converted.get_by_role('button', name='立即引导', exact=True)).to_be_visible()

    page.reload(wait_until='domcontentloaded')
    page.wait_for_function('uid => NativeSdkView.connected && NativeSdkView.uid === uid', arg=uid)
    assert not opens, opens
    page.remove_listener('request', record_open)
    for width, theme in ((1280, 'light'), (390, 'dark')):
        page.emulate_media(color_scheme=theme)
        resize_sdk(page, uid, width)
        action = converted.get_by_role('button', name='立即引导', exact=True)
        expect(action).to_be_enabled()
        action.scroll_into_view_if_needed()
        capture(page, shots, f'{label}-reopened-queue-{width}-{theme}')
    page.emulate_media(color_scheme='light')
    resize_sdk(page, uid, 1280)

    queue_id = converted.get_attribute('data-queue-id')
    box.fill('preserve unrelated draft')
    gate = fixture.root / 'steer-delay'
    gate.touch()
    with page.expect_request(lambda request: request.url.endswith('/api/native-sdk/queue_steer')):
        converted.get_by_role('button', name='立即引导', exact=True).click()
    expect(converted.get_by_role('button', name='立即引导', exact=True)).to_be_disabled()
    gate.unlink()
    expect(converted).to_have_count(0)
    expect(box).to_have_value('preserve unrelated draft')
    expect(messages).to_contain_text('Agy steered: converted steer ' + label)
    expect(messages.get_by_text('converted steer ' + label, exact=True)).to_have_count(1)
    repeated = page.request.post(base + '/api/native-sdk/queue_steer', data={'uid': uid, 'id': queue_id, 'request_id': 'repeat-conversion'})
    assert repeated.ok, repeated.text()
    assert len(fixture.steers('converted steer ' + label)) == 1
    expect(fifo).to_be_visible()
    assert not fixture.steers('ordinary FIFO ' + label)

    # Click and short-tap steering, Shift+click and touch-hold queueing on the held turn.
    resize_sdk(page, uid, 390)
    exercise_send_gestures(page, 'agy', label, shots)
    wait_snapshot(page, uid, lambda raw: any('Agy steered: plain click ' + label in (item.get('content') or '') for item in raw['items']))
    wait_snapshot(page, uid, lambda raw: any('Agy steered: short tap ' + label in (item.get('content') or '') for item in raw['items']))
    resize_sdk(page, uid, 1280)
    expect(messages).to_contain_text('hold:steer')
    transcript = page.evaluate('''() => [...document.querySelectorAll('.sdk-history > *, .sdk-live > *')].map(node => ({
        cls: node.className,
        id: node.dataset.sdkItem || node.dataset.toolGroupKey || node.dataset.turnId || '',
        text: (node.innerText || '').slice(0, 80),
    }))''')
    hold_idx = next(i for i, row in enumerate(transcript) if 'hold:steer' in row['text'])
    assert not any('sdk-tool-group' in row['cls'] or 'view_file' in row['text'] for row in transcript[hold_idx:]), transcript

    def steer(text: str):
        box.fill(text)
        with page.expect_response(lambda response: response.url.endswith('/api/native-sdk/steer')) as response:
            box.press('Control+Enter')
        expect(button).to_be_enabled()
        return response.value

    accepted = steer('direct steering ' + label)
    assert accepted.ok, accepted.text()
    expect(box).to_have_value('')
    expect(messages).to_contain_text('Agy steered: direct steering ' + label)
    expect(messages.get_by_text('direct steering ' + label, exact=True)).to_have_count(1)
    repeat = page.request.post(accepted.url, data=accepted.request.post_data_json)
    assert repeat.ok, repeat.text()
    assert len(fixture.steers('direct steering ' + label)) == 1
    assert page.evaluate('NativeSdkView.running')

    # Composer attachment + Ctrl+Enter steer and queued attachment + 立即引导.
    page.locator('#sdk-file').set_input_files({'name': 'agy-steer-context.txt', 'mimeType': 'text/plain', 'buffer': b'isolated agy steer context'})
    att_resp = steer('attachment steering ' + label)
    assert att_resp.ok, att_resp.text()
    expect(box).to_have_value('')
    expect(page.locator('#sdk-compose-items .draft-card')).to_have_count(0)
    assert any('attachment steering ' + label in event['text'] and 'agy-steer-context.txt' in event['text'] for event in fixture.steers())

    page.locator('#sdk-file').set_input_files({'name': 'agy-queued-context.txt', 'mimeType': 'text/plain', 'buffer': b'queued agy steer context'})
    send(page, 'queued attachment ' + label)
    attached = page.locator('.sdk-queued').filter(has_text='queued attachment ' + label)
    expect(attached.get_by_role('button', name='立即引导', exact=True)).to_be_visible()
    attached.get_by_role('button', name='立即引导', exact=True).click()
    expect(attached).to_have_count(0)
    expect(messages).to_contain_text('Agy steered: queued attachment ' + label)
    assert any('queued attachment ' + label in event['text'] and 'agy-queued-context.txt' in event['text'] for event in fixture.steers())

    # Native RPC acknowledgement is distinct from step_update consumption: single user bubble + compact receipt.
    consume_gate = fixture.root / 'steer-consume-delay'
    consume_gate.touch()
    acknowledged = steer('ack pending ' + label)
    assert acknowledged.ok, acknowledged.text()
    expect(box).to_have_value('')
    wait_snapshot(page, uid, lambda raw: any(item.get('status') == 'native_queued' and item.get('text') == 'ack pending ' + label for item in raw.get('steers', [])))
    expect(page.locator('.native-sdk-pane').get_by_text('ack pending ' + label, exact=True)).to_have_count(1)
    expect(page.locator('.sdk-queue .native-message-state').filter(
        has_text='引导已接收 · 等待当前步骤结束')).to_be_visible()
    capture(page, shots, f'{label}-ack-pending-wide-light')
    consume_gate.unlink()
    wait_snapshot(page, uid, lambda raw: any(item.get('native_echo') and item.get('content') == 'ack pending ' + label for item in raw['items']) and not any(item.get('text') == 'ack pending ' + label for item in raw.get('steers', [])))
    expect(page.locator('.native-sdk-pane').get_by_text('ack pending ' + label, exact=True)).to_have_count(1)
    expect(messages).to_contain_text('Agy steered: ack pending ' + label)

    # Deterministic rejection keeps draft, records failure without retry button, and deduplicates request_id.
    rejected = steer('reject steer')
    assert not rejected.ok or rejected.json().get('accepted') is False
    expect(box).to_have_value('reject steer')
    failure = page.locator('.sdk-queue [data-queue-origin="bridge"]').filter(has_text='reject steer')
    expect(failure).to_contain_text('HTTP 503')
    expect(failure.get_by_role('button', name='重试', exact=True)).to_have_count(0)
    count = len(fixture.steers('reject steer'))
    steer('reject steer')
    assert len(fixture.steers('reject steer')) == count == 1
    failure.get_by_role('button', name='撤销', exact=True).click()
    expect(failure).to_have_count(0)
    expect(page.locator('.native-sdk-pane')).not_to_contain_text('reject steer')
    assert page.evaluate('NativeSdkView.running')

    # In-flight HTTP delay: single user bubble + 正在发送 state across wide light & narrow dark.
    gate.touch()
    box.fill('delayed steer ' + label)
    with page.expect_request(lambda request: request.url.endswith('/api/native-sdk/steer')):
        box.press('Control+Enter')
    pending = page.locator('.sdk-queue .sdk-queued').filter(has_text='delayed steer ' + label)
    expect(pending).to_be_visible()
    expect(pending).to_have_count(1)
    expect(pending).to_contain_text('正在发送')
    expect(page.locator('.native-sdk-pane .msgs').get_by_text('delayed steer ' + label, exact=True)).to_have_count(1)
    for width, theme in ((1280, 'light'), (390, 'dark')):
        page.emulate_media(color_scheme=theme)
        resize_sdk(page, uid, width)
        expect(pending).to_be_visible()
        capture(page, shots, f'{label}-pending-{width}-{theme}')
    page.emulate_media(color_scheme='light')
    resize_sdk(page, uid, 1280)
    box.fill('newer draft ' + label)
    gate.unlink()
    expect(button).to_be_enabled()
    expect(box).to_have_value('newer draft ' + label)
    wait_snapshot(page, uid, lambda raw: any(item.get('native_echo') and item.get('content') == 'delayed steer ' + label for item in raw['items']))
    expect(page.locator('.native-sdk-pane').get_by_text('delayed steer ' + label, exact=True)).to_have_count(1)

    if restart_server is not None:
        steer_count_before = len(fixture.steers())
        base = restart_server()
        page.goto(base, wait_until='networkidle')
        open_sdk(page, fixture, expect, uid=uid)
        assert page.evaluate('NativeSdkView.running')
        expect(messages.get_by_text('direct steering ' + label, exact=True)).to_have_count(1)
        expect(messages).to_contain_text('Agy steered: direct steering ' + label)
        expect(messages.get_by_text('delayed steer ' + label, exact=True)).to_have_count(1)
        assert len(fixture.steers()) == steer_count_before
    else:
        assert page.evaluate('uid => persistComposerDraft(uid)', uid)
        page.reload(wait_until='networkidle')
        open_sdk(page, fixture, expect, uid=uid)
        expect(box).to_have_value('newer draft ' + label)
        assert len(fixture.steers('delayed steer ' + label)) == 1
        expect(page.locator('.native-sdk-pane').get_by_text('direct steering ' + label, exact=True)).to_have_count(1)
        assert page.evaluate('NativeSdkView.running')

    # Release held turn: ordinary FIFO drains automatically as the next turn, and native transcript history aligns.
    fifo = page.locator('.sdk-queued').filter(has_text='ordinary FIFO ' + label)
    expect(fifo).to_be_visible()
    fixture.release('steer')
    expect(messages).to_contain_text('Synthetic Agy reply: ordinary FIFO ' + label)
    wait_snapshot(page, uid, lambda raw: not raw['running'])
    assert len(fixture.inputs('ordinary FIFO ' + label)) == 1
    capture(page, shots, f'{label}-completed-wide-light')

    # Reload after completion: history + live deduplicate by native_id and /api/messages preserves steered order.
    page.reload(wait_until='networkidle')
    open_sdk(page, fixture, expect, uid=uid)
    expect(page.locator('.native-sdk-pane .msgs').get_by_text('converted steer ' + label, exact=True)).to_have_count(1)
    msgs_text = page.locator('.native-sdk-pane .msgs').inner_text()
    assert msgs_text.index('hold:steer') < msgs_text.index('converted steer ' + label) < msgs_text.index('Agy steered: converted steer ' + label) < msgs_text.index('finished steer') < msgs_text.index('ordinary FIFO ' + label), msgs_text
    api_msgs = page.request.get(f"{base}/api/messages/{quote(uid, safe='')}").json()
    raw_history = json.dumps(api_msgs.get('messages', []), ensure_ascii=False)
    assert raw_history.index('hold:steer') < raw_history.index('converted steer ' + label) < raw_history.index('Agy steered: converted steer ' + label) < raw_history.index('finished steer') < raw_history.index('ordinary FIFO ' + label)

    if label == 'hub':
        page.emulate_media(color_scheme='dark')
        resize_sdk(page, uid, 390)
        page.wait_for_function('NativeSdkView.connected')
    check_startup_interrupt(page, fixture, uid, shots, reject_first=label == 'hub')
    page.evaluate('window.__agyEvents.close()')
    if label == 'hub':
        page.emulate_media(color_scheme='light')
        resize_sdk(page, uid, 1280)
        page.wait_for_function('NativeSdkView.connected')
    base = check_foreground_fifo(page, base, fixture, uid, shots, label, restart_server)
    base = check_cancelled_fifo(page, base, fixture, uid, shots, label, restart_server)

    # Uncertain transport loss before response body is retained as unknown and never replayed.
    send(page, 'hold:uncertain')
    wait_snapshot(page, uid, lambda raw: raw['running'])
    uncertain = steer('unknown steer')
    expect(box).to_have_value('unknown steer')
    unknown = page.locator('.sdk-queue [data-queue-origin="bridge"]').filter(has_text='unknown steer')
    expect(unknown).to_be_visible()
    expect(unknown.get_by_role('button', name='重新发送', exact=True)).to_have_count(0)
    wait_snapshot(page, uid, lambda raw: any(item.get('state') == 'unknown' for item in raw.get('input_queue', [])))
    page.request.post(uncertain.url, data=uncertain.request.post_data_json)
    assert len(fixture.steers('unknown steer')) == 1
    page.reload(wait_until='networkidle')
    open_sdk(page, fixture, expect, uid=uid)
    expect(page.locator('.sdk-queue [data-queue-origin="bridge"]').filter(has_text='unknown steer')).to_be_visible()
    expect(box).to_have_value('unknown steer')
    assert len(fixture.steers('unknown steer')) == 1
    capture(page, shots, f'{label}-unknown-wide-light')
    base = check_pending_cancel(page, base, fixture, uid, shots, label, restart_server)
    page.request.post(base + '/api/native-sdk/stop', data={'uid': uid})
    assert all(event['delivery_strategy'] == 'MESSAGE_DELIVERY_STRATEGY_NEXT_INVOCATION' for event in fixture.steers())
    assert not errors, errors


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--binary', type=Path, default=BINARY)
    parser.add_argument('--ptyhost', type=Path, default=REPO / 'target/debug/ptyhost')
    parser.add_argument('--frontend', type=Path)
    parser.add_argument('--screenshots', type=Path, default=Path('/tmp/sessiondock-agy-steer-browser'))
    scope = parser.add_mutually_exclusive_group()
    scope.add_argument('--stream-recovery-only', action='store_true',
                        help='Exercise a silent browser SDK stream during ordinary FIFO submission')
    scope.add_argument('--cancel-rewind-only', action='store_true',
                       help='Exercise FIFO cancellation and rewind while awaiting a native receipt')
    scope.add_argument('--model-switch-only', action='store_true',
                       help='Exercise a model change while a native turn is still running')
    scope.add_argument('--waiting-only', action='store_true',
                       help='Exercise pending Agy steer receipts and native consumption')
    scope.add_argument('--executor-rebuild-only', action='store_true',
                       help='Exercise Agy controls when the native executor needs its model again')
    args = parser.parse_args()
    os.environ.setdefault('PLAYWRIGHT_BROWSERS_PATH', str(Path.home() / '.cache/ms-playwright'))
    if args.frontend:
        os.environ['SESSIONDOCK_TEST_WEB_DIR'] = str(args.frontend.resolve())
    binary = args.binary.resolve(strict=True)
    ptyhost = args.ptyhost.resolve(strict=True)
    with sync_playwright() as pw:
        options = {'headless': True}
        if os.environ.get('PLAYWRIGHT_CHROMIUM_EXECUTABLE'):
            options['executable_path'] = os.environ['PLAYWRIGHT_CHROMIUM_EXECUTABLE']
        browser = pw.chromium.launch(**options)
        try:
            cases = ('executor-rebuild', 'model-switch', 'full')
            if args.executor_rebuild_only:
                cases = ('executor-rebuild',)
            elif args.model_switch_only:
                cases = ('model-switch',)
            elif args.stream_recovery_only or args.cancel_rewind_only or args.waiting_only:
                cases = ('full',)
            for case, hub_mode in product(cases, (False, True)):
                model_switch = case == 'model-switch'
                with tempfile.TemporaryDirectory(prefix='sessiondock-agy-steer-') as directory, ExitStack() as stack:
                    root = Path(directory).resolve()
                    stack.callback(stop_private_sdkhosts, root)
                    fixture = AgyFixture(root, ptyhost)
                    if model_switch:
                        (root / 'models.tsv').write_text(
                            'gemini-4-neon-xhigh\tGemini 4 Neon (XHigh)\n'
                            'gemini-4-neon-high\tGemini 4 Neon (High)\n'
                            'gemini-4-carbon-high\tGemini 4 Carbon (High)\n')
                    elif case == 'executor-rebuild':
                        (root / 'models.tsv').write_text(
                            'synthetic-agy-low\tSynthetic Agy (Low)\n'
                            'synthetic-agy-high\tSynthetic Agy (High)\n'
                            f'{FIFO_SWITCH_MODEL}\tSynthetic Relay (High)\n')
                    corpus = Corpus(root)
                    corpus.put('navigation-history', 'claude', [
                        claude_row('navigation-history', 'user', 'navigation-user', None, '辅助导航会话。'),
                    ], [])
                    stack.enter_context(patch.dict(os.environ, fixture.env))
                    initialize('--initialize-lifecycle', root / 'ledger', binary)
                    node_port = free_port()
                    web_port = free_port() if model_switch else None
                    extra_env = dict(fixture.extra_env)
                    if hub_mode:
                        extra_env.update(node_env(root, node_port, '127.0.0.0/8'))
                    server_box = {'cm': None}

                    def start_node():
                        cm = isolated_server(
                            corpus, binary,
                            host_dir=root / 'host', lifecycle_dir=root / 'ledger',
                            state_dir=root / 'state',
                            file_roots=(root,), file_write_roots=(fixture.work,),
                            launcher_config=fixture.launcher, extra_env=extra_env, port=web_port,
                        )
                        base_url, _ = cm.__enter__()
                        server_box['cm'] = cm
                        return base_url

                    def stop_node():
                        cm = server_box.pop('cm', None)
                        if cm is not None:
                            cm.__exit__(None, None, None)

                    stack.callback(stop_node)
                    base = start_node()
                    restart_cb = None
                    if hub_mode:
                        hub_root = root / 'hub'
                        hub_root.mkdir()
                        hub = Hub(binary.with_name('sessiondock-hub'), hub_root, [SimpleNamespace(name='AgySteerNode', token=TOKEN, port=node_port)])
                        hub.start()
                        stack.callback(hub.stop)
                        base = f'http://127.0.0.1:{hub.port}'
                    def restart_cb(while_stopped=None):
                        stop_node()
                        if while_stopped:
                            while_stopped()
                        node_base = start_node()
                        return f'http://127.0.0.1:{hub.port}' if hub_mode else node_base
                    if hub_mode and case == 'full':
                        restart_cb = None

                    context = browser.new_context(viewport={'width': 1280, 'height': 900}, color_scheme='light', service_workers='block')
                    try:
                        label = 'hub' if hub_mode else 'node'
                        shots = (args.screenshots / label) if args.screenshots else None
                        if shots:
                            shots.mkdir(parents=True, exist_ok=True)
                        check(context.new_page(), base, fixture, shots, label, restart_server=restart_cb,
                              stream_recovery_only=args.stream_recovery_only, cancel_rewind_only=args.cancel_rewind_only,
                              model_switch_only=model_switch, waiting_only=args.waiting_only,
                              executor_rebuild_only=case == 'executor-rebuild')
                    finally:
                        context.close()
        finally:
            browser.close()
    scope_name = ('executor rebuild' if args.executor_rebuild_only else 'waiting receipt' if args.waiting_only else 'model switch' if args.model_switch_only else 'cancel and rewind' if args.cancel_rewind_only
                  else 'stalled SDK stream' if args.stream_recovery_only else 'steer')
    print(f"PASS Agy {scope_name} Chromium Node + Hub", flush=True)


if __name__ == '__main__':
    main()
