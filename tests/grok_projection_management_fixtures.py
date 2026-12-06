"""Exercise file-management boundaries on the Grok dual-layout Chromium fixture."""
import json
from pathlib import Path
import subprocess

from playwright.sync_api import expect


def check_projection_management(page, base, unified_uid, legacy_uid, binary):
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
    preview = subprocess.run([str(binary.resolve()), '--hub', base, 'delete', unified_uid],
                             capture_output=True, text=True, timeout=10)
    assert preview.returncode != 0 and 'grok_unified_read_only' in preview.stderr, preview
    readonly = tree(unified_uid)
    assert readonly['selectable'] is False and 'Grok Unified' in readonly['disabled_reason'], readonly
    assert tree(legacy_uid)['selectable'] is True
    rejected(post('session/clone/plan', {'uid':unified_uid, 'target_node':'c' * 32,
                                         'mode':'move','selected_uids':[unified_uid]}), 'grok_unified_read_only')
    rejected(post('session/tree/plan', {'uid':unified_uid}), 'tree_incomplete')
    legacy_plan = post('session/tree/plan', {'uid':legacy_uid})
    assert legacy_plan.ok and legacy_plan.json()['file_count'] > 0, legacy_plan.text()
    rejected(api.delete(base + '/api/session/' + unified_uid + '?force=1'), 'grok_unified_read_only')
    result = post('sessions/delete', {'uids':[unified_uid], 'force':True}).json()
    assert not result['deleted'] and result['errors'][0]['code'] == 'grok_unified_read_only', result

    # Retained manifests predate a node's current projection-root configuration.
    # Verify that a restore rechecks even an absent destination, then restore
    # the genuine private legacy entry as normal.
    deleted = api.delete(base + '/api/session/' + legacy_uid + '?force=1')
    assert deleted.ok, deleted.text()
    listing = api.get(base + '/api/trash').json()
    item = next(row for row in listing['items'] if row['uid'] == legacy_uid)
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
    print('PASS file management rejects Unified projection and stale restore, legacy trash/restore still works',
          flush=True)
