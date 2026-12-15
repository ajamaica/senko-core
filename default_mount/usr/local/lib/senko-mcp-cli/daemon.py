"""The background half of the MCP client.

Written from docs/cleanroom/shared/mcp-cli-daemon.md; the rule ids in the
comments (W6, P15, C23, ...) point into that document.

A launcher turns a process into the daemon by building a `DaemonServer` and
calling `run()`. The daemon listens on a loopback TCP port, takes one JSON
request per connection and answers it with one JSON reply. Between requests
it keeps one connection per MCP server: a child process spoken to over its
standard input and output, or an `HTTPTransport`. Connections that have not
been used for a while are dropped by a periodic sweep, and once nothing has
been held for long enough the daemon leaves.

Three kinds of thread exist while `run()` is active: the caller's thread
accepts clients, each client is served on a thread of its own, and one more
thread does the sweeps. Two kinds of lock keep them apart: a re-entrant lock
per server name, held for everything done for that server, and one short
lock around the pool's bookkeeping that is never held across a wait.
"""
import copy
import fcntl
import hmac
import json
import logging
import os
import secrets
import select
import signal
import socket
import subprocess
import tempfile
import threading
import time

from transport.http import HTTPTransport, MCPError, expand_env
from utils import config
from utils import deps

TTL_SECONDS = 600
WATCHDOG_INTERVAL = 30
DAEMON_EXIT_GRACE = 60
RPC_TIMEOUT = 300.0
CONN_TIMEOUT = 310.0
REQUEST_TIMEOUT = 30.0  # W15: the whole request line must arrive within this
MAX_REQUEST_BYTES = 4 * 1024 * 1024  # W17
MAX_CLIENTS = 16  # W18: connections served at once; a machine has 32 tasks in all
MAX_LINE_BYTES = 16 * 1024 * 1024  # C27: longest line taken from a child

# G1: records go through this logger and up to whatever the launcher set up;
# the module-level logging calls would install a handler of their own.
_log = logging.getLogger(__name__)

_PING_TIMEOUT = 10
_STOP_STEP = 5
_EXIT_TICK = 0.5  # C19: how often a silent child is looked at
_WRITE_PAUSE = 0.005  # C20: between a refused write and the next try
_ACCEPT_TICK = 1.0
_DRAIN_SECONDS = 1.0  # L11: how long a stopping daemon still answers late clients
_HANDED = b'{"handed": true}\n'  # W20
_GO = b'{"go": true}'  # W20: the client's answer to the handed line
_GO_TIMEOUT = 10.0  # W20: how long the go-ahead may take
_HELLO = {
    "protocolVersion": "2025-06-18",
    "capabilities": {},
    "clientInfo": {"name": "senko-mcp-cli", "version": "1.0.0"},
}
# P7: after one of these the server may be in any state, so its connection goes.
_FATAL_CODES = ("STDIO_CRASH", "TIMEOUT")


def _reply_bytes(reply):
    """W2, W14: one UTF-8 line. A text UTF-8 cannot hold (half of a surrogate
    pair) is sent as a JSON escape instead, so every reply can be written."""
    try:
        return (json.dumps(reply, ensure_ascii=False) + "\n").encode("utf-8")
    except UnicodeEncodeError:
        return (json.dumps(reply, ensure_ascii=True) + "\n").encode("ascii")


def _remove_state_if_ours(path, key):
    """L3: remove the state file unless another daemon has replaced it since."""
    try:
        with open(path, "r", encoding="utf-8") as source:
            state = json.load(source)
    except FileNotFoundError:
        return
    except (OSError, ValueError):
        state = None
    if isinstance(state, dict) and state.get("key") != key:
        return  # L2: another daemon's now
    try:
        os.unlink(path)
    except OSError:
        pass


class _TooLarge(Exception):
    """A request line longer than MAX_REQUEST_BYTES."""


class _Deaf(Exception):
    """A child that stopped reading its input before a message was written."""


class _Overdue(Exception):
    """No answer from a child within the time allowed."""


class _ChildConnection:
    """One running child server and the two pipes to it."""

    def __init__(self, name, entry, on_spawn=None):
        self.name = name
        self.last_activity = time.time()
        self._numbered = 0
        self._unread = bytearray()
        self._scanned = 0
        self._output_ended = False
        self._closed = False

        command = entry.get("command")
        limit, warning = config.resolve_startup_timeout(entry)  # C14
        if warning:
            _log.warning("[%s] %s", name, warning)  # C15
        environment = dict(os.environ)  # C2: as it is at this start
        for key, value in (entry.get("env") or {}).items():
            environment[key] = expand_env(value)
        argv = [command, *(entry.get("args") or [])]  # C1: no shell, nothing expanded

        try:
            deps.ensure_command(command)
        except Exception as problem:  # C6: whatever it does, the start goes ahead
            _log.warning("[%s] dependency helper failed (%s)", name, type(problem).__name__)
        try:
            self._child = subprocess.Popen(
                argv,
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
                stderr=subprocess.DEVNULL,  # C4
                env=environment,
                start_new_session=True,  # C5
                bufsize=0,
            )
        except FileNotFoundError:
            raise MCPError("CONNECTION_ERROR", f"command not found: {command}") from None
        except OSError as problem:
            raise MCPError("CONNECTION_ERROR", str(problem)) from None  # C25: the whole text
        _log.info("[%s] child server started, pid %d", name, self._child.pid)

        self._watch = select.poll()
        self._watch.register(self._child.stdout.fileno(), select.POLLIN)
        # C20: writes never block; a child that stops reading is waited for
        # only as long as the request's own limit.
        os.set_blocking(self._child.stdin.fileno(), False)
        try:
            if on_spawn is not None:
                on_spawn(self)  # L5: from here a stop can abort this start
            self._greet(limit)
        except BaseException:
            self.close()
            raise

    # -- what the pool and the daemon use ------------------------------------

    def is_alive(self):
        return self._child.poll() is None

    def list_tools(self):
        result = self._request("tools/list", None)
        if not result:
            return []  # C9
        tools = result.get("tools") if isinstance(result, dict) else ()
        if tools is None:
            return []  # C10
        if not isinstance(tools, list):
            raise MCPError("PARSE_ERROR", "the server's tool list is not a list")  # C10
        return tools

    def call_tool(self, tool, arguments):
        return self._request("tools/call", {"name": tool, "arguments": arguments})

    def ping(self):
        # O16: a protocol ping with a shorter wait. Any answer shows the child
        # is there and reading, an error answer from an older server included.
        try:
            self._request("ping", None, _PING_TIMEOUT)
        except MCPError as failure:
            if failure.code == "TIMEOUT":
                # Some servers drop methods they do not know without a word;
                # one that still lists its tools is alive and stays.
                self._request("tools/list", None, _PING_TIMEOUT)
            elif failure.code not in ("MCP_ERROR", "PARSE_ERROR"):
                raise

    def abort(self):
        """L5: end a start in progress from another thread. The starting thread
        sees the output end, fails, and puts the rest away itself."""
        self._signal_group(signal.SIGTERM)

    def close(self):
        """C23: close its input, give it time, then SIGTERM, then SIGKILL, each
        to the child's whole process group; whatever the child left running in
        its group gets SIGTERM once the child is gone."""
        if self._closed:
            return
        self._closed = True
        _log.info("[%s] stopping child server", self.name)
        child = self._child
        self._shut(child.stdin)
        try:
            child.wait(_STOP_STEP)
        except subprocess.TimeoutExpired:
            self._signal_group(signal.SIGTERM)
            try:
                child.wait(_STOP_STEP)
            except subprocess.TimeoutExpired:
                self._signal_group(signal.SIGKILL)
                child.wait()
        self._signal_group(signal.SIGTERM)  # leftovers of the child's own making
        self._shut(child.stdout)

    def _signal_group(self, number):
        """The child leads its own session (C5), so its pid names its group."""
        try:
            os.killpg(self._child.pid, number)
        except OSError:
            if number == signal.SIGKILL and self._child.poll() is None:
                self._child.kill()
            elif number == signal.SIGTERM and self._child.poll() is None:
                self._child.terminate()

    @staticmethod
    def _shut(pipe):
        try:
            pipe.close()
        except OSError:
            pass

    # -- messages --------------------------------------------------------------

    def _greet(self, limit):
        """C7: the hello as request 1, then the notice once it is answered."""
        try:
            self._ask("initialize", _HELLO, limit)  # C11: the result is not looked at
        except _Deaf:
            raise MCPError("TIMEOUT", f"[{self.name}] child stopped reading its input") from None
        except _Overdue:
            suggestion = int(max(limit * 2, 120))
            raise MCPError(
                "TIMEOUT",
                f"[{self.name}] initialization timed out after {limit}s. "
                "This server may still be starting. "
                f"Set mcpServers.{self.name}.startupTimeoutSeconds to e.g. {suggestion} "
                "for slow-starting servers.",
            ) from None
        self._send({"jsonrpc": "2.0", "method": "notifications/initialized"}, limit)

    def _request(self, method, params, limit=None):
        if limit is None:
            limit = RPC_TIMEOUT
        try:
            return self._ask(method, params, limit)
        except _Deaf:
            raise MCPError("TIMEOUT", f"[{self.name}] child stopped reading its input") from None
        except _Overdue:
            raise MCPError("TIMEOUT", f"[{self.name}] no reply after {limit}s") from None  # C26

    def _ask(self, method, params, limit):
        """Send one numbered request and give back the result of its answer."""
        self._numbered += 1
        number = self._numbered
        message = {"jsonrpc": "2.0", "id": number, "method": method}
        if params is not None:
            message["params"] = params
        deadline = time.monotonic() + limit  # C26: sending and waiting together
        self._write(message, deadline)
        answer = self._answer_to(number, deadline)

        error = answer.get("error")
        if not error:  # C21: null and {} are no error
            return answer.get("result")
        if not isinstance(error, dict):
            raise MCPError("PARSE_ERROR", "the server's answer has an error member that is not an object")  # C22
        if "message" in error:
            raise MCPError("MCP_ERROR", error["message"])
        raise MCPError("MCP_ERROR", json.dumps(error))

    def _send(self, message, limit):
        try:
            self._write(message, time.monotonic() + limit)
        except _Deaf:
            raise MCPError("TIMEOUT", f"[{self.name}] child stopped reading its input") from None

    def _write(self, message, deadline):
        """C8: one ASCII line on the child's input, all of it by `deadline`."""
        rest = memoryview((json.dumps(message) + "\n").encode("ascii"))
        try:
            target = self._child.stdin.fileno()
            room = None
            while rest:
                try:
                    rest = rest[os.write(target, rest):]
                    continue
                except BlockingIOError:
                    pass
                if room is None:
                    room = select.poll()
                    room.register(target, select.POLLOUT)
                left = deadline - time.monotonic()
                if left <= 0 or not room.poll(left * 1000):
                    raise _Deaf()
                # C20: room was reported, yet the write may still be refused
                # (the runtime takes a small write whole or not at all), so
                # pause briefly instead of asking again at once.
                time.sleep(_WRITE_PAUSE)
        except (OSError, ValueError):
            raise MCPError("STDIO_CRASH", f"[{self.name}] child closed stdin") from None  # C20

    def _answer_to(self, number, deadline):
        """C17: skip everything that is not the object carrying our number."""
        while True:
            line = self._next_line(deadline)
            # C19: the output is UTF-8 whatever the locale; a byte that is not
            # becomes U+FFFD instead of ending the wait.
            text = None if line is None else line.decode("utf-8", errors="replace").strip()
            if text is None:
                raise MCPError("STDIO_CRASH", f"[{self.name}] process exited before replying")  # C19
            if not text:
                continue
            try:
                candidate = json.loads(text)
            except ValueError:
                continue
            if not isinstance(candidate, dict):
                continue  # C18: a stray JSON value is skipped like any other line
            if "method" in candidate:
                if "id" in candidate:
                    self._answer_server(candidate)  # C17: a request from the server
                continue
            if candidate.get("id") == number:
                return candidate

    def _answer_server(self, request):
        """C17: a ping is answered; anything else the client cannot do."""
        reply = {"jsonrpc": "2.0", "id": request["id"]}
        if request["method"] == "ping":
            reply["result"] = {}
        else:
            reply["error"] = {"code": -32601, "message": "Method not found"}
        self._send(reply, _PING_TIMEOUT)

    def _next_line(self, deadline):
        """The next line of the child's output as bytes; None when it has ended."""
        source = self._child.stdout.fileno()
        while True:
            cut = self._unread.find(b"\n", self._scanned)
            if cut >= 0:
                line = bytes(self._unread[:cut])
                del self._unread[:cut + 1]
                self._scanned = 0
                return line
            self._scanned = len(self._unread)
            if len(self._unread) > MAX_LINE_BYTES:
                limit = MAX_LINE_BYTES
                raise MCPError("STDIO_CRASH", f"[{self.name}] sent a line longer than {limit} bytes")  # C27
            if self._output_ended:
                if not self._unread:
                    return None
                line = bytes(self._unread)
                self._unread.clear()
                self._scanned = 0
                return line
            left = deadline - time.monotonic()
            if left <= 0:
                raise _Overdue()
            if not self._watch.poll(min(left, _EXIT_TICK) * 1000):
                if self._child.poll() is not None:
                    self._output_ended = True  # C19: gone, though its output is held open
                continue
            try:
                chunk = os.read(source, 65536)
            except OSError:
                chunk = b""
            if chunk:
                self._unread += chunk
            else:
                self._output_ended = True


class _WebConnection:
    """P26: one HTTPTransport, built without contacting the server."""

    def __init__(self, name, entry):
        self.last_activity = time.time()
        self.transport = HTTPTransport(entry, name)

    def is_alive(self):
        return True

    def list_tools(self):
        return self.transport.list_tools()

    def call_tool(self, tool, arguments):
        return self.transport.call_tool(tool, arguments)

    def ping(self):
        self.transport.ping()  # O17

    def close(self):
        pass  # nothing to stop: forgetting the transport is all there is


def _is_text_list(value):
    return isinstance(value, list) and all(isinstance(item, str) for item in value)


def _is_text_map(value):
    return isinstance(value, dict) and all(isinstance(item, str) for item in value.values())


def _entry_problem(name, entry):
    """P24, P25: why `entry` cannot be started, or None. Only the fields the
    chosen kind of server uses are judged, and no value is quoted."""
    if config.is_stdio(entry):
        fields = (("command", lambda value: isinstance(value, str)),
                  ("args", lambda value: value is None or _is_text_list(value)),
                  ("env", lambda value: value is None or _is_text_map(value)))
    elif config.is_http(entry):
        fields = (("url", lambda value: isinstance(value, str)),
                  ("headers", lambda value: value is None or _is_text_map(value)))
    else:
        return f"server '{name}' has neither a url nor a command"
    for field, fits in fields:
        if not fits(entry.get(field)):
            return f"server '{name}': {field} has the wrong type"
    return None


class _Pool:
    """The connections held, at most one per server name.

    `on_use` and `on_empty` are told, under the bookkeeping lock, when the
    pool is being used and when a sweep finds a used pool empty (P18, P19).
    Neither may block.
    """

    def __init__(self, on_use, on_empty):
        self._on_use = on_use
        self._on_empty = on_empty
        self._guard = threading.Lock()
        self._locks = {}
        self._held = {}  # name -> (connection, the entry it was built from)
        self._starting = 0
        self._spawning = {}  # name -> child connection still being greeted (L5)
        self._closed = False

    def _server_lock(self, name):
        with self._guard:
            lock = self._locks.get(name)
            if lock is None:
                lock = self._locks[name] = threading.RLock()
            return lock

    def _make_session(self, name, entry):
        if config.is_stdio(entry):  # P23: a command wins over a URL
            return _ChildConnection(name, entry, lambda child: self._spawned(name, child))
        return _WebConnection(name, entry)  # P24: also when there is neither

    def get(self, name):
        with self._server_lock(name):
            entry = config.get_server(name)  # P2: read again for every use
            if entry is None:
                self.discard(name)
                raise MCPError("NOT_FOUND", f"server '{name}' not found")
            if not isinstance(entry, dict):  # P25
                self.discard(name)
                raise MCPError("PARSE_ERROR", f"server '{name}' is not a JSON object")
            if not entry.get("enabled", True):  # P3
                self.discard(name)
                raise MCPError("DISABLED", f"server '{name}' is disabled")
            problem = _entry_problem(name, entry)  # P24, P25
            if problem:
                self.discard(name)
                raise MCPError("PARSE_ERROR", problem)

            with self._guard:
                if self._closed:  # P21: only after the entry has been judged
                    raise MCPError("SHUTDOWN", "MCP daemon is stopping")
                connection, built_from = self._held.get(name, (None, None))
            if connection is not None:
                if connection.is_alive() and built_from == entry:  # P4, P6
                    with self._guard:
                        self._on_use()
                    return connection
                self.discard(name)
            return self._start(name, entry)

    def _start(self, name, entry):
        """Build the connection for `name`; the caller holds the server's lock."""
        with self._guard:
            if self._closed:
                raise MCPError("SHUTDOWN", "MCP daemon is stopping")
            self._starting += 1
            self._on_use()
        kept = False
        connection = None
        try:
            built_from = copy.deepcopy(entry)
            connection = self._make_session(name, entry)
        except MCPError:
            with self._guard:
                stopped = self._closed
            if stopped:  # L5: the start was cut short by the stop
                raise MCPError("SHUTDOWN", "MCP daemon stopped during server startup") from None
            raise
        finally:
            with self._guard:
                self._starting -= 1
                self._spawning.pop(name, None)
                if connection is not None and not self._closed:
                    self._held[name] = (connection, built_from)
                    self._on_use()
                    kept = True
        if not kept:
            connection.close()  # P22
            raise MCPError("SHUTDOWN", "MCP daemon stopped during server startup")
        return connection

    def _spawned(self, name, child):
        with self._guard:
            if not self._closed:
                self._spawning[name] = child
                return
        raise MCPError("SHUTDOWN", "MCP daemon stopped during server startup")

    def discard(self, name, only=None):
        """Forget the connection for `name` and stop it; `only` names which one."""
        with self._server_lock(name):
            with self._guard:
                connection = self._held.get(name, (None, None))[0]
                if connection is None or (only is not None and connection is not only):
                    return
                del self._held[name]
            connection.close()

    def gc(self):
        def spent(connection):
            if not connection.is_alive():  # P16
                return True
            return time.time() - connection.last_activity > TTL_SECONDS  # P15, N7

        with self._guard:
            suspects = [(name, pair[0]) for name, pair in self._held.items() if spent(pair[0])]
        for name, connection in suspects:
            # P15: wait for whatever the server is doing, then look again; a
            # connection that was used or replaced meanwhile is left alone.
            with self._server_lock(name):
                with self._guard:
                    current = self._held.get(name, (None, None))[0]
                if current is not connection or not spent(connection):
                    continue
                if not connection.is_alive():
                    _log.warning("[%s] child server had ended; dropping it", name)
                self.discard(name, connection)
        with self._guard:
            count = len(self._held) + self._starting
            if count:
                self._on_use()
            else:  # P18: an empty pool starts the clock, used before or not
                self._on_empty()
            return count

    def alive_servers(self):
        with self._guard:
            return list(self._held)

    def starting(self):
        with self._guard:
            return self._starting

    def shutdown(self):
        with self._guard:
            self._closed = True
            names = list(self._held)
            starting = list(self._spawning.values())
        for child in starting:
            child.abort()  # L5: a start in progress ends now, not after its limit
        for name in names:
            self.discard(name)  # waits for an operation in flight (L5)


class DaemonServer:
    def __init__(self, state_file, chat=None, published=None):
        # L1, W16: one file tells clients the port, the key every request must
        # carry, and (for people reading it) the pid. The port is reachable by
        # anything on the device's loopback address; the key keeps other apps
        # out. Inside the guest every process could read the file anyway.
        self._state_file = state_file
        self._state_lock = None  # L1: the open state file, flocked for the daemon's life
        self._key = secrets.token_urlsafe(32)
        # W19: the chat whose environment and folders this daemon's servers
        # run with; a request from another chat is refused.
        self._chat = chat
        self._published = published  # called once the state file is in place
        self._empty_since = None
        self._stop = threading.Event()
        self._stopping = False  # L11: set once the stop is decided
        self._tally = threading.Condition()
        self._answering = 0
        self._clients = 0  # W18, under self._tally
        self.pool = _Pool(self._clock_off, self._clock_on)

    # -- the exit clock ----------------------------------------------------------

    def _clock_off(self):
        self._empty_since = None

    def _clock_on(self):
        if self._empty_since is None:
            self._empty_since = time.monotonic()

    # -- one request ---------------------------------------------------------------

    def handle_request(self, data, handed=None):
        """One request, one reply. For a call, `handed` is called just before
        the tool is handed to its server (W20)."""
        self._clock_off()  # P19: any request counts as use of the daemon
        cmd = data.get("cmd", "")
        server = data.get("server", "")
        if self._stopping:
            # L11: nothing new is started once the stop is decided.
            return {"ok": False, "error": "MCP daemon is stopping", "code": "SHUTDOWN", "server": server}
        try:
            return {"ok": True, "result": self._result_for(cmd, server, data, handed)}
        except MCPError as failure:
            code, text = failure.code, failure.message
            if code == "MCP_ERROR" and isinstance(text, str) and "not found" in text.lower():
                code = "TOOL_NOT_FOUND"  # E1
            return {"ok": False, "error": text, "code": code, "server": server}
        except Exception as problem:  # E3: answered, recorded, and the daemon carries on
            _log.exception("request %r failed unexpectedly", cmd)
            return {"ok": False, "error": str(problem), "code": "MCP_ERROR", "server": server}

    def _result_for(self, cmd, server, data, handed=None):
        if cmd == "hello":
            return {"hello": True}  # S1 of the front end: a keyed no-op
        if cmd == "list":
            return self._listing(data.get("all"))
        if cmd == "tools":
            tools = self._operate(server, cmd, lambda held: held.list_tools(),
                                  again=True, fresh=data.get("refresh"))
            return {"server": server, "tools": tools, "count": len(tools)}
        if cmd == "call":
            tool = data.get("tool", "")
            arguments = data.get("args") or {}  # O14
            result = self._operate(server, cmd, lambda held: held.call_tool(tool, arguments),
                                   before=handed)
            return {"server": server, "tool": tool, "result": result}
        if cmd == "ping":
            began = time.monotonic()
            self._operate(server, cmd, lambda held: held.ping(), again=True)
            return {"server": server, "ok": True,
                    "elapsed_ms": int((time.monotonic() - began) * 1000)}
        if cmd == "shutdown":
            self._begin_stop()  # O18: run() notices and puts everything away
            return {"shutdown": True}
        raise MCPError("PARSE_ERROR", f"unknown cmd: {cmd}")  # W8

    def _listing(self, everything):
        held = set(self.pool.alive_servers())  # O6: held, not checked for health
        rows = []
        for name, entry in config.get_servers().items():
            if not isinstance(entry, dict):
                # O9: named, so it can be found and fixed, and never usable.
                rows.append({"name": name, "enabled": False, "transport": "invalid",
                             "target": None, "note": None, "alive": False})
                continue
            enabled = entry.get("enabled", True)
            if not (enabled or everything):
                continue
            # O4: the same choice the pool makes (P23): a command wins.
            if config.is_stdio(entry):
                kind, target = "stdio", entry.get("command")
            elif config.is_http(entry):
                kind, target = "http", entry.get("url")
            else:
                kind, target = "unknown", None
            rows.append({
                "name": name,
                "enabled": enabled,
                "transport": kind,
                "target": target,
                "note": entry.get("note"),
                "alive": name in held,
            })
        return {"servers": rows, "count": len(rows)}

    def _operate(self, name, cmd, action, again=False, fresh=False, before=None):
        """Run `action` on the connection for `name`, all under its lock (P13)."""
        pool = self.pool
        with pool._server_lock(name):
            if fresh:
                pool.discard(name)  # O12: before the entry is even looked up
            while True:
                held = pool.get(name)  # a start that fails is final (C16)
                held.last_activity = time.time()  # P17
                if before is not None:
                    before()  # W20: from here on the operation may have effects
                try:
                    return action(held)
                except MCPError as failure:
                    if failure.code not in _FATAL_CODES:
                        raise  # P11: the connection stays
                    pool.discard(name, held)  # P7
                    if not again:
                        raise  # the tool may have run; never sent twice
                    again = False
                    _log.warning("[%s] %s failed with %s; trying once more on a new connection",
                                    name, cmd, failure.code)  # P8

    # -- the socket ------------------------------------------------------------------

    def run(self):
        # L4: in place before anything is published, so that a stop asked for
        # at any moment still puts the files away.
        for number in (signal.SIGTERM, signal.SIGHUP):
            signal.signal(number, lambda *_: self._stop.set())
        listener = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        listener.bind(("127.0.0.1", 0))
        listener.listen()
        try:
            try:
                self._take_clients(listener)
            except KeyboardInterrupt:
                pass
            finally:
                # L11: no client waits in the backlog while the stop goes on.
                listener.close()
                self._wind_down()
        finally:
            # L3: whatever went wrong above, the socket and our state file go.
            # A file that now names another daemon is that daemon's (L2).
            listener.close()
            _remove_state_if_ours(self._state_file, self._key)
            self._let_go_of_state()
        _log.info("MCP daemon stopped")

    def _take_clients(self, listener):
        """L1: publish port and key, then accept until told to stop."""
        port = listener.getsockname()[1]
        self._publish_state(port)
        if self._published is not None:
            self._published()
        _log.info("MCP daemon listening on 127.0.0.1 port %d, pid %d", port, os.getpid())

        threading.Thread(target=self._sweep_until_stopped, name="mcp-sweep", daemon=True).start()
        listener.settimeout(_ACCEPT_TICK)
        drain_until = None
        while True:
            if drain_until is None and self._stop.is_set():
                # L11: new commands find no state file and start a fresh
                # daemon; clients already on their way are still answered.
                self._begin_stop()
                drain_until = time.monotonic() + _DRAIN_SECONDS
                listener.settimeout(0.1)
            if drain_until is not None and time.monotonic() >= drain_until:
                break
            try:
                link = listener.accept()[0]
            except TimeoutError:
                continue
            except OSError as problem:
                # L10: no second try; the daemon leaves in the orderly way.
                # The stop event is left alone here: this thread also runs the
                # SIGTERM handler, which sets it, and the event's lock is not
                # re-entrant. Nothing after the loop reads the event.
                _log.warning("cannot take new clients (%s)", type(problem).__name__)
                break
            with self._tally:
                crowded = self._clients >= MAX_CLIENTS
                if not crowded:
                    self._clients += 1
            if crowded:
                self._turn_away(link)
                continue
            try:
                threading.Thread(target=self._serve, args=(link,), daemon=True).start()
            except RuntimeError:
                # W18: the machine is out of tasks; say so instead of closing
                # unanswered, which a client could take for a lost reply.
                with self._tally:
                    self._clients -= 1
                self._turn_away(link)

    def _publish_state(self, port):
        """L1: port, key and pid in one new file swapped in whole, so a reader
        never sees the port of one daemon with the key of another."""
        folder = os.path.dirname(self._state_file) or "."
        os.makedirs(folder, exist_ok=True)
        descriptor, side = tempfile.mkstemp(prefix=".mcp-state.", dir=folder)
        try:
            # L1: locked before it can be seen, so a command of this machine
            # always recognises it as its own daemon's (front-end spec, S1).
            fcntl.flock(descriptor, fcntl.LOCK_EX)
            text = json.dumps({"port": port, "key": self._key, "pid": os.getpid()})
            os.write(descriptor, text.encode("ascii"))
            os.replace(side, self._state_file)
            self._state_lock = descriptor
        except BaseException:
            os.close(descriptor)
            try:
                os.unlink(side)
            except OSError:
                pass
            raise

    def _begin_stop(self):
        """L11: the state file goes first, then the stop itself."""
        self._stopping = True
        _remove_state_if_ours(self._state_file, self._key)
        self._let_go_of_state()
        self._stop.set()

    def _let_go_of_state(self):
        """L11: from now on a new daemon may start in this machine."""
        descriptor, self._state_lock = self._state_lock, None
        if descriptor is not None:
            try:
                fcntl.flock(descriptor, fcntl.LOCK_UN)
            except OSError:
                pass
            os.close(descriptor)

    def _admitted(self, request):
        given = request.get("key")
        return isinstance(given, str) and hmac.compare_digest(
            given.encode("utf-8", "surrogatepass"), self._key.encode("ascii"))

    def _wind_down(self):
        """Drop every connection and let the replies still owed go out."""
        _log.info("MCP daemon stopping")
        self.pool.shutdown()
        # L5: the process ends as soon as run() returns, so every reply still
        # owed is sent first; starts in progress were cut short above.
        with self._tally:
            while self._answering > 0:
                self._tally.wait(0.1)

    def _sweep_until_stopped(self):
        while not self._stop.wait(WATCHDOG_INTERVAL):
            try:
                self.pool.gc()
            except Exception:
                _log.exception("sweep failed")
            since = self._empty_since
            if since is not None and time.monotonic() - since >= DAEMON_EXIT_GRACE:  # L6
                _log.info("no server in use for %s seconds", DAEMON_EXIT_GRACE)
                self._begin_stop()

    @staticmethod
    def _mark_handed(link):
        """W20: ask the client whether the tool may now go to its server.

        The tool runs only once the client has answered the handed line with
        the go-ahead, so a client that left (or timed out) before that knows
        for certain that nothing ran. After the go-ahead, a client that
        leaves no longer cancels the call (W13)."""
        refused = MCPError("NOT_RUN", "the client left before the tool was handed to its "
                                      "server; nothing was run")
        try:
            link.sendall(_HANDED)
            link.settimeout(_GO_TIMEOUT)
            answer = b""
            while b"\n" not in answer and len(answer) <= len(_GO):
                piece = link.recv(64)
                if not piece:
                    raise refused
                answer += piece
        except socket.timeout:
            # The client is still there, only slow to answer (a loaded machine).
            raise MCPError("NOT_RUN", "no go-ahead came from the client within %g s of the tool "
                                      "being ready; nothing was run" % _GO_TIMEOUT) from None
        except OSError:
            raise refused from None
        finally:
            try:
                link.settimeout(CONN_TIMEOUT)
            except OSError:
                pass
        if answer.split(b"\n", 1)[0].strip() != _GO:
            raise refused

    @staticmethod
    def _turn_away(link):
        """W18: too many clients at once; say so without reading anything."""
        try:
            with link:
                link.settimeout(1.0)
                link.sendall(b'{"ok": false, "error": "daemon is busy", "code": "BUSY"}\n')
                # Take in what the client sent so far, so that closing does
                # not reset the connection before it has read the reply.
                link.shutdown(socket.SHUT_WR)
                link.settimeout(0.2)
                link.recv(65536)
        except OSError:
            pass

    def _read_request(self, link):
        """W4, W15, W17: the first line, or None when the client stopped short
        of one in time; raises _TooLarge past the size limit."""
        deadline = time.monotonic() + REQUEST_TIMEOUT
        received = bytearray()
        while True:
            left = deadline - time.monotonic()
            if left <= 0:
                raise TimeoutError()
            link.settimeout(left)
            chunk = link.recv(65536)
            received += chunk
            cut = received.find(b"\n")
            if cut >= 0:
                return bytes(received[:cut])
            if not chunk:
                return bytes(received)  # the client stopped sending (W4)
            if len(received) > MAX_REQUEST_BYTES:
                raise _TooLarge()

    def _serve(self, link):
        """One client: its first line is the request, one line goes back."""
        try:
            self._serve_one(link)
        finally:
            with self._tally:
                self._clients -= 1

    def _serve_one(self, link):
        try:
            with link:
                reply = None  # a fixed refusal, when the request is not served
                try:
                    line = self._read_request(link)
                except _TooLarge:
                    line = b""
                    reply = {"ok": False, "error": "request too large", "code": "PARSE_ERROR"}  # W17
                link.settimeout(CONN_TIMEOUT)  # for sending the reply
                if reply is None:
                    if not line.strip():
                        return  # W5
                    try:
                        request = json.loads(line.decode("utf-8"))
                    except ValueError:
                        reply = {"ok": False, "error": "invalid JSON", "code": "PARSE_ERROR"}  # W6
                    else:
                        if not isinstance(request, dict):
                            reply = {"ok": False, "error": "request is not a JSON object",
                                     "code": "PARSE_ERROR"}  # W7
                        elif not self._admitted(request):
                            reply = {"ok": False, "error": "request not authorised",
                                     "code": "NOT_AUTHORISED"}  # W16
                        elif request.get("chat") != self._chat:
                            reply = {"ok": False, "error": "this daemon serves another chat",
                                     "code": "WRONG_CHAT"}  # W19
                with self._tally:
                    self._answering += 1
                try:
                    if reply is None:
                        reply = self.handle_request(request, lambda: self._mark_handed(link))
                    link.sendall(_reply_bytes(reply))
                finally:
                    with self._tally:
                        self._answering -= 1
                        self._tally.notify_all()
        except Exception as problem:
            # W13, W14, W15. Only the kind of failure is recorded: its text can
            # quote part of a request or of a tool result.
            _log.warning("connection to a client ended without a reply (%s)",
                            type(problem).__name__)
