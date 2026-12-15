"""Contract tests for the command-line front end (main.py).

Rules are numbered in docs/cleanroom/shared/mcp-cli-front-end.md; every test
name starts with the id of the rule it pins.

Run with: python3.14 test_cli.py

Most tests run the front end as a separate process. The guest paths it uses
are fixed, so that process is started through a few lines (RUNNER below) that
point the module's path constants, the store and the logs at a temporary
folder and then call main.main() with the arguments under test. Replies of
the daemon are played by a small loopback listener in this file; the cases
under "real daemon" let the front end start the real one.

No outside network, no real store, nothing left running afterwards.
"""
import contextlib
import fcntl
import hashlib
import io
import json
import os
import re
import select
import shutil
import signal
import socket
import stat
import struct
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from unittest.mock import patch

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)

import main as cli  # noqa: E402
from transport.http import MCPError  # noqa: E402
from utils import config  # noqa: E402

GUEST_DAEMON_LOG = "/var/senko/mcp-servers/mcp-daemon.log"
TEST_KEY = "k-test"
LOST_TEXT = "daemon reply was lost; do not repeat the tool"
UNSERVED_TEXT = "daemon connection ended before the request was carried out; nothing was run"
HANDED = b'{"handed": true}\n'


def handed_then(*rest):
    """What the daemon sends for a call whose tool went to its server (W20)."""
    return HANDED + b"".join(rest)
GARBLED_TEXT = "daemon reply could not be read; do not repeat the tool"
CALL_NOT_RUN = ("daemon request timed out before the tool was handed to its server; "
                "nothing was run")
CALL_TIMED_OUT = "daemon request timed out; the tool may have run, so do not repeat it"
STAMP = r"\[\d{4}-\d\d-\d\d \d\d:\d\d:\d\d\] "

# Runs one command the way the sh wrapper does, with everything redirected.
RUNNER = r'''
import json, logging, os, sys, time

plan = json.loads(os.environ["CLI_TEST_PLAN"])
sys.path.insert(0, plan["package"])
import daemon
import main
import transport.http as http
from utils import config, deps

config.CONFIG_DIR = plan["store_dir"]
config.CONFIG_PATH = os.path.join(plan["store_dir"], "servers.json")
deps.LOG_PATH = plan["cli_log"]
http.OAUTH_DIR = os.path.join(plan["store_dir"], "oauth")
main.LOG_PATH = plan["cli_log"]
main.SHARED_DIR = plan["shared_dir"]
main.CHAT_DIR = plan["chat_dir"]
if plan.get("chat"):
    os.environ["SENKO_CHAT_SESSION_ID"] = plan["chat"]
if plan.get("no_links"):
    # Android refuses hard links in the app's folders.
    def no_link(*args, **named):
        raise PermissionError(13, "Permission denied")
    os.link = no_link
if plan.get("machine"):
    # A runtime machine of its own. Its pids mean nothing to other machines,
    # and flock(2) excludes only within it: every lock taken here is taken on
    # a stand-in file of this machine instead (by inode, so it survives a
    # rename), and the daemon this process forks inherits the same view.
    import fcntl
    machine = str(plan["machine"])
    real_flock = fcntl.flock
    stand_ins = {}

    def no_such_process(pid, signal_number):
        raise ProcessLookupError(3, "No such process")

    def flock_in_this_machine(descriptor, operation):
        facts = os.fstat(descriptor)
        name = os.path.join(plan["machines_dir"], "%d-%d-%s" % (facts.st_dev, facts.st_ino, machine))
        if name not in stand_ins:
            stand_ins[name] = os.open(name, os.O_RDWR | os.O_CREAT, 0o600)
        return real_flock(stand_ins[name], operation)

    os.kill = no_such_process
    fcntl.flock = flock_in_this_machine

# The daemon's log has a fixed guest path; send it to the temporary folder.
plain_init = logging.FileHandler.__init__

def redirected_init(self, filename, *rest, **named):
    if os.fspath(filename) == plan["guest_daemon_log"]:
        filename = plan["daemon_log"]
    plain_init(self, filename, *rest, **named)

logging.FileHandler.__init__ = redirected_init

# Note every process that gets as far as serving as the daemon.
plain_run = daemon.DaemonServer.run

def noted_run(self):
    with open(plan["births"], "a", encoding="utf-8") as out:
        out.write("%d\n" % os.getpid())
    time.sleep(plan.get("slow_start", 0))  # a daemon on a slow phone
    return plain_run(self)

daemon.DaemonServer.run = noted_run

for name, value in plan.get("knobs", {}).items():
    setattr(main, name, value)

if plan["gate"]:
    while not os.path.exists(plan["gate"]):
        time.sleep(0.001)
sys.argv = ["main.py"] + sys.argv[1:]
main.main()
'''

# A server the real daemon can start as a child: one tool that hands back
# the arguments it was given.
ECHO_SERVER = r'''
import json, sys
for line in sys.stdin:
    message = json.loads(line)
    if "id" not in message:
        continue
    method = message.get("method")
    if method == "initialize":
        result = {"protocolVersion": "2025-06-18", "capabilities": {},
                  "serverInfo": {"name": "echo", "version": "0"}}
    elif method == "ping":
        result = {}
    elif method == "tools/list":
        result = {"tools": [{"name": "echo", "description": "gives back its input",
                             "inputSchema": {"type": "object"}}]}
    else:
        result = {"content": [{"type": "text",
                               "text": json.dumps(message["params"]["arguments"], sort_keys=True)}]}
    print(json.dumps({"jsonrpc": "2.0", "id": message["id"], "result": result}), flush=True)
'''


def reply_ok(result):
    return (json.dumps({"ok": True, "result": result}) + "\n").encode("utf-8")


def reply_failed(error, code, server=""):
    return (json.dumps({"ok": False, "error": error, "code": code, "server": server}) + "\n").encode("utf-8")


def unused_port():
    """A loopback port on which nothing listens."""
    holder = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    holder.bind(("127.0.0.1", 0))
    port = holder.getsockname()[1]
    holder.close()
    return port


def is_running(pid):
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return False
    except PermissionError:
        return True
    return True


def wait_gone(pid, within=8.0):
    limit = time.monotonic() + within
    while time.monotonic() < limit:
        if not is_running(pid):
            return True
        time.sleep(0.02)
    return False


class PretendDaemon:
    """A loopback listener that plays the daemon's side of the wire.

    `answer(raw_line, connection)` returns the bytes to send back, or None to
    close without a word.
    """

    def __init__(self, answer, listen=True, hello=True):
        self.answer = answer
        self.hello = hello
        self.lines = []
        self.sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        self.sock.bind(("127.0.0.1", 0))
        self.port = self.sock.getsockname()[1]
        self.thread = None
        if listen:
            self.listen()

    def listen(self):
        self.sock.listen(16)
        self.thread = threading.Thread(target=self._serve, daemon=True)
        self.thread.start()

    def _serve(self):
        while True:
            try:
                connection, _ = self.sock.accept()
            except OSError:
                return
            try:
                connection.settimeout(5)
                seen = b""
                while b"\n" not in seen:
                    piece = connection.recv(65536)
                    if not piece:
                        break
                    seen += piece
                try:
                    asked = json.loads(seen.decode("utf-8"))
                except ValueError:
                    asked = None
                if isinstance(asked, dict) and asked.get("cmd") == "hello" and self.hello:
                    connection.sendall(reply_ok({"hello": True}))  # the liveness look
                    continue
                self.lines.append(seen)
                back = self.answer(seen, connection)
                if back:
                    connection.sendall(back)
            except OSError:
                pass
            finally:
                try:
                    connection.close()
                except OSError:
                    pass

    def requests(self):
        """The requests received, without the key and chat every one carries."""
        found = []
        for line in self.lines:
            request = json.loads(line.decode("utf-8"))
            if isinstance(request, dict):
                request.pop("key", None)
                request.pop("chat", None)
            found.append(request)
        return found

    def close(self):
        try:
            self.sock.close()
        except OSError:
            pass


class Done:
    def __init__(self, code, out, err, seconds):
        self.code = code
        self.out = out
        self.err = err
        self.seconds = seconds

    def value(self):
        return json.loads(self.out)


class FrontEndCase(unittest.TestCase):
    """A temporary folder, the runner, and helpers shared by all groups."""

    def setUp(self):
        self.root = os.path.realpath(tempfile.mkdtemp(prefix="clitest"))
        self.addCleanup(shutil.rmtree, self.root, True)
        self.store_dir = os.path.join(self.root, "store")
        self.store = os.path.join(self.store_dir, "servers.json")
        self.cli_log = os.path.join(self.root, "logs", "mcp-cli.log")
        self.daemon_log = os.path.join(self.root, "daemon-logs", "mcp-daemon.log")
        os.makedirs(os.path.dirname(self.daemon_log))
        self.run_dir = os.path.join(self.root, "run")
        os.makedirs(self.run_dir)
        self.lock_file = os.path.join(self.run_dir, "senko-mcp-daemon.start")
        self.chat_dir = os.path.join(self.root, "offloads")
        os.makedirs(self.chat_dir)
        self.machines_dir = os.path.join(self.root, "machines")
        os.makedirs(self.machines_dir)
        self.held = []
        self.births = os.path.join(self.root, "births")
        self.runner = os.path.join(self.root, "runner.py")
        with open(self.runner, "w", encoding="utf-8") as out:
            out.write(RUNNER)
        self.pretend = None
        self.addCleanup(self._stop_everything)

    # -- running commands ---------------------------------------------------

    def plan(self, **changes):
        plan = {
            "package": HERE, "store_dir": self.store_dir, "cli_log": self.cli_log,
            "daemon_log": self.daemon_log, "guest_daemon_log": GUEST_DAEMON_LOG,
            "shared_dir": self.run_dir, "chat_dir": self.chat_dir,
            "machines_dir": self.machines_dir,
            "births": self.births, "gate": "",
        }
        plan.update(changes)
        return plan

    def environment(self, **changes):
        env = dict(os.environ)
        env.pop("SENKO_CHAT_SESSION_ID", None)
        env["CLI_TEST_PLAN"] = json.dumps(self.plan(**changes))
        env["PYTHONIOENCODING"] = "utf-8"
        return env

    def start(self, *args, plan=None, **popen):
        return subprocess.Popen([sys.executable, self.runner, *args],
                                stdin=popen.pop("stdin", subprocess.DEVNULL),
                                stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                                env=self.environment(**(plan or {})), cwd=self.root, **popen)

    def finish(self, process, began, feed=None, limit=60):
        out, err = process.communicate(feed, timeout=limit)
        return Done(process.returncode, out.decode("utf-8"), err.decode("utf-8"),
                    time.monotonic() - began)

    def run_cli(self, *args, plan=None, feed=None, limit=60):
        began = time.monotonic()
        stdin = subprocess.PIPE if feed is not None else subprocess.DEVNULL
        return self.finish(self.start(*args, plan=plan, stdin=stdin), began, feed, limit)

    # -- the pretended daemon -------------------------------------------------

    def serve(self, answer, announce=True):
        self.pretend = PretendDaemon(answer)
        if announce:
            self.announce(self.pretend.port)
        return self.pretend

    def serve_result(self, result):
        return self.serve(lambda line, connection: reply_ok(result))

    def announce(self, port, key=TEST_KEY, pid=None):
        """A daemon of the test's own machine: a state file it holds locked."""
        self.let_go()
        path = self.new_state_path()
        self.write(path, json.dumps({"port": port, "key": key,
                                     "pid": os.getpid() if pid is None else pid}))
        descriptor = os.open(path, os.O_RDONLY)
        fcntl.flock(descriptor, fcntl.LOCK_EX)
        self.held.append((descriptor, path))
        return path

    def let_go(self):
        """The announced daemon goes, as if dropped: its file stays, unlocked."""
        while self.held:
            descriptor, _path = self.held.pop()
            os.close(descriptor)

    def new_state_path(self, folder=None, prefix="senko-mcp-daemon"):
        return os.path.join(folder or self.run_dir, "%s-%s.json" % (prefix, os.urandom(8).hex()))

    def state_files(self, chat=None, chat_dir=None):
        if chat is None and chat_dir is None:
            folder, pattern = self.run_dir, r"senko-mcp-daemon-[0-9a-f]{16}\.json"
        elif chat is True or chat_dir is not None:
            folder = os.path.join(chat_dir or self.chat_dir, ".senko-mcp")
            pattern = r"daemon-[0-9a-f]{16}\.json"
        else:  # a chat whose own folder was not usable: the shared folder, with its tag
            tag = hashlib.sha256(chat.encode("utf-8")).hexdigest()[:16]
            folder, pattern = self.run_dir, r"senko-mcp-daemon-%s-[0-9a-f]{16}\.json" % tag
        try:
            names = sorted(os.listdir(folder))
        except OSError:
            return []
        return [os.path.join(folder, name) for name in names if re.fullmatch(pattern, name)]

    def state(self, chat=None):
        """The one state file of the place, read; None when there is none."""
        files = self.state_files(chat)
        self.assertLessEqual(len(files), 1, files)
        try:
            return json.loads(self.read(files[0])) if files else None
        except (OSError, ValueError):
            return None

    def hold_start_lock(self):
        descriptor = os.open(self.lock_file, os.O_WRONLY | os.O_CREAT, 0o600)
        fcntl.flock(descriptor, fcntl.LOCK_EX)
        self.held.append((descriptor, self.lock_file))
        return descriptor

    # -- files ------------------------------------------------------------------

    def write(self, path, text):
        os.makedirs(os.path.dirname(path), exist_ok=True)
        with open(path, "w", encoding="utf-8") as out:
            out.write(text)

    def read(self, path):
        with open(path, "r", encoding="utf-8") as source:
            return source.read()

    def put_store(self, servers):
        self.write(self.store, json.dumps({"mcpServers": servers}))

    def stored(self):
        return json.loads(self.read(self.store))["mcpServers"]

    def log_lines(self):
        if not os.path.exists(self.cli_log):
            return []
        return self.read(self.cli_log).splitlines()

    def born(self):
        if not os.path.exists(self.births):
            return []
        return [int(line) for line in self.read(self.births).split()]

    def dead_pid(self):
        child = subprocess.Popen([sys.executable, "-c", "pass"])
        child.wait()
        return child.pid

    # -- checks -------------------------------------------------------------------

    def assert_failure(self, done, code, error=None, server=None, prefix=None):
        self.assertEqual(done.code, 1, done.out + done.err)
        value = done.value()
        self.assertEqual(list(value), ["error", "code", "server"])
        self.assertEqual(value["code"], code)
        self.assertEqual(value["server"], server)
        if error is not None:
            self.assertEqual(value["error"], error)
        if prefix is not None:
            self.assertTrue(value["error"].startswith(prefix), value["error"])
        return value

    def assert_nothing_started(self):
        self.assertEqual(self.born(), [])

    def _stop_everything(self):
        self.let_go()
        if self.pretend is not None:
            self.pretend.close()
        for pid in self.born():
            if is_running(pid):
                try:
                    os.kill(pid, signal.SIGTERM)
                except OSError:
                    pass
        for pid in self.born():
            if not wait_gone(pid, 10):
                try:
                    os.kill(pid, signal.SIGKILL)
                except OSError:
                    pass
                wait_gone(pid, 3)


# ---------------------------------------------------------------------------
# N: the module's names
# ---------------------------------------------------------------------------

class NamesTests(FrontEndCase):

    def test_N1_importing_the_module_does_nothing(self):
        probe = ("import os, sys\n"
                 "sys.path.insert(0, %r)\n"
                 "before = set(os.listdir('.'))\n"
                 "import main\n"
                 "print(sorted(set(os.listdir('.')) - before))\n" % HERE)
        empty = os.path.join(self.root, "empty")
        os.makedirs(empty)
        done = subprocess.run([sys.executable, "-c", probe], cwd=empty,
                              capture_output=True, text=True, timeout=60)
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertEqual(done.stdout, "[]\n")
        self.assertEqual(done.stderr, "")

    def test_N2_constants_have_the_documented_values(self):
        self.assertEqual(cli.LOG_PATH, "/var/senko/mcp-servers/mcp-cli.log")
        self.assertEqual(cli.SHARED_DIR, "/tmp")
        self.assertEqual(cli.CHAT_DIR, "/var/senko/offloads")
        self.assertEqual(cli.CONN_TIMEOUT, 310.0)

    def test_N3_names_other_files_reach_for_exist(self):
        for name in ("main", "call_daemon", "maybe_start_daemon", "_read_daemon_state", "_fail"):
            self.assertTrue(callable(getattr(cli, name)), name)
        self.assertIs(cli.socket, socket)
        self.assertIs(cli.time, time)
        self.assertIs(cli.config, config)

    def test_N4_runs_as_a_script_from_any_folder(self):
        elsewhere = os.path.join(self.root, "elsewhere")
        os.makedirs(elsewhere)
        done = subprocess.run([sys.executable, os.path.join(HERE, "main.py"), "--help"],
                              cwd=elsewhere, capture_output=True, text=True, timeout=60)
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertIn("senko-mcp-cli", done.stdout)
        self.assertEqual(done.stderr, "")

    def test_N5_path_constants_are_read_when_used(self):
        # The runner sets them after the import; a command that fails must
        # write to the redirected log, and one that asks for the daemon must
        # look at the redirected files.
        self.serve_result({"servers": [], "count": 0})
        self.assertEqual(self.run_cli("list").code, 0)
        self.assertEqual(self.run_cli("nonsense").code, 1)
        self.assertEqual(len(self.log_lines()), 1)


# ---------------------------------------------------------------------------
# I: invocation and the flags every command shares
# ---------------------------------------------------------------------------

class InvocationTests(FrontEndCase):

    def assert_usage(self, done):
        self.assertEqual(done.code, 0, done.err)
        self.assertEqual(done.err, "")
        self.assertIn("Usage:", done.out)
        self.assertFalse(done.out.lstrip().startswith("{"))

    def test_I1_no_arguments_prints_usage_and_succeeds(self):
        self.assert_usage(self.run_cli())

    def test_I2_help_words_in_first_place_print_usage(self):
        for args in (["--help"], ["-h"], ["help"], ["help", "--pretty"],
                     ["--help", "list"], ["-h", "no", "such", "thing"]):
            with self.subTest(args=args):
                self.assert_usage(self.run_cli(*args))
        self.assertEqual(self.log_lines(), [])
        self.assert_nothing_started()

    def test_I3_help_after_pretty_prints_usage(self):
        usage = self.run_cli("--help").out
        for args in (["--pretty", "--help"], ["--pretty", "help"], ["--pretty", "-h"]):
            done = self.run_cli(*args)
            self.assertEqual((done.code, done.out, done.err), (0, usage, ""), args)

    def test_I3_help_words_elsewhere_are_ordinary_arguments(self):
        pretend = self.serve_result({"servers": [], "count": 0})
        done = self.run_cli("list", "--help")
        self.assertEqual(done.code, 0)
        self.assertEqual(pretend.requests(), [{"cmd": "list", "all": False}])

    def test_I4_pretty_is_taken_from_any_position(self):
        self.put_store({"one": {"url": "http://127.0.0.1:9/x"}})
        wanted = json.dumps({"name": "one", "config": {"url": "http://127.0.0.1:9/x"}}, indent=2) + "\n"
        for args in (["--pretty", "info", "one"], ["info", "--pretty", "one"],
                     ["info", "one", "--pretty"]):
            with self.subTest(args=args):
                done = self.run_cli(*args)
                self.assertEqual(done.code, 0, done.out)
                self.assertEqual(done.out, wanted)

    def test_I5_only_the_first_pretty_is_taken(self):
        done = self.run_cli("call", "srv", "tool", "--pretty", "--pretty")
        self.assert_failure(done, "PARSE_ERROR", "unexpected argument: --pretty", "srv")
        self.assertIn("\n  ", done.out)

    def test_I5_pretty_is_taken_even_where_a_value_was_expected(self):
        done = self.run_cli("add", "--name", "n", "--url", "u", "--note", "--pretty")
        self.assertEqual(done.code, 0, done.out)
        self.assertIn("\n  ", done.out)
        self.assertEqual(done.value(), {"added": "n", "config": {"enabled": True, "url": "u"}})

    def test_I6_pretty_with_no_command_prints_usage(self):
        done = self.run_cli("--pretty")
        self.assertEqual((done.code, done.err), (0, ""))
        self.assertEqual(done.out, self.run_cli("--help").out)

    def test_I7_unknown_subcommand(self):
        done = self.run_cli("frobnicate", "x")
        self.assert_failure(done, "PARSE_ERROR", "unknown subcommand: frobnicate")
        self.assertEqual(len(done.err.splitlines()), 1)
        self.assertIn("senko-mcp-cli --help", done.err)
        self.assertTrue(done.err.endswith("\n"))
        self.assert_nothing_started()

    def test_I7_command_words_are_exact(self):
        for word in ("LIST", "lis", "tool", "--list", "list=1", ""):
            with self.subTest(word=word):
                self.assert_failure(self.run_cli(word), "PARSE_ERROR",
                                    "unknown subcommand: %s" % word)

    def test_I7_unknown_word_that_is_not_utf8_still_gets_an_error_object(self):
        done = self.run_cli(b"\xff\xfe")
        # F3: the word is printed with JSON escapes, so the plain refusal goes out.
        self.assert_failure(done, "PARSE_ERROR", "unknown subcommand: \udcff\udcfe", None)
        self.assertIn("\\udcff", done.out)
        self.assertNotIn("Traceback", done.err)

    def test_I8_standard_input_is_not_read(self):
        self.put_store({"one": {"url": "http://127.0.0.1:9/x"}})
        with_input = self.run_cli("info", "one", feed=b'{"ignored": true}\n')
        without = self.run_cli("info", "one")
        self.assertEqual(with_input.out, without.out)
        self.assertEqual(with_input.code, 0)

    def test_I9_every_command_word_is_known(self):
        # None of the eleven words is refused as unknown. (What each does is
        # pinned elsewhere; here the daemon is pretended and the store empty.)
        self.serve_result({})
        for word in ("list", "tools", "refresh", "info", "ping", "call", "add",
                     "remove", "enable", "disable", "shutdown"):
            with self.subTest(word=word):
                done = self.run_cli(word)
                self.assertNotIn("unknown subcommand", done.out)
                self.assertEqual(done.err, "")


class IgnoredWordsTests(FrontEndCase):

    def test_I10_words_a_command_does_not_use_are_ignored(self):
        self.put_store({"one": {"url": "u"}})
        pretend = self.serve_result({})
        for args in (["list", "x", "--y", "z=1"], ["tools", "one", "two", "--three"],
                     ["refresh", "one", "two"], ["ping", "one", "--all"],
                     ["info", "one", "two", "--refresh"], ["disable", "one", "two"],
                     ["enable", "one", "--force"], ["shutdown", "now", "--hard"],
                     ["remove", "one", "two"]):
            with self.subTest(args=args):
                done = self.run_cli(*args)
                self.assertEqual((done.code, done.err), (0, ""), done.out)
        self.assertEqual([request["cmd"] for request in pretend.requests()],
                         ["list", "tools", "tools", "ping", "shutdown"])
        self.assertEqual(self.log_lines(), [])


# ---------------------------------------------------------------------------
# U: the usage text
# ---------------------------------------------------------------------------

class UsageTests(FrontEndCase):

    def usage(self):
        return self.run_cli("--help").out

    def test_U1_usage_names_every_command_and_option(self):
        text = self.usage()
        for word in ("list", "tools", "refresh", "info", "ping", "call", "add", "remove",
                     "enable", "disable", "shutdown", "--all", "--refresh", "--input",
                     "--name", "--url", "--header", "--command", "--args", "--env", "--note",
                     "--startup-timeout", "--oauth-client-id", "--oauth-client-secret",
                     "--oauth-auth-endpoint", "--oauth-token-endpoint", "--oauth-scopes",
                     "--oauth-redirect-uri", "--pretty", "--help", "-h"):
            self.assertIn(word, text, word)

    def test_U2_usage_names_the_program_and_its_files(self):
        text = self.usage()
        self.assertIn("senko-mcp-cli", text.splitlines()[0])
        self.assertIn("/var/senko/mcp-servers/servers.json", text)
        self.assertIn("/var/senko/mcp-servers/mcp-cli.log", text)
        self.assertIn("startupTimeoutSeconds", text)
        self.assertIn("900", text)
        self.assertIn("60", text)

    def test_U5_usage_says_that_refresh_reconnects(self):
        self.assertIn("reconnect", self.usage().lower())

    def test_U3_usage_cannot_be_taken_for_a_json_reply(self):
        text = self.usage()
        self.assertTrue(text.endswith("\n"))
        self.assertFalse(text.endswith("\n\n"))
        for line in text.splitlines():
            self.assertFalse(line.strip().startswith("{"), line)

    def test_U4_all_help_forms_print_the_same_text(self):
        text = self.usage()
        self.assertEqual(self.run_cli().out, text)
        self.assertEqual(self.run_cli("-h").out, text)
        self.assertEqual(self.run_cli("help").out, text)


# ---------------------------------------------------------------------------
# F: what is printed and how the command ends
# ---------------------------------------------------------------------------

class OutputTests(FrontEndCase):

    def test_F1_compact_output_is_one_line(self):
        done = self.run_cli("nonsense")
        self.assertEqual(
            done.out,
            '{"error": "unknown subcommand: nonsense", "code": "PARSE_ERROR", "server": null}\n')

    def test_F2_pretty_output_is_indented_by_two(self):
        done = self.run_cli("nonsense", "--pretty")
        self.assertEqual(
            done.out,
            '{\n  "error": "unknown subcommand: nonsense",\n  "code": "PARSE_ERROR",\n'
            '  "server": null\n}\n')
        self.assertEqual(done.code, 1)

    def test_F3_text_outside_ascii_is_printed_as_itself(self):
        result = {"server": "caf\u00e9", "tools": [{"name": "\u65e5\u672c\u8a9e"}], "count": 1}
        self.serve_result(result)
        compact = self.run_cli("tools", "caf\u00e9")
        self.assertEqual(compact.out, json.dumps(result, ensure_ascii=False) + "\n")
        pretty = self.run_cli("tools", "caf\u00e9", "--pretty")
        self.assertEqual(pretty.out, json.dumps(result, ensure_ascii=False, indent=2) + "\n")
        self.assertNotIn("\\u", compact.out)

    def test_F3_text_utf8_cannot_hold_is_printed_escaped(self):
        self.serve(lambda line, connection: b'{"ok": true, "result": {"text": "a\\ud800b"}}\n')
        done = self.run_cli("call", "srv", "t")
        self.assertEqual((done.code, done.err), (0, ""))
        self.assertEqual(done.out, '{"text": "a\\ud800b"}\n')

    def test_F4_success_ends_with_zero_and_a_quiet_error_stream(self):
        self.put_store({"one": {"command": "x"}})
        done = self.run_cli("info", "one")
        self.assertEqual((done.code, done.err), (0, ""))
        self.assertEqual(len(done.out.splitlines()), 1)

    def test_F5_failure_ends_with_one_and_a_quiet_error_stream(self):
        done = self.run_cli("info", "absent")
        self.assertEqual((done.code, done.err), (1, ""))
        self.assertEqual(len(done.out.splitlines()), 1)

    def test_F6_a_result_is_printed_as_received(self):
        odd = {"zeta": 1, "alpha": [1, 2.5, None, True, {"k": "v"}], "extra": {"b": 1, "a": 2}}
        self.serve_result(odd)
        done = self.run_cli("list")
        self.assertEqual(done.out, json.dumps(odd) + "\n")
        for value in ([1, 2], "text", 7, None):
            with self.subTest(value=value):
                self.pretend.answer = lambda line, connection, value=value: reply_ok(value)
                done = self.run_cli("ping", "x")
                self.assertEqual((done.code, done.out), (0, json.dumps(value) + "\n"))


    def test_F7_the_error_object_has_three_members_in_a_fixed_order(self):
        self.serve(lambda line, connection: reply_failed("why", "ODD", "from-reply"))
        for args in (["nonsense"], ["info", "absent"], ["call", "s"], ["tools", "s"], ["list"],
                     ["add", "--name", "n"]):
            with self.subTest(args=args):
                done = self.run_cli(*args)
                self.assertEqual(done.code, 1)
                self.assertEqual(list(done.value()), ["error", "code", "server"])
                self.assertIsInstance(done.value()["error"], str)
                self.assertIsInstance(done.value()["code"], str)


# ---------------------------------------------------------------------------
# Q: the commands the daemon serves
# ---------------------------------------------------------------------------

class DaemonCommandTests(FrontEndCase):

    def sent(self, *args, result=None):
        """Run one command against a pretended daemon; return the request."""
        if self.pretend is None:
            self.serve_result({} if result is None else result)
        before = len(self.pretend.lines)
        done = self.run_cli(*args)
        self.assertEqual(done.code, 0, done.out)
        requests = self.pretend.requests()[before:]
        self.assertEqual(len(requests), 1)
        return requests[0]

    def test_Q1_list_request(self):
        self.assertEqual(self.sent("list"), {"cmd": "list", "all": False})
        self.assertEqual(self.sent("list", "--all"), {"cmd": "list", "all": True})
        self.assertEqual(self.sent("list", "extra", "--all", "words"), {"cmd": "list", "all": True})

    def test_Q2_tools_request(self):
        self.assertEqual(self.sent("tools", "srv"), {"cmd": "tools", "server": "srv", "refresh": False})
        wanted = {"cmd": "tools", "server": "srv", "refresh": True}
        self.assertEqual(self.sent("tools", "srv", "--refresh"), wanted)
        self.assertEqual(self.sent("tools", "--refresh", "srv"), wanted)
        self.assertEqual(self.sent("tools", "srv", "ignored", "--refresh"), wanted)

    def test_Q2_only_the_first_refresh_word_is_taken(self):
        self.assertEqual(self.sent("tools", "--refresh", "--refresh", "srv"),
                         {"cmd": "tools", "server": "--refresh", "refresh": True})
        self.assertEqual(self.sent("refresh", "--refresh", "--refresh", "srv"),
                         {"cmd": "tools", "server": "--refresh", "refresh": True})

    def test_Q3_refresh_is_tools_with_refresh(self):
        wanted = {"cmd": "tools", "server": "srv", "refresh": True}
        self.assertEqual(self.sent("refresh", "srv"), wanted)
        self.assertEqual(self.sent("refresh", "srv", "--refresh"), wanted)

    def test_Q4_tools_and_refresh_need_a_server(self):
        self.serve_result({})
        for args, text in ((["tools"], "usage: tools <server> [--refresh]"),
                           (["tools", "--refresh"], "usage: tools <server> [--refresh]"),
                           (["tools", ""], "usage: tools <server> [--refresh]"),
                           (["refresh"], "usage: refresh <server>"),
                           (["refresh", ""], "usage: refresh <server>")):
            with self.subTest(args=args):
                self.assert_failure(self.run_cli(*args), "PARSE_ERROR", text)
        self.assertEqual(self.pretend.lines, [])

    def test_Q5_ping_request(self):
        self.assertEqual(self.sent("ping", "srv", "more"), {"cmd": "ping", "server": "srv"})
        self.assert_failure(self.run_cli("ping"), "PARSE_ERROR", "usage: ping <server>")
        self.assert_failure(self.run_cli("ping", ""), "PARSE_ERROR", "usage: ping <server>")
        self.assertEqual(len(self.pretend.lines), 1)

    def test_Q6_call_without_arguments_sends_an_empty_object(self):
        self.assertEqual(self.sent("call", "srv", "do"),
                         {"cmd": "call", "server": "srv", "tool": "do", "args": {}})

    def test_Q7_call_input_is_json(self):
        given = {"q": "x", "n": 3, "deep": {"a": [1, None]}, "word": "na\u00efve"}
        request = self.sent("call", "srv", "do", "--input", json.dumps(given))
        self.assertEqual(request, {"cmd": "call", "server": "srv", "tool": "do", "args": given})

    def test_Q8_call_pairs_are_strings_split_at_the_first_equals(self):
        request = self.sent("call", "srv", "do", "a=1", "b=x=y", "c=", "=v", "a=2")
        self.assertEqual(request["args"], {"a": "2", "b": "x=y", "c": "", "": "v"})

    def test_Q8_call_pairs_are_laid_over_the_input(self):
        request = self.sent("call", "srv", "do", "k=new", "--input", '{"k": 1, "kept": [2]}', "more=3")
        self.assertEqual(request["args"], {"k": "new", "kept": [2], "more": "3"})

    def test_Q9_call_input_without_a_value_or_empty_means_no_input(self):
        self.assertEqual(self.sent("call", "srv", "do", "--input")["args"], {})
        self.assertEqual(self.sent("call", "srv", "do", "--input", "")["args"], {})
        self.assertEqual(self.sent("call", "srv", "do", "a=1", "--input")["args"], {"a": "1"})

    def test_Q10_call_input_that_is_not_an_object_is_refused(self):
        self.serve_result({})
        for given in ("[1, 2]", '"text"', "null", "5", "true"):
            for extra in ([], ["a=1"]):
                with self.subTest(given=given, extra=extra):
                    done = self.run_cli("call", "srv", "do", "--input", given, *extra)
                    self.assert_failure(done, "PARSE_ERROR", "--input must be a JSON object", "srv")
        self.assertEqual(self.pretend.lines, [])

    def test_Q11_call_input_that_is_not_json(self):
        self.serve_result({})
        done = self.run_cli("call", "srv", "do", "--input", "{not json")
        self.assert_failure(done, "PARSE_ERROR", server="srv", prefix="invalid --input JSON: ")
        self.assertEqual(self.pretend.lines, [])

    def test_Q12_call_refuses_a_word_without_equals(self):
        self.serve_result({})
        self.assert_failure(self.run_cli("call", "srv", "do", "a=1", "stray", "b=2"),
                            "PARSE_ERROR", "unexpected argument: stray", "srv")
        self.assert_failure(self.run_cli("call", "srv", "do", "--input", "{}", "--input", "{}"),
                            "PARSE_ERROR", "unexpected argument: --input", "srv")
        self.assert_failure(self.run_cli("call", "srv", "do", "--unknown"),
                            "PARSE_ERROR", "unexpected argument: --unknown", "srv")
        self.assertEqual(self.pretend.lines, [])

    def test_Q12_the_stray_word_stays_out_of_the_log(self):
        self.serve_result({})
        word = "sk-live-5ecr3t-without-equals"
        done = self.run_cli("call", "srv", "do", word)
        self.assert_failure(done, "PARSE_ERROR", "unexpected argument: " + word, "srv")
        log = "\n".join(self.log_lines())
        self.assertNotIn(word, log)
        self.assertIn("ERROR [PARSE_ERROR] unexpected argument (server=srv)", log)

    def test_Q13_call_needs_a_server_and_a_tool(self):
        self.serve_result({})
        text = "usage: call <server> <tool> [--input '{}'] [key=value ...]"
        for args in (["call"], ["call", "srv"]):
            with self.subTest(args=args):
                self.assert_failure(self.run_cli(*args), "PARSE_ERROR", text)
        self.assertEqual(self.pretend.lines, [])

    def test_Q14_call_takes_its_first_two_words_as_server_and_tool(self):
        self.serve_result({})
        done = self.run_cli("call", "--input", "{}", "srv", "do")
        self.assert_failure(done, "PARSE_ERROR", "unexpected argument: srv", "--input")
        request = self.sent("call", "", "")
        self.assertEqual(request, {"cmd": "call", "server": "", "tool": "", "args": {}})

    def test_Q15_call_option_joined_with_equals_is_a_pair(self):
        request = self.sent("call", "srv", "do", '--input={"a": 1}')
        self.assertEqual(request["args"], {"--input": '{"a": 1}'})

    def test_Q16_names_are_sent_as_given(self):
        request = self.sent("call", "my srv", "outil \u00e9t\u00e9", "cl\u00e9=valeur \u2603")
        self.assertEqual(request, {"cmd": "call", "server": "my srv", "tool": "outil \u00e9t\u00e9",
                                   "args": {"cl\u00e9": "valeur \u2603"}})

    def test_Q17_a_failure_reply_becomes_the_error_object(self):
        self.serve(lambda line, connection: reply_failed("server 'srv' not found", "NOT_FOUND", "other"))
        self.assert_failure(self.run_cli("tools", "srv"), "NOT_FOUND", "server 'srv' not found", "srv")
        self.assert_failure(self.run_cli("call", "srv", "t"), "NOT_FOUND", "server 'srv' not found", "srv")
        self.assert_failure(self.run_cli("ping", "srv"), "NOT_FOUND", "server 'srv' not found", "srv")
        self.assert_failure(self.run_cli("list"), "NOT_FOUND", "server 'srv' not found", None)

    def test_Q17_a_failure_reply_without_a_server_member(self):
        self.serve(lambda line, connection: b'{"ok": false, "error": "invalid JSON", "code": "PARSE_ERROR"}\n')
        self.assert_failure(self.run_cli("ping", "srv"), "PARSE_ERROR", "invalid JSON", "srv")

    def test_Q18_a_failure_reply_with_members_missing(self):
        self.serve(lambda line, connection: b'{"ok": false}\n')
        self.assert_failure(self.run_cli("ping", "srv"), "MCP_ERROR", "daemon error", "srv")
        self.pretend.answer = lambda line, connection: b'{"result": {"x": 1}}\n'
        self.assert_failure(self.run_cli("list"), "MCP_ERROR", "daemon error", None)

    def test_Q19_a_success_reply_without_a_result_prints_null(self):
        self.serve(lambda line, connection: b'{"ok": true}\n')
        done = self.run_cli("list")
        self.assertEqual((done.code, done.out), (0, "null\n"))

    def test_Q20_shutdown_asks_a_live_daemon(self):
        pretend = self.serve_result({"shutdown": True})
        done = self.run_cli("shutdown", "ignored")
        self.assertEqual((done.code, done.out), (0, '{"shutdown": true}\n'))
        self.assertEqual(pretend.requests(), [{"cmd": "shutdown"}])

    def test_Q20_shutdown_prints_what_the_daemon_answered(self):
        self.serve_result({"shutdown": True, "more": 1})
        self.assertEqual(self.run_cli("shutdown").value(), {"shutdown": True, "more": 1})
        self.pretend.answer = lambda line, connection: b'{"ok": true}\n'
        self.assertEqual(self.run_cli("shutdown").value(), {"shutdown": True})

    def test_Q21_shutdown_failure(self):
        self.serve(lambda line, connection: reply_failed("no", "ODD"))
        self.assert_failure(self.run_cli("shutdown"), "ODD", "no", None)
        self.pretend.answer = lambda line, connection: b'{"ok": false}\n'
        self.assert_failure(self.run_cli("shutdown"), "MCP_ERROR", "shutdown failed", None)

    def test_Q22_shutdown_without_a_daemon_reports_and_starts_nothing(self):
        done = self.run_cli("shutdown")
        self.assertEqual((done.code, done.out), (0, '{"shutdown": false, "running": false}\n'))
        self.assert_nothing_started()
        self.assertEqual(self.log_lines(), [])

    def test_Q22_shutdown_leaves_a_stale_state_file_alone(self):
        path = self.announce(unused_port(), key="left-behind")
        self.let_go()  # its daemon is gone; the file stays
        done = self.run_cli("shutdown", "--pretty")
        self.assertEqual(done.value(), {"shutdown": False, "running": False})
        self.assertTrue(os.path.exists(path))
        self.assert_nothing_started()

    def test_Q23_shutdown_does_not_try_twice(self):
        # A daemon of this machine whose port refuses: one attempt, reported.
        self.announce(unused_port())
        done = self.run_cli("shutdown")
        self.assert_failure(done, "NO_DAEMON", "daemon connection refused", None)
        self.assert_nothing_started()

    def test_Q24_argument_mistakes_never_reach_or_start_a_daemon(self):
        for args in (["tools"], ["ping"], ["call", "x"], ["call", "s", "t", "stray"],
                     ["call", "s", "t", "--input", "{"]):
            with self.subTest(args=args):
                self.assertEqual(self.run_cli(*args).code, 1)
        self.assert_nothing_started()
        self.assertEqual(self.state_files(), [])


# ---------------------------------------------------------------------------
# K: the conversation with the daemon
# ---------------------------------------------------------------------------

class WireTests(FrontEndCase):

    def test_K1_a_state_file_that_is_not_usable_is_no_daemon(self):
        pretend = PretendDaemon(lambda line, connection: reply_ok({"servers": [], "count": 0}))
        self.pretend = pretend
        blocked = os.path.join(self.root, "blocker")
        self.write(blocked, "x")
        for content in ("", "abc", '{"port": "12", "key": "k"}', '{"port": 0, "key": "k"}',
                        '{"port": true, "key": "k"}', '{"port": %d, "key": ""}' % pretend.port,
                        '{"port": %d}' % pretend.port, "[1]"):
            with self.subTest(content=content):
                path = self.announce(pretend.port)
                self.write(path, content)  # held, but not usable
                # A daemon that cannot start (its log folder is a file) keeps the run short.
                done = self.run_cli("list", plan={"daemon_log": os.path.join(blocked, "log")})
                self.assert_failure(done, "NO_DAEMON")
                self.assertEqual(pretend.lines, [])

    def test_K1_the_state_file_names_port_and_key(self):
        pretend = self.serve_result({"servers": [], "count": 0})
        self.announce(pretend.port, key="the-key", pid=12345)
        self.assertEqual(self.run_cli("list").code, 0)
        self.assertEqual(json.loads(pretend.lines[-1])["key"], "the-key")



    def test_K3_one_request_line_per_connection(self):
        pretend = self.serve_result({})
        self.run_cli("call", "srv", "do", "a=1")
        self.assertEqual(len(pretend.lines), 1)
        raw = pretend.lines[0]
        self.assertTrue(raw.endswith(b"\n"))
        self.assertEqual(raw.count(b"\n"), 1)
        self.assertEqual(json.loads(raw.decode("utf-8")),
                         {"cmd": "call", "server": "srv", "tool": "do", "args": {"a": "1"},
                          "key": TEST_KEY, "chat": None})

    def test_K4_reply_may_come_in_pieces(self):
        def slow(line, connection):
            whole = reply_ok({"big": "x" * 200000, "tail": "\u00e9"})
            for at in range(0, len(whole), 50000):
                connection.sendall(whole[at:at + 50000])
                time.sleep(0.02)
            return None
        self.serve(slow)
        done = self.run_cli("list")
        self.assertEqual(done.code, 0)
        self.assertEqual(done.value(), {"big": "x" * 200000, "tail": "\u00e9"})

    def test_K4_only_the_first_line_of_a_reply_counts(self):
        self.serve(lambda line, connection: reply_ok({"first": 1}) + b"this is not json\n")
        self.assertEqual(self.run_cli("list").value(), {"first": 1})

    def test_K4_reply_that_ends_without_a_line_feed(self):
        self.serve(lambda line, connection: b'{"ok": true, "result": {"cut": false}}')
        self.assertEqual(self.run_cli("list").value(), {"cut": False})

    def test_K5_a_call_lost_after_its_tool_was_handed_over(self):
        pretend = self.serve(lambda line, connection: HANDED)
        done = self.run_cli("call", "srv", "do")
        self.assert_failure(done, "RESPONSE_LOST", LOST_TEXT, "srv")
        self.assertEqual(len(pretend.lines), 1)

    def test_K5_a_request_lost_before_anything_ran_is_sent_once_more(self):
        answers = [None, reply_ok({"second": True})]
        pretend = self.serve(lambda line, connection: answers.pop(0))
        done = self.run_cli("call", "srv", "do")
        self.assertEqual((done.code, done.out), (0, '{"second": true}\n'))
        self.assertEqual(len(pretend.lines), 2)
        pretend.answer = lambda line, connection: None
        for args in (["call", "srv", "do"], ["list"]):
            before = len(pretend.lines)
            done = self.run_cli(*args)
            self.assert_failure(done, "NO_DAEMON", UNSERVED_TEXT, "srv" if args[0] == "call" else None)
            self.assertEqual(len(pretend.lines), before + 2)

    def test_K5_reply_of_blank_space_only(self):
        pretend = self.serve(lambda line, connection: handed_then(b"  \n"))
        self.assert_failure(self.run_cli("call", "srv", "do"), "RESPONSE_LOST", LOST_TEXT, "srv")
        self.assertEqual(len(pretend.lines), 1)

    def test_K12_a_stopping_daemon_is_left_for_a_fresh_one(self):
        fresh = PretendDaemon(lambda line, connection: reply_ok({"from": "the fresh one"}))
        self.addCleanup(fresh.close)

        def stopping(line, connection):
            self.announce(fresh.port)  # the stopping daemon's state file is gone; a new one is up
            return reply_failed("MCP daemon is stopping", "SHUTDOWN", "srv")

        old = self.serve(stopping)
        done = self.run_cli("call", "srv", "do")
        self.assertEqual((done.code, done.out), (0, '{"from": "the fresh one"}\n'))
        self.assertEqual((len(old.lines), len(fresh.lines)), (1, 1))

    def test_K6_a_state_file_left_by_a_dropped_daemon_gets_a_new_daemon(self):
        old = self.announce(unused_port())
        self.let_go()  # the daemon was dropped with its machine
        done = self.run_cli("ping", "srv")
        self.assert_failure(done, "NOT_FOUND", "server 'srv' not found", "srv")
        self.assertEqual(len(self.born()), 1)
        self.assertFalse(os.path.exists(old))  # swept: nothing listens on its port
        self.assertEqual(self.state()["pid"], self.born()[0])
        self.run_cli("shutdown")
        self.assertTrue(wait_gone(self.born()[0]))

    def test_K9_lost_replies_are_not_asked_for_again(self):
        pretend = self.serve(lambda line, connection: HANDED)
        self.assert_failure(self.run_cli("call", "s", "t"), "RESPONSE_LOST", LOST_TEXT, "s")
        self.assertEqual(len(pretend.lines), 1)

    def test_K8_connection_reset_after_the_tool_was_handed_over(self):
        def slam(line, connection):
            connection.sendall(HANDED)
            time.sleep(0.2)
            connection.setsockopt(socket.SOL_SOCKET, socket.SO_LINGER, struct.pack("ii", 1, 0))
            return None
        pretend = self.serve(slam)
        done = self.run_cli("call", "srv", "do")
        self.assert_failure(done, "RESPONSE_LOST", server="srv")
        self.assertEqual(len(pretend.lines), 1)

    def test_K10_reply_that_is_not_json(self):
        self.serve(lambda line, connection: b"<html>\n")
        self.assert_failure(self.run_cli("call", "srv", "t"), "RESPONSE_LOST", GARBLED_TEXT, "srv")
        self.serve(lambda line, connection: b"\xff\xfe\n")
        self.assert_failure(self.run_cli("ping", "srv"), "RESPONSE_LOST", GARBLED_TEXT, "srv")

    def test_K10_reply_that_is_not_an_object(self):
        for reply in (b"[1, 2]\n", b"null\n", b'"text"\n'):
            self.serve(lambda line, connection, reply=reply: reply)
            self.assert_failure(self.run_cli("ping", "srv"), "RESPONSE_LOST", GARBLED_TEXT, "srv")
        self.serve(lambda line, connection: b"[1]\n")
        self.assert_failure(self.run_cli("shutdown"), "RESPONSE_LOST", GARBLED_TEXT, None)


class Line:
    """Stands in for a socket; scripted, and it writes down what was done."""

    def __init__(self, journal, script):
        self.journal = journal
        self.script = script

    def settimeout(self, seconds):
        self.journal.append(("settimeout", seconds))

    def connect(self, address):
        self.journal.append(("connect", address))
        if "connect" in self.script:
            raise self.script["connect"]

    def sendall(self, data):
        self.journal.append(("sendall", bytes(data)))
        if "sendall" in self.script:
            raise self.script["sendall"]

    def recv(self, size):
        self.journal.append(("recv", size))
        step = self.script["recv"].pop(0) if self.script.get("recv") else b""
        if isinstance(step, BaseException):
            raise step
        return step

    def close(self):
        self.journal.append(("close",))


class InProcessTests(FrontEndCase):
    """Cases that need a hand inside the process: the socket is replaced."""

    def setUp(self):
        super().setUp()
        for target, name, value in (
                (cli, "LOG_PATH", self.cli_log), (cli, "SHARED_DIR", self.run_dir),
                (cli, "CHAT_DIR", self.chat_dir),
                (config, "CONFIG_DIR", self.store_dir), (config, "CONFIG_PATH", self.store)):
            patcher = patch.object(target, name, value)
            patcher.start()
            self.addCleanup(patcher.stop)
        chatless = patch.dict(os.environ)
        chatless.start()
        self.addCleanup(chatless.stop)
        os.environ.pop("SENKO_CHAT_SESSION_ID", None)
        self.journal = []
        self.made = []

    def here(self, *args, script=None):
        """Run main() in this process; return (exit status, parsed stdout)."""
        scripts = list(script) if isinstance(script, list) else [script or {}]

        def make(*positional, **named):
            self.made.append((positional, named))
            return Line(self.journal, scripts.pop(0) if len(scripts) > 1 else scripts[0])

        out, err = io.StringIO(), io.StringIO()
        status = 0
        with patch.object(sys, "argv", ["main.py", *args]), \
                patch.object(cli.socket, "socket", side_effect=make), \
                contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            try:
                cli.main()
            except SystemExit as stop:
                status = 0 if stop.code is None else stop.code
        self.assertEqual(err.getvalue(), "")
        return status, json.loads(out.getvalue())

    def did(self, what):
        return [entry for entry in self.journal if entry[0] == what]

    def test_K2_socket_is_made_and_used_in_the_agreed_way(self):
        self.announce(4321)
        status, value = self.here("list", script={"recv": [reply_ok({"n": 1})]})
        self.assertEqual((status, value), (0, {"n": 1}))
        self.assertEqual(self.made, [((socket.AF_INET, socket.SOCK_STREAM), {})])
        names = [entry[0] for entry in self.journal]
        self.assertEqual(set(names), {"settimeout", "connect", "sendall", "recv", "close"})
        self.assertLess(names.index("settimeout"), names.index("connect"))
        self.assertLess(names.index("connect"), names.index("sendall"))
        self.assertEqual(self.did("connect"), [("connect", ("127.0.0.1", 4321))])
        self.assertEqual(names[-1], "close")

    def test_K2_time_limit_is_310_seconds(self):
        self.announce(4321)
        for args in (["list"], ["tools", "s"], ["ping", "s"], ["call", "s", "t"]):
            self.journal.clear()
            self.here(*args, script={"recv": [reply_ok({})]})
            self.assertEqual(self.did("settimeout"), [("settimeout", 310.0)], args)

    def test_K2_time_limit_for_shutdown_is_10_seconds(self):
        self.announce(4321)
        status, value = self.here("shutdown", script={"recv": [reply_ok({"shutdown": True})]})
        self.assertEqual((status, value), (0, {"shutdown": True}))
        self.assertEqual(self.did("settimeout"), [("settimeout", 10)])

    def test_K3_request_bytes(self):
        self.announce(4321)
        self.here("call", "s", "t", "k=\u00e9", script={"recv": [reply_ok({})]})
        sent = b"".join(entry[1] for entry in self.did("sendall"))
        self.assertTrue(sent.endswith(b"\n"))
        self.assertEqual(sent.count(b"\n"), 1)
        self.assertEqual(json.loads(sent.decode("utf-8")),
                         {"cmd": "call", "server": "s", "tool": "t", "args": {"k": "\u00e9"},
                          "key": TEST_KEY, "chat": None})

    def test_K7_time_out_while_waiting_for_the_reply(self):
        self.announce(4321)
        status, value = self.here("call", "s", "t", script={"recv": [HANDED, socket.timeout("timed out")]})
        self.assertEqual(status, 1)
        self.assertEqual(value, {"error": CALL_TIMED_OUT, "code": "TIMEOUT", "server": "s"})
        status, value = self.here("call", "s", "t", script={"recv": [socket.timeout("timed out")]})
        self.assertEqual(value, {"error": CALL_NOT_RUN, "code": "TIMEOUT", "server": "s"})
        status, value = self.here("tools", "s", script={"recv": [socket.timeout("timed out")]})
        self.assertEqual(value, {"error": "daemon request timed out", "code": "TIMEOUT", "server": "s"})
        status, value = self.here("call", "s", "t", script={"connect": socket.timeout("timed out")})
        self.assertEqual(value, {"error": CALL_NOT_RUN, "code": "TIMEOUT", "server": "s"})
        self.assertEqual(len(self.made), 4)  # one socket per command, no second try
        self.assertEqual(self.journal[-1], ("close",))

    def test_K4_a_16_mib_reply_in_small_pieces_is_read_in_linear_time(self):
        self.announce(4321)
        text = "x" * (16 * 1024 * 1024)
        reply = reply_ok({"t": text})
        pieces = [reply[at:at + 1024] for at in range(0, len(reply), 1024)]
        began = time.monotonic()
        status, value = self.here("list", script={"recv": pieces})
        took = time.monotonic() - began
        self.assertEqual(status, 0)
        self.assertEqual(len(value["t"]), len(text))
        self.assertLess(took, 3.0)  # read linearly it takes a fraction of a second; copied per piece, seconds

    def test_K7_the_go_ahead_follows_the_handed_line(self):
        self.announce(4321)
        status, value = self.here("call", "s", "t", script={"recv": [HANDED, reply_ok({"r": 1})]})
        self.assertEqual((status, value), (0, {"r": 1}))
        sent = [entry[1] for entry in self.did("sendall")]
        self.assertEqual(len(sent), 2)
        self.assertEqual(sent[1], b'{"go": true}\n')

    def test_K7_time_out_while_connecting(self):
        self.announce(4321)
        status, value = self.here("list", script={"connect": socket.timeout("timed out")})
        self.assertEqual(value, {"error": "daemon request timed out", "code": "TIMEOUT", "server": None})
        self.assertEqual(len(self.made), 1)

    def test_K7_time_out_of_shutdown(self):
        self.announce(4321)
        status, value = self.here("shutdown", script={"recv": [socket.timeout("timed out")]})
        self.assertEqual((status, value["code"], value["error"]), (1, "TIMEOUT", "daemon request timed out"))

    def test_K8_other_failure_before_the_connection_stands(self):
        self.announce(4321)
        with patch.object(cli.time, "sleep") as pause:
            status, value = self.here("ping", "s", script={"connect": OSError("no route today")})
        self.assertEqual(value, {"error": "no route today", "code": "NO_DAEMON", "server": "s"})
        self.assertEqual(len(self.made), 2)
        self.assertEqual([call.args for call in pause.call_args_list], [(0.5,)])

    def test_K6_second_try_reaches_a_daemon_that_was_late(self):
        self.announce(4321)
        with patch.object(cli.time, "sleep") as pause:
            status, value = self.here("call", "s", "t", script=[
                {"connect": ConnectionRefusedError(61, "refused")},
                {"recv": [reply_ok({"late": True})]}])
        self.assertEqual((status, value), (0, {"late": True}))
        self.assertEqual([call.args for call in pause.call_args_list], [(0.5,)])
        self.assertEqual(len(self.made), 2)
        self.assertEqual(len(self.did("sendall")), 1)

    def test_K6_a_second_refusal_is_final(self):
        self.announce(4321)
        with patch.object(cli.time, "sleep") as pause:
            status, value = self.here("call", "s", "t", script={"connect": ConnectionRefusedError(61, "x")})
        self.assertEqual(value, {"error": "daemon connection refused", "code": "NO_DAEMON", "server": "s"})
        self.assertEqual(len(self.made), 2)
        self.assertEqual(pause.call_count, 1)
        self.assertEqual(self.did("sendall"), [])

    def test_S3_a_loser_never_removes_a_state_file(self):
        path = self.announce(1, key="left-behind")
        self.let_go()
        self.hold_start_lock()
        with patch.object(cli, "_START_LIMIT_SECONDS", 0.3):
            cli.maybe_start_daemon()
        self.assertTrue(os.path.exists(path))

    def test_S8_a_state_file_no_process_here_holds_is_not_taken_for_the_new_daemon(self):
        self.announce(1, key="left-behind")
        self.let_go()
        self.hold_start_lock()  # someone else is starting one
        with patch.object(cli, "_START_LIMIT_SECONDS", 0.3):
            began = time.monotonic()
            self.assertIs(cli._wait_for_daemon(), False)
        self.assertGreaterEqual(time.monotonic() - began, 0.25)

    def test_S7_a_winner_that_fails_still_lets_go_of_its_lock(self):
        with patch.object(cli.os, "fork", side_effect=OSError(11, "Resource temporarily unavailable")):
            status, value = self.here("list")
        self.assertEqual(status, 1)
        self.assertEqual(value["code"], "MCP_ERROR")
        descriptor = os.open(self.lock_file, os.O_RDONLY)
        try:
            fcntl.flock(descriptor, fcntl.LOCK_EX | fcntl.LOCK_NB)  # free again
        finally:
            os.close(descriptor)

    def test_S8_the_wait_does_not_follow_the_wall_clock(self):
        self.hold_start_lock()
        steps = iter(range(0, 10 ** 9, 1000))
        with patch.object(cli, "_START_LIMIT_SECONDS", 0.3), \
                patch.object(cli.time, "time", side_effect=lambda: float(next(steps))):
            began = time.monotonic()
            self.assertIs(cli._wait_for_daemon(), False)
        self.assertGreaterEqual(time.monotonic() - began, 0.25)

    def test_S11_a_daemon_process_that_failed_ends_with_status_1(self):
        ended = []

        def leave(status):
            ended.append(status)
            raise SystemExit(status)

        for trouble, status in ((RuntimeError("no log"), 1), (None, 0)):
            ended.clear()
            serve = (patch.object(cli, "_serve_as_daemon", side_effect=trouble) if trouble
                     else patch.object(cli, "_serve_as_daemon", return_value=None))
            with patch.object(cli.os, "fork", return_value=0), \
                    patch.object(cli.os, "_exit", side_effect=leave), serve:
                with self.assertRaises(SystemExit):
                    cli._fork_daemon()
            self.assertEqual(ended, [status])

    def test_K8_other_failure_once_connected(self):
        self.announce(4321)
        with patch.object(cli.time, "sleep"):
            for script in ({"sendall": BrokenPipeError("pipe went away")},
                           {"recv": [ConnectionResetError("reset by the other side")]},
                           {"sendall": ConnectionRefusedError("refused late")}):
                self.made.clear()
                status, value = self.here("call", "s", "t", script=script)
                self.assertEqual((status, value["code"], value["server"]), (1, "NO_DAEMON", "s"))
                self.assertEqual(len(self.made), 2)  # nothing was handed over: one more try
            self.made.clear()
            status, value = self.here("call", "s", "t", script={
                "recv": [HANDED, ConnectionResetError("reset by the other side")]})
            self.assertEqual((status, value["code"]), (1, "RESPONSE_LOST"))
            self.assertEqual(len(self.made), 1)

    def test_K8_refusal_text_does_not_depend_on_the_system(self):
        self.announce(4321)
        with patch.object(cli.time, "sleep"):
            status, value = self.here("list", script={"connect": ConnectionRefusedError(61, "whatever")})
        self.assertEqual(value, {"error": "daemon connection refused", "code": "NO_DAEMON", "server": None})

    def test_K5_empty_reply_through_the_replaced_socket(self):
        self.announce(4321)
        status, value = self.here("call", "s", "t", script={"recv": [HANDED, b""]})
        self.assertEqual(value, {"error": LOST_TEXT, "code": "RESPONSE_LOST", "server": "s"})
        self.assertEqual(len(self.did("sendall")), 2)  # the request, then the go-ahead

    def test_N3_call_daemon_reports_through_the_module_level_failure_function(self):
        self.announce(4321)
        seen = []

        def stop(*positional, **named):
            seen.append((positional, named))
            raise MCPError(positional[1], positional[0])

        def make(*positional):
            return Line(self.journal, {"recv": [HANDED, b""]})

        with patch.object(cli, "maybe_start_daemon") as starter, \
                patch.object(cli, "_read_daemon_state", return_value=(1234, "k")), \
                patch.object(cli.socket, "socket", side_effect=make), \
                patch.object(cli, "_fail", side_effect=stop):
            with self.assertRaises(MCPError) as raised:
                cli.call_daemon({"cmd": "call", "server": "example", "tool": "t"}, False)
        self.assertEqual(raised.exception.code, "RESPONSE_LOST")
        self.assertEqual(starter.call_count, 1)
        self.assertEqual(seen[0][0][:2], (LOST_TEXT, "RESPONSE_LOST"))
        self.assertEqual(seen[0][1], {})
        self.assertEqual(self.did("connect"), [("connect", ("127.0.0.1", 1234))])

    def test_N3_call_daemon_returns_the_result(self):
        with patch.object(cli, "maybe_start_daemon"), \
                patch.object(cli, "_read_daemon_state", return_value=(1234, "k")), \
                patch.object(cli.socket, "socket",
                             side_effect=lambda *a: Line(self.journal, {"recv": [reply_ok({"r": 1})]})):
            self.assertEqual(cli.call_daemon({"cmd": "list", "all": False}, False), {"r": 1})

    def test_E1_an_mcp_error_inside_a_command_keeps_its_code_and_text(self):
        with patch.object(config, "get_server", side_effect=MCPError("ODD_CODE", "odd text")):
            status, value = self.here("info", "x")
        self.assertEqual(status, 1)
        self.assertEqual(value, {"error": "odd text", "code": "ODD_CODE", "server": None})

    def test_E2_any_other_exception_is_an_internal_error(self):
        with patch.object(config, "get_server", side_effect=RuntimeError("went wrong")):
            status, value = self.here("info", "x")
        self.assertEqual(status, 1)
        self.assertEqual(value, {"error": "internal error: went wrong", "code": "MCP_ERROR", "server": None})
        lines = self.log_lines()
        self.assertEqual(len(lines), 2)
        self.assertIn("UNEXPECTED", lines[0])
        self.assertIn("RuntimeError", lines[0])
        self.assertIn("went wrong", lines[0])
        self.assertRegex(lines[1], r"ERROR \[MCP_ERROR\] internal error: went wrong")


# ---------------------------------------------------------------------------
# M: commands answered from the store alone
# ---------------------------------------------------------------------------

class StoreCommandTests(FrontEndCase):

    def test_M1_info_prints_the_entry_as_stored(self):
        entry = {"command": "npx", "args": ["-y", "pkg"], "unknownField": {"a": 1}, "enabled": False}
        self.put_store({"one": entry, "odd": 7})
        done = self.run_cli("info", "one", "ignored")
        self.assertEqual(done.out, json.dumps({"name": "one", "config": entry}) + "\n")
        self.assertEqual(self.run_cli("info", "odd").value(), {"name": "odd", "config": 7})

    def test_M1_info_prints_entries_that_are_empty_or_zero(self):
        self.put_store({"empty": {}, "zero": 0, "no": False})
        self.assertEqual(self.run_cli("info", "empty").value(), {"name": "empty", "config": {}})
        self.assertEqual(self.run_cli("info", "zero").value(), {"name": "zero", "config": 0})
        self.assertEqual(self.run_cli("info", "no").value(), {"name": "no", "config": False})

    def test_M2_info_failures(self):
        self.put_store({"one": {"url": "http://127.0.0.1:9/"}})
        self.assert_failure(self.run_cli("info"), "PARSE_ERROR", "usage: info <server>")
        self.assert_failure(self.run_cli("info", ""), "PARSE_ERROR", "usage: info <server>")
        self.assert_failure(self.run_cli("info", "two"), "NOT_FOUND", "server not found: two", "two")

    def test_M3_remove(self):
        self.put_store({"one": {"url": "u1"}, "two": {"command": "c", "extra": [1]}})
        done = self.run_cli("remove", "one", "ignored")
        self.assertEqual((done.code, done.out), (0, '{"removed": "one"}\n'))
        self.assertEqual(self.stored(), {"two": {"command": "c", "extra": [1]}})

    def test_M3_remove_failures(self):
        self.put_store({"one": {"url": "u1"}})
        self.assert_failure(self.run_cli("remove"), "PARSE_ERROR", "usage: remove <server>")
        self.assert_failure(self.run_cli("remove", "two"), "NOT_FOUND", "server not found: two", "two")
        self.assertEqual(self.stored(), {"one": {"url": "u1"}})

    def test_M4_enable_and_disable(self):
        self.put_store({"one": {"url": "u1", "keep": "me"}})
        done = self.run_cli("disable", "one")
        self.assertEqual((done.code, done.out), (0, '{"server": "one", "enabled": false}\n'))
        self.assertEqual(self.stored(), {"one": {"url": "u1", "keep": "me", "enabled": False}})
        done = self.run_cli("enable", "one", "ignored")
        self.assertEqual((done.code, done.out), (0, '{"server": "one", "enabled": true}\n'))
        self.assertEqual(self.stored(), {"one": {"url": "u1", "keep": "me", "enabled": True}})

    def test_M4_enable_and_disable_failures(self):
        self.put_store({"one": {"url": "u1"}})
        self.assert_failure(self.run_cli("enable"), "PARSE_ERROR", "usage: enable <server>")
        self.assert_failure(self.run_cli("disable"), "PARSE_ERROR", "usage: disable <server>")
        self.assert_failure(self.run_cli("enable", "two"), "NOT_FOUND", "server not found: two", "two")
        self.assert_failure(self.run_cli("disable", "two"), "NOT_FOUND", "server not found: two", "two")

    def test_M5_store_commands_neither_start_nor_tell_a_daemon(self):
        pretend = self.serve_result({})
        self.put_store({"one": {"url": "u1"}})
        for args in (["info", "one"], ["disable", "one"], ["enable", "one"],
                     ["add", "--name", "two", "--url", "http://127.0.0.1:9/"], ["remove", "one"]):
            self.assertEqual(self.run_cli(*args).code, 0, args)
        self.assertEqual(pretend.lines, [])
        pretend.close()
        self.let_go()
        for path in self.state_files():
            os.remove(path)
        for args in (["info", "two"], ["disable", "two"], ["enable", "two"],
                     ["add", "--name", "one", "--command", "c"], ["remove", "two"]):
            self.assertEqual(self.run_cli(*args).code, 0, args)
        self.assert_nothing_started()
        self.assertEqual(self.state_files(), [])

    def test_M6_switching_an_entry_that_is_not_an_object(self):
        self.put_store({"odd": 7, "list": [1], "text": "x"})
        before = self.read(self.store)
        for name in ("odd", "list", "text"):
            for command in ("enable", "disable"):
                done = self.run_cli(command, name)
                self.assert_failure(done, "PARSE_ERROR",
                                    "server entry is not an object: %s" % name, name)
        self.assertEqual(self.read(self.store), before)

    def test_M7_a_damaged_store_reads_as_no_servers_and_is_left_alone(self):
        self.write(self.store, "{ this is not json")
        self.assert_failure(self.run_cli("info", "one"), "NOT_FOUND", "server not found: one", "one")
        self.assert_failure(self.run_cli("remove", "one"), "NOT_FOUND", "server not found: one", "one")
        self.assert_failure(self.run_cli("disable", "one"), "NOT_FOUND", "server not found: one", "one")
        self.assertEqual(self.read(self.store), "{ this is not json")


# ---------------------------------------------------------------------------
# A: add
# ---------------------------------------------------------------------------

HIDDEN = "<hidden>"
STORE_REFUSED = "servers.json is not a usable server store, so it was left as it is"
NAME_REFUSED = ("server name must be at most 200 bytes, must not contain '/', "
                "control characters or line separators, and must not be '.' or '..'")
OAUTH_THREE = ["--oauth-client-id", "cid", "--oauth-auth-endpoint", "https://a.example/auth",
               "--oauth-token-endpoint", "https://a.example/token"]


def reversed_pairs(words):
    """The same option/value pairs, last pair first."""
    pairs = [words[at:at + 2] for at in range(0, len(words), 2)]
    return [word for pair in reversed(pairs) for word in pair]


class AddTests(FrontEndCase):

    def add(self, *args):
        done = self.run_cli("add", *args)
        self.assertEqual(done.code, 0, done.out)
        return done.value()

    def test_A1_name_is_required(self):
        for args in ([], ["--url", "http://127.0.0.1:9/"], ["--name"], ["--name", "", "--url", "u"],
                     ["--url", "u", "--name"]):
            with self.subTest(args=args):
                self.assert_failure(self.run_cli("add", *args), "PARSE_ERROR", "add requires --name")
        self.assertFalse(os.path.exists(self.store))

    def test_A2_web_server_with_nothing_else(self):
        value = self.add("--name", "web", "--url", "https://example.invalid/mcp")
        entry = {"enabled": True, "url": "https://example.invalid/mcp"}
        self.assertEqual(value, {"added": "web", "config": entry})
        self.assertEqual(list(value), ["added", "config"])
        self.assertEqual(self.stored(), {"web": entry})

    def test_A3_headers(self):
        value = self.add("--name", "web", "--url", "u",
                         "--header", "X-One:  first value ",
                         "--header", " X-Two : a:b:c",
                         "--header", "X-One: second")
        self.assertEqual(self.stored()["web"],
                         {"enabled": True, "url": "u", "headers": {"X-One": "second", "X-Two": "a:b:c"}})
        self.assertEqual(value["config"],
                         {"enabled": True, "url": "u", "headers": {"X-One": HIDDEN, "X-Two": HIDDEN}})

    def test_A3_a_header_without_a_colon_is_refused(self):
        done = self.run_cli("add", "--name", "web", "--url", "u", "--header", "nocolon-s3cr3t")
        self.assert_failure(done, "PARSE_ERROR", "--header needs a colon between name and value", "web")
        self.assertNotIn("s3cr3t", done.out)
        self.assertFalse(os.path.exists(self.store))
        value = self.add("--name", "web", "--url", "u", "--header")
        self.assertEqual(value["config"], {"enabled": True, "url": "u"})

    def test_A4_child_server(self):
        value = self.add("--name", "kid", "--command", "npx",
                         "--args", "-y   @scope/pkg\t--flag=1",
                         "--env", "A=1", "--env", "B=x=y",
                         "--env", " C = spaced ", "--env", "A=2")
        entry = {"enabled": True, "command": "npx", "args": ["-y", "@scope/pkg", "--flag=1"],
                 "env": {"A": "2", "B": "x=y", " C ": " spaced "}}
        self.assertEqual(value, {"added": "kid", "config": dict(
            entry, env={"A": HIDDEN, "B": HIDDEN, " C ": HIDDEN})})
        self.assertEqual(self.stored(), {"kid": entry})

    def test_A4_child_server_with_nothing_else(self):
        value = self.add("--name", "kid", "--command", "/usr/bin/thing")
        self.assertEqual(value["config"], {"enabled": True, "command": "/usr/bin/thing"})
        value = self.add("--name", "kid", "--command", "c", "--args", "")
        self.assertEqual(value["config"], {"enabled": True, "command": "c"})

    def test_A5_one_of_url_and_command_is_required(self):
        text = "add requires --url or --command"
        for args in (["--name", "n"], ["--name", "n", "--url", ""], ["--name", "n", "--command", ""],
                     ["--name", "n", "--url"], ["--name", "n", "--header", "A: b", "--env", "A=b"]):
            with self.subTest(args=args):
                self.assert_failure(self.run_cli("add", *args), "PARSE_ERROR", text, "n")
        self.assertFalse(os.path.exists(self.store))

    def test_A6_options_for_the_other_kind_of_server_are_refused(self):
        cases = (
            (["--command", "c", "--url", "u"], "add takes --url or --command, not both"),
            (["--command", "c", "--header", "H: v"], "--header is for servers given by --url"),
            (["--url", "u", "--env", "A=1"], "--env is for servers given by --command"),
            (["--command", "c", "--env", "broken-s3cr3t"], "--env needs NAME=value"),
        )
        for args, text in cases:
            with self.subTest(args=args):
                done = self.run_cli("add", "--name", "n", *args)
                self.assert_failure(done, "PARSE_ERROR", text, "n")
                self.assertNotIn("s3cr3t", done.out)
        self.assertFalse(os.path.exists(self.store))

    def test_A7_note(self):
        value = self.add("--name", "n", "--url", "u", "--note", "what it is for \u2603")
        self.assertEqual(value["config"], {"enabled": True, "note": "what it is for \u2603", "url": "u"})
        value = self.add("--name", "n", "--url", "u", "--note", "")
        self.assertEqual(value["config"], {"enabled": True, "url": "u"})

    def test_A8_start_up_limit_is_stored_as_a_whole_number(self):
        value = self.add("--name", "kid", "--command", "c", "--startup-timeout", "120")
        self.assertEqual(value["config"], {"enabled": True, "startupTimeoutSeconds": 120, "command": "c"})
        self.assertIs(type(self.stored()["kid"]["startupTimeoutSeconds"]), int)
        value = self.add("--name", "web", "--url", "u", "--startup-timeout", "900")
        self.assertEqual(value["config"], {"enabled": True, "startupTimeoutSeconds": 900, "url": "u"})

    def test_A8_start_up_limit_that_is_refused(self):
        self.put_store({"kid": {"command": "old"}})
        for raw in ("abc", "0", "901", "1.5", "", "-3"):
            with self.subTest(raw=raw):
                warning = config.resolve_startup_timeout({"startupTimeoutSeconds": raw})[1]
                self.assertTrue(warning)
                done = self.run_cli("add", "--name", "kid", "--command", "c", "--startup-timeout", raw)
                self.assert_failure(done, "PARSE_ERROR", "--startup-timeout: " + warning, "kid")
        self.assertEqual(self.stored(), {"kid": {"command": "old"}})

    def test_A8_start_up_limit_is_judged_before_url_and_command(self):
        done = self.run_cli("add", "--name", "n", "--startup-timeout", "abc")
        self.assert_failure(done, "PARSE_ERROR", server="n", prefix="--startup-timeout: ")

    def test_A8_start_up_limit_without_a_value_is_not_given(self):
        value = self.add("--name", "kid", "--command", "c", "--startup-timeout")
        self.assertEqual(value["config"], {"enabled": True, "command": "c"})

    def test_A9_options_in_any_order(self):
        value = self.add("--env", "A=1", "--note", "n", "--command", "c", "--name", "kid", "--args", "x")
        self.assertEqual(value, {"added": "kid", "config": {
            "enabled": True, "note": "n", "command": "c", "args": ["x"], "env": {"A": HIDDEN}}})
        self.assertEqual(self.stored()["kid"]["env"], {"A": "1"})

    def test_A9_a_value_may_begin_with_dashes(self):
        value = self.add("--name", "kid", "--command", "c", "--args", "--verbose -y", "--note", "--odd")
        self.assertEqual(value["config"],
                         {"enabled": True, "note": "--odd", "command": "c", "args": ["--verbose", "-y"]})

    def test_A9_first_of_a_repeated_single_option_wins(self):
        value = self.add("--name", "first", "--url", "u1", "--name", "second", "--url", "u2",
                         "--note", "n1", "--note", "n2")
        self.assertEqual(value, {"added": "first", "config": {"enabled": True, "note": "n1", "url": "u1"}})

    def test_A9_unknown_options_and_stray_words_are_ignored(self):
        value = self.add("stray", "--name", "n", "--transport", "sse", "--url", "u", "--verbose", "tail")
        self.assertEqual(value, {"added": "n", "config": {"enabled": True, "url": "u"}})

    def test_A9_option_joined_with_equals_is_not_understood(self):
        self.assert_failure(self.run_cli("add", "--name=n", "--url=u"), "PARSE_ERROR", "add requires --name")
        self.assert_failure(self.run_cli("add", "--name", "n", "--url=u"), "PARSE_ERROR",
                            "add requires --url or --command", "n")

    def test_A9_an_option_is_found_even_where_another_expected_its_value(self):
        # Options are taken out one after the other in a fixed order, each
        # by the first place its name stands; --url is looked for before
        # --header, --args and --note.
        value = self.add("--header", "--url", "u", "--name", "n")
        self.assertEqual(value, {"added": "n", "config": {"enabled": True, "url": "u"}})
        value = self.add("--name", "n", "--command", "c", "--args", "--url")
        self.assertEqual(value["config"], {"enabled": True, "command": "c"})
        value = self.add("--name", "n", "--note", "--url", "--url", "u")
        self.assertEqual(value["config"], {"enabled": True, "note": "u", "url": "--url"})

    def test_A9_a_repeated_single_option_does_not_claim_a_second_value(self):
        value = self.add("--name", "n", "--url", "a", "--url", "--note", "x")
        self.assertEqual(value["config"], {"enabled": True, "note": "x", "url": "a"})

    def test_A3_a_header_with_an_empty_name_is_kept(self):
        value = self.add("--name", "n", "--url", "u", "--header", " : v", "--header", "K:")
        self.assertEqual(self.stored()["n"]["headers"], {"": "v", "K": ""})

    def test_A4_args_of_blanks_only_store_an_empty_list(self):
        value = self.add("--name", "n", "--command", "c", "--args", "   ")
        self.assertEqual(value["config"], {"enabled": True, "command": "c", "args": []})

    def test_A10_an_existing_entry_is_replaced_whole(self):
        self.put_store({"n": {"command": "old", "args": ["a"], "enabled": False, "createdAt": 5,
                              "note": "old note"},
                        "other": {"url": "keep"}})
        value = self.add("--name", "n", "--url", "new")
        self.assertEqual(value["config"], {"enabled": True, "url": "new"})
        self.assertEqual(self.stored(), {"n": {"enabled": True, "url": "new"}, "other": {"url": "keep"}})

    def test_A11_oauth_settings(self):
        value = self.add("--name", "web", "--url", "u", *OAUTH_THREE)
        oauth = {"mode": "static", "clientId": "cid",
                 "authorizationEndpoint": "https://a.example/auth",
                 "tokenEndpoint": "https://a.example/token"}
        self.assertEqual(value["config"], {"enabled": True, "url": "u", "oauth": oauth})
        self.assertEqual(list(value), ["added", "config", "oauth_note"])
        self.assertEqual(self.stored()["web"], value["config"])
        self.assertFalse(os.path.exists(os.path.join(self.store_dir, "oauth", "web.secret")))

    def test_A11_oauth_scopes_and_redirect(self):
        value = self.add("--name", "web", "--url", "u", *OAUTH_THREE,
                         "--oauth-scopes", "openid email", "--oauth-redirect-uri", "http://localhost:1/cb")
        self.assertEqual(value["config"]["oauth"],
                         {"mode": "static", "clientId": "cid",
                          "authorizationEndpoint": "https://a.example/auth",
                          "tokenEndpoint": "https://a.example/token",
                          "scopes": "openid email", "redirectURI": "http://localhost:1/cb"})
        value = self.add("--name", "web", "--url", "u", *OAUTH_THREE,
                         "--oauth-scopes", "", "--oauth-redirect-uri", "")
        self.assertNotIn("scopes", value["config"]["oauth"])
        self.assertNotIn("redirectURI", value["config"]["oauth"])

    def test_A12_oauth_note(self):
        value = self.add("--name", "my-web", "--url", "u", *OAUTH_THREE)
        note = value["oauth_note"]
        self.assertIsInstance(note, str)
        self.assertIn("my-web", note)
        self.assertIn("Authorize", note)
        self.assertIn("MCP Integrations", note)
        self.assertNotIn("secret", note.lower())
        seeded = self.add("--name", "my-web", "--url", "u", *OAUTH_THREE,
                          "--oauth-client-secret", "s3cr3t-value")["oauth_note"]
        self.assertIn("client secret", seeded.lower())
        self.assertNotIn("s3cr3t-value", seeded)
        self.assertNotIn("oauth_note", self.add("--name", "plain", "--url", "u"))

    def test_A13_oauth_with_part_of_the_three_missing(self):
        cases = (
            (["--oauth-client-id", "cid"], "--oauth-auth-endpoint, --oauth-token-endpoint"),
            (["--oauth-auth-endpoint", "a"], "--oauth-client-id, --oauth-token-endpoint"),
            (["--oauth-token-endpoint", "t", "--oauth-client-id", "cid"], "--oauth-auth-endpoint"),
            (["--oauth-client-id", "", "--oauth-auth-endpoint", "a", "--oauth-token-endpoint", "t"],
             "--oauth-client-id"),
            (["--oauth-client-id", ""],
             "--oauth-client-id, --oauth-auth-endpoint, --oauth-token-endpoint"),
        )
        for args, missing in cases:
            with self.subTest(args=args):
                done = self.run_cli("add", "--name", "web", "--url", "u", *args)
                self.assert_failure(done, "PARSE_ERROR", "OAuth config incomplete, missing: " + missing, "web")
        self.assertFalse(os.path.exists(self.store))

    def test_A14_oauth_is_for_web_servers_only(self):
        done = self.run_cli("add", "--name", "kid", "--command", "c", *OAUTH_THREE)
        self.assert_failure(done, "PARSE_ERROR", "OAuth flags apply to HTTP servers only (--url)", "kid")
        done = self.run_cli("add", "--name", "kid", "--command", "c", "--oauth-client-id", "cid")
        self.assert_failure(done, "PARSE_ERROR", "OAuth flags apply to HTTP servers only (--url)", "kid")
        self.assertFalse(os.path.exists(self.store))

    def test_A15_lesser_oauth_options_need_the_three(self):
        text = ("OAuth flags require --oauth-client-id, --oauth-auth-endpoint and "
                "--oauth-token-endpoint")
        for args in (["--oauth-client-secret", "s"], ["--oauth-scopes", "a b"],
                     ["--oauth-redirect-uri", "http://localhost:1/cb"]):
            for kind in (["--url", "u"], ["--command", "c"]):
                with self.subTest(args=args, kind=kind):
                    done = self.run_cli("add", "--name", "n", *kind, *args)
                    self.assert_failure(done, "PARSE_ERROR", text, "n")
        self.assertFalse(os.path.exists(self.store))
        self.assertFalse(os.path.exists(os.path.join(self.store_dir, "oauth")))

    def test_A16_client_secret_goes_to_its_own_file(self):
        done = self.run_cli("add", "--name", "web", "--url", "u", *OAUTH_THREE,
                            "--oauth-client-secret", "s3cr3t-value")
        self.assertEqual(done.code, 0, done.out)
        path = os.path.join(self.store_dir, "oauth", "web.secret")
        self.assertEqual(self.read(path), "s3cr3t-value")
        self.assertEqual(stat.S_IMODE(os.stat(path).st_mode), 0o600)
        self.assertNotIn("s3cr3t-value", done.out)
        self.assertNotIn("s3cr3t-value", self.read(self.store))
        self.assertNotIn("clientSecret", self.read(self.store))
        self.assertEqual(done.value()["config"], self.stored()["web"])

    def test_A16_empty_client_secret_writes_no_file(self):
        value = self.add("--name", "web", "--url", "u", *OAUTH_THREE, "--oauth-client-secret", "")
        self.assertFalse(os.path.exists(os.path.join(self.store_dir, "oauth", "web.secret")))
        self.assertNotIn("secret", value["oauth_note"].lower())

    def test_A17_client_secret_that_cannot_be_written(self):
        self.put_store({"other": {"url": "keep"}})
        self.write(os.path.join(self.store_dir, "oauth"), "a file where the folder should be")
        done = self.run_cli("add", "--name", "web", "--url", "u", *OAUTH_THREE,
                            "--oauth-client-secret", "s3cr3t-value")
        self.assert_failure(done, "MCP_ERROR", server="web", prefix="failed to seed client secret: ")
        self.assertNotIn("s3cr3t-value", done.out)
        self.assertEqual(self.stored(), {"other": {"url": "keep"}})

    def test_A18_ordinary_names_are_taken(self):
        for name in ("with space", "caf\u00e9", "UPPER.lower_1", "-dash", "a" * 200, "..x", "a..",
                     "\u00e9" * 100):
            with self.subTest(name=name):
                value = self.add("--name", name, "--url", "u")
                self.assertEqual(value["added"], name)
                self.assertIn(name, self.stored())

    def test_A18_names_that_could_name_another_file_are_refused(self):
        for name in ("a/b", "../up", "/abs", ".", "..", "line\nbreak", "tab\there", "bell\x07",
                     "next\u0085line", "c1\u009b", "line\u2028sep", "para\u2029sep", "x" * 201,
                     "\u00e9" * 101):
            with self.subTest(name=name):
                done = self.run_cli("add", "--name", name, "--url", "u", *OAUTH_THREE,
                                    "--oauth-client-secret", "s3cr3t-value")
                self.assert_failure(done, "PARSE_ERROR", NAME_REFUSED, None)
        self.assertFalse(os.path.exists(self.store))
        self.assertFalse(os.path.exists(os.path.join(self.store_dir, "oauth")))
        self.assertFalse(os.path.exists(os.path.join(self.root, "up.secret")))

    def test_A19_store_that_cannot_be_written(self):
        blocker = os.path.join(self.root, "blocker")
        self.write(blocker, "x")
        done = self.run_cli("add", "--name", "n", "--url", "u",
                            plan={"store_dir": os.path.join(blocker, "store")})
        self.assert_failure(done, "MCP_ERROR", server=None, prefix="internal error: ")

    @unittest.skipIf(hasattr(os, "geteuid") and os.geteuid() == 0, "root can write anywhere")
    def test_A20_a_store_failure_takes_the_new_secret_file_away(self):
        # The store cannot be written, the secret folder can: the secret file
        # written just before is removed again when the command fails.
        self.put_store({})
        os.makedirs(os.path.join(self.store_dir, "oauth"))
        os.chmod(self.store_dir, 0o500)  # no new side file can be made next to the store
        self.addCleanup(os.chmod, self.store_dir, 0o700)
        done = self.run_cli("add", "--name", "web", "--url", "u", *OAUTH_THREE,
                            "--oauth-client-secret", "s3cr3t-value")
        self.assert_failure(done, "MCP_ERROR", server=None, prefix="internal error: ")
        self.assertFalse(os.path.exists(os.path.join(self.store_dir, "oauth", "web.secret")))
        self.assertEqual(self.stored(), {})

    def test_A16_the_secret_file_is_private_and_never_written_through_a_link(self):
        folder = os.path.join(self.store_dir, "oauth")
        os.makedirs(folder)
        bait = os.path.join(self.root, "bait.txt")
        self.write(bait, "untouched")
        os.chmod(bait, 0o644)
        os.symlink(bait, os.path.join(folder, "web.secret"))
        done = self.run_cli("add", "--name", "web", "--url", "u", *OAUTH_THREE,
                            "--oauth-client-secret", "s3cr3t-value")
        self.assertEqual(done.code, 0, done.out)
        path = os.path.join(folder, "web.secret")
        self.assertFalse(os.path.islink(path))
        self.assertEqual(self.read(path), "s3cr3t-value")
        self.assertEqual(stat.S_IMODE(os.lstat(path).st_mode), 0o600)
        self.assertEqual(self.read(bait), "untouched")
        self.assertEqual(sorted(os.listdir(folder)), ["web.secret"])

    def test_A16_a_pending_secret_waits_for_the_app_until_its_server_is_removed(self):
        folder = os.path.join(self.store_dir, "oauth")
        path = os.path.join(folder, "web.secret")
        self.assertEqual(self.run_cli("add", "--name", "web", "--url", "u", *OAUTH_THREE,
                                      "--oauth-client-secret", "first").code, 0)
        self.assertEqual(self.read(path), "first")
        # Re-added without a secret (to change its note, say): the app has not
        # imported the secret yet, so it stays for the app.
        self.assertEqual(self.run_cli("add", "--name", "web", "--url", "u", *OAUTH_THREE,
                                      "--note", "changed").code, 0)
        self.assertEqual(self.read(path), "first")
        self.assertEqual(self.run_cli("add", "--name", "web", "--url", "u", *OAUTH_THREE,
                                      "--oauth-client-secret", "second").code, 0)
        done = self.run_cli("remove", "web")
        self.assertEqual((done.code, done.out), (0, '{"removed": "web"}\n'))
        self.assertFalse(os.path.exists(path))
        self.write(os.path.join(folder, "kept.secret"), "other server")
        self.assertEqual(self.run_cli("add", "--name", "web", "--url", "u").code, 0)
        self.assertEqual(self.read(os.path.join(folder, "kept.secret")), "other server")

    def test_A10_a_damaged_store_is_not_replaced(self):
        for content in ("{ this is not json", '{"servers": {"a": {}}}', "[1, 2]"):
            with self.subTest(content=content):
                self.write(self.store, content)
                done = self.run_cli("add", "--name", "web", "--url", "u", *OAUTH_THREE,
                                    "--oauth-client-secret", "s3cr3t-value")
                self.assert_failure(done, "MCP_ERROR", STORE_REFUSED, "web")
                self.assertEqual(self.read(self.store), content)
                self.assertFalse(os.path.exists(os.path.join(self.store_dir, "oauth", "web.secret")))

    def test_A10_a_store_that_cannot_be_read_now_is_reported_as_such(self):
        os.makedirs(self.store)  # reading it fails with an operating-system error
        done = self.run_cli("add", "--name", "web", "--url", "u")
        value = self.assert_failure(done, "MCP_ERROR", server="web",
                                    prefix="servers.json could not be read (")
        self.assertTrue(value["error"].endswith("); it was left as it is; try again"), value)
        self.assertTrue(os.path.isdir(self.store))

    def test_A21_members_are_written_in_a_fixed_order(self):
        kid = self.add("--env", "B=2", "--args", "x", "--startup-timeout", "30", "--env", "A=1",
                       "--command", "c", "--note", "n", "--env", "B=3", "--name", "kid")["config"]
        self.assertEqual(list(kid), ["enabled", "note", "startupTimeoutSeconds", "command", "args", "env"])
        self.assertEqual(list(kid["env"]), ["B", "A"])
        web = self.add("--oauth-redirect-uri", "http://localhost:1/cb", "--oauth-scopes", "a",
                       "--header", "Y: 1", "--header", "X: 2", *reversed_pairs(OAUTH_THREE),
                       "--url", "u", "--startup-timeout", "30", "--note", "n", "--name", "web")["config"]
        self.assertEqual(list(web), ["enabled", "note", "startupTimeoutSeconds", "url", "headers", "oauth"])
        self.assertEqual(list(web["headers"]), ["Y", "X"])
        self.assertEqual(list(web["oauth"]), ["mode", "clientId", "authorizationEndpoint",
                                              "tokenEndpoint", "scopes", "redirectURI"])
        stored = json.loads(self.read(self.store))["mcpServers"]
        self.assertEqual(list(stored["web"]), list(web))
        self.assertEqual(list(stored["kid"]), list(kid))


# ---------------------------------------------------------------------------
# G: the log
# ---------------------------------------------------------------------------

class LogTests(FrontEndCase):

    def test_G1_a_failure_is_one_stamped_line(self):
        self.run_cli("nonsense")
        self.assertRegex(self.read(self.cli_log),
                         r"\A" + STAMP + r"ERROR \[PARSE_ERROR\] unknown subcommand: nonsense \(server=None\)\n\Z")

    def test_G1_the_line_names_the_server(self):
        self.run_cli("info", "absent")
        self.assertRegex(self.read(self.cli_log),
                         r"\A" + STAMP + r"ERROR \[NOT_FOUND\] server not found: absent \(server=absent\)\n\Z")

    def test_G2_lines_are_added_and_the_folder_is_made(self):
        self.assertFalse(os.path.exists(os.path.dirname(self.cli_log)))
        self.run_cli("nonsense")
        self.write(self.cli_log, self.read(self.cli_log) + "[someone else] a line\n")
        self.run_cli("info", "absent")
        lines = self.log_lines()
        self.assertEqual(len(lines), 3)
        self.assertEqual(lines[1], "[someone else] a line")

    def test_G7_a_full_log_is_moved_aside_before_the_next_line(self):
        old = "[earlier] " + "x" * 1100 + "\n"
        self.write(self.cli_log, old * 1000)
        self.run_cli("nonsense")
        lines = self.log_lines()
        self.assertEqual(len(lines), 1)
        self.assertIn("unknown subcommand", lines[0])
        self.assertEqual(self.read(self.cli_log + ".1"), old * 1000)
        self.run_cli("nonsense")
        self.assertEqual(len(self.log_lines()), 2)

    def test_G4_success_and_help_write_nothing(self):
        self.put_store({"one": {"url": "u"}})
        self.serve_result({})
        for args in (["info", "one"], ["list"], ["tools", "one"], ["call", "one", "t", "a=1"],
                     ["add", "--name", "two", "--url", "u"], ["disable", "one"], ["remove", "two"],
                     ["shutdown"], ["--help"], []):
            self.assertEqual(self.run_cli(*args).code, 0, args)
        self.assertFalse(os.path.exists(self.cli_log))

    def test_G1_a_daemon_failure_is_logged_with_its_code(self):
        self.serve(lambda line, connection: reply_failed("server 'x' is disabled", "DISABLED", "x"))
        self.run_cli("tools", "x")
        self.assertRegex(self.read(self.cli_log),
                         r"\A" + STAMP + r"ERROR \[DISABLED\] server 'x' is disabled \(server=x\)\n\Z")

    def test_G5_a_log_that_cannot_be_written_changes_nothing(self):
        blocker = os.path.join(self.root, "blocker")
        self.write(blocker, "x")
        plan = {"cli_log": os.path.join(blocker, "logs", "mcp-cli.log")}
        done = self.run_cli("info", "absent", plan=plan)
        self.assert_failure(done, "NOT_FOUND", "server not found: absent", "absent")
        self.assertEqual(done.err, "")

    def blocked_add(self):
        """An add whose store folder cannot exist: an unplanned OSError (E2)."""
        blocker = os.path.join(self.root, "blocker")
        self.write(blocker, "x")
        return self.run_cli("add", "--name", "n", "--url", "u",
                            plan={"store_dir": os.path.join(blocker, "store")})

    def test_G3_an_unexpected_failure_makes_two_lines(self):
        self.blocked_add()
        lines = self.log_lines()
        self.assertEqual(len(lines), 2)
        self.assertRegex(lines[0], r"\A" + STAMP + r"UNEXPECTED NotADirectoryError: ")
        self.assertRegex(lines[1], r"\A" + STAMP + r"ERROR \[MCP_ERROR\] internal error: .* \(server=None\)\Z")


    def test_G6_diagnostics_stay_off_both_output_streams(self):
        done = self.blocked_add()
        self.assertEqual(done.err, "")
        self.assertEqual(len(done.out.splitlines()), 1)
        self.assertNotIn("UNEXPECTED", done.out)
        self.assertIn("UNEXPECTED", self.read(self.cli_log))


# ---------------------------------------------------------------------------
# S: starting the daemon (the real one)
# ---------------------------------------------------------------------------

class ColdStartTests(FrontEndCase):

    def daemon_pid(self, chat=None):
        return self.state(chat)["pid"]

    def stop_daemon(self, plan=None):
        pids = self.born()
        done = self.run_cli("shutdown", plan=plan)
        for pid in pids:
            self.assertTrue(wait_gone(pid), "daemon %d did not leave" % pid)
        return done

    def lock_is_free(self):
        descriptor = os.open(self.lock_file, os.O_RDONLY)
        try:
            fcntl.flock(descriptor, fcntl.LOCK_EX | fcntl.LOCK_NB)
            return True
        except BlockingIOError:
            return False
        finally:
            os.close(descriptor)

    def test_S7_first_command_starts_the_daemon_and_is_answered(self):
        done = self.run_cli("list")
        self.assertEqual((done.code, done.err), (0, ""))
        self.assertEqual(done.out, '{"servers": [], "count": 0}\n')
        born = self.born()
        self.assertEqual(len(born), 1)
        self.assertTrue(is_running(born[0]))
        state = self.state()
        self.assertEqual(sorted(state), ["key", "pid", "port"])
        self.assertEqual(state["pid"], born[0])
        self.assertEqual(stat.S_IMODE(os.stat(self.state_files()[0]).st_mode), 0o600)
        self.assertTrue(self.lock_is_free())
        self.assertEqual(self.log_lines(), [])

    def test_K11_the_real_daemon_serves_only_keyed_requests(self):
        self.assertEqual(self.run_cli("list").code, 0)
        port = self.state()["port"]
        with socket.create_connection(("127.0.0.1", port), timeout=5) as link:
            link.sendall(b'{"cmd": "shutdown"}\n')
            reply = link.recv(65536)
        self.assertEqual(json.loads(reply)["code"], "NOT_AUTHORISED")
        self.assertEqual(self.run_cli("list").code, 0)
        self.assertEqual(self.stop_daemon().code, 0)
        self.assertEqual(self.state_files(), [])

    def test_Q20_shutdown_stops_the_real_daemon_and_its_files_go(self):
        self.run_cli("list")
        pid = self.born()[0]
        done = self.run_cli("shutdown")
        self.assertEqual((done.code, done.out), (0, '{"shutdown": true}\n'))
        self.assertTrue(wait_gone(pid))
        self.assertEqual(self.state_files(), [])
        again = self.run_cli("shutdown")
        self.assertEqual(again.value(), {"shutdown": False, "running": False})
        self.assertEqual(len(self.born()), 1)

    def test_S3_a_state_file_left_by_a_dropped_daemon_is_swept_and_replaced(self):
        # The iOS shape: every command's daemon is dropped with its machine and
        # leaves its state file, which nobody holds any more.
        cases = (("dead port", lambda: {"port": unused_port(), "key": "old", "pid": 2}),
                 ("not json", None), ("no key", lambda: {"port": unused_port(), "pid": 2}))
        for label, make in cases:
            with self.subTest(label):
                old = self.new_state_path()
                self.write(old, "x{" if make is None else json.dumps(make()))
                before = len(self.born())
                done = self.run_cli("list", plan={"machine": "A"})
                self.assertEqual(done.out, '{"servers": [], "count": 0}\n')
                self.assertEqual(len(self.born()), before + 1)
                self.assertFalse(os.path.exists(old))
                self.assertEqual(self.daemon_pid(), self.born()[-1])
                self.stop_daemon(plan={"machine": "A"})

    def test_S1_a_daemon_of_another_machine_is_not_used(self):
        # iOS, two parallel commands of one chat; Android, the chat's shell and
        # a terminal of the same chat: each machine has its own daemon, and
        # none dies under a command of another machine.
        self.assertEqual(self.run_cli("list", plan={"machine": "A"}).code, 0)
        self.assertEqual(self.run_cli("list", plan={"machine": "B"}).code, 0)
        self.assertEqual(len(self.born()), 2)
        self.assertEqual(len(self.state_files()), 2)
        for _ in range(2):
            self.assertEqual(self.run_cli("list", plan={"machine": "A"}).code, 0)
            self.assertEqual(self.run_cli("list", plan={"machine": "B"}).code, 0)
        self.assertEqual(len(self.born()), 2)
        self.assertEqual(self.run_cli("shutdown", plan={"machine": "A"}).value(), {"shutdown": True})
        self.assertTrue(wait_gone(self.born()[0]))
        self.assertTrue(is_running(self.born()[1]))  # B's daemon is untouched
        self.assertEqual(len(self.state_files()), 1)
        self.assertEqual(self.run_cli("shutdown", plan={"machine": "B"}).value(), {"shutdown": True})
        self.assertTrue(wait_gone(self.born()[1]))

    def test_S3_a_live_daemon_of_another_machine_keeps_its_state_file(self):
        stranger = PretendDaemon(lambda line, connection: reply_ok({"from": "the other machine"}))
        self.pretend = stranger
        theirs = self.new_state_path()
        self.write(theirs, json.dumps({"port": stranger.port, "key": "theirs", "pid": 7}))
        done = self.run_cli("call", "srv", "tool", plan={"machine": "A"})
        self.assert_failure(done, "NOT_FOUND", "server 'srv' not found", "srv")
        self.assertEqual(len(self.born()), 1)
        self.assertTrue(os.path.exists(theirs))  # its port still answers
        self.assertEqual([line for line in stranger.lines if line.strip()], [])  # never sent a request
        self.stop_daemon(plan={"machine": "A"})

    def test_S0_each_chat_has_its_own_daemon_in_its_own_folder(self):
        folder_a, folder_b = (os.path.join(self.root, name) for name in ("offloads-a", "offloads-b"))
        os.makedirs(folder_a)
        os.makedirs(folder_b)
        a = {"chat": "chat-a", "machine": "A", "chat_dir": folder_a}
        b = {"chat": "chat-b", "machine": "B", "chat_dir": folder_b}
        self.assertEqual(self.run_cli("list", plan=a).code, 0)
        self.assertEqual(self.run_cli("list", plan=b).code, 0)
        self.assertEqual(len(self.born()), 2)
        self.assertEqual(len(self.state_files(chat_dir=folder_a)), 1)
        self.assertEqual(len(self.state_files(chat_dir=folder_b)), 1)
        self.assertEqual(self.state_files(), [])  # nothing in the shared folder
        state_a = json.loads(self.read(self.state_files(chat_dir=folder_a)[0]))
        with socket.create_connection(("127.0.0.1", state_a["port"]), timeout=5) as link:
            link.sendall(json.dumps({"cmd": "list", "key": state_a["key"], "chat": "x"}).encode() + b"\n")
            self.assertEqual(json.loads(link.recv(65536))["code"], "WRONG_CHAT")
        for plan in (a, b):
            self.assertEqual(self.run_cli("shutdown", plan=plan).value(), {"shutdown": True})
        for pid in self.born():
            self.assertTrue(wait_gone(pid))

    def test_S0_a_chat_folder_another_chat_already_uses_is_not_private(self):
        # One offloads folder seen by two chats (no private mount, as for an id
        # set by hand): the second chat keeps its files out of it.
        a, b = {"chat": "chat-a", "machine": "A"}, {"chat": "chat-b", "machine": "B"}
        self.assertEqual(self.run_cli("list", plan=a).code, 0)
        self.assertEqual(self.run_cli("list", plan=b).code, 0)
        self.assertEqual(len(self.state_files(chat=True)), 1)  # chat A's
        self.assertEqual(len(self.state_files(chat="chat-b")), 1)  # chat B's, in the shared folder
        for plan in (a, b):
            self.assertEqual(self.run_cli("shutdown", plan=plan).value(), {"shutdown": True})
        for pid in self.born():
            self.assertTrue(wait_gone(pid))

    def test_S0_the_claim_needs_no_hard_link(self):
        plan = {"chat": "chat-a", "machine": "A", "no_links": True}
        self.assertEqual(self.run_cli("list", plan=plan).code, 0)
        self.assertEqual(len(self.state_files(chat=True)), 1)  # the chat's own folder
        self.assertEqual(self.read(os.path.join(self.chat_dir, ".senko-mcp", "chat")),
                         hashlib.sha256(b"chat-a").hexdigest()[:16])
        self.assertEqual(self.run_cli("shutdown", plan=plan).value(), {"shutdown": True})

    def test_S0_a_claim_still_being_written_is_waited_for(self):
        folder = os.path.join(self.chat_dir, ".senko-mcp")
        os.makedirs(folder)
        marker = os.path.join(folder, "chat")
        self.write(marker, "")  # another command of the chat has just created it
        def finish():
            time.sleep(0.3)
            self.write(marker, hashlib.sha256(b"chat-a").hexdigest()[:16])
        writer = threading.Thread(target=finish)
        writer.start()
        plan = {"chat": "chat-a", "machine": "A"}
        self.assertEqual(self.run_cli("list", plan=plan).code, 0)
        writer.join()
        self.assertEqual(len(self.state_files(chat=True)), 1)
        self.assertEqual(self.run_cli("shutdown", plan=plan).value(), {"shutdown": True})

    def test_S0_a_chat_folder_that_cannot_be_written_falls_back_to_the_shared_one(self):
        if os.geteuid() == 0:
            self.skipTest("root may write anywhere")
        os.chmod(self.chat_dir, 0o500)
        self.addCleanup(os.chmod, self.chat_dir, 0o700)
        plan = {"chat": "chat-a", "machine": "A"}
        done = self.run_cli("list", plan=plan)
        self.assertEqual((done.code, done.out), (0, '{"servers": [], "count": 0}\n'))
        self.assertEqual(len(self.state_files(chat="chat-a")), 1)
        self.assertEqual(self.run_cli("shutdown", plan=plan).value(), {"shutdown": True})

    def test_S1_a_busy_daemon_of_this_machine_is_never_taken_for_dead(self):
        def slow(line, connection):
            time.sleep(3.0)  # a long decode, or every worker taken
            return reply_ok({"busy": "but there"})
        self.serve(slow)
        done = self.run_cli("list")
        self.assertEqual(done.value(), {"busy": "but there"})
        self.assertEqual(self.born(), [])

    def test_S7_a_winner_waits_while_its_daemon_is_still_starting(self):
        done = self.run_cli("list", plan={"slow_start": 9}, limit=90)
        self.assertEqual((done.code, done.out), (0, '{"servers": [], "count": 0}\n'))
        self.assertGreaterEqual(done.seconds, 9)
        self.assertEqual(len(self.born()), 1)
        self.stop_daemon()

    def test_S10_a_retry_after_the_limit_never_makes_a_second_daemon(self):
        # The first daemon takes longer than the limit, so the command gives
        # up, retries and forks again while the first is still starting.
        plan = {"slow_start": 3, "knobs": {"_START_LIMIT_SECONDS": 1}}
        self.run_cli("list", plan=plan, limit=60)
        deadline = time.monotonic() + 15
        while not self.state_files() and time.monotonic() < deadline:
            time.sleep(0.1)
        time.sleep(4)  # long enough for a second daemon to publish too
        self.assertEqual(len(self.state_files()), 1)
        self.assertEqual(len(self.born()), 1)
        self.stop_daemon()

    def test_S10_a_second_daemon_of_one_machine_stands_down(self):
        self.announce(unused_port(), key="first")
        probe = ("import json, os, sys\n"
                 "sys.path.insert(0, %r)\n"
                 "import main, daemon\n"
                 "main.SHARED_DIR = %r\n"
                 "made = []\n"
                 "daemon.DaemonServer = lambda *a, **k: made.append(a)\n"
                 "main._serve_as_daemon()\n"
                 "open(%r, 'w').write(json.dumps(len(made)))\n"
                 % (HERE, self.run_dir, os.path.join(self.root, "made")))
        env = dict(os.environ)
        env.pop("SENKO_CHAT_SESSION_ID", None)
        subprocess.run([sys.executable, "-c", probe], timeout=30, env=env,
                       stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        self.assertEqual(self.read(os.path.join(self.root, "made")), "0")
        self.assertEqual(len(self.state_files()), 1)

    def test_S5_a_waiting_command_starts_the_daemon_itself_when_the_holder_gives_up(self):
        descriptor = self.hold_start_lock()
        began = time.monotonic()
        process = self.start("list")
        time.sleep(1.0)
        self.held.remove((descriptor, self.lock_file))
        os.close(descriptor)  # the holder went away without a daemon
        done = self.finish(process, began)
        self.assertEqual(done.out, '{"servers": [], "count": 0}\n')
        self.assertLess(done.seconds, 6)
        self.assertEqual(len(self.born()), 1)

    def test_S5_a_lock_held_for_the_whole_limit_means_no_daemon(self):
        self.hold_start_lock()
        done = self.run_cli("ping", "srv", plan={"knobs": {"_START_LIMIT_SECONDS": 1}})
        self.assert_failure(done, "NO_DAEMON", "daemon not running", "srv")
        self.assertEqual(self.born(), [])
        self.assertTrue(any("gave up waiting" in line for line in self.log_lines()))

    def test_S6_a_lock_file_nobody_holds_is_free(self):
        self.write(self.lock_file, "")  # left by a command whose machine was dropped
        done = self.run_cli("list")
        self.assertEqual(done.out, '{"servers": [], "count": 0}\n')
        self.assertLess(done.seconds, 6)
        self.assertEqual(len(self.born()), 1)

    def test_S4_a_lock_that_cannot_be_created_is_an_internal_error(self):
        blocker = os.path.join(self.root, "blocker")
        self.write(blocker, "x")
        done = self.run_cli("ping", "srv", plan={"shared_dir": os.path.join(blocker, "run")})
        self.assert_failure(done, "MCP_ERROR", server=None, prefix="internal error: ")
        self.assertLess(done.seconds, 6)
        self.assertEqual(self.born(), [])

    def test_S8_the_waiting_command_goes_on_when_a_daemon_appears(self):
        self.hold_start_lock()
        pretend = PretendDaemon(lambda line, connection: reply_ok({"from": "the other one"}))
        self.pretend = pretend
        began = time.monotonic()
        process = self.start("list")
        time.sleep(1.5)
        self.announce(pretend.port)  # let_go() inside also lets go of the start lock
        done = self.finish(process, began)
        self.assertEqual(done.value(), {"from": "the other one"})
        self.assertGreaterEqual(done.seconds, 1.5)
        self.assertLess(done.seconds, 6)
        self.assertEqual(self.born(), [])
        self.assertEqual(self.log_lines(), [])

    def test_RF1_commands_at_the_same_moment_start_one_daemon_per_machine(self):
        script = os.path.join(self.root, "echo_server.py")
        self.write(script, ECHO_SERVER)
        self.assertEqual(self.run_cli("add", "--name", "echo", "--command", sys.executable,
                                      "--args", script).code, 0)
        gate = os.path.join(self.root, "gate")
        commands = [["list"], ["tools", "echo"], ["list", "--all"], ["tools", "echo"],
                    ["call", "echo", "echo", "n=1"], ["ping", "echo"]]
        began = time.monotonic()
        # Three commands in machine A, three in machine B.
        running = [self.start(*args, plan={"gate": gate, "machine": "AB"[index % 2]})
                   for index, args in enumerate(commands)]
        time.sleep(1.0)  # every command is now waiting at the gate
        self.write(gate, "")
        finished = [self.finish(process, began) for process in running]

        for args, done in zip(commands, finished):
            self.assertEqual((done.code, done.err), (0, ""), (args, done.out))
        self.assertEqual(finished[0].value()["count"], 1)
        self.assertEqual(finished[1].value(), finished[3].value())
        self.assertEqual(finished[1].value()["tools"][0]["name"], "echo")
        self.assertEqual(json.loads(finished[4].value()["result"]["content"][0]["text"]), {"n": "1"})
        self.assertTrue(finished[5].value()["ok"])

        self.assertEqual(len(self.born()), 2, "not one daemon per machine")
        self.assertEqual(len(self.state_files()), 2)
        self.assertEqual(self.log_lines(), [])
        for machine in "AB":
            self.assertEqual(self.run_cli("shutdown", plan={"machine": machine}).value(),
                             {"shutdown": True})
        for pid in self.born():
            self.assertTrue(wait_gone(pid))
        self.assertEqual(self.state_files(), [])

    def test_RF1_again_right_after_a_daemon_left(self):
        for turn in range(2):
            gate = os.path.join(self.root, "gate%d" % turn)
            began = time.monotonic()
            running = [self.start("list", plan={"gate": gate, "machine": "A"}) for _ in range(4)]
            time.sleep(1.0)
            self.write(gate, "")
            for process in running:
                done = self.finish(process, began)
                self.assertEqual((done.code, done.out), (0, '{"servers": [], "count": 0}\n'))
            self.assertEqual(len(self.born()), turn + 1)
            self.stop_daemon(plan={"machine": "A"})
            self.assertEqual(self.state_files(), [])

    def test_S9_the_daemon_is_detached_from_the_command(self):
        reader, writer = os.pipe()
        began = time.monotonic()
        process = self.start("list", pass_fds=[writer])
        os.close(writer)
        done = self.finish(process, began)  # returns only once both pipes are at their end
        self.assertEqual(done.code, 0)
        pid = self.born()[0]
        self.assertTrue(is_running(pid))
        self.assertNotEqual(pid, process.pid)
        self.assertEqual(os.getsid(pid), pid)
        ready, _, _ = select.select([reader], [], [], 5)
        self.assertTrue(ready, "the daemon kept a descriptor it inherited")
        self.assertEqual(os.read(reader, 1), b"")
        os.close(reader)

    def test_S10_inherited_descriptors_above_4095_are_closed_too(self):
        import resource
        if resource.getrlimit(resource.RLIMIT_NOFILE)[0] <= 5000:
            self.skipTest("the descriptor limit is too low to place one at 5000")
        reader, writer = os.pipe()
        os.dup2(writer, 5000)
        os.close(writer)
        began = time.monotonic()
        try:
            process = self.start("list", pass_fds=[5000])
        finally:
            os.close(5000)
        done = self.finish(process, began)
        self.assertEqual(done.code, 0)
        ready, _, _ = select.select([reader], [], [], 5)
        self.assertTrue(ready, "the daemon kept descriptor 5000")
        self.assertEqual(os.read(reader, 1), b"")
        os.close(reader)

    def test_S10_a_full_daemon_log_is_moved_aside(self):
        old = "earlier record " + "y" * 1000 + "\n"
        self.write(self.daemon_log, old * 1100)
        self.assertEqual(self.run_cli("list").code, 0)
        self.assertEqual(self.read(self.daemon_log + ".1"), old * 1100)
        self.assertLess(os.path.getsize(self.daemon_log), 10000)
        self.assertEqual(self.stop_daemon().code, 0)

    def test_S12_whole_round_through_the_real_daemon(self):
        script = os.path.join(self.root, "echo_server.py")
        self.write(script, ECHO_SERVER)
        added = self.run_cli("add", "--name", "echo", "--command", sys.executable, "--args", script,
                             "--note", "test double")
        self.assertEqual(added.code, 0, added.out)
        self.assertEqual(self.born(), [])

        listed = self.run_cli("list").value()
        self.assertEqual(listed["count"], 1)
        row = listed["servers"][0]
        self.assertEqual((row["name"], row["enabled"], row["transport"], row["note"], row["alive"]),
                         ("echo", True, "stdio", "test double", False))

        tools = self.run_cli("tools", "echo").value()
        self.assertEqual((tools["server"], tools["count"]), ("echo", 1))
        self.assertEqual(tools["tools"][0]["name"], "echo")
        self.assertEqual(self.run_cli("refresh", "echo").value(), tools)

        called = self.run_cli("call", "echo", "echo", "--input", '{"a": 1}', "b=two").value()
        self.assertEqual((called["server"], called["tool"]), ("echo", "echo"))
        self.assertEqual(json.loads(called["result"]["content"][0]["text"]), {"a": 1, "b": "two"})

        pinged = self.run_cli("ping", "echo").value()
        self.assertEqual((pinged["server"], pinged["ok"]), ("echo", True))

        self.assert_failure(self.run_cli("tools", "absent"), "NOT_FOUND", "server 'absent' not found", "absent")
        self.assertEqual(self.run_cli("disable", "echo").code, 0)
        self.assert_failure(self.run_cli("call", "echo", "echo"), "DISABLED", "server 'echo' is disabled", "echo")

        self.assertEqual(len(self.born()), 1)
        self.assertEqual(self.stop_daemon().value(), {"shutdown": True})

    def test_S13_a_running_daemon_is_used_again(self):
        self.run_cli("list")
        state = self.state()
        for _ in range(3):
            self.assertEqual(self.run_cli("list", "--all").code, 0)
        self.assertEqual(len(self.born()), 1)
        self.assertEqual(self.state(), state)

    def test_S10_the_daemon_logs_to_its_own_file_in_the_agreed_format(self):
        self.run_cli("list")
        lines = self.read(self.daemon_log).splitlines()
        self.assertTrue(lines)
        self.assertRegex(lines[0], r"\A\d{4}-\d\d-\d\d \d\d:\d\d:\d\d,\d{3} INFO \S")
        self.assertEqual(self.daemon_pid(), self.born()[0])
        self.assertEqual(self.log_lines(), [])

    def test_K11_requests_carry_the_daemons_key(self):
        self.serve_result({"servers": [], "count": 0})
        self.assertEqual(self.run_cli("list").code, 0)
        self.assertEqual(json.loads(self.pretend.lines[-1])["key"], TEST_KEY)
        self.assertEqual(self.run_cli("shutdown").code, 0)
        self.assertEqual(json.loads(self.pretend.lines[-1]),
                         {"cmd": "shutdown", "key": TEST_KEY, "chat": None})

    def test_K11_a_refused_key_is_read_again_and_sent_once_more(self):
        refusals = []

        def answer(line, connection):
            request = json.loads(line)
            if request["key"] != "new-key":
                refusals.append(request["key"])
                self.announce(self.pretend.port, key="new-key")  # a new daemon took over
                return reply_failed("request not authorised", "NOT_AUTHORISED")
            return reply_ok({"done": True})

        self.serve(answer)
        done = self.run_cli("call", "srv", "tool")
        self.assertEqual((done.code, done.out), (0, '{"done": true}\n'))
        self.assertEqual(refusals, [TEST_KEY])
        self.assert_nothing_started()

    def test_S11_a_daemon_that_cannot_start(self):
        blocker = os.path.join(self.root, "blocker")
        self.write(blocker, "x")
        began = time.monotonic()
        process = self.start("list", plan={"daemon_log": os.path.join(blocker, "mcp-daemon.log")})
        limit = time.monotonic() + 6
        while not os.path.exists(self.lock_file) and time.monotonic() < limit:
            time.sleep(0.02)
        self.assertEqual(stat.S_IMODE(os.stat(self.lock_file).st_mode), 0o600)
        done = self.finish(process, began)
        self.assert_failure(done, "NO_DAEMON", "daemon not running", None)
        self.assertLess(done.seconds, 6.0)  # the winner sees its daemon die
        self.assertEqual(self.born(), [])
        self.assertTrue(self.lock_is_free())
        self.assertEqual(self.state_files(), [])
        text = self.read(self.cli_log)
        self.assertIn("daemon init failed", text)
        self.assertRegex(text, r"ERROR \[NO_DAEMON\] daemon not running \(server=None\)\n\Z")


# ---------------------------------------------------------------------------
# RF5: secrets
# ---------------------------------------------------------------------------

class SecretTests(FrontEndCase):

    HEADER_SECRET = "Bearer hdr-5ecr3t-0001"
    ENV_SECRET = "env-5ecr3t-0002"
    CLIENT_SECRET = "cli-5ecr3t-0003"
    ARG_SECRET = "arg-5ecr3t-0004"

    def everything_but_stdout(self, done):
        log = self.read(self.cli_log) if os.path.exists(self.cli_log) else ""
        return done.err + log

    def test_RF5_add_keeps_values_out_of_the_log_and_the_error_stream(self):
        done = self.run_cli("add", "--name", "web", "--url", "https://example.invalid/mcp",
                            "--header", "Authorization: " + self.HEADER_SECRET,
                            *OAUTH_THREE, "--oauth-client-secret", self.CLIENT_SECRET)
        self.assertEqual(done.code, 0, done.out)
        done2 = self.run_cli("add", "--name", "kid", "--command", "c", "--env", "TOKEN=" + self.ENV_SECRET)
        self.assertEqual(done2.code, 0, done2.out)
        for secret in (self.HEADER_SECRET, self.ENV_SECRET, self.CLIENT_SECRET):
            self.assertNotIn(secret, self.everything_but_stdout(done))
            self.assertNotIn(secret, self.everything_but_stdout(done2))
        self.assertNotIn(self.CLIENT_SECRET, done.out)
        self.assertNotIn(self.CLIENT_SECRET, self.read(self.store))

    def test_RF5_a_refused_add_repeats_no_value(self):
        attempts = (
            ["--header", "Authorization: " + self.HEADER_SECRET, "--env", "TOKEN=" + self.ENV_SECRET],
            ["--name", "n", "--header", "Authorization: " + self.HEADER_SECRET,
             "--env", "TOKEN=" + self.ENV_SECRET],
            ["--name", "n", "--command", "c", "--env", "TOKEN=" + self.ENV_SECRET,
             "--oauth-client-secret", self.CLIENT_SECRET],
            ["--name", "n", "--url", "u", "--header", "Authorization: " + self.HEADER_SECRET,
             "--oauth-client-id", "cid", "--oauth-client-secret", self.CLIENT_SECRET],
            ["--name", "n", "--url", "u", "--header", "Authorization: " + self.HEADER_SECRET,
             "--startup-timeout", "never"],
        )
        for args in attempts:
            with self.subTest(args=args):
                done = self.run_cli("add", *args)
                self.assertEqual(done.code, 1)
                everything = done.out + self.everything_but_stdout(done)
                for secret in (self.HEADER_SECRET, self.ENV_SECRET, self.CLIENT_SECRET):
                    self.assertNotIn(secret, everything)

    def test_RF5_tool_arguments_stay_out_of_the_log_when_a_call_fails(self):
        self.serve(lambda line, connection: reply_failed("tool went wrong", "MCP_ERROR", "srv"))
        done = self.run_cli("call", "srv", "do", "--input", json.dumps({"password": self.ARG_SECRET}),
                            "token=" + self.ENV_SECRET)
        self.assert_failure(done, "MCP_ERROR", "tool went wrong", "srv")
        self.pretend.answer = lambda line, connection: HANDED
        lost = self.run_cli("call", "srv", "do", "token=" + self.ENV_SECRET)
        self.assert_failure(lost, "RESPONSE_LOST", LOST_TEXT, "srv")
        for secret in (self.ARG_SECRET, self.ENV_SECRET):
            self.assertNotIn(secret, done.out + lost.out + self.everything_but_stdout(done))

    def test_RF5_input_that_is_not_json_is_not_quoted_back(self):
        done = self.run_cli("call", "srv", "do", "--input", '{"password": "%s"' % self.ARG_SECRET)
        self.assert_failure(done, "PARSE_ERROR", server="srv", prefix="invalid --input JSON: ")
        self.assertNotIn(self.ARG_SECRET, done.out + self.everything_but_stdout(done))

    def test_RF5_results_and_stored_entries_are_never_logged(self):
        self.put_store({"web": {"url": "u", "headers": {"Authorization": self.HEADER_SECRET}},
                        "kid": {"command": "c", "env": {"TOKEN": self.ENV_SECRET}}})
        self.serve_result({"server": "web", "tool": "t", "result": {"text": self.ARG_SECRET}})
        for args in (["info", "web"], ["info", "kid"], ["call", "web", "t"], ["disable", "web"],
                     ["enable", "kid"], ["remove", "web"], ["info", "web"], ["enable", "web"]):
            done = self.run_cli(*args)
            self.assertEqual(done.err, "")
        log = self.read(self.cli_log)
        for secret in (self.HEADER_SECRET, self.ENV_SECRET, self.ARG_SECRET):
            self.assertNotIn(secret, log)

    def test_RF5_references_are_shown_as_written(self):
        self.put_store({"web": {"url": "u", "headers": {"Authorization": "Bearer $$TOKEN",
                                                        "X-A": "$$TOKEN", "X-B": "${TOKEN}",
                                                        "X-C": "$TOKEN", "X-D": "$${TOKEN}",
                                                        "X-E": "lit$TOKEN"}}})
        shown = self.run_cli("info", "web").value()["config"]["headers"]
        self.assertEqual(shown, {"Authorization": HIDDEN, "X-A": "$$TOKEN", "X-B": "${TOKEN}",
                                 "X-C": "$TOKEN", "X-D": "$${TOKEN}", "X-E": HIDDEN})

    def test_A22_hidden_keeps_the_stored_value_of_that_name(self):
        self.put_store({"web": {"url": "u", "headers": {"Authorization": self.HEADER_SECRET}},
                        "kid": {"command": "c", "env": {"TOKEN": self.ENV_SECRET}}})
        done = self.run_cli("add", "--name", "web", "--url", "u2", "--header", "Authorization: " + HIDDEN,
                            "--note", "moved")
        self.assertEqual(done.code, 0, done.out)
        self.assertEqual(self.stored()["web"], {"enabled": True, "note": "moved", "url": "u2",
                                                "headers": {"Authorization": self.HEADER_SECRET}})
        done = self.run_cli("add", "--name", "kid", "--command", "c", "--env", "TOKEN=" + HIDDEN)
        self.assertEqual(done.code, 0, done.out)
        self.assertEqual(self.stored()["kid"]["env"], {"TOKEN": self.ENV_SECRET})

    def test_A22_hidden_without_a_stored_value_is_refused(self):
        self.put_store({"web": {"url": "u", "headers": {"Other": "x"}}})
        for args, text in (
                (["--name", "web", "--url", "u", "--header", "Authorization: " + HIDDEN],
                 "--header Authorization: <hidden> keeps a stored value, but there is none; "
                 "give the real value"),
                (["--name", "new", "--command", "c", "--env", "TOKEN=" + HIDDEN],
                 "--env TOKEN=<hidden> keeps a stored value, but there is none; give the real value")):
            with self.subTest(args=args):
                done = self.run_cli("add", *args)
                self.assert_failure(done, "PARSE_ERROR", text, args[1])
        self.assertEqual(self.stored(), {"web": {"url": "u", "headers": {"Other": "x"}}})

    def test_A22_hidden_keeps_nothing_for_another_destination(self):
        self.put_store({"web": {"url": "https://one.example/mcp", "headers": {"Authorization": "t-1"}},
                        "kid": {"command": "c", "env": {"TOKEN": "t-2"}}})
        moved = self.run_cli("add", "--name", "web", "--url", "https://elsewhere.example/mcp",
                             "--header", "Authorization: " + HIDDEN)
        self.assert_failure(moved, "PARSE_ERROR",
                            "--header Authorization: <hidden> cannot keep the stored value: the "
                            "server's address changed; give the real value", "web")
        other = self.run_cli("add", "--name", "kid", "--command", "other", "--env", "TOKEN=" + HIDDEN)
        self.assert_failure(other, "PARSE_ERROR",
                            "--env TOKEN=<hidden> cannot keep the stored value: the server's "
                            "command changed; give the real value", "kid")
        path = self.run_cli("add", "--name", "web", "--url", "https://ONE.example/other",
                            "--header", "authorization: " + HIDDEN)
        self.assertEqual(path.code, 0, path.out)  # same host, other path; names match in any case
        self.assertEqual(self.stored()["web"]["headers"], {"authorization": "t-1"})

    def test_A22_hidden_keeps_nothing_for_another_scheme_or_other_arguments(self):
        self.put_store({"web": {"url": "https://api.example/mcp", "headers": {"Authorization": "t-1"}},
                        "kid": {"command": "npx", "args": ["-y", "one"], "env": {"TOKEN": "t-2"}}})
        plain = self.run_cli("add", "--name", "web", "--url", "http://api.example/mcp",
                             "--header", "Authorization: " + HIDDEN)
        self.assert_failure(plain, "PARSE_ERROR",
                            "--header Authorization: <hidden> cannot keep the stored value: the "
                            "server's address changed; give the real value", "web")
        other = self.run_cli("add", "--name", "kid", "--command", "npx", "--args", "-y other",
                             "--env", "TOKEN=" + HIDDEN)
        self.assert_failure(other, "PARSE_ERROR",
                            "--env TOKEN=<hidden> cannot keep the stored value: the server's "
                            "command changed; give the real value", "kid")
        same = self.run_cli("add", "--name", "web", "--url", "https://api.example:443/other",
                            "--header", "Authorization: " + HIDDEN)
        self.assertEqual(same.code, 0, same.out)  # 443 is https's own port
        kept = self.run_cli("add", "--name", "kid", "--command", "npx", "--args", "-y one",
                            "--env", "TOKEN=" + HIDDEN)
        self.assertEqual(kept.code, 0, kept.out)
        self.assertEqual(self.stored()["kid"]["env"], {"TOKEN": "t-2"})

    def test_A22_hidden_over_a_store_that_cannot_be_read_says_so(self):
        os.makedirs(self.store)
        done = self.run_cli("add", "--name", "web", "--url", "u", "--header", "A: " + HIDDEN)
        self.assert_failure(done, "MCP_ERROR", server="web", prefix="servers.json could not be read (")

    def test_RF5_add_and_info_hide_header_and_environment_values(self):
        done = self.run_cli("add", "--name", "web", "--url", "u",
                            "--header", "Authorization: " + self.HEADER_SECRET)
        self.assertEqual(done.code, 0, done.out)
        self.assertNotIn(self.HEADER_SECRET, done.out)
        self.assertEqual(done.value()["config"]["headers"], {"Authorization": HIDDEN})
        self.assertEqual(self.stored()["web"]["headers"], {"Authorization": self.HEADER_SECRET})
        done = self.run_cli("add", "--name", "kid", "--command", "c", "--env", "TOKEN=" + self.ENV_SECRET)
        self.assertNotIn(self.ENV_SECRET, done.out)
        self.assertEqual(done.value()["config"]["env"], {"TOKEN": HIDDEN})
        self.put_store({"web": {"url": "u", "headers": {"Authorization": self.HEADER_SECRET}, "x": 1},
                        "kid": {"command": "c", "env": {"TOKEN": self.ENV_SECRET}},
                        "odd": {"command": "c", "env": ["not", "an", "object"]}})
        for name in ("web", "kid"):
            done = self.run_cli("info", name)
            self.assertEqual(done.code, 0, done.out)
            for secret in (self.HEADER_SECRET, self.ENV_SECRET):
                self.assertNotIn(secret, done.out)
        self.assertEqual(self.run_cli("info", "web").value()["config"],
                         {"url": "u", "headers": {"Authorization": HIDDEN}, "x": 1})
        self.assertEqual(self.run_cli("info", "odd").value()["config"],
                         {"command": "c", "env": ["not", "an", "object"]})


if __name__ == "__main__":
    unittest.main()
