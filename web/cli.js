'use strict';

/**
 * 前端 CLI 行为的公共基类。
 *
 * 选择题按键、取消键和连按 Esc 的含义由具体 CLI 实现决定。
 */
class SessionDockCli {
  constructor(source, name, icon, color) {
    this.source = source;
    this.name = name;
    this.icon = icon;
    this.color = color;
  }

  // SessionDock 能读取它的原生对话记录；否则控制台就是看回复的地方。
  get nativeHistory() {
    return true;
  }

  questionAnswerKeys(_prompt, _optionIndex) {
    return null;
  }

  canAnswerQuestionForm(_prompt) {
    return false;
  }

  questionFormAnswerKeyGroups(_prompt, _optionIndexes) {
    return null;
  }

  questionCancelKeys() {
    return ['Escape'];
  }

  repeatedEscape(_now, _previousAt, _context = {}) {
    return { rewind: false, nextAt: -Infinity };
  }
}

class ClaudeCli extends SessionDockCli {
  constructor() {
    super('claude', 'Claude', 'i-claude', 'var(--claude)');
  }

  // Claude Code 2.1.28x 的问题菜单：选项后追加 "Type something." 与
  // "Chat about this"。Up 在第一个选项处循环到 "Type something."，Down 夹在
  // "Chat about this"；光标停在文本行时数字键与 Left/Right 会被当成输入。
  // 先 Down 夹到底、再 Up×2 回到最后一个真实选项，此后的按键与原生终端或
  // 另一网页先前把光标移到哪里无关（真实 TUI 实测）。
  questionOptionRowKeys(optionCount) {
    return [...Array(optionCount + 2).fill('Down'), 'Up', 'Up'];
  }

  questionAnswerKeys(prompt, optionIndex) {
    const options = prompt?.questions?.[0]?.options || [];
    if (!options[optionIndex] || optionIndex >= 9) return null;
    if (prompt?.kind === 'folder_trust') return options[optionIndex]?.keys || null;
    // 在真实选项行上按数字即选中并提交。
    return [...this.questionOptionRowKeys(options.length), String(optionIndex + 1)];
  }

  canAnswerQuestionForm(prompt) {
    const questions = prompt?.questions;
    return Array.isArray(questions) && questions.length > 1
      && questions.every(q => !q?.multiple && q?.options?.length);
  }

  questionFormAnswerKeyGroups(prompt, optionIndexes) {
    const questions = prompt?.questions;
    if (!this.canAnswerQuestionForm(prompt) || !Array.isArray(optionIndexes)
        || optionIndexes.length !== questions.length) return null;
    const most = Math.max(...questions.map(q => q.options.length));
    // Left 只在选项行上切题，且在第一题夹住：每次先回到选项行再 Left，
    // 从任意一题或 Review 页都能回到第一题。
    const groups = questions.map(() => [...this.questionOptionRowKeys(most), 'Left']);
    for (let i = 0; i < questions.length; i++) {
      const optionIndex = optionIndexes[i];
      const options = questions[i].options;
      if (!Number.isInteger(optionIndex) || !options[optionIndex]) return null;
      // 选项菜单会循环，不能靠 Up 夹到顶：从夹住的 "Chat about this"
      // 往上数到目标项。Enter 选中后自动进入下一题，最后一题进入 Review。
      groups.push([...Array(options.length + 2).fill('Down'),
        ...Array(options.length + 1 - optionIndex).fill('Up'), 'Enter']);
    }
    // Review 页两项循环，光标可能留在 Cancel；数字 1 直接提交。
    groups.push(['1']);
    return groups;
  }

  repeatedEscape(now, previousAt, context = {}) {
    // 运行中 Esc 是中断，对话框中 Esc 是取消；两者都不是 rewind 的第一击。
    if (context.busy || context.empty === false) {
      return { rewind: false, nextAt: -Infinity };
    }
    const rewind = now - previousAt <= 650;
    return { rewind, nextAt: rewind ? -Infinity : now };
  }
}

class CodexCli extends SessionDockCli {
  constructor() {
    super('codex', 'Codex', 'i-codex', 'var(--codex)');
  }

  questionAnswerKeys(prompt, optionIndex) {
    const options = prompt?.questions?.[0]?.options || [];
    if (!options[optionIndex] || optionIndex >= 9) return null;
    // Command approvals are TUI-only and advertise stable mnemonic keys.  Use
    // those instead of assuming they share request_user_input's numeric menu.
    if (prompt?.kind === 'folder_trust') return options[optionIndex]?.keys || null;
    if (prompt?.kind === 'approval') {
      const key = options[optionIndex]?.key;
      return key ? [key] : null;
    }
    // Codex 的问题菜单会循环选择，不能照搬 Claude 的“多按 Up 夹到
    // 第一项”。菜单原生支持数字直选且立即提交，位置不受另一网页或
    // 原生终端先前移动光标的影响。request_user_input 目前最多三个选项。
    return [String(optionIndex + 1)];
  }

  repeatedEscape(now, previousAt, context = {}) {
    // Codex 官方语义：运行/询问中单 Esc 中断；空输入双 Esc 进入上一条
    // 用户消息的编辑与 fork 界面。
    if (context.busy || context.empty === false) {
      return { rewind: false, nextAt: -Infinity };
    }
    const rewind = now - previousAt <= 650;
    return { rewind, nextAt: rewind ? -Infinity : now };
  }

  // Codex 的 follow-up 已经写入当前 TUI，由 TUI 自己排队。Esc 只中断
  // 当前回合；服务端回执继续等待对应的原生用户记录。
}

class GrokCli extends SessionDockCli {
  constructor() {
    super('grok', 'Grok', 'i-grok', 'var(--grok)');
  }

}

// OpenCode 的会话由服务端从它的 SQLite 镜像成原生记录；按键行为沿用基类。
class OpencodeCli extends SessionDockCli {
  constructor() {
    super('opencode', 'OpenCode', 'i-opencode', 'var(--opencode)');
  }
}

// Agy 的原生完整 transcript 由服务端只读投影，交互按键沿用基类。
class AgyCli extends SessionDockCli {
  constructor() {
    super('agy', 'Agy', 'i-agy', 'var(--agy)');
  }
}

class KiroCli extends SessionDockCli {
  constructor() {
    super('kiro', 'Kiro', 'i-kiro', 'var(--kiro)');
  }
}

class CodebuddyCli extends SessionDockCli {
  constructor() {
    super('codebuddy', 'CodeBuddy', 'i-codebuddy', 'var(--codebuddy)');
  }
}

class DroidCli extends SessionDockCli {
  constructor() { super('droid', 'Droid', 'i-droid', 'var(--droid)'); }
}

const SESSIONDOCK_CLIS = Object.freeze({
  codex: new CodexCli(),
  kiro: new KiroCli(),
  codebuddy: new CodebuddyCli(),
  droid: new DroidCli(),
  agy: new AgyCli(),
  grok: new GrokCli(),
  claude: new ClaudeCli(),
  opencode: new OpencodeCli(),
});

function sessionSourceOf(sourceOrUid) {
  if (!sourceOrUid) return '';
  if (typeof sourceOrUid === 'object') {
    if (sourceOrUid.source) return String(sourceOrUid.source);
    sourceOrUid = sourceOrUid.uid || '';
  }
  const value = String(sourceOrUid || '');
  let source = value.split(':', 1)[0];
  if (source === 'tmux') {
    source = value.match(/^tmux:sessiondock-(claude|codex|grok|opencode|agy|kiro|codebuddy|droid)-/)?.[1] || source;
  }
  return source;
}

// 尚未落盘的新建启动（tmux:<名称>）从待定行取来源，使其与落盘后的行一致。
function pendingLaunchSource(uid) {
  if (typeof T === 'undefined' || !Array.isArray(T.pending)) return '';
  const name = String(uid).slice('tmux:'.length);
  return T.pending.find(row => row.name === name)?.source || '';
}

function sessionHasChatView(sourceOrUid, node = nodeOf(sourceOrUid)) {
  let source = sessionSourceOf(sourceOrUid);
  if (source === 'tmux') source = pendingLaunchSource(sourceOrUid);
  if (!SESSIONDOCK_CLIS[source]) return true;
  const capabilities = HUB_MODE ? observedNodeCapabilities.get(node) || Nodes.capabilities[node] : nodeCapabilities();
  return capabilities?.cli_chat_sources?.includes(source) ?? !['kiro', 'codebuddy', 'droid'].includes(source);
}

function sessiondockCli(sourceOrUid) {
  const source = sessionSourceOf(sourceOrUid);
  return SESSIONDOCK_CLIS[source] || null;
}

// 供 app.js、term.js 以及 headless 回归共同使用。
Object.assign(globalThis, {
  SessionDockCli, ClaudeCli, CodexCli, GrokCli, OpencodeCli, AgyCli, KiroCli, CodebuddyCli, DroidCli,
  SESSIONDOCK_CLIS, sessionSourceOf, sessionHasChatView, sessiondockCli,
});
if (typeof window !== 'undefined') {
  window.KiroCli = typeof NativeSdkView !== 'undefined' && typeof NativeSdkView.create === 'function'
    ? NativeSdkView.create('kiro') : SESSIONDOCK_CLIS.kiro;
}
if (typeof window !== 'undefined') {
  window.CodebuddyCli = typeof NativeSdkView !== 'undefined' && typeof NativeSdkView.create === 'function'
    ? NativeSdkView.create('codebuddy') : SESSIONDOCK_CLIS.codebuddy;
}

if (typeof window !== 'undefined') window.DroidCli = typeof NativeSdkView !== 'undefined' ? NativeSdkView.create('droid') : SESSIONDOCK_CLIS.droid;
