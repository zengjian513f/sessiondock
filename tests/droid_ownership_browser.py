#!/usr/bin/env python3
"""Droid ownership handoff under lost responses, broken transport and competing starts."""
import argparse
from contextlib import ExitStack
import json
import os
from pathlib import Path
import socket
import subprocess
import sys
import tempfile
import time
from types import SimpleNamespace

from playwright.sync_api import sync_playwright, expect
from droid_sdk_fixtures import DroidFixture
from claude_sdk_browser import open_sdk, send
from history_fixtures import BINARY
from private_hosts import private_hosts, running_identity
from sdkhost_fixtures import stop_private_sdkhosts
from node_auth_fixtures import node_env, free_port, TOKEN
from hub_fixtures import Hub


def request(page, path, body):
    return page.evaluate('''async ({path,body}) => {
        const r=await fetch('/api/'+path,{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify(body)});
        return {status:r.status,body:await r.json()};
    }''', {'path':path,'body':body})


def wait(page, predicate):
    deadline=time.monotonic()+20
    while time.monotonic()<deadline:
        if predicate():return
        page.wait_for_timeout(50)
    raise AssertionError('private fixture condition timed out')


def check(root, hub_mode, shots):
    f=DroidFixture(root)
    cfg=json.loads(f.launcher.read_text());cfg['host_binary']=str(BINARY.with_name('ptyhost'))
    f.launcher.write_text(json.dumps(cfg))
    with ExitStack() as stack:
        stack.enter_context(private_hosts(f.root/'host'))
        extra={'SESSIONDOCK_PROC_ROOT':'/proc'}
        port=free_port()
        if hub_mode:extra.update(node_env(f.root,port,'127.0.0.0/8'))
        stack.callback(stop_private_sdkhosts,f.root)
        server=stack.enter_context(ExitStack())
        base=server.enter_context(f.server(BINARY,extra,preserve_sdkhosts=True))
        if hub_mode:
            hubroot=f.root/'hub';hubroot.mkdir()
            hub=Hub(BINARY.with_name('sessiondock-hub'),hubroot,[SimpleNamespace(name='DroidOwner',token=TOKEN,port=port)])
            hub.start();stack.callback(hub.stop);base=f'http://127.0.0.1:{hub.port}'
        pw=stack.enter_context(sync_playwright());browser=pw.chromium.launch(headless=True);stack.callback(browser.close)
        page=browser.new_page(viewport={'width':390 if hub_mode else 1280,'height':900},color_scheme='dark' if hub_mode else 'light')
        page.set_default_timeout(20000);page.goto(base,wait_until='networkidle')
        card=page.locator(f'#side .item[data-uid$="{f.uid.split(":",1)[1]}"]');uid=card.get_attribute('data-uid')
        def menu(action):
            if page.locator('#detail .mobile-back').is_visible():page.locator('#detail .mobile-back').click()
            card.click(button='right');page.locator(f'#item-menu [data-act="{action}"]').click()
        dialog=page.locator('dialog.app-popup[open]')
        def confirm():dialog.locator('[data-popup-action="ok"]').click()
        def cli_live():page.wait_for_function('uid => S.liveTmux.has(uid) && !ConsoleUI.busy.has(uid)',arg=uid)
        def stop_cli():
            menu('stop-cli')
            if dialog.is_visible():confirm()
            page.wait_for_function('uid => !S.liveTmux.has(uid) && !ConsoleUI.busy.has(uid)',arg=uid)

        # CLI -s is authoritative even for old native history and no held FD/log.
        external=subprocess.Popen(['droid','-c','import time;time.sleep(300)','exec','-s',f.sid],
            executable=sys.executable,cwd=f.cwd,env={**os.environ,'HOME':str(f.home),'FACTORY_HOME_OVERRIDE':str(f.home)})
        def cleanup():
            if external.poll() is None:external.terminate()
            external.wait(timeout=8)
        stack.callback(cleanup)
        page.wait_for_function('uid => S.live.has(uid)',arg=uid)
        card.click();page.locator('#a-term').click()
        expect(dialog).to_contain_text('会先停止外部运行');dialog.locator('[data-popup-action="cancel"]').click()
        assert external.poll() is None and not f.frames('cli_start')
        page.locator('#a-term').click();confirm();cli_live();external.wait(timeout=8)
        assert len(f.frames('cli_start'))==1
        # Many callers may retry a lost takeover response; all reuse the same host.
        replies=page.evaluate('''async uid => Promise.all(Array.from({length:4},async()=>{
            const r=await fetch('/api/term/takeover',{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify({uid,force:true})});
            return {status:r.status,body:await r.json()};}))''',uid)
        assert all(r['status']==200 for r in replies),replies
        assert len(f.frames('cli_start'))==1
        blocked=request(page,'native-sdk/open',{'uid':uid});assert blocked['status']>=400,blocked
        assert not f.frames('spawn');stop_cli()

        # A lost HTTP response during native initialization must not release the
        # SDK/CLI gate. No CLI may spawn while the native open finishes later.
        hold=f.root/'startup-hold';hold.touch()
        page.evaluate('''uid => {const c=new AbortController();window.ownerAbort=c;
            window.ownerOpen=fetch('/api/native-sdk/open',{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify({uid}),signal:c.signal}).catch(()=>null);}''',uid)
        wait(page,lambda:len(f.frames('spawn'))==1)
        page.evaluate('ownerAbort.abort()')
        page.evaluate('''uid => {window.ownerTakeover=null;fetch('/api/term/takeover',{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify({uid,force:true})}).then(async r=>window.ownerTakeover={status:r.status,body:await r.json()});}''',uid)
        page.wait_for_timeout(200);assert len(f.frames('cli_start'))==1
        hold.unlink();page.wait_for_function('window.ownerTakeover !== null')
        assert page.evaluate('ownerTakeover.status')>=400
        open_sdk(page,f,expect,uid)
        send(page,'broken-transport')
        checkpoint=f.root/'state/sdk-adapters/droid'/((f.uid.encode().hex())+'.json')
        wait(page,lambda:checkpoint.exists() and json.loads(checkpoint.read_text()).get('runtime_error') is not None)
        pid=f.frames('spawn')[0]['pid'];assert running_identity(pid)
        blocked=request(page,'term/takeover',{'uid':uid,'force':True});assert blocked['status']>=400,blocked
        assert len(f.frames('cli_start'))==1
        # Unreachable host: stop cannot become success and forget the old writer.
        hostkey=json.loads(checkpoint.read_text())['host_key'];hostdir=f.root/'state/sdkhost'/hostkey
        sockets=[p for p in hostdir.iterdir() if p.is_socket()];assert len(sockets)==1,sockets
        sock=sockets[0];hidden=sock.with_name('held-socket');sock.rename(hidden)
        try:
            result=request(page,'native-sdk/stop',{'uid':uid});assert result['status']>=400,result
            result=request(page,'term/takeover',{'uid':uid,'force':True});assert result['status']>=400,result
            assert running_identity(pid) and json.loads(checkpoint.read_text())['host_key']==hostkey
            assert len(f.frames('cli_start'))==1
        finally:hidden.rename(sock)
        # Restart while the surviving host's transport is broken. Reattachment
        # must keep ownership, not turn failed status into permission to launch.
        page.close();server.close()
        node_base=server.enter_context(f.server(BINARY,extra,preserve_sdkhosts=True))
        if not hub_mode:base=node_base
        page=browser.new_page(viewport={'width':390 if hub_mode else 1280,'height':900},color_scheme='dark' if hub_mode else 'light')
        page.set_default_timeout(20000);page.goto(base,wait_until='networkidle')
        card=page.locator(f'#side .item[data-uid="{uid}"]')
        dialog=page.locator('dialog.app-popup[open]')
        result=request(page,'term/takeover',{'uid':uid,'force':True});assert result['status']>=400,result
        assert running_identity(pid) and len(f.frames('spawn'))==1
        # Exercise the real menu switch: consent, confirmed stop, then resume.
        page.evaluate('refreshLive(true)');page.wait_for_function('uid => S.liveSdk.has(uid)',arg=uid)
        menu('start-cli');expect(dialog).to_contain_text('会先停止当前SDK模式')
        page.screenshot(path=str(shots/f'handoff-confirm-{hub_mode}.png'),full_page=True)
        confirm();cli_live()
        assert not running_identity(pid)
        assert len(f.frames('cli_start'))==2 and len(f.frames('spawn'))==1
        assert f.sid in f.frames('cli_start')[-1]['args']
        assert 'earlier Droid answer' in f.path.read_text()
        page.screenshot(path=str(shots/f'handoff-complete-{hub_mode}.png'),full_page=True)
        # Direct resume creation cannot bypass the same ownership gate.
        stop_cli();open_sdk(page,f,expect,uid)
        result=request(page,'term/create',{'source':'droid','cwd':str(f.cwd),'resume_uid':uid})
        assert result['status']>=400,result
        assert len(f.frames('cli_start'))==2

        # Reproduce a machine reboot: the host and child are gone, but the
        # checkpoint still points to a refused socket and an unfinished status.
        hostkey = json.loads(checkpoint.read_text())['host_key']
        hostdir = f.root / 'state/sdkhost' / hostkey
        status = hostdir / 'status.json'
        unfinished = status.read_text()
        assert json.loads(unfinished)['exit'] is None
        page.close()
        server.close()
        stop_private_sdkhosts(f.root)
        status.write_text(unfinished)
        boot_time = next(int(line.split()[1]) for line in Path('/proc/stat').read_text().splitlines()
                         if line.startswith('btime '))
        os.utime(status, (boot_time - 1, boot_time - 1))
        sock = hostdir / 'control.sock'
        sock.unlink(missing_ok=True)
        with socket.socket(socket.AF_UNIX) as stale:
            stale.bind(str(sock))

        node_base = server.enter_context(f.server(BINARY, extra, preserve_sdkhosts=True))
        if not hub_mode:
            base = node_base
        page = browser.new_page(viewport={'width': 390 if hub_mode else 1280, 'height': 900},
                                color_scheme='dark' if hub_mode else 'light')
        page.set_default_timeout(20000)
        page.goto(base, wait_until='networkidle')
        page.wait_for_function('uid => S.liveSdk.has(uid)', arg=uid)
        cleanup = page.locator('#session-cleanup')
        if not cleanup.is_visible():
            page.locator('#header-more-btn').click()
        cleanup.click()
        expect(page.locator('#session-cleanup-list')).to_contain_text('Droid isolated browser session')
        with page.expect_response(lambda r: r.url.endswith('/api/native-sdk/stop') and r.request.method == 'POST') as response:
            page.locator('#session-cleanup-start').click()
        stopped = response.value
        assert stopped.ok and stopped.json()['stopped'] is True, (stopped.status, stopped.json())
        expect(page.locator('#session-cleanup-close')).to_have_text('完成')
        expect(page.locator('#session-cleanup-status')).to_have_text('已停止 1/1，失败 0，未确认 0')
        page.screenshot(path=str(shots / f'cleanup-after-boot-{hub_mode}.png'), full_page=True)
        page.locator('#session-cleanup-close').click()
        assert json.loads(checkpoint.read_text())['host_key'] is None
        bindings = json.loads((f.root / 'state/native-sdk-bindings.json').read_text())
        assert all(row['uid'] != f.uid for row in bindings.values())
        assert json.loads(status.read_text())['exit'] is None and sock.is_socket()
        assert len(f.frames('spawn')) == 2 and 'earlier Droid answer' in f.path.read_text()
        print('PASS ownership', 'Hub' if hub_mode else 'node',flush=True)


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--screenshots',type=Path,default=Path(tempfile.gettempdir())/'sd-droid-ownership-shots')
    args=parser.parse_args();args.screenshots.mkdir(parents=True,exist_ok=True)
    for hub in (False,True):
        with tempfile.TemporaryDirectory(prefix='sd-droid-ownership-') as root:check(root,hub,args.screenshots)

if __name__=='__main__':main()
