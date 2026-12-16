// Canvas 2D grid renderer. The page injects a model; this module does not import it.
// Pixel math is in CSS pixels unless noted; the backing store is CSS × devicePixelRatio × effective CSS zoom.

const fallbackSegmenter = typeof Intl === 'object' && Intl && typeof Intl.Segmenter === 'function'
  ? new Intl.Segmenter(undefined, {granularity: 'grapheme'})
  : null;

function fallbackSegmentText(text) {
  const key = text == null ? '' : String(text);
  if (key.length <= 1) return key ? [key] : [];
  if (fallbackSegmenter) {
    const out = [];
    for (const part of fallbackSegmenter.segment(key)) out.push(part.segment);
    return out;
  }
  return Array.from(key);
}

const FLAG_BOLD = 1;
const FLAG_DIM = 2;
const FLAG_ITALIC = 4;
const FLAG_UNDERLINE = 8;
const FLAG_INVERSE = 16;
const FLAG_WIDE = 32;
const FLAG_STRIKE = 64;
const FLAG_HIDDEN = 128;

function isPrintableAscii(text) {
  for (let i = 0; i < text.length; i++) {
    const code = text.charCodeAt(i);
    if (code < 0x20 || code > 0x7e) return false;
  }
  return true;
}

const TRUECOLOR_BASE = 0x1000000;

// xterm / VS Code default 16-color palette (indexes 0–15).
const XTERM_16 = Object.freeze([
  '#000000', '#cd3131', '#0dbc79', '#e5e510',
  '#2472c8', '#bc3fbc', '#11a8cd', '#e5e5e5',
  '#666666', '#f14c4c', '#23d18b', '#f5f543',
  '#3b8eea', '#d670d6', '#29b8db', '#ffffff',
]);

// 256-color cube (16–231) and gray ramp (232–255), pre-rendered as CSS rgb().
const INDEXED_CSS = buildIndexedCss();

function buildIndexedCss() {
  const out = new Array(256);
  const level = i => (i === 0 ? 0 : 55 + i * 40);
  for (let idx = 16; idx <= 231; idx++) {
    const n = idx - 16;
    const r = Math.floor(n / 36);
    const g = Math.floor(n / 6) % 6;
    const b = n % 6;
    out[idx] = `rgb(${level(r)},${level(g)},${level(b)})`;
  }
  for (let idx = 232; idx <= 255; idx++) {
    const v = 8 + 10 * (idx - 232);
    out[idx] = `rgb(${v},${v},${v})`;
  }
  return out;
}

export const THEMES = Object.freeze({
  dark: Object.freeze({
    background: '#000000',
    foreground: '#cccccc',
    cursor: '#ffffff',
    selection: '#264f78',
    palette: XTERM_16,
  }),
  light: Object.freeze({
    background: '#f4f6f8',
    foreground: '#252a32',
    cursor: '#252a32',
    selection: '#c8d6ea',
    palette: XTERM_16,
    light: true,
  }),
});

// The host always models a dark terminal. Only presentation changes: retain
// hue/saturation and reflect conflicting lightness, as the byte renderer does.
function rgbChannels(css) {
  if (css.startsWith('#')) {
    const hex = css.slice(1);
    const n = parseInt(hex.length === 3 ? [...hex].map(v => v + v).join('') : hex, 16);
    return [(n >> 16) & 255, (n >> 8) & 255, n & 255];
  }
  return css.match(/[\d.]+/g).slice(0, 3).map(Number);
}

export function isLightBackground(css) {
  const rgb = rgbChannels(css);
  return Math.max(...rgb) + Math.min(...rgb) >= 255;
}

const LIGHT_COLOR_CACHE_LIMIT = 4096;
const lightColorCache = new Map();
const readableForegroundCache = new Map();

function lightColor(css, background) {
  const key = `${background ? 1 : 0}:${css}`;
  const cached = lightColorCache.get(key);
  if (cached !== undefined) return cached;
  const rgb = rgbChannels(css).map(v => v / 255);
  const hi = Math.max(...rgb), lo = Math.min(...rgb), l = (hi + lo) / 2;
  let result;
  if (background ? l >= .5 : l < .5) {
    result = css;
  } else {
    const reflected = 1 - l;
    let target = .5 + Math.sign(reflected - .5) * .5 * Math.pow(Math.abs(reflected - .5) * 2, 1.35);
    if (background) target = Math.min(target, .96);
    const scale = hi === lo ? 0 : (1 - Math.abs(2 * target - 1)) / (1 - Math.abs(2 * l - 1));
    result = `rgb(${rgb.map(v => Math.round(255 * (target + (v - l) * scale))).join(',')})`;
  }
  if (lightColorCache.size >= LIGHT_COLOR_CACHE_LIMIT) lightColorCache.clear();
  lightColorCache.set(key, result);
  return result;
}

function luminance(rgb) {
  return rgb.map(v => v / 255).map(v => v <= .04045 ? v / 12.92 : ((v + .055) / 1.055) ** 2.4)
    .reduce((sum, v, i) => sum + v * [.2126, .7152, .0722][i], 0);
}

// Saturated yellow/green and dim text can still be faint after HSL reflection.
// Check the actual pair (including inverse and dim) before painting the glyph.
function readableForeground(fg, bg, alpha) {
  const key = `${fg}\0${bg}\0${alpha}`;
  const cached = readableForegroundCache.get(key);
  if (cached !== undefined) return cached;
  const ink = rgbChannels(fg), paper = rgbChannels(bg), lum = luminance(paper);
  const contrast = rgb => {
    const value = luminance(rgb.map((v, i) => v * alpha + paper[i] * (1 - alpha)));
    return (Math.max(value, lum) + .05) / (Math.min(value, lum) + .05);
  };
  let result;
  if (contrast(ink) >= 4.5) {
    result = fg;
  } else {
    const end = contrast([0, 0, 0]) >= contrast([255, 255, 255]) ? 0 : 255;
    let low = 0, high = 1;
    for (let i = 0; i < 10; i++) {
      const amount = (low + high) / 2;
      if (contrast(ink.map(v => v + (end - v) * amount)) < 4.5) low = amount;
      else high = amount;
    }
    const round = end === 0 ? Math.floor : Math.ceil;
    result = `rgb(${ink.map(v => round(v + (end - v) * high)).join(',')})`;
  }
  if (readableForegroundCache.size >= LIGHT_COLOR_CACHE_LIMIT) readableForegroundCache.clear();
  readableForegroundCache.set(key, result);
  return result;
}

function currentDpr(canvas) {
  const win = canvas?.ownerDocument?.defaultView || globalThis;
  const n = Number(win.devicePixelRatio);
  let ratio = n > 0 ? n : 1;
  // CSS zoom enlarges the canvas without changing window.devicePixelRatio.
  // Include ancestor zoom so glyphs are rasterized at their displayed density.
  if (canvas?.isConnected !== false && typeof canvas?.currentCSSZoom === 'number' && canvas.currentCSSZoom > 0) {
    return ratio * canvas.currentCSSZoom;
  }
  if (typeof win.getComputedStyle === 'function') {
    for (let node = canvas; node; node = node.parentElement) {
      const zoom = parseFloat(win.getComputedStyle(node).zoom);
      if (zoom > 0) ratio *= zoom;
    }
  }
  return ratio;
}

// Offscreen measure surface so metrics work when the visible canvas is detached.
function makeSurface(width, height) {
  try {
    if (typeof OffscreenCanvas === 'function') {
      return new OffscreenCanvas(width, height);
    }
  } catch (_) { /* ignore */ }
  try {
    if (typeof document !== 'undefined' && document.createElement) {
      const c = document.createElement('canvas');
      c.width = width;
      c.height = height;
      return c;
    }
  } catch (_) { /* ignore */ }
  return null;
}

function safeContext(surface) {
  if (!surface || typeof surface.getContext !== 'function') return null;
  try {
    return surface.getContext('2d');
  } catch (_) {
    return null;
  }
}

function indexedCss(idx, palette) {
  if (idx >= 0 && idx <= 15) return palette[idx] || palette[0];
  if (idx >= 16 && idx <= 255) return INDEXED_CSS[idx];
  return null;
}

// Resolve a cell fg/bg: -1 default, 0–255 indexed, ≥ 0x1000000 truecolor.
// Bold + fg 0–7 uses the bright pair 8–15 (xterm drawBoldTextInBrightColors).
function resolveColor(value, theme, isFg, bold) {
  if (value == null || value === -1) {
    return isFg ? theme.foreground : theme.background;
  }
  if (value >= TRUECOLOR_BASE) {
    const rgb = value - TRUECOLOR_BASE;
    const r = (rgb >> 16) & 255;
    const g = (rgb >> 8) & 255;
    const b = rgb & 255;
    const css = `rgb(${r},${g},${b})`;
    return theme.light ? lightColor(css, !isFg) : css;
  }
  if (value >= 0 && value <= 255) {
    let idx = value | 0;
    if (isFg && bold && idx >= 0 && idx <= 7) idx += 8;
    const css = indexedCss(idx, theme.palette) || (isFg ? theme.foreground : theme.background);
    return theme.light ? lightColor(css, !isFg) : css;
  }
  return isFg ? theme.foreground : theme.background;
}

// Stream selection, start ≤ end, columns half-open [c0, c1) on a line.
// Intermediate lines are fully selected (0 … cols).
function selectionOnLine(sel, line, cols) {
  if (!sel || !sel.start || !sel.end) return null;
  const s = sel.start;
  const e = sel.end;
  if (line < s.line || line > e.line) return null;
  let c0 = 0;
  let c1 = cols;
  if (s.line === e.line) {
    c0 = s.col;
    c1 = e.col;
  } else if (line === s.line) {
    c0 = s.col;
    c1 = cols;
  } else if (line === e.line) {
    c0 = 0;
    c1 = e.col;
  }
  c0 = Math.max(0, Math.min(cols, c0 | 0));
  c1 = Math.max(0, Math.min(cols, c1 | 0));
  if (c1 <= c0) return null;
  return { c0, c1 };
}

function cellCovers(col, width, x) {
  return x >= col && x < col + width;
}

export class GridRenderer {
  constructor(canvas, {
    theme = 'dark',
    fontFamily = 'UbuntuSansMono, Consolas, monospace',
    fontSize = 14,
    lineHeight = 1.2,
    segmentText = fallbackSegmentText,
  } = {}) {
    this.canvas = canvas;
    this.fontFamily = fontFamily;
    this.fontSize = fontSize;
    this.lineHeight = lineHeight;
    this._segmentText = typeof segmentText === 'function' ? segmentText : fallbackSegmentText;
    this.themeName = THEMES[theme] ? theme : 'dark';
    this.theme = THEMES[this.themeName];
    this.dpr = 1;
    this.cellWidth = 8;
    this.cellHeight = 17;
    this.baseline = 13;
    this.lastPaintedLines = 0;
    this._viewCols = 2;
    this._viewRows = 1;
    this._slots = [];
    this._allDirty = true;
    this._ctx = null;
    this._measureSurface = null;
    this._fonts = null;
    this._fontsSize = 0;
    this._fontsFamily = '';
    this._prepCap = 0;
    this._prepCol = new Int32Array(0);
    this._prepWidth = new Uint8Array(0);
    this._prepFlags = new Int32Array(0);
    this._prepText = [];
    this._prepFg = [];
    this._prepBg = [];
    this._prepLink = [];
    this._prepUl = [];
    this.measure();
  }

  setTheme(name) {
    this.themeName = THEMES[name] ? name : 'dark';
    this.theme = THEMES[this.themeName];
    this.measure();
    this.invalidate();
  }

  setFont(family, size) {
    if (family) this.fontFamily = family;
    if (size > 0) this.fontSize = size;
    this.measure();
    this.invalidate();
  }

  invalidate() {
    this._allDirty = true;
  }

  _fontCss(weight = 400, italic = false) {
    const style = italic ? 'italic' : 'normal';
    return `${style} ${weight} ${this.fontSize}px ${this.fontFamily}`;
  }

  _refreshFonts() {
    this._fonts = [
      this._fontCss(400, false),
      this._fontCss(600, false),
      this._fontCss(400, true),
      this._fontCss(600, true),
    ];
    this._fontsSize = this.fontSize;
    this._fontsFamily = this.fontFamily;
  }

  _ensurePrepCapacity(need) {
    if (need <= this._prepCap) return;
    const cap = Math.max(128, this._prepCap * 2, need);
    this._prepCap = cap;
    this._prepCol = new Int32Array(cap);
    this._prepWidth = new Uint8Array(cap);
    this._prepFlags = new Int32Array(cap);
    this._prepText = new Array(cap);
    this._prepFg = new Array(cap);
    this._prepBg = new Array(cap);
    this._prepLink = new Array(cap);
    this._prepUl = new Array(cap);
  }

  measure() {
    this._refreshFonts();
    this.dpr = currentDpr(this.canvas);
    const dpr = this.dpr;
    // Fallback metrics if no 2D context exists (Node, or getContext → null).
    const fallbackWidth = Math.max(1, Math.round(this.fontSize * 0.6 * dpr) / dpr);
    // Snap the cell height to a whole device pixel too: with a fractional dpr
    // (1.25, 1.5) a CSS-integer height puts row edges between device pixels and
    // every row clear leaves an anti-aliased 1px sliver of the neighbour.
    const cellHeight = Math.max(1, Math.round(this.fontSize * this.lineHeight * dpr) / dpr);
    this.cellHeight = cellHeight;

    if (!this._measureSurface) this._measureSurface = makeSurface(32, 32);
    const ctx = safeContext(this._measureSurface);
    if (!ctx) {
      this.cellWidth = fallbackWidth;
      this.baseline = Math.round((cellHeight * 0.8) * dpr) / dpr;
      return;
    }

    ctx.setTransform(1, 0, 0, 1, 0, 0);
    ctx.font = this._fonts[0];
    const wAdvance = ctx.measureText('W').width;
    // CJK should be ~2× a single cell; only used if "W" measured as empty.
    const cjkAdvance = ctx.measureText('中').width;
    let cssWidth = wAdvance;
    if (!(cssWidth > 0) && cjkAdvance > 0) cssWidth = cjkAdvance / 2;
    if (!(cssWidth > 0)) cssWidth = this.fontSize * 0.6;
    // Snap cell width so col * cellWidth * dpr lands on an integer device pixel.
    this.cellWidth = Math.max(1, Math.round(cssWidth * dpr) / dpr);

    const m = ctx.measureText('M');
    const ascent = (m && m.actualBoundingBoxAscent > 0)
      ? m.actualBoundingBoxAscent
      : this.fontSize * 0.8;
    // Center the em-box in the cell, then place the alphabetic baseline
    // `ascent` below that top. Underline sits at baseline+2.
    const pad = (cellHeight - this.fontSize) / 2;
    this.baseline = Math.round((pad + ascent) * dpr) / dpr;
  }

  _ensureCtx() {
    const ctx = safeContext(this.canvas);
    this._ctx = ctx;
    return ctx;
  }

  _syncBacking(cssW, cssH) {
    const dpr = this.dpr;
    this._backingDpr = dpr;
    const canvas = this.canvas;
    if (!canvas) return;
    if (canvas.style) {
      canvas.style.width = `${cssW}px`;
      canvas.style.height = `${cssH}px`;
    }
    // Backing store is CSS size × dpr; assignment resets the 2D context.
    const bw = Math.max(0, Math.round(cssW * dpr));
    const bh = Math.max(0, Math.round(cssH * dpr));
    if (canvas.width !== bw) canvas.width = bw;
    if (canvas.height !== bh) canvas.height = bh;
    const ctx = this._ensureCtx();
    if (ctx) ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
  }

  fit(containerWidthCss, containerHeightCss) {
    this.measure();
    const cw = this.cellWidth > 0 ? this.cellWidth : 1;
    const ch = this.cellHeight > 0 ? this.cellHeight : 1;
    const boxW = Math.max(0, Number(containerWidthCss) || 0);
    const boxH = Math.max(0, Number(containerHeightCss) || 0);
    const cols = Math.max(2, Math.floor(boxW / cw));
    const rows = Math.max(1, Math.floor(boxH / ch));
    this._viewCols = cols;
    this._viewRows = rows;
    this._syncBacking(boxW, boxH);
    this.invalidate();
    return { cols, rows };
  }

  cellAt(cssX, cssY, viewportTop) {
    const cw = this.cellWidth > 0 ? this.cellWidth : 1;
    const ch = this.cellHeight > 0 ? this.cellHeight : 1;
    const cols = Math.max(1, this._viewCols | 0);
    const rows = Math.max(1, this._viewRows | 0);
    const col = Math.max(0, Math.min(cols - 1, Math.floor(Number(cssX) / cw)));
    const row = Math.max(0, Math.min(rows - 1, Math.floor(Number(cssY) / ch)));
    return { line: (viewportTop | 0) + row, col };
  }

  render(model, {
    viewportTop = 0,
    selection = null,
    focused = false,
    cursorBlinkOn = true,
  } = {}) {
    this.lastPaintedLines = 0;
    if (!model) return;
    if (currentDpr(this.canvas) !== this._backingDpr) {
      this.measure();
      this._syncBacking(Math.max(0, model.cols | 0) * this.cellWidth,
        Math.max(0, model.rows | 0) * this.cellHeight);
      this.invalidate();
    }
    const ctx = this._ensureCtx();
    if (!ctx) return;

    const dpr = this.dpr;
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    ctx.textBaseline = 'alphabetic';
    ctx.textAlign = 'left';

    const cols = Math.max(0, model.cols | 0);
    const rows = Math.max(0, model.rows | 0);
    const top = viewportTop | 0;
    const cw = this.cellWidth;
    const ch = this.cellHeight;
    const cssW = this.canvas && this.canvas.width ? this.canvas.width / dpr : cols * cw;
    const cssH = this.canvas && this.canvas.height ? this.canvas.height / dpr : rows * ch;

    const cursorAbs = (model.scrollback && model.scrollback.length | 0) +
      ((model.cursor && model.cursor.y) | 0);
    const cursorVisible = !!(model.cursor && model.cursor.visible);
    const showCursor = cursorVisible && cursorBlinkOn !== false &&
      cursorAbs >= top && cursorAbs < top + rows;
    const cursorX = showCursor ? (model.cursor.x | 0) : -1;
    const cursorMode = !showCursor || cursorX < 0 || cursorX >= cols
      ? 0
      : (focused ? 1 : 2);

    if (this._allDirty) {
      ctx.fillStyle = this.theme.background;
      ctx.fillRect(0, 0, cssW, cssH);
    } else if (this._slots.length > rows) {
      ctx.fillStyle = this.theme.background;
      ctx.fillRect(0, rows * ch, cssW, Math.max(0, cssH - rows * ch));
    }
    this._slots.length = rows;

    let painted = 0;
    for (let i = 0; i < rows; i++) {
      const absLine = top + i;
      const row = typeof model.rowAt === 'function' ? model.rowAt(absLine) : null;
      const version = row && typeof row.version === 'number' ? row.version : -1;
      const sel = selectionOnLine(selection, absLine, cols);
      const sel0 = sel ? sel.c0 : -1;
      const sel1 = sel ? sel.c1 : -1;
      const cursorHere = cursorMode !== 0 && cursorAbs === absLine ? cursorMode : 0;
      const cursorCol = cursorHere ? cursorX : -1;
      const prev = this._slots[i];
      const dirty = this._allDirty ||
        !prev ||
        prev.line !== absLine ||
        prev.version !== version ||
        prev.sel0 !== sel0 ||
        prev.sel1 !== sel1 ||
        prev.cursorCol !== cursorCol ||
        prev.cursorMode !== cursorHere;
      if (!dirty) continue;

      if (row && !row.cells && Array.isArray(row.spans)) {
        const spanLimit = typeof model.rowCols === 'function'
          ? Math.min(cols, model.rowCols(row))
          : cols;
        this._paintSlot(ctx, i, cols, row.spans, true, spanLimit, sel, cursorCol, cursorHere);
      } else {
        const cells = row && typeof model.cellsOf === 'function'
          ? (model.cellsOf(row) || [])
          : [];
        this._paintSlot(ctx, i, cols, cells, false, cols, sel, cursorCol, cursorHere);
      }
      if (prev) {
        prev.line = absLine;
        prev.version = version;
        prev.sel0 = sel0;
        prev.sel1 = sel1;
        prev.cursorCol = cursorCol;
        prev.cursorMode = cursorHere;
      } else {
        this._slots[i] = {
          line: absLine,
          version,
          sel0,
          sel1,
          cursorCol,
          cursorMode: cursorHere,
        };
      }
      painted++;
    }

    this._allDirty = false;
    this.lastPaintedLines = painted;
  }

  _paintSlot(ctx, slot, cols, source, fromSpans, spanLimit, sel, cursorCol, cursorMode) {
    // Everything a row draws stays inside its own box. Glyphs taller than the
    // em box (block elements, ❯, emoji, accented capitals, CJK fallbacks) would
    // otherwise spill into the neighbouring rows, and since a repaint clears
    // only the dirty row, the spill survived as stray pixels / a ghost line at
    // the top of the row below until that row happened to repaint.
    ctx.save();
    try {
      ctx.beginPath();
      ctx.rect(0, slot * this.cellHeight, cols * this.cellWidth, this.cellHeight);
      ctx.clip();
      this._paintSlotClipped(ctx, slot, cols, source, fromSpans, spanLimit, sel, cursorCol, cursorMode);
    } finally {
      ctx.restore();
    }
  }

  _paintSlotClipped(ctx, slot, cols, source, fromSpans, spanLimit, sel, cursorCol, cursorMode) {
    const y = slot * this.cellHeight;
    const cw = this.cellWidth;
    const ch = this.cellHeight;
    const theme = this.theme;
    const rowW = cols * cw;

    ctx.fillStyle = theme.background;
    ctx.fillRect(0, y, rowW, ch);

    if (!this._fonts || this._fontsSize !== this.fontSize || this._fontsFamily !== this.fontFamily) {
      this._refreshFonts();
    }
    this._ensurePrepCapacity(cols);
    const prepCol = this._prepCol;
    const prepWidth = this._prepWidth;
    const prepFlags = this._prepFlags;
    const prepText = this._prepText;
    const prepFg = this._prepFg;
    const prepBg = this._prepBg;
    const prepLink = this._prepLink;
    const prepUl = this._prepUl;

    // Walk spans (directly, without materializing cell objects) or cells once into
    // flat reusable row buffers, memoizing contiguous SGR (fg, bg, flags) runs
    // across the row, then draw background runs and glyphs.
    let count = 0;
    let col = 0;
    let hasPrevSgr = false;
    let prevRawFg = 0;
    let prevRawBg = 0;
    let prevFlags = 0;
    let prevFg = '';
    let prevBg = '';
    const isLight = !!theme.light;
    const list = Array.isArray(source) ? source : [];
    if (fromSpans) {
      const limit = Math.max(0, Math.min(cols, spanLimit | 0));
      for (let s = 0; s < list.length && col < limit; s++) {
        const span = list[s];
        const rawText = span && span[0] != null ? String(span[0]) : '';
        if (!rawText) continue;
        const cellFg = span && span[1] != null ? span[1] : -1;
        const cellBg = span && span[2] != null ? span[2] : -1;
        const flags = span && span[3] != null ? span[3] | 0 : 0;
        const extra = span && span[4] && typeof span[4] === 'object' ? span[4] : null;
        const link = extra && typeof extra.link === 'string' && extra.link ? extra.link : null;
        const ul = extra && typeof extra.ul === 'number' ? extra.ul : null;
        const width = flags & FLAG_WIDE ? 2 : 1;
        let fg, bg;
        if (hasPrevSgr && cellFg === prevRawFg && cellBg === prevRawBg && flags === prevFlags) {
          fg = prevFg;
          bg = prevBg;
        } else {
          fg = resolveColor(cellFg, theme, true, !!(flags & FLAG_BOLD));
          bg = resolveColor(cellBg, theme, false, false);
          if (flags & FLAG_INVERSE) {
            const swapped = fg;
            fg = bg;
            bg = swapped;
          }
          if (isLight) fg = readableForeground(fg, bg, flags & FLAG_DIM ? .7 : 1);
          hasPrevSgr = true;
          prevRawFg = cellFg;
          prevRawBg = cellBg;
          prevFlags = flags;
          prevFg = fg;
          prevBg = bg;
        }
        if (isPrintableAscii(rawText)) {
          const len = rawText.length;
          for (let j = 0; j < len; j++) {
            if (col + width > limit) {
              col = limit;
              break;
            }
            prepCol[count] = col;
            prepWidth[count] = width;
            prepFlags[count] = flags;
            prepText[count] = rawText[j];
            prepFg[count] = fg;
            prepBg[count] = bg;
            prepLink[count] = link;
            prepUl[count] = ul;
            count++;
            col += width;
          }
        } else {
          const segs = this._segmentText(rawText);
          for (let j = 0; j < segs.length; j++) {
            if (col + width > limit) {
              col = limit;
              break;
            }
            prepCol[count] = col;
            prepWidth[count] = width;
            prepFlags[count] = flags;
            prepText[count] = segs[j];
            prepFg[count] = fg;
            prepBg[count] = bg;
            prepLink[count] = link;
            prepUl[count] = ul;
            count++;
            col += width;
          }
        }
      }
    } else {
      for (let i = 0; i < list.length && col < cols; i++) {
        const cell = list[i] || {};
        const width = cell.width === 2 ? 2 : 1;
        const span = Math.min(width, cols - col);
        const flags = cell.flags | 0;
        const cellFg = cell.fg;
        const cellBg = cell.bg;
        let fg, bg;
        if (hasPrevSgr && cellFg === prevRawFg && cellBg === prevRawBg && flags === prevFlags) {
          fg = prevFg;
          bg = prevBg;
        } else {
          fg = resolveColor(cellFg, theme, true, !!(flags & FLAG_BOLD));
          bg = resolveColor(cellBg, theme, false, false);
          if (flags & FLAG_INVERSE) {
            const swapped = fg;
            fg = bg;
            bg = swapped;
          }
          if (isLight) fg = readableForeground(fg, bg, flags & FLAG_DIM ? .7 : 1);
          hasPrevSgr = true;
          prevRawFg = cellFg;
          prevRawBg = cellBg;
          prevFlags = flags;
          prevFg = fg;
          prevBg = bg;
        }
        const rawText = cell.text;
        prepCol[count] = col;
        prepWidth[count] = span;
        prepFlags[count] = flags;
        prepText[count] = typeof rawText === 'string' ? rawText : (rawText == null ? '' : String(rawText));
        prepFg[count] = fg;
        prepBg[count] = bg;
        prepLink[count] = cell.link || null;
        prepUl[count] = cell.ul == null ? null : cell.ul;
        count++;
        col += span;
      }
    }

    // Background runs: consecutive cells sharing a fill (skip default, already cleared).
    const themeBg = theme.background;
    let lastFillStyle = themeBg;
    let runBg = null;
    let runX = 0;
    let runW = 0;
    for (let k = 0; k < count; k++) {
      const bg = prepBg[k];
      const w = prepWidth[k] * cw;
      if (bg === runBg) {
        runW += w;
      } else {
        if (runW > 0 && runBg && runBg !== themeBg) {
          if (lastFillStyle !== runBg) {
            ctx.fillStyle = runBg;
            lastFillStyle = runBg;
          }
          ctx.fillRect(runX, y, runW, ch);
        }
        runBg = bg;
        runX = prepCol[k] * cw;
        runW = w;
      }
    }
    if (runW > 0 && runBg && runBg !== themeBg) {
      if (lastFillStyle !== runBg) {
        ctx.fillStyle = runBg;
        lastFillStyle = runBg;
      }
      ctx.fillRect(runX, y, runW, ch);
    }

    if (sel) {
      if (lastFillStyle !== theme.selection) {
        ctx.fillStyle = theme.selection;
        lastFillStyle = theme.selection;
      }
      ctx.fillRect(sel.c0 * cw, y, (sel.c1 - sel.c0) * cw, ch);
    }

    if (cursorMode === 1 && cursorCol >= 0) {
      if (lastFillStyle !== theme.cursor) {
        ctx.fillStyle = theme.cursor;
        lastFillStyle = theme.cursor;
      }
      ctx.fillRect(cursorCol * cw, y, cw, ch);
    }

    const fonts = this._fonts;
    const baselineY = y + this.baseline;
    const underlineY = baselineY + 2;
    const strikeY = y + ch / 2;
    const dimAlpha = isLight ? 0.7 : 0.5;
    let lastFontIdx = -1;
    let lastDim = false;
    let ulColor = null;
    let ulDim = false;
    let ulStartCol = 0;
    let ulEndCol = 0;
    let stColor = null;
    let stDim = false;
    let stStartCol = 0;
    let stEndCol = 0;
    const setFill = color => {
      if (lastFillStyle !== color) {
        ctx.fillStyle = color;
        lastFillStyle = color;
      }
    };
    const setDim = dim => {
      if (lastDim !== dim) {
        ctx.globalAlpha = dim ? dimAlpha : 1;
        lastDim = dim;
      }
    };
    const flushUnderline = () => {
      if (ulColor === null) return;
      setDim(ulDim);
      setFill(ulColor);
      ctx.fillRect(ulStartCol * cw, underlineY, (ulEndCol - ulStartCol) * cw, 1);
      ulColor = null;
    };
    const flushStrike = () => {
      if (stColor === null) return;
      setDim(stDim);
      setFill(stColor);
      ctx.fillRect(stStartCol * cw, strikeY, (stEndCol - stStartCol) * cw, 1);
      stColor = null;
    };
    for (let k = 0; k < count; k++) {
      const flags = prepFlags[k];
      if (flags & FLAG_HIDDEN) continue;
      const text = prepText[k];
      const link = prepLink[k];
      const hasGlyph = text.length > 0 && text !== ' ';
      const hasSolidUnderline = !!(flags & FLAG_UNDERLINE);
      const hasDottedUnderline = !hasSolidUnderline && link !== null;
      const hasStrike = !!(flags & FLAG_STRIKE);
      if (!hasGlyph && !hasSolidUnderline && !hasDottedUnderline && !hasStrike) continue;

      const cCol = prepCol[k];
      const cWidth = prepWidth[k];
      const x = cCol * cw;
      const onCursor = cursorMode === 1 && cellCovers(cCol, cWidth, cursorCol);
      const fg = onCursor ? themeBg : prepFg[k];
      const dim = !!(flags & FLAG_DIM);

      if (hasGlyph) {
        setDim(dim);
        const fontIdx = ((flags & FLAG_BOLD) ? 1 : 0) | ((flags & FLAG_ITALIC) ? 2 : 0);
        if (fontIdx !== lastFontIdx) {
          ctx.font = fonts[fontIdx];
          lastFontIdx = fontIdx;
        }
        setFill(fg);
        // Glyph origin is the cell's left edge (wide cells are not centered).
        ctx.fillText(text, x, baselineY);
      }
      if (hasSolidUnderline) {
        // 下划线颜色（SGR 58）优先。
        const rawUl = prepUl[k];
        const ul = rawUl !== null ? resolveColor(rawUl, theme, true, false) : fg;
        const color = isLight ? readableForeground(ul, prepBg[k], dim ? .7 : 1) : ul;
        if (ulColor === color && ulDim === dim && ulEndCol === cCol) {
          ulEndCol = cCol + cWidth;
        } else {
          flushUnderline();
          ulColor = color;
          ulDim = dim;
          ulStartCol = cCol;
          ulEndCol = cCol + cWidth;
        }
      } else if (hasDottedUnderline) {
        flushUnderline();
        // 超链接没有下划线属性时也画一条虚线，便于识别。
        const rawUl = prepUl[k];
        const ul = rawUl !== null ? resolveColor(rawUl, theme, true, false) : fg;
        setDim(dim);
        setFill(isLight ? readableForeground(ul, prepBg[k], dim ? .7 : 1) : ul);
        const cellW = cWidth * cw;
        for (let dx = 0; dx < cellW; dx += 3) ctx.fillRect(x + dx, underlineY, 1, 1);
      }
      if (hasStrike) {
        if (stColor === fg && stDim === dim && stEndCol === cCol) {
          stEndCol = cCol + cWidth;
        } else {
          flushStrike();
          stColor = fg;
          stDim = dim;
          stStartCol = cCol;
          stEndCol = cCol + cWidth;
        }
      }
    }
    flushUnderline();
    flushStrike();
    if (lastDim) ctx.globalAlpha = 1;

    if (cursorMode === 2 && cursorCol >= 0) {
      // 1px outline inside the cell; fillRect stays on device pixels after dpr scale.
      const x = cursorCol * cw;
      setFill(theme.cursor);
      ctx.fillRect(x, y, cw, 1);
      ctx.fillRect(x, y + ch - 1, cw, 1);
      ctx.fillRect(x, y, 1, ch);
      ctx.fillRect(x + cw - 1, y, 1, ch);
    }
  }
}
