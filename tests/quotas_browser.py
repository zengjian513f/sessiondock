#!/usr/bin/env python3
"""Quota page: real nodes/Hub, fake CLIs, Claude stdin wrapper, snapshot recovery."""
import argparse
from contextlib import ExitStack
import json
import os
import re
from pathlib import Path
import subprocess
import sys
import tempfile
import time
from types import SimpleNamespace

from playwright.sync_api import sync_playwright, expect
from history_fixtures import BINARY, REPO, Corpus, isolated_server
from hub_fixtures import Hub, free_port
from node_auth_fixtures import node_env, TOKEN

FAKE = r'''
import sys,json,os,time
from pathlib import Path
source=sys.argv[1]
if '--version' in sys.argv:
 print('synthetic quota CLI 1.0');sys.exit()
if 'models' in sys.argv:
 print('fixture\tFixture');sys.exit()
root=Path(os.environ['QUOTA_FIXTURE'])
if (root/'fail').exists(): sys.exit(1)
if source=='agy':
 assert sys.argv[2:]==['-p','/usage','--output-format','json'],sys.argv
 with (root/'agy-calls').open('a') as f:f.write('query\n')
 print(json.dumps({'status':'SUCCESS','num_turns':0,'command':{'name':'usage','data':{'groups':[
 {'name':'Gemini Models','buckets':[{'id':'gemini-weekly','window':'weekly','remaining_fraction':.85,'reset_time':time.strftime('%Y-%m-%dT%H:%M:%SZ',time.gmtime(time.time()+604800))},{'id':'gemini-5h','window':'5h','remaining_fraction':0,'reset_time':'2020-10-17T03:06:57Z'}]},
 {'name':'Claude and GPT models','buckets':[{'id':'3p-5h','window':'5h','remaining_fraction':1}]}]}}}));sys.exit()
assert sys.argv[2:]==['app-server','--stdio'],sys.argv
for line in sys.stdin:
 q=json.loads(line)
 if q['method']=='initialize': print(json.dumps({'id':1,'result':{}}),flush=True)
 elif q['method']=='initialized': pass
 elif q['method']=='account/rateLimits/read':
  with (root/'calls').open('a') as f:f.write('query\n')
  while (root/'hold').exists(): time.sleep(.02)
  used=float((root/'used').read_text()) if (root/'used').exists() else 25
  print(json.dumps({'id':2,'result':{'rateLimitResetCredits':{'availableCount':3,'credits':[{'status':'available','expiresAt':int(time.time())+7200}]},'rateLimitsByLimitId':{'codex':{'credits':{'balance':'12345.89','hasCredits':True,'unlimited':False},'primary':{'usedPercent':used,'windowDurationMins':300,'resetsAt':int(time.time())+7200},'secondary':{'usedPercent':60,'windowDurationMins':10080,'resetsAt':int(time.time())+172800}},'extra':{'limitName':'Long model bucket 模型专用额度组','primary':{'windowDurationMins':60}}}}}),flush=True)
 else: raise AssertionError(q)
'''

AUTO_START_FAKE = r'''
import json, os, sys, time
from pathlib import Path

root = Path(os.environ['QUOTA_FIXTURE'])
source = Path(sys.argv[0]).stem
args = sys.argv[1:]
week = 7 * 86400
fortnight = 14 * 86400
month = 30 * 86400
prompts = root / 'pings'
auth = Path.home() / '.gemini/antigravity-cli/antigravity-oauth-token'
restart = (root / 'restart').exists()
gemini, sonnet = 'gemini-4-hydrogen-low', 'claude-sonnet-5-5-low'
luna = 'gpt-6-luna'
codex_model_key = 'codex-30d' if restart else 'codex-7d'

def ping_path(model):
    if model == luna:
        return root / codex_model_key
    if restart and model == gemini:
        return root / 'gemini-early-reset'
    return root / model

def ping(model):
    assert args[-1] == 'ping. Reply only pong, without tools.'
    assert Path.cwd().name.startswith('sessiondock-quota-ping-')
    span = month if restart and model == luna else fortnight if restart and model == sonnet else week
    ping_path(model).write_text(str(int(time.time()) + span))
    with prompts.open('a') as log:
        log.write(model + '\n')

def pinged(model):
    return prompts.exists() and ping_path(model).exists()

def reset_time(model, floating):
    return int(ping_path(model).read_text()) if pinged(model) else floating

if args == ['--version']:
    print('synthetic CLI 1')
elif args == ['models']:
    print(f'{gemini}\tGemini\n{sonnet}\tSonnet')
elif source == 'agy' and args == ['-p', '/usage', '--output-format', 'json']:
    def window(bucket, model, reset, duration='weekly'):
        return {'id': bucket, 'remaining_fraction': .99 if pinged(model) else 1,
                'window': duration, 'reset_time': time.strftime('%Y-%m-%dT%H:%M:%SZ', time.gmtime(reset_time(model, reset)))}
    floating = time.time() + week
    fixed = int((root / 'fixed').read_text())
    third_party = window('3p-fortnight', sonnet, time.time() + fortnight, '14d') if restart else window('3p-weekly', sonnet, fixed)
    groups = [{'name': 'Gemini Models', 'buckets': [window('gemini-weekly', gemini, floating)]},
              {'name': 'Claude and GPT models', 'buckets': [
                  third_party]}]
    print(json.dumps({'status': 'SUCCESS', 'num_turns': 0,
                      'command': {'name': 'usage', 'data': {'groups': groups}}}))
elif source == 'agy':
    assert args[0] == '--model' and args[2:4] == ['--disable-slash-commands', '--settings'], args
    assert args[1] in (gemini, sonnet)
    assert json.loads(auth.read_text())['id_token_email'] == 'agy-fixture@example.invalid'
    assert root not in auth.parents and 'GEMINI_API_KEY' not in os.environ
    (auth.parent / 'history.jsonl').write_text('discard after ping')
    (root / 'temporary-home').write_text(str(Path.home()))
    ping(args[1])
elif args == ['app-server', '--stdio']:
    for line in sys.stdin:
        request = json.loads(line)
        if request['method'] == 'initialize':
            print(json.dumps({'id': 1, 'result': {}}), flush=True)
        if request['method'] == 'account/rateLimits/read':
            span = month if restart else week
            window = {'usedPercent': 2 if pinged(luna) else 0,
                      'windowDurationMins': span // 60,
                      'resetsAt': reset_time(luna, int(time.time()) + span)}
            codex = {'primary': window} if restart else {
                'secondary': window, 'primary': {'usedPercent': 0, 'windowDurationMins': 300}}
            result = {'rateLimitsByLimitId': {'codex': codex, 'special': {'secondary': window}}}
            print(json.dumps({'id': 2, 'result': result}), flush=True)
else:
    assert source == 'codex' and args[:4] == ['--ask-for-approval', 'never', 'exec', '--ephemeral'], args
    assert args[args.index('--model') + 1] == luna
    assert 'forced_login_method="chatgpt"' in args and 'OPENAI_API_KEY' not in os.environ
    ping(luna)
'''


def auto_start_browser(browser, binary, root):
    root.mkdir()
    for name in ('state', 'host', 'ledger', 'home', 'claude', 'codex', 'grok', 'proc'):
        (root / name).mkdir(mode=0o700)
    auth = root / 'home/.gemini/antigravity-cli/antigravity-oauth-token'
    auth.parent.mkdir(parents=True)
    auth.write_text(json.dumps({'id_token_email': 'agy-fixture@example.invalid', 'token': 'synthetic oauth'}))
    codex_auth = root / 'home/.codex/auth.json'
    codex_auth.parent.mkdir()
    codex_auth.write_text(json.dumps({'auth_mode': 'chatgpt', 'tokens': {'account_id': 'codex-fixture'}}))
    quotas = root / 'state/quotas'
    quotas.mkdir()
    (quotas / 'auto-start.json').write_text(json.dumps({
        'node': 'quota-owner', 'codex': 'codex-fixture', 'agy': 'agy-fixture@example.invalid',
    }))
    usage = root / 'state/agent-usage'
    usage.mkdir()
    settings = usage / 'settings.json'
    profiles = []
    for source in ('codex', 'agy'):
        executable = root / f'{source}.py'
        executable.write_text(f'#!{sys.executable}\n{AUTO_START_FAKE}')
        executable.chmod(0o700)
        profiles.append({'id': source + '-fixture', 'source': source, 'executable': str(executable),
                         'env': {'QUOTA_FIXTURE': str(root), 'HOME': str(root / 'home')}})
    config = root / 'launcher.json'
    config.write_text(json.dumps({'schema': 2, 'host_binary': str(binary.parent / 'ptyhost'),
                                  'host_dir': str(root / 'host'), 'profiles': profiles}))
    config.chmod(0o600)
    subprocess.run([str(binary), '--initialize-lifecycle', str(root / 'ledger')],
                   env={'PATH': '/usr/bin:/bin'}, check=True, capture_output=True)

    def iso(epoch):
        return time.strftime('%Y-%m-%dT%H:%M:%SZ', time.gmtime(epoch))

    def seed(restart=False):
        week = 7 * 86400
        codex_window = 30 * 86400 if restart else week
        codex_id = 'codex:primary' if restart else 'codex:secondary'
        captured = time.time() - 70
        fixed = int(time.time() + week)
        (root / 'fixed').write_text(str(fixed))
        sonnet = ('3p-fortnight', '14d', captured + 14 * 86400) if restart else ('3p-weekly', 'weekly', fixed)
        for source, rows in (
            ('codex', [(codex_id, codex_window // 60, captured + codex_window),
                       ('special:secondary', codex_window // 60, captured + codex_window)]),
            ('agy', [('gemini-weekly', 'weekly', captured + week), sonnet]),
        ):
            (quotas / f'{source}.json').write_text(json.dumps({
                'source': source, 'captured_at': iso(captured), 'buckets': [
                    {'id': key, 'window': window, 'remaining_percent': 100, 'resets_at': iso(end)}
                    for key, window, end in rows],
            }))
        return iso(captured)

    port = free_port()
    env = {**node_env(root, port, '127.0.0.0/8'), 'SESSIONDOCK_PROC_ROOT': str(root / 'proc'),
           'SESSIONDOCK_USAGE_PRICE_SYNC': 'off', 'SESSIONDOCK_USAGE_PYTHON': sys.executable}

    def server(name='quota-owner'):
        return isolated_server(Corpus(root), binary, state_dir=root / 'state', host_dir=root / 'host',
                               lifecycle_dir=root / 'ledger', launcher_config=config,
                               extra_env={**env, 'SESSIONDOCK_HOSTNAME': name})

    page = browser.new_page(service_workers='block')
    collector_idle = "async () => !(await (await fetch('/api/usage')).json()).running"

    def wait_for(predicate, arg=None):
        deadline = time.monotonic() + 45
        while time.monotonic() < deadline:
            if page.evaluate(predicate, arg):
                return
            page.wait_for_timeout(300)
        raise AssertionError(f'quota observation timed out: {arg!r}')

    def wait_for_capture(captured):
        wait_for(
            """async captured => {
                const {agents} = await (await fetch('/api/quotas')).json();
                return agents.filter(agent => ['agy', 'codex'].includes(agent.source))
                  .every(agent => Date.parse(agent.captured_at) > Date.parse(captured));
            }""", captured)
        wait_for(collector_idle)

    try:
        settings.write_text('{"enabled":false,"interval_seconds":1}')
        seed()
        with server() as (base, _):
            page.goto(base + '/quotas.html')
            page.get_by_role('button', name='刷新', exact=True).click()
            expect(page.locator('#quota-refresh')).to_be_enabled()
            assert not (root / 'pings').exists()
        settings.write_text('{"enabled":true,"interval_seconds":1}')
        for restart in (False, True):
            if restart:
                (root / 'restart').touch()
            seed(restart)
            with server() as (base, _):
                page.goto(base + '/api/quotas')
                expected = ['gemini-weekly', '3p-fortnight', 'codex:primary'] if restart else [
                    'gemini-weekly', 'codex:secondary',
                ]
                wait_for(
                    """async ids => {
                        const {agents} = await (await fetch('/api/quotas')).json();
                        const consumed = agents.flatMap(agent => agent.buckets)
                          .filter(row => row.remaining_percent < 100).map(row => row.id);
                        return ids.every(id => consumed.includes(id));
                    }""", expected)
                wait_for(collector_idle)
                pings = (root / 'pings').read_text().splitlines()
                allowed = ['gpt-6-luna', 'gemini-4-hydrogen-low']
                if restart:
                    # The 7-day Gemini window was active before this restart.
                    # The provider reset it early while the service was down.
                    allowed.extend(['gpt-6-luna', 'gemini-4-hydrogen-low', 'claude-sonnet-5-5-low'])
                assert sorted(pings) == sorted(allowed), pings
                assert not Path((root / 'temporary-home').read_text()).exists()
                assert not (auth.parent / 'history.jsonl').exists()
                page.goto(base + '/quotas.html')
                if restart:
                    expect(page.get_by_role('table', name='Codex')).to_contain_text('30天')
                    expect(page.get_by_role('table', name='Codex')).to_contain_text('2%')
                page.get_by_role('tab', name='Agy', exact=True).click()
                table = page.get_by_role('table', name='Agy')
                expect(table).to_contain_text('1%')
                group = 'Claude and GPT models' if restart else 'Gemini Models'
                deadline = table.get_by_role('row').filter(has_text=group).locator('[data-deadline]')
                expected_reset = iso(int((root / ('claude-sonnet-5-5-low' if restart else 'gemini-4-hydrogen-low')).read_text()))
                expect(deadline).to_have_attribute('data-deadline', expected_reset)
                page.get_by_role('button', name='刷新', exact=True).click()
                expect(page.locator('#quota-refresh')).to_be_enabled()
                expect(deadline).to_have_attribute('data-deadline', expected_reset)
        # The active Codex window can reset again at the same length. The
        # unresolved Agy attempts stay suppressed across the same restart.
        (root / 'pings').unlink()
        for key in ('codex-30d', 'gemini-early-reset', 'claude-sonnet-5-5-low'):
            (root / key).unlink()
        attempted = iso(time.time() - 31 * 86400)
        (quotas / 'auto-start-agy.json').write_text(json.dumps({
            'gemini-604800': attempted, '3p-1209600': attempted,
        }))
        captured = seed(restart=True)
        with server() as (base, _):
            page.goto(base + '/api/quotas')
            wait_for_capture(captured)
            assert (root / 'pings').read_text().splitlines() == ['gpt-6-luna']
        # A copied configuration must stay inactive on a second node with the same login.
        for source in ('codex', 'agy'):
            (quotas / f'auto-start-{source}.json').unlink()
        (root / 'pings').unlink()
        captured = seed(restart=True)
        with server('quota-replica') as (base, _):
            page.goto(base + '/api/quotas')
            wait_for_capture(captured)
            assert not (root / 'pings').exists()
    finally:
        page.close()


def main():
    ap=argparse.ArgumentParser();ap.add_argument('--binary',default=str(BINARY));ap.add_argument('--output',default='/tmp/sessiondock-quotas-browser');args=ap.parse_args()
    binary=Path(args.binary).resolve();out=Path(args.output);out.mkdir(parents=True,exist_ok=True)
    with tempfile.TemporaryDirectory(prefix='sessiondock-quotas-') as tmp, ExitStack() as stack:
        root=Path(tmp)
        for name in ('state','host','ledger','home','claude','codex','grok','proc'): (root/name).mkdir(mode=0o700)
        script=root/'fake.py';script.write_text(FAKE)
        profiles=[{'id':source+'-fixture','source':source,'executable':sys.executable,'args':[str(script),source],'env':{'QUOTA_FIXTURE':str(root),'HOME':str(root/'home')}} for source in ('codex','claude','agy')]
        executable=root/'codex-cli';executable.symlink_to(sys.executable);profiles[0]['executable']=str(executable)
        config=root/'launcher.json';config.write_text(json.dumps({'schema':2,'host_binary':str(binary.parent/'ptyhost'),'host_dir':str(root/'host'),'profiles':profiles}));config.chmod(0o600)
        subprocess.run([str(binary),'--initialize-lifecycle',str(root/'ledger')],env={'PATH':'/usr/bin:/bin'},check=True,capture_output=True)
        settings=root/'home/settings.json';settings.write_text(json.dumps({'statusLine':{'type':'command','command':'cat','padding':2},'unrelated':True}))
        subprocess.run([str(binary),'quota-install',str(root/'state'),str(settings)],check=True)
        installed=settings.read_text();subprocess.run([str(binary),'quota-install',str(root/'state'),str(settings)],check=True);assert settings.read_text()==installed
        assert json.loads(installed)['unrelated'] and json.loads(installed)['statusLine']['padding']==2
        payload=json.dumps({'rate_limits':{'five_hour':{'used_percentage':12.5,'resets_at':int(time.time())+7200},'seven_day':{'used_percentage':100}},'private_fixture':'must not be cached'})
        result=subprocess.run([str(binary),'quota-statusline',str(root/'state')],input=payload,text=True,capture_output=True,check=True)
        assert result.stdout==payload
        assert 'private_fixture' not in (root/'state/quotas/claude.json').read_text()
        # A callback without limits must not turn an existing snapshot into zero usage.
        subprocess.run([str(binary),'quota-statusline',str(root/'state')],input='{}',text=True,capture_output=True,check=True)
        # Yesterday's snapshot must be replaced merely by opening the page.
        codex_snapshot=root/'state/quotas/codex.json'
        old_subscription={'active_until':'2031-12-15T08:00:00Z'}
        codex_snapshot.write_text(json.dumps({'source':'codex','captured_at':'2020-10-17T03:02:16Z','subscription':old_subscription,'buckets':[{'id':'codex:primary','group':'codex','window':10080,'remaining_percent':9}]}))
        # A fresh snapshot from an earlier service process is already usable.
        (root/'state/quotas/agy.json').write_text(json.dumps({'source':'agy','captured_at':time.strftime('%Y-%m-%dT%H:%M:%SZ',time.gmtime()),'buckets':[
            {'id':'gemini-weekly','group':'Gemini Models','window':'weekly','remaining_percent':85},
            {'id':'gemini-5h','group':'Gemini Models','window':'5h','remaining_percent':0,'resets_at':'2020-10-17T03:06:57Z'},
            {'id':'3p-5h','group':'Claude and GPT models','window':'5h','remaining_percent':100}]}))
        (root/'hold').touch()
        port=free_port();extra=node_env(root,port,'127.0.0.0/8');extra['SESSIONDOCK_PROC_ROOT']=str(root/'proc')
        base,_=stack.enter_context(isolated_server(Corpus(root),binary,state_dir=root/'state',host_dir=root/'host',lifecycle_dir=root/'ledger',launcher_config=config,extra_env=extra))
        hubroot=root/'hub';hubroot.mkdir()
        node=SimpleNamespace(port=port,token=TOKEN,name='Quota Node 长机器名')
        other=root/'other';other.mkdir();(other/'proc').mkdir()
        otherport=free_port()
        stack.enter_context(isolated_server(Corpus(other),binary,extra_env={**node_env(other,otherport,'127.0.0.0/8'),'SESSIONDOCK_PROC_ROOT':str(other/'proc')}))
        othernode=SimpleNamespace(port=otherport,token=TOKEN,name='Empty Node')
        hub=Hub(binary.parent/'sessiondock-hub',hubroot,[node,othernode]);hub.start();stack.callback(hub.stop)
        with sync_playwright() as pw:
            options={'headless':True}
            if os.environ.get('PLAYWRIGHT_CHROMIUM_EXECUTABLE'):options['executable_path']=os.environ['PLAYWRIGHT_CHROMIUM_EXECUTABLE']
            browser=pw.chromium.launch(**options)
            context=browser.new_context(viewport={'width':1280,'height':950},service_workers='block');page=context.new_page();errors=[];page.on('pageerror',lambda e:errors.append(str(e)));page.clock.install()
            hubbase=f'http://127.0.0.1:{hub.port}'
            page.goto(hubbase);page.locator('#settings').click();page.get_by_role('tab',name='机器',exact=True).click()
            link=page.get_by_role('link',name='Agent 用量 →')
            assert link.evaluate("n => !!(document.querySelector('#client-matrix').compareDocumentPosition(n) & Node.DOCUMENT_POSITION_FOLLOWING)")
            page.screenshot(path=str(out/'settings-entry.png'))
            with page.expect_response(re.compile(r'/api/quotas$')) as cached:
                link.click()
            codex=next(row for row in cached.value.json()['agents'] if row['source']=='codex')
            assert 'subscription' not in codex
            assert page.url.rstrip('/')==hubbase
            machine=page.locator('#quota-dialog')
            expect(machine).to_be_visible()
            expect(machine.get_by_role('tab')).to_have_count(3)
            expect(machine.get_by_role('table')).to_have_count(1)
            for name in ('Codex','Claude Code','Agy'):
                machine.get_by_role('tab',name=name,exact=True).click()
                table=machine.get_by_role('table',name=name,exact=True)
                headers={'Codex':['机器','窗口','已使用','API 价值','重置倒计时','Credits','重置卡','采集'],
                         'Claude Code':['机器','窗口','已使用','API 价值','重置倒计时','采集'],
                         'Agy':['机器','额度组','窗口','已使用','API 价值','重置倒计时','采集']}
                expect(table.get_by_role('columnheader')).to_have_text(headers[name])
                expect(table.get_by_role('rowheader',name='Empty Node',exact=True)).to_have_count(0)
            machine.get_by_role('tab',name='Codex',exact=True).click()
            expect(machine.locator('section[data-source=claude]')).to_contain_text('12.5%')
            expect(machine.locator('section[data-source=codex]')).to_contain_text('91%')
            expect(page.locator('#quota-refresh')).to_be_disabled()
            page.screenshot(path=str(out/'cached-loading.png'))
            (root/'hold').unlink()
            expect(machine.locator('section[data-source=codex]')).to_contain_text('25%',timeout=30000)
            expect(machine.locator('section[data-source=codex]')).to_contain_text('N/A')
            expect(machine.locator('td.quota-credits')).to_have_text('12,345')
            assert machine.locator('td.quota-credits').evaluate("n => getComputedStyle(n).textAlign")=='right'
            expect(machine.locator('section[data-source=codex] [role=progressbar]').first).to_have_attribute('aria-label','Quota Node 长机器名 5小时 已使用额度')
            assert machine.locator('section[data-source=codex] [role=progressbar]').first.get_attribute('aria-valuenow')=='25'
            expect(machine.locator('section[data-source=agy] .quota-remaining b')).to_have_text(['15%','100%','0%'])
            expect(machine.locator('section[data-source=codex]')).to_contain_text('3 张')
            expect(machine.locator('section[data-source=agy]')).to_contain_text('15%')
            expect(machine.locator('section[data-source=agy]')).to_contain_text('已到期')
            expect(machine.locator('section[data-source=claude]')).to_contain_text('100%')
            expect(page.locator('#quota-refresh')).to_be_enabled()
            assert (root/'calls').read_text().count('query')==1
            assert not (root/'agy-calls').exists(), 'fresh persisted Agy quota must skip the CLI'
            deadline=machine.locator('section[data-source=codex] [data-deadline]').first
            # Freeze the browser clock against the returned deadline, not wall time.
            end=page.evaluate('value => Date.parse(value)/1000',deadline.get_attribute('data-deadline'))
            page.clock.set_fixed_time(end-(3*86400+5*3600+33*60))
            page.clock.run_for(1000)
            expect(deadline).to_have_text('3d 05:33')
            expect(machine.locator('.quota-card-expiry')).to_have_text('3d 05:33')
            assert deadline.get_attribute('title')
            for remaining,label in ((5*3600+33*60,'05:33'),(86400,'1d 00:00'),(59,'00:00'),(0,'已到期')):
                page.clock.set_fixed_time(end-remaining)
                page.clock.run_for(1000)
                expect(deadline).to_have_text(label)
                expect(deadline).to_have_attribute('title', re.compile('重置剩余 ' + re.escape(label)))
            page.clock.set_fixed_time(time.time())
            page.clock.run_for(1000)
            for cell in machine.locator('[data-deadline]').all():
                assert re.fullmatch(r'(?:\d+d )?\d{2}:\d{2}|已到期',cell.inner_text())
            page.clock.set_system_time(time.time())
            before=deadline.inner_text();page.clock.fast_forward(65000)
            assert deadline.inner_text()!=before
            assert (root/'calls').read_text().count('query')==1, 'countdown must not query CLIs'
            # Explicit refresh still queries; reopening reuses the shared cache.
            (root/'used').write_text('26')
            machine.get_by_role('button',name='刷新',exact=True).click()
            expect(machine.locator('section[data-source=codex]')).to_contain_text('26%')
            expect(page.locator('#quota-refresh')).to_be_enabled()
            assert (root/'calls').read_text().count('query')==2
            (root/'used').write_text('25')
            page.get_by_role('button',name='刷新',exact=True).click()
            expect(machine.locator('section[data-source=codex]')).to_contain_text('25%')
            expect(page.locator('#quota-refresh')).to_be_enabled()
            for theme in ('light','dark'):
                page.evaluate("theme => localStorage.setItem('sessiondock.hub./.theme', JSON.stringify(theme))", theme)
                for width in (1280,390):
                    page.set_viewport_size({'width':width,'height':950});page.reload()
                    if width==390: page.locator('#header-more-btn').click()
                    page.locator('#settings').click();page.get_by_role('tab',name='机器',exact=True).click();page.locator('#quota-open').click();expect(machine.locator('section[data-source=codex]')).to_contain_text('25%')
                    expect(page.locator('#quota-refresh')).to_be_enabled()
                    for name in ('Codex','Agy','Claude Code'):
                        machine.get_by_role('tab',name=name,exact=True).click()
                        for bar in machine.get_by_role('progressbar').all():
                            geometry=bar.evaluate("n => {const s=getComputedStyle(n),b=n.nextElementSibling,r=n.getBoundingClientRect(),t=b.getBoundingClientRect();return [s.width,s.height,s.borderRadius,Math.abs((r.y+r.height/2)-(t.y+t.height/2))<1,t.x>=r.right]}")
                            assert geometry==['40px','6px','3px',True,True],geometry
                        page.screenshot(path=str(out/f'{name}-{theme}-{width}.png'),full_page=True)
                    high=machine.locator('section[data-source=claude] .sdk-gauge.low')
                    expect(high).to_have_count(1)
                    assert high.locator('u').evaluate('n => getComputedStyle(n).backgroundColor')=='rgb(229, 72, 77)'
                    assert high.locator('b').evaluate('n => getComputedStyle(n).color')=='rgb(229, 72, 77)'
                    machine.get_by_role('tab',name='Codex',exact=True).click()
                    assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
                    page.screenshot(path=str(out/f'{theme}-{width}.png'),full_page=True)
                    if width==390:
                        scroll=page.get_by_role('region',name='Codex 额度表，可横向滚动')
                        scroll.hover();page.mouse.wheel(1000,0)
                        expect(machine.get_by_role('table',name='Codex',exact=True).get_by_role('columnheader',name='采集')).to_be_in_viewport()
                        assert scroll.evaluate('n => n.scrollLeft > 0')
                        page.screenshot(path=str(out/f'{theme}-390-scrolled.png'),full_page=True)
            assert (root/'calls').read_text().count('query')==3, 'fresh openings must reuse the cache'
            saved=json.loads(codex_snapshot.read_text())
            codex_snapshot.write_text(json.dumps({**saved,'subscription':old_subscription}))
            (root/'fail').touch();machine.get_by_role('button',name='刷新',exact=True).click();expect(machine.locator('section[data-source=codex]')).to_contain_text('查询失败',timeout=30000);expect(machine.locator('section[data-source=codex]')).to_contain_text('25%');expect(machine.locator('section[data-source=agy]')).to_contain_text('15%')
            assert 'subscription' not in json.loads(codex_snapshot.read_text())
            page.screenshot(path=str(out/'query-failure.png'),full_page=True)
            executable.unlink();machine.get_by_role('button',name='刷新',exact=True).click()
            expect(machine.locator('section[data-source=codex] .quota-error')).to_have_text('CLI 文件缺失')
            expect(machine.locator('section[data-source=codex] .quota-error')).to_have_attribute('title',re.compile('配置的 CLI 文件不存在'))
            page.screenshot(path=str(out/'missing-cli.png'),full_page=True)
            executable.symlink_to(sys.executable)
            # A node transport failure leaves its displayed snapshot in place.
            page.route('**/api/quotas/refresh*',lambda route:route.fulfill(status=503,body='offline') if (root/'ids/node-id').read_text().strip() in route.request.url else route.continue_())
            machine.get_by_role('button',name='刷新',exact=True).click();expect(page.locator('#quota-status')).to_contain_text('Quota Node 长机器名：节点暂不可达');expect(machine.locator('section[data-source=codex]')).to_contain_text('25%')
            expect(machine.locator('section[data-source=codex] .quota-error')).to_have_text('节点暂不可达')
            page.screenshot(path=str(out/'node-unreachable.png'),full_page=True)
            machine.get_by_role('button',name='关闭',exact=True).click()
            expect(machine).to_have_count(0)
            expect(page.locator('#settings-dialog')).to_be_visible()
            page.locator('#quota-open').click()
            expect(machine.locator('section[data-source=claude]')).to_contain_text('12.5%')
            expect(page.locator('#quota-refresh')).to_be_enabled()
            page.keyboard.press('Escape')
            expect(machine).to_have_count(0)
            # Explicitly uninstalled clients stay hidden even with stale quota snapshots.
            page.route('**/api/clients',lambda route:route.fulfill(json={'clients':[{'source':'codex','installed':True},{'source':'claude','installed':False},{'source':'agy','installed':False}]}))
            page.locator('#quota-open').click()
            expect(machine.get_by_role('table')).to_have_count(1)
            expect(machine.get_by_role('table',name='Codex',exact=True)).to_be_visible()
            page.screenshot(path=str(out/'installed-only.png'))
            expect(page.locator('#quota-refresh')).to_be_enabled()
            page.keyboard.press('Escape')
            page.unroute('**/api/clients')
            page.unroute('**/api/quotas/refresh*')
            page.route('**/api/quotas/refresh*',lambda route:route.fulfill(json={'agents':[{'source':'codex','buckets':[{'id':'codex:primary','group':'codex','window':300,'remaining_percent':75}]}]}))
            page.route('**/api/quotas',lambda route:route.fulfill(json={'agents':[{'source':'codex','buckets':[{'id':'codex:primary','group':'codex','window':300,'remaining_percent':75}]}]}))
            # Missing fields on a cold page are N/A; an undated response must
            # not erase a newer account snapshot in an already-open page.
            page.reload()
            if page.locator('#header-more-btn').is_visible():page.locator('#header-more-btn').click()
            page.locator('#settings').click()
            page.get_by_role('tab',name='机器',exact=True).click()
            page.locator('#quota-open').click()
            expect(machine.locator('td.quota-credits')).to_have_text(['N/A'])
            expect(machine.locator('.quota-cards')).to_have_text(['N/A'])
            expect(page.locator('#quota-refresh')).to_be_enabled()
            page.keyboard.press('Escape');page.unroute('**/api/quotas');page.unroute('**/api/quotas/refresh*')
            (root/'fail').unlink()
            # Hub standalone quotas.html inherits both bare sessiondock.hub.theme and mount-keyed sessiondock.hub./.theme.
            for key in ('sessiondock.hub.theme', 'sessiondock.hub./.theme'):
                for theme in ('dark', 'light'):
                    page.evaluate("""([key, theme]) => {
                        localStorage.removeItem('sessiondock.hub.theme');
                        localStorage.removeItem('sessiondock.hub./.theme');
                        localStorage.removeItem('sessiondock.theme');
                        localStorage.setItem(key, JSON.stringify(theme));
                    }""", [key, theme])
                    page.goto(hubbase+'/quotas.html')
                    expect(page.locator('html')).to_have_attribute('data-theme', theme)
                    expect(page.locator('section[data-source=codex]')).to_contain_text('25%')
                    assert page.evaluate('SessionDockCapabilities.namespace')=='sessiondock.hub./.'
                    bg=page.evaluate('() => getComputedStyle(document.body).backgroundColor')
                    rgb=[int(v) for v in re.findall(r'\d+', bg)[:3]]
                    if theme=='dark': assert max(rgb)<60, (key, theme, bg)
                    else: assert min(rgb)>200, (key, theme, bg)
            (root/'used').write_text('31')
            page.goto(base+'/quotas.html');machine=page;expect(machine.locator('section[data-source=claude]')).to_contain_text('12.5%')
            expect(page.locator('#quota-refresh')).to_be_enabled()
            expect(machine.locator('section[data-source=codex]')).to_contain_text('25%')
            page.get_by_role('button',name='刷新',exact=True).click()
            expect(machine.locator('section[data-source=codex]')).to_contain_text('31%')
            expect(page.locator('#quota-refresh')).to_be_enabled()
            page.reload()
            expect(machine.locator('section[data-source=codex]')).to_contain_text('31%')
            expect(page.locator('#quota-refresh')).to_be_enabled()
            page.get_by_role('link',name='← 会话列表').click();expect(page.locator('#header-more-btn')).to_be_visible()
            assert not errors,errors
            context.close()
            auto_start_browser(browser, binary, root / 'auto-start')
            browser.close()
    print('PASS quotas: Hub/local navigation, native queries, snapshots, failures, responsive themes, quota auto-start')

if __name__=='__main__':main()
