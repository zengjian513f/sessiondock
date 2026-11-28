#!/usr/bin/env python3
"""Warm Agy native SDK entry: long Unicode appends and same-length replacement."""
import argparse
from pathlib import Path
import tempfile

from playwright.sync_api import expect, sync_playwright

from agy_sdk_browser import idle, select_sdk, send, watch
from history_fixtures import BINARY
from native_sdk_queue_fixtures import NativeQueueFixture


def exercise(page, base, fixture):
    page.goto(base, wait_until='domcontentloaded')
    uid = select_sdk(page)
    watch(page, uid)
    send(page, 'warm native append fixture')
    expect(page.locator('.sdk-live')).to_contain_text('Synthetic Agy reply: warm native append fixture')
    idle(page)
    pid = fixture.native_pid()

    page.evaluate("""() => {
      window.appendEdits = [];
      NativeSdkView.es.addEventListener('sdk', event => {
        const packet = JSON.parse(event.data);
        if (packet.type !== 'snapshot_delta') return;
        const rows = packet.raw?.fields?.find(([key]) => key === 'items')?.[1];
        if (rows?.kind !== 'array') return;
        for (const [, row] of rows.fields) {
          const body = row.fields?.find(([key]) => key === 'content')?.[1];
          if (body?.kind === 'text') appendEdits.push(body);
        }
      });
    }""")
    send(page, '__LONG_APPEND__')
    body = 'Agy e\u0301🙂 长正文 ' * 9000 + '长正文起点'
    state = """([body, part]) => NativeSdkView.raw.items.some(item =>
      item.role === 'assistant' && item.content === body &&
      (part === null || item.native?.usage?.output_tokens === part))"""
    page.wait_for_function(state, arg=[body, None])
    assert page.evaluate('NativeSdkView.running')
    gate = fixture.root / 'release/agy-append'
    appends = []
    for part in range(4):
        if part == 2:
            body = body.replace('🙂', '🙃', 1)
        else:
            chunk = f' 增量{part:02d}界🙂'
            appends.append({'kind': 'text', 'start': len(body.encode('utf-16-le')) // 2,
                            'delete': 0, 'text': chunk})
            body += chunk
        gate.write_text(str(part))
        page.wait_for_function(state, arg=[body, part])
    edits = page.evaluate("appendEdits.filter(e => e.text.startsWith(' 增量'))")
    assert edits == appends, edits
    gate.write_text('4')
    idle(page)
    expect(page.locator('.sdk-live')).to_contain_text('增量03界🙂')
    assert page.evaluate('body => NativeSdkView.raw.items.some(i => i.content === body && i.phase === "final")', body)
    assert fixture.inputs('__LONG_APPEND__') == ['__LONG_APPEND__']
    assert fixture.native_pid() == pid
    print(f'PASS Agy warm entry: {len(body.encode())} bytes, Unicode offsets, replacement, native metadata and same PID')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--binary', type=Path, default=BINARY)
    args = parser.parse_args()
    binary = args.binary.resolve(strict=True)
    with tempfile.TemporaryDirectory(prefix='agy-append-') as temporary:
        fixture = NativeQueueFixture(Path(temporary) / 'node', 'agy', binary, binary.with_name('ptyhost'))
        try:
            with fixture.server() as base, sync_playwright() as pw:
                browser = pw.chromium.launch(headless=True)
                page = browser.new_page(service_workers='block')
                page.set_default_timeout(25000)
                exercise(page, base, fixture)
                browser.close()
        finally:
            fixture.close()


if __name__ == '__main__':
    main()
