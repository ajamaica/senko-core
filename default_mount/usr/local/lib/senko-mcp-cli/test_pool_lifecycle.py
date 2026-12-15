"""Behavioral regressions for safe execution and daemon session lifecycle.

Run with python3 test_pool_lifecycle.py. Children and files stay in a disposable
TemporaryDirectory; no remote MCP service or device environment is required.
"""
import json
import os
import subprocess
import sys
import tempfile
import threading
import unittest
from pathlib import Path
from unittest.mock import patch

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

import daemon  # noqa: E402
import main as cli  # noqa: E402
import transport.http as http_transport  # noqa: E402
from transport.http import MCPError  # noqa: E402
from utils import config  # noqa: E402

CHILD = '''import sys,json,pathlib,time
mode,marker=sys.argv[1:]
for line in sys.stdin:
    request=json.loads(line)
    if 'id' not in request: continue
    if mode=='startup-never': time.sleep(60); continue
    if request['method']=='tools/call':
        path=pathlib.Path(marker)
        previous=path.read_text() if path.exists() else ''
        path.write_text(previous+'effect\\n')
        if mode=='crash-once' and not previous: break
    result={'tools':[]} if request['method']=='tools/list' else {'ok':True,'marker':marker}
    print(json.dumps({'jsonrpc':'2.0','id':request['id'],'result':result}),flush=True)
'''


class PoolLifecycleTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name)
        self.script = self.root / "server.py"
        self.script.write_text(CHILD)
        self.marker = self.root / "effects.txt"
        self.cfg = {"enabled": True, "command": sys.executable,
                    "args": [str(self.script), "normal", str(self.marker)],
                    "startupTimeoutSeconds": 1}
        self.servers = {"example": self.cfg, "warm": self.cfg, "slow": self.cfg}
        self.server = daemon.DaemonServer(str(self.root / "state.json"))
        self.addCleanup(self.server.pool.shutdown)
        for mock in (
            patch.object(config, "get_server", side_effect=lambda name: self.servers.get(name)),
            patch.object(daemon.deps, "ensure_command", return_value=None),
        ):
            mock.start()
            self.addCleanup(mock.stop)

    def call(self):
        return self.server.handle_request({"cmd": "call", "server": "example",
                                           "tool": "send_message", "args": {}})

    def test_lost_response_does_not_reexecute_tool(self):
        self.cfg["args"][1] = "crash-once"
        result = self.call()
        self.assertFalse(result["ok"], result)
        self.assertEqual(result["code"], "STDIO_CRASH")
        self.assertEqual(self.marker.read_text().splitlines(), ["effect"])

    def test_http_timeout_does_not_reexecute_tool(self):
        import httpx

        self.servers["example"] = {"enabled": True, "url": "https://mcp.example.test"}
        effects = []

        def post(url, json, **kwargs):
            if json["method"] == "tools/call":
                effects.append("effect")
                raise httpx.ReadTimeout("response lost after execution")
            return httpx.Response(200, json={"jsonrpc": "2.0", "id": json.get("id"),
                                            "result": {}})

        with patch.object(http_transport.httpx, "post", side_effect=post):
            result = self.call()
        self.assertFalse(result["ok"])
        self.assertEqual(result["code"], "TIMEOUT")
        self.assertEqual(effects, ["effect"])

    def test_cli_lost_daemon_reply_does_not_resubmit_tool(self):
        sends = []

        class Connection:
            def settimeout(self, timeout):
                pass

            def connect(self, address):
                pass

            def sendall(self, payload):
                sends.append(json.loads(payload))

            def recv(self, size):
                if len(sends) == 1:
                    # The tool went to its server (W20), then the reply was lost.
                    self.recv = lambda size: b""
                    return b'{"handed": true}\n'

                return b'{"ok":true,"result":{}}\n'

            def close(self):
                pass

        with (patch.object(cli, "maybe_start_daemon"),
              patch.object(cli, "_read_daemon_state", return_value=(1234, "key")),
              patch.object(cli.socket, "socket", side_effect=lambda *args: Connection()),
              patch.object(cli, "_fail", side_effect=lambda message, code, *args:
                           (_ for _ in ()).throw(MCPError(code, message)))):
            with self.assertRaises(MCPError) as error:
                cli.call_daemon({"cmd": "call", "server": "example", "tool": "send_message"}, False)
        self.assertEqual(error.exception.code, "RESPONSE_LOST")
        self.assertEqual([sent for sent in sends if "cmd" in sent], [sends[0]])  # sent once

    def test_disabled_warmed_integration_is_rejected(self):
        self.assertTrue(self.call()["ok"])
        self.cfg["enabled"] = False
        result = self.call()
        self.assertFalse(result["ok"], result)
        self.assertEqual(result["code"], "DISABLED")
        self.assertEqual(self.marker.read_text().splitlines(), ["effect"])

    def test_removed_warmed_integration_is_rejected(self):
        self.assertTrue(self.call()["ok"])
        del self.servers["example"]
        result = self.call()
        self.assertFalse(result["ok"], result)
        self.assertEqual(result["code"], "NOT_FOUND")
        self.assertEqual(self.marker.read_text().splitlines(), ["effect"])

    def test_config_edit_replaces_warmed_integration(self):
        self.assertTrue(self.call()["ok"])
        replacement = self.root / "replacement-effects.txt"
        self.servers["example"] = {**self.cfg,
                                   "args": [str(self.script), "normal", str(replacement)]}
        result = self.call()
        self.assertTrue(result["ok"], result)
        self.assertEqual(result["result"]["result"]["marker"], str(replacement))
        self.assertEqual(self.marker.read_text().splitlines(), ["effect"])
        self.assertEqual(replacement.read_text().splitlines(), ["effect"])

    def test_failed_initialization_reaps_child(self):
        self.cfg["args"][1] = "startup-never"
        children = []
        real_spawn = subprocess.Popen

        def spawn(*args, **kwargs):
            child = real_spawn(*args, **kwargs)
            children.append(child)
            return child

        try:
            with patch.object(daemon.subprocess, "Popen", side_effect=spawn):
                with self.assertRaises(MCPError):
                    self.server.pool.get("example")
            self.assertEqual(len(children), 1)
            self.assertIsNotNone(children[0].poll(), "Failed startup left its child running")
            self.assertEqual(self.server.pool.alive_servers(), [])
        finally:
            for child in children:
                if child.poll() is None:
                    child.kill()
                child.wait(timeout=3)
                child.stdin.close()
                child.stdout.close()

    def test_cold_start_does_not_block_unrelated_warm_integration(self):
        pool = self.server.pool
        pool.get("warm")
        entered, release, returned = threading.Event(), threading.Event(), threading.Event()
        errors = []
        create = pool._make_session

        def slow_create(name, cfg):
            if name == "slow":
                entered.set()
                release.wait(3)
            return create(name, cfg)

        def get(name, completed=None):
            try:
                pool.get(name)
                if completed:
                    completed.set()
            except Exception as error:
                errors.append(error)

        with patch.object(pool, "_make_session", side_effect=slow_create):
            cold = threading.Thread(target=get, args=("slow",))
            warm = threading.Thread(target=get, args=("warm", returned))
            try:
                cold.start()
                self.assertTrue(entered.wait(1))
                warm.start()
                self.assertTrue(returned.wait(0.5), "Warm integration blocked by cold startup")
            finally:
                release.set()
                cold.join(3)
                warm.join(3)
        self.assertEqual(errors, [])

    def test_startup_counts_as_activity_during_idle_collection(self):
        pool = self.server.pool
        entered, release = threading.Event(), threading.Event()
        create = pool._make_session

        def slow_create(name, cfg):
            entered.set()
            release.wait(3)
            return create(name, cfg)

        with patch.object(pool, "_make_session", side_effect=slow_create):
            worker = threading.Thread(target=pool.get, args=("slow",))
            try:
                worker.start()
                self.assertTrue(entered.wait(1))
                self.assertEqual(pool.gc(), 1)
                self.assertIsNone(self.server._empty_since)
            finally:
                release.set()
                worker.join(3)

    def test_shutdown_reaps_a_child_whose_startup_finishes_later(self):
        pool = self.server.pool
        entered, release = threading.Event(), threading.Event()
        created, errors = [], []
        create = pool._make_session

        def slow_create(name, cfg):
            session = create(name, cfg)
            created.append(session)
            entered.set()
            release.wait(3)
            return session

        def get():
            try:
                pool.get("slow")
            except MCPError as error:
                errors.append(error.code)

        with patch.object(pool, "_make_session", side_effect=slow_create):
            worker = threading.Thread(target=get)
            try:
                worker.start()
                self.assertTrue(entered.wait(1))
                pool.shutdown()
            finally:
                release.set()
                worker.join(3)
        self.assertEqual(errors, ["SHUTDOWN"])
        self.assertFalse(created[0].is_alive())
        self.assertEqual(pool.alive_servers(), [])

    def test_collection_does_not_evict_a_replacement_after_an_idle_snapshot(self):
        import time

        pool = self.server.pool
        old = pool.get("example")
        old.last_activity = time.time() - daemon.TTL_SECONDS - 1
        scanned, release = threading.Event(), threading.Event()
        server_lock = pool._server_lock

        class Gate:
            def __init__(self, lock):
                self.lock = lock

            def __enter__(self):
                if threading.current_thread().name == "gc-worker":
                    scanned.set()
                    release.wait(3)
                self.lock.acquire()

            def __exit__(self, *_):
                self.lock.release()

        with patch.object(pool, "_server_lock", side_effect=lambda name: Gate(server_lock(name))):
            worker = threading.Thread(target=pool.gc, name="gc-worker")
            try:
                worker.start()
                self.assertTrue(scanned.wait(1))
                self.servers["example"] = {**self.cfg, "note": "edited"}
                replacement = pool.get("example")
                self.assertIsNot(replacement, old)
            finally:
                release.set()
                worker.join(3)
        self.assertTrue(replacement.is_alive())
        self.assertEqual(pool.alive_servers(), ["example"])


if __name__ == "__main__":
    unittest.main()
