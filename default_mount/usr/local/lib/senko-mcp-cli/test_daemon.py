"""Contract tests for daemon.py.

The rules are in docs/cleanroom/shared/mcp-cli-daemon.md; every test name
starts with the id of the rule it pins. Run from any directory:

    python3 test_daemon.py

Servers are stand-ins: a small script started as a child process, and a web
server on 127.0.0.1. Every file lives in a temporary directory, nothing leaves
the machine, and no real server store or token file is opened. Some tests use
the daemon object inside this process; the ones about the socket, the files
and stopping run it as a separate process through a small launcher that does
what the front end does before it hands over.
"""
import errno
import json
import logging
import os
import re
import signal
import socket
import stat
import subprocess
import sys
import tempfile
import textwrap
import threading
import time
import unittest
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from unittest import mock

PACKAGE = Path(__file__).resolve().parent
sys.path.insert(0, str(PACKAGE))

import daemon  # noqa: E402
import transport.http as http  # noqa: E402
from transport.http import MCPError  # noqa: E402
from utils import config, deps  # noqa: E402

HELLO = {
    "protocolVersion": "2025-06-18",
    "capabilities": {},
    "clientInfo": {"name": "senko-mcp-cli", "version": "1.0.0"},
}
PROXY_NAMES = ("HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "NO_PROXY",
               "http_proxy", "https_proxy", "all_proxy", "no_proxy")
LOG_FORMAT = "%(asctime)s %(levelname)s %(message)s"
RETURNED = 23  # the launcher's exit status when run() came back normally

# --------------------------------------------------------------------------
# The stand-in child server
# --------------------------------------------------------------------------

STUB = r'''
import json, os, signal, stat, sys, time

journal, mode, tag = sys.argv[1], sys.argv[2], sys.argv[3]
me = os.getpid()


def note(event, **facts):
    facts.update(event=event, tag=tag, pid=me)
    with open(journal, "a", encoding="utf-8") as out:
        out.write(json.dumps(facts) + "\n")


def put(text):
    sys.stdout.write(text + "\n")
    sys.stdout.flush()


def answer(request, **members):
    put(json.dumps(dict({"jsonrpc": "2.0", "id": request["id"]}, **members)))


def on_term(*_):
    note("sigterm")
    os._exit(0)


signal.signal(signal.SIGTERM, on_term)
note("start", pgid=os.getpgrp(), sid=os.getsid(0), cwd=os.getcwd(), argv=sys.argv[4:],
     env={k: v for k, v in os.environ.items() if k.startswith("STUB_")},
     piped=[stat.S_ISFIFO(os.fstat(0).st_mode), stat.S_ISFIFO(os.fstat(1).st_mode)],
     stderr_null=os.path.samestat(os.fstat(2), os.stat(os.devnull)))
if mode == "exit-at-once":
    sys.exit(0)
listings = 0
for line in sys.stdin:
    request = json.loads(line)
    note("got", msg=request, line=line)
    if "id" not in request or "method" not in request or mode == "mute":
        continue
    method = request["method"]
    if method == "initialize":
        if mode == "hello-error":
            answer(request, error={"code": -32600, "message": "hello refused"})
        elif mode == "hello-odd":
            answer(request, result="anything at all")
        elif mode.startswith("hello-late:"):
            time.sleep(float(mode.split(":")[1]))
            answer(request, result={})
        else:
            answer(request, result={"protocolVersion": "1999-01-01"})
    elif method == "tools/list":
        listings += 1
        if mode == "list-null":
            answer(request, result=None)
        elif mode == "list-empty":
            answer(request, result={})
        elif mode == "list-none":
            answer(request, result={"tools": None})
        elif mode == "list-text":
            answer(request, result={"tools": "echo"})
        elif mode == "list-array":
            answer(request, result=[{"name": "echo"}])
        elif mode == "list-grows":
            answer(request, result={"tools": [{"name": "t%d" % n} for n in range(1, listings + 1)],
                                    "nextCursor": "more"})
        elif mode == "list-dies":
            sys.exit(0)
        elif mode == "list-dies-once" and not os.path.exists(journal + ".flag"):
            open(journal + ".flag", "w").close()
            sys.exit(0)
        else:
            answer(request, result={"tools": [{"name": "echo"}]})
    elif method == "ping":
        if mode == "ping-dies":
            sys.exit(0)
        elif mode == "ping-dies-once" and not os.path.exists(journal + ".flag"):
            open(journal + ".flag", "w").close()
            sys.exit(0)
        elif mode == "ping-silent":
            pass  # a hand-written server that drops what it does not know
        elif mode == "ping-unknown":
            answer(request, error={"code": -32601, "message": "Method not found"})
        else:
            answer(request, result={})
    elif method == "tools/call":
        tool = request["params"]["name"]
        given = request["params"]["arguments"]
        if tool == "slow":
            note("busy")
            time.sleep(given["seconds"])
            note("free")
            answer(request, result={"done": True})
        elif tool == "fail":
            answer(request, error={"code": -32000, "message": given.get("message", "tool failed")})
        elif tool == "fail-bare":
            answer(request, error={"code": -32001})
        elif tool == "fail-text":
            answer(request, error="plain text")
        elif tool == "falsy-error":
            answer(request, error={}, result={"fine": 1})
        elif tool == "no-result":
            answer(request)
        elif tool == "is-error":
            answer(request, result={"isError": True, "content": [{"type": "text", "text": "no"}]})
        elif tool == "die":
            sys.exit(0)
        elif tool == "exit-after":
            answer(request, result={"bye": True})
            sys.exit(0)
        elif tool == "array-line":
            put("[1, 2]")
            put("7")
            put("null")
            answer(request, result={"after": "values"})
        elif tool == "noise":
            put("")
            put("   ")
            put("this is not json")
            put(json.dumps({"jsonrpc": "2.0", "method": "notifications/progress", "params": {}}))
            put(json.dumps({"jsonrpc": "2.0", "id": request["id"] + 1000, "result": "other id"}))
            put(json.dumps({"jsonrpc": "2.0", "id": str(request["id"]), "result": "text id"}))
            put(json.dumps({"jsonrpc": "2.0", "id": 900, "method": "roots/list"}))
            answer(request, result={"after": "noise"})
        elif tool == "close-stdin":
            answer(request, result={"closing": True})
            os.close(0)
            time.sleep(1.0)
            os._exit(0)
        elif tool == "grandchild":
            import subprocess
            helper = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(30)"],
                                      stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                                      stderr=subprocess.DEVNULL)
            answer(request, result={"helper": helper.pid})
        elif tool == "exit-leaving-helper":
            import subprocess
            subprocess.Popen([sys.executable, "-c", "import time; time.sleep(30)"],
                             stdin=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            os._exit(0)
        elif tool == "endless":
            sys.stdout.flush()
            while True:
                os.write(1, b"x" * 65536)
        elif tool == "deaf":
            answer(request, result={"deaf": True})
            time.sleep(30)
        elif tool == "asks":
            put(json.dumps({"jsonrpc": "2.0", "id": "p-1", "method": "ping"}))
            put(json.dumps({"jsonrpc": "2.0", "id": 77, "method": "sampling/createMessage",
                            "params": {"secret": "not for the log"}}))
            answer(request, result={"asked": True})
        elif tool == "bad-bytes":
            sys.stdout.flush()
            os.write(1, b"\xff\xfe not text at all\n")
            os.write(1, b'{"jsonrpc": "2.0", "id": %d, "result": {"text": "caf\xe9"}}\n' % request["id"])
        elif tool == "surrogate":
            put('{"jsonrpc": "2.0", "id": %d, "result": {"text": "\\ud800"}}' % request["id"])
        elif tool == "stderr-flood":
            for _ in range(40):
                os.write(2, b"x" * 8192)
            answer(request, result={"flooded": True})
        else:
            answer(request, result={"content": given, "pid": me})
note("eof")
'''

# What the front end does in the process it turns into the daemon, with every
# path and knob taken from one JSON argument.
LAUNCHER = r'''
import json, logging, os, sys

plan = json.loads(sys.argv[1])
sys.path.insert(0, plan["package"])
import daemon
import transport.http as http
from utils import config, deps

config.CONFIG_DIR = plan["store_dir"]
config.CONFIG_PATH = os.path.join(plan["store_dir"], "servers.json")
deps.LOG_PATH = plan["cli_log"]
http.OAUTH_DIR = plan["oauth_dir"]
for name, value in plan["knobs"].items():
    setattr(daemon, name, value)
if plan["accept_breaks_when"]:
    # From the moment that file exists, taking a new client fails the way it
    # does when the process has run out of descriptors.
    import errno, socket
    real_accept = socket.socket.accept

    def accept(self):
        if os.path.exists(plan["accept_breaks_when"]):
            raise OSError(errno.EMFILE, os.strerror(errno.EMFILE))
        return real_accept(self)

    socket.socket.accept = accept
logging.basicConfig(filename=plan["log"], level=logging.INFO,
                    format="%(asctime)s %(levelname)s %(message)s")
if plan.get("threads_fail_when"):
    # From the moment that file exists, no new thread can be started, as
    # when the machine has reached its task limit.
    import threading
    real_start = threading.Thread.start

    def start(self):
        if os.path.exists(plan["threads_fail_when"]) and self.name != "mcp-sweep":
            raise RuntimeError("can't start new thread")
        return real_start(self)

    threading.Thread.start = start
daemon.DaemonServer(plan["state_file"], plan.get("chat")).run()
sys.exit(23)
'''


HANDED = b'{"handed": true}\n'
GO = b'{"go": true}\n'


def without_handed(raw):
    """The reply line, after the mark a call sends once its tool is handed over (W20)."""
    return raw[len(HANDED):] if raw.startswith(HANDED) else raw


def gone(pid, within=3.0):
    """True once no process (not even an unreaped one) has this pid."""
    limit = time.monotonic() + within
    while time.monotonic() < limit:
        try:
            os.kill(pid, 0)
        except ProcessLookupError:
            return True
        except PermissionError:
            return False
        time.sleep(0.02)
    return False


def ended(pid, within=3.0):
    """True once our own child `pid` has finished; it is not collected here."""
    limit = time.monotonic() + within
    while time.monotonic() < limit:
        try:
            if os.waitid(os.P_PID, pid, os.WEXITED | os.WNOWAIT | os.WNOHANG) is not None:
                return True
        except ChildProcessError:
            return True
        time.sleep(0.02)
    return False


def read_journal(path, event=None, tag=None):
    if not os.path.exists(path):
        return []
    with open(path, encoding="utf-8") as lines:
        rows = [json.loads(line) for line in lines if line.strip()]
    return [row for row in rows
            if (event is None or row["event"] == event) and (tag is None or row["tag"] == tag)]


def clean_environment():
    env = {k: v for k, v in os.environ.items() if k not in PROXY_NAMES}
    return env


# --------------------------------------------------------------------------
# The stand-in web server
# --------------------------------------------------------------------------

class _Post(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *args):
        pass

    def do_POST(self):
        size = int(self.headers.get("Content-Length") or 0)
        message = json.loads(self.rfile.read(size))
        web = self.server.owner
        web.seen.append((self.path, message.get("method"), dict(self.headers), message))
        if "id" not in message:
            self._send(202, b"")
            return
        method = message["method"]
        status, body = 200, {"jsonrpc": "2.0", "id": message["id"]}
        if method == "initialize":
            body["result"] = {}
        elif method == "tools/list":
            body["result"] = {"tools": [{"name": "web-echo"}]}
        else:
            tool = message["params"]["name"]
            given = message["params"]["arguments"]
            if tool in ("slow", "stall"):
                web.enter(self.path)
                time.sleep(given["seconds"])
                web.leave(self.path)
                body["result"] = {"done": True}
            elif tool == "boom":
                self._send(500, b"kaput")
                return
            elif tool == "rpc-fail":
                body["error"] = {"code": -32000, "message": given["message"]}
            else:
                body["result"] = {"content": given}
        self._send(status, json.dumps(body).encode())

    def _send(self, status, payload):
        try:
            self.send_response(status)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(payload)))
            self.end_headers()
            self.wfile.write(payload)
        except OSError:
            pass


class _QuietServer(ThreadingHTTPServer):
    daemon_threads = True
    block_on_close = False

    def handle_error(self, request, client_address):
        pass


class Web:
    def __init__(self, case):
        self.seen = []
        self._guard = threading.Lock()
        self._busy = {}
        self.peak = {}
        self.peak_overall = 0
        self._server = _QuietServer(("127.0.0.1", 0), _Post)
        self._server.owner = self
        self.port = self._server.server_address[1]
        worker = threading.Thread(target=self._server.serve_forever, daemon=True)
        worker.start()
        case.addCleanup(self._close)

    def _close(self):
        self._server.shutdown()
        self._server.server_close()

    def url(self, path="/mcp"):
        return "http://127.0.0.1:%d%s" % (self.port, path)

    def enter(self, path):
        with self._guard:
            self._busy[path] = self._busy.get(path, 0) + 1
            self.peak[path] = max(self.peak.get(path, 0), self._busy[path])
            self.peak_overall = max(self.peak_overall, sum(self._busy.values()))

    def leave(self, path):
        with self._guard:
            self._busy[path] -= 1

    def methods(self):
        return [method for _path, method, _headers, _message in self.seen]


# --------------------------------------------------------------------------
# The daemon object inside this process
# --------------------------------------------------------------------------

class Bench(unittest.TestCase):
    def setUp(self):
        holder = tempfile.TemporaryDirectory()
        self.addCleanup(holder.cleanup)
        self.root = Path(holder.name).resolve()
        store_dir = self.root / "store"
        store_dir.mkdir()
        self.stub = self.root / "stub.py"
        self.stub.write_text(STUB, encoding="utf-8")
        self.journal = self.root / "journal.jsonl"
        environment = mock.patch.dict(os.environ)
        environment.start()
        self.addCleanup(environment.stop)
        for name in PROXY_NAMES:
            os.environ.pop(name, None)
        for owner, name, value in (
            (config, "CONFIG_DIR", str(store_dir)),
            (config, "CONFIG_PATH", str(store_dir / "servers.json")),
            (deps, "LOG_PATH", str(self.root / "cli.log")),
            (http, "OAUTH_DIR", str(self.root / "oauth")),
        ):
            swap = mock.patch.object(owner, name, value)
            swap.start()
            self.addCleanup(swap.stop)
        quiet = logging.NullHandler()
        logging.getLogger().addHandler(quiet)
        self.addCleanup(logging.getLogger().removeHandler, quiet)
        self.entries = {}
        self.server = daemon.DaemonServer(str(self.root / "state.json"))
        self.addCleanup(self.server.pool.shutdown)

    # -- the store ---------------------------------------------------------

    def child(self, mode="serve", *extra, tag="one", **fields):
        entry = {"command": sys.executable,
                 "args": [str(self.stub), str(self.journal), mode, tag, *extra],
                 "startupTimeoutSeconds": 3}
        entry.update(fields)
        return entry

    def save(self, **entries):
        self.entries = entries
        Path(config.CONFIG_PATH).write_text(json.dumps({"mcpServers": entries}), encoding="utf-8")

    # -- requests ----------------------------------------------------------

    def ask(self, cmd, server=None, **more):
        request = {"cmd": cmd}
        if server is not None:
            request["server"] = server
        request.update(more)
        return self.server.handle_request(request)

    def good(self, cmd, server=None, **more):
        reply = self.ask(cmd, server, **more)
        self.assertEqual(reply.get("ok"), True, reply)
        return reply["result"]

    def bad(self, cmd, server=None, **more):
        reply = self.ask(cmd, server, **more)
        self.assertEqual(reply.get("ok"), False, reply)
        return reply["code"], reply["error"]

    def use(self, server, tool="echo", **arguments):
        return self.good("call", server, tool=tool, args=arguments)["result"]

    # -- what the children saw ----------------------------------------------

    def events(self, event=None, tag=None):
        return read_journal(self.journal, event, tag)

    def starts(self, tag=None):
        return self.events("start", tag)

    def received(self, tag=None, pid=None):
        return [row["msg"] for row in self.events("got", tag) if pid is None or row["pid"] == pid]

    def records(self):
        """Collect log records made from now on as (level name, text)."""
        kept = []

        class Keep(logging.Handler):
            def emit(self, record):
                text = record.getMessage()
                if record.exc_info:
                    text += "\n" + logging.Formatter().formatException(record.exc_info)
                kept.append((record.levelname, text))

        handler = Keep(level=logging.DEBUG)
        root = logging.getLogger()
        before = root.level
        root.addHandler(handler)
        root.setLevel(logging.INFO)

        def undo():
            root.removeHandler(handler)
            root.setLevel(before)

        self.addCleanup(undo)
        return kept


class ModuleTests(Bench):
    def test_N1_importing_the_module_does_nothing_observable(self):
        probe = (
            "import json, logging, sys, threading\n"
            "sys.path.insert(0, %r)\n"
            "import daemon\n"
            "print(json.dumps([threading.active_count(), len(logging.getLogger().handlers)]))\n"
        ) % str(PACKAGE)
        empty = self.root / "empty"
        empty.mkdir()
        done = subprocess.run([sys.executable, "-c", probe], cwd=empty, capture_output=True,
                              text=True, timeout=30, env=clean_environment())
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertEqual(json.loads(done.stdout), [1, 0])
        self.assertEqual(done.stderr, "")
        self.assertEqual(list(empty.iterdir()), [])

    def test_G1_a_process_without_logging_set_up_is_left_that_way(self):
        self.save(one=self.child())
        probe = (
            "import json, logging, sys\n"
            "sys.path.insert(0, %r)\n"
            "import daemon\n"
            "from utils import config, deps\n"
            "config.CONFIG_DIR, config.CONFIG_PATH, deps.LOG_PATH = %r, %r, %r\n"
            "server = daemon.DaemonServer(%r)\n"
            "reply = server.handle_request({'cmd': 'call', 'server': 'one', 'tool': 'echo'})\n"
            "server.pool.shutdown()\n"
            "print(json.dumps([reply['ok'], len(logging.getLogger().handlers)]))\n"
        ) % (str(PACKAGE), config.CONFIG_DIR, config.CONFIG_PATH, deps.LOG_PATH,
             str(self.root / "p3"))
        done = subprocess.run([sys.executable, "-c", probe], capture_output=True, text=True,
                              timeout=30, env=clean_environment())
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertEqual(json.loads(done.stdout), [True, 0])
        self.assertEqual(done.stderr, "")

    def test_N2_constants_have_their_documented_values(self):
        self.assertEqual(daemon.TTL_SECONDS, 600)
        self.assertEqual(daemon.WATCHDOG_INTERVAL, 30)
        self.assertEqual(daemon.DAEMON_EXIT_GRACE, 60)
        self.assertEqual(daemon.RPC_TIMEOUT, 300.0)
        self.assertEqual(daemon.CONN_TIMEOUT, 310.0)

    def test_N2_the_size_limits_fit_the_guest(self):
        self.assertEqual(daemon.MAX_REQUEST_BYTES, 4 * 1024 * 1024)
        self.assertEqual(daemon.MAX_LINE_BYTES, 16 * 1024 * 1024)  # a screenshot result fits

    def test_N3_a_new_daemon_object_is_inert(self):
        threads = threading.active_count()
        handlers = list(logging.getLogger().handlers)
        fresh = daemon.DaemonServer(str(self.root / "p2"))
        self.assertIsNone(fresh._empty_since)
        self.assertEqual(fresh.pool.alive_servers(), [])
        self.assertEqual(threading.active_count(), threads)
        self.assertEqual(logging.getLogger().handlers, handlers)
        self.assertFalse((self.root / "p2").exists())
        self.assertFalse((self.root / "i2").exists())
        self.assertFalse((self.root / "port").exists())

    def test_N4_children_are_started_through_the_modules_subprocess_name(self):
        self.save(one=self.child())
        made = []
        real = subprocess.Popen

        def start(*args, **kwargs):
            process = real(*args, **kwargs)
            made.append(process)
            return process

        with mock.patch.object(daemon.subprocess, "Popen", side_effect=start):
            pid = self.use("one")["pid"]
        self.assertEqual([process.pid for process in made], [pid])

    def test_N5_the_store_is_reached_through_the_config_module(self):
        self.save()
        entry = self.child()
        with mock.patch.object(config, "get_servers", side_effect=lambda: {"ghost": entry}), \
                mock.patch.object(config, "get_server",
                                  side_effect=lambda name: entry if name == "ghost" else None):
            rows = self.good("list")["servers"]
            self.assertEqual([row["name"] for row in rows], ["ghost"])
            self.assertEqual(self.use("ghost", word="hi")["content"], {"word": "hi"})

    def test_N6_handle_request_answers_every_object_with_a_dict(self):
        self.save(one=self.child())
        for request in ({}, {"cmd": None}, {"cmd": 7, "server": 7}, {"cmd": "tools", "server": ["x"]},
                        {"cmd": "call", "server": {"a": 1}}, {"cmd": "call"}, {"cmd": "ping", "server": None},
                        {"cmd": "list", "all": "yes", "extra": [1, 2]}):
            reply = self.server.handle_request(request)
            self.assertIsInstance(reply, dict, request)
            self.assertIn(reply.get("ok"), (True, False), request)


class ListTests(Bench):
    def test_O1_list_gives_one_row_per_enabled_entry_in_store_order(self):
        self.save(zeta=self.child(), alpha={"url": "http://127.0.0.1:9/a"},
                  off={"url": "http://127.0.0.1:9/b", "enabled": False},
                  mid=self.child(enabled=True))
        result = self.good("list")
        self.assertEqual([row["name"] for row in result["servers"]], ["zeta", "alpha", "mid"])
        self.assertEqual(result["count"], 3)
        self.assertEqual(set(result), {"servers", "count"})
        for row in result["servers"]:
            self.assertEqual(set(row), {"name", "enabled", "transport", "target", "note", "alive"})

    def test_O2_list_all_includes_disabled_entries(self):
        self.save(on={"url": "http://127.0.0.1:9/a"}, off={"url": "http://127.0.0.1:9/b", "enabled": False})
        for flag in (True, 1, "yes"):
            result = self.good("list", all=flag)
            self.assertEqual([row["name"] for row in result["servers"]], ["on", "off"], flag)
            self.assertEqual(result["count"], 2)
        for flag in (False, 0, "", None):
            self.assertEqual([row["name"] for row in self.good("list", all=flag)["servers"]], ["on"], flag)

    def test_O3_list_passes_the_stored_enabled_value_through(self):
        self.save(plain={"url": "u"}, yes={"url": "u", "enabled": "yes"}, one={"url": "u", "enabled": 1},
                  zero={"url": "u", "enabled": 0}, null={"url": "u", "enabled": None})
        shown = {row["name"]: row["enabled"] for row in self.good("list")["servers"]}
        self.assertEqual(shown, {"plain": True, "yes": "yes", "one": 1})
        everything = {row["name"]: row["enabled"] for row in self.good("list", all=True)["servers"]}
        self.assertEqual(everything, {"plain": True, "yes": "yes", "one": 1, "zero": 0, "null": None})

    def test_O4_list_names_transport_and_target(self):
        self.save(web={"url": "https://example.test/mcp"},
                  prog={"command": "npx", "args": ["-y", "thing"]},
                  both={"url": "https://example.test/x", "command": "npx"},
                  blank_url={"url": "", "command": "uvx"},
                  neither={"note": "nothing to run"})
        rows = {row["name"]: (row["transport"], row["target"]) for row in self.good("list")["servers"]}
        self.assertEqual(rows, {
            "web": ("http", "https://example.test/mcp"),
            "prog": ("stdio", "npx"),
            "both": ("stdio", "npx"),
            "blank_url": ("stdio", "uvx"),
            "neither": ("unknown", None),
        })

    def test_O5_list_note_is_the_stored_note_or_null(self):
        self.save(noted={"url": "u", "note": "for the calendar"}, bare={"url": "u"})
        notes = {row["name"]: row["note"] for row in self.good("list")["servers"]}
        self.assertEqual(notes, {"noted": "for the calendar", "bare": None})

    def test_O6_list_alive_tells_whether_a_connection_is_held(self):
        web = Web(self)
        self.save(one=self.child(), page={"url": web.url()}, idle=self.child(tag="idle"))

        def alive():
            return {row["name"]: row["alive"] for row in self.good("list", all=True)["servers"]}

        self.assertEqual(alive(), {"one": False, "page": False, "idle": False})
        self.use("one")
        self.use("page")
        self.assertEqual(alive(), {"one": True, "page": True, "idle": False})
        self.save(one=self.child(enabled=False), page={"url": web.url()}, idle=self.child(tag="idle"))
        self.bad("call", "one", tool="echo")
        self.assertEqual(alive(), {"one": False, "page": True, "idle": False})

    def test_O6_list_does_not_look_whether_a_child_still_runs(self):
        self.save(one=self.child())
        pid = self.use("one", "exit-after") and self.starts()[0]["pid"]
        self.assertTrue(ended(pid))
        self.assertEqual(self.good("list")["servers"][0]["alive"], True)

    def test_O7_list_starts_no_server(self):
        web = Web(self)
        self.save(one=self.child(), page={"url": web.url()})
        with mock.patch.object(daemon.subprocess, "Popen") as start, \
                mock.patch.object(daemon.deps, "ensure_command") as helper:
            self.good("list", all=True)
        start.assert_not_called()
        helper.assert_not_called()
        self.assertEqual(web.seen, [])
        self.assertEqual(self.starts(), [])

    def test_O8_list_reads_the_store_each_time_and_survives_a_missing_or_damaged_one(self):
        os.unlink(config.CONFIG_PATH) if os.path.exists(config.CONFIG_PATH) else None
        self.assertEqual(self.good("list"), {"servers": [], "count": 0})
        Path(config.CONFIG_PATH).write_text("{ this is not json", encoding="utf-8")
        self.assertEqual(self.good("list"), {"servers": [], "count": 0})
        self.assertEqual(Path(config.CONFIG_PATH).read_text(encoding="utf-8"), "{ this is not json")
        self.save(first={"url": "u"})
        self.assertEqual(self.good("list")["count"], 1)
        self.save(first={"url": "u"}, second={"url": "u"})
        self.assertEqual(self.good("list")["count"], 2)

    def test_O9_an_entry_that_is_not_an_object_gets_a_row_of_its_own(self):
        self.save(fine={"url": "u"}, broken="just text", number=5, row=[1], nothing=None,
                  off={"url": "v", "enabled": False})
        bad = {"enabled": False, "transport": "invalid", "target": None, "note": None, "alive": False}
        for flag, names in ((False, ["fine", "broken", "number", "row", "nothing"]),
                            (True, ["fine", "broken", "number", "row", "nothing", "off"])):
            reply = self.good("list", all=flag)
            self.assertEqual([row["name"] for row in reply["servers"]], names)
            self.assertEqual(reply["count"], len(names))
            for row in reply["servers"][1:5]:
                self.assertEqual(dict(row, name=None), dict(bad, name=None), row)

    def test_O10_tools_reports_server_tools_and_count(self):
        self.save(one=self.child())
        self.assertEqual(self.good("tools", "one"),
                         {"server": "one", "tools": [{"name": "echo"}], "count": 1})

    def test_O11_tools_asks_the_server_every_time(self):
        self.save(one=self.child("list-grows"))
        first = self.good("tools", "one")
        second = self.good("tools", "one")
        self.assertEqual([first["count"], second["count"]], [1, 2])
        self.assertEqual(second["tools"], [{"name": "t1"}, {"name": "t2"}])
        self.assertEqual(len(self.starts()), 1)
        self.assertEqual([m["method"] for m in self.received()].count("tools/list"), 2)

    def test_O12_tools_refresh_replaces_the_connection_first(self):
        web = Web(self)
        self.save(one=self.child("list-grows"), page={"url": web.url()})
        self.good("tools", "one")
        old = self.starts()[0]["pid"]
        for flag in (True, 1):
            self.assertEqual(self.good("tools", "one", refresh=flag)["count"], 1)
        pids = [row["pid"] for row in self.starts()]
        self.assertEqual(len(set(pids)), 3)
        self.assertTrue(gone(old))
        self.assertEqual(self.good("tools", "one", refresh=False)["count"], 2)
        self.assertEqual(len(self.starts()), 3)
        self.good("tools", "page")
        self.good("tools", "page", refresh=True)
        self.assertEqual(web.methods().count("initialize"), 2)
        self.assertEqual(self.bad("tools", "nobody", refresh=True)[0], "NOT_FOUND")

    def test_O13_call_wraps_the_servers_result(self):
        self.save(one=self.child())
        result = self.good("call", "one", tool="echo", args={"n": 1, "deep": {"list": [1, "two", None]}})
        self.assertEqual(set(result), {"server", "tool", "result"})
        self.assertEqual((result["server"], result["tool"]), ("one", "echo"))
        self.assertEqual(result["result"]["content"], {"n": 1, "deep": {"list": [1, "two", None]}})

    def test_O14_call_sends_an_empty_object_for_missing_arguments(self):
        self.save(one=self.child())
        self.good("call", "one", tool="echo")
        self.good("call", "one", tool="echo", args=None)
        self.good("call", "one", tool="echo", args=[])
        result = self.good("call", "one")
        self.assertEqual(result["tool"], "")
        calls = [m["params"] for m in self.received() if m.get("method") == "tools/call"]
        self.assertEqual(calls, [{"name": "echo", "arguments": {}}] * 3 + [{"name": "", "arguments": {}}])

    def test_O15_call_passes_any_result_through(self):
        self.save(one=self.child())
        self.assertIsNone(self.good("call", "one", tool="no-result")["result"])
        refused = self.good("call", "one", tool="is-error")["result"]
        self.assertEqual(refused, {"isError": True, "content": [{"type": "text", "text": "no"}]})

    def test_O16_ping_on_a_child_is_a_protocol_ping(self):
        self.save(one=self.child(), old=self.child("ping-unknown", tag="old"))
        self.assertEqual(self.good("ping", "old")["ok"], True)
        result = self.good("ping", "one")
        self.assertEqual(set(result), {"server", "ok", "elapsed_ms"})
        self.assertEqual((result["server"], result["ok"]), ("one", True))
        self.assertIs(type(result["elapsed_ms"]), int)
        self.assertGreaterEqual(result["elapsed_ms"], 0)
        self.assertEqual([m["method"] for m in self.received("one")],
                         ["initialize", "notifications/initialized", "ping"])
        self.assertNotIn("params", self.received("one")[-1])

    def test_O16_a_server_that_ignores_ping_is_asked_for_its_tools(self):
        self.save(quiet=self.child("ping-silent", tag="quiet"))
        with mock.patch.object(daemon, "_PING_TIMEOUT", 0.5):
            self.assertEqual(self.good("ping", "quiet")["ok"], True)
        self.assertEqual(len(self.starts("quiet")), 1)
        self.assertEqual([m["method"] for m in self.received("quiet")][-2:], ["ping", "tools/list"])

    def test_O17_ping_over_http_is_a_new_handshake(self):
        web = Web(self)
        self.save(page={"url": web.url()})
        self.use("page")
        before = len(web.seen)
        self.assertEqual(self.good("ping", "page")["ok"], True)
        self.assertEqual(web.methods()[before:], ["initialize", "notifications/initialized"])

    def test_O18_shutdown_is_acknowledged(self):
        self.assertEqual(self.ask("shutdown"), {"ok": True, "result": {"shutdown": True}})

    def test_O19_unknown_cmd_is_refused(self):
        self.assertEqual(self.ask("restart", "one"),
                         {"ok": False, "error": "unknown cmd: restart", "code": "PARSE_ERROR", "server": "one"})
        self.assertEqual(self.server.handle_request({}),
                         {"ok": False, "error": "unknown cmd: ", "code": "PARSE_ERROR", "server": ""})
        self.assertEqual(self.ask("LIST")["error"], "unknown cmd: LIST")
        self.assertEqual(self.ask("info", "one")["code"], "PARSE_ERROR")
        self.assertEqual(self.ask("refresh", "one")["code"], "PARSE_ERROR")

    def test_O20_errors_echo_the_requests_server_member(self):
        self.save()
        self.assertEqual(self.ask("tools", "nobody")["server"], "nobody")
        self.assertEqual(self.ask("tools")["server"], "")
        self.assertEqual(self.ask("tools")["error"], "server '' not found")


class PoolTests(Bench):
    def test_P1_one_child_serves_many_requests(self):
        self.save(one=self.child())
        pids = {self.use("one")["pid"] for _ in range(3)}
        self.good("tools", "one")
        self.good("ping", "one")
        self.assertEqual(len(pids), 1)
        self.assertEqual(len(self.starts()), 1)
        self.assertEqual([m["method"] for m in self.received()].count("initialize"), 1)

    def test_P2_removed_entry_is_refused_and_its_child_stopped(self):
        self.save(one=self.child())
        pid = self.use("one")["pid"]
        self.save()
        for cmd in ("call", "tools", "ping"):
            self.assertEqual(self.bad(cmd, "one"), ("NOT_FOUND", "server 'one' not found"))
        self.assertTrue(gone(pid))
        self.assertEqual(self.server.pool.alive_servers(), [])
        self.assertEqual(len(self.starts()), 1)

    def test_P3_disabled_entry_is_refused_and_its_child_stopped(self):
        self.save(one=self.child())
        pid = self.use("one")["pid"]
        for value in (False, 0, None, ""):
            self.save(one=self.child(enabled=value))
            self.assertEqual(self.bad("call", "one", tool="echo"),
                             ("DISABLED", "server 'one' is disabled"), value)
        self.assertTrue(gone(pid))
        self.assertEqual(self.server.pool.alive_servers(), [])
        self.assertEqual(len(self.starts()), 1)
        self.save(one=self.child(enabled="yes"))
        self.assertNotEqual(self.use("one")["pid"], pid)

    def test_P4_any_changed_field_rebuilds_the_connection(self):
        self.save(one=self.child())
        first = self.use("one")["pid"]
        self.save(one=self.child(note="only the note is new"))
        second = self.use("one")["pid"]
        self.assertNotEqual(first, second)
        self.assertTrue(gone(first))
        order = [(row["event"], row["pid"]) for row in self.events() if row["event"] in ("start", "eof")]
        self.assertEqual(order, [("start", first), ("eof", first), ("start", second)])
        self.save(one=self.child(note="only the note is new", somethingUnknown={"x": [1]}))
        self.assertNotIn(self.use("one")["pid"], (first, second))

    def test_P5_an_entry_written_again_unchanged_keeps_the_connection(self):
        self.save(one=self.child(), other={"url": "u"})
        first = self.use("one")["pid"]
        self.save(one=self.child(), other={"url": "changed"}, added={"url": "u"})
        self.assertEqual(self.use("one")["pid"], first)

    def test_P6_a_child_that_ended_is_replaced_at_the_next_use(self):
        self.save(one=self.child())
        self.assertEqual(self.use("one", "exit-after"), {"bye": True})
        first = self.starts()[0]["pid"]
        self.assertTrue(ended(first))
        second = self.use("one")["pid"]
        self.assertNotEqual(first, second)
        self.assertEqual(len(self.starts()), 2)

    def test_P7_a_crash_during_call_drops_the_connection_and_is_not_repeated(self):
        self.save(one=self.child())
        pid = self.use("one")["pid"]
        code, _text = self.bad("call", "one", tool="die")
        self.assertEqual(code, "STDIO_CRASH")
        calls = [m for m in self.received() if m.get("method") == "tools/call"]
        self.assertEqual([m["params"]["name"] for m in calls], ["echo", "die"])
        self.assertEqual(len(self.starts()), 1)
        self.assertTrue(gone(pid))
        self.assertEqual(self.server.pool.alive_servers(), [])

    def test_P8_a_crash_during_tools_is_repeated_once_then_reported(self):
        self.save(one=self.child("list-dies"))
        code, text = self.bad("tools", "one")
        self.assertEqual((code, text), ("STDIO_CRASH", "[one] process exited before replying"))
        self.assertEqual(len(self.starts()), 2)
        self.assertEqual([m["method"] for m in self.received()].count("tools/list"), 2)
        for row in self.starts():
            self.assertTrue(gone(row["pid"]))

    def test_P9_tools_succeeds_when_the_repeat_works(self):
        self.save(one=self.child("list-dies-once"))
        self.assertEqual(self.good("tools", "one")["tools"], [{"name": "echo"}])
        self.assertEqual(len(self.starts()), 2)

    def test_P10_ping_is_repeated_once_too(self):
        self.save(one=self.child("ping-dies-once"))
        self.assertEqual(self.good("ping", "one")["ok"], True)
        self.assertEqual(len(self.starts()), 2)
        self.save(one=self.child("ping-dies", tag="two"))
        self.assertEqual(self.bad("ping", "one")[0], "STDIO_CRASH")
        self.assertEqual(len(self.starts("two")), 2)

    def test_P11_error_answers_keep_the_connection(self):
        self.save(one=self.child())
        pid = self.use("one")["pid"]
        self.assertEqual(self.bad("call", "one", tool="fail", args={"message": "no such row"}),
                         ("MCP_ERROR", "no such row"))
        self.assertEqual(self.use("one")["pid"], pid)
        self.assertEqual(len(self.starts()), 1)

    def test_P12_unexpected_exceptions_keep_the_connection(self):
        self.save(one=self.child())
        pid = self.use("one")["pid"]
        with mock.patch.object(daemon._ChildConnection, "call_tool",
                               side_effect=RuntimeError("went wrong")), \
                open(os.devnull, "w") as nowhere, mock.patch.object(sys, "stderr", nowhere):
            self.assertEqual(self.bad("call", "one", tool="echo"), ("MCP_ERROR", "went wrong"))
        self.assertEqual(self.use("one")["pid"], pid)

    def _together(self, *requests):
        replies = [None] * len(requests)

        def run(index, request):
            replies[index] = self.server.handle_request(request)

        workers = [threading.Thread(target=run, args=(i, r)) for i, r in enumerate(requests)]
        began = time.monotonic()
        for worker in workers:
            worker.start()
        for worker in workers:
            worker.join(20)
        return replies, time.monotonic() - began

    def test_P13_requests_to_one_server_never_overlap(self):
        web = Web(self)
        self.save(page={"url": web.url()})
        slow = {"cmd": "call", "server": "page", "tool": "slow", "args": {"seconds": 0.3}}
        replies, took = self._together(slow, slow, slow)
        self.assertTrue(all(reply["ok"] for reply in replies), replies)
        self.assertEqual(web.peak["/mcp"], 1)
        self.assertGreaterEqual(took, 0.85)

    def test_P14_different_servers_work_at_the_same_time(self):
        web = Web(self)
        self.save(left={"url": web.url("/left")}, right={"url": web.url("/right")})
        self.use("left")
        self.use("right")
        replies, took = self._together(
            {"cmd": "call", "server": "left", "tool": "slow", "args": {"seconds": 0.6}},
            {"cmd": "call", "server": "right", "tool": "slow", "args": {"seconds": 0.6}})
        self.assertTrue(all(reply["ok"] for reply in replies), replies)
        self.assertEqual(web.peak_overall, 2)
        self.assertLess(took, 1.1)

    def test_P15_the_sweep_drops_connections_idle_for_longer_than_the_limit(self):
        web = Web(self)
        self.save(old=self.child(tag="old"), young=self.child(tag="young"), page={"url": web.url()})
        pool = self.server.pool
        old_pid = self.use("old")["pid"]
        young_pid = self.use("young")["pid"]
        self.use("page")
        self.assertEqual(pool.gc(), 3)
        now = time.time()
        pool.get("old").last_activity = now - daemon.TTL_SECONDS - 1
        pool.get("young").last_activity = now - daemon.TTL_SECONDS + 30
        pool.get("page").last_activity = now - daemon.TTL_SECONDS - 1
        self.assertEqual(pool.gc(), 1)
        self.assertEqual(pool.alive_servers(), ["young"])
        self.assertTrue(gone(old_pid))
        self.assertEqual(self.use("young")["pid"], young_pid)

    def test_N7_the_idle_limit_is_read_at_each_sweep(self):
        self.save(one=self.child())
        pid = self.use("one")["pid"]
        self.server.pool.get("one").last_activity = time.time() - 5
        self.assertEqual(self.server.pool.gc(), 1)
        with mock.patch.object(daemon, "TTL_SECONDS", 2):
            self.assertEqual(self.server.pool.gc(), 0)
        self.assertTrue(gone(pid))

    def test_P16_the_sweep_drops_children_that_ended(self):
        self.save(one=self.child(), two=self.child(tag="two"))
        self.use("two")
        self.use("one", "exit-after")
        self.assertTrue(ended(self.starts("one")[0]["pid"]))
        self.assertEqual(self.server.pool.gc(), 1)
        self.assertEqual(self.server.pool.alive_servers(), ["two"])

    def test_P17_activity_is_stamped_at_each_request(self):
        self.save(one=self.child())
        self.use("one")
        held = self.server.pool.get("one")
        for request in (("call", {"tool": "echo"}), ("tools", {}), ("ping", {})):
            held.last_activity = 12.0
            before = time.time()
            self.good(request[0], "one", **request[1])
            self.assertGreaterEqual(held.last_activity, before - 0.001, request)
            self.assertLessEqual(held.last_activity, time.time() + 0.001, request)
        self.assertIs(self.server.pool.get("one"), held)
        self.assertTrue(held.is_alive())

    def test_P18_the_exit_clock_starts_whenever_a_sweep_finds_the_pool_empty(self):
        self.save(one=self.child())
        pool = self.server.pool
        self.assertIsNone(self.server._empty_since)
        self.assertEqual(pool.gc(), 0)
        self.assertIsNotNone(self.server._empty_since)
        self.good("list")
        self.assertIsNone(self.server._empty_since)
        self.assertEqual(pool.gc(), 0)
        self.assertIsNotNone(self.server._empty_since)
        self.use("one")
        self.assertEqual(pool.gc(), 1)
        self.assertIsNone(self.server._empty_since)
        pool.get("one").last_activity = time.time() - daemon.TTL_SECONDS - 1
        self.assertEqual(pool.gc(), 0)
        self.assertIsNotNone(self.server._empty_since)
        self.assertEqual(pool.gc(), 0)
        self.assertIsNotNone(self.server._empty_since)

    def test_P19_use_stops_the_exit_clock_at_once(self):
        self.save(one=self.child())
        pool = self.server.pool
        self.use("one")
        pool.get("one").last_activity = time.time() - daemon.TTL_SECONDS - 1
        pool.gc()
        self.assertIsNotNone(self.server._empty_since)
        self.use("one")
        self.assertIsNone(self.server._empty_since)

    def test_P20_a_failed_start_counts_as_use(self):
        self.save(one=self.child("hello-error"))
        self.assertEqual(self.bad("call", "one", tool="echo")[0], "MCP_ERROR")
        self.assertIsNone(self.server._empty_since)
        self.assertEqual(self.server.pool.gc(), 0)
        self.assertIsNotNone(self.server._empty_since)

    def test_P21_a_closed_pool_refuses_work(self):
        self.save(one=self.child(), two=self.child(tag="two"))
        pid = self.use("one")["pid"]
        self.server.pool.shutdown()
        self.assertTrue(gone(pid))
        self.assertEqual(self.server.pool.alive_servers(), [])
        for name in ("one", "two"):
            self.assertEqual(self.bad("call", name, tool="echo"), ("SHUTDOWN", "MCP daemon is stopping"))
        self.assertEqual(self.bad("tools", "one")[0], "SHUTDOWN")
        self.assertEqual(len(self.starts()), 1)
        self.assertEqual(self.good("list")["count"], 2)
        self.server.pool.shutdown()

    def test_P21_a_closed_pool_still_names_missing_and_disabled_servers(self):
        self.save(one=self.child(), off=self.child(tag="off", enabled=False))
        self.use("one")
        self.server.pool.shutdown()
        self.assertEqual(self.bad("call", "nobody", tool="echo"), ("NOT_FOUND", "server 'nobody' not found"))
        self.assertEqual(self.bad("tools", "off"), ("DISABLED", "server 'off' is disabled"))
        self.assertEqual(self.bad("ping", "one"), ("SHUTDOWN", "MCP daemon is stopping"))

    def test_P22_a_start_that_ends_after_closing_is_undone(self):
        self.save(one=self.child())
        pool = self.server.pool
        made, entered, release, caught = [], threading.Event(), threading.Event(), []
        build = pool._make_session

        def held_back(name, entry):
            made.append(build(name, entry))
            entered.set()
            release.wait(5)
            return made[0]

        def work():
            try:
                pool.get("one")
            except MCPError as error:
                caught.append((error.code, error.message))

        with mock.patch.object(pool, "_make_session", side_effect=held_back):
            worker = threading.Thread(target=work)
            worker.start()
            try:
                self.assertTrue(entered.wait(5))
                pool.shutdown()
            finally:
                release.set()
                worker.join(5)
        self.assertEqual(caught, [("SHUTDOWN", "MCP daemon stopped during server startup")])
        self.assertFalse(made[0].is_alive())
        self.assertTrue(gone(self.starts()[0]["pid"]))

    def test_P23_an_entry_with_url_and_command_runs_as_a_child(self):
        web = Web(self)
        self.save(one=self.child(url=web.url()))
        self.assertIn("pid", self.use("one"))
        self.assertEqual(web.seen, [])
        self.assertEqual(self.good("list")["servers"][0]["transport"], "stdio")

    def test_P24_an_entry_with_neither_is_refused(self):
        self.save(one={"note": "empty"}, two={"url": "", "command": ""})
        with mock.patch.object(daemon.subprocess, "Popen") as start:
            for name in ("one", "two"):
                self.assertEqual(self.bad("call", name, tool="echo"),
                                 ("PARSE_ERROR", "server '%s' has neither a url nor a command" % name))
        start.assert_not_called()

    def test_P25_an_entry_that_is_not_an_object_cannot_be_used(self):
        self.save(text="just text", number=5, array=[1], nothing=None)
        for name in ("text", "number", "array"):
            for cmd in ("call", "tools", "ping"):
                self.assertEqual(self.bad(cmd, name, tool="echo"),
                                 ("PARSE_ERROR", "server '%s' is not a JSON object" % name))
        self.assertEqual(self.bad("call", "nothing", tool="echo"), ("NOT_FOUND", "server 'nothing' not found"))

    def test_P25_fields_of_the_wrong_type_are_named(self):
        cases = {
            "cmd_number": ({"command": 5}, "command"),
            "args_text": ({"command": "c", "args": "-y x"}, "args"),
            "args_numbers": ({"command": "c", "args": ["a", 1]}, "args"),
            "env_list": ({"command": "c", "env": ["A=1"]}, "env"),
            "env_number": ({"command": "c", "env": {"A": 1}}, "env"),
            "url_number": ({"url": 5}, "url"),
            "headers_list": ({"url": "http://127.0.0.1:9/", "headers": ["A: b"]}, "headers"),
            "header_number": ({"url": "http://127.0.0.1:9/", "headers": {"A": 1}}, "headers"),
        }
        self.save(**{name: entry for name, (entry, _field) in cases.items()})
        with mock.patch.object(daemon.subprocess, "Popen") as start:
            for name, (_entry, field) in cases.items():
                self.assertEqual(self.bad("call", name, tool="echo"),
                                 ("PARSE_ERROR", "server '%s': %s has the wrong type" % (name, field)))
        start.assert_not_called()

    def test_P26_an_http_connection_is_kept_between_requests(self):
        web = Web(self)
        self.save(page={"url": web.url()})
        self.assertEqual(self.good("tools", "page")["tools"], [{"name": "web-echo"}])
        self.assertEqual(self.use("page", word="hi"), {"content": {"word": "hi"}})
        self.use("page")
        self.assertEqual(web.methods(), ["initialize", "notifications/initialized", "tools/list",
                                         "tools/call", "tools/call"])

    def test_P27_an_http_time_out_drops_the_connection(self):
        web = Web(self)
        self.save(page={"url": web.url()})
        self.use("page")
        with mock.patch.object(http, "TIMEOUT_SECONDS", 0.3):
            code, _text = self.bad("call", "page", tool="stall", args={"seconds": 0.9})
        self.assertEqual(code, "TIMEOUT")
        self.assertEqual(self.server.pool.alive_servers(), [])
        self.assertEqual(web.methods().count("tools/call"), 2)
        self.use("page")
        self.assertEqual(web.methods().count("initialize"), 2)

    def test_P28_other_http_errors_pass_through_and_keep_the_connection(self):
        web = Web(self)
        self.save(page={"url": web.url()})
        self.use("page")
        self.assertEqual(self.bad("call", "page", tool="boom"), ("CONNECTION_ERROR", "HTTP 500: kaput"))
        self.assertEqual(self.bad("call", "page", tool="rpc-fail", args={"message": "bad input"}),
                         ("MCP_ERROR", "bad input"))
        self.use("page")
        self.assertEqual(web.methods().count("initialize"), 1)
        self.assertEqual(web.methods().count("tools/call"), 4)

    def test_P29_tools_over_http_repeats_once_after_a_time_out(self):
        web = Web(self)
        self.save(page={"url": web.url()})
        self.use("page")
        real = http.HTTPTransport.list_tools
        attempts = []

        def timing_out(transport):
            attempts.append(transport)
            if len(attempts) == 1:
                raise MCPError("TIMEOUT", "request timed out after 300s")
            return real(transport)

        with mock.patch.object(http.HTTPTransport, "list_tools", timing_out):
            self.assertEqual(self.good("tools", "page")["count"], 1)
        self.assertEqual(len(attempts), 2)
        self.assertIsNot(attempts[0], attempts[1])


class ChildTests(Bench):
    def test_C1_the_program_gets_command_and_args_without_a_shell(self):
        odd = ["two words", "$HOME", "; echo hi", "*", "${STUB_X}", ""]
        self.save(one=self.child("serve", *odd))
        with mock.patch.dict(os.environ, {"STUB_X": "expanded"}):
            self.use("one")
        self.assertEqual(self.starts()[0]["argv"], odd)

    def test_C1_missing_or_null_args_mean_the_program_alone(self):
        seen = self.root / "argv.json"
        program = self.root / "lonely"
        program.write_text("#!%s\nimport json, sys\njson.dump(sys.argv, open(%r, 'w'))\n"
                           % (sys.executable, str(seen)), encoding="utf-8")
        program.chmod(0o755)
        for index, entry in enumerate(({"command": str(program)}, {"command": str(program), "args": None})):
            self.save(one=dict(entry, startupTimeoutSeconds=3))
            self.assertEqual(self.bad("call", "one", tool="echo")[0], "STDIO_CRASH", index)
            self.assertEqual(json.loads(seen.read_text()), [str(program)])
            seen.unlink()

    def test_C2_the_environment_is_the_daemons_plus_expanded_entry_values(self):
        os.environ.update({"STUB_BASE": "from-daemon", "STUB_OVER": "daemon-value", "REF_VALUE": "wide"})
        os.environ.pop("NOT_SET_ANYWHERE_X", None)
        self.save(one=self.child(env={"STUB_OVER": "entry-value",
                                      "STUB_REF": "a-$REF_VALUE-${REF_VALUE}-$$REF_VALUE",
                                      "STUB_UNSET": "[$NOT_SET_ANYWHERE_X]",
                                      "STUB_PLAIN": "as written"}))
        self.use("one")
        self.assertEqual(self.starts()[0]["env"], {
            "STUB_BASE": "from-daemon", "STUB_OVER": "entry-value", "STUB_REF": "a-wide-wide-wide",
            "STUB_UNSET": "[]", "STUB_PLAIN": "as written"})
        self.assertEqual(os.environ["STUB_OVER"], "daemon-value")
        self.assertNotIn("STUB_PLAIN", os.environ)

    def test_C2_the_environment_is_read_at_each_start(self):
        self.save(one=self.child(env={"STUB_REF": "$REF_VALUE"}))
        os.environ["REF_VALUE"] = "first"
        self.use("one")
        os.environ["REF_VALUE"] = "second"
        os.environ["STUB_LATE"] = "added later"
        self.good("tools", "one", refresh=True)
        seen = [row["env"] for row in self.starts()]
        self.assertEqual(seen[0], {"STUB_REF": "first"})
        self.assertEqual(seen[1], {"STUB_REF": "second", "STUB_LATE": "added later"})

    def test_C2_missing_or_null_env_adds_nothing(self):
        os.environ["STUB_BASE"] = "kept"
        self.save(one=self.child(), two=self.child(tag="two", env=None), three=self.child(tag="three", env={}))
        for name in ("one", "two", "three"):
            self.use(name)
            self.assertEqual(self.starts(name)[0]["env"], {"STUB_BASE": "kept"})

    def test_C3_the_working_directory_is_the_daemons(self):
        self.save(one=self.child())
        self.use("one")
        self.assertEqual(os.path.realpath(self.starts()[0]["cwd"]), os.path.realpath(os.getcwd()))

    def test_C4_stdin_and_stdout_are_pipes_and_stderr_is_discarded(self):
        self.save(one=self.child())
        self.assertEqual(self.use("one", "stderr-flood"), {"flooded": True})
        start = self.starts()[0]
        self.assertEqual(start["piped"], [True, True])
        self.assertTrue(start["stderr_null"])

    def test_C5_the_child_leads_its_own_session(self):
        self.save(one=self.child())
        self.use("one")
        start = self.starts()[0]
        self.assertEqual((start["pgid"], start["sid"]), (start["pid"], start["pid"]))
        self.assertNotEqual(start["pgid"], os.getpgrp())

    def test_C6_the_dependency_helper_runs_once_per_start_before_the_program(self):
        self.save(one=self.child())
        calls = []

        def helper(*args, **kwargs):
            calls.append((args, kwargs, len(self.starts())))

        with mock.patch.object(daemon.deps, "ensure_command", side_effect=helper):
            self.use("one")
            self.use("one")
            self.good("tools", "one")
            self.assertEqual(calls, [((sys.executable,), {}, 0)])
            self.good("tools", "one", refresh=True)
        self.assertEqual(calls, [((sys.executable,), {}, 0), ((sys.executable,), {}, 1)])

    def test_C7_the_handshake_and_the_numbering_of_requests(self):
        self.save(one=self.child())
        self.good("tools", "one")
        self.use("one", word="x")
        self.good("ping", "one")
        first = self.starts()[0]["pid"]
        self.assertEqual(self.received(pid=first), [
            {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": HELLO},
            {"jsonrpc": "2.0", "method": "notifications/initialized"},
            {"jsonrpc": "2.0", "id": 2, "method": "tools/list"},
            {"jsonrpc": "2.0", "id": 3, "method": "tools/call",
             "params": {"name": "echo", "arguments": {"word": "x"}}},
            {"jsonrpc": "2.0", "id": 4, "method": "ping"},
        ])
        self.good("tools", "one", refresh=True)
        second = self.starts()[1]["pid"]
        self.assertEqual([m.get("id") for m in self.received(pid=second)], [1, None, 2])

    def test_C8_each_message_is_one_ascii_json_line(self):
        self.save(one=self.child())
        self.assertEqual(self.use("one", text="é ✓ \n second line")["content"],
                         {"text": "é ✓ \n second line"})
        for row in self.events("got"):
            line = row["line"]
            self.assertTrue(line.isascii(), line)
            self.assertTrue(line.endswith("\n"))
            self.assertEqual(line.count("\n"), 1)
            self.assertEqual(json.loads(line), row["msg"])

    def test_C9_tools_takes_the_tools_member_and_reads_a_missing_one_as_empty(self):
        self.save(null=self.child("list-null", tag="null"), empty=self.child("list-empty", tag="empty"),
                  grows=self.child("list-grows", tag="grows"))
        self.assertEqual(self.good("tools", "null"), {"server": "null", "tools": [], "count": 0})
        self.assertEqual(self.good("tools", "empty"), {"server": "empty", "tools": [], "count": 0})
        self.assertEqual(self.good("tools", "grows")["tools"], [{"name": "t1"}])
        self.assertEqual([m["method"] for m in self.received("grows")].count("tools/list"), 1)

    def test_C10_a_null_tools_member_is_an_empty_list(self):
        self.save(one=self.child("list-none"))
        self.assertEqual(self.good("tools", "one"), {"server": "one", "tools": [], "count": 0})
        self.assertEqual(len(self.starts()), 1)

    def test_C10_a_tools_member_that_is_not_a_list_is_a_parse_error(self):
        self.save(text=self.child("list-text", tag="text"), array=self.child("list-array", tag="array"))
        for name in ("text", "array"):
            self.assertEqual(self.bad("tools", name), ("PARSE_ERROR", "the server's tool list is not a list"))
        self.assertEqual(len(self.starts()), 2)

    def test_C11_the_hello_result_is_ignored(self):
        self.save(one=self.child("hello-odd"))
        self.assertIn("pid", self.use("one"))

    def test_C12_an_error_answer_to_the_hello_fails_the_start(self):
        self.save(one=self.child("hello-error"))
        self.assertEqual(self.bad("tools", "one"), ("MCP_ERROR", "hello refused"))
        self.assertEqual(len(self.starts()), 1)
        self.assertTrue(gone(self.starts()[0]["pid"]))
        self.assertEqual(self.server.pool.alive_servers(), [])
        self.assertEqual([m["method"] for m in self.received()], ["initialize"])

    def test_C13_the_start_up_limit_is_the_entrys(self):
        self.save(quick=self.child("hello-late:1.6", tag="quick", startupTimeoutSeconds=1),
                  patient=self.child("hello-late:1.3", tag="patient", startup_timeout_sec="4"))
        code, text = self.bad("call", "quick", tool="echo")
        self.assertEqual(code, "TIMEOUT")
        self.assertIn("after 1s", text)
        self.assertIn("pid", self.use("patient"))

    def test_C14_the_limit_is_asked_of_the_config_module_at_each_start(self):
        self.save(one=self.child("mute"))
        asked = []

        def short(entry):
            asked.append(entry)
            return 0.3, None

        with mock.patch.object(config, "resolve_startup_timeout", side_effect=short):
            began = time.monotonic()
            code, text = self.bad("call", "one", tool="echo")
            took = time.monotonic() - began
        self.assertEqual(code, "TIMEOUT")
        self.assertIn("[one] initialization timed out after", text)
        self.assertLess(took, 2.5)
        self.assertEqual(asked, [self.entries["one"]])

    def test_C15_a_bad_limit_is_reported_in_the_log_with_the_server_name(self):
        self.save(one=self.child(startupTimeoutSeconds="soon"))
        kept = self.records()
        self.use("one")
        warnings = [text for level, text in kept if level == "WARNING"]
        self.assertEqual(len(warnings), 1, kept)
        self.assertIn("one", warnings[0])
        self.assertIn(config.resolve_startup_timeout({"startupTimeoutSeconds": "soon"})[1], warnings[0])

    def test_RF3_a_child_that_never_answers_the_hello(self):
        self.save(one=self.child("mute", startupTimeoutSeconds=1))
        began = time.monotonic()
        reply = self.ask("call", "one", tool="echo")
        took = time.monotonic() - began
        self.assertEqual(reply, {
            "ok": False, "code": "TIMEOUT", "server": "one",
            "error": "[one] initialization timed out after 1s. This server may still be starting. "
                     "Set mcpServers.one.startupTimeoutSeconds to e.g. 120 for slow-starting servers."})
        self.assertGreaterEqual(took, 0.95)
        self.assertLess(took, 3.0)
        self.assertEqual(len(self.starts()), 1)
        self.assertTrue(gone(self.starts()[0]["pid"], within=0.5))
        self.assertEqual(self.events("sigterm"), [])
        self.assertEqual(self.server.pool.alive_servers(), [])
        self.assertEqual([m["method"] for m in self.received()], ["initialize"])

    def test_RF3_a_child_that_exits_at_once(self):
        self.save(one=self.child("exit-at-once"))
        began = time.monotonic()
        code, text = self.bad("call", "one", tool="echo")
        self.assertLess(time.monotonic() - began, 2.5)
        self.assertEqual(code, "STDIO_CRASH")
        self.assertIn(text, ("[one] process exited before replying", "[one] child closed stdin"))
        self.assertEqual(len(self.starts()), 1)
        self.assertTrue(gone(self.starts()[0]["pid"], within=0.5))
        self.assertEqual(self.server.pool.alive_servers(), [])

    def test_C16_a_failed_start_is_never_repeated(self):
        self.save(mute=self.child("mute", tag="mute"), flop=self.child("exit-at-once", tag="flop"))
        with mock.patch.object(config, "resolve_startup_timeout", return_value=(0.3, None)):
            for count, cmd in enumerate(("tools", "ping", "call"), start=1):
                self.assertEqual(self.bad(cmd, "mute")[0], "TIMEOUT")
                self.assertEqual(len(self.starts("mute")), count)
                self.assertEqual(self.bad(cmd, "flop")[0], "STDIO_CRASH")
                self.assertEqual(len(self.starts("flop")), count)
        for row in self.starts():
            self.assertTrue(gone(row["pid"]))

    def test_C17_lines_that_are_not_the_answer_are_skipped(self):
        self.save(one=self.child())
        self.assertEqual(self.use("one", "noise"), {"after": "noise"})
        self.assertIn("pid", self.use("one"))
        self.assertEqual(len(self.starts()), 1)

    def test_C18_a_json_line_that_is_not_an_object_is_skipped(self):
        self.save(one=self.child())
        pid = self.use("one")["pid"]
        self.assertEqual(self.use("one", "array-line"), {"after": "values"})
        self.assertEqual(self.use("one")["pid"], pid)
        self.assertEqual(len(self.starts()), 1)

    def test_C17_requests_from_the_server_are_answered(self):
        self.save(one=self.child())
        self.assertEqual(self.use("one", "asks"), {"asked": True})
        self.assertIn("pid", self.use("one"))
        replies = [row["msg"] for row in self.events("got", "one") if "method" not in row["msg"]]
        self.assertEqual(replies, [
            {"jsonrpc": "2.0", "id": "p-1", "result": {}},
            {"jsonrpc": "2.0", "id": 77, "error": {"code": -32601, "message": "Method not found"}}])
        self.assertEqual(len(self.starts()), 1)

    def test_C19_a_child_that_exits_while_its_output_stays_open(self):
        self.save(one=self.child())
        pid = self.use("one")["pid"]
        began = time.monotonic()
        self.assertEqual(self.bad("call", "one", tool="exit-leaving-helper"),
                         ("STDIO_CRASH", "[one] process exited before replying"))
        self.assertLess(time.monotonic() - began, 5)
        self.assertTrue(gone(pid))

    def test_C20_a_child_that_stops_reading_cannot_hold_a_write_for_ever(self):
        self.save(one=self.child())
        self.assertEqual(self.use("one", "deaf"), {"deaf": True})
        began = time.monotonic()
        with mock.patch.object(daemon, "RPC_TIMEOUT", 1.0):
            reply = self.ask("call", "one", tool="echo", args={"blob": "x" * 2_000_000})
        self.assertEqual(reply.get("code"), "TIMEOUT")
        self.assertEqual(reply.get("error"), "[one] child stopped reading its input")
        self.assertLess(time.monotonic() - began, 8)
        self.assertEqual(self.server.pool.alive_servers(), [])

    def test_C27_a_line_longer_than_the_limit_ends_the_connection(self):
        self.save(one=self.child())
        pid = self.use("one")["pid"]
        with mock.patch.object(daemon, "MAX_LINE_BYTES", 1_000_000):
            began = time.monotonic()
            self.assertEqual(self.bad("call", "one", tool="endless"),
                             ("STDIO_CRASH", "[one] sent a line longer than 1000000 bytes"))
        self.assertLess(time.monotonic() - began, 10)
        self.assertTrue(gone(pid, within=8))
        self.assertEqual(self.server.pool.alive_servers(), [])

    def test_C20_a_write_refused_while_room_is_reported_does_not_spin(self):
        # The runtime refuses a small pipe write that does not fit whole, yet
        # reports room as soon as there is any: the writer must pause.
        self.save(one=self.child())
        held = self.server.pool.get("one")
        real_write = os.write
        refusals = [0]

        def stingy(descriptor, data):
            if refusals[0] < 40:
                refusals[0] += 1
                raise BlockingIOError(11, "Resource temporarily unavailable")
            return real_write(descriptor, data)

        with mock.patch.object(daemon.os, "write", side_effect=stingy), \
                mock.patch.object(daemon.time, "sleep", wraps=time.sleep) as pause:
            self.assertIn("pid", held.call_tool("echo", {}))
        self.assertEqual(refusals[0], 40)
        self.assertGreaterEqual(pause.call_count, 39)
        self.assertTrue(all(0 < call.args[0] <= 0.05 for call in pause.call_args_list))

    def test_C19_bytes_that_are_not_utf8_do_not_end_the_output(self):
        self.save(one=self.child())
        pid = self.use("one")["pid"]
        self.assertEqual(self.use("one", "bad-bytes"), {"text": "caf\ufffd"})
        self.assertEqual(self.use("one")["pid"], pid)
        self.assertEqual(len(self.starts()), 1)

    def test_C19_a_child_that_ends_before_answering(self):
        self.save(one=self.child())
        self.assertEqual(self.bad("call", "one", tool="die"),
                         ("STDIO_CRASH", "[one] process exited before replying"))

    def test_C20_a_child_that_no_longer_reads(self):
        self.save(one=self.child())
        self.assertEqual(self.use("one", "close-stdin"), {"closing": True})
        time.sleep(0.2)
        self.assertEqual(self.bad("call", "one", tool="echo"), ("STDIO_CRASH", "[one] child closed stdin"))
        self.assertEqual(self.server.pool.alive_servers(), [])
        self.assertTrue(gone(self.starts()[0]["pid"]))

    def test_C21_error_answers(self):
        self.save(one=self.child())
        self.assertEqual(self.bad("call", "one", tool="fail", args={"message": "quota used up"}),
                         ("MCP_ERROR", "quota used up"))
        self.assertEqual(self.bad("call", "one", tool="fail", args={"message": ""}), ("MCP_ERROR", ""))
        self.assertEqual(self.bad("call", "one", tool="fail-bare"), ("MCP_ERROR", '{"code": -32001}'))
        self.assertEqual(self.use("one", "falsy-error"), {"fine": 1})

    def test_C22_an_error_member_that_is_not_an_object(self):
        self.save(one=self.child())
        pid = self.use("one")["pid"]
        kept = self.records()
        self.assertEqual(self.bad("call", "one", tool="fail-text"),
                         ("PARSE_ERROR", "the server's answer has an error member that is not an object"))
        self.assertEqual([level for level, _text in kept if level == "ERROR"], [])
        self.assertEqual(self.use("one")["pid"], pid)

    def test_C23_stopping_closes_the_childs_input_and_sends_no_signal(self):
        self.save(one=self.child(), two=self.child(tag="two"))
        pids = [self.use("one")["pid"], self.use("two")["pid"]]
        self.server.pool.shutdown()
        for pid in pids:
            self.assertTrue(gone(pid, within=0.5))
        self.assertEqual(sorted(row["pid"] for row in self.events("eof")), sorted(pids))
        self.assertEqual(self.events("sigterm"), [])

    def test_C23_what_the_child_started_is_stopped_with_it(self):
        self.save(one=self.child())
        helper = self.use("one", "grandchild")["helper"]
        self.assertFalse(gone(helper, within=0.2))
        self.server.pool.shutdown()
        self.assertTrue(gone(helper, within=3.0))
        self.assertEqual(self.events("sigterm"), [])

    def test_C24_a_program_that_does_not_exist(self):
        missing = str(self.root / "no-such-program")
        self.save(one={"command": missing, "args": ["x"]})
        helper = mock.Mock(return_value=None)
        with mock.patch.object(daemon.deps, "ensure_command", helper):
            self.assertEqual(self.bad("tools", "one"),
                             ("CONNECTION_ERROR", "command not found: %s" % missing))
        self.assertEqual(helper.call_count, 1)
        self.assertEqual(self.server.pool.alive_servers(), [])

    def test_C25_a_program_that_cannot_be_run(self):
        plain = self.root / "not-a-program"
        plain.write_text("data\n", encoding="utf-8")
        plain.chmod(0o644)
        self.save(one={"command": str(plain)})
        code, text = self.bad("call", "one", tool="echo")
        self.assertEqual(code, "CONNECTION_ERROR")
        self.assertEqual(text, str(PermissionError(errno.EACCES, os.strerror(errno.EACCES), str(plain))))


class ErrorTests(Bench):
    def test_E1_an_error_text_with_not_found_becomes_TOOL_NOT_FOUND(self):
        web = Web(self)
        self.save(one=self.child(), page={"url": web.url()})
        for message in ("Tool not found: frobnicate", "RESOURCE NOT FOUND", "x Not Found y"):
            self.assertEqual(self.bad("call", "one", tool="fail", args={"message": message}),
                             ("TOOL_NOT_FOUND", message))
        self.assertEqual(self.bad("call", "page", tool="rpc-fail", args={"message": "method not found"}),
                         ("TOOL_NOT_FOUND", "method not found"))
        self.assertEqual(self.bad("call", "one", tool="fail", args={"message": "notfound"}),
                         ("MCP_ERROR", "notfound"))

    def test_E2_only_MCP_ERROR_is_renamed(self):
        self.save()
        self.assertEqual(self.bad("call", "nobody", tool="echo"), ("NOT_FOUND", "server 'nobody' not found"))
        missing = str(self.root / "not found here")
        self.save(one={"command": missing})
        self.assertEqual(self.bad("call", "one", tool="echo")[0], "CONNECTION_ERROR")

    def test_E3_an_unexpected_exception_becomes_an_MCP_ERROR_reply_and_an_error_record(self):
        self.save(one=self.child())
        kept = self.records()
        with mock.patch.object(config, "get_server", side_effect=RuntimeError("store exploded")):
            reply = self.ask("ping", "one")
        self.assertEqual(reply, {"ok": False, "error": "store exploded", "code": "MCP_ERROR", "server": "one"})
        errors = [text for level, text in kept if level == "ERROR"]
        self.assertEqual(len(errors), 1)
        self.assertIn("ping", errors[0])
        self.assertIn("RuntimeError", errors[0])

    def test_E4_expected_refusals_make_no_error_record(self):
        self.save(one=self.child(), off=self.child(enabled=False))
        kept = self.records()
        self.bad("call", "nobody", tool="echo")
        self.bad("call", "off", tool="echo")
        self.bad("call", "one", tool="fail")
        self.ask("explode")
        self.assertEqual([level for level, _text in kept if level == "ERROR"], [])


# --------------------------------------------------------------------------
# The daemon as a process of its own
# --------------------------------------------------------------------------

class Spawned:
    def __init__(self, case, entries, knobs=None, env=None, seed=None, chat=None):
        self.threads_fail_when = None
        self.case = case
        holder = tempfile.TemporaryDirectory()
        case.addCleanup(holder.cleanup)
        self.root = Path(holder.name).resolve()
        for folder in ("store", "work"):
            (self.root / folder).mkdir()
        self.stub = self.root / "stub.py"
        self.stub.write_text(STUB, encoding="utf-8")
        launcher = self.root / "launch.py"
        launcher.write_text(LAUNCHER, encoding="utf-8")
        self.journal = self.root / "journal.jsonl"
        self.state_file = self.root / "run" / "daemon.json"
        self.log = self.root / "daemon.log"
        self.cli_log = self.root / "cli.log"
        (self.root / "run").mkdir()
        for path, text in (seed or {}).items():
            (self.root / "run" / path).write_text(text, encoding="utf-8")
        self.write(entries(self) if callable(entries) else entries)
        plan = {"package": str(PACKAGE), "store_dir": str(self.root / "store"),
                "cli_log": str(self.cli_log), "oauth_dir": str(self.root / "oauth"),
                "knobs": knobs or {}, "log": str(self.log),
                "accept_breaks_when": str(self.root / "break-accept"),
                "state_file": str(self.state_file), "chat": chat,
                "threads_fail_when": str(self.root / "threads-fail")}
        self.chat = chat
        environment = clean_environment()
        environment.update(env or {})
        self.started = time.monotonic()
        self.proc = subprocess.Popen([sys.executable, str(launcher), json.dumps(plan)],
                                     stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                                     stderr=subprocess.PIPE, cwd=self.root / "work", env=environment)
        case.addCleanup(self.close)
        self.port, self.key = self._await_state(seed)

    def state(self):
        try:
            return json.loads(self.state_file.read_text(encoding="utf-8"))
        except (OSError, ValueError):
            return None

    def _await_state(self, seed):
        stale = (seed or {}).get("daemon.json")
        limit = time.monotonic() + 10
        while time.monotonic() < limit:
            try:
                text = self.state_file.read_text(encoding="utf-8")
            except OSError:
                text = None
            if text is not None and text != stale:
                state = json.loads(text)
                return state["port"], state["key"]
            if self.proc.poll() is not None:
                break
            time.sleep(0.01)
        self.case.fail("the daemon did not publish its port: %r" % (self.proc.stderr.read(),))

    def child(self, mode="serve", *extra, tag="one", **fields):
        entry = {"command": sys.executable,
                 "args": [str(self.stub), str(self.journal), mode, tag, *extra],
                 "startupTimeoutSeconds": 3}
        entry.update(fields)
        return entry

    def write(self, entries):
        (self.root / "store" / "servers.json").write_text(json.dumps({"mcpServers": entries}),
                                                         encoding="utf-8")

    def exchange(self, payload, half_close=False, timeout=15.0, pieces=1, go=True):
        """Send bytes, read until the daemon closes; give back what came.

        When a call's handed line comes, the go-ahead is sent (W20) unless
        `go` is false."""
        with socket.create_connection(("127.0.0.1", self.port), timeout=timeout) as link:
            step = max(1, len(payload) // pieces)
            for offset in range(0, len(payload), step):
                link.sendall(payload[offset:offset + step])
                if pieces > 1:
                    time.sleep(0.01)
            if half_close:
                link.shutdown(socket.SHUT_WR)
            received = b""
            while True:
                chunk = link.recv(65536)
                if not chunk:
                    return received
                if go and not received and chunk.startswith(HANDED):
                    link.sendall(GO)
                received += chunk

    def line(self, request, **dump):
        """One request line carrying the daemon's key."""
        return json.dumps(dict(request, key=self.key), **dump).encode() + b"\n"

    def ask(self, request, **options):
        """Send `request` with the daemon's key (unless it names one) and read the reply."""
        if "key" not in request:
            request = dict(request, key=self.key)
        if "chat" not in request and self.chat is not None:
            request = dict(request, chat=self.chat)
        raw = self.exchange(json.dumps(request).encode() + b"\n", **options)
        self.case.assertTrue(raw.endswith(b"\n"), raw)
        return json.loads(without_handed(raw))

    def events(self, event=None, tag=None):
        return read_journal(self.journal, event, tag)

    def wait_exit(self, within=6.0):
        try:
            return self.proc.wait(within)
        except subprocess.TimeoutExpired:
            return None

    def output(self):
        self.case.assertIsNotNone(self.proc.poll())
        return self.proc.stdout.read(), self.proc.stderr.read()

    def log_lines(self):
        return self.log.read_text(encoding="utf-8").splitlines() if self.log.exists() else []

    def close(self):
        if self.proc.poll() is None:
            try:
                self.exchange(json.dumps({"cmd": "shutdown", "key": self.key,
                                          "chat": self.chat}).encode() + b"\n",
                              timeout=3)
            except OSError:
                pass
            if self.wait_exit(5) is None:
                self.proc.kill()
                self.proc.wait(5)
        for stream in (self.proc.stdout, self.proc.stderr):
            stream.close()
        for row in self.events("start"):
            if not gone(row["pid"], within=3):
                os.kill(row["pid"], signal.SIGKILL)


def class_wide_case():
    """A case object that lets one daemon process serve a whole class of tests."""

    class Holder(unittest.TestCase):
        def runTest(self):
            pass

    return Holder()


class WireTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        holder = class_wide_case()
        cls.addClassCleanup(holder.doCleanups)
        cls.d = Spawned(holder, lambda d: {"one": d.child(), "two": d.child(tag="two")})

    def pid_of(self, name):
        return self.d.ask({"cmd": "call", "server": name, "tool": "echo"})["result"]["result"]["pid"]

    def test_W1_it_listens_on_the_ipv4_loopback_address_only(self):
        self.assertEqual(self.d.ask({"cmd": "list"})["ok"], True)
        with self.assertRaises(OSError):
            socket.create_connection(("::1", self.d.port), timeout=2).close()
        self.assertGreaterEqual(self.d.port, 1024)

    def test_W2_the_reply_is_one_utf8_line_and_then_the_connection_closes(self):
        request = {"cmd": "call", "server": "one", "tool": "echo", "args": {"text": "é ✓ 日本"}}
        raw = without_handed(self.d.exchange(self.d.line(request, ensure_ascii=False)))
        self.assertEqual(raw.count(b"\n"), 1)
        self.assertTrue(raw.endswith(b"\n"))
        self.assertIn("é ✓ 日本".encode(), raw)
        self.assertEqual(json.loads(raw)["result"]["result"]["content"], {"text": "é ✓ 日本"})
        escaped = self.d.exchange(self.d.line(request))
        self.assertIn("é ✓ 日本".encode(), escaped)

    def test_W20_a_call_says_when_its_tool_is_handed_to_the_server(self):
        raw = self.d.exchange(self.d.line({"cmd": "call", "server": "one", "tool": "echo"}))
        self.assertTrue(raw.startswith(HANDED), raw)
        self.assertEqual(raw.count(b"\n"), 2)
        self.assertEqual(json.loads(raw[len(HANDED):])["ok"], True)
        for request in ({"cmd": "list"}, {"cmd": "tools", "server": "one"},
                        {"cmd": "call", "server": "nobody", "tool": "echo"}):
            raw = self.d.exchange(self.d.line(request))
            self.assertFalse(raw.startswith(HANDED), request)
            self.assertEqual(raw.count(b"\n"), 1, request)

    def test_W3_only_the_first_line_of_a_connection_is_read(self):
        raw = self.d.exchange(self.d.line({"cmd": "list"}) + b'{"cmd": "nonsense"}\n{"cmd": "list"}\n',
                              half_close=True)
        self.assertEqual(raw.count(b"\n"), 1)
        self.assertEqual(json.loads(raw)["ok"], True)

    def test_W4_a_request_without_a_line_end_counts_once_the_client_stops_sending(self):
        raw = self.d.exchange(self.d.line({"cmd": "list"}).rstrip(b"\n"), half_close=True)
        self.assertEqual(json.loads(raw)["result"]["count"], 2)

    def test_W5_blank_input_gets_no_reply(self):
        for payload, half_close in ((b"\n", False), (b"   \t \n", False), (b"", True), (b"  ", True)):
            self.assertEqual(self.d.exchange(payload, half_close=half_close), b"", payload)
        self.assertEqual(self.d.ask({"cmd": "list"})["ok"], True)

    def test_W6_input_that_is_not_json_gets_the_parse_error(self):
        expected = {"ok": False, "error": "invalid JSON", "code": "PARSE_ERROR"}
        for payload in (b"list\n", b'{"cmd": "list"\n', b"\xff\xfe{}\n", b"{'cmd': 'list'}\n"):
            raw = self.d.exchange(payload)
            self.assertEqual(raw.count(b"\n"), 1, payload)
            self.assertEqual(json.loads(raw), expected, payload)

    def test_W7_json_that_is_not_an_object_does_not_hurt_the_daemon(self):
        for payload in (b"[1, 2]\n", b"5\n", b'"list"\n', b"null\n"):
            raw = self.d.exchange(payload)
            self.assertEqual(json.loads(raw), {"ok": False, "error": "request is not a JSON object",
                                               "code": "PARSE_ERROR"}, payload)
        self.assertEqual(self.d.ask({"cmd": "list"})["ok"], True)

    def test_W8_an_unknown_cmd_over_the_socket(self):
        self.assertEqual(self.d.ask({"cmd": "info", "server": "one"}),
                         {"ok": False, "error": "unknown cmd: info", "code": "PARSE_ERROR", "server": "one"})

    def test_W9_a_long_request_may_arrive_in_pieces(self):
        big = "0123456789abcdef" * 20000
        request = {"cmd": "call", "server": "one", "tool": "echo", "args": {"blob": big}}
        reply = self.d.ask(request, pieces=7)
        self.assertEqual(reply["result"]["result"]["content"], {"blob": big})

    def test_W10_reply_objects_have_exactly_their_members(self):
        good = self.d.ask({"cmd": "tools", "server": "one"})
        self.assertEqual(set(good), {"ok", "result"})
        self.assertIs(good["ok"], True)
        bad = self.d.ask({"cmd": "tools", "server": "nobody"})
        self.assertEqual(bad, {"ok": False, "error": "server 'nobody' not found",
                               "code": "NOT_FOUND", "server": "nobody"})

    def test_W11_a_slow_call_does_not_hold_up_other_connections(self):
        self.d.ask({"cmd": "call", "server": "one", "tool": "echo"})
        self.d.ask({"cmd": "call", "server": "two", "tool": "echo"})
        finished = {}

        def slow():
            finished["reply"] = self.d.ask({"cmd": "call", "server": "one", "tool": "slow",
                                            "args": {"seconds": 1.0}})
            finished["at"] = time.monotonic()

        worker = threading.Thread(target=slow)
        worker.start()
        time.sleep(0.2)
        self.assertEqual(self.d.ask({"cmd": "list"})["result"]["count"], 2)
        self.assertEqual(self.d.ask({"cmd": "call", "server": "two", "tool": "echo"})["ok"], True)
        others_done = time.monotonic()
        worker.join(10)
        self.assertEqual(finished["reply"]["result"]["result"], {"done": True})
        self.assertLess(others_done, finished["at"])

    def test_W12_members_the_daemon_does_not_know_are_ignored(self):
        reply = self.d.ask({"cmd": "list", "all": False, "pretty": True, "version": 9, "server": "one"})
        self.assertEqual(reply["result"]["count"], 2)

    def test_W13_a_client_that_leaves_after_its_go_ahead_does_not_cancel_the_call(self):
        pid = self.pid_of("two")
        before = len(self.d.events("free", "two"))
        request = {"cmd": "call", "server": "two", "tool": "slow", "args": {"seconds": 0.4}}
        with socket.create_connection(("127.0.0.1", self.d.port), timeout=5) as link:
            link.sendall(self.d.line(request))
            self.assertEqual(link.recv(len(HANDED)), HANDED)
            link.sendall(GO)
            time.sleep(0.15)
        limit = time.monotonic() + 5
        while time.monotonic() < limit and len(self.d.events("free", "two")) == before:
            time.sleep(0.02)
        self.assertEqual(len(self.d.events("free", "two")), before + 1)
        self.assertEqual(self.pid_of("two"), pid)

    def test_W20_a_call_whose_client_gives_no_go_ahead_never_runs(self):
        calls = lambda: [m for m in self.d.events("got", "two") if m["msg"].get("method") == "tools/call"]
        self.pid_of("two")
        before = len(calls())
        request = {"cmd": "call", "server": "two", "tool": "echo"}
        with socket.create_connection(("127.0.0.1", self.d.port), timeout=5) as link:
            link.sendall(self.d.line(request))
            self.assertEqual(link.recv(len(HANDED)), HANDED)
        time.sleep(0.5)
        self.assertEqual(len(calls()), before)
        self.assertIn("pid", self.d.ask({"cmd": "call", "server": "two", "tool": "echo"})["result"]["result"])

    def test_W14_a_result_that_cannot_be_written_as_utf8_is_sent_escaped(self):
        pid = self.pid_of("one")
        raw = without_handed(self.d.exchange(self.d.line({"cmd": "call", "server": "one",
                                                           "tool": "surrogate"})))
        self.assertTrue(raw.endswith(b"\n"), raw)
        raw.decode("utf-8")
        self.assertIn(b"\\ud800", raw)
        self.assertEqual(json.loads(raw)["result"]["result"], {"text": "\ud800"})
        self.assertEqual(self.pid_of("one"), pid)


class LifecycleTests(unittest.TestCase):
    def spawn(self, entries=None, **options):
        return Spawned(self, entries or (lambda d: {"one": d.child(), "two": d.child(tag="two")}), **options)

    def assert_clean(self, d):
        self.assertEqual(sorted(p.name for p in (d.root / "run").iterdir()), [])
        for row in d.events("start"):
            self.assertTrue(gone(row["pid"]), row)
        self.assertEqual(d.events("sigterm"), [])
        with self.assertRaises(OSError):
            socket.create_connection(("127.0.0.1", d.port), timeout=1).close()

    def test_W15_a_client_that_sends_no_full_line_is_dropped_after_the_request_limit(self):
        d = self.spawn(knobs={"REQUEST_TIMEOUT": 0.4})
        for payload in (b"", b'{"cmd": "list"'):
            began = time.monotonic()
            self.assertEqual(d.exchange(payload), b"", payload)
            took = time.monotonic() - began
            self.assertGreaterEqual(took, 0.35)
            self.assertLess(took, 3.0)
        self.assertEqual(d.ask({"cmd": "list"})["ok"], True)

    def test_W17_a_request_longer_than_the_limit_is_refused(self):
        d = self.spawn(knobs={"MAX_REQUEST_BYTES": 2000})
        raw = d.exchange(b'{"cmd": "list", "pad": "' + b"x" * 5000)
        self.assertEqual(json.loads(raw), {"ok": False, "error": "request too large",
                                           "code": "PARSE_ERROR"})
        padded = d.line({"cmd": "list", "pad": "x" * 1500})
        self.assertEqual(json.loads(d.exchange(padded))["ok"], True)

    def test_W18_a_client_no_thread_can_be_started_for_is_told_the_daemon_is_busy(self):
        d = self.spawn()
        self.assertEqual(d.ask({"cmd": "list"})["ok"], True)
        (d.root / "threads-fail").write_text("")
        self.assertEqual(d.ask({"cmd": "list"}), {"ok": False, "error": "daemon is busy", "code": "BUSY"})
        (d.root / "threads-fail").unlink()
        self.assertEqual(d.ask({"cmd": "list"})["ok"], True)

    def test_N2_at_most_sixteen_clients_at_once(self):
        self.assertEqual(daemon.MAX_CLIENTS, 16)

    def test_W18_clients_beyond_the_limit_are_told_the_daemon_is_busy(self):
        d = self.spawn(knobs={"MAX_CLIENTS": 1, "REQUEST_TIMEOUT": 3.0})
        with socket.create_connection(("127.0.0.1", d.port), timeout=5) as idle:
            time.sleep(0.2)
            self.assertEqual(d.ask({"cmd": "list"}), {"ok": False, "error": "daemon is busy",
                                                      "code": "BUSY"})
        limit = time.monotonic() + 5
        while time.monotonic() < limit:
            if d.ask({"cmd": "list"})["ok"]:
                break
            time.sleep(0.05)
        self.assertEqual(d.ask({"cmd": "list"})["ok"], True)

    def test_L1_one_state_file_holds_port_key_and_pid(self):
        d = self.spawn()
        state = d.state()
        self.assertEqual(sorted(state), ["key", "pid", "port"])
        self.assertEqual((state["port"], state["pid"]), (d.port, d.proc.pid))
        self.assertRegex(state["key"], r"\A[A-Za-z0-9_-]{40,}\Z")
        self.assertEqual(sorted(p.name for p in (d.root / "run").iterdir()), ["daemon.json"])
        self.assertEqual(stat.S_IMODE(d.state_file.stat().st_mode), 0o600)
        self.assertEqual(d.ask({"cmd": "hello"}), {"ok": True, "result": {"hello": True}})
        self.assertEqual(d.ask({"cmd": "shutdown"}), {"ok": True, "result": {"shutdown": True}})
        self.assertEqual(d.wait_exit(), RETURNED)
        self.assert_clean(d)

    def test_W16_only_requests_that_carry_the_key_are_served(self):
        d = self.spawn()
        refused = {"ok": False, "error": "request not authorised", "code": "NOT_AUTHORISED"}
        for request in ({"cmd": "list", "key": None}, {"cmd": "list", "key": "wrong"},
                        {"cmd": "list", "key": 5}, {"cmd": "list", "key": d.key[:-1]},
                        {"cmd": "hello", "key": "wrong"}, {"cmd": "shutdown", "key": "wrong"},
                        {"cmd": "call", "server": "one", "tool": "echo", "key": "wrong"}):
            self.assertEqual(d.ask(request), refused, request)
        self.assertEqual(json.loads(d.exchange(b'{"cmd": "list"}\n')), refused)
        self.assertEqual(d.events("start"), [])
        self.assertEqual(d.ask({"cmd": "list"})["ok"], True)
        self.assertEqual(d.ask({"cmd": "shutdown"}), {"ok": True, "result": {"shutdown": True}})
        self.assertEqual(d.wait_exit(), RETURNED)
        self.assert_clean(d)

    def test_W19_a_daemon_serves_only_the_chat_that_started_it(self):
        d = self.spawn(chat="chat-a")
        wrong = {"ok": False, "error": "this daemon serves another chat", "code": "WRONG_CHAT"}
        for chat in (None, "chat-b", 5):
            for cmd in ("hello", "list", "shutdown"):
                self.assertEqual(d.ask({"cmd": cmd, "chat": chat}), wrong, (cmd, chat))
        self.assertEqual(d.ask({"cmd": "hello"}), {"ok": True, "result": {"hello": True}})
        self.assertEqual(d.ask({"cmd": "shutdown"}), {"ok": True, "result": {"shutdown": True}})
        self.assertEqual(d.wait_exit(), RETURNED)
        plain = self.spawn()
        self.assertEqual(plain.ask({"cmd": "list", "chat": "chat-a"}), wrong)
        self.assertEqual(plain.ask({"cmd": "list"})["ok"], True)

    def test_W16_each_daemon_makes_a_new_key(self):
        keys = []
        for seed in (None, {"daemon.json": '{"port": 1, "key": "stale", "pid": 1}'}):
            d = self.spawn(seed=seed)
            keys.append(d.key)
            d.ask({"cmd": "shutdown"})
            self.assertEqual(d.wait_exit(), RETURNED)
        self.assertNotIn("stale", keys)
        self.assertNotEqual(keys[0], keys[1])

    def test_L2_a_state_file_left_by_an_earlier_daemon_is_replaced(self):
        d = self.spawn(seed={"daemon.json": '{"port": 1, "key": "old", "pid": 999999}'})
        self.assertNotEqual(d.port, 1)
        self.assertEqual(d.ask({"cmd": "list"})["ok"], True)
        d.ask({"cmd": "shutdown"})
        self.assertEqual(d.wait_exit(), RETURNED)
        self.assert_clean(d)

    def test_L3_a_state_file_that_now_names_another_daemon_is_left_to_it(self):
        d = self.spawn()
        other = '{"port": 1, "key": "the other daemon\'s key", "pid": 5}'
        key = d.key
        d.state_file.write_text(other, encoding="utf-8")
        d.ask({"cmd": "shutdown", "key": key})
        self.assertEqual(d.wait_exit(), RETURNED)
        self.assertEqual(d.state_file.read_text(encoding="utf-8"), other)

    def test_L3_a_shutdown_request_is_answered_and_then_everything_is_put_away(self):
        d = self.spawn()
        d.ask({"cmd": "call", "server": "one", "tool": "echo"})
        d.ask({"cmd": "call", "server": "two", "tool": "echo"})
        self.assertEqual(d.state()["pid"], d.proc.pid)
        began = time.monotonic()
        self.assertEqual(d.ask({"cmd": "shutdown", "server": "ignored"}),
                         {"ok": True, "result": {"shutdown": True}})
        self.assertEqual(d.wait_exit(), RETURNED)
        self.assertLess(time.monotonic() - began, 4.0)
        self.assertEqual(len(d.events("start")), 2)
        self.assertEqual(len(d.events("eof")), 2)
        self.assert_clean(d)

    def test_L4_sigterm_stops_it_the_same_way(self):
        d = self.spawn()
        d.ask({"cmd": "call", "server": "one", "tool": "echo"})
        began = time.monotonic()
        d.proc.send_signal(signal.SIGTERM)
        self.assertEqual(d.wait_exit(), RETURNED)
        self.assertLess(time.monotonic() - began, 4.0)
        self.assert_clean(d)

    def test_L5_a_stop_during_a_start_stops_the_child_and_answers_its_request(self):
        d = self.spawn(lambda d: {"slow": d.child("hello-late:20", startupTimeoutSeconds=60)})
        replies = []
        asking = threading.Thread(target=lambda: replies.append(
            d.exchange(d.line({"cmd": "call", "server": "slow", "tool": "echo"}), timeout=30)))
        asking.start()
        limit = time.monotonic() + 5
        while time.monotonic() < limit and not d.events("start"):
            time.sleep(0.02)
        self.assertEqual(len(d.events("start")), 1)
        began = time.monotonic()
        self.assertEqual(d.ask({"cmd": "shutdown"}), {"ok": True, "result": {"shutdown": True}})
        self.assertEqual(d.wait_exit(8), RETURNED)
        asking.join(10)
        self.assertLess(time.monotonic() - began, 8)
        self.assertEqual(json.loads(replies[0]), {"ok": False, "code": "SHUTDOWN", "server": "slow",
                                                  "error": "MCP daemon stopped during server startup"})
        self.assertTrue(gone(d.events("start")[0]["pid"], within=1))
        self.assertEqual(len(d.events("sigterm")), 1)  # the start was cut short
        self.assertEqual(sorted(p.name for p in (d.root / "run").iterdir()), [])

    def test_L11_a_stop_removes_the_state_file_first_and_answers_late_requests(self):
        d = self.spawn()
        self.assertEqual(d.ask({"cmd": "shutdown"}), {"ok": True, "result": {"shutdown": True}})
        self.assertFalse(d.state_file.exists())  # gone before the reply was sent
        # Within the one-second drain a request is answered, and nothing runs.
        raw = d.exchange(d.line({"cmd": "call", "server": "one", "tool": "echo"}), timeout=3)
        self.assertEqual(json.loads(raw), {"ok": False, "error": "MCP daemon is stopping",
                                           "code": "SHUTDOWN", "server": "one"})
        self.assertEqual(d.events("start"), [])
        self.assertEqual(d.wait_exit(), RETURNED)
        # After the drain a connect is refused, or reset without being read.
        with self.assertRaises((ConnectionRefusedError, ConnectionResetError)):
            d.exchange(d.line({"cmd": "list"}), timeout=3)

    def test_W20_a_call_whose_client_left_during_the_start_never_runs(self):
        d = self.spawn(lambda d: {"late": d.child("hello-late:1.5", startupTimeoutSeconds=10)})
        with socket.create_connection(("127.0.0.1", d.port), timeout=5) as link:
            link.sendall(d.line({"cmd": "call", "server": "late", "tool": "echo"}))
            time.sleep(0.2)  # the client gives up while the server is still starting
        time.sleep(3.0)
        self.assertEqual(len(d.events("start")), 1)
        self.assertEqual([m["msg"]["method"] for m in d.events("got")],
                         ["initialize", "notifications/initialized"])

    def test_W20_a_client_slow_to_give_the_go_ahead_is_told_so(self):
        d = self.spawn(knobs={"_GO_TIMEOUT": 0.5})
        with socket.create_connection(("127.0.0.1", d.port), timeout=5) as link:
            link.sendall(d.line({"cmd": "call", "server": "one", "tool": "echo"}))
            self.assertEqual(link.recv(len(HANDED)), HANDED)
            reply = b""
            while not reply.endswith(b"\n"):
                piece = link.recv(65536)
                if not piece:
                    break
                reply += piece
        self.assertEqual(json.loads(reply), {
            "ok": False, "error": "no go-ahead came from the client within 0.5 s of the tool being ready; "
                     "nothing was run",
            "code": "NOT_RUN", "server": "one"})
        self.assertEqual([m for m in d.events("got") if m["msg"].get("method") == "tools/call"], [])

    def test_L11_the_listener_closes_when_the_drain_ends(self):
        d = self.spawn()
        self.assertIn("pid", d.ask({"cmd": "call", "server": "one", "tool": "echo"})["result"]["result"])
        slow = threading.Thread(target=lambda: d.ask(
            {"cmd": "call", "server": "one", "tool": "slow", "args": {"seconds": 8}}, timeout=30))
        slow.start()
        time.sleep(0.3)
        d.ask({"cmd": "shutdown"})
        refused = False
        limit = time.monotonic() + 5  # the stop is noticed within a second, then a second of drain
        while time.monotonic() < limit and not refused:
            try:
                socket.create_connection(("127.0.0.1", d.port), timeout=2).close()
                time.sleep(0.1)
            except ConnectionRefusedError:
                refused = True
        self.assertTrue(refused)
        self.assertIsNone(d.proc.poll())  # the slow call still holds the stop
        slow.join(30)
        self.assertEqual(d.wait_exit(10), RETURNED)

    def test_L4_sighup_stops_it_the_same_way(self):
        d = self.spawn()
        d.ask({"cmd": "call", "server": "one", "tool": "echo"})
        d.proc.send_signal(signal.SIGHUP)
        self.assertEqual(d.wait_exit(), RETURNED)
        self.assert_clean(d)

    def test_L4_the_signals_are_handled_before_the_port_file_appears(self):
        probe = textwrap.dedent("""
            import os, signal, sys, tempfile
            sys.path.insert(0, %r)
            import daemon
            seen = []
            real_replace = os.replace

            def replace(source, target):
                seen.append([signal.getsignal(s) is signal.SIG_DFL
                             for s in (signal.SIGTERM, signal.SIGHUP)])
                real_replace(source, target)
                os.kill(os.getpid(), signal.SIGTERM)

            daemon.os.replace = replace
            folder = tempfile.mkdtemp()
            server = daemon.DaemonServer(os.path.join(folder, "state.json"))
            server.run()
            print(seen, sorted(os.listdir(folder)))
        """) % str(PACKAGE)
        done = subprocess.run([sys.executable, "-c", probe], capture_output=True, text=True,
                              timeout=30, env=clean_environment())
        self.assertEqual((done.returncode, done.stdout), (0, "[[False, False]] []\n"), done.stderr)

    def test_L10_a_failure_to_take_clients_ends_the_daemon_in_the_orderly_way(self):
        d = self.spawn()
        d.ask({"cmd": "call", "server": "one", "tool": "echo"})
        (d.root / "break-accept").write_text("now", encoding="utf-8")
        self.assertEqual(d.wait_exit(6), RETURNED)
        self.assert_clean(d)

    def test_L5_a_call_in_flight_finishes_and_is_answered_before_the_daemon_goes(self):
        d = self.spawn()
        d.ask({"cmd": "call", "server": "one", "tool": "echo"})
        finished = {}

        def slow():
            finished["reply"] = d.ask({"cmd": "call", "server": "one", "tool": "slow",
                                       "args": {"seconds": 1.2}})
            finished["at"] = time.monotonic()

        worker = threading.Thread(target=slow)
        worker.start()
        time.sleep(0.3)
        self.assertEqual(d.ask({"cmd": "shutdown"})["ok"], True)
        self.assertEqual(d.wait_exit(8), RETURNED)
        exited = time.monotonic()
        worker.join(5)
        self.assertEqual(finished["reply"], {"ok": True, "result": {
            "server": "one", "tool": "slow", "result": {"done": True}}})
        self.assertLessEqual(finished["at"], exited + 0.2)
        self.assertEqual(len(d.events("free")), 1)
        self.assert_clean(d)

    def test_L6_it_leaves_by_itself_once_its_servers_have_been_idle_long_enough(self):
        d = self.spawn(knobs={"TTL_SECONDS": 0.5, "WATCHDOG_INTERVAL": 0.1, "DAEMON_EXIT_GRACE": 0.4})
        used = time.monotonic()
        d.ask({"cmd": "call", "server": "one", "tool": "echo"})
        self.assertEqual(d.wait_exit(8), RETURNED)
        self.assertGreaterEqual(time.monotonic() - used, 0.85)
        self.assert_clean(d)
        self.assertEqual(d.output(), (b"", b""))

    def test_L7_use_keeps_it_and_its_child_alive(self):
        d = self.spawn(knobs={"TTL_SECONDS": 0.6, "WATCHDOG_INTERVAL": 0.1, "DAEMON_EXIT_GRACE": 0.4})
        pids = set()
        limit = time.monotonic() + 2.0
        while time.monotonic() < limit:
            pids.add(d.ask({"cmd": "call", "server": "one", "tool": "echo"})["result"]["result"]["pid"])
            time.sleep(0.15)
        self.assertEqual(len(pids), 1)
        self.assertIsNone(d.proc.poll())

    def test_L8_a_daemon_whose_servers_were_never_used_leaves_too(self):
        d = self.spawn(knobs={"TTL_SECONDS": 0.2, "WATCHDOG_INTERVAL": 0.05, "DAEMON_EXIT_GRACE": 0.2})
        d.ask({"cmd": "list"})
        d.ask({"cmd": "tools", "server": "nobody"})
        self.assertEqual(d.wait_exit(3.0), RETURNED)
        self.assert_clean(d)

    def test_L9_nothing_is_written_to_stdout_or_stderr(self):
        d = self.spawn(lambda d: {"one": d.child(), "mute": d.child("mute", tag="mute", startupTimeoutSeconds=1),
                                  "bad": d.child(startupTimeoutSeconds="soon", tag="bad")})
        d.ask({"cmd": "list", "all": True})
        d.ask({"cmd": "tools", "server": "one"})
        d.ask({"cmd": "call", "server": "one", "tool": "fail"})
        d.ask({"cmd": "call", "server": "one", "tool": "die"})
        d.ask({"cmd": "call", "server": "mute", "tool": "echo"})
        d.ask({"cmd": "call", "server": "bad", "tool": "echo"})
        d.ask({"cmd": "ping", "server": "nobody"})
        d.exchange(b"not json\n")
        d.ask({"cmd": "shutdown"})
        self.assertEqual(d.wait_exit(), RETURNED)
        self.assertEqual(d.output(), (b"", b""))

    def test_RF1_two_clients_at_the_first_moment_are_both_answered_and_nothing_is_left(self):
        d = self.spawn()
        replies, failures = [], []

        def client(name):
            try:
                replies.append(d.ask({"cmd": "call", "server": name, "tool": "echo", "args": {"from": name}}))
            except Exception as error:  # noqa: BLE001 - reported below
                failures.append(error)

        workers = [threading.Thread(target=client, args=(name,)) for name in ("one", "one", "two", "two")]
        for worker in workers:
            worker.start()
        for worker in workers:
            worker.join(15)
        self.assertEqual(failures, [])
        self.assertEqual([reply["ok"] for reply in replies], [True] * 4)
        self.assertEqual(len(d.events("start", "one")), 1)
        self.assertEqual(len(d.events("start", "two")), 1)
        d.ask({"cmd": "shutdown"})
        self.assertEqual(d.wait_exit(), RETURNED)
        self.assert_clean(d)

    def test_RF1_the_port_file_never_shows_a_port_that_cannot_be_reached(self):
        for _round in range(3):
            d = self.spawn()
            self.assertEqual(d.ask({"cmd": "list"}, timeout=5)["ok"], True)
            d.ask({"cmd": "shutdown"})
            self.assertEqual(d.wait_exit(), RETURNED)
            self.assertFalse(d.state_file.exists())


class LoggingTests(unittest.TestCase):
    RECORD = re.compile(r"^\d{4}-\d\d-\d\d \d\d:\d\d:\d\d,\d{3} (INFO|WARNING|ERROR) \S")

    def test_G1_records_go_through_the_logging_set_up_by_the_launcher(self):
        d = Spawned(self, lambda d: {"one": d.child()})
        d.ask({"cmd": "call", "server": "one", "tool": "echo"})
        d.ask({"cmd": "shutdown"})
        self.assertEqual(d.wait_exit(), RETURNED)
        lines = d.log_lines()
        self.assertGreater(len(lines), 0)
        for line in lines:
            self.assertRegex(line, self.RECORD)

    def test_G2_the_log_tells_the_port_the_pids_and_the_stops(self):
        d = Spawned(self, lambda d: {"one": d.child()})
        d.ask({"cmd": "list"})
        first = d.log_lines()
        listening = [line for line in first
                     if re.search(r"\b%d\b" % d.port, line) and re.search(r"\b%d\b" % d.proc.pid, line)]
        self.assertEqual(len(listening), 1, first)
        self.assertIn(" INFO ", listening[0])
        child = d.ask({"cmd": "call", "server": "one", "tool": "echo"})["result"]["result"]["pid"]
        started = [line for line in d.log_lines()
                   if re.search(r"\bone\b", line) and re.search(r"\b%d\b" % child, line)]
        self.assertGreaterEqual(len(started), 1, d.log_lines())
        self.assertIn(" INFO ", started[0])
        before = len(d.log_lines())
        d.ask({"cmd": "shutdown"})
        self.assertEqual(d.wait_exit(), RETURNED)
        after = d.log_lines()[before:]
        self.assertTrue(any(re.search(r"\bone\b", line) for line in after), after)
        self.assertGreaterEqual(len(after), 2)

    def test_G3_requests_served_by_a_held_connection_add_no_records(self):
        d = Spawned(self, lambda d: {"one": d.child()})
        d.ask({"cmd": "call", "server": "one", "tool": "echo"})
        before = d.log_lines()
        for _ in range(3):
            d.ask({"cmd": "call", "server": "one", "tool": "echo", "args": {"n": 1}})
            d.ask({"cmd": "tools", "server": "one"})
            d.ask({"cmd": "list"})
        self.assertEqual(d.log_lines(), before)

    def test_RF5_secrets_stay_out_of_the_logs_the_streams_and_the_error_texts(self):
        web = Web(self)
        secrets = {
            "env": "env-7c1e-keep-out", "outer": "outer-93ab-keep-out", "header": "hdr-55d0-keep-out",
            "query": "qry-e2f4-keep-out", "argument": "arg-0b6a-keep-out", "argv": "argv-4d88-keep-out",
        }

        def entries(d):
            carrying = {"env": {"STUB_TOKEN": secrets["env"], "STUB_VIA": "$OUTER_TOKEN"}}
            return {
                "vault": d.child("serve", "--token", secrets["argv"], **carrying),
                "mute": d.child("mute", "--token", secrets["argv"], tag="mute",
                                startupTimeoutSeconds=1, **carrying),
                "sick": d.child("list-dies", tag="sick", **carrying),
                "odd": d.child(tag="odd", startupTimeoutSeconds="soon", **carrying),
                "page": {"url": web.url("/mcp?key=$URL_KEY"),
                         "headers": {"Authorization": "Bearer " + secrets["header"],
                                     "X-Api-Key": "$OUTER_TOKEN"}},
                "nowhere": {"url": "http://127.0.0.1:1/mcp?key=$URL_KEY",
                            "headers": {"Authorization": "Bearer " + secrets["header"]}},
            }

        d = Spawned(self, entries, env={"OUTER_TOKEN": secrets["outer"], "URL_KEY": secrets["query"]})
        carried = {"password": secrets["argument"]}
        replies = [
            d.ask({"cmd": "list", "all": True}),
            d.ask({"cmd": "tools", "server": "vault"}),
            d.ask({"cmd": "call", "server": "vault", "tool": "echo", "args": carried}),
            d.ask({"cmd": "call", "server": "vault", "tool": "fail", "args": carried}),
            d.ask({"cmd": "call", "server": "vault", "tool": "fail-text", "args": carried}),
            d.ask({"cmd": "call", "server": "vault", "tool": "die", "args": carried}),
            d.ask({"cmd": "call", "server": "mute", "tool": "echo", "args": carried}),
            d.ask({"cmd": "tools", "server": "sick"}),
            d.ask({"cmd": "call", "server": "odd", "tool": "echo", "args": carried}),
            d.ask({"cmd": "call", "server": "page", "tool": "web-echo", "args": carried}),
            d.ask({"cmd": "call", "server": "page", "tool": "boom", "args": carried}),
            d.ask({"cmd": "ping", "server": "page"}),
            d.ask({"cmd": "call", "server": "nowhere", "tool": "x", "args": carried}),
            d.ask({"cmd": "tools", "server": "vault", "refresh": True}),
        ]
        self.assertEqual([r["ok"] for r in replies],
                         [True, True, True, False, False, False, False, False, True, True, False, True,
                          False, True])
        # The stand-ins did receive the secrets, so there was something to leak.
        self.assertEqual(d.events("start", "one")[0]["env"],
                         {"STUB_TOKEN": secrets["env"], "STUB_VIA": secrets["outer"]})
        page = [seen for seen in web.seen if seen[1] == "tools/call"][0]
        self.assertIn(secrets["query"], page[0])
        self.assertEqual(page[2].get("Authorization"), "Bearer " + secrets["header"])
        d.ask({"cmd": "shutdown"})
        self.assertEqual(d.wait_exit(), RETURNED)
        out, err = d.output()
        written = {
            "daemon log": d.log.read_text(encoding="utf-8"),
            "client log": d.cli_log.read_text(encoding="utf-8") if d.cli_log.exists() else "",
            "stdout": out.decode("utf-8", "replace"),
            "stderr": err.decode("utf-8", "replace"),
            "error texts": json.dumps([r for r in replies if not r["ok"]]),
            "listing": json.dumps(replies[0]),
        }
        self.assertGreater(len(written["daemon log"]), 0)
        for place, text in written.items():
            for kind, secret in secrets.items():
                self.assertNotIn(secret, text, "%s secret found in %s" % (kind, place))


if __name__ == "__main__":
    unittest.main()
