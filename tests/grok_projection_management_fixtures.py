"""Exercise file-management boundaries on the Grok dual-layout Chromium fixture."""
import json
from pathlib import Path
import subprocess

from playwright.sync_api import expect
from trash_browser import click_delete


def check_projection_management(page, base, unified_uid, legacy_uid, native, binary, screenshots):
    api = page.context.request

    def post(endpoint, data):
        return api.post(base + '/api/' + endpoint, data=data)

    def tree(uid):
        response = post('session/transfer/tree', {'uid': uid})
        assert response.ok, (response.status, response.text())
        return next(row for row in response.json()['sessions'] if row['uid'] == uid)

    def rejected(response, code):
        assert response.status == 409, (response.status, response.text())
        result = response.json()
        assert result['code'] == code and 'Grok Unified' in str(result), result

    page.locator(f'#side .item[data-uid="{unified_uid}"]').click()
    rows = api.get(base + '/api/sessions?force=1').json()['sessions']
    original = next(row for row in rows if row['uid'] == unified_uid)
    assert original['grok_unified'] is True
    readonly = tree(unified_uid)
    assert readonly['selectable'] is False and 'Grok Unified' in readonly['disabled_reason'], readonly
    assert tree(legacy_uid)['selectable'] is True
    rejected(post('session/clone/plan', {'uid':unified_uid, 'target_node':'c' * 32,
                                         'mode':'move','selected_uids':[unified_uid]}), 'grok_unified_read_only')
    rejected(post('session/tree/plan', {'uid':unified_uid}), 'tree_incomplete')
    legacy_plan = post('session/tree/plan', {'uid':legacy_uid})
    assert legacy_plan.ok and legacy_plan.json()['file_count'] > 0, legacy_plan.text()

    def screenshot(name):
        if screenshots:
            page.screenshot(path=str(screenshots / f'grok-trash-{name}.png'), full_page=True)

    card = page.locator(f'#side .item[data-uid="{unified_uid}"]')
    confirm = page.locator('dialog.app-popup[open]')
    click_delete(page, narrow=False)
    expect(confirm).to_contain_text('服务端回收站')
    screenshot('confirm-desktop-light')
    confirm.get_by_role('button', name='取消', exact=True).click()
    assert (native / 'session.sqlite').exists()
    click_delete(page, narrow=False)
    confirm.get_by_role('button', name='确定', exact=True).click()
    expect(page.locator('#detail')).to_contain_text('已移入回收站')
    expect(card).to_have_count(0)
    assert not native.exists() and not Path(original['path']).exists()
    assert not any(row['uid'] == unified_uid for row in api.get(base + '/api/sessions?force=1').json()['sessions'])
    listing = api.get(base + '/api/trash').json()
    item = next(row for row in listing['items'] if row['uid'] == unified_uid)
    assert item['restorable'] and item['origin'] == str(native), item
    packed, = (Path(listing['dir']) / item['id'] / 'files').iterdir()
    assert (packed / 'session.sqlite').is_file() and (packed / 'meta.json').is_file()
    assert (packed / 'grok-session-model').read_text() == 'fake-grok'
    page.locator('#detail-open-trash').click()
    row = page.locator(f'.trash-item[data-id="{item["id"]}"]')
    expect(row).to_be_visible()
    screenshot('entry-desktop-light')
    row.get_by_role('button', name='恢复', exact=True).click()
    expect(page.locator('#trash-note')).to_contain_text('已恢复')
    page.locator('#trash-done').click()
    expect(card).to_have_count(1)
    assert (native / 'session.sqlite').exists()

    preview = subprocess.run([str(binary.resolve()), '--hub', base, '--json', 'delete', unified_uid],
                             capture_output=True, text=True, timeout=10)
    assert preview.returncode == 0 and json.loads(preview.stdout)['effect'] == 'trash', preview

    # Batch uses the same native directory plan even when mixed with legacy.
    card.click(button='right')
    page.locator('#item-menu [data-act="pick"]').click()
    page.locator(f'#side .item[data-uid="{legacy_uid}"] .t').click()
    card.click(button='right')
    page.locator('#side-pick-delete').click()
    expect(confirm).to_contain_text('选中的 2 个会话')
    confirm.get_by_role('button', name='确定', exact=True).click()
    expect(card).to_have_count(0)
    listing = api.get(base + '/api/trash').json()
    entries = {row['uid']: row for row in listing['items']}
    assert set(entries) == {unified_uid, legacy_uid}, entries
    assert post('trash/restore', {'id': entries[unified_uid]['id']}).ok
    expect(card).to_have_count(1)

    # Retained manifests predate a node's current projection-root configuration.
    # Verify that a restore rechecks even an absent destination, then restore
    # the genuine private legacy entry as normal.
    item = entries[legacy_uid]
    manifest = Path(listing['dir']) / item['id'] / 'manifest.json'
    backup = manifest.read_bytes()
    data = json.loads(backup)
    outside_catalog = Path(original['path']).parent / 'synthetic-old-restore-target'
    assert not outside_catalog.exists()
    data['origin'] = str(outside_catalog)
    for member in data['files']:
        member['origin'] = str(outside_catalog)
    try:
        manifest.write_text(json.dumps(data))
        retained = next(row for row in api.get(base + '/api/trash').json()['items'] if row['id'] == item['id'])
        assert not retained['restorable'] and retained['reason_code'] == 'grok_unified_read_only', retained
        rejected(post('trash/restore', {'id':item['id']}), 'grok_unified_read_only')
        rejected(post('trash/purge', {'id':item['id']}), 'grok_unified_read_only')
        assert not outside_catalog.exists()
    finally:
        manifest.write_bytes(backup)
    restored = post('trash/restore', {'id':item['id']})
    assert restored.ok, restored.text()
    page.reload(wait_until='domcontentloaded')
    expect(page.locator(f'#side .item[data-uid="{unified_uid}"]')).to_have_count(1)
    expect(page.locator(f'#side .item[data-uid="{legacy_uid}"]')).to_have_count(1)
    print('PASS Grok Unified single and mixed-batch trash, restore of the same UID, and projection write protection',
          flush=True)
