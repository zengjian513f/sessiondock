#!/usr/bin/env python3
"""Kiro large tool output + Unicode stream: real node/Hub SSE bytes and recovery."""
import argparse
import json
from pathlib import Path
import tempfile
import time
from types import SimpleNamespace
from urllib.parse import quote, urlencode

from playwright.sync_api import expect, sync_playwright
from history_fixtures import BINARY
from hub_fixtures import Hub, free_port
from native_sdk_rename_browser import native
from node_auth_fixtures import TOKEN, node_env
from sdk_ui_fixtures import start_sdk, reveal_sdk_tool
from sdkhost_fixtures import stop_private_sdkhosts

SID = '019a0000-0000-7000-8000-000000000301'
METER = r'''(() => {
  const Original = window.EventSource;
  window.sdkWire = [];
  window.EventSource = class extends Original {
    constructor(url, options) {
      super(url, options);
      if (String(url).includes('/native-sdk/events')) Original.prototype.addEventListener.call(this, 'sdk', event => {
        const packet = JSON.parse(event.data);
        const textEdits = change => {
          if (!change) return [];
          if (change.kind === 'text') return [change];
          return change.fields?.flatMap(([, patch]) => textEdits(patch)) || [];
        };
        const edit = packet.type === 'snapshot_delta' && textEdits(packet.raw)
          .find(change => /^ 增量[0-9]+界🙂$/.test(change.text));
        window.sdkWire.push({type:packet.type, bytes:new TextEncoder().encode(event.data).length,
          version:packet.snapshot_version, base:packet.snapshot_base,
          append:edit ? {start:edit.start, text:edit.text, delete:edit.delete} : null});
      });
    }
    addEventListener(type, callback, options) {
      if (type !== 'sdk') return super.addEventListener(type, callback, options);
      return super.addEventListener(type, event => {
        if (window.dropSdkDelta && JSON.parse(event.data).type === 'snapshot_delta') {
          window.dropSdkDelta = false;
          return;
        }
        callback.call(this, event);
      }, options);
    }
  };
})();'''


def prompt_count(root):
    path = root / 'kiro-acp-received.jsonl'
    if not path.exists():
        return 0
    return sum(json.loads(line).get('method') == 'session/prompt' for line in path.read_text().splitlines())


def exercise(browser, base, root, shots, label):
    context = browser.new_context(viewport={'width':1280, 'height':900}, service_workers='block')
    context.add_init_script(METER)
    page = context.new_page()
    page.set_default_timeout(30000)
    errors = []
    page.on('pageerror', lambda error: errors.append(str(error)))
    directory = root / 'fake-native-store'
    output = '工具日志🙂起点\n' + ''.join(f'line {i:06d}: synthetic tool output; keep every byte.\n' for i in range(22000)) + '完整输出终点\n'
    assert len(output.encode()) > 1_000_000
    (directory / 'delta-output.txt').write_text(output)
    seed = '长正文 e\u0301🙂 ' * 5000 + '初始正文终点'
    (directory / 'delta-text-seed.txt').write_text(seed)
    release = directory / 'delta-release'
    release.write_text('-1')
    page.goto(base, wait_until='domcontentloaded')
    page.wait_for_function("T.listLoaded")
    await_uid = "sid => S.sessions.find(row => row.sid === sid)?.uid"
    if not page.evaluate(await_uid, SID):
        page.evaluate("loadSessions(true)")
    uid = page.wait_for_function(await_uid, arg=SID).json_value()
    page.locator(f'#side .item[data-uid="{uid}"]').click()
    page.locator('#a-sdk').click()
    start_sdk(page)
    observer = context.new_page()
    observer.set_default_timeout(30000)
    observer.on('pageerror', lambda error: errors.append(str(error)))
    observer.goto(base, wait_until='domcontentloaded')
    observer.locator(f'#side .item[data-uid="{uid}"]').click()
    observer.locator('#a-sdk').click()
    start_sdk(observer)
    before = prompt_count(root)
    box = page.locator('#sdk-input')
    box.fill('delta-bandwidth ' + label)
    page.locator('#sdk-send').click()
    page.wait_for_function('''() => NativeSdkView.running &&
      JSON.stringify(NativeSdkView.raw.items).includes('完整输出终点')''')
    # The live turn is complete even though it exceeds the history-window budget.
    assert page.evaluate('text => JSON.stringify(NativeSdkView.raw.items).includes(text)', 'line 021999:')
    seen = '''text => NativeSdkView.items.some(i => i.role === "assistant" && i.text?.endsWith(text))'''
    for tab in (page, observer):
        tab.wait_for_function(seen, arg='初始正文终点')
    child = f'delta-child-{label}'
    child_body = f'子任务正文 {label}'
    assert page.evaluate("""id => NativeSdkView.raw.subtasks.some(task =>
        task.id === id && task.status === 'in_progress' && !('items' in task))""", child)
    assert not page.evaluate('body => JSON.stringify(NativeSdkView.raw.items).includes(body)', child_body)
    child_history = f'{base}/api/messages/{quote(uid, safe="")}?{urlencode({"agent": child})}'
    deadline = time.monotonic() + 10
    while child_body not in page.request.get(child_history).text():
        assert time.monotonic() < deadline, 'subtask history was not projected'
        page.wait_for_timeout(100)
    start = page.evaluate('sdkWire.length')
    observer_start = observer.evaluate('sdkWire.length')
    for step in range(20):
        release.write_text(str(step))
        for tab in (page, observer):
            tab.wait_for_function(seen, arg=f'增量{step:02d}界🙂')
    frames = page.evaluate('start => sdkWire.slice(start)', start)
    assert any(f['type'] == 'snapshot_delta' for f in frames), frames
    offset = len(seed.encode('utf-16-le')) // 2
    edits = []
    for step in range(20):
        chunk = f' 增量{step:02d}界🙂'
        edits.append({'start': offset, 'delete': 0, 'text': chunk})
        offset += len(chunk.encode('utf-16-le')) // 2
    for captured in (frames, observer.evaluate('start => sdkWire.slice(start)', observer_start)):
        assert not any(f['type'] == 'snapshot' for f in captured), captured
        assert [f['append'] for f in captured if f['append']] == edits, captured
    observer.close()
    size = sum(f['bytes'] for f in frames)
    assert size < 160_000, (label, size, frames)
    # Unicode correction/deletion does not duplicate a surrogate or retain old text.
    tool = page.evaluate('''() => JSON.stringify(NativeSdkView.raw.items.filter(i => i.role === 'tool'))''')
    assert '🙃已修订' in tool and '🙂待修订' not in tool
    assert 'line 021999:' in tool
    tool_node = page.locator('.sdk-live .tool-msg').filter(has_text='read synthetic log').last
    reveal_sdk_tool(tool_node)
    expect(tool_node.locator('.tool-out')).to_contain_text('工具日志🙂起点')
    print(f'{label}: {len(output.encode())} byte tool output retained; 20 updates sent {size} bytes ({len(frames)} frames)', flush=True)

    # The suspended EventSource misses an update following a >1 MB tool
    # result. Reattach with its applied cursor and the same delta baseline.
    mark = page.evaluate('sdkWire.length')
    page.evaluate('''() => {const es=NativeSdkView.es; es.close(); es.dispatchEvent(new Event('error'));}''')
    release.write_text('20')
    page.wait_for_function('NativeSdkView.connected && NativeSdkView.items.some(i => i.text?.includes("增量20界🙂"))')
    resume_frames = page.evaluate('n=>sdkWire.slice(n)', mark)
    assert resume_frames and all(f['type'] != 'snapshot' for f in resume_frames), resume_frames
    assert sum(f['bytes'] for f in resume_frames) < 10000, resume_frames
    assert page.evaluate('NativeSdkView.es.url.includes("cursor=")')
    assert prompt_count(root) == before + 1
    # A missing delta must recover by snapshot, never silently lose a chunk or resend input.
    full_before = page.evaluate('sdkWire.filter(f => f.type === "snapshot").length')
    page.evaluate('window.dropSdkDelta = true')
    release.write_text('21')
    page.wait_for_function('!window.dropSdkDelta')
    release.write_text('22')
    page.wait_for_function('text => NativeSdkView.items.some(i => i.text?.includes(text))', arg='增量22界🙂')
    page.wait_for_function('n => sdkWire.filter(f => f.type === "snapshot").length > n', arg=full_before)
    assert prompt_count(root) == before + 1
    full_before = page.evaluate('sdkWire.filter(f => f.type === "snapshot").length')
    page.evaluate("""() => {
      NativeSdkView.sdkCursor = '00000000000000000000000000000000.1';
      NativeSdkView.reconnect(true);
    }""")
    page.wait_for_function('n => sdkWire.filter(f => f.type === "snapshot").length > n', arg=full_before)
    assert prompt_count(root) == before + 1
    page.reload(wait_until='domcontentloaded')
    page.wait_for_function('NativeSdkView.connected && NativeSdkView.running')
    page.wait_for_function('text => NativeSdkView.items.some(i => i.text?.includes(text))', arg='增量22界🙂')
    assert page.evaluate('text => JSON.stringify(NativeSdkView.raw.items).includes(text)', '完整输出终点')
    assert prompt_count(root) == before + 1

    # An old page's ordinary subscription still receives complete snapshots.
    legacy = page.evaluate('''uid => new Promise((resolve,reject) => {
      const es = new EventSource('api/native-sdk/events?'+new URLSearchParams({uid}));
      es.addEventListener('sdk', event => {const packet=JSON.parse(event.data);es.close();
        resolve({type:packet.type,version:packet.snapshot_version,
          complete:JSON.stringify(packet.raw.items).includes('完整输出终点')});});
      es.onerror = () => {es.close();reject(Error('legacy stream failed'));};
    })''', uid)
    assert legacy['type'] == 'snapshot' and legacy['complete'] and legacy.get('version') is None, legacy
    # A new page can also work with an old node that ignores the opt-in query.
    def old_node(route):
        from urllib.parse import urlsplit, parse_qsl, urlencode, urlunsplit
        u = urlsplit(route.request.url)
        route.continue_(url=urlunsplit((u.scheme,u.netloc,u.path,
            urlencode([(k,v) for k,v in parse_qsl(u.query) if k!='snapshot_delta']),u.fragment)))
    page.route('**/api/native-sdk/events?*', old_node)
    page.reload(wait_until='domcontentloaded')
    page.wait_for_function('NativeSdkView.connected && NativeSdkView.running')
    release.write_text('23')
    page.wait_for_function('text => NativeSdkView.items.some(i => i.text?.includes(text))', arg='增量23界🙂')
    assert page.evaluate('sdkWire.some(f => f.type === "snapshot" && f.version === undefined)')
    page.unroute('**/api/native-sdk/events?*', old_node)
    page.reload(wait_until='domcontentloaded')
    page.wait_for_function('NativeSdkView.connected && NativeSdkView.running')
    for step in range(24,28):
        release.write_text(str(step))
        page.wait_for_function('text => NativeSdkView.items.some(i => i.text?.includes(text))', arg=f'增量{step:02d}界🙂')
    page.wait_for_function('!NativeSdkView.running')
    assert page.evaluate("""id => NativeSdkView.raw.subtasks.some(task =>
        task.id === id && task.status === 'completed' && !('items' in task))""", child)
    expected = seed + ''.join(f' 增量{step:02d}界🙂' for step in range(28))
    assert page.evaluate('text => NativeSdkView.items.some(i => i.role === "assistant" && i.text === text)', expected)
    assert prompt_count(root) == before + 1
    assert page.evaluate('text => JSON.stringify(NativeSdkView.raw.items).includes(text)', 'line 021999:')
    for width, theme in ((1280,'light'), (390,'dark')):
        page.set_viewport_size({'width':width,'height':900})
        page.emulate_media(color_scheme=theme)
        if width == 390:
            page.evaluate('showMobileDetail()')
        expect(page.locator('#sdk-input')).to_be_visible()
        expect(page.locator('.sdk-live')).to_contain_text('增量27界🙂')
        if shots:
            page.screenshot(path=str(shots / f'kiro-delta-{label}-{width}-{theme}.png'), full_page=True)
    # A new user turn drops the old live window; the old turn remains in history.
    page.set_viewport_size({'width':1280,'height':900})
    box.fill('after-large-delta-turn')
    with page.expect_response('**/api/native-sdk/turn') as submitted:
        page.locator('#sdk-send').click()
    assert submitted.value.ok, submitted.value.text()
    final = 'Kiro ACP V3 final answer for: after-large-delta-turn'
    page.wait_for_function('text => !NativeSdkView.running && NativeSdkView.items.some(i => i.text === text)',
                           arg=final)
    expect(page.locator('.sdk-live').get_by_text(final, exact=True)).to_be_visible()
    assert prompt_count(root) == before + 2
    assert not page.evaluate('text => JSON.stringify(NativeSdkView.raw.items).includes(text)', 'line 021999:')
    assert not errors, errors
    context.close()
    print(f'PASS {label}: Unicode, window removal, lost delta, reload, old/new clients, complete output and one native prompt', flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--binary', type=Path, default=BINARY)
    parser.add_argument('--screenshots', type=Path)
    args = parser.parse_args()
    args.binary = args.binary.resolve(strict=True)
    if args.screenshots:
        args.screenshots.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix='kiro-delta-') as temporary, sync_playwright() as pw:
        root = Path(temporary)
        port = free_port()
        browser = pw.chromium.launch(headless=True)
        try:
            with native('kiro',root,args.binary,node_env(root,port,'127.0.0.0/8')) as base:
                exercise(browser,base,root,args.screenshots,'node')
                hubroot = root / 'hub'
                hubroot.mkdir()
                hub = Hub(args.binary.with_name('sessiondock-hub').resolve(),hubroot,
                    [SimpleNamespace(name='DeltaNode',token=TOKEN,port=port)])
                hub.start()
                try:
                    exercise(browser,f'http://127.0.0.1:{hub.port}',root,args.screenshots,'hub')
                finally:
                    hub.stop()
        finally:
            stop_private_sdkhosts(root)
            browser.close()


if __name__ == '__main__':
    main()
