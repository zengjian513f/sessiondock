// Console terminal interface over the grid model/renderer/input modules.
// The constructor does not touch `document`; `open` creates the canvas and
// helper textarea. Incoming `write` data is newline-delimited JSON text.

import {GridModel} from './model.js?v=__SESSIONDOCK_ASSET_VERSION__';
import {GridRenderer, THEMES, isLightBackground} from './render.js?v=__SESSIONDOCK_ASSET_VERSION__';
import {InputEncoder, KeyCapture} from './input.js?v=__SESSIONDOCK_ASSET_VERSION__';
import {segmentText} from './wire.js?v=__SESSIONDOCK_ASSET_VERSION__';

const DEFAULT_COLS = 80;
const DEFAULT_ROWS = 24;
const BLINK_MS = 530;
const WHEEL_LINES = 3;
const SCROLLBAR_WIDTH = 12;
/// 宽度变化后后台重排回滚区，每片最多占主线程这么久；视口上下各留这么多屏
/// 立即重排，滚动到别处时再按需补上。
const REFLOW_SLICE_MS = 8;
const REFLOW_MARGIN_SCREENS = 2;
let nextCanvasId = 0;

const ANSI_NAMES = ['black', 'red', 'green', 'yellow', 'blue', 'magenta', 'cyan', 'white'];
const BRIGHT_NAMES = [
  'brightBlack', 'brightRed', 'brightGreen', 'brightYellow',
  'brightBlue', 'brightMagenta', 'brightCyan', 'brightWhite',
];

function addListener(list, fn) {
  if (typeof fn !== 'function') return {dispose() {}};
  list.push(fn);
  return {
    dispose() {
      const i = list.indexOf(fn);
      if (i >= 0) list.splice(i, 1);
    },
  };
}

function emit(list, value) {
  if (!list.length) return;
  for (const fn of list.slice()) fn(value);
}

function mapTheme(theme) {
  const dark = THEMES.dark;
  const palette = Array.from(dark.palette);
  if (typeof theme === 'string' && THEMES[theme]) {
    const named = THEMES[theme];
    return {
      background: named.background,
      foreground: named.foreground,
      cursor: named.cursor,
      selection: named.selection,
      palette: Array.from(named.palette),
    };
  }
  if (!theme || typeof theme !== 'object') {
    return {
      background: dark.background,
      foreground: dark.foreground,
      cursor: dark.cursor,
      selection: dark.selection,
      palette,
    };
  }
  for (let i = 0; i < 8; i++) {
    if (typeof theme[ANSI_NAMES[i]] === 'string') palette[i] = theme[ANSI_NAMES[i]];
    if (typeof theme[BRIGHT_NAMES[i]] === 'string') palette[i + 8] = theme[BRIGHT_NAMES[i]];
  }
  return {
    background: theme.background || dark.background,
    foreground: theme.foreground || dark.foreground,
    cursor: theme.cursor || dark.cursor,
    selection: theme.selectionBackground || theme.selection || dark.selection,
    palette,
    light: isLightBackground(theme.background || dark.background),
  };
}

function decodeChunk(decoder, data) {
  if (data instanceof Uint8Array) return decoder.decode(data, {stream: true});
  if (data instanceof ArrayBuffer) return decoder.decode(new Uint8Array(data), {stream: true});
  if (ArrayBuffer.isView(data)) {
    return decoder.decode(
      new Uint8Array(data.buffer, data.byteOffset, data.byteLength),
      {stream: true},
    );
  }
  if (data == null) return '';
  return String(data);
}

function isWordChar(text) {
  if (!text) return false;
  const ch = text[0];
  if (ch === '_') return true;
  if (ch >= '0' && ch <= '9') return true;
  if ((ch >= 'A' && ch <= 'Z') || (ch >= 'a' && ch <= 'z')) return true;
  return ch.charCodeAt(0) > 127;
}

function mouseTrackingMode(mouse) {
  if (mouse === 'none') return 'none';
  if (mouse === 'press_release') return 'vt200';
  if (mouse === 'button_motion') return 'drag';
  return 'any';
}

export function proposeGridDimensions(term, containerWidthCss, containerHeightCss) {
  const renderer = term.renderer;
  renderer.measure();
  const cw = renderer.cellWidth > 0 ? renderer.cellWidth : 1;
  const ch = renderer.cellHeight > 0 ? renderer.cellHeight : 1;
  const boxW = Math.max(0, (Number(containerWidthCss) || 0) - SCROLLBAR_WIDTH);
  const boxH = Math.max(0, Number(containerHeightCss) || 0);
  return {
    cols: Math.max(2, Math.floor(boxW / cw)),
    rows: Math.max(1, Math.floor(boxH / ch)),
  };
}

export class GridTerm {
  constructor({
    fontFamily,
    fontSize,
    theme,
    scrollback = 100000,
    cursorBlink = true,
    onDiagnostic = null,
  } = {}) {
    this._cols = DEFAULT_COLS;
    this._rows = DEFAULT_ROWS;
    this._scrollback = scrollback;
    this._cursorBlink = cursorBlink !== false;
    this._xtermTheme = theme;
    this._onDiagnostic = onDiagnostic;
    this._firstSnapshot = false;
    this._firstPaint = false;
    this._parseErrorReported = false;
    this.dropped = 0;
    this._pending = [];
    this._decoder = new TextDecoder('utf-8');
    this._viewportTop = 0;
    this._following = true;
    this._selection = null;
    this._selecting = false;
    this._selectAnchor = null;
    this._mouseHeld = null;
    this._lastMouseCell = null;
    this._focused = false;
    this._blinkOn = true;
    this._blinkTimer = 0;
    this._lastWriteAt = 0;
    this._scrollState = null;
    this._scrollbarHeight = 0;
    this._canvasVisible = null;
    this._renderPending = false;
    this._rafId = 0;
    this._renderCallbacks = [];
    this._dataListeners = [];
    this._selectionListeners = [];
    this._clipboardListeners = [];
    this._scrollListeners = [];
    this._customKeyHandler = null;
    this._customWheelHandler = null;
    this._disposers = [];
    this._disposed = false;
    this._host = null;
    this._canvas = null;
    this._textarea = null;
    this._keyCapture = null;
    this._reflowTimer = 0;

    this.model = this._newModel();
    this.renderer = new GridRenderer(null, {
      theme: 'dark',
      segmentText,
      ...(fontFamily ? {fontFamily} : {}),
      ...(fontSize > 0 ? {fontSize} : {}),
    });
    this._applyTheme(theme);
    this._encoder = new InputEncoder(() => this.model.modes);

    const term = this;
    this.options = {
      get fontFamily() { return term.renderer.fontFamily; },
      set fontFamily(value) {
        term.renderer.setFont(value, term.renderer.fontSize);
        term._scheduleRender();
      },
      get fontSize() { return term.renderer.fontSize; },
      set fontSize(value) {
        term.renderer.setFont(term.renderer.fontFamily, value);
        term._scheduleRender();
      },
      get theme() { return term._xtermTheme; },
      set theme(value) {
        term._xtermTheme = value;
        term._applyTheme(value);
        term._scheduleRender();
      },
      get cursorBlink() { return term._cursorBlink; },
      set cursorBlink(value) {
        term._cursorBlink = !!value;
        if (term._cursorBlink && term._focused) term._startBlink();
        else {
          term._stopBlink();
          term._blinkOn = true;
          term._scheduleRender();
        }
      },
      get scrollback() { return term._scrollback; },
      set scrollback(value) {
        const n = Math.max(0, value | 0);
        term._scrollback = n;
        term.model.scrollbackLimit = n;
        if (term.model.scrollback.length > n) {
          term.model.scrollback.splice(0, term.model.scrollback.length - n);
          term._stickFollow();
          term._scheduleRender();
        }
      },
    };

    const buffer = {
      get length() { return term.model.lineCount(); },
      get viewportY() { return term._viewportTop; },
      get baseY() { return term.model.scrollback.length; },
      get cursorX() { return term.model.cursor.x | 0; },
      get cursorY() { return term.model.cursor.y | 0; },
      getLine(i) {
        const row = term.model.rowAt(i);
        if (!row) return undefined;
        return {
          translateToString(trimRight) {
            if (trimRight === false) {
              const cells = term.model.cellsOf(row);
              let out = '';
              let used = 0;
              for (const cell of cells) {
                out += cell.text == null ? '' : cell.text;
                used += cell.width === 2 ? 2 : 1;
              }
              while (used < term.model.cols) {
                out += ' ';
                used++;
              }
              return out;
            }
            return term.model.textOf(row);
          },
          get length() { return term.model.cols; },
          get isWrapped() { return !!row.wrapped; },
        };
      },
    };
    this.buffer = {active: buffer, normal: buffer, alternate: buffer};
  }

  get cols() {
    return this.model.cols > 0 ? this.model.cols : this._cols;
  }

  get rows() {
    return this.model.rows > 0 ? this.model.rows : this._rows;
  }

  get textarea() {
    return this._textarea;
  }

  get element() {
    return this._host;
  }

  get modes() {
    return {mouseTrackingMode: mouseTrackingMode(this.model.modes.mouse)};
  }

  open(hostElement) {
    if (this._disposed || !hostElement) return;
    this._host = hostElement;
    const doc = hostElement.ownerDocument;
    const canvas = doc.createElement('canvas');
    canvas.className = 'grid-canvas';
    canvas.id = `grid-canvas-${++nextCanvasId}`;
    canvas.style.display = 'block';
    const textarea = doc.createElement('textarea');
    textarea.className = 'xterm-helper-textarea';
    textarea.setAttribute('aria-label', '终端输入');
    textarea.setAttribute('autocapitalize', 'off');
    textarea.setAttribute('autocomplete', 'off');
    textarea.setAttribute('autocorrect', 'off');
    textarea.setAttribute('spellcheck', 'false');
    textarea.spellcheck = false;
    textarea.tabIndex = 0;
    textarea.style.cssText = 'position:absolute;opacity:0;width:1px;height:1px;left:0;top:0;'
      + 'padding:0;border:0;resize:none;overflow:hidden;z-index:0;white-space:pre';
    hostElement.appendChild(canvas);
    hostElement.appendChild(textarea);
    this._canvas = canvas;
    this._textarea = textarea;
    this.renderer.canvas = canvas;
    this._canvasVisible = null;
    this._scrollbarHeight = 0;
    this._openScrollbar(hostElement);
    const ResizeObs = (doc.defaultView || globalThis).ResizeObserver;
    if (typeof ResizeObs === 'function') {
      const ro = new ResizeObs(entries => {
        for (const entry of entries) {
          if (entry.target === canvas) {
            const visible = entry.contentRect.width > 0 && entry.contentRect.height > 0;
            if (!visible && this._canvasVisible !== false) this.renderer.invalidate();
            this._canvasVisible = visible;
          } else if (entry.target === this._scrollbar) {
            const nextH = Math.round(entry.contentRect.height);
            if (nextH !== this._scrollbarHeight) {
              this._scrollbarHeight = nextH;
              if (nextH > 0) this._syncScrollbar();
            }
          }
        }
      });
      ro.observe(canvas);
      if (this._scrollbar) ro.observe(this._scrollbar);
      this._disposers.push(() => ro.disconnect());
    }

    this._keyCapture = new KeyCapture(textarea, {
      encoder: this._encoder,
      onBytes: bytes => {
        this._clearSelection();
        this._emitData(bytes);
      },
      onPaste: text => {
        this._clearSelection();
        this._emitData(this._encoder.paste(text));
      },
    });

    this._listen(textarea, 'keydown', event => {
      if (this._customKeyHandler && this._customKeyHandler(event) === false) {
        event.stopImmediatePropagation();
      }
    }, true);

    this._listen(textarea, 'focus', () => {
      this._focused = true;
      this._resetBlink();
      this._emitData(this._encoder.focus(true));
      this._scheduleRender();
    });
    this._listen(textarea, 'blur', () => {
      this._focused = false;
      this._stopBlink();
      this._blinkOn = true;
      this._emitData(this._encoder.focus(false));
      this._scheduleRender();
    });

    this._listen(hostElement, 'click', () => textarea.focus());
    this._listen(hostElement, 'wheel', event => {
      if (this._customWheelHandler && this._customWheelHandler(event) === false) return;
      event.preventDefault();
      const modes = this.model.modes;
      if (modes.alt && modes.mouse === 'none') {
        this._emitData(this._encoder.wheelAsArrows(event.deltaY, WHEEL_LINES));
        return;
      }
      if (modes.mouse !== 'none') {
        const cell = this._cellFromEvent(event);
        this._emitData(this._mouseSeq('wheel', 0, cell, event, event.deltaY));
        return;
      }
      this._following = false;
      this._viewportTop += event.deltaY < 0 ? -WHEEL_LINES : WHEEL_LINES;
      this._stickFollow();
      emit(this._scrollListeners, this._viewportTop);
      this._scheduleRender();
    }, {passive: false});

    this._listen(canvas, 'mousedown', event => {
      textarea.focus();
      const cell = this._cellFromEvent(event);
      if (event.button === 0 && (event.ctrlKey || event.metaKey)) {
        const link = this._linkAt(cell);
        if (link) {
          event.preventDefault();
          const win = doc.defaultView;
          if (win && typeof win.open === 'function') win.open(link, '_blank', 'noopener');
          return;
        }
      }
      if (this.model.modes.mouse !== 'none' && !event.shiftKey) {
        event.preventDefault();
        this._emitData(this._mouseSeq('down', event.button, cell, event));
        this._mouseHeld = {button: event.button};
        this._lastMouseCell = cell;
        return;
      }
      if (event.button !== 0) return;
      event.preventDefault();
      this._selectAnchor = {line: cell.line, col: cell.col};
      if (event.detail >= 2) {
        this._selecting = false;
        this._selectWord(cell.line, cell.col);
        this._scheduleRender();
        return;
      }
      this._selecting = true;
      this._setSelection({start: this._selectAnchor, end: this._selectAnchor});
    });

    const win = doc.defaultView || globalThis;
    this._listen(win, 'mousemove', event => {
      // A local selection owns the whole drag, even if Shift is released
      // before mouseup. In any-motion mode, Shift also suppresses hover reports.
      // Window listeners retain drags outside the canvas, but toolbar hover
      // (including compatibility mousemove after a touch) is not CLI input.
      const selecting = Boolean(this._selecting && this._selectAnchor);
      const tracking = !this._selecting && !event.shiftKey
        && (Boolean(this._mouseHeld)
          || (this.model.modes.mouse === 'any_motion' && canvas.contains(event.target)));
      if (!selecting && !tracking) return;
      const cell = this._cellFromEvent(event);
      if (tracking) {
        // A tap's compatibility mousemove is neither hover nor drag.
        if (!this._mouseHeld && event.sourceCapabilities?.firesTouchEvents) return;
        // Xterm button 3 means no button is held during motion.
        const button = this._mouseHeld ? this._mouseHeld.button : 3;
        const last = this._lastMouseCell;
        if (!last || last.col !== cell.col || last.line !== cell.line) {
          this._emitData(this._mouseSeq('move', button, cell, event));
          this._lastMouseCell = cell;
        }
      }
      if (!selecting) return;
      const a = this._selectAnchor;
      const b = {line: cell.line, col: cell.col};
      const backward = b.line < a.line || (b.line === a.line && b.col < a.col);
      this._setSelection(backward
        ? {start: b, end: {line: a.line, col: a.col + 1}}
        : {start: a, end: {line: b.line, col: b.col + 1}});
      this._scheduleRender();
    });
    this._listen(win, 'mouseup', event => {
      if (this._mouseHeld) {
        this._emitData(this._mouseSeq('up', this._mouseHeld.button, this._cellFromEvent(event), event));
        this._mouseHeld = null;
        this._lastMouseCell = null;
      }
      if (this._selecting) {
        this._selecting = false;
        const sel = this._selection;
        if (sel && sel.start.line === sel.end.line && sel.start.col === sel.end.col) {
          this._clearSelection();
        }
      }
    });
  }

  write(data, callback) {
    if (this._disposed) {
      if (typeof callback === 'function') callback();
      return;
    }
    const chunk = decodeChunk(this._decoder, data);
    let offset = 0, nl;
    while ((nl = chunk.indexOf('\n', offset)) >= 0) {
      let line;
      if (this._pending.length === 0) {
        line = chunk.slice(offset, nl);
      } else {
        this._pending.push(chunk.slice(offset, nl));
        line = this._pending.join('');
        this._pending.length = 0;
      }
      offset = nl + 1;
      this._ingestLine(line);
    }
    if (offset < chunk.length) this._pending.push(chunk.slice(offset));
    this._scheduleReflow();
    this._resetBlink();
    this._stickFollow();
    this._scheduleRender(callback);
  }

  _ingestLine(line) {
    let msg;
    try {
      msg = JSON.parse(line);
    } catch {
      this.dropped++;
      if (!this._parseErrorReported) {
        this._parseErrorReported = true;
        this._diagnostic('grid_parse_error', {line_chars: line.length, dropped: this.dropped});
      }
      return;
    }
    this.model.apply(msg);
    if (msg?.t === 'snapshot' && !this._firstSnapshot) {
      this._firstSnapshot = true;
      this._diagnostic('snapshot_applied', {
        seq: msg.seq, cols: this.model.cols, rows: this.model.rows,
        history_rows: this.model.scrollback.length,
      });
    }
    if (this.model.cols > 0) this._cols = this.model.cols;
    if (this.model.rows > 0) this._rows = this.model.rows;
    // OSC 52：宿主模型解码后的剪贴板文本，交给页面的剪贴板策略。
    if (msg && msg.t === 'clipboard' && typeof msg.text === 'string') {
      emit(this._clipboardListeners, msg.text);
    }
  }

  resize(cols, rows) {
    cols = cols | 0;
    rows = rows | 0;
    this._cols = cols;
    this._rows = rows;
    this.model.resize(cols, rows);
    this._reflowVisible();
    this._scheduleReflow();
    this.renderer.measure();
    const cw = this.renderer.cellWidth > 0 ? this.renderer.cellWidth : 1;
    const ch = this.renderer.cellHeight > 0 ? this.renderer.cellHeight : 1;
    this.renderer.fit(cols * cw, rows * ch);
    this._stickFollow();
    this._paint(true);
  }

  reset() {
    this._firstSnapshot = false;
    this._firstPaint = false;
    this._parseErrorReported = false;
    const cols = this.cols;
    const rows = this.rows;
    this.model = this._newModel();
    this.model.apply({
      t: 'snapshot',
      reset: true,
      cols,
      rows,
      grid: [],
      history: [],
      cursor: {x: 0, y: 0, visible: true},
    });
    this._pending = [];
    this._viewportTop = 0;
    this._following = true;
    this._clearSelection();
    this._paint(true);
  }

  refresh() {
    this.renderer.invalidate();
    this._paint(true);
  }

  onData(listener) {
    return addListener(this._dataListeners, listener);
  }

  onSelectionChange(listener) {
    return addListener(this._selectionListeners, listener);
  }

  onClipboard(listener) {
    return addListener(this._clipboardListeners, listener);
  }

  onScroll(listener) {
    return addListener(this._scrollListeners, listener);
  }

  attachCustomKeyEventHandler(fn) {
    this._customKeyHandler = fn;
  }

  attachCustomWheelEventHandler(fn) {
    this._customWheelHandler = fn;
  }

  hasSelection() {
    return !!this._orderedSelection();
  }

  getSelection() {
    const range = this._orderedSelection();
    if (!range) return '';
    return this.model.selectionText(range.start, range.end);
  }

  getSelectionPosition() {
    const range = this._orderedSelection();
    if (!range) return undefined;
    return {
      start: {x: range.start.col, y: range.start.line},
      end: {x: range.end.col, y: range.end.line},
    };
  }

  select(column, row, length) {
    column = column | 0;
    row = row | 0;
    length = length | 0;
    if (length <= 0) {
      this._clearSelection();
      return;
    }
    const cols = Math.max(1, this.cols);
    const start = {line: row, col: column};
    let line = row;
    let col = column + length;
    while (col > cols) {
      col -= cols;
      line += 1;
    }
    this._setSelection({start, end: {line, col}});
    this._scheduleRender();
  }

  clearSelection() {
    this._clearSelection();
  }

  scrollToBottom() {
    this._following = true;
    const next = this._maxTop();
    const changed = next !== this._viewportTop;
    this._viewportTop = next;
    if (changed) emit(this._scrollListeners, this._viewportTop);
    this._scheduleRender();
  }

  scrollToTop() {
    this._following = false;
    this._setViewportTop(0);
    this._scheduleRender();
  }

  scrollLines(n) {
    this._following = false;
    this._setViewportTop(this._viewportTop + (n | 0));
    this._following = this._viewportTop === this._maxTop();
    this._scheduleRender();
  }

  scrollToLine(n) {
    this._following = false;
    this._setViewportTop(n | 0);
    this._following = this._viewportTop === this._maxTop();
    this._scheduleRender();
  }

  /// 宿主还留着更早的历史时，下一页的请求范围（见 GridModel.historyRequest）；
  /// 结果原样交回 applyHistoryPage。请求绑定当前模型，重连后自然作废。
  historyPageRequest(maxRows) {
    const req = this.model.historyRequest(maxRows);
    if (req) req.model = this.model;
    return req;
  }

  /// 把一页更早的历史插到回滚区最前面；视口和选区随之下移，看到的内容不动。
  applyHistoryPage(req, result) {
    if (this._disposed || !req || req.model !== this.model) return 'stale';
    const {status, added} = this.model.acceptHistory(req, result);
    if (added > 0) {
      if (!this._following) this._viewportTop += added;
      const shift = pos => pos && {line: pos.line + added, col: pos.col};
      if (this._selection) {
        this._selection = {start: shift(this._selection.start), end: shift(this._selection.end)};
      }
      if (this._selectAnchor) this._selectAnchor = shift(this._selectAnchor);
      this._stickFollow();
      this._scheduleRender();
    }
    return status;
  }

  stopHistoryPaging() {
    this.model.stopHistory();
  }

  /// 宿主 resize 后与它历史末尾对齐的请求（见 GridModel.historyTailRequest）。
  historyTailRequest(maxRows) {
    const req = this.model.historyTailRequest(maxRows);
    if (req) req.model = this.model;
    return req;
  }

  /// 用宿主历史末尾替换本地末尾；视口和选区由 onLinesReplaced 跟着换算。
  applyHistoryTail(req, result) {
    if (this._disposed || !req || req.model !== this.model) return 'stale';
    const {status, changed} = this.model.acceptHistoryTail(req, result);
    if (changed) {
      this._stickFollow();
      this._scheduleRender();
    }
    return status;
  }

  dropHistoryTail() {
    this.model.tailSync = null;
  }

  async waitForReflow(current) {
    const model = this.model;
    while (model.reflowPending && current() && !this._disposed && this.model === model) {
      this._scheduleReflow();
      await new Promise(resolve => setTimeout(resolve, 0));
    }
    return current() && !this._disposed && this.model === model;
  }

  proposeDimensions(widthCss, heightCss) {
    return proposeGridDimensions(this, widthCss, heightCss);
  }

  focus() {
    if (this._keyCapture) this._keyCapture.focus();
    else if (this._textarea && typeof this._textarea.focus === 'function') this._textarea.focus();
  }

  blur() {
    if (this._textarea && typeof this._textarea.blur === 'function') this._textarea.blur();
  }

  dispose() {
    if (this._disposed) return;
    this._disposed = true;
    this._stopBlink();
    clearTimeout(this._reflowTimer);
    this._reflowTimer = 0;
    if (this._rafId) {
      if (typeof cancelAnimationFrame === 'function') cancelAnimationFrame(this._rafId);
      clearTimeout(this._rafId);
      this._rafId = 0;
    }
    this._renderPending = false;
    if (this._keyCapture) this._keyCapture.dispose();
    this._keyCapture = null;
    this._scrollbar?.remove();
    this._scrollbar = null;
    this._scrollThumb = null;
    this._scrollState = null;
    this._scrollbarHeight = 0;
    this._canvasVisible = null;
    for (const drop of this._disposers.splice(0)) {
      try { drop(); } catch { /* already removed */ }
    }
    if (this._canvas && this._canvas.parentNode) this._canvas.parentNode.removeChild(this._canvas);
    if (this._textarea && this._textarea.parentNode) this._textarea.parentNode.removeChild(this._textarea);
    this._canvas = null;
    this._textarea = null;
    this._host = null;
    this.renderer.canvas = null;
  }

  _applyTheme(theme) {
    const mapped = mapTheme(theme);
    if (typeof theme === 'string' && THEMES[theme]) {
      this.renderer.setTheme(theme);
      return;
    }
    this.renderer.setTheme('dark');
    this.renderer.theme = mapped;
    this.renderer.invalidate();
  }

  _maxTop() {
    return Math.max(0, this.model.lineCount() - this.rows);
  }

  _newModel() {
    const model = new GridModel({scrollbackLimit: this._scrollback, lazyReflow: true});
    model.onLinesReplaced = (start, end, count, map) => {
      if (this.model === model) this._linesReplaced(start, end, count, map);
    };
    return model;
  }

  /// 回滚区 [start, end) 换成了 count 行：视口顶行、选区和选择锚点换算到同一
  /// 段文字的新位置，之后的行按增减平移。
  _linesReplaced(start, end, count, map) {
    const delta = count - (end - start);
    const move = pos => {
      if (!pos || pos.line < start) return pos;
      if (pos.line >= end) return {line: pos.line + delta, col: pos.col};
      return map(pos);
    };
    if (!this._following) this._viewportTop = Math.max(0, move({line: this._viewportTop, col: 0}).line);
    if (this._selection) {
      this._selection = {start: move(this._selection.start), end: move(this._selection.end)};
    }
    if (this._selectAnchor) this._selectAnchor = move(this._selectAnchor);
  }

  /// 视口及上下几屏立即按新宽度重排，其余留给后台分片。
  _reflowVisible() {
    if (!this.model.reflowPending) return;
    const rows = this.rows;
    const margin = rows * REFLOW_MARGIN_SCREENS;
    const top = this._following ? this._maxTop() : this._viewportTop;
    this.model.reflowRange(top - margin, top + rows + margin);
  }

  /// 后台分片重排：每片不超过 REFLOW_SLICE_MS；新的宽度变化只改目标宽度，
  /// 已在途的分片接着按新宽度做，旧宽度的中间结果不会白等。
  _scheduleReflow() {
    if (this._reflowTimer || this._disposed || !this.model.reflowPending) return;
    this._reflowTimer = setTimeout(() => {
      this._reflowTimer = 0;
      if (this._disposed) return;
      const now = globalThis.performance?.now ? globalThis.performance.now() : Date.now();
      const more = this.model.reflowStep(now + REFLOW_SLICE_MS);
      this._stickFollow();
      this._scheduleRender();
      if (more) this._scheduleReflow();
      // 做完后让页面重新判断是否该往前分页（重排期间不分页）。
      else if (!this._following) emit(this._scrollListeners, this._viewportTop);
    }, 0);
  }

  _openScrollbar(host) {
    const track = host.ownerDocument.createElement('div');
    track.className = 'grid-scrollbar';
    track.tabIndex = 0;
    track.setAttribute('role', 'scrollbar');
    track.setAttribute('aria-label', '终端历史');
    track.setAttribute('aria-orientation', 'vertical');
    track.setAttribute('aria-controls', this._canvas.id);
    track.setAttribute('aria-valuemin', '0');
    track.style.cssText = `position:absolute;right:0;top:0;bottom:0;width:${SCROLLBAR_WIDTH}px;`
      + 'background:var(--scroll-track, #222);touch-action:none;user-select:none;';
    const thumb = host.ownerDocument.createElement('div');
    thumb.className = 'grid-scrollbar-thumb';
    thumb.style.cssText = 'position:absolute;left:2px;right:2px;border-radius:6px;'
      + 'background:var(--scroll-thumb, #888);';
    track.appendChild(thumb);
    host.appendChild(track);
    this._scrollbar = track;
    this._scrollThumb = thumb;
    let drag = null;
    const move = event => {
      const rect = track.getBoundingClientRect();
      const height = thumb.getBoundingClientRect().height;
      const travel = rect.height - height;
      if (travel > 0) this.scrollToLine(Math.round(
        (event.clientY - rect.top - drag.offset) / travel * this._maxTop()));
    };
    this._listen(track, 'pointerdown', event => {
      if (event.button !== 0 || this.model.modes.alt || !this._maxTop()) return;
      event.preventDefault();
      event.stopPropagation();
      track.focus();
      drag = {id: event.pointerId, offset: event.target === thumb
        ? event.clientY - thumb.getBoundingClientRect().top
        : thumb.getBoundingClientRect().height / 2};
      track.setPointerCapture(event.pointerId);
      move(event);
    });
    this._listen(track, 'pointermove', event => {
      if (drag?.id === event.pointerId) move(event);
    });
    for (const type of ['pointerup', 'pointercancel', 'lostpointercapture']) {
      this._listen(track, type, event => {
        if (drag?.id !== event.pointerId) return;
        drag = null;
        if (track.hasPointerCapture(event.pointerId)) track.releasePointerCapture(event.pointerId);
      });
    }
    this._listen(track, 'click', event => event.stopPropagation());
    this._listen(track, 'keydown', event => {
      const steps = {ArrowUp: -1, ArrowDown: 1, PageUp: -this.rows, PageDown: this.rows};
      if (event.key === 'Home') this.scrollToTop();
      else if (event.key === 'End') this.scrollToBottom();
      else if (event.key in steps) this.scrollLines(steps[event.key]);
      else return;
      event.preventDefault();
      event.stopPropagation();
    });
  }

  _syncScrollbar(measure = false) {
    const bar = this._scrollbar;
    if (!bar) return;
    const hidden = !!this.model.modes.alt;
    const max = this._maxTop();
    const now = this._viewportTop;
    const disabled = !max;
    let st = this._scrollState;
    if (!st) {
      st = this._scrollState = {
        hidden: null, max: -1, now: -1, disabled: null, thumbH: -1, top: -1,
      };
    }
    if (st.hidden !== hidden) {
      st.hidden = hidden;
      bar.style.visibility = hidden ? 'hidden' : 'visible';
    }
    if (st.max !== max) {
      st.max = max;
      bar.setAttribute('aria-valuemax', String(max));
    }
    if (st.now !== now) {
      st.now = now;
      bar.setAttribute('aria-valuenow', String(now));
    }
    if (st.disabled !== disabled) {
      st.disabled = disabled;
      bar.setAttribute('aria-disabled', String(disabled));
    }
    if (hidden) return;
    const height = (measure || this._scrollbarHeight <= 0)
      ? (this._scrollbarHeight = bar.clientHeight)
      : this._scrollbarHeight;
    const rows = this.rows;
    const thumbHeight = Math.min(height, Math.max(24, height * rows / (max + rows)));
    const top = max ? (height - thumbHeight) * now / max : 0;
    if (st.thumbH !== thumbHeight) {
      st.thumbH = thumbHeight;
      this._scrollThumb.style.height = `${thumbHeight}px`;
    }
    if (st.top !== top) {
      st.top = top;
      this._scrollThumb.style.top = `${top}px`;
    }
  }

  _stickFollow() {
    const max = this._maxTop();
    if (this._following) this._viewportTop = max;
    else this._viewportTop = Math.max(0, Math.min(this._viewportTop, max));
    this._following = this._viewportTop === max;
  }

  _setViewportTop(top) {
    const next = Math.max(0, Math.min(top | 0, this._maxTop()));
    if (next === this._viewportTop) {
      this._following = this._viewportTop === this._maxTop();
      return;
    }
    this._viewportTop = next;
    this._following = this._viewportTop === this._maxTop();
    emit(this._scrollListeners, this._viewportTop);
  }

  _diagnostic(event, data) {
    try { this._onDiagnostic?.(event, data); } catch { /* diagnostics cannot interrupt output */ }
  }

  _paint(checkLayout = false) {
    if (this._disposed) return;
    if (this._host?.hidden) {
      this.renderer.invalidate();
      return;
    }
    if (this._canvas) {
      if (checkLayout || this._canvasVisible !== true || !this._canvas.isConnected) {
        const visible = this._canvas.isConnected && this._canvas.getClientRects().length > 0;
        this._canvasVisible = visible;
        if (!visible) {
          this.renderer.invalidate();
          return;
        }
      }
    }
    this._reflowVisible();
    this._stickFollow();
    this._syncScrollbar(checkLayout);
    this.renderer.render(this.model, {
      viewportTop: this._viewportTop,
      selection: this._orderedSelection(),
      focused: this._focused,
      cursorBlinkOn: this._cursorBlink ? this._blinkOn : true,
    });
    if (this._firstSnapshot && !this._firstPaint && this.renderer.lastPaintedLines > 0
        && this._canvas?.getClientRects().length) {
      const rect = this._canvas.getBoundingClientRect();
      if (rect.width > 0 && rect.height > 0) {
        this._firstPaint = true;
        this._diagnostic('first_paint', {seq: this.model.seq, width: rect.width, height: rect.height});
      }
    }
  }

  _scheduleRender(callback) {
    if (typeof callback === 'function') this._renderCallbacks.push(callback);
    if (this._renderPending) return;
    this._renderPending = true;
    const run = () => {
      this._renderPending = false;
      this._rafId = 0;
      this._paint();
      const cbs = this._renderCallbacks.splice(0);
      for (const cb of cbs) cb();
    };
    if (typeof requestAnimationFrame === 'function') {
      this._rafId = requestAnimationFrame(run);
    } else {
      this._rafId = setTimeout(run, 0);
    }
  }

  _nowMs() {
    return globalThis.performance?.now ? globalThis.performance.now() : Date.now();
  }

  _startBlink() {
    if (!this._cursorBlink) {
      this._stopBlink();
      return;
    }
    this._blinkOn = true;
    this._lastWriteAt = this._nowMs();
    if (this._blinkTimer) return;
    this._blinkTimer = setInterval(() => {
      const doc = this._host?.ownerDocument || globalThis.document;
      if (!this._focused || doc?.hidden || globalThis.SessionDockSleep?.sleeping) return;
      if (this._blinkOn && this._nowMs() - this._lastWriteAt < BLINK_MS) return;
      this._blinkOn = !this._blinkOn;
      this._scheduleRender();
    }, BLINK_MS);
  }

  _stopBlink() {
    if (this._blinkTimer) {
      clearInterval(this._blinkTimer);
      this._blinkTimer = 0;
    }
  }

  _resetBlink() {
    this._blinkOn = true;
    this._lastWriteAt = this._nowMs();
    if (this._focused && this._cursorBlink && !this._blinkTimer) this._startBlink();
  }

  _emitData(str) {
    if (str == null || str === '') return;
    emit(this._dataListeners, str);
  }

  _orderedSelection() {
    if (!this._selection) return null;
    const a = this._selection.start;
    const b = this._selection.end;
    if (!a || !b) return null;
    if (a.line === b.line && a.col === b.col) return null;
    if (a.line < b.line || (a.line === b.line && a.col <= b.col)) return this._selection;
    return {start: b, end: a};
  }

  _setSelection(next) {
    this._selection = next;
    emit(this._selectionListeners);
  }

  _clearSelection() {
    if (!this._selection) return;
    this._selection = null;
    emit(this._selectionListeners);
    this._scheduleRender();
  }

  _cellFromEvent(event) {
    const canvas = this._canvas;
    if (!canvas || typeof canvas.getBoundingClientRect !== 'function') {
      return {line: this._viewportTop, col: 0};
    }
    const rect = canvas.getBoundingClientRect();
    // Pointer and rect coordinates include ancestor CSS zoom (interface scale);
    // cell metrics are layout pixels. Convert before picking a cell.
    const scaleX = canvas.offsetWidth > 0 ? rect.width / canvas.offsetWidth : 1;
    const scaleY = canvas.offsetHeight > 0 ? rect.height / canvas.offsetHeight : 1;
    return this.renderer.cellAt(
      (event.clientX - rect.left) / (scaleX || 1),
      (event.clientY - rect.top) / (scaleY || 1),
      this._viewportTop,
    );
  }

  _mouseSeq(kind, button, cell, event, wheelDelta) {
    const col = cell.col;
    const row = cell.line - this._viewportTop;
    return this._encoder.mouse(kind, button, col, row, {
      shift: !!event.shiftKey,
      alt: !!event.altKey,
      ctrl: !!event.ctrlKey,
    }, wheelDelta);
  }

  _linkAt(cell) {
    const row = this.model.rowAt(cell.line);
    if (!row) return null;
    let used = 0;
    for (const item of this.model.cellsOf(row)) {
      if (cell.col >= used && cell.col < used + item.width) return item.link || null;
      used += item.width;
    }
    return null;
  }

  _selectWord(line, col) {
    const row = this.model.rowAt(line);
    if (!row) {
      this._setSelection({start: {line, col}, end: {line, col: col + 1}});
      return;
    }
    const cells = this.model.cellsOf(row);
    const texts = [];
    let used = 0;
    for (const cell of cells) {
      texts[used] = cell.text;
      for (let i = 1; i < cell.width; i++) texts[used + i] = '';
      used += cell.width;
    }
    if (!isWordChar(texts[col])) {
      this._setSelection({start: {line, col}, end: {line, col: col + 1}});
      return;
    }
    let start = col;
    let end = col + 1;
    while (start > 0 && isWordChar(texts[start - 1])) start--;
    while (end < texts.length && isWordChar(texts[end])) end++;
    this._setSelection({start: {line, col: start}, end: {line, col: end}});
  }

  _listen(target, type, fn, opts) {
    if (!target || typeof target.addEventListener !== 'function') return;
    target.addEventListener(type, fn, opts);
    this._disposers.push(() => target.removeEventListener(type, fn, opts));
  }
}
