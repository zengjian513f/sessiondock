#!/usr/bin/env python3
# run_validation: skip
"""Fake Codex CLI for reliable-send tests. Never a model binary.

Launched by the lifecycle launcher exactly like a real profile (`resume <sid>`
on a session the frozen inventory already lists; `-c key=value`, `--model` and
similar real flags are accepted and ignored). It renders a Codex-style
composer on the PTY the way Codex 0.154 does: a `›` input row showing a dim
rotating placeholder while empty, braille "particle" glyphs (U+2800–U+28FF,
painted in RGB colour, never dim) animated through the padding rows and the
blank cells of the input row, and a `model · cwd` status footer as the last
line (a `Working (… esc to interrupt)` status while a turn is running). It
runs a tiny raw-mode line editor (printable input, bracketed paste, C-u/C-k
clear, Backspace, Enter) and for every submitted line appends the real
rollout shape to the resumed rollout under `$SESSIONDOCK_TEST_CODEX_ROOT`:

  turn_context {model, effort, turn_id}
  event_msg task_started {turn_id}
  response_item message role=user {internal_chat_message_metadata_passthrough.turn_id,
                                   content:[{type:input_text,text}]}
  event_msg user_message {message}
  (optional --reply: response_item message role=assistant)
  event_msg task_complete {turn_id}

Options:
  --delay MS       write the turn MS milliseconds after Enter (slow TUI)
  --swallow N      drop the N-th submitted line (1-based) without any record
  --no-turn-id     omit the user record's turn identity (text still confirms)
  --duplicate      write the user record twice (ambiguous for the adapter)
  --reply          also append a synthetic assistant reply before task_complete
  --busy-footer    show Codex's "Working … esc to interrupt" status while delayed
"""
import json
import os
from pathlib import Path
import select
import sys
import termios
import time
import tty
import unicodedata
import uuid

PLACEHOLDER = "Ask Codex to do anything"
PARTICLES = ["⠁⠂⠄ ⠈⠐⠠", "⠐⠠⠁ ⠂⠄⠈", "⠄⠈⠐ ⠠⠁⠂"]
DIM = "\x1b[2m"
RESET = "\x1b[0m"
GREY = "\x1b[38;2;90;90;90m"


def parse(argv):
    options = {"sid": "", "delay": 0.0, "swallow": 0, "reply": False,
               "busy_footer": False, "no_turn_id": False, "duplicate": False,
               "model": "gpt-6-luna"}
    i = 0
    while i < len(argv):
        arg = argv[i]
        if arg == "resume" and i + 1 < len(argv):
            options["sid"] = argv[i + 1]
            i += 1
        elif arg == "--delay" and i + 1 < len(argv):
            options["delay"] = float(argv[i + 1]) / 1000.0
            i += 1
        elif arg == "--swallow" and i + 1 < len(argv):
            options["swallow"] = int(argv[i + 1])
            i += 1
        elif arg == "--no-turn-id":
            options["no_turn_id"] = True
        elif arg == "--duplicate":
            options["duplicate"] = True
        elif arg == "--reply":
            options["reply"] = True
        elif arg == "--busy-footer":
            options["busy_footer"] = True
        elif arg in ("--model", "-m") and i + 1 < len(argv):
            options["model"] = argv[i + 1]
            i += 1
        elif arg in ("-c", "--config", "--sandbox", "-s", "--profile", "-p") and i + 1 < len(argv):
            i += 1
        i += 1
    return options


def find_rollout(root, sid):
    """The rollout whose `session_meta.payload.id` is `sid`; by name first."""
    if not root or not sid:
        return ""
    fallback = ""
    for directory, _, files in os.walk(root):
        for name in sorted(files):
            if not name.endswith(".jsonl"):
                continue
            path = os.path.join(directory, name)
            if name == f"rollout-{sid}.jsonl" or (name.startswith("rollout-") and sid in name):
                return path
            if not fallback:
                try:
                    with open(path, "rb") as stream:
                        head = json.loads(stream.readline(65536))
                except (OSError, ValueError):
                    continue
                if head.get("type") == "session_meta" and (head.get("payload") or {}).get("id") == sid:
                    fallback = path
    return fallback


class Fake:
    def __init__(self, options):
        self.sid = options["sid"]
        self.options = options
        self.buffer = ""
        self.transcript = []
        self.submitted = 0
        self.queued = []
        self.turns = 0
        self.frame = 0
        self.model_menu = False
        self.status_tab = None
        self.path = find_rollout(os.environ.get("SESSIONDOCK_TEST_CODEX_ROOT", ""), self.sid)
        self.out = sys.stdout
        self.ready_at = time.monotonic() + float(os.environ.get("SESSIONDOCK_TEST_STARTUP_DELAY", "0"))

    def write(self, text):
        self.out.write(text)
        self.out.flush()

    def particles(self):
        self.frame += 1
        return GREY + PARTICLES[self.frame % len(PARTICLES)] + RESET

    def animated_padding(self):
        # Real Codex particles replace blank cells, rather than adding cells.
        count = (self.frame // 2) % 20
        return '\x1b[48;2;30;30;30m' + GREY + '⠁' * count + ' ' * (20 - count) + RESET

    def render(self, working=False):
        if self.status_tab is not None:
            fields = (['Server:  test', 'Model:  gpt-6-luna'],
                      ['Model provider:  test', 'Directory:  /work'],
                      ['ChatGPT workspace:  11111111-2222-4333-8444-555555555555',
                       'Session:  ' + self.sid])[self.status_tab]
            self.write('\x1b[2J\x1b[H' + '\r\n'.join([
                '>_ Session status                 v0.174.0', 'Overview  Configuration  Session',
                *fields, '←/→ tabs · ↑/↓/j/k select · c copy all · u usage settings · esc close']))
            return
        if self.model_menu:
            self.write('\x1b[2J\x1b[H' + '\r\n'.join([
                '  Select Model and Effort', '',
                '› 1. GPT-6-Luna (current)    Fast and affordable model.',
                '  2. GPT-5.6-Luna           Older fast and efficient model.', '',
                '  enter select · esc back']))
            return
        if time.monotonic() < self.ready_at:
            # Codex 0.155.1 exposes its editable composer before startup has
            # completed. Paste works here, but Enter does not submit it.
            shown = ('[Pasted Content %d chars]' % len(self.buffer)) if self.buffer else PLACEHOLDER
            self.write('\x1b[2J\x1b[H' + '\r\n'.join([
                '╭────────────────────────────────────────────╮',
                '│ >_ OpenAI Codex (v0.155.1)                  │',
                '│ model:     loading   /model to change      │',
                '│ directory: /test                           │',
                '╰────────────────────────────────────────────╯', '',
                '› ' + shown, '', '  ? for shortcuts']))
            self.write('\x1b[7;%dH' % (3 + (len(shown) if self.buffer else 0)))
            return
        collapsed = os.environ.get('SESSIONDOCK_TEST_COLLAPSED_PASTE') and len(self.buffer) > 1000
        if os.environ.get('SESSIONDOCK_TEST_FOOTERLESS_PASTE') and '\n' in self.buffer and not collapsed:
            # Codex can keep this layout indefinitely: paragraphs, no footer,
            # and the cursor on the blank line after a newline-terminated paste.
            # Do not truncate to 72 chars like the ordinary compact fixture.
            cols, rows = os.get_terminal_size()
            parts = []
            for paragraph in self.buffer.split('\n'):
                part, width = '', 0
                for char in paragraph:
                    cells = 2 if unicodedata.east_asian_width(char) in ('W', 'F') else 1
                    if width + cells > cols - 2:
                        parts.append(part)
                        part, width = '', 0
                    part += char
                    width += cells
                parts.append(part)
            footer_paste = os.environ.get('SESSIONDOCK_TEST_FOOTER_PASTE_FILE')
            footer_paste = footer_paste and os.path.exists(footer_paste)
            scrolled = footer_paste and os.environ.get('SESSIONDOCK_TEST_SCROLLED_PASTE')
            clipped = scrolled and len(parts) > rows - 5
            if clipped:
                with open(os.environ['SESSIONDOCK_TEST_FOOTER_PASTE_FILE'] + '.scrolled', 'w') as proof:
                    proof.write('prompt marker outside visible editor\n')
            parts = parts[-(rows - (5 if footer_paste else 2)):]
            lines = ['', '', ('  ' if clipped else '› ') + parts[0]] + ['  ' + part for part in parts[1:]]
            self.frame += 1
            if os.environ.get('SESSIONDOCK_TEST_ANIMATED_PADDING'):
                lines = [line + self.animated_padding() if len(line.encode('utf-8')) < cols - 20 else line
                         for line in lines]
            if scrolled:
                lines[2:] = ['\x1b[48;2;30;30;30m' + line + '\x1b[K\x1b[0m' for line in lines[2:]]
            self.write('\x1b[2J\x1b[H' + '\r\n'.join(lines))
            if footer_paste:
                self.write('\r\n\r\n%s low · /test · Context 0%% used' % self.options['model'])
            column = 3 + sum(2 if unicodedata.east_asian_width(c) in ('W', 'F') else 1 for c in parts[-1])
            self.write('\x1b[%d;%dH' % (len(lines), min(column, cols)))
            return
        lines = ["FAKE_CODEX_TUI sid=[%s]" % self.sid]
        if os.environ.get('SESSIONDOCK_TEST_QUOTED_READY'):
            lines.extend([
                '• Ran diagnostic capture',
                '  └',
                '      GPT-6-Astra medium · /test · Context 32% used · Ready · Full Access',
                '      ? for shortcuts                 ⚠ 1 warning · f2 to view',
                '    + 20 lines (ctrl+t to expand)',
                '',
            ])
        for text in self.transcript[-4:]:
            parts = text.split("\n")
            lines.append("> " + parts[0])
            lines.extend("  " + part for part in parts[1:])
        lines.append("")
        queue_file = os.environ.get('SESSIONDOCK_TEST_QUEUE_FILE')
        queue_mode = ''
        if queue_file and os.path.exists(queue_file):
            from pathlib import Path
            queue_mode = Path(queue_file).read_text()
        busy_warning = (os.environ.get('SESSIONDOCK_TEST_BUSY_WARNING')
                        and not getattr(self, 'idle_after_interrupt', False)
                        and queue_mode != 'idle-hidden')
        if working or busy_warning:
            lines.append("• Working (1s • esc to interrupt)")
        if self.queued and queue_mode and queue_mode != 'idle-hidden':
            mode = queue_mode
            lines.append('• Messages to be submitted after next tool call (press esc to interrupt and send immediately)')
            visible = self.queued[:1] if mode == 'one' else self.queued
            for text in visible:
                # Exercise CJK and wrapped queue rows without relying on PTY width.
                chunks = [part[i:i+18] for part in text.split('\n') for i in range(0, len(part), 18)]
                lines.append('  ↳ ' + chunks[0])
                lines.extend('    ' + part for part in chunks[1:])
            if mode == 'quoted':
                lines.append('• This was quoted tool output, not the live queue')
        lines.append(self.particles())
        prompt_row = len(lines) + 1
        if self.buffer:
            # A long paste must not scroll › or the model footer off the 36-row
            # PTY; inspect_codex needs both on the captured screen.
            shown = self.buffer if len(self.buffer) <= 72 else self.buffer[-72:]
            if collapsed:
                shown = "[Pasted Content %d chars]" % len(self.buffer)
            parts = shown.split("\n")
            lines.append("› " + parts[0])
            lines.extend("  " + part for part in parts[1:])
            if os.environ.get('SESSIONDOCK_TEST_ANIMATED_PADDING'):
                for index in range(prompt_row - 1, len(lines)):
                    lines[index] += self.animated_padding()
        else:
            parts = [""]
            lines.append("› " + DIM + PLACEHOLDER + RESET + "   " + GREY + "⠁⠂" + RESET)
        lines.append(self.particles())
        lines.append("")
        if busy_warning:
            lines.append("%s low · /test · Context 27%% used · Working · Full Access" % self.options['model'])
            lines.append("  ? for shortcuts                         1 warning · f2 to view")
        else:
            lines.append("%s low · %s" % (self.options["model"], os.getcwd()))
        self.write("\x1b[2J\x1b[H" + "\r\n".join(lines))
        column = 3 + len(parts[-1])
        self.write("\x1b[%d;%dH" % (prompt_row + len(parts) - 1, column))
        if busy_warning and not self.buffer:
            # During a busy redraw the hidden cursor can be parked in the
            # padding above the editor. The status bar still anchors it.
            self.write("\x1b[?25l\x1b[%d;1H" % (prompt_row - 1))

    def stamp(self):
        return time.strftime("%Y-%m-%dT%H:%M:%S", time.gmtime()) + ".%03dZ" % int((time.time() % 1) * 1000)

    def record(self, text):
        if not self.path:
            return
        self.turns += 1
        turn = str(uuid.uuid4())
        user = {"type": "message", "role": "user",
                "content": [{"type": "input_text", "text": text}]}
        if not self.options["no_turn_id"]:
            user["internal_chat_message_metadata_passthrough"] = {
                "turn_id": turn, "create_time": time.time(), "content_item_kinds": ["input_text"]}
        rows = [
            {"timestamp": self.stamp(), "type": "turn_context",
             "payload": {"cwd": os.getcwd(), "model": self.options["model"], "effort": "low",
                         "turn_id": turn}},
            {"timestamp": self.stamp(), "type": "event_msg",
             "payload": {"type": "task_started", "turn_id": turn}},
            {"timestamp": self.stamp(), "type": "response_item", "payload": user},
            {"timestamp": self.stamp(), "type": "event_msg",
             "payload": {"type": "user_message", "message": text}},
        ]
        if self.options["duplicate"]:
            rows.append({"timestamp": self.stamp(), "type": "response_item", "payload": dict(user)})
        if self.options["reply"]:
            rows.append({"timestamp": self.stamp(), "type": "response_item",
                         "payload": {"type": "message", "role": "assistant", "phase": "final_answer",
                                     "internal_chat_message_metadata_passthrough": {"turn_id": turn},
                                     "content": [{"type": "output_text", "text": "OK: " + text}]}})
        rows.append({"timestamp": self.stamp(), "type": "event_msg",
                     "payload": {"type": "task_complete", "turn_id": turn, "duration_ms": 5,
                                 "last_agent_message": "OK: " + text if self.options["reply"] else None}})
        with open(self.path, "a", encoding="utf-8") as stream:
            for row in rows:
                stream.write(json.dumps(row, ensure_ascii=False) + "\n")
            stream.flush()
            os.fsync(stream.fileno())

    def submit(self):
        if time.monotonic() < self.ready_at:
            return
        text = self.buffer
        self.buffer = ""
        if not text.strip():
            self.render()
            return
        self.idle_after_interrupt = False
        if text.rstrip() == '/model':
            # Like Codex, open a local menu without writing a native turn.
            self.model_menu = True
            self.render()
            return
        if text.startswith('/rename '):
            # Real Codex persists the name before creating any rollout.
            # A local command must not manufacture native history/binding.
            from pathlib import Path
            root = Path(os.environ['SESSIONDOCK_TEST_CODEX_ROOT'])
            if rejected := os.environ.get('SESSIONDOCK_TEST_RENAME_REJECT_FILE'):
                if Path(rejected).exists():
                    with Path(rejected + '.attempts').open('a') as stream:
                        stream.write(text + '\n')
                    self.transcript.append('Rename failed')
                    self.render()
                    return
            if not self.sid:
                self.sid = str(uuid.uuid4())
            self.thread_name = text[len('/rename '):].strip()
            with (root.parent / 'session_index.jsonl').open('a') as stream:
                stream.write(json.dumps({'id': self.sid, 'thread_name': self.thread_name,
                                         'updated_at': self.stamp()}, ensure_ascii=False) + '\n')
            if trace := os.environ.get('SESSIONDOCK_TEST_SUBMISSIONS'):
                with open(trace + '.commands', 'a') as stream:
                    stream.write(json.dumps({'command': text, 'sid': self.sid, 'rollout_exists': bool(self.path)}) + '\n')
            self.render()
            return
        if text == '/status':
            from pathlib import Path
            if trace := os.environ.get('SESSIONDOCK_TEST_STATUS_LOG'):
                with open(trace, 'a') as stream:
                    stream.write('/status\n')
            if hidden := os.environ.get('SESSIONDOCK_TEST_STATUS_HIDE_FILE'):
                if Path(hidden).exists():
                    self.render()
                    return
            if not self.sid:
                self.sid = str(uuid.uuid4())
                self.new_thread_identified = True
            if marker := os.environ.get('SESSIONDOCK_TEST_STATUS_MODAL_FILE'):
                if Path(marker).exists():
                    self.status_tab = 0
                    self.render()
                    return
            self.transcript.append('Session: ' + self.sid)
            self.render()
            return
        if os.environ.get('SESSIONDOCK_TEST_COMMAND_DISPATCH'):
            from pathlib import Path
            manifest = json.loads((Path(__file__).parent / 'fixtures' / 'codex_send_commands.json').read_text())
            commands = {row['name']: row['inline_args'] for row in manifest['commands']}
            commands.update({'fast': False, 'goooal': True})
            first = text.split('\n', 1)[0].split(maxsplit=1)
            name = first[0][1:] if first and first[0].startswith('/') and text.startswith('/') else ''
            if name in commands and (len(first) == 1 or commands[name]):
                if trace := os.environ.get('SESSIONDOCK_TEST_COMMAND_LOG'):
                    with open(trace, 'a') as stream:
                        stream.write(json.dumps({'text': text}) + '\n')
                # Commands may invoke work, but native input is transformed.
                args = text[len(name) + 1:].strip()
                if name == 'init':
                    self.record('Synthetic initialization prompt')
                elif name == 'plan' and args:
                    self.record(args)
                elif name == 'review' and args:
                    self.record('Synthetic review: ' + args)
                self.transcript.append('LOCAL_COMMAND ' + text.split('\n', 1)[0])
                self.render()
                return
        if not self.path and (getattr(self, 'thread_name', None) or getattr(self, 'new_thread_identified', False)):
            from pathlib import Path
            root = Path(os.environ['SESSIONDOCK_TEST_CODEX_ROOT'])
            self.path = root / ('rollout-' + self.sid + '.jsonl')
            self.path.write_text(json.dumps({'type': 'session_meta', 'payload': {
                'id': self.sid, 'cwd': os.getcwd(), 'timestamp': self.stamp()}}) + '\n')
            self.native_hold = self.path.open('a')
        if trace := os.environ.get('SESSIONDOCK_TEST_SUBMISSIONS'):
            with open(trace, 'a', encoding='utf-8') as stream:
                stream.write(json.dumps({'text': text}) + '\n')
        if os.environ.get('SESSIONDOCK_TEST_STATUS_EPHEMERAL'):
            self.transcript = [line for line in self.transcript if not line.startswith('Session: ')]
        self.transcript.append(text)
        self.submitted += 1
        if self.options["swallow"] == self.submitted:
            self.render()
            return
        if self.options["delay"] > 0:
            self.render(working=self.options["busy_footer"])
            time.sleep(self.options["delay"])
        queue_file = os.environ.get('SESSIONDOCK_TEST_QUEUE_FILE')
        if queue_file and os.path.exists(queue_file):
            self.queued.append(text.strip())
        else:
            self.record(text.strip())
        self.render()

    def run(self):
        fd = sys.stdin.fileno()
        saved = termios.tcgetattr(fd)
        tty.setraw(fd)
        try:
            if os.environ.get('SESSIONDOCK_TEST_STATUS_EPHEMERAL'):
                self.write('\x1b[?1049h')
            self.write("\x1b[?2004h")  # bracketed paste on, like Codex
            self.render()
            pending = b""
            paste = None
            while True:
                if (os.environ.get('SESSIONDOCK_TEST_ANIMATED_PADDING') or os.environ.get('SESSIONDOCK_TEST_STARTUP_DELAY') or os.environ.get('SESSIONDOCK_TEST_QUEUE_FILE')) and not select.select([fd], [], [], .03)[0]:
                    queue_file = os.environ.get('SESSIONDOCK_TEST_QUEUE_FILE')
                    if self.queued and queue_file and not os.path.exists(queue_file):
                        for text in self.queued:
                            self.record(text)
                        self.queued.clear()
                    self.render()
                    continue
                chunk = os.read(fd, 4096)
                if not chunk:
                    return 0
                pending += chunk
                while pending:
                    if self.status_tab is not None:
                        right = pending.startswith((b"\x1b[C", b"\x1bOC"))
                        key = "Right" if right else "Escape" if pending[:1] == b"\x1b" else "other"
                        marker = Path(os.environ['SESSIONDOCK_TEST_STATUS_MODAL_FILE'])
                        with marker.with_suffix('.keys').open('a') as trace:
                            print(key, file=trace)
                        pending = pending[3 if right else 1:]
                        if right and marker.read_text() == 'foreign':
                            self.status_tab, self.model_menu = None, True
                        elif right:
                            self.status_tab = (self.status_tab + 1) % 3
                        elif key == "Escape":
                            self.status_tab = None
                        self.render()
                        continue
                    if self.model_menu and (marker := os.environ.get('SESSIONDOCK_TEST_STATUS_MODAL_FILE')):
                        with Path(marker).with_suffix('.keys').open('a') as trace:
                            print("unexpected foreign-menu input", file=trace)
                    if paste is not None:
                        end = pending.find(b"\x1b[201~")
                        if end < 0:
                            paste += pending
                            pending = b""
                            break
                        paste += pending[:end]
                        pending = pending[end + 6:]
                        self.buffer += paste.decode("utf-8", "replace").replace("\r", "\n")
                        paste = None
                        self.render()
                        continue
                    if pending.startswith(b"\x1b[200~"):
                        paste = b""
                        pending = pending[6:]
                        continue
                    byte = pending[:1]
                    if byte == b"\x1b":
                        if self.model_menu:
                            self.model_menu = False
                            self.render()
                        elif (self.queued and (queue_file := os.environ.get('SESSIONDOCK_TEST_QUEUE_FILE'))
                              and Path(queue_file).read_text() == 'merge-first-two'):
                            # Codex Esc flushes pending steers into one native user
                            # record. Leave later input queued to check exact scope.
                            self.record('\n'.join(self.queued[:2]))
                            del self.queued[:2]
                            self.render()
                        elif os.environ.get('SESSIONDOCK_TEST_QUEUE_INTERRUPT') and (self.queued or getattr(self, 'steer_turn', None)):
                            # First Esc consumes the queue as a steer; second
                            # aborts it before Codex writes any user record.
                            turn = getattr(self, 'steer_turn', None) or str(uuid.uuid4())
                            rows = [{'timestamp': self.stamp(), 'type': 'event_msg',
                                     'payload': {'type': 'turn_aborted', 'turn_id': turn, 'reason': 'interrupted'}}]
                            if not getattr(self, 'steer_turn', None):
                                self.steer_turn = str(uuid.uuid4())
                                rows.append({'timestamp': self.stamp(), 'type': 'event_msg',
                                             'payload': {'type': 'task_started', 'turn_id': self.steer_turn}})
                                self.queued.clear()
                            else:
                                self.steer_turn = None
                                self.idle_after_interrupt = True
                            with open(self.path, 'a') as stream:
                                for row in rows:
                                    stream.write(json.dumps(row) + '\n')
                            self.render()
                        cut = 1
                        if len(pending) > 1 and pending[1:2] == b"[":
                            cut = 2
                            while cut < len(pending) and not (0x40 <= pending[cut] <= 0x7e):
                                cut += 1
                            cut += 1
                        pending = pending[cut:]
                        continue
                    if byte in (b"\r", b"\n"):
                        pending = pending[1:]
                        if self.model_menu:
                            self.model_menu = False
                            self.render()
                            continue
                        self.submit()
                        continue
                    if byte == b"\x15":  # C-u
                        pending = pending[1:]
                        self.buffer = ""
                        self.render()
                        continue
                    if byte == b"\x0b":  # C-k
                        pending = pending[1:]
                        self.render()
                        continue
                    if byte == b"\x7f":
                        pending = pending[1:]
                        self.buffer = self.buffer[:-1]
                        self.render()
                        continue
                    if byte in (b"\x03", b"\x04"):
                        return 0
                    cut = next((i for i, b in enumerate(pending) if b < 0x20 or b == 0x7f), len(pending))
                    if cut == 0:
                        pending = pending[1:]
                        continue
                    try:
                        text = pending[:cut].decode("utf-8")
                    except UnicodeDecodeError as error:
                        if error.start == 0:
                            pending = pending[1:]
                            continue
                        if error.end >= cut and cut == len(pending):
                            text = pending[:error.start].decode("utf-8")
                            cut = error.start
                            if not text:
                                break
                        else:
                            text = pending[:cut].decode("utf-8", "replace")
                    pending = pending[cut:]
                    self.buffer += text
                    self.render()
        finally:
            termios.tcsetattr(fd, termios.TCSADRAIN, saved)
            self.write("\x1b[?2004l")


if __name__ == "__main__":
    sys.exit(Fake(parse(sys.argv[1:])).run())
