#!/usr/bin/env python3
# run_validation: skip
"""Fake Claude CLI for reliable-send tests. Never a model binary.

Launched by the lifecycle launcher exactly like a real profile
(`--session-id <uuid>` for new sessions, `--resume <sid>` for resumes). It
renders a Claude-like composer on the PTY (two rules and a `❯` row), runs a
tiny raw-mode line editor (printable input, bracketed paste, C-u/C-k clear,
Backspace, Enter), and for every submitted line appends a synthetic Claude
`user` JSONL record (uuid, parentUuid chain, sessionId, message.content = the
line) to `$SESSIONDOCK_TEST_CLAUDE_ROOT/project-history/<sid>.jsonl`. Options:

  --delay MS       write the record MS milliseconds after Enter (busy TUI)
  --swallow N      drop the N-th submitted line (1-based) without any record
  --reply          also append a synthetic assistant reply after each user record
  --busy-footer    show Claude's "esc to interrupt" footer while delayed

With `$SESSIONDOCK_TEST_CLAUDE_QUESTION` set, a JSON file at that path
(`{"questions": [{"question", "options": [label…]}], "tab", "cursors",
"review"}`) opens an AskUserQuestion menu on the next input. It models the
navigation measured on Claude Code 2.1.283: each question lists its options,
then "Type something." and "Chat about this"; Up wraps from the first option
to the text row, Down stops on the chat row; the text row takes digits and
Left/Right as text; Left/Right switch questions only from an option row and
stop at the first question and at Review; Enter or an option's digit answers
and moves on (a single question submits at once); Review's two rows wrap and
`1` submits. The outcome is written to `<path>.answers`.

While the file at `$SESSIONDOCK_TEST_CLAUDE_QUEUE` exists, a delayed line is
first recorded as Claude's `queue-operation` enqueue at Enter, and its `remove`
precedes the user record, the way a busy Claude holds input in its own queue.

While the file at `$SESSIONDOCK_TEST_CLAUDE_ESC_RESTORE` exists, a bare Esc puts
the last submitted line back into the editor and keeps its user record, the
way Claude Code 2.1.284 answers an Esc pressed before any model output; lines
submitted meanwhile get no `--reply`.

While the file at `$SESSIONDOCK_TEST_CLAUDE_REWIND` exists, a bare Esc stands
for Claude's double-Esc "restore conversation" to before the last recorded
input: that input leaves the transcript and returns to the editor, nothing is
written, and the next input chains to the record before it (Claude Code
2.1.284 keeps the rewound leaf in memory only).

With `$SESSIONDOCK_TEST_CLAUDE_NOTICE` set, the file at that path is watched
from startup; once it appears its text is appended as a Claude `system`
informational record (the startup notice a SessionStart hook leaves before any
input, which creates the native history) and the file is removed.
"""
import json
import os
import select
import sys
import termios
import textwrap
import threading
import time
import tty
import uuid

RULE = "─" * 48


def parse(argv):
    options = {"sid": "", "delay": 0.0, "swallow": 0, "reply": False,
               "busy_footer": False, "collapse_paste": False}
    i = 0
    while i < len(argv):
        arg = argv[i]
        if arg in ("--session-id", "--resume") and i + 1 < len(argv):
            options["sid"] = argv[i + 1]
            i += 1
        elif arg == "--delay" and i + 1 < len(argv):
            options["delay"] = float(argv[i + 1]) / 1000.0
            i += 1
        elif arg == "--swallow" and i + 1 < len(argv):
            options["swallow"] = int(argv[i + 1])
            i += 1
        elif arg == "--reply":
            options["reply"] = True
        elif arg == "--busy-footer":
            options["busy_footer"] = True
        elif arg == "--collapse-paste":
            options["collapse_paste"] = True
        elif arg in ("--settings", "--model", "--effort") and i + 1 < len(argv):
            i += 1
        i += 1
    return options


class Fake:
    def __init__(self, options):
        self.sid = options["sid"]
        self.options = options
        self.buffer = ""
        self.collapsed_paste = None
        self.transcript = []
        self.parent = None
        self.submitted = 0
        self.last_submitted = ""
        # (text, parent before its record) of every recorded input, for rewinds.
        self.inputs = []
        self.menu = None
        root = os.environ.get("SESSIONDOCK_TEST_CLAUDE_ROOT", "")
        project = os.environ.get("SESSIONDOCK_TEST_CLAUDE_PROJECT", "project-history")
        self.path = os.path.join(root, project, f"{self.sid}.jsonl") if root and self.sid else ""
        # A resumed session chains from the file's last record like the real
        # CLI does; a second root would be a separate branch the read model
        # never shows as the active timeline's new input.
        if self.path and os.path.isfile(self.path):
            for line in reversed(open(self.path, encoding="utf-8").read().splitlines()):
                try:
                    record = json.loads(line)
                except ValueError:
                    continue
                if isinstance(record, dict) and record.get("uuid"):
                    self.parent = record["uuid"]
                    break
        self.out = sys.stdout

    def write(self, text):
        self.out.write(text)
        self.out.flush()

    def render(self, footer=""):
        lines = ["FAKE_CLAUDE_READY sid=[%s]" % self.sid]
        for text in self.transcript[-4:]:
            lines.extend(("> " + text).splitlines())
        lines.append("")
        lines.append(RULE)
        # Let the terminal compute the cursor position: multiline attachments,
        # wrapping and wide Unicode glyphs make string lengths/row counts wrong.
        # Preserve the actual composer cursor while drawing its bottom rule.
        # Keep the fake editor inside the PTY viewport for long report prompts.
        # The input buffer (and the native user record) still holds the full text.
        visible = (f"[Pasted text #1 +{self.collapsed_paste} lines]"
                   if self.collapsed_paste is not None else self.buffer)
        if len(visible) > 160:
            visible = "…" + visible[-160:].replace("\n", " ")
        body = "\r\n".join(lines) + "\r\n❯ " + visible.replace("\n", "\r\n")
        self.write("\x1b[2J\x1b[H" + body + "\x1b7\r\n" + RULE
                   + ("\r\n" + footer if footer else "") + "\x1b8")

    def slow_repaint(self):
        """A busy CLI can take seconds to repaint a paste; input queued meanwhile
        (Enter) is handled afterwards. `$SESSIONDOCK_TEST_PASTE_DELAY` names a
        file holding that delay in milliseconds; absent means no delay."""
        path = os.environ.get("SESSIONDOCK_TEST_PASTE_DELAY", "")
        try:
            delay = float(open(path).read()) / 1000.0 if path else 0.0
        except (OSError, ValueError):
            delay = 0.0
        if delay > 0:
            time.sleep(delay)

    @staticmethod
    def now():
        return time.strftime("%Y-%m-%dT%H:%M:%S", time.gmtime()) + ".%03dZ" % int((time.time() % 1) * 1000)

    def queue_operation(self, operation, text):
        return {"type": "queue-operation", "operation": operation, "sessionId": self.sid,
                "timestamp": self.now(), "content": text}

    def append(self, rows):
        os.makedirs(os.path.dirname(self.path), exist_ok=True)
        with open(self.path, "a", encoding="utf-8") as stream:
            stream.write("".join(json.dumps(row, ensure_ascii=False) + "\n" for row in rows))
            stream.flush()
            os.fsync(stream.fileno())

    def record(self, text, before=()):
        if not self.path:
            return
        now = self.now()
        self.inputs.append((text, self.parent))
        user_uuid = str(uuid.uuid4())
        rows = [*before, {
            "type": "user", "uuid": user_uuid, "parentUuid": self.parent,
            "sessionId": self.sid, "cwd": os.getcwd(), "timestamp": now,
            "isSidechain": False, "userType": "external", "version": "fake-2.1",
            "message": {"role": "user", "content": text},
        }]
        self.parent = user_uuid
        restore = os.environ.get("SESSIONDOCK_TEST_CLAUDE_ESC_RESTORE", "")
        if self.options["reply"] and not (restore and os.path.exists(restore)):
            reply_uuid = str(uuid.uuid4())
            rows.append({
                "type": "assistant", "uuid": reply_uuid, "parentUuid": user_uuid,
                "sessionId": self.sid, "cwd": os.getcwd(), "timestamp": now,
                "isSidechain": False, "userType": "external", "version": "fake-2.1",
                "message": {"role": "assistant", "model": "fake-model", "stop_reason": "end_turn",
                            "content": [{"type": "text", "text": "OK: " + text}]},
            })
            self.parent = reply_uuid
        self.append(rows)

    def watch_notice(self):
        path = os.environ.get("SESSIONDOCK_TEST_CLAUDE_NOTICE", "")
        if not path or not self.path:
            return
        while not os.path.isfile(path):
            time.sleep(0.05)
        text = open(path, encoding="utf-8").read()
        os.unlink(path)
        os.makedirs(os.path.dirname(self.path), exist_ok=True)
        now = time.strftime("%Y-%m-%dT%H:%M:%S", time.gmtime()) + ".%03dZ" % int((time.time() % 1) * 1000)
        notice = str(uuid.uuid4())
        row = {"parentUuid": self.parent, "isSidechain": False, "type": "system",
               "subtype": "informational", "content": text, "isMeta": False, "timestamp": now,
               "uuid": notice, "level": "notice", "userType": "external", "entrypoint": "cli",
               "cwd": os.getcwd(), "sessionId": self.sid, "version": "fake-2.1"}
        self.parent = notice
        with open(self.path, "a", encoding="utf-8") as stream:
            stream.write(json.dumps(row, ensure_ascii=False) + "\n")

    def load_menu(self):
        path = os.environ.get("SESSIONDOCK_TEST_CLAUDE_QUESTION", "")
        if self.menu is not None or not path or not os.path.isfile(path):
            return
        with open(path, encoding="utf-8") as stream:
            spec = json.load(stream)
        os.unlink(path)
        questions = spec["questions"]
        self.menu = {"path": path, "questions": questions, "tab": spec.get("tab", 0),
                     "cursors": list(spec.get("cursors") or [0] * len(questions)),
                     "texts": [""] * len(questions), "answers": [None] * len(questions),
                     "review": spec.get("review", 0), "boxed": spec.get("boxed", False),
                     "tool_id": spec.get("tool_id")}
        if self.menu["boxed"]:
            context_id = str(uuid.uuid4())
            self.append([{"type": "assistant", "uuid": context_id, "parentUuid": self.parent,
                          "sessionId": self.sid, "cwd": os.getcwd(), "timestamp": self.now(),
                          "message": {"role": "assistant", "content": "\n\n".join(
                              f"队列观察 {i + 1}：现有作业仍在运行，等待资源释放。" for i in range(35))}}])
            self.parent = context_id
            question_id = str(uuid.uuid4())
            self.append([{"type": "assistant", "uuid": question_id, "parentUuid": self.parent,
                          "sessionId": self.sid, "cwd": os.getcwd(), "timestamp": self.now(),
                          "message": {"role": "assistant", "content": [{"type": "tool_use",
                              "id": spec["tool_id"], "name": "AskUserQuestion", "input": {
                                  "questions": [{"header": "队列调度", "question": q["question"],
                                      "multiSelect": False, "options": [{"label": label,
                                          "description": q["descriptions"][i]}
                                          for i, label in enumerate(q["options"])]}
                                      for q in questions]}}]}}])
            self.parent = question_id
        self.render_menu()

    def render_menu(self):
        menu = self.menu
        count = len(menu["questions"])
        lines = ["FAKE_CLAUDE_QUESTION tab=%d" % menu["tab"]]
        if menu["tab"] == count:
            lines += ["Review your answers"] + [("❯ " if menu["review"] == i else "  ") + row
                                               for i, row in enumerate(("1. Submit answers", "2. Cancel"))]
        else:
            question = menu["questions"][menu["tab"]]
            rows = question["options"] + [menu["texts"][menu["tab"]] or "Type something.", "Chat about this"]
            described = question.get("descriptions")
            if described:
                tabs = "☐ Criterion" if count == 1 else "←  ☐ Criterion  ☐ Scope  ✔ Submit  →"
                lines += ["─" * 60, tabs, ""]
            if menu["boxed"]:
                lines += ["│ " + line for line in textwrap.wrap(question["question"], width=40)]
                lines.append("")
            else:
                lines.append(question["question"])
            for i, row in enumerate(rows):
                if described and i == len(rows) - 1:
                    lines.append("─" * 60)
                lines.append(("❯ " if menu["cursors"][menu["tab"]] == i else "  ") + "%d. %s" % (i + 1, row))
                if described and i < len(described):
                    lines += ["     " + text for text in described[i].splitlines()]
            if described:
                navigation = "↑/↓ to navigate" if count == 1 else "Tab/Arrow keys to navigate"
                lines += ["", f"Enter to select · {navigation} · Esc to cancel"]
        self.write("\x1b[2J\x1b[H" + "\r\n".join(lines))

    def finish_menu(self, outcome):
        menu = self.menu
        self.menu = None
        answers = {q["question"]: a for q, a in zip(menu["questions"], menu["answers"]) if a is not None}
        if menu["boxed"]:
            result_id = str(uuid.uuid4())
            self.append([{"type": "user", "uuid": result_id, "parentUuid": self.parent,
                          "sessionId": self.sid, "cwd": os.getcwd(), "timestamp": self.now(),
                          "message": {"role": "user", "content": [{"type": "tool_result",
                              "tool_use_id": menu["tool_id"], "content": "、".join(answers.values())}]}}])
            self.parent = result_id
        with open(menu["path"] + ".answers", "w", encoding="utf-8") as stream:
            json.dump({"outcome": outcome, "answers": answers}, stream, ensure_ascii=False)
        self.render()

    def menu_key(self, key):
        menu = self.menu
        count = len(menu["questions"])
        tab = menu["tab"]
        if tab == count:
            if key in ("Up", "Down"):
                menu["review"] ^= 1
            elif key == "Left":
                menu["tab"] -= 1
            elif key in ("1", "2") or key == "Enter":
                submit = key == "1" or (key == "Enter" and menu["review"] == 0)
                self.finish_menu("submitted" if submit else "cancelled")
                return
            self.render_menu()
            return
        options = menu["questions"][tab]["options"]
        n = len(options)
        cursor = menu["cursors"][tab]
        answer = None
        if key == "Up":
            menu["cursors"][tab] = n if cursor == 0 else cursor - 1
        elif key == "Down":
            menu["cursors"][tab] = min(cursor + 1, n + 1)
        elif cursor == n:
            if key == "Enter" and menu["texts"][tab]:
                answer = menu["texts"][tab]
            elif len(key) == 1:
                menu["texts"][tab] += key
        elif cursor == n + 1:
            if key == "Enter":
                self.finish_menu("chat")
                return
        elif key in ("Left", "Right"):
            if count > 1:
                menu["tab"] = max(0, min(count, tab + (1 if key == "Right" else -1)))
        elif key == "Enter":
            answer = options[cursor]
        elif key.isdigit() and 1 <= int(key) <= n:
            menu["cursors"][tab] = int(key) - 1
            answer = options[int(key) - 1]
        if answer is not None:
            menu["answers"][tab] = answer
            if count == 1:
                self.finish_menu("submitted")
                return
            menu["tab"] += 1
        self.render_menu()

    def submit(self):
        text = self.buffer
        self.buffer = ""
        self.collapsed_paste = None
        if not text.strip():
            self.render()
            return
        self.transcript.append(text)
        self.last_submitted = text
        self.submitted += 1
        if self.options["swallow"] == self.submitted:
            self.render()
            return
        before = []
        if self.options["delay"] > 0:
            queue = os.environ.get("SESSIONDOCK_TEST_CLAUDE_QUEUE", "")
            if queue and self.path and os.path.exists(queue):
                self.append([self.queue_operation("enqueue", text)])
                before.append(self.queue_operation("remove", text))
            footer = "✻ Thinking… (esc to interrupt)" if self.options["busy_footer"] else ""
            self.render(footer)
            time.sleep(self.options["delay"])
            if before:
                before[0]["timestamp"] = self.now()
        self.record(text, before)
        self.render()

    def run(self):
        fd = sys.stdin.fileno()
        saved = termios.tcgetattr(fd)
        tty.setraw(fd)
        try:
            self.write("\x1b[?2004h")  # bracketed paste on, like Claude
            self.render()
            threading.Thread(target=self.watch_notice, daemon=True).start()
            pending = b""
            paste = None
            while True:
                self.load_menu()
                if not select.select([fd], [], [], .05)[0]:
                    continue
                chunk = os.read(fd, 4096)
                if not chunk:
                    return 0
                pending += chunk
                self.load_menu()
                while pending:
                    if self.menu is not None:
                        arrows = {b"A": "Up", b"B": "Down", b"C": "Right", b"D": "Left"}
                        if pending[:1] == b"\x1b":
                            if len(pending) < 3:
                                break
                            key = arrows.get(pending[2:3], "")
                            pending = pending[3:]
                        elif pending[:1] in (b"\r", b"\n"):
                            key, pending = "Enter", pending[1:]
                        else:
                            key, pending = pending[:1].decode("utf-8", "replace"), pending[1:]
                        if key:
                            self.menu_key(key)
                        continue
                    if paste is not None:
                        end = pending.find(b"\x1b[201~")
                        if end < 0:
                            paste += pending
                            pending = b""
                            break
                        paste += pending[:end]
                        pending = pending[end + 6:]
                        pasted = paste.decode("utf-8", "replace").replace("\r", "")
                        self.buffer += pasted
                        if self.options["collapse_paste"] and "\n" in pasted:
                            self.collapsed_paste = pasted.count("\n")
                        paste = None
                        self.slow_repaint()
                        self.render()
                        continue
                    if pending.startswith(b"\x1b[200~"):
                        paste = b""
                        pending = pending[6:]
                        continue
                    byte = pending[:1]
                    if byte == b"\x1b":
                        # Swallow an escape sequence (arrow keys etc.).
                        cut = 1
                        if len(pending) > 1 and pending[1:2] == b"[":
                            cut = 2
                            while cut < len(pending) and not (0x40 <= pending[cut] <= 0x7e):
                                cut += 1
                            cut += 1
                        restore = os.environ.get("SESSIONDOCK_TEST_CLAUDE_ESC_RESTORE", "")
                        if cut == 1 and restore and os.path.exists(restore) and self.last_submitted:
                            self.buffer, self.last_submitted = self.last_submitted, ""
                            self.render()
                        rewind = os.environ.get("SESSIONDOCK_TEST_CLAUDE_REWIND", "")
                        if cut == 1 and rewind and os.path.exists(rewind) and self.inputs:
                            text, self.parent = self.inputs.pop()
                            if self.transcript and self.transcript[-1] == text:
                                self.transcript.pop()
                            self.buffer, self.last_submitted = text, ""
                            self.render()
                        pending = pending[cut:]
                        continue
                    if byte in (b"\r", b"\n"):
                        pending = pending[1:]
                        self.submit()
                        continue
                    if byte == b"\x15":  # C-u
                        pending = pending[1:]
                        self.buffer = ""
                        self.collapsed_paste = None
                        self.render()
                        continue
                    if byte == b"\x0b":  # C-k
                        pending = pending[1:]
                        self.render()
                        continue
                    if byte == b"\x7f":
                        pending = pending[1:]
                        self.buffer = self.buffer[:-1]
                        self.collapsed_paste = None
                        self.render()
                        continue
                    if byte in (b"\x03", b"\x04"):
                        return 0
                    # Printable UTF-8 text typed or sent without bracketing:
                    # consume up to the next control byte; keep an incomplete
                    # trailing multibyte sequence for the next chunk.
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
                                break  # wait for the rest of the sequence
                        else:
                            text = pending[:cut].decode("utf-8", "replace")
                    pending = pending[cut:]
                    self.buffer += text
                    self.collapsed_paste = None
                    self.render()
        finally:
            termios.tcsetattr(fd, termios.TCSADRAIN, saved)
            self.write("\x1b[?2004l")


if __name__ == "__main__":
    sys.exit(Fake(parse(sys.argv[1:])).run())
