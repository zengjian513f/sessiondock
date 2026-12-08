#!/usr/bin/env python3
"""Render native Agy Mermaid fences in conversation and SDK history on node and Hub."""
import argparse
import json
import os
from pathlib import Path
import tempfile
from types import SimpleNamespace

from playwright.sync_api import expect, sync_playwright
from agy_sdk_fixtures import SID, TITLE
from history_fixtures import BINARY
from hub_fixtures import Hub
from node_auth_fixtures import TOKEN
from sdk_start_stop_fixtures import provider


HORIZONTAL = '''flowchart LR
    subgraph morning["09:31 盘前特征缓存"]
        input["1. 静态输入 [B, 61]（昨日日终统计、前五日特征和十一列早盘竞价）"] --> encode["LayerNorm(61) + Linear(61->48) + SiLU 激活，保留所有编码维度"]
        input --> GRU["时序状态 GRUCell(48, 32)"]
        input --> pool["池化 Conv1d(48,32)+MaxPool1d(4)+LayerNorm(32)+Linear(32,64)+SiLU+Linear(64,32)"]
        encode --> cache["缓存特征 [B, 32]"]
        GRU --> cache
        pool --> cache
    end
    subgraph trading["09:32 盘中预测"]
        window["当日窗口 [N, 29, 64] 含量价特征和盘口快照"] --> seed0["Seed 0 盘中主干"]
        window --> seed1["Seed 1 盘中主干"]
        window --> seed2["Seed 2 盘中主干"]
        seed0 --> pred["预测输出 [B, 3]"]
        seed1 --> pred
        seed2 --> pred
    end
    cache --> seed0 & seed1 & seed2'''
VERTICAL = '''flowchart TD
    price["价格序列 price [B, 4, 64]（开盘价、最高价、最低价和收盘价）"] --> conv["三层因果卷积 Conv1d(k=4, 24ch, replicate) + MaxPool1d(4)"]
    volume["成交量和盘口序列 volume [B, 25, 64]"] --> vconv["三层盘口卷积与池化"]
    conv --> join["通道拼接"]
    vconv --> join
    join --> mix["四个时间格子的特征卷积与聚合"]
    mix --> flat["展平为向量 [B, 256]"]
    flat --> residual["加上前五日编码的残差连接 [B, 256]"]
    residual --> features["拼接独立指标、静态缓存和当前编码"]
    features --> activation["九层前馈网络和非线性激活"]
    activation --> head["输出层映射到未来三个时间窗口"]
    head --> out["输出三头预测 [B, 3]（保留最后一项标签）"]'''
GROUPED = '''flowchart TD
    start["输入与缓存"] --> preparation
    subgraph preparation["阶段 0：准备并核对实验数据<br/>先核对现有记录"]
        source["核对静态统计与滚动特征"] --> cache["生成批次缓存"]
    end
    preparation --> branches
    subgraph branches["阶段 1：并行消融与验证 (8 GPU × 3 seed)<br/>对照基线和全部候选"]
        baseline["基线｜规范化输入<br/>核对逐日统计"]
        variant["候选｜含长序列特征<br/>记录推理耗时与质量"]
        control["对照组｜只保留原输入<br/>统一计算评估指标"]
    end
    baseline & variant & control --> result["汇总三组实验"]'''
INVALID = 'flowchart TD\n    input --> ['
BODY = (f'## 模型结构图\n\n盘前特征缓存。\n\n```mermaid\n{HORIZONTAL}\n```\n\n'
        f'## 原结构\n\n```mermaid\n{VERTICAL}\n```\n\n'
        f'## 不完整的定义\n\n```mermaid\n{INVALID}\n```\n\n'
        f'```text\n{VERTICAL}\n```\n\n'
        f'## 并行验证\n\n```mermaid\n{GROUPED}\n```')
ASSET = '**/vendor/mermaid/mermaid.tiny.js*'


def check_labels(diagram):
    # Text in the DOM can still be invisible when a foreignObject clips it.
    labels = diagram.locator('.node foreignObject').evaluate_all('''objects => objects.map(box => {
      const label = box.querySelector('.nodeLabel');
      const range = document.createRange();
      range.selectNodeContents(label);
      const frame = box.getBoundingClientRect();
      const rects = [...range.getClientRects()].filter(rect => rect.width && rect.height);
      return {
        text: label.textContent,
        lines: new Set(rects.map(rect => Math.round(rect.top))).size,
        contained: rects.every(rect => rect.left >= frame.left - 1 && rect.right <= frame.right + 1
                                   && rect.top >= frame.top - 1 && rect.bottom <= frame.bottom + 1),
      };
    })''')
    assert labels and all(label['contained'] for label in labels), labels
    assert any(label['lines'] >= 2 for label in labels), labels


def check_group_titles(diagram):
    groups, connector = diagram.evaluate('''svg => {
      const rect = el => el.getBoundingClientRect();
      const nodes = [...svg.querySelectorAll('.node .label-container')].map(rect);
      const bounds = {};
      const groups = [...svg.querySelectorAll('.cluster')].map(group => {
        const outline = rect(group.querySelector(':scope > rect'));
        const title = group.querySelector('.cluster-label');
        const box = rect(title);
        const children = nodes.filter(node => node.top >= outline.top && node.bottom <= outline.bottom
          && node.left >= outline.left && node.right <= outline.right);
        const id = title.textContent.startsWith('阶段 0') ? 'source' : 'target';
        bounds[id] = outline;
        return {text: title.textContent, children: children.length,
          topInset: box.top - outline.top, gap: Math.min(...children.map(node => node.top)) - box.bottom};
      });
      const path = svg.querySelector('path[id*="-L_preparation_branches_"]');
      const matrix = path.getScreenCTM();
      const start = path.getPointAtLength(0).matrixTransform(matrix);
      const end = path.getPointAtLength(path.getTotalLength()).matrixTransform(matrix);
      return [groups, {height: end.y - start.y,
        startGap: Math.abs(start.y - bounds.source.bottom), endGap: bounds.target.top - end.y}];
    }''')
    assert len(groups) == 2, groups
    assert all(group['children'] >= 2 and group['topInset'] > 0 and group['gap'] > 2 for group in groups), groups
    assert connector['height'] > 4 and connector['startGap'] < 2 and 0 <= connector['endGap'] < 8, connector


def drag_diagram(page, preview, dx, dy, touch=None):
    bounds = preview.bounding_box()
    x, y = bounds['x'] + bounds['width'] / 2, bounds['y'] + bounds['height'] / 2
    if touch:
        for action, points in (('touchStart', [{'x': x, 'y': y}]),
                               ('touchMove', [{'x': x + dx, 'y': y + dy}]), ('touchEnd', [])):
            touch.send('Input.dispatchTouchEvent', {'type': action, 'touchPoints': points})
        return
    page.mouse.move(x, y)
    page.mouse.down()
    page.mouse.move(x + dx, y + dy, steps=5)
    page.mouse.up()


def check(page, base, label, width, theme, screenshots):
    errors = []
    page.on('pageerror', lambda error: errors.append(str(error)))
    page.goto(base, wait_until='domcontentloaded')
    expect(page.locator('html')).to_have_attribute('data-theme', theme)
    page.locator('#side .item').filter(has_text=TITLE).click()
    cdp = page.context.new_cdp_session(page)
    for view, selector in (('chat', '#msgs'), ('sdk', '.sdk-history')):
        page.locator('#a-' + view).click()
        messages = page.locator(selector)
        scrollbox = page.locator('#msgs' if view == 'chat' else '.sdk-msgs')
        horizontal, vertical, invalid = (messages.locator('sd-mermaid').nth(i) for i in range(3))
        expect(horizontal).to_be_visible()
        # Scroll up like a reader to leave the initial follow-to-bottom state.
        scrollbox.hover(position={'x': 4, 'y': 100})
        page.mouse.wheel(0, -2000)
        expect(horizontal).to_be_in_viewport()
        diagram = horizontal.frame_locator('iframe').locator('svg').first
        expect(diagram).to_be_visible()
        expect(diagram).to_contain_text('缓存特征')
        expect(diagram).to_contain_text('1. 静态输入')
        expect(diagram).not_to_contain_text('Unsupported markdown: list')
        expect(diagram).to_contain_text('Linear(61->48)')
        assert diagram.locator('.cluster').count() == 2
        check_labels(diagram)
        assert diagram.evaluate('el => getComputedStyle(el.ownerDocument.documentElement).backgroundColor') == (
            horizontal.evaluate('el => getComputedStyle(el).backgroundColor'))
        preview = horizontal.locator('.mermaid-preview')
        reset = horizontal.get_by_role('button', name='恢复阅读大小')
        default_size = reset.inner_text()
        assert int(default_size.rstrip('%')) >= 90
        chart_width, message_width = horizontal.evaluate("el => [el.clientWidth, el.closest('.msgs').clientWidth]")
        assert chart_width >= message_width - 72, (chart_width, message_width)
        if width == 390:
            assert preview.evaluate('el => el.scrollTop > 0 && el.scrollLeft === 0')
        if screenshots:
            page.screenshot(path=str(screenshots / f'{label}-{view}-{width}-{theme}.png'))
        horizontal.get_by_role('button', name='整图', exact=True).click()
        assert preview.evaluate('el => el.scrollWidth === el.clientWidth && el.scrollHeight === el.clientHeight')
        reset.click()
        expect(reset).to_have_text(default_size)
        zoom_in = horizontal.get_by_role('button', name='放大图表')
        for step in range(1, 5):
            zoom_in.click()
            expect(reset).to_have_text(f'{int(default_size.rstrip("%")) + 10 * step}%')
        assert preview.evaluate('el => el.scrollWidth > el.clientWidth')
        pan = horizontal.get_by_role('button', name='拖动')
        expect(pan).to_have_attribute('aria-pressed', 'false')
        pan.click()
        expect(pan).to_have_attribute('aria-pressed', 'true')
        preview.scroll_into_view_if_needed()
        before = preview.evaluate('el => el.scrollLeft')
        conversation = scrollbox.evaluate('el => el.scrollTop')
        drag_diagram(page, preview, -84, 0)
        assert preview.evaluate('el => el.scrollLeft') > before
        assert scrollbox.evaluate('el => el.scrollTop') == conversation
        if screenshots and ((width == 390 and theme == 'dark') or (width == 1920 and theme == 'light')):
            page.screenshot(path=str(screenshots / f'{label}-{view}-{width}-{theme}-drag.png'))
        if width == 390:
            before = preview.evaluate('el => el.scrollLeft')
            drag_diagram(page, preview, 60, 0, touch=cdp)
            assert preview.evaluate('el => el.scrollLeft') < before
            assert scrollbox.evaluate('el => el.scrollTop') == conversation
        pan.click()
        expect(pan).to_have_attribute('aria-pressed', 'false')
        preview.hover(position={'x': 40, 'y': 35})
        before = preview.evaluate('el => el.scrollLeft')
        page.mouse.wheel(-200, 0)
        page.wait_for_function('([el, left]) => el.scrollLeft < left', arg=[preview.element_handle(), before])
        horizontal.get_by_role('button', name='缩小图表').click()
        expect(reset).to_have_text(f'{int(default_size.rstrip("%")) + 30}%')
        horizontal.get_by_role('button', name='整图', exact=True).click()
        assert preview.evaluate('el => el.scrollLeft === 0 && el.scrollTop === 0')
        reset.click()
        horizontal.get_by_role('button', name='源码', exact=True).click()
        expect(preview).to_be_hidden()
        code = horizontal.locator('code')
        expect(code).to_be_visible()
        assert code.text_content() == HORIZONTAL
        horizontal.get_by_role('button', name='图形', exact=True).click()
        expect(diagram).to_be_visible()
        vertical.scroll_into_view_if_needed()
        frame = vertical.frame_locator('iframe')
        svg = frame.locator('svg').first
        expect(svg).to_be_visible()
        check_labels(svg)
        assert int(vertical.locator('[data-reset]').inner_text().rstrip('%')) >= 90
        modal_open = vertical.get_by_role('button', name='放大查看')
        modal_open.click()
        dialog = page.get_by_role('dialog', name='Mermaid 图表')
        expect(dialog.frame_locator('iframe').get_by_text('输出三头预测', exact=False)).to_be_visible()
        dialog_preview = dialog.locator('.mermaid-preview')
        dialog_pan = dialog.get_by_role('button', name='拖动')
        for _ in range(4):
            dialog.get_by_role('button', name='放大图表').click()
        dialog_pan.click()
        before = dialog_preview.evaluate('el => el.scrollTop')
        drag_diagram(page, dialog_preview, 0, -124)
        assert dialog_preview.evaluate('el => el.scrollTop') > before
        if screenshots and width == 390 and theme == 'dark':
            page.screenshot(path=str(screenshots / f'{label}-{view}-{width}-{theme}-expanded-drag.png'))
        dialog_pan.click()
        dialog.get_by_role('button', name='整图', exact=True).click()
        assert dialog_preview.evaluate('el => el.scrollHeight === el.clientHeight')
        if screenshots:
            page.screenshot(path=str(screenshots / f'{label}-{view}-{width}-{theme}-expanded.png'))
        page.keyboard.press('Escape')
        expect(dialog).to_have_count(0)
        expect(modal_open).to_be_focused()
        text_mode = vertical.get_by_role('button', name='拖动')
        text_mode.click()
        text_mode.click()
        label_text = frame.locator('foreignObject p').filter(has_text='通道拼接')
        expect(label_text).to_be_visible()
        bounds = label_text.evaluate('text => text.getBoundingClientRect().toJSON()')
        frame_bounds = vertical.locator('iframe').bounding_box()
        x = frame_bounds['x'] + bounds['x']
        y = frame_bounds['y'] + bounds['y'] + bounds['height'] / 2
        # Chromium's native input dispatch keeps the selection drag inside the
        # sandboxed frame instead of using Playwright's cross-frame DnD interception.
        for action, delta, buttons in (('mousePressed', .5, 1),
                                        ('mouseMoved', bounds['width'] - .5, 1),
                                        ('mouseReleased', bounds['width'] - .5, 0)):
            cdp.send('Input.dispatchMouseEvent', {
                'type': action, 'x': x + delta, 'y': y, 'button': 'left',
                'buttons': buttons, 'clickCount': 1,
            })
        assert '通道拼接' in label_text.evaluate('el => el.ownerDocument.getSelection().toString()')
        invalid.scroll_into_view_if_needed()
        expect(invalid.get_by_role('status')).to_have_text('Mermaid 源码')
        expect(invalid.locator('code')).to_be_visible()
        expect(invalid.locator('iframe')).to_have_count(0)
        assert invalid.locator('code').text_content() == INVALID
        expect(messages.locator('pre > code[data-code-lang="text"]')).to_contain_text('通道拼接')
        grouped = messages.locator('sd-mermaid').last
        grouped.scroll_into_view_if_needed()
        group_svg = grouped.frame_locator('iframe').locator('svg').first
        expect(group_svg).to_contain_text('对照基线和全部候选')
        check_group_titles(group_svg)
        grouped.get_by_role('button', name='放大查看').click()
        dialog.get_by_role('button', name='整图').click()
        check_group_titles(dialog.frame_locator('iframe').locator('svg').first)
        if screenshots:
            page.screenshot(path=str(screenshots / f'{label}-{view}-{width}-{theme}-groups.png'))
        page.keyboard.press('Escape')
        expect(dialog).to_have_count(0)
    assert not errors, errors
    print(f'PASS Mermaid {label} {width}/{theme}: group titles, Agy conversation and SDK history, fit, zoom, pan, text selection', flush=True)


def check_fallback_and_search(browser, base, screenshots):
    page = browser.new_page(viewport={'width': 1280, 'height': 900}, color_scheme='dark')
    try:
        requests = []
        page.on('request', lambda request: requests.append(request.url))
        page.goto(base)
        expect(page.locator('#side .item').filter(has_text=TITLE)).to_be_visible()
        assert not any('/vendor/mermaid/' in url for url in requests)
        page.route(ASSET, lambda route: route.abort())
        with page.expect_event('requestfailed', predicate=lambda request: '/vendor/mermaid/' in request.url):
            page.locator('#side .item').filter(has_text=TITLE).click()
            page.locator('#a-chat').click()
        chart = page.locator('#msgs sd-mermaid').first
        chart.scroll_into_view_if_needed()
        expect(chart.locator('code')).to_be_visible()
        assert chart.locator('code').text_content() == HORIZONTAL
        if screenshots:
            page.screenshot(path=str(screenshots / 'node-chat-1280-dark-fallback.png'))
        page.unroute(ASSET)
        page.reload()
        page.locator('#a-chat').click()
        chart.scroll_into_view_if_needed()
        expect(chart.frame_locator('iframe').locator('svg').first).to_be_visible()
        page.locator('#q').fill('GRUCell')
        page.locator('#q').press('Enter')
        expect(chart.locator('mark')).to_have_text('GRUCell', ignore_case=True)
        expect(chart.locator('mark')).to_be_visible()
        chart.get_by_role('button', name='图形', exact=True).click()
        expect(chart.locator('iframe')).to_be_visible()
        page.locator('#q').press('Escape')
        expect(chart.locator('iframe')).to_be_visible()
        # Closing search can leave the chart offscreen. Bring it back into
        # view so the lazy renderer can repaint it for the current theme.
        chart.scroll_into_view_if_needed()
        expect(chart).to_be_in_viewport()
        page.emulate_media(color_scheme='light')
        expect(page.locator('html')).to_have_attribute('data-theme', 'light')
        frame_html = chart.frame_locator('iframe').locator('html')
        expect(frame_html).to_have_css('color-scheme', 'light')
        expect(frame_html).to_have_css('background-color', chart.evaluate('el => getComputedStyle(el).backgroundColor'))
    finally:
        page.close()
    print('PASS Mermaid lazy loading, asset failure, reload, search and theme switch', flush=True)


def check_scroll_stability(browser, base, screenshots):
    page = browser.new_page(viewport={'width': 1280, 'height': 680}, color_scheme='dark')
    try:
        held = []
        page.route(ASSET, lambda route: held.append(route))
        page.goto(base)
        with page.expect_request(ASSET):
            page.locator('#side .item').filter(has_text=TITLE).click()
            page.locator('#a-chat').click()
        box = page.locator('#msgs')
        first = box.locator('sd-mermaid').first
        expect(first.get_by_role('status')).to_have_text('正在绘制图表…')
        box.hover(position={'x': 4, 'y': 100})
        page.mouse.wheel(0, -2000)
        page.wait_for_function('el => el.scrollTop === 0', arg=box.element_handle())
        page.mouse.wheel(0, 180)
        page.wait_for_function('el => el.scrollTop >= 170', arg=box.element_handle())
        position = '''box => [
          box.scrollTop, box.scrollHeight,
          ...Array.from(box.querySelectorAll('sd-mermaid'), el => [el.offsetHeight, el.getBoundingClientRect().top]),
        ]'''
        before = box.evaluate(position)
        if screenshots:
            page.screenshot(path=str(screenshots / 'scroll-before.png'))
        for route in held:
            route.continue_()
        expect(first.frame_locator('iframe').locator('svg').first).to_be_visible()
        expect(box.locator('sd-mermaid[data-ready]')).to_have_count(2)
        assert box.evaluate(position) == before
        first.get_by_role('button', name='放大图表').click()
        assert box.evaluate(position) == before
        if screenshots:
            page.screenshot(path=str(screenshots / 'scroll-after.png'))
    finally:
        page.close()
    print('PASS Mermaid reserves its size before loading and preserves the conversation scroll position', flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--screenshots', type=Path)
    args = parser.parse_args()
    if args.screenshots:
        args.screenshots.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix='sd-mermaid-') as temporary, sync_playwright() as pw:
        root = Path(temporary)
        options = {'headless': True}
        if executable := os.environ.get('PLAYWRIGHT_CHROMIUM_EXECUTABLE'):
            options['executable_path'] = executable
        browser = pw.chromium.launch(**options)
        with provider('agy', root, BINARY) as (base, peer, env):
            transcript = peer.native / 'brain' / SID / '.system_generated/logs/transcript_full.jsonl'
            user, assistant = map(json.loads, transcript.read_text().splitlines())
            assistant['content'] = BODY
            transcript.write_text('\n'.join(json.dumps(row, ensure_ascii=False) for row in (user, assistant)) + '\n')
            hubroot = root / 'hub'
            hubroot.mkdir()
            node_port = int(env['SESSIONDOCK_NODE_BIND'].rsplit(':', 1)[1])
            hub = Hub(BINARY.with_name('sessiondock-hub'), hubroot,
                      [SimpleNamespace(name='MermaidNode', token=TOKEN, port=node_port)])
            hub.start()
            try:
                for endpoint, label in ((base, 'node'), (f'http://127.0.0.1:{hub.port}', 'hub')):
                    for width in (1920, 390):
                        for theme in ('light', 'dark'):
                            page = browser.new_page(viewport={'width': width, 'height': 900}, color_scheme=theme,
                                                    has_touch=(width == 390))
                            try:
                                check(page, endpoint, label, width, theme, args.screenshots)
                            finally:
                                page.close()
                check_fallback_and_search(browser, base, args.screenshots)
                check_scroll_stability(browser, base, args.screenshots)
            finally:
                hub.stop()
                browser.close()


if __name__ == '__main__':
    main()
