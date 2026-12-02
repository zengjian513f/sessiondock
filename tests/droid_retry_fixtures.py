"""Held native retry/progress sequences for Droid browser coverage."""
# run_validation: skip
import builtins
import json
import os
import threading
import time
from pathlib import Path

from droid_sdk_fixtures import DroidFixture, fake_cli


class DroidRetryFixture(DroidFixture):
    def __init__(self, root):
        super().__init__(root)
        launcher = json.loads(self.launcher.read_text())
        launcher['profiles'][0]['args'] = [str(Path(__file__).resolve()), '--fake-cli']
        self.launcher.write_text(json.dumps(launcher))


if __name__ == '__main__':
    original = builtins.print
    recovery = None
    delayed = []

    def recover(frame):
        notification = frame['params']['notification']
        root = Path(os.environ['SESSIONDOCK_FAKE_DROID_LOG']).parent
        owner = frame['params']['sessionId']

        def notify(event):
            original(json.dumps({**frame, 'params': {'sessionId': owner, 'notification': event}}), flush=True)

        def wait(name):
            deadline = time.monotonic() + 40
            while not (root / name).exists():
                if time.monotonic() > deadline:
                    raise TimeoutError(name)
                time.sleep(.02)

        progress = [
            ('thinking', {'type': 'thinking_text_delta', 'messageId': 'retry-thinking',
                          'blockIndex': 0, 'textDelta': 'Recovered native thinking'}),
            ('text', {'type': 'assistant_text_delta', 'messageId': 'retry-text',
                      'blockIndex': 0, 'textDelta': 'Recovered native answer'}),
            ('tool', {'type': 'tool_call', 'toolUse': {'id': 'retry-tool', 'name': 'Read',
                                                     'input': {'path': 'synthetic.txt'}}}),
            ('message', notification),
        ]
        for kind, event in progress:
            notify({'type': 'llm_retry', 'attempt': 2, 'reason': 'overloaded'})
            notify({'type': 'assistant_message_retracted', 'messageId': 'retracted'})
            notify({'type': 'session_title_updated', 'title': 'Retry recovery', 'updateType': 'llm_generated'})
            wait('resume-' + kind)
            notify(event)
            wait('observed-' + kind)
        for args, kwargs in delayed:
            original(*args, **kwargs)

    def emit(*args, **kwargs):
        global recovery
        if len(args) != 1 or not isinstance(args[0], str):
            return original(*args, **kwargs)
        try:
            frame = json.loads(args[0])
        except ValueError:
            return original(*args, **kwargs)
        notification = frame.get('params', {}).get('notification', {})
        message = notification.get('message', {})
        if message.get('content') == [{'type': 'text', 'text': 'Droid final retry recovery'}]:
            recovery = threading.Thread(target=recover, args=(frame,), daemon=True)
            recovery.start()
        elif recovery and recovery.is_alive() and notification.get('type') in (
                'session_token_usage_changed', 'agent_turn_completed'):
            delayed.append((args, kwargs))
        else:
            original(*args, **kwargs)

    builtins.print = emit
    fake_cli()
