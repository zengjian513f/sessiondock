#!/usr/bin/env python3
"""Browser SEND from a new real Grok Unified CLI session, isolated GROK_HOME, grok-4.7 low only.

Operator-only (*_real): run directly or with run_validation --include-real.
Requires an existing Grok OIDC login, whose OIDC entries are copied into a
private home; never changes everyday defaults. The private home starts with
no native model cache, so the new-session picker must list the catalog Grok
announces after initialize. The model and effort are chosen in the picker as
a user would, and the suite checks what Grok itself recorded (turn model and
effort, an assistant reply in the native SQLite store), not only the PTY ACK.
"""
import argparse
import hashlib
import json
import os
import shutil
import tempfile
import time
from pathlib import Path
from unittest.mock import patch
from urllib.parse import urlsplit

from playwright.sync_api import expect, sync_playwright

from grok_unified_sdk_browser_real import EFFORT, MODEL, native_turn, private_environment
from history_fixtures import BINARY, Corpus, isolated_server
from private_hosts import private_hosts
from send_browser import initialize

PROMPT = 'Reply only OK. Do not use tools.'


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest() if path.exists() else None


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--binary', type=Path, default=BINARY)
    parser.add_argument('--grok', type=Path, default=shutil.which('grok'))
    args = parser.parse_args()
    binary = args.binary.resolve(strict=True)
    if not args.grok:
        parser.error('Grok Unified is required')
    grok = Path(args.grok).resolve(strict=True)
    real = Path(os.environ.get('GROK_HOME') or Path.home() / '.grok')
    config = real / 'config.toml'
    before = digest(config)
    try:
        with tempfile.TemporaryDirectory(prefix='sessiondock-grok-send-') as tmp, private_hosts(Path(tmp)):
            root = Path(tmp)
            native, env = private_environment(root, real)
            assert not (native / 'agent-host/models_cache.json').exists()
            launcher = root / 'launcher.json'
            launcher.write_text(json.dumps({'schema': 2,
                'host_binary': str(binary.with_name('ptyhost')), 'host_dir': str(root / 'host'),
                'adapters': [], 'profiles': [{'id': 'grok-cli-v1', 'source': 'grok',
                    'executable': str(grok), 'args': [], 'new_args': [],
                    'resume_args': ['--resume', '{sid}'], 'env': env}]}))
            launcher.chmod(0o600)
            options = {'headless': True}
            if os.environ.get('PLAYWRIGHT_CHROMIUM_EXECUTABLE'):
                options['executable_path'] = os.environ['PLAYWRIGHT_CHROMIUM_EXECUTABLE']
            # Launch Chromium before switching HOME to the private Grok home.
            with sync_playwright() as pw, patch.dict(os.environ, env, clear=True):
                browser = pw.chromium.launch(**options)
                initialize('--initialize-lifecycle', root / 'ledger', binary)
                server = isolated_server(Corpus(root), binary, host_dir=root / 'host', lifecycle_dir=root / 'ledger',
                    launcher_config=launcher, state_dir=root / 'state',
                    file_roots=(root / 'work',), file_write_roots=(root / 'work',),
                    extra_env={'SESSIONDOCK_GROK_ROOT': str(native / 'sessions'),
                               'SESSIONDOCK_GROK_ACTIVE': str(native / 'active_sessions.json')})
                with server as (base, _):
                    context = browser.new_context(service_workers='block')
                    # Grok starts in SDK mode by default; this suite covers the PTY composer.
                    context.add_init_script("localStorage.setItem('sessiondock.agentStartMode.grok', JSON.stringify('cli'))")
                    context.route('**/*', lambda route: route.continue_()
                                  if route.request.url.startswith(base + '/') else route.abort())
                    receipt = None
                    try:
                        page = context.new_page()
                        page.goto(base, wait_until='networkidle')
                        page.locator('#new-session').click()
                        page.locator('input[name="new-source"][value="grok"]').check()
                        page.locator('#new-cwd').fill(str(root / 'work'))
                        # Pick the cheap model and low effort in the picker as a user would.
                        page.locator('#new-model').click()
                        # A fresh home's initialize lists only the configured model; the rest
                        # of the catalog arrives in Grok's later models update.
                        page.wait_for_function("document.querySelectorAll('#new-model-options [data-model-option]').length > 1",
                                               timeout=60000)
                        page.locator(f'#new-model-options [data-model-option][title="{MODEL}"]').click(timeout=60000)
                        page.wait_for_function("effort => [...document.querySelectorAll('#new-effort option')]"
                                               ".some(o => o.value === effort && !o.disabled)", arg=EFFORT)
                        page.locator('#new-effort').select_option(EFFORT)
                        with page.expect_response(lambda r: urlsplit(r.url).path == '/api/term/create') as created:
                            page.locator('#new-session-go').click()
                        assert created.value.status == 200, created.value.text()
                        receipt = created.value.json()
                        page.wait_for_function('composerUid && !composerDraft().loading')
                        page.locator('#cinput').fill(PROMPT)
                        page.wait_for_function("composerDraft()?.inputStatus?.state === 'ready'", timeout=60000)
                        with page.expect_response(lambda r: urlsplit(r.url).path == '/api/session/conversation/send',
                                                  timeout=20000) as sent:
                            page.locator('#csend').click()
                        assert sent.value.status == 200, sent.value.text()
                        deadline = time.monotonic() + 120
                        actual = None
                        while time.monotonic() < deadline and not actual:
                            for db in (native / 'agent-host/sessions').glob('*/session.sqlite'):
                                actual = native_turn(db, 'OK')
                                if actual:
                                    break
                            page.wait_for_timeout(500)
                        assert actual == (MODEL, EFFORT), actual
                        page.reload(wait_until='networkidle')
                        page.wait_for_function('T.listLoaded')
                        page.locator('#side .item').first.click()
                        page.locator('#a-chat').click()
                        users = page.locator('#msgs .msg[data-role="user"]').filter(has_text=PROMPT)
                        expect(users).to_have_count(1, timeout=30000)
                        expect(page.locator('#msgs .msg[data-role="assistant"]').filter(has_text='OK').first).to_be_visible()
                        print(f'PASS real Grok Unified browser SEND: one user query, {MODEL} {EFFORT}, reply OK', flush=True)
                    finally:
                        if receipt:
                            context.request.post(base + '/api/term/kill', data={
                                'record_id': receipt['record_id'], 'instance_id': receipt['instance_id']})
                        context.close()
                        browser.close()
    finally:
        assert digest(config) == before, 'everyday Grok config changed during test'


if __name__ == '__main__':
    main()
