"""Scripted Codex app-server over a Unix socket for the SDK-mode browser suite.

Speaks the same transport as `codex app-server --listen unix://`: an HTTP
Upgrade to WebSocket, then one JSON-RPC message (without "jsonrpc") per text
frame. Standard library only; it never starts or contacts a real Codex. Each
turn appends user/assistant rows to the synthetic rollout, like the daemon.
"""
# run_validation: skip
from __future__ import annotations

import asyncio
import base64
import hashlib
import json
import struct
import threading
import time
import uuid

from history_fixtures import codex_message, codex_row, encoded

GUID = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11"


class FakeAppServer:
    def __init__(self, socket_path, rollout, thread_id, *, token=None):
        self.socket_path = str(socket_path)
        self.tcp = socket_path == "ws://127.0.0.1:0"
        self.token = token
        self.rejected = 0
        self.rollout = rollout
        self.thread_id = thread_id
        self.created = {}
        self.settings = {"model": "fake-sol", "effort": "high"}
        self.service_tiers = {}
        self.extra_models = []
        self.models_available = True
        self.rollout_root = rollout.parent
        self.received = []          # every client message, in order
        self.loop = asyncio.new_event_loop()
        self.ready = threading.Event()
        self.clients = []
        self.query_clients = set()
        self.turn = None
        self.request_seq = 0
        self.used = {"primary": 40, "secondary": 25}
        self.cards = [{"id": "card-a", "resetType": "codexRateLimits", "status": "available", "grantedAt": 1790000000,
                       "expiresAt": 1800000000, "title": "Reset A", "description": "first"},
                      {"id": "card-b", "resetType": "codexRateLimits", "status": "available", "grantedAt": 1790000001,
                       "expiresAt": 1810000000, "title": "Reset B", "description": None}]
        self.waiting = {}           # server request id -> continuation
        self.thread = threading.Thread(target=self._run, daemon=True)

    # ------------------------------------------------------------ lifecycle
    def __enter__(self):
        self.thread.start()
        assert self.ready.wait(10), "fake app-server did not start"
        return self

    def __exit__(self, *exc):
        async def close():
            self.listener.close()
            clients = list(self.clients)
            for writer in clients:
                writer.close()
            await asyncio.gather(*(writer.wait_closed() for writer in clients), return_exceptions=True)
            # Let client handlers observe EOF before stopping the event loop.
            tasks = [task for task in asyncio.all_tasks() if task is not asyncio.current_task()]
            for task in tasks:
                task.cancel()
            await asyncio.gather(*tasks, return_exceptions=True)
            await self.listener.wait_closed()
        asyncio.run_coroutine_threadsafe(close(), self.loop).result(5)
        self.loop.call_soon_threadsafe(self.loop.stop)
        self.thread.join(5)
        self.loop.close()

    def _run(self):
        asyncio.set_event_loop(self.loop)
        if self.tcp:
            self.listener = self.loop.run_until_complete(asyncio.start_server(self._client, "127.0.0.1", 0))
            self.socket_path = f"ws://127.0.0.1:{self.listener.sockets[0].getsockname()[1]}"
        else:
            self.listener = self.loop.run_until_complete(asyncio.start_unix_server(self._client, path=self.socket_path))
        self.ready.set()
        self.loop.run_forever()

    def methods(self, name):
        return [m for m in list(self.received) if m.get("method") == name]

    def responses(self):
        return [m for m in list(self.received) if "method" not in m and "id" in m]

    def wait_for(self, predicate, timeout=15):
        deadline = time.time() + timeout
        while time.time() < deadline:
            found = predicate()
            if found:
                return found
            time.sleep(0.05)
        raise AssertionError("fake app-server condition not met; received=" + json.dumps(self.received)[-2000:])

    # ------------------------------------------------------------ transport
    async def _client(self, reader, writer):
        try:
            head = await reader.readuntil(b"\r\n\r\n")
        except (asyncio.IncompleteReadError, ConnectionError):
            writer.close()
            return  # A reachability probe connects and leaves.
        if self.token is not None:
            headers = dict(line.split(":", 1) for line in head.decode("latin1").split("\r\n")[1:] if ":" in line)
            authorization = next((value.strip() for name, value in headers.items() if name.lower() == "authorization"), "")
            if authorization != "Bearer " + self.token:
                self.rejected += 1
                writer.write(b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\n\r\n")
                await writer.drain()
                writer.close()
                return
        key = ""
        for line in head.decode("latin1").split("\r\n"):
            if line.lower().startswith("sec-websocket-key:"):
                key = line.split(":", 1)[1].strip()
        accept = base64.b64encode(hashlib.sha1((key + GUID).encode()).digest()).decode()
        writer.write(("HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n"
                      f"Sec-WebSocket-Accept: {accept}\r\n\r\n").encode())
        await writer.drain()
        self.clients.append(writer)
        try:
            while True:
                text = await self._frame(reader, writer)
                if text is None:
                    break
                message = json.loads(text)
                self.received.append(message)
                if message.get('method') == 'initialize' and message.get('params',{}).get('clientInfo',{}).get('name') == 'sessiondock-query':
                    self.query_clients.add(writer)
                await self._handle(writer, message)
        except (asyncio.IncompleteReadError, ConnectionError):
            pass
        finally:
            self.query_clients.discard(writer)
            if writer in self.clients:
                self.clients.remove(writer)
            writer.close()

    async def _frame(self, reader, writer):
        payload = b""
        while True:
            b1, b2 = await reader.readexactly(2)
            opcode, length = b1 & 0x0F, b2 & 0x7F
            if length == 126:
                length = struct.unpack(">H", await reader.readexactly(2))[0]
            elif length == 127:
                length = struct.unpack(">Q", await reader.readexactly(8))[0]
            mask = await reader.readexactly(4) if b2 & 0x80 else b"\0\0\0\0"
            data = bytes(c ^ mask[i % 4] for i, c in enumerate(await reader.readexactly(length)))
            if opcode == 8:
                return None
            if opcode == 9:
                await self._write(writer, data, opcode=10)
                continue
            payload += data
            if b1 & 0x80:
                return payload.decode()

    async def _write(self, writer, data, opcode=1):
        header = bytes([0x80 | opcode])
        if len(data) < 126:
            header += bytes([len(data)])
        elif len(data) < 65536:
            header += bytes([126]) + struct.pack(">H", len(data))
        else:
            header += bytes([127]) + struct.pack(">Q", len(data))
        writer.write(header + data)
        await writer.drain()

    async def send(self, writer, message):
        await self._write(writer, json.dumps(message).encode())

    async def notify(self, method, params):
        if method == "thread/settings/updated":
            self.settings = params["threadSettings"].copy()
        params = {"threadId": self.thread_id, **params}
        for writer in list(self.clients):
            await self.send(writer, {"method": method, "params": params})

    def set_settings(self, model, effort):
        asyncio.run_coroutine_threadsafe(self.notify("thread/settings/updated", {
            "threadSettings": {"model": model, "effort": effort}}), self.loop).result(timeout=5)

    # ------------------------------------------------------------ protocol
    async def _handle(self, writer, message):
        method, mid, params = message.get("method"), message.get("id"), message.get("params") or {}
        if method is None:
            continuation = self.waiting.pop(mid, None)
            if continuation:
                await continuation(message.get("result") or {})
            return
        if mid is None:
            return
        reply = lambda result: self.send(writer, {"id": mid, "result": result})
        if method == "initialize":
            await reply({"userAgent": "fake/0", "codexHome": "/synthetic", "platformFamily": "unix", "platformOs": "linux"})
        elif method == "thread/start":
            self.thread_id = str(uuid.uuid4())
            self.rollout = self.rollout_root / f"rollout-2026-10-17T10-00-00-{self.thread_id}.jsonl"
            result = {"thread": {"id": self.thread_id, "path": str(self.rollout), "cwd": params["cwd"],
                       "createdAt": 1792224000, "status": {"type": "idle"}, "turns": []},
                      "model": params.get("model", "fake-sol"),
                      "reasoningEffort": params.get("config", {}).get("model_reasoning_effort", "low")}
            self.created[self.thread_id] = result
            self.settings = {"model": result["model"], "effort": result["reasoningEffort"]}
            if "serviceTier" in params:
                result["serviceTier"] = self.settings["serviceTier"] = params["serviceTier"]
            await reply(result)
        elif method == "thread/list":
            await reply({"data": [], "nextCursor": None})
        elif method == "thread/read":
            await reply({"thread": {"id": params["threadId"], "modelProvider": "openai"}})
        elif method == "thread/resume":
            if params.get("threadId") != self.thread_id:
                await self.send(writer, {"id": mid, "error": {"code": -32602, "message": "no rollout found"}})
                return
            await reply({"thread": {"id": self.thread_id, "path": str(self.rollout), "status": {"type": "idle"}, "turns": [], "name": None},
                         "model": self.settings["model"], "reasoningEffort": self.settings["effort"]})
        elif method == "model/list":
            if not self.models_available:
                await self.send(writer, {"id": mid, "error": {"code": -32000, "message": "catalog unavailable"}})
                return
            await reply({"data": [
                {"id": "fake-sol", "model": "fake-sol", "displayName": "Fake Sol", "hidden": False, "isDefault": True,
                 "supportedReasoningEfforts": [{"reasoningEffort": "low", "description": "fast"},
                                               {"reasoningEffort": "high", "description": "deep"}],
                 "serviceTiers": self.service_tiers.get("fake-sol", []),
                 "defaultReasoningEffort": "low"},
                {"id": "fake-luna", "model": "fake-luna", "displayName": "Fake Luna", "hidden": False, "isDefault": False,
                 "supportedReasoningEfforts": [{"reasoningEffort": "medium", "description": "mid"}],
                 "serviceTiers": self.service_tiers.get("fake-luna", []),
                 "defaultReasoningEffort": "medium"},
                *self.extra_models], "nextCursor": None})
        elif method == "account/rateLimits/read":
            bucket = self._bucket()
            await reply({"rateLimits": bucket, "rateLimitsByLimitId": {"codex": bucket},
                         "rateLimitResetCredits": {"availableCount": len(self.cards), "credits": list(self.cards)}})
        elif method == "account/rateLimitResetCredit/consume":
            self.cards = [card for card in self.cards if card["id"] != params.get("creditId")]
            self.used = {"primary": 0, "secondary": 0}
            await reply({"outcome": "reset"})
            for client in list(self.clients):
                await self.send(client, {"method": "account/rateLimits/updated", "params": {"rateLimits": self._bucket()}})
        elif method == "turn/settings/update":
            assert params['turnId'] == self.turn, params
            self.active_settings = {key:value for key,value in params.items() if key not in ('threadId','turnId')}
            await reply({'status':'applied'})
        elif method == "thread/settings/update":
            self.settings.update({key: value for key, value in params.items() if key != 'threadId'})
            await self.notify('thread/settings/updated', {'threadSettings': self.settings.copy()})
            await reply({})
        elif method == "turn/start":
            settings = {key: params.get(key, value) for key, value in self.settings.items()}
            await self.notify("thread/settings/updated", {"threadSettings": settings})
            if not self.rollout.exists():
                self.rollout.write_bytes(encoded(codex_row("session_meta", {
                    "id": self.thread_id, "cwd": self.created[self.thread_id]["thread"]["cwd"],
                    "timestamp": "2026-10-17T10:00:00Z"})))
            text = params["input"][0]["text"]
            turn_id = f"turn-{len(self.methods('turn/start'))}"
            self.turn = turn_id
            await reply({"turn": {"id": turn_id, "status": "inProgress", "items": []}})
            asyncio.ensure_future(self._script(turn_id, text, params["input"]))
        elif method == "turn/steer":
            assert params.get("expectedTurnId") == self.turn, params
            await reply({"turnId": self.turn})
            text = params["input"][0]["text"]
            await self._user_item(self.turn, text, suffix="steer")
        elif method == "turn/interrupt":
            await reply({})
            turn_id, self.turn = self.turn, None
            await self.notify("thread/status/changed", {"status": {"type": "idle"}})
            await self.notify("turn/completed", {"turn": {"id": turn_id, "status": "interrupted", "items": []}})
        elif method == "thread/unsubscribe":
            await reply({"status": "unsubscribed"})
        else:
            await self.send(writer, {"id": mid, "error": {"code": -32601, "message": f"unknown {method}"}})

    def _bucket(self):
        return {"limitId": "codex", "limitName": None, "planType": "pro", "rateLimitReachedType": None,
                "primary": {"usedPercent": self.used["primary"], "windowDurationMins": 300, "resetsAt": 1790500000},
                "secondary": {"usedPercent": self.used["secondary"], "windowDurationMins": 10080, "resetsAt": 1791000000},
                "credits": {"hasCredits": True, "unlimited": False, "balance": "1234.5"}}

    async def _user_item(self, turn_id, text, suffix="user", content=None):
        item = {"type": "userMessage", "id": f"{turn_id}-{suffix}", "content": content if content is not None else [{"type": "text", "text": text}]}
        await self.notify("item/started", {"turnId": turn_id, "item": item})
        await self.notify("item/completed", {"turnId": turn_id, "item": item})

    async def _agent(self, turn_id, item_id, text, phase):
        await self.notify("item/started", {"turnId": turn_id, "item": {"type": "agentMessage", "id": item_id, "text": "", "phase": phase}})
        for word in text.split(" "):
            await self.notify("item/agentMessage/delta", {"turnId": turn_id, "itemId": item_id, "delta": word + " "})
            await asyncio.sleep(0.03)
        await self.notify("item/completed", {"turnId": turn_id, "item": {"type": "agentMessage", "id": item_id, "text": text + " ", "phase": phase}})

    async def _request(self, method, params, continuation):
        request_id = self.request_seq
        self.request_seq += 1
        self.waiting[request_id] = continuation
        for writer in list(self.clients):
            await self.send(writer, {"method": method, "id": request_id, "params": {"threadId": self.thread_id, **params}})
        return request_id

    async def _script(self, turn_id, text, content=None):
        await self.notify("thread/status/changed", {"status": {"type": "active", "activeFlags": []}})
        await self.notify("turn/started", {"turn": {"id": turn_id, "status": "inProgress", "items": []}})
        await self._user_item(turn_id, text, content=content)
        if text.startswith("approve"):
            await self._agent(turn_id, f"{turn_id}-c1", "Working on it", "commentary")
            command = {"type": "commandExecution", "id": f"{turn_id}-cmd", "command": "/bin/sh -lc 'echo synthetic'",
                       "cwd": "/synthetic/sdk", "status": "inProgress", "commandActions": [{"type": "unknown", "command": "echo synthetic"}],
                       "aggregatedOutput": None, "exitCode": None, "durationMs": None}
            await self.notify("item/started", {"turnId": turn_id, "item": command})
            await self.notify("thread/status/changed", {"status": {"type": "active", "activeFlags": ["waitingOnApproval"]}})

            async def approved(result, request_id=None):
                decision = result.get("decision")
                rid = self.request_seq - 1
                await self.notify("serverRequest/resolved", {"requestId": rid})
                await self.notify("thread/status/changed", {"status": {"type": "active", "activeFlags": []}})
                ok = decision == "accept"
                if ok:
                    await self.notify("item/commandExecution/outputDelta", {"turnId": turn_id, "itemId": command["id"], "delta": "synthetic\n"})
                await self.notify("item/completed", {"turnId": turn_id, "item": {**command, "status": "completed" if ok else "declined",
                                  "aggregatedOutput": "synthetic\n" if ok else None, "exitCode": 0 if ok else None, "durationMs": 12}})
                final = "All done after approval" if ok else "Command was declined"
                await self._agent(turn_id, f"{turn_id}-final", final, "final_answer")
                await self.notify("thread/tokenUsage/updated", {"turnId": turn_id, "tokenUsage": {
                    "total": {"totalTokens": 2000}, "last": {"totalTokens": 1000}, "modelContextWindow": 4000}})
                self._persist(text, final)
                self.turn = None
                await self.notify("thread/status/changed", {"status": {"type": "idle"}})
                await self.notify("turn/completed", {"turn": {"id": turn_id, "status": "completed", "items": []}})

            await self._request("item/commandExecution/requestApproval", {
                "turnId": turn_id, "itemId": command["id"], "reason": "Synthetic approval reason",
                "command": command["command"], "cwd": "/synthetic/sdk",
                "availableDecisions": ["accept", "acceptForSession", "decline", "cancel"]}, approved)
        elif text.startswith("ask"):
            async def answered(result):
                rid = self.request_seq - 1
                await self.notify("serverRequest/resolved", {"requestId": rid})
                choice = result["answers"]["color"]["answers"][0]
                await self._agent(turn_id, f"{turn_id}-answer", f"You picked {choice}", "commentary")
            await self._request("item/tool/requestUserInput", {
                "turnId": turn_id, "itemId": f"{turn_id}-ask", "isBlocking": True,
                "questions": [{"id": "color", "header": "Color", "question": "Which color?", "isOther": False,
                               "options": [{"label": "Red", "description": "warm"}, {"label": "Blue", "description": "cool"}]}]},
                answered)
            # The turn stays in flight until the page interrupts it.

    def _persist(self, user, assistant):
        with open(self.rollout, "ab") as handle:
            handle.write(encoded(codex_message("user", user)))
            handle.write(encoded(codex_message("assistant", assistant)))
