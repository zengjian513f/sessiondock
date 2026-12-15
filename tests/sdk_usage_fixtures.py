"""Browser interactions for always-visible SDK usage and optional details."""
import json
import re
import time
from playwright.sync_api import expect


def assert_reset_countdown(page, node, end):
    """Exercise local time updates on an already opened user-facing surface."""
    for remaining, label in ((3*86400+3*3600+38*60, '3d 03:38'),
                             (3*3600+38*60, '03:38'), (86400, '1d 00:00'),
                             (59, '00:00'), (0, '已到期'), (-60, '已到期')):
        page.clock.set_fixed_time(end-remaining)
        expect(node).to_have_attribute('title', re.compile('重置剩余 ' + re.escape(label)))
        if node.get_attribute('aria-description') is not None:
            expect(node).to_have_attribute('aria-description', re.compile('重置剩余 ' + re.escape(label)))
    page.clock.set_fixed_time(time.time())


def assert_inline_usage(page):
    # Footer layout settles after asynchronous model/settings paints.
    page.evaluate('new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)))')
    gauges = page.locator('.sdk-pane .sdk-status-row > .sdk-gauges')
    expect(gauges).to_be_visible()
    expect(page.locator('.sdk-pane .sdk-status-row > #sdk-usage-toggle')).to_be_hidden()
    assert_single_status_row(page.locator('.sdk-pane .sdk-status-row'))


def assert_single_status_row(row):
    geometry = row.evaluate("""row => {
      const bounds = row.getBoundingClientRect();
      const visible = [...row.children].filter(n => !n.hasAttribute('popover') && n.getClientRects().length);
      return {overflow:row.scrollWidth-row.clientWidth, top:bounds.top, bottom:bounds.bottom,
        children:visible.map(n => {const r=n.getBoundingClientRect();return {top:r.top,bottom:r.bottom,left:r.left,right:r.right};}),
        status:row.querySelector('.sdk-status').textContent};
    }""")
    assert geometry['overflow'] <= 1, geometry
    assert len(geometry['status']) <= 6, geometry
    for child in geometry['children']:
        assert child['top'] >= geometry['top'] - 1 and child['bottom'] <= geometry['bottom'] + 1, geometry
    gauges = row.locator(':scope > .sdk-gauges')
    assert gauges.bounding_box()['width'] > 0
    if gauges.evaluate('e => e.scrollWidth <= e.clientWidth + 1'):
        alignment = gauges.evaluate('''e => {
          const last = [...e.children].filter(n => !n.hidden).at(-1);
          return last ? e.getBoundingClientRect().right - last.getBoundingClientRect().right : 0;
        }''')
        assert abs(alignment) <= 2, ('usage must align right', alignment)
    model = row.locator('.sdk-pickers > .sdk-model:visible')
    if model.count():
        assert gauges.bounding_box()['x'] + gauges.bounding_box()['width'] <= model.bounding_box()['x'] + 1, 'usage must stay left of model'
    # Large quota sets scroll inside their single line; controls yield first.
    if gauges.evaluate('e => e.scrollWidth > e.clientWidth + 1'):
        assert row.locator('.sdk-pickers > label').count() == 0


def reveal(page, selector):
    """Open ⋯ only when the control did not fit in the footer."""
    control = page.locator(selector)
    if not control.is_visible():
        page.locator('#sdk-more').click()
    expect(control).to_be_visible()
    return control


def select_sdk_model(page, model):
    page.evaluate('new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)))')
    reveal(page, '#sdk-model-pick').click()
    page.locator(f'#sdk-model-options [role="option"][title={json.dumps(model)}]').click()


def refresh_native_sdk_models(page, screenshot=None):
    reveal(page, '#sdk-model-pick').click()
    menu = page.locator('#sdk-model-menu')
    with page.expect_request('**/api/native-sdk/models') as request:
        menu.get_by_role('button', name='刷新模型列表').click()
    assert request.value.post_data_json['refresh'] is True
    expect(menu.get_by_role('status')).to_have_text('已刷新')
    page.wait_for_function('''() => {
        const trigger = document.querySelector('#sdk-model-pick').getBoundingClientRect();
        const menu = document.querySelector('#sdk-model-menu').getBoundingClientRect();
        const anchor = trigger.left + trigger.width / 2;
        return trigger.width > 0 && menu.left <= anchor && menu.right >= anchor;
    }''')
    if screenshot:
        page.screenshot(path=screenshot)
    menu.get_by_role('button', name='刷新模型列表').press('Escape')


def close_more(page):
    if page.locator('#sdk-more-menu').is_visible():
        page.keyboard.press('Escape')
        expect(page.locator('#sdk-more-menu')).to_be_hidden()


def assert_usage_outside_menu(page):
    """Native SDK ⋯ only collects controls that do not fit; usage stays in the footer."""
    assert_inline_usage(page)
    pane = page.locator('.native-sdk-pane')
    expect(pane.locator('#sdk-more-menu .sdk-inline-usage')).to_have_count(0)
    expect(pane.locator('#native-usage-refresh')).to_have_count(0)
    gauges = pane.locator('.sdk-status-row > .sdk-gauges')
    assert gauges.get_attribute('title'), 'usage details must remain in the footer description'


def refresh_usage(page):
    """Use the visible composer; refreshing must not wait before clearing input."""
    page.keyboard.press('Escape')
    page.locator('#sdk-input').fill('/usage')
    page.locator('#sdk-send').click()
    expect(page.locator('#sdk-input')).to_have_value('')
