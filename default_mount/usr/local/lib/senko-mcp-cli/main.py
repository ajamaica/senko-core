"""senko-mcp-cli: the command the agent runs to reach MCP servers.

Each run is one short-lived process. It reads its words, answers what the
server store alone can answer, hands everything else to the background daemon
(making one when none runs) and prints a single JSON document. The behaviour
is written down rule by rule in docs/cleanroom/shared/mcp-cli-front-end.md;
the rule ids in the comments below point there.
"""
import fcntl
import hashlib
import json
import os
import re
import secrets
import socket
import sys
import tempfile
import time
from urllib.parse import urlsplit

from transport.http import MCPError
from utils import config
from utils import deps

# Looked up on the module at each use, so a caller may point them elsewhere.
LOG_PATH = "/var/senko/mcp-servers/mcp-cli.log"
SHARED_DIR = "/tmp"                  # S0: outside a chat
CHAT_DIR = "/var/senko/offloads"     # S0: the chat's folder, private when the app mounts it
CONN_TIMEOUT = 310.0

_SHUTDOWN_TIMEOUT = 10
_START_LIMIT_SECONDS = 60   # S7: the longest a starting daemon is waited for
_HELP_WORDS = ("--help", "-h", "help")

_USAGE = """\
senko-mcp-cli - talk to MCP servers from the shell

Usage:
  senko-mcp-cli <command> [words] [--pretty]
  senko-mcp-cli --help | -h | help

Every command prints one JSON document on standard output. A failure prints
an object with "error", "code" and "server" and ends with status 1.

Asking servers (a background daemon keeps the connections; it is started
when needed):
  list [--all]                 enabled servers; --all also shows disabled ones
  tools <server> [--refresh]   the server's tools; --refresh makes the daemon
                               reconnect to the server before listing them
  refresh <server>             the same as: tools <server> --refresh
  ping <server>                check that the server answers
  call <server> <tool> [--input <JSON>] [<key>=<value> ...]
                               run a tool. --input takes a JSON object; each
                               key=value word is laid over it as a string
  shutdown                     stop the background daemon

The server store:
  info <server>                show the stored entry; header and environment
                               values print as <hidden> unless they are just
                               a $NAME reference
  add --name <name> ...        store a server; an existing one with the same
                               name is overwritten
  remove <server>              delete the entry
  enable <server>              switch the entry on
  disable <server>             switch the entry off

Options of add:
  --name <name>                required
  --url <url>                  a server reached over HTTP
  --header "<Name>: <value>"   request header for --url; may be repeated.
                               A value of <hidden> keeps the stored value
  --command <program>          a server started as a child process
  --args "<words>"             its arguments, split at blanks
  --env <NAME>=<value>         its environment; may be repeated; <hidden>
                               keeps the stored value, as for --header
  --note <text>                a remark kept with the entry
  --startup-timeout <seconds>  how long the server may take to start
  --oauth-client-id <id>
  --oauth-auth-endpoint <url>
  --oauth-token-endpoint <url>
  --oauth-client-secret <secret>
  --oauth-scopes "<a b>"
  --oauth-redirect-uri <uri>

Anywhere on the line:
  --pretty                     indent the JSON output
  --help, -h                   as the first word: this text

OAuth:
  The OAuth options apply to servers given by --url, and the client id and
  both endpoints are needed together. The client secret is not written to
  servers.json; it is set aside for the app, which moves it into the
  Keychain. Signing in is finished in the app: Settings, MCP Integrations,
  the server, Authorize. Without --oauth-redirect-uri the redirect address
  is http://localhost:54546/callback.

Start-up time limit:
  Stored in the field startupTimeoutSeconds: a whole number of seconds from
  1 to 900, 60 when absent. add refuses a value that is not a number or is
  out of range; the daemon ignores such a stored value with a warning and
  uses the default. Older field names are read too, in this order after
  startupTimeoutSeconds: startup_timeout_sec, startupTimeout,
  handshakeTimeout, initializeTimeout.

Examples:
  senko-mcp-cli list
  senko-mcp-cli tools notion
  senko-mcp-cli call notion search --input '{"q": "x"}' limit=5
  senko-mcp-cli add --name notion --url https://mcp.example.com/mcp \\
      --header "Authorization: Bearer $NOTION_TOKEN"
  senko-mcp-cli add --name files --command npx \\
      --args "-y @modelcontextprotocol/server-filesystem /root" \\
      --env LOG_LEVEL=warn --startup-timeout 120
  senko-mcp-cli add --name tracker --url https://tracker.example.com/mcp \\
      --oauth-client-id my-client \\
      --oauth-auth-endpoint https://tracker.example.com/oauth/authorize \\
      --oauth-token-endpoint https://tracker.example.com/oauth/token \\
      --oauth-scopes "read write"

Files:
  /var/senko/mcp-servers/servers.json   the server store
  /var/senko/mcp-servers/mcp-cli.log    what went wrong, one line per failure
"""


# -- output and log -----------------------------------------------------------

def _print_document(document, pretty):
    indent = 2 if pretty else None
    text = json.dumps(document, ensure_ascii=False, indent=indent)
    try:
        text.encode(sys.stdout.encoding or "utf-8")
    except (UnicodeEncodeError, LookupError):
        # F3: text the output cannot hold (half of a surrogate pair) goes out
        # as JSON escapes rather than ending the command half-printed.
        text = json.dumps(document, ensure_ascii=True, indent=indent)
    print(text)


def _note_in_log(text):
    """Append one stamped line to the log; a log that cannot be written is
    not a reason to change the command's outcome (G5)."""
    path = LOG_PATH
    stamp = time.strftime("%Y-%m-%d %H:%M:%S")
    try:
        folder = os.path.dirname(path)
        if folder:
            os.makedirs(folder, exist_ok=True)
        deps.make_room(path)  # G7
        with open(path, "a", encoding="utf-8") as log:
            log.write("[%s] %s\n" % (stamp, text))
    except Exception:
        pass


def _fail(message, code, server=None, pretty=False, logged=None):
    """Log the failure, print the error object, end with status 1.

    `logged` replaces the message in the log when the message quotes words
    of the caller's own that must not be kept there."""
    _note_in_log("ERROR [%s] %s (server=%s)" % (code, message if logged is None else logged, server))
    _print_document({"error": message, "code": code, "server": server}, pretty)
    sys.exit(1)


# -- finding and starting the daemon ------------------------------------------
#
# The guest runs as several machines. They share the loopback and some
# folders, but each has its own processes, and flock(2) excludes only within
# one machine (docs/cleanroom/shared/mcp-cli-runtime-model.md). A daemon holds
# an exclusive flock on its state file for its whole life, so a command finds
# "its" daemon, the one living in its own machine, by a state file it cannot
# lock. A daemon of another machine is never used: it ends with that machine.

def _chat_tag():
    """S0: what names this chat in requests, or None outside a chat. Both apps
    set SENKO_CHAT_SESSION_ID in their chat commands."""
    chat = os.environ.get("SENKO_CHAT_SESSION_ID")
    if not chat:
        return None
    return hashlib.sha256(chat.encode("utf-8", "surrogatepass")).hexdigest()[:16]


def _daemon_place():
    """S0: (folder, prefix) of this chat's daemon files. In a chat they live in
    the chat's offloads folder when it is this chat's own; otherwise in
    SHARED_DIR, named after the chat."""
    tag = _chat_tag()
    if tag is not None and _chat_folder_is_ours(tag):
        return os.path.join(CHAT_DIR, ".senko-mcp"), "daemon"
    return SHARED_DIR, "senko-mcp-daemon" + ("" if tag is None else "-" + tag)


def _chat_folder_is_ours(tag):
    """S0: whether CHAT_DIR is usable as this chat's private folder.

    Nothing inside the guest tells a mounted folder from the base one (every
    stat reports one device), so the first chat to use the folder claims it
    with a marker naming its tag. A folder another chat has claimed is shared,
    not private; one that cannot be written (missing, or read-only) is not
    used either. In both cases the shared folder is used instead."""
    if not os.path.isdir(CHAT_DIR):
        return False
    folder = os.path.join(CHAT_DIR, ".senko-mcp")
    marker = os.path.join(folder, "chat")
    try:
        os.makedirs(folder, exist_ok=True)
        try:
            # Of two claimers only one creates the file. No hard link: the
            # folder is the host's, and Android refuses links to apps.
            descriptor = os.open(marker, os.O_CREAT | os.O_EXCL | os.O_WRONLY | os.O_NOFOLLOW, 0o600)
        except FileExistsError:
            return _claim_names(marker, tag)
        try:
            os.write(descriptor, tag.encode("ascii"))
            os.fsync(descriptor)
        except OSError:
            os.close(descriptor)
            os.unlink(marker)  # an empty claim would keep every later command out
            return False
        os.close(descriptor)
        return True
    except (OSError, ValueError):
        return False


def _claim_names(marker, tag):
    """S0: whether the claim another command made names this chat. An empty
    claim is still being written; it is read again for up to a second."""
    for _attempt in range(20):
        descriptor = os.open(marker, os.O_RDONLY | os.O_NOFOLLOW)
        try:
            text = os.read(descriptor, 64).decode("ascii").strip()
        finally:
            os.close(descriptor)
        if text:
            return text == tag
        time.sleep(0.05)
    return False


def _state_files():
    """Every daemon state file of this chat's place, in any machine."""
    folder, prefix = _daemon_place()
    pattern = re.compile(re.escape(prefix) + r"-[0-9a-f]{16}\.json")
    try:
        names = os.listdir(folder)
    except OSError:
        return []
    return [os.path.join(folder, name) for name in sorted(names) if pattern.fullmatch(name)]


def _held_in_this_machine(path):
    """S1: whether a process of this machine holds the flock on `path`."""
    try:
        descriptor = os.open(path, os.O_RDONLY)
    except OSError:
        return False
    try:
        fcntl.flock(descriptor, fcntl.LOCK_SH | fcntl.LOCK_NB)
    except BlockingIOError:
        return True
    except OSError:
        return False
    else:
        fcntl.flock(descriptor, fcntl.LOCK_UN)
        return False
    finally:
        os.close(descriptor)


def _read_state(path):
    """K1: (port, key) from one state file, or None when it is not usable."""
    try:
        with open(path, "r", encoding="utf-8") as source:
            state = json.load(source)
        port, key = state["port"], state["key"]
    except (OSError, ValueError, TypeError, KeyError):
        return None
    if isinstance(port, bool) or not isinstance(port, int) or not 0 < port < 65536:
        return None
    if not isinstance(key, str) or not key:
        return None
    return port, key


def _read_daemon_state():
    """S1, K1: (port, key) of this machine's daemon for this chat, or None."""
    for path in _state_files():
        if _held_in_this_machine(path):
            state = _read_state(path)
            if state is not None:
                return state
    return None


def _daemon_is_alive():
    """S1: a daemon of this machine holds a state file of this chat's place."""
    return _read_daemon_state() is not None


def _sweep_dead_states():
    """S3: state files whose daemon is gone. One that no process of this
    machine holds and whose port refuses a connection is a leftover (on iOS
    every command's daemon is dropped with its machine). A daemon of another
    machine still accepts, and its file stays."""
    for path in _state_files():
        if _held_in_this_machine(path):
            continue
        state = _read_state(path)
        if state is not None and _port_answers(state[0]):
            continue
        try:
            os.remove(path)
        except OSError:
            pass


def _port_answers(port):
    link = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    try:
        link.settimeout(2.0)
        link.connect(("127.0.0.1", port))
        return True
    except OSError:
        return False
    finally:
        link.close()


def _start_lock_path():
    folder, prefix = _daemon_place()
    return os.path.join(folder, prefix + ".start")


def _take_start_lock():
    """S4: the start lock of this chat's place, or None while another command
    of this machine holds it. It is a flock, so it goes with its holder and
    never turns stale; other machines take their own."""
    path = _start_lock_path()
    os.makedirs(os.path.dirname(path), exist_ok=True)
    descriptor = os.open(path, os.O_WRONLY | os.O_CREAT, 0o600)
    try:
        fcntl.flock(descriptor, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except BlockingIOError:
        os.close(descriptor)
        return None
    return descriptor


def _drop_start_lock(descriptor):
    try:
        fcntl.flock(descriptor, fcntl.LOCK_UN)
    except OSError:
        pass
    try:
        os.close(descriptor)
    except OSError:
        pass


def _child_ended(child):
    try:
        return os.waitpid(child, os.WNOHANG) != (0, 0)
    except ChildProcessError:
        return True


def _wait_for_daemon(child=None):
    """S8: look for this machine's daemon every tenth of a second.

    The winner passes the daemon process it made and waits while that process
    lives; a loser waits while another command holds the start lock (S5).
    Either waits at most _START_LIMIT_SECONDS. Returns True, False (time is
    up) or None (the daemon process is gone, or the lock was let go without a
    daemon)."""
    began = time.monotonic()  # S8: a clock step cannot bend the wait
    while not _daemon_is_alive():
        if child is not None:
            if _child_ended(child):
                return None
        else:
            lock = _take_start_lock()
            if lock is not None:
                _drop_start_lock(lock)
                return True if _daemon_is_alive() else None
        if time.monotonic() - began >= _START_LIMIT_SECONDS:
            return False
        time.sleep(0.1)
    return True


def _descriptor_limit():
    """S10: one past the highest descriptor this process can have."""
    try:
        return max(os.sysconf("SC_OPEN_MAX"), 4096)
    except (OSError, ValueError):
        return 4096


def _serve_as_daemon():
    """The launch contract (S10). Runs in the forked child only."""
    import logging
    import logging.handlers

    os.setsid()
    null = os.open(os.devnull, os.O_RDWR)
    for standard in (0, 1, 2):
        os.dup2(null, standard)
    os.closerange(3, _descriptor_limit())  # the lock's descriptor and any pipe of the caller
    # S10: one daemon of this machine starts at a time. The claim is held from
    # this look until the state file is published, so a second daemon forked
    # while the first is still starting (a command that gave up waiting and
    # tried again) waits here, then sees the first and stands down.
    folder, prefix = _daemon_place()
    claim = os.open(os.path.join(folder, prefix + ".claim"), os.O_WRONLY | os.O_CREAT, 0o600)
    fcntl.flock(claim, fcntl.LOCK_EX)
    if _daemon_is_alive():
        return  # S10: this machine already has a daemon for this chat; stand down

    def let_go_of_claim():
        fcntl.flock(claim, fcntl.LOCK_UN)
        os.close(claim)

    try:
        os.makedirs("/var/senko/mcp-servers", exist_ok=True)
    except OSError:
        pass
    # S10: at most about 1 MiB, then moved to mcp-daemon.log.1.
    to_file = logging.handlers.RotatingFileHandler(
        "/var/senko/mcp-servers/mcp-daemon.log", mode="a", maxBytes=1024 * 1024, backupCount=1)
    to_file.setFormatter(logging.Formatter("%(asctime)s %(levelname)s %(message)s"))
    root = logging.getLogger()
    root.addHandler(to_file)
    root.setLevel(logging.INFO)

    import daemon

    state_file = os.path.join(folder, "%s-%s.json" % (prefix, secrets.token_hex(8)))
    daemon.DaemonServer(state_file, _chat_tag(), published=let_go_of_claim).run()


def _fork_daemon():
    """Fork; the parent gets the child's pid, the child never returns (S9)."""
    child = os.fork()
    if child != 0:
        return child
    status = 1
    try:
        _serve_as_daemon()
        status = 0
    except Exception as error:
        _note_in_log("daemon init failed: %s" % error)
    finally:
        os._exit(status)  # S9, S11: 1 when the daemon could not be made


def maybe_start_daemon():
    """Leave with this machine's daemon alive, or with one start attempted or
    waited for."""
    if _daemon_is_alive():
        return

    for _round in (1, 2):
        lock = _take_start_lock()
        if lock is not None:
            break
        # Another command of this machine is starting the daemon (S5).
        outcome = _wait_for_daemon()
        if outcome is False:
            _note_in_log("daemon start: gave up waiting on another command after %ds"
                         % _START_LIMIT_SECONDS)
        if outcome is not None:
            return
        # S5: the holder left without a daemon; try once to start it here.
    else:
        return

    try:
        # S12: a second look under the lock.
        if _daemon_is_alive():
            return
        _sweep_dead_states()
        child = _fork_daemon()
        appeared = _wait_for_daemon(child)
    finally:
        _drop_start_lock(lock)  # S7: on every path, a failed fork included
    if not appeared:
        _note_in_log("daemon start: the new daemon did not come up within %ds"
                     % _START_LIMIT_SECONDS)


# -- the exchange with the daemon ---------------------------------------------

class _ExchangeFailed(Exception):
    def __init__(self, code, text):
        super().__init__(text)
        self.code = code
        self.text = text


_HANDED = b'{"handed": true}'
_GO = b'{"go": true}\n'  # K5: the answer that lets the daemon run the tool
_UNSERVED = "daemon connection ended before the request was carried out; nothing was run"


def _exchange(request, limit):
    """One connection, one request line, one reply line (K1-K5, K7, K8, K11).

    Returns the parsed reply. Raises _ExchangeFailed for the failures the
    wire rules name. A call's tool counts as started only once the daemon
    has said it handed it to the server (K5, daemon spec W20).
    """
    state = _read_daemon_state()
    if state is None:
        raise _ExchangeFailed("NO_DAEMON", "daemon not running")
    port, key = state
    sent = dict(request, key=key, chat=_chat_tag())  # K11
    outgoing = (json.dumps(sent, ensure_ascii=False) + "\n").encode("utf-8")

    link = None
    connected = False
    handed = False
    pieces = []      # K4: kept as they come and joined once, never copied per piece
    line_end = -1    # where the first line ends in the joined pieces, once known
    size = 0
    try:
        link = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        link.settimeout(limit)
        link.connect(("127.0.0.1", port))
        connected = True
        link.sendall(outgoing)
        while line_end < 0:
            piece = link.recv(65536)
            if not piece:
                break
            cut = piece.find(b"\n")  # only the new piece is searched
            pieces.append(piece)
            if cut >= 0:
                line_end = size + cut
            size += len(piece)
            if line_end >= 0 and not handed:
                first = b"".join(pieces)
                if first[:line_end] == _HANDED:
                    link.sendall(_GO)  # from here on the tool may run
                    handed = True
                    rest = first[line_end + 1:]
                    pieces, size = [rest], len(rest)
                    cut = rest.find(b"\n")
                    line_end = cut
                else:
                    pieces, size = [first], len(first)
    except socket.timeout:
        if handed:
            # K7: like a lost reply, the outcome of the tool is unknown.
            raise _ExchangeFailed("TIMEOUT", "daemon request timed out; "
                                  "the tool may have run, so do not repeat it")
        if request.get("cmd") == "call":
            # K7: without the go-ahead the daemon never runs the tool.
            raise _ExchangeFailed("TIMEOUT", "daemon request timed out before the tool was "
                                  "handed to its server; nothing was run")
        raise _ExchangeFailed("TIMEOUT", "daemon request timed out")
    except OSError as error:
        if not connected:
            if isinstance(error, ConnectionRefusedError):
                raise _ExchangeFailed("NO_DAEMON", "daemon connection refused")
            raise _ExchangeFailed("NO_DAEMON", str(error))
        if not handed:
            raise _ExchangeFailed("NO_DAEMON", _UNSERVED)  # K8: nothing ran
        raise _ExchangeFailed("RESPONSE_LOST", "daemon reply was lost; do not repeat the tool")
    finally:
        if link is not None:
            link.close()

    received = b"".join(pieces)
    first_line = received[:line_end] if line_end >= 0 else received
    if not first_line.strip():
        if not handed:
            raise _ExchangeFailed("NO_DAEMON", _UNSERVED)  # K5: nothing ran
        raise _ExchangeFailed("RESPONSE_LOST", "daemon reply was lost; do not repeat the tool")
    try:
        reply = json.loads(first_line.decode("utf-8"))
    except ValueError:
        reply = None
    if not isinstance(reply, dict):
        # K10: something came back, but not a reply; the tool may have run.
        raise _ExchangeFailed("RESPONSE_LOST", "daemon reply could not be read; do not repeat the tool")
    return reply


# K11, K12: replies that say the request was refused unread, by a daemon that
# is stopping or is not this chat's current one; it is safe to send again.
_SEND_AGAIN = ("NOT_AUTHORISED", "WRONG_CHAT", "SHUTDOWN")


def call_daemon(request, pretty):
    """Send `request` to the daemon, starting it when needed; return the
    reply's result. Failures end the command through _fail()."""
    server = request.get("server")
    maybe_start_daemon()
    try:
        try:
            reply = _exchange(request, CONN_TIMEOUT)
        except _ExchangeFailed as first:
            if first.code != "NO_DAEMON":
                raise
            # Nothing ran: one more try, after a look for a daemon (K6).
            time.sleep(0.5)
            maybe_start_daemon()
            reply = _exchange(request, CONN_TIMEOUT)
        else:
            if not reply.get("ok") and reply.get("code") in _SEND_AGAIN:
                maybe_start_daemon()
                reply = _exchange(request, CONN_TIMEOUT)
    except _ExchangeFailed as failure:
        _fail(failure.text, failure.code, server, pretty)
    if not reply.get("ok"):
        _fail(reply.get("error", "daemon error"), reply.get("code", "MCP_ERROR"), server, pretty)
    return reply.get("result")


# -- commands the daemon serves -----------------------------------------------

def _first_word(words):
    return words[0] if words else ""


def _cmd_list(words, pretty):
    request = {"cmd": "list", "all": "--all" in words}
    _print_document(call_daemon(request, pretty), pretty)


def _cmd_tools(words, pretty, always_refresh=False):
    words = list(words)
    refresh = "--refresh" in words
    if refresh:
        words.remove("--refresh")  # the first one only, as with --pretty
    server = _first_word(words)
    if not server:
        usage = "usage: refresh <server>" if always_refresh else "usage: tools <server> [--refresh]"
        _fail(usage, "PARSE_ERROR", None, pretty)  # Q4
    refresh = refresh or always_refresh
    request = {"cmd": "tools", "server": server, "refresh": refresh}
    _print_document(call_daemon(request, pretty), pretty)


def _cmd_refresh(words, pretty):
    _cmd_tools(words, pretty, always_refresh=True)


def _cmd_ping(words, pretty):
    server = _first_word(words)
    if not server:
        _fail("usage: ping <server>", "PARSE_ERROR", None, pretty)
    _print_document(call_daemon({"cmd": "ping", "server": server}, pretty), pretty)


def _cmd_call(words, pretty):
    if len(words) < 2:
        _fail("usage: call <server> <tool> [--input '{}'] [key=value ...]",
              "PARSE_ERROR", None, pretty)
    server, tool = words[0], words[1]
    rest = words[2:]

    # Only the first --input is the option; its value is the word after it.
    raw_input = ""
    if "--input" in rest:
        at = rest.index("--input")
        if at + 1 < len(rest):
            raw_input = rest[at + 1]
        del rest[at:at + 2]

    arguments = {}
    if raw_input:
        try:
            arguments = json.loads(raw_input)
        except ValueError as error:
            _fail("invalid --input JSON: %s" % error, "PARSE_ERROR", server, pretty)
        if not isinstance(arguments, dict):
            _fail("--input must be a JSON object", "PARSE_ERROR", server, pretty)  # Q10

    for word in rest:
        key, equals, value = word.partition("=")
        if not equals:
            _fail("unexpected argument: %s" % word, "PARSE_ERROR", server, pretty,
                  logged="unexpected argument")
        arguments[key] = value

    request = {"cmd": "call", "server": server, "tool": tool, "args": arguments}
    _print_document(call_daemon(request, pretty), pretty)


def _cmd_shutdown(words, pretty):
    if not _daemon_is_alive():
        _print_document({"shutdown": False, "running": False}, pretty)
        return
    try:
        reply = _exchange({"cmd": "shutdown"}, _SHUTDOWN_TIMEOUT)
    except _ExchangeFailed as failure:
        _fail(failure.text, failure.code, None, pretty)
    if not reply.get("ok"):
        _fail(reply.get("error", "shutdown failed"), reply.get("code", "MCP_ERROR"), None, pretty)
    _print_document(reply.get("result", {"shutdown": True}), pretty)


# -- commands answered from the store -----------------------------------------

def _named_server(command, words, pretty):
    server = _first_word(words)
    if not server:
        _fail("usage: %s <server>" % command, "PARSE_ERROR", None, pretty)
    return server


def _not_found(server, pretty):
    _fail("server not found: %s" % server, "NOT_FOUND", server, pretty)


_HIDDEN = "<hidden>"
# RF5: a value that is one variable reference and nothing else holds no secret.
_JUST_A_REFERENCE = re.compile(r"\$\$?(?:\{[A-Za-z_][A-Za-z0-9_]*\}|[A-Za-z_][A-Za-z0-9_]*)")


def _shown(entry):
    """RF5: an entry as printed. Header and environment values often hold
    tokens, so they are shown as <hidden>, unless a value is just a variable
    reference; the store keeps the values."""
    if not isinstance(entry, dict):
        return entry
    shown = dict(entry)
    for member in ("headers", "env"):
        values = entry.get(member)
        if isinstance(values, dict):
            shown[member] = {
                key: value if isinstance(value, str) and _JUST_A_REFERENCE.fullmatch(value) else _HIDDEN
                for key, value in values.items()}
    return shown


def _store_trouble(problem, name, pretty):
    """A19: a store that is there but cannot be used is left as it is."""
    if isinstance(problem, config.StoreUnreadable):
        _fail("servers.json is not a usable server store, so it was left as it is",
              "MCP_ERROR", name, pretty)
    if isinstance(problem, config.StoreNotRead):
        _fail("servers.json could not be read (%s); it was left as it is; try again"
              % (problem.strerror or "error %s" % problem.errno), "MCP_ERROR", name, pretty)


def _destination(entry, member):
    """A22: where a stored secret goes: the URL's scheme, host and port for a
    header; the program and its arguments for an environment value."""
    if not isinstance(entry, dict):
        return None
    if member == "headers":
        url = entry.get("url")
        if not isinstance(url, str):
            return None
        parts = urlsplit(url)
        scheme = parts.scheme.lower()
        try:
            port = parts.port or {"https": 443, "http": 80}.get(scheme)
        except ValueError:
            port = None
        return (scheme, (parts.hostname or "").lower(), port)  # http is not https
    arguments = entry.get("args")
    return (entry.get("command"), tuple(arguments) if isinstance(arguments, list) else arguments)


def _keep_hidden(name, member, option, values, entry, pretty):
    """A22: a value given as <hidden> keeps the stored value of that name, for
    the same destination only."""
    if _HIDDEN not in values.values():
        return
    try:
        stored_entry = config.read_server(name)
    except (config.StoreUnreadable, config.StoreNotRead) as problem:
        _store_trouble(problem, name, pretty)
    stored = stored_entry.get(member) if isinstance(stored_entry, dict) else None
    for key, value in values.items():
        if value != _HIDDEN:
            continue
        spelled = "%s: %s" % (key, _HIDDEN) if option == "--header" else "%s=%s" % (key, _HIDDEN)
        found = None
        if isinstance(stored, dict):
            if option == "--header":  # HTTP names do not care for letter case
                found = next((given for given in stored if given.lower() == key.lower()), None)
            elif key in stored:
                found = key
        if found is None:
            _fail("%s %s keeps a stored value, but there is none; give the real value"
                  % (option, spelled), "PARSE_ERROR", name, pretty)
        if _destination(stored_entry, member) != _destination(entry, member):
            what = "address" if member == "headers" else "command"
            _fail("%s %s cannot keep the stored value: the server's %s changed; give the real value"
                  % (option, spelled, what), "PARSE_ERROR", name, pretty)
        values[key] = stored[found]


def _cmd_info(words, pretty):
    server = _named_server("info", words, pretty)
    entry = config.get_server(server)
    if entry is None:
        _not_found(server, pretty)
    _print_document({"name": server, "config": _shown(entry)}, pretty)


def _cmd_remove(words, pretty):
    server = _named_server("remove", words, pretty)
    if not config.remove_server(server):
        _not_found(server, pretty)
    if _name_problem(server) is None:
        _forget_secret(server)  # A16: a pending secret goes with its entry
    _print_document({"removed": server}, pretty)


def _switch(command, words, pretty, enabled):
    server = _named_server(command, words, pretty)
    if not config.set_enabled(server, enabled):
        if config.get_server(server) is not None:
            _fail("server entry is not an object: %s" % server, "PARSE_ERROR", server, pretty)  # M6
        _not_found(server, pretty)
    _print_document({"server": server, "enabled": enabled}, pretty)


def _cmd_enable(words, pretty):
    _switch("enable", words, pretty, True)


def _cmd_disable(words, pretty):
    _switch("disable", words, pretty, False)


# The order in which add takes its options out of the word list (A9).
_ADD_ORDER = ("--name", "--url", "--command", "--note", "--header", "--args", "--env",
              "--startup-timeout", "--oauth-client-id", "--oauth-client-secret",
              "--oauth-auth-endpoint", "--oauth-token-endpoint", "--oauth-scopes",
              "--oauth-redirect-uri")
_ADD_REPEATED = ("--header", "--env")
_OAUTH_REQUIRED = ("--oauth-client-id", "--oauth-auth-endpoint", "--oauth-token-endpoint")
_OAUTH_EXTRA = ("--oauth-client-secret", "--oauth-scopes", "--oauth-redirect-uri")


def _take_option(words, option):
    """Remove the first `option` word and the word after it from `words`.

    Returns (found, value); value is None when the option stood last."""
    if option not in words:
        return False, None
    at = words.index(option)
    value = words[at + 1] if at + 1 < len(words) else None
    del words[at:at + 2]
    return True, value


_NAME_REFUSED = ("server name must be at most 200 bytes, must not contain '/', "
                 "control characters or line separators, and must not be '.' or '..'")
_NAME_LIMIT = 200  # bytes; "<name>.json" and "<name>.secret" must fit a file name


def _breaks_a_line(character):
    code = ord(character)
    return code < 32 or 127 <= code <= 159 or character in "\u2028\u2029"


def _name_problem(name):
    """A18: the text that refuses `name`, or None when it may be stored.

    The name becomes part of file names (the secret here, the token file in
    the transport), so it may not walk out of their folder, be too long for
    one, or break a line.
    """
    if "/" in name or name in (".", "..") or any(_breaks_a_line(c) for c in name):
        return _NAME_REFUSED
    if len(name.encode("utf-8", "surrogatepass")) > _NAME_LIMIT:
        return _NAME_REFUSED
    return None


def _secret_path(name):
    return os.path.join(config.CONFIG_DIR, "oauth", name + ".secret")


def _forget_secret(name):
    try:
        os.unlink(_secret_path(name))
    except OSError:
        pass


def _write_secret(name, secret):
    """A16: a new owner-only file swapped in at the secret's name.

    It is never opened through a link standing at that name, and it is never
    readable by anyone else, not even for a moment.
    """
    path = _secret_path(name)
    folder = os.path.dirname(path)
    os.makedirs(folder, exist_ok=True)
    descriptor, side = tempfile.mkstemp(prefix="." + name + ".", suffix=".new", dir=folder)
    try:
        with os.fdopen(descriptor, "w", encoding="utf-8") as out:
            out.write(secret)
        os.replace(side, path)
    except BaseException:
        try:
            os.unlink(side)
        except OSError:
            pass
        raise


def _read_add_options(words):
    """Return (single, repeated): the value of each single option that has
    one, and every value of the repeatable ones. A9 is the grammar."""
    words = list(words)
    single = {}
    repeated = {option: [] for option in _ADD_REPEATED}
    for option in _ADD_ORDER:
        found, value = _take_option(words, option)
        if option not in repeated:
            if value is not None:
                single[option] = value
            continue
        while found and value is not None:
            repeated[option].append(value)
            found, value = _take_option(words, option)
    return single, repeated


def _cmd_add(words, pretty):
    single, repeated = _read_add_options(words)

    name = single.get("--name")
    if not name:
        _fail("add requires --name", "PARSE_ERROR", None, pretty)
    if _name_problem(name):
        _fail(_name_problem(name), "PARSE_ERROR", None, pretty)

    entry = {"enabled": True}
    note = single.get("--note")
    if note:
        entry["note"] = note

    if "--startup-timeout" in single:
        typed = single["--startup-timeout"]
        seconds, warning = config.resolve_startup_timeout({"startupTimeoutSeconds": typed})
        if warning:
            _fail("--startup-timeout: %s" % warning, "PARSE_ERROR", name, pretty)
        entry["startupTimeoutSeconds"] = seconds

    url = single.get("--url")
    program = single.get("--command")
    if not url and not program:
        _fail("add requires --url or --command", "PARSE_ERROR", name, pretty)
    # A6: nothing given is dropped without a word. No value is quoted back.
    if url and program:
        _fail("add takes --url or --command, not both", "PARSE_ERROR", name, pretty)
    if url and repeated["--env"]:
        _fail("--env is for servers given by --command", "PARSE_ERROR", name, pretty)
    if program and repeated["--header"]:
        _fail("--header is for servers given by --url", "PARSE_ERROR", name, pretty)
    if url:
        entry["url"] = url
        headers = {}
        for text in repeated["--header"]:
            label, colon, value = text.partition(":")
            if not colon:
                _fail("--header needs a colon between name and value", "PARSE_ERROR", name, pretty)
            headers[label.strip()] = value.strip()
        if headers:
            _keep_hidden(name, "headers", "--header", headers, entry, pretty)
            entry["headers"] = headers
    else:
        entry["command"] = program
        arguments = single.get("--args")
        if arguments:
            entry["args"] = arguments.split()
        environment = {}
        for text in repeated["--env"]:
            variable, equals, value = text.partition("=")
            if not equals:
                _fail("--env needs NAME=value", "PARSE_ERROR", name, pretty)
            environment[variable] = value
        if environment:
            _keep_hidden(name, "env", "--env", environment, entry, pretty)
            entry["env"] = environment

    secret = ""
    oauth_asked = any(option in single for option in _OAUTH_REQUIRED)
    if oauth_asked:
        if not url:
            _fail("OAuth flags apply to HTTP servers only (--url)", "PARSE_ERROR", name, pretty)
        absent = [option for option in _OAUTH_REQUIRED if not single.get(option)]
        if absent:
            _fail("OAuth config incomplete, missing: %s" % ", ".join(absent),
                  "PARSE_ERROR", name, pretty)
        oauth = {
            "mode": "static",
            "clientId": single["--oauth-client-id"],
            "authorizationEndpoint": single["--oauth-auth-endpoint"],
            "tokenEndpoint": single["--oauth-token-endpoint"],
        }
        if single.get("--oauth-scopes"):
            oauth["scopes"] = single["--oauth-scopes"]
        if single.get("--oauth-redirect-uri"):
            oauth["redirectURI"] = single["--oauth-redirect-uri"]
        entry["oauth"] = oauth
        secret = single.get("--oauth-client-secret") or ""
    elif any(single.get(option) for option in _OAUTH_EXTRA):
        _fail("OAuth flags require --oauth-client-id, --oauth-auth-endpoint and "
              "--oauth-token-endpoint", "PARSE_ERROR", name, pretty)

    # All checks passed. The secret goes to its own file, never into the entry.
    # Without one, a secret still waiting for the app to import it stays (A16).
    if secret:
        try:
            _write_secret(name, secret)
        except OSError as error:
            _fail("failed to seed client secret: %s" % error, "MCP_ERROR", name, pretty)

    try:
        config.upsert_server(name, entry)
    except BaseException as problem:
        if secret:
            _forget_secret(name)  # A20: no secret for an entry that was not stored
        _store_trouble(problem, name, pretty)
        raise

    document = {"added": name, "config": _shown(entry)}
    if oauth_asked:
        sentence = ("OAuth settings for '%s' are saved. Finish signing in from the app: "
                    "Settings > MCP Integrations > %s > Authorize." % (name, name))
        if secret:
            sentence += " The client secret was set aside for the app to import."
        document["oauth_note"] = sentence
    _print_document(document, pretty)


# -- entry point --------------------------------------------------------------

_COMMANDS = {
    "list": _cmd_list,
    "tools": _cmd_tools,
    "refresh": _cmd_refresh,
    "info": _cmd_info,
    "ping": _cmd_ping,
    "call": _cmd_call,
    "add": _cmd_add,
    "remove": _cmd_remove,
    "enable": _cmd_enable,
    "disable": _cmd_disable,
    "shutdown": _cmd_shutdown,
}


def main():
    words = sys.argv[1:]
    if not words or words[0] in _HELP_WORDS:
        sys.stdout.write(_USAGE)
        return

    pretty = "--pretty" in words
    if pretty:
        words.remove("--pretty")  # the first one only, wherever it stood
    if not words or words[0] in _HELP_WORDS:
        sys.stdout.write(_USAGE)  # I3, I6: --pretty alone, or before a help word
        return

    command = words[0]
    try:
        handler = _COMMANDS.get(command)
        if handler is None:
            # Reported in here so that a word that cannot be written out
            # still ends in an error object (I7).
            sys.stderr.write("Run 'senko-mcp-cli --help' for the list of commands.\n")
            _fail("unknown subcommand: %s" % command, "PARSE_ERROR", None, pretty)
        handler(words[1:], pretty)
    except MCPError as error:
        _fail(error.message, error.code, None, pretty)
    except Exception as error:
        _note_in_log("UNEXPECTED %s: %s" % (type(error).__name__, error))
        _fail("internal error: %s" % error, "MCP_ERROR", None, pretty)


if __name__ == "__main__":
    main()
