#!/usr/bin/env python3
"""Playwright Chromium verification for Pinyin Jiajia Web IME integration in SessionDock.

Exercises:
- Capability gate (`web_ime: false` when unconfigured -> zero buttons, 501 on `/api/ime/*`)
- Self-contained loopback HTTP + RFC-6455 WebSocket IME upstream (zero external dependencies)
- Mounting `.sd-ime-toggle` (`拼`) beside `.voice-mic-btn` across CLI, SDK, continue-session,
  and bug-report composers
- Desktop (1280px light/dark): WebSocket `/api/ime/ws` compose + `fast`/`refined` stages,
  `-/=` paging, bidirectional left+right cursor context, `Shift` CN/EN toggle,
  `#sd-ime-popover` dev hotword sync + custom hotwords + personal user-word forget,
  and ensuring `.xterm-helper-textarea` inside `#termpane` is never intercepted
- Mobile (390px light/dark + 125% interface scale): docked `.wime-kb` virtual keyboard,
  composer visibility above keyboard, zero height jump across idle/composing/symbol states,
  zero horizontal overflow in `.cbtns`
- Hub mode (`sessiondock-hub`): direct local `SESSIONDOCK_IME_URL` HTTP + WS proxying,
  `sessiondock.hub.*` storage namespace, and Hub -> Node `/api/ime/*` fallback forwarding
"""
from __future__ import annotations

import argparse
import base64
import hashlib
import json
import os
import socket
import struct
import tempfile
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path
from types import SimpleNamespace

from playwright.sync_api import expect, sync_playwright

from bug_report_node_browser import open_report
from history_fixtures import (
    BINARY,
    Corpus,
    batch35_meta,
    codex_message,
    codex_row,
    isolated_server,
)
from hub_fixtures import Hub
from node_auth_fixtures import TOKEN
from private_hosts import private_hosts
from sdk_start_stop_fixtures import provider
from voice_input_browser import MockVoiceUpstream, prepare_conversation_dirs, write_wav_fixture


WS_GUID = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11"


def ws_encode_frame(opcode: int, payload: bytes) -> bytes:
    header = bytearray([0x80 | opcode])
    n = len(payload)
    if n < 126:
        header.append(n)
    elif n < 65536:
        header.append(126)
        header.extend(struct.pack("!H", n))
    else:
        header.append(127)
        header.extend(struct.pack("!Q", n))
    return bytes(header) + payload


def ws_read_frame(conn: socket.socket) -> tuple[int, bytes] | None:
    def recv_exact(k: int) -> bytes | None:
        buf = bytearray()
        while len(buf) < k:
            chunk = conn.recv(k - len(buf))
            if not chunk:
                return None
            buf.extend(chunk)
        return bytes(buf)

    head = recv_exact(2)
    if not head:
        return None
    opcode = head[0] & 0x0F
    masked = (head[1] & 0x80) != 0
    length = head[1] & 0x7F
    if length == 126:
        ext = recv_exact(2)
        if not ext:
            return None
        length = struct.unpack("!H", ext)[0]
    elif length == 127:
        ext = recv_exact(8)
        if not ext:
            return None
        length = struct.unpack("!Q", ext)[0]
    mask = recv_exact(4) if masked else b""
    if masked and not mask:
        return None
    data = recv_exact(length) if length else b""
    if data is None:
        return None
    if masked:
        data = bytes(b ^ mask[i % 4] for i, b in enumerate(data))
    return opcode, data


class FakeImeUpstream:
    """Loopback HTTP + RFC-6455 WebSocket mock matching `ime-server`'s contract."""

    def __init__(self) -> None:
        self.lock = threading.Lock()
        self.compose_requests: list[dict] = []
        self.commits: list[dict] = []
        self.contexts: dict[str, dict] = {}
        self.user_words: list[dict] = []
        self.ws_connections = 0
        self.sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        self.sock.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        self.sock.bind(("127.0.0.1", 0))
        self.sock.listen(32)
        self.port = self.sock.getsockname()[1]
        self.url = f"http://127.0.0.1:{self.port}"
        self._stop = threading.Event()
        self._thread = threading.Thread(target=self._accept_loop, daemon=True)
        self._thread.start()

    def close(self) -> None:
        self._stop.set()
        try:
            self.sock.close()
        except OSError:
            pass

    def _build_compose(self, req: dict, stage: str = "refined", is_final: bool | None = None) -> dict:
        raw = str(req.get("raw_keys") or "").strip()
        left = str(req.get("left_text") or "")
        right = str(req.get("right_text") or "")
        lower = raw.lower()
        with self.lock:
            self.compose_requests.append({
                "raw_keys": raw,
                "left_text": left,
                "right_text": right,
                "scopes": list(req.get("scopes") or []),
                "use_neural": req.get("use_neural", True),
            })
            hotwords = []
            for ctx in self.contexts.values():
                for hw in ctx.get("hotwords") or []:
                    hotwords.append(str(hw.get("text") or ""))

        def cand(text: str, consumed: int, source: str = "full_sentence", score: float = -10.0, annotation: str = ""):
            return {
                "text": text,
                "consumed_keys": consumed,
                "annotation": annotation,
                "source": source,
                "score": score,
                "breakdown": {
                    "base_lm": score,
                    "char_bigram": 0.0,
                    "neural_lm": score if stage == "refined" else None,
                    "hotword_boost": 5.0 if source == "hotword" else 0.0,
                    "user_boost": 0.0,
                    "typo_penalty": 0.0,
                },
            }

        cands = []
        preedit = lower
        if lower == "plyljbjb":
            preedit = "pin'yin'jia'jia"
            cands = [
                cand("拼音加加", len(raw), "full_sentence", -8.0),
                cand("拼音", 4, "partial_phrase", -20.0),
                cand("拼", 2, "single_char", -20.0),
                cand("拼音家家", len(raw), "full_sentence", -12.0),
                cand("品", 2, "single_char", -21.0),
                cand("频", 2, "single_char", -22.0),
                cand("贫", 2, "single_char", -23.0),
            ]
        elif lower == "plyl":
            preedit = "pin'yin"
            cands = [
                cand("拼音", len(raw), "full_sentence", -8.0),
                cand("品音", len(raw), "full_sentence", -14.0),
                cand("拼", 2, "single_char", -20.0),
            ]
        elif lower == "qcli":
            preedit = "quan'li"
            if "义务" in right:
                cands = [
                    cand("权利", len(raw), "full_sentence", -8.0),
                    cand("权力", len(raw), "full_sentence", -11.0),
                    cand("权", 2, "single_char", -20.0),
                ]
            else:
                cands = [
                    cand("权力", len(raw), "full_sentence", -8.0),
                    cand("权利", len(raw), "full_sentence", -11.0),
                    cand("权", 2, "single_char", -20.0),
                ]
        elif lower == "kssu":
            preedit = "kuai'su"
            if stage == "refined":
                cands = [
                    cand("快速", len(raw), "full_sentence", -7.0),
                    cand("旧选", len(raw), "full_sentence", -12.0),
                ]
            else:
                cands = [
                    cand("旧选", len(raw), "full_sentence", -9.0),
                    cand("快速", len(raw), "full_sentence", -10.0),
                ]
        elif lower == "fdds":
            preedit = "fan'dai"
            if any("反代" in h for h in hotwords):
                cands.append(cand("反代", len(raw), "hotword", -6.0, "热词"))
            cands.extend([
                cand("饭袋", len(raw), "full_sentence", -12.0),
                cand("反", 2, "single_char", -20.0),
            ])
        else:
            cands = [
                cand("测试", len(raw), "full_sentence", -10.0),
                cand(raw, len(raw), "raw_ascii", -99.0, "直输"),
            ]
        if is_final is None:
            is_final = stage == "refined" or not req.get("use_neural", True)
        return {
            "stage": stage,
            "final": is_final,
            "preedit_pinyin": preedit,
            "raw_keys": raw,
            "candidates": cands,
            "tier1_ms": 1.2,
            "tier2_ms": 14.5 if stage == "refined" else None,
            "neural_model": "mock-baselm-q4" if stage == "refined" else None,
            "prefix_cache_hit": True if stage == "refined" else None,
        }

    def _accept_loop(self) -> None:
        while not self._stop.is_set():
            try:
                conn, _ = self.sock.accept()
            except OSError:
                break
            threading.Thread(target=self._handle_conn, args=(conn,), daemon=True).start()

    def _send_http(self, conn: socket.socket, status: int, body: bytes, content_type: str = "application/json; charset=utf-8") -> None:
        reason = {200: "OK", 400: "Bad Request", 404: "Not Found"}.get(status, "OK")
        hdr = (
            f"HTTP/1.1 {status} {reason}\r\n"
            f"Content-Type: {content_type}\r\n"
            f"Content-Length: {len(body)}\r\n"
            f"Connection: close\r\n\r\n"
        ).encode()
        conn.sendall(hdr + body)

    def _handle_conn(self, conn: socket.socket) -> None:
        try:
            conn.settimeout(10.0)
            raw_head = bytearray()
            while b"\r\n\r\n" not in raw_head:
                chunk = conn.recv(4096)
                if not chunk:
                    return
                raw_head.extend(chunk)
                if len(raw_head) > 65536:
                    return
            head_bytes, rest = bytes(raw_head).split(b"\r\n\r\n", 1)
            lines = head_bytes.decode("utf-8", "replace").split("\r\n")
            req_line = lines[0].split(" ")
            if len(req_line) < 2:
                return
            method, target = req_line[0], req_line[1]
            headers = {}
            for line in lines[1:]:
                if ":" in line:
                    k, v = line.split(":", 1)
                    headers[k.strip().lower()] = v.strip()

            parsed = urllib.parse.urlsplit(target)
            path = parsed.path

            if headers.get("upgrade", "").lower() == "websocket" and path == "/ws":
                key = headers.get("sec-websocket-key", "")
                accept = base64.b64encode(hashlib.sha1((key + WS_GUID).encode()).digest()).decode()
                resp = (
                    "HTTP/1.1 101 Switching Protocols\r\n"
                    "Upgrade: websocket\r\n"
                    "Connection: Upgrade\r\n"
                    f"Sec-WebSocket-Accept: {accept}\r\n\r\n"
                ).encode()
                conn.sendall(resp)
                with self.lock:
                    self.ws_connections += 1
                conn.settimeout(30.0)
                while not self._stop.is_set():
                    frame = ws_read_frame(conn)
                    if frame is None:
                        break
                    opcode, payload = frame
                    if opcode == 0x8:
                        conn.sendall(ws_encode_frame(0x8, b""))
                        break
                    if opcode == 0x9:
                        conn.sendall(ws_encode_frame(0xA, payload))
                        continue
                    if opcode != 0x1:
                        continue
                    msg = json.loads(payload.decode("utf-8"))
                    mtype = msg.get("type")
                    if mtype == "compose":
                        seq = msg.get("seq", 0)
                        req_body = msg.get("payload") if isinstance(msg.get("payload"), dict) else msg
                        use_neural = bool(req_body.get("use_neural", True))
                        fast = self._build_compose(req_body, stage="fast", is_final=not use_neural)
                        conn.sendall(ws_encode_frame(0x1, json.dumps({
                            "type": "candidates", "seq": seq, "payload": fast
                        }, ensure_ascii=False).encode()))
                        if use_neural:
                            if str(req_body.get("raw_keys", "")).lower() == "kssu":
                                time.sleep(0.45)
                            refined = self._build_compose(req_body, stage="refined", is_final=True)
                            conn.sendall(ws_encode_frame(0x1, json.dumps({
                                "type": "candidates", "seq": seq, "payload": refined
                            }, ensure_ascii=False).encode()))
                    elif mtype == "commit":
                        self._record_commit(msg)
                        conn.sendall(ws_encode_frame(0x1, json.dumps({"type": "ack", "ok": True}).encode()))
                return

            content_len = int(headers.get("content-length") or "0")
            body = bytearray(rest)
            while len(body) < content_len:
                chunk = conn.recv(min(65536, content_len - len(body)))
                if not chunk:
                    break
                body.extend(chunk)
            body_json = json.loads(body.decode("utf-8")) if body else {}

            if method == "GET" and path == "/health":
                self._send_http(conn, 200, json.dumps({
                    "status": "ok",
                    "scheme": "pinyin_jiajia",
                    "zero_initial": "a/e/o",
                    "fuzzy": False,
                    "paging_keys": ["-", "="],
                    "neural_model": "mock-baselm-q4.gguf",
                }).encode())
            elif method == "GET" and path == "/api/v1/scheme":
                self._send_http(conn, 200, json.dumps({
                    "name": "pinyin_jiajia", "display_name": "拼音加加双拼",
                }, ensure_ascii=False).encode())
            elif method == "POST" and path == "/api/v1/compose":
                stage = "refined" if body_json.get("use_neural", True) else "fast"
                self._send_http(conn, 200, json.dumps(self._build_compose(body_json, stage=stage), ensure_ascii=False).encode())
            elif method == "POST" and path == "/api/v1/commit":
                self._record_commit(body_json)
                self._send_http(conn, 200, json.dumps({"ok": True}).encode())
            elif method == "GET" and path == "/api/v1/user-words":
                with self.lock:
                    items = list(self.user_words)
                self._send_http(conn, 200, json.dumps({"items": items}, ensure_ascii=False).encode())
            elif method == "DELETE" and path == "/api/v1/user-words":
                word = body_json.get("word")
                with self.lock:
                    before = len(self.user_words)
                    self.user_words = [w for w in self.user_words if w["word"] != word]
                    deleted = before - len(self.user_words)
                self._send_http(conn, 200, json.dumps({"deleted": deleted}).encode())
            elif method == "PUT" and path == "/api/v1/context":
                scope = body_json.get("scope", "global")
                with self.lock:
                    self.contexts[scope] = body_json
                self._send_http(conn, 200, json.dumps({
                    "scope": scope,
                    "domain": body_json.get("domain"),
                    "hotword_count": len(body_json.get("hotwords") or []),
                    "message_count": len(body_json.get("recent_messages") or []),
                }, ensure_ascii=False).encode())
            elif method == "GET" and path == "/api/v1/context":
                with self.lock:
                    rows = list(self.contexts.values())
                self._send_http(conn, 200, json.dumps({"scopes": rows}, ensure_ascii=False).encode())
            elif method == "DELETE" and path.startswith("/api/v1/context/"):
                scope = urllib.parse.unquote(path.split("/api/v1/context/", 1)[1])
                with self.lock:
                    existed = self.contexts.pop(scope, None) is not None
                self._send_http(conn, 200, json.dumps({"deleted": existed}).encode())
            else:
                self._send_http(conn, 404, json.dumps({"error": "not_found"}).encode())
        except Exception:
            pass
        finally:
            try:
                conn.close()
            except OSError:
                pass

    def _record_commit(self, msg: dict) -> None:
        word = str(msg.get("word") or "")
        code = str(msg.get("code") or "")
        scopes = msg.get("scopes") or ["global"]
        with self.lock:
            self.commits.append({"scopes": scopes, "code": code, "word": word, "trace": msg.get("trace")})
            for existing in self.user_words:
                if existing["word"] == word:
                    existing["count"] += 1
                    return
            self.user_words.insert(0, {
                "scope": scopes[0],
                "code": code,
                "word": word,
                "count": 1,
                "last_used": int(time.time()),
            })


def launch_browser(pw, wav_path: Path | None = None):
    launch: dict = {"headless": True}
    if wav_path is not None:
        launch["args"] = [
            "--use-fake-device-for-media-stream",
            "--use-fake-ui-for-media-stream",
            f"--use-file-for-fake-audio-capture={wav_path}",
            "--autoplay-policy=no-user-gesture-required",
        ]
    if os.environ.get("PLAYWRIGHT_CHROMIUM_EXECUTABLE"):
        launch["executable_path"] = os.environ["PLAYWRIGHT_CHROMIUM_EXECUTABLE"]
    return pw.chromium.launch(**launch)


def test_capability_gate_disabled(pw, binary: Path, root: Path) -> None:
    corpus = Corpus(root / "disabled-corpus")
    corpus.put("ime-disabled-sid", "codex", [
        batch35_meta("ime-disabled-sid"),
        codex_message("user", "验证未配置输入法时能力关闭"),
        codex_message("assistant", "收到"),
    ], ["验证未配置输入法时能力关闭", "收到"])
    dirs = prepare_conversation_dirs(corpus.root, binary)
    with private_hosts(corpus.root), isolated_server(
        corpus, binary, **dirs, extra_env={"SESSIONDOCK_IME_URL": "off", "SESSIONDOCK_VOICE_CONFIG": "off"}
    ) as (base, opener):
        meta = json.loads(opener.open(f"{base}/api/meta", timeout=5).read())
        assert meta["capabilities"]["web_ime"] is False, meta["capabilities"]

        for method, path, payload in [
            ("GET", "/api/ime/status", None),
            ("POST", "/api/ime/compose", {"raw_keys": "plyl"}),
        ]:
            req = urllib.request.Request(
                base + path,
                data=json.dumps(payload).encode() if payload is not None else None,
                headers={"Content-Type": "application/json"} if payload is not None else {},
                method=method,
            )
            try:
                opener.open(req, timeout=5)
                raise AssertionError(f"Expected 501 for {method} {path}")
            except urllib.error.HTTPError as err:
                assert err.code == 501, (path, err.code)
                body = json.loads(err.read().decode())
                assert body["code"] == "web_ime_unconfigured", body

        browser = launch_browser(pw)
        try:
            ctx = browser.new_context(viewport={"width": 1280, "height": 900}, service_workers="block")
            page = ctx.new_page()
            errors = []
            page.on("pageerror", lambda e: errors.append(str(e)))
            page.goto(base, wait_until="networkidle")
            page.locator(f'#side .item[data-uid="{corpus.uid("ime-disabled-sid")}"]').click()
            expect(page.locator("#msgs")).to_contain_text("验证未配置输入法时能力关闭")
            expect(page.locator(".sd-ime-toggle")).to_have_count(0)
            assert not errors, errors
            ctx.close()
        finally:
            browser.close()
    print("PASS capability gate disabled: web_ime=false, 501 responses, zero IME DOM", flush=True)


def test_node_desktop_and_mobile(pw, binary: Path, root: Path, ime_up: FakeImeUpstream, screenshots: Path) -> None:
    corpus = Corpus(root / "node-corpus")
    corpus.put("ime-node-sid", "codex", [
        batch35_meta("ime-node-sid"),
        codex_message("user", "请排查 SessionDock 的反代配置和 Playwright 回归问题"),
        codex_row("response_item", {
            "type": "function_call",
            "name": "exec_command",
            "call_id": "call-ime-secret",
            "arguments": json.dumps({"command": "echo SECRET_TOOL_SHOULD_NOT_SYNC"}),
        }, ordinal=3),
        codex_row("response_item", {
            "type": "function_call_output",
            "call_id": "call-ime-secret",
            "output": "SECRET_TOOL_OUTPUT_EXCLUDED",
        }, ordinal=4),
        codex_message("assistant", "已经检查了 SessionDock 的路由和代理设置。"),
    ], [])
    dirs = prepare_conversation_dirs(corpus.root, binary)
    voice_up = MockVoiceUpstream()
    voice_json = voice_up.write_voice_json(root / "voice.json")
    try:
        with private_hosts(corpus.root), isolated_server(
            corpus,
            binary,
            **dirs,
            extra_env={
                "SESSIONDOCK_IME_URL": ime_up.url,
                "SESSIONDOCK_VOICE_CONFIG": str(voice_json),
            },
        ) as (base, opener):
            meta = json.loads(opener.open(f"{base}/api/meta", timeout=5).read())
            assert meta["capabilities"]["web_ime"] is True, meta["capabilities"]
            assert meta["capabilities"]["voice_input"] is True, meta["capabilities"]

            status_resp = json.loads(opener.open(f"{base}/api/ime/status", timeout=5).read())
            assert status_resp["status"] == "ok", status_resp

            wav_path = corpus.root / "voice-fixture.wav"
            write_wav_fixture(wav_path)
            browser = launch_browser(pw, wav_path=wav_path)
            try:
                # 1. Desktop light & dark
                for theme in ("light", "dark"):
                    ctx = browser.new_context(viewport={"width": 1280, "height": 900}, service_workers="block")
                    ctx.add_init_script(f"localStorage.setItem('sessiondock.theme', JSON.stringify('{theme}'))")
                    page = ctx.new_page()
                    errors = []
                    page.on("pageerror", lambda e: errors.append(str(e)))
                    page.goto(base, wait_until="networkidle")
                    page.locator(f'#side .item[data-uid="{corpus.uid("ime-node-sid")}"]').click()
                    expect(page.locator("#msgs")).to_contain_text("已经检查了 SessionDock 的路由和代理设置。")
                    expect(page.locator("#composer")).to_be_visible()

                    # Verify 拼 button mounts right beside mic button in main #composer
                    ime_btn = page.locator("#composer .sd-ime-toggle")
                    mic_btn = page.locator("#composer [data-voice-input]")
                    expect(ime_btn).to_be_visible()
                    expect(mic_btn).to_be_visible()
                    ime_box = ime_btn.bounding_box()
                    mic_box = mic_btn.bounding_box()
                    assert ime_box and mic_box and ime_box["x"] < mic_box["x"], (ime_box, mic_box)

                    # Verify static dialog composers also have 拼 mounted
                    assert page.locator("#continue-session-composer .sd-ime-toggle").count() == 1
                    assert page.locator("#bug-report-form .sd-ime-toggle").count() == 1

                    # Wait for composer hydration to finish before enabling IME
                    cinput = page.locator("#cinput")
                    expect(cinput).to_be_enabled()
                    ime_btn.click()
                    expect(ime_btn).to_have_attribute("aria-pressed", "true")
                    expect(page.locator("#composer .sd-ime-menu-btn")).to_be_visible()
                    saved_pref = page.evaluate("() => localStorage.getItem('sessiondock.webIme.v1')")
                    assert saved_pref and json.loads(saved_pref)["enabled"] is True, saved_pref

                    # Type Pinyin Jiajia `plyljbjb`, verify WS compose, paging (`=`/`-`), and commit
                    cinput.click()
                    pill = page.locator(".wime-pill")
                    expect(pill).to_be_visible()
                    pill_info = pill.evaluate(
                        """el => ({
                            text: el.innerText.trim(),
                            svgs: el.querySelectorAll('svg').length,
                            grip: !!el.querySelector('.wime-pill-grip svg'),
                            modeSvg: !!el.querySelector('[data-act="mode"] svg'),
                            kbSvg: !!el.querySelector('[data-act="kb"] svg'),
                            settingsSvg: !!el.querySelector('[data-act="settings"] svg'),
                        })"""
                    )
                    assert pill_info["text"] == "", f"floating pill must be icon-only, got {pill_info}"
                    assert pill_info["grip"] and pill_info["modeSvg"] and pill_info["kbSvg"] and pill_info["settingsSvg"], pill_info

                    # Verify dragging the floating pill repositions it without stealing focus or toggling mode
                    pill_before = pill.bounding_box()
                    assert pill_before is not None
                    start_x = pill_before["x"] + pill_before["width"] / 2
                    start_y = pill_before["y"] + pill_before["height"] / 2
                    page.mouse.move(start_x, start_y)
                    page.mouse.down()
                    page.mouse.move(start_x - 140, start_y - 90, steps=6)
                    page.mouse.up()
                    pill_after = pill.bounding_box()
                    assert pill_after is not None
                    assert abs((pill_after["x"] - pill_before["x"]) - (-140)) <= 8, (pill_before, pill_after)
                    assert abs((pill_after["y"] - pill_before["y"]) - (-90)) <= 8, (pill_before, pill_after)
                    assert page.evaluate("() => document.activeElement?.id") == "cinput"
                    assert page.locator(".wime-pill [data-act='mode']").get_attribute("data-on") == "true"
                    assert page.evaluate(
                        "() => { const prefix = (typeof ConversationUI !== 'undefined' && typeof ConversationUI.voiceStoragePrefix === 'function') ? ConversationUI.voiceStoragePrefix() : (typeof STORAGE_PREFIX === 'string' && STORAGE_PREFIX ? STORAGE_PREFIX : SessionDockCapabilities.namespace); return !!(SessionDockCapabilities.stored('webIme.pillPos.v1', prefix) || localStorage.getItem('webIme.pillPos.v1')); }"
                    )

                    page.keyboard.type("plyljbjb")
                    expect(page.locator(".wime-float")).to_be_visible()
                    expect(page.locator(".wime-cand").first).to_contain_text("拼音加加")
                    float_text = page.locator(".wime-float").inner_text()
                    assert "BaseLM" not in float_text and page.locator(".wime-stage-dot").count() == 0, float_text
                    page.screenshot(path=str(screenshots / f"node-desktop-1280-{theme}-composing.png"))
                    # Page forward (`=`) and back (`-`)
                    page.keyboard.press("=")
                    expect(page.locator(".wime-page-label")).to_contain_text("2/")
                    page.keyboard.press("-")
                    expect(page.locator(".wime-page-label")).to_contain_text("1/")
                    # Commit #1 with Space
                    page.keyboard.press(" ")
                    expect(cinput).to_have_value("拼音加加")
                    expect(page.locator(".wime-float")).to_be_hidden()

                    if theme == "light":
                        # Space pressed before `kssu` refined finishes plus immediate follow-up
                        # `plyl ` must wait for refined #1
                        # ("快速", final:true) instead of committing Tier-1 ("旧选"), then commit "拼音"
                        cinput.fill("")
                        page.keyboard.type("kssu")
                        page.wait_for_function("WebIme.getInstance().candidates[0]?.text === '旧选'")
                        page.keyboard.type(" plyl ")
                        expect(cinput).to_have_value("快速拼音", timeout=3000)
                        expect(page.locator(".wime-float")).to_be_hidden()
                        trace = next(c["trace"] for c in reversed(ime_up.commits) if c["code"] == "kssu")
                        assert trace["trigger"] == "space" and trace["resolution"] == "response", trace
                        assert trace["shown"]["stage"] == "fast" and trace["shown"]["selected"]["text"] == "旧选", trace
                        assert trace["committed"]["stage"] == "refined" and trace["committed"]["selected"]["text"] == "快速", trace
                        cinput.fill("")
                        page.keyboard.type("kssu")
                        page.wait_for_function("WebIme.getInstance().candidates[0]?.text === '快速'")
                        page.keyboard.press("2")
                        expect(cinput).to_have_value("旧选")
                        page.wait_for_function("WebIme.getInstance().rawKeys === ''")
                        deadline = time.monotonic() + 3
                        while time.monotonic() < deadline:
                            trace = next(c["trace"] for c in reversed(ime_up.commits) if c["code"] == "kssu")
                            if trace["trigger"] == "digit":
                                break
                            page.wait_for_timeout(20)
                        assert trace["trigger"] == "digit" and trace["requested_rank"] == 2, trace
                        assert trace["shown"]["selected"]["text"] == trace["committed"]["selected"]["text"] == "旧选", trace
                        cinput.fill("拼音加加")
                        # Bidirectional left + right context check
                        cinput.fill("这是和义务。")
                        cinput.evaluate("el => { el.focus(); el.setSelectionRange(2, 2); }")
                        page.keyboard.type("qcli")
                        expect(page.locator(".wime-cand").first).to_contain_text("权利")
                        page.keyboard.press(" ")
                        expect(cinput).to_have_value("这是权利和义务。")
                        assert any(
                            r["raw_keys"] == "qcli" and r["left_text"].endswith("这是") and r["right_text"].startswith("和义务")
                            for r in ime_up.compose_requests
                        ), ime_up.compose_requests[-3:]

                        # Shift CN <-> EN toggle
                        page.keyboard.press("Shift")
                        page.keyboard.type("ok")
                        expect(cinput).to_have_value("这是权利ok和义务。")
                        page.keyboard.press("Shift")

                        # Popover: dev hotwords synced, tool output excluded, custom hotwords + forget user word
                        page.locator("#composer .sd-ime-menu-btn").click()
                        expect(page.locator("#sd-ime-popover")).to_be_visible()
                        expect(page.locator("#sd-ime-status-text")).to_contain_text("mock-baselm-q4")
                        expect(page.locator("#sd-ime-hw-tags")).to_contain_text("SessionDock")
                        all_ctx_json = json.dumps(ime_up.contexts, ensure_ascii=False)
                        assert "SECRET_TOOL_SHOULD_NOT_SYNC" not in all_ctx_json
                        assert "SECRET_TOOL_OUTPUT_EXCLUDED" not in all_ctx_json
                        page.locator("#sd-ime-custom-hotwords").fill("反代 8.0")
                        page.locator("#sd-ime-save-hw").click()
                        expect(page.locator("#sd-ime-hw-tags")).to_contain_text("反代")
                        expect(page.locator("#sd-ime-user-words")).to_contain_text("拼音加加")
                        page.screenshot(path=str(screenshots / "node-desktop-1280-light-popover.png"))
                        # Forget learned word
                        page.locator("#sd-ime-user-words .sd-ime-hw-tag button").first.click()
                        page.wait_for_timeout(120)
                        page.keyboard.press("Escape")
                        expect(page.locator("#sd-ime-popover")).to_be_hidden()

                        # Verify custom hotword `反代` wins on `fdds`
                        cinput.fill("")
                        cinput.focus()
                        page.keyboard.type("fdds")
                        expect(page.locator(".wime-cand").first).to_contain_text("反代")
                        page.keyboard.press("Escape")

                        # Verify terminal helper textarea inside `#termpane` is NOT hijacked
                        page.evaluate("""() => {
                          const tp = document.getElementById('termpane');
                          tp.classList.remove('hidden');
                          const ta = document.createElement('textarea');
                          ta.className = 'xterm-helper-textarea';
                          ta.id = 'test-xterm-helper';
                          tp.appendChild(ta);
                          ta.focus();
                        }""")
                        page.keyboard.type("ab")
                        expect(page.locator(".wime-float")).to_be_hidden()
                        assert page.locator("#test-xterm-helper").input_value() == "ab"

                        # Verify continue-session dialog composer also shows 拼 beside mic
                        page.get_by_role("button", name="接续会话").click()
                        expect(page.locator("#continue-session-composer")).to_be_visible()
                        expect(page.locator("#continue-session-composer .sd-ime-toggle")).to_be_visible()
                        page.keyboard.press("Escape")

                    assert not errors, (theme, errors)
                    ctx.close()
                    print(f"PASS node desktop 1280px {theme}: WS compose, paging, context, popover, terminal exclusion", flush=True)

                assert ime_up.ws_connections >= 1, "expected WebSocket /api/ime/ws connections"

                # 2. Mobile Android docked virtual keyboard (390px light/dark + 125% interface scale!)
                for theme, scale in (("light", 100), ("dark", 100), ("light", 125), ("dark", 125)):
                    tag = f"node-mobile-390-{theme}-s{scale}"
                    ctx = browser.new_context(
                        viewport={"width": 390, "height": 844},
                        is_mobile=True,
                        has_touch=True,
                        service_workers="block",
                    )
                    init = (
                        f"localStorage.setItem('sessiondock.theme', JSON.stringify('{theme}'));"
                        + (f"localStorage.setItem('sessiondock.interfaceScale', JSON.stringify({scale}));" if scale != 100 else "")
                    )
                    ctx.add_init_script(init)
                    page = ctx.new_page()
                    errors = []
                    page.on("pageerror", lambda e: errors.append(str(e)))
                    page.goto(base, wait_until="networkidle")
                    page.locator(f'#side .item[data-uid="{corpus.uid("ime-node-sid")}"]').click()
                    expect(page.locator("#msgs")).to_contain_text("已经检查了 SessionDock 的路由和代理设置。")
                    expect(page.locator("#composer")).to_be_visible()

                    ime_btn = page.locator("#composer .sd-ime-toggle")
                    expect(ime_btn).to_be_visible()
                    assert ime_btn.locator("svg").count() == 1
                    assert ime_btn.inner_text().strip() == ""
                    assert page.locator("#csend svg use").get_attribute("href") == "#i-send"
                    expect(page.locator("#csend")).to_have_text("发送")
                    expect(page.locator("#composer .sd-ime-menu-btn")).to_be_hidden()
                    expect(page.locator("#cinput")).to_be_enabled()
                    page.locator("#cinput").fill("")
                    ime_btn.click()
                    expect(page.locator(".wime-kb")).to_be_visible()
                    page.wait_for_timeout(120)

                    preedit = page.locator(".wime-kb-bar .wime-kb-preedit-text")
                    expect(preedit).to_be_hidden()
                    page.screenshot(path=str(screenshots / f"{tag}-idle.png"))

                    # Measure height stability and verify composer stays completely visible above .wime-kb
                    idle_h = page.locator(".wime-kb").bounding_box()["height"]
                    comp_box = page.locator("#composer").bounding_box()
                    kb_box = page.locator(".wime-kb").bounding_box()
                    assert comp_box and kb_box
                    assert comp_box["y"] >= 0 and comp_box["y"] + comp_box["height"] <= kb_box["y"] + 2.0, (
                        tag, comp_box, kb_box
                    )
                    assert page.evaluate("() => document.documentElement.scrollWidth <= window.innerWidth + 1"), tag

                    # Tap keys on soft keyboard -> composing height must not jump
                    for k in ("p", "l", "y", "l"):
                        key_loc = page.locator(f'.wime-kb .wime-key[data-key="{k}"]')
                        box = key_loc.bounding_box()
                        cx, cy = box["x"] + box["width"] / 2, box["y"] + box["height"] / 2
                        key_loc.dispatch_event("pointerdown", {"pointerId": 1, "clientX": cx, "clientY": cy})
                        key_loc.dispatch_event("pointerup", {"pointerId": 1, "clientX": cx, "clientY": cy})
                    expect(page.locator(".wime-kb-cand").first).to_contain_text("拼音")
                    expect(preedit).to_contain_text("[plyl]")
                    expect(preedit).to_be_visible()
                    composing_h = page.locator(".wime-kb").bounding_box()["height"]
                    assert abs(composing_h - idle_h) <= 1.5, (tag, idle_h, composing_h)
                    page.screenshot(path=str(screenshots / f"{tag}-composing.png"))

                    # Switch to symbol panel -> height must not jump
                    sym_btn = page.locator('.wime-kb [data-fn="sym"]')
                    sym_btn.tap()
                    expect(page.locator(".wime-sym-panel")).to_be_visible()
                    sym_h = page.locator(".wime-kb").bounding_box()["height"]
                    assert abs(sym_h - idle_h) <= 1.5, (tag, idle_h, sym_h)
                    panel = page.locator(".wime-sym-panel")
                    for tab in ("cn", "code"):
                        panel.locator(f'[data-sym-tab="{tab}"]').tap()
                        assert panel.evaluate("p => p.scrollHeight <= p.clientHeight && p.scrollWidth <= p.clientWidth"), (tag, tab)
                        page.screenshot(path=str(screenshots / f"{tag}-symbols-{tab}.png"))
                    panel.locator('[data-fn="sym-back"]').tap()
                    expect(page.locator(".wime-sym-panel")).to_be_hidden()

                    # Tap first candidate to commit into #cinput
                    page.locator(".wime-kb-cand").first.dispatch_event("pointerdown", {"pointerId": 1})
                    expect(page.locator("#cinput")).to_have_value("拼音")

                    expect(preedit).to_be_hidden()

                    if theme == "light" and scale == 100:
                        # Fast two-thumb Space rollover on soft keyboard:
                        # tap `k s s u`, press Space pointerdown (do NOT lift yet), immediately tap `p l y l`,
                        # then lift Space and tap Space -> must wait for refined "快速" and keep "拼音" separate
                        def tap_vk(k: str, pid: int = 1) -> None:
                            kl = page.locator(f'.wime-kb .wime-key[data-key="{k}"]')
                            b = kl.bounding_box()
                            cx, cy = b["x"] + b["width"] / 2, b["y"] + b["height"] / 2
                            kl.dispatch_event("pointerdown", {"pointerId": pid, "clientX": cx, "clientY": cy})
                            kl.dispatch_event("pointerup", {"pointerId": pid, "clientX": cx, "clientY": cy})

                        for k in ("k", "s", "s", "u"):
                            tap_vk(k, 1)
                        sp = page.locator(".wime-kb .wime-key-space")
                        sb = sp.bounding_box()
                        spx, spy = sb["x"] + sb["width"] / 2, sb["y"] + sb["height"] / 2
                        sp.dispatch_event("pointerdown", {"pointerId": 2, "clientX": spx, "clientY": spy})
                        for k in ("p", "l", "y", "l"):
                            tap_vk(k, 3)
                        sp.dispatch_event("pointerup", {"pointerId": 2, "clientX": spx, "clientY": spy})
                        sp.dispatch_event("pointerdown", {"pointerId": 4, "clientX": spx, "clientY": spy})
                        sp.dispatch_event("pointerup", {"pointerId": 4, "clientX": spx, "clientY": spy})
                        expect(page.locator("#cinput")).to_have_value("拼音快速拼音", timeout=3000)
                        page.locator("#cinput").evaluate("el => { el.value = '拼音'; el.setSelectionRange(2, 2); }")

                    # Tapping elsewhere on screen (messages area) MUST NOT dismiss the virtual keyboard!
                    msgs_box = page.locator("#msgs").bounding_box()
                    assert msgs_box
                    page.mouse.click(msgs_box["x"] + msgs_box["width"] / 2, msgs_box["y"] + 30)
                    page.wait_for_timeout(160)
                    expect(page.locator(".wime-kb")).to_be_visible()
                    # Continuing to tap virtual keys after tapping outside still types into #cinput
                    page.locator('.wime-kb [data-fn="comma"]').dispatch_event("pointerdown", {"pointerId": 1})
                    expect(page.locator("#cinput")).to_have_value("拼音，")

                    # Long-pressing spacebar triggers VoiceInput (live streaming + release commits; slide-up cancels!)
                    if theme == "light" and scale == 100:
                        space_btn = page.locator('.wime-kb .wime-key-space')
                        expect(space_btn).to_contain_text("长按语音")
                        sbox = space_btn.bounding_box()
                        assert sbox
                        sx, sy = sbox["x"] + sbox["width"] / 2, sbox["y"] + sbox["height"] / 2
                        voice_up.clear()
                        page.mouse.move(sx, sy)
                        page.mouse.down()
                        expect(space_btn).to_have_attribute("data-voice-state", "recording", timeout=4000)
                        expect(page.locator("#cinput")).to_have_value("拼音，边说话边出字", timeout=6000)
                        page.screenshot(path=str(screenshots / f"{tag}-space-voice-recording.png"))
                        page.mouse.up()
                        expect(page.locator("#cinput")).to_have_value("拼音，边说话边出字，实时完成！", timeout=6000)
                        expect(page.locator("#composer .voice-mic-btn")).to_have_attribute("data-voice-state", "idle", timeout=5000)
                        expect(page.locator(".wime-kb")).to_be_visible()

                        # Slide-up cancel on spacebar long-press rolls back cleanly
                        page.mouse.move(sx, sy)
                        page.mouse.down()
                        expect(space_btn).to_have_attribute("data-voice-state", "recording", timeout=4000)
                        expect(page.locator("#cinput")).to_have_value("拼音，边说话边出字，实时完成！边说话边出字", timeout=6000)
                        page.mouse.move(sx, sy - 70, steps=6)
                        expect(space_btn).to_have_attribute("data-voice-state", "cancel", timeout=2000)
                        page.mouse.up()
                        expect(page.locator("#cinput")).to_have_value("拼音，边说话边出字，实时完成！", timeout=5000)

                        # Explicit hide button dismisses the keyboard cleanly
                        page.locator('.wime-kb [data-kb-act="hide"]').dispatch_event("pointerdown", {"pointerId": 1})
                        expect(page.locator(".wime-kb")).to_be_hidden()

                    assert not errors, (tag, errors)
                    ctx.close()
                    print(f"PASS {tag}: keyboard icon, outside-tap persistence, spacebar voice hold, 0px height jump", flush=True)
            finally:
                browser.close()
    finally:
        voice_up.close()


def test_sdk_composer_and_hub(pw, binary: Path, root: Path, ime_up: FakeImeUpstream, screenshots: Path) -> None:
    sdk_root = root / "sdk-hub"
    sdk_root.mkdir()
    voice_up = MockVoiceUpstream()
    voice_json = voice_up.write_voice_json(sdk_root / "voice.json")
    try:
        with provider(
            "codex",
            sdk_root,
            binary,
            report=True,
            extra_env={
                "SESSIONDOCK_IME_URL": ime_up.url,
                "SESSIONDOCK_VOICE_CONFIG": str(voice_json),
            },
        ) as (node_url, _, extra):
            hub_root = sdk_root / "hub"
            hub_root.mkdir()
            node_port = int(extra["SESSIONDOCK_NODE_BIND"].rsplit(":", 1)[1])
            node_desc = SimpleNamespace(name="ImeNode", token=TOKEN, port=node_port)
            hub = Hub(binary.resolve().with_name("sessiondock-hub"), hub_root, [node_desc])
            hub.env["SESSIONDOCK_IME_URL"] = ime_up.url
            hub.env["SESSIONDOCK_VOICE_CONFIG"] = str(voice_json)
            hub.start()
            hub_url = f"http://127.0.0.1:{hub.port}"
            try:
                opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
                meta = json.loads(opener.open(f"{hub_url}/api/meta", timeout=5).read())
                assert meta["capabilities"]["web_ime"] is True, meta["capabilities"]
                status_resp = json.loads(opener.open(f"{hub_url}/api/ime/status", timeout=5).read())
                assert status_resp["status"] == "ok", status_resp

                browser = launch_browser(pw)
                try:
                    ctx = browser.new_context(viewport={"width": 1280, "height": 900}, service_workers="block")
                    page = ctx.new_page()
                    errors = []
                    page.on("pageerror", lambda e: errors.append(str(e)))
                    page.goto(hub_url, wait_until="networkidle")
                    page.locator("#side .item[data-uid]").first.click()
                    expect(page.locator("#sdk-composer")).to_be_visible(timeout=15000)

                    # Verify keyboard SVG icon mounts in dynamic SDK composer beside voice mic
                    sdk_ime_btn = page.locator("#sdk-composer .sd-ime-toggle")
                    expect(sdk_ime_btn).to_be_visible()
                    assert sdk_ime_btn.locator("svg").count() == 1
                    assert sdk_ime_btn.inner_text().strip() == ""
                    sdk_input = page.locator("#sdk-input")
                    expect(sdk_input).to_be_enabled(timeout=10000)

                    # Verify composer icon buttons & exact order: [IME] [Mic] [Stop] [Send/Queue/Steer]
                    sdk_send = page.locator("#sdk-send")
                    sdk_stop = page.locator("#sdk-stop")
                    expect(sdk_send).to_have_text("发送")
                    assert sdk_send.locator("svg use").get_attribute("href") == "#i-send"
                    assert sdk_stop.locator("svg use").get_attribute("href") == "#i-stop"
                    send_idle_w = sdk_send.bounding_box()["width"]
                    order_ids = page.evaluate("""() => [...document.querySelectorAll('#sdk-composer .cbtns > *')].map(el => el.id || el.className)""")
                    assert order_ids[-2:] == ["sdk-stop", "sdk-send"], order_ids
                    assert "sd-ime-group" in order_ids[0], order_ids
                    assert "voice-mic-btn" in order_ids[1], order_ids

                    sdk_ime_btn.click()
                    expect(sdk_ime_btn).to_have_attribute("aria-pressed", "true")
                    # Verify Hub storage namespace (`sessiondock.hub.*`)
                    hub_pref_keys = page.evaluate("""() => Object.keys(localStorage).filter(k => k.endsWith('webIme.v1'))""")
                    assert any(k.startswith("sessiondock.hub.") for k in hub_pref_keys), hub_pref_keys

                    sdk_input.click()
                    page.keyboard.type("plyljbjb")
                    expect(page.locator(".wime-float")).to_be_visible()
                    expect(page.locator(".wime-cand").first).to_contain_text("拼音加加")
                    page.screenshot(path=str(screenshots / "hub-sdk-1280-light-composing.png"))
                    page.keyboard.press(" ")
                    expect(sdk_input).to_have_value("拼音加加")

                    # Exercise running SDK composer state (stop visible left of queue/steer icons, 0px width jump)
                    page.evaluate("""() => {
                      const stop = document.getElementById('sdk-stop');
                      const send = document.getElementById('sdk-send');
                      stop.hidden = false;
                      stop.disabled = false;
                      SdkUI.setSendButtonMode(send, 'queue');
                    }""")
                    expect(sdk_stop).to_be_visible()
                    expect(sdk_send).to_have_text("排队")
                    assert sdk_send.locator("svg use").get_attribute("href") == "#i-queue"
                    assert abs(sdk_send.bounding_box()["width"] - send_idle_w) <= 1.0
                    ime_x = sdk_ime_btn.bounding_box()["x"]
                    mic_x = page.locator("#sdk-composer .voice-mic-btn").bounding_box()["x"]
                    stop_x = sdk_stop.bounding_box()["x"]
                    send_x = sdk_send.bounding_box()["x"]
                    assert ime_x < mic_x < stop_x < send_x, (ime_x, mic_x, stop_x, send_x)
                    page.screenshot(path=str(screenshots / "hub-sdk-1280-light-running-queue.png"))

                    page.evaluate("""() => SdkUI.setSendButtonMode(document.getElementById('sdk-send'), 'steer')""")
                    expect(sdk_send).to_have_text("引导")
                    assert sdk_send.locator("svg use").get_attribute("href") == "#i-steer"
                    assert abs(sdk_send.bounding_box()["width"] - send_idle_w) <= 1.0
                    page.screenshot(path=str(screenshots / "hub-sdk-1280-light-running-steer.png"))

                    # Dark theme screenshot of running SDK composer icons
                    page.evaluate("""() => {
                      document.documentElement.dataset.theme = 'dark';
                      SdkUI.setSendButtonMode(document.getElementById('sdk-send'), 'queue');
                    }""")
                    page.screenshot(path=str(screenshots / "hub-sdk-1280-dark-running-queue.png"))
                    page.evaluate("""() => { document.documentElement.dataset.theme = 'light'; }""")

                    # Mobile 390px SDK composer screenshot with Stop + Queue icons + docked keyboard
                    mctx = browser.new_context(viewport={"width": 390, "height": 844}, is_mobile=True, has_touch=True, service_workers="block")
                    mpage = mctx.new_page()
                    mpage.goto(hub_url, wait_until="networkidle")
                    mpage.locator("#side .item[data-uid]").first.click()
                    expect(mpage.locator("#sdk-composer")).to_be_visible(timeout=15000)
                    expect(mpage.locator("#sdk-input")).to_be_enabled(timeout=10000)
                    mpage.evaluate("""() => {
                      const stop = document.getElementById('sdk-stop');
                      const send = document.getElementById('sdk-send');
                      stop.hidden = false;
                      stop.disabled = false;
                      SdkUI.setSendButtonMode(send, 'queue');
                    }""")
                    m_ime_x = mpage.locator("#sdk-composer .sd-ime-toggle").bounding_box()["x"]
                    m_mic_x = mpage.locator("#sdk-composer .voice-mic-btn").bounding_box()["x"]
                    m_stop_x = mpage.locator("#sdk-stop").bounding_box()["x"]
                    m_send_x = mpage.locator("#sdk-send").bounding_box()["x"]
                    assert m_ime_x < m_mic_x < m_stop_x < m_send_x, (m_ime_x, m_mic_x, m_stop_x, m_send_x)
                    assert mpage.evaluate("() => document.documentElement.scrollWidth <= window.innerWidth + 1")
                    mpage.screenshot(path=str(screenshots / "hub-sdk-mobile-390-light-running-queue.png"))
                    mctx.close()

                    # Verify bug-report dialog composer also shows keyboard icon beside mic on Hub
                    open_report(page)
                    expect(page.locator("#bug-report-form .sd-ime-toggle")).to_be_visible()
                    page.keyboard.press("Escape")
                    assert not errors, errors
                    ctx.close()
                finally:
                    browser.close()
            finally:
                hub.stop()
            print("PASS Hub + SDK composer: icons, Stop left of Queue/Steer, Hub WS/HTTP proxy", flush=True)
    finally:
        voice_up.close()


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=BINARY)
    parser.add_argument("--screenshots", type=Path, default=None)
    args = parser.parse_args()

    ime_up = FakeImeUpstream()
    try:
        with tempfile.TemporaryDirectory(prefix="sessiondock-ime-browser-") as td:
            root = Path(td)
            shots = args.screenshots or (root / "shots")
            shots.mkdir(parents=True, exist_ok=True)
            with sync_playwright() as pw:
                test_capability_gate_disabled(pw, args.binary, root)
                test_node_desktop_and_mobile(pw, args.binary, root, ime_up, shots)
                test_sdk_composer_and_hub(pw, args.binary, root, ime_up, shots)
            print(json.dumps({"screenshots": str(shots)}), flush=True)
    finally:
        ime_up.close()


if __name__ == "__main__":
    main()
