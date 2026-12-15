"""The shared MCP server store (servers.json) and start-up time limits.

The store is shared with the iOS and Android apps, so this module keeps
everything it does not understand: unknown top-level keys, unknown entry
fields and entries that are not objects. It neither validates nor logs.

Paths and constants are looked up on the module at call time so that tests
(and callers) can point the module somewhere else by assignment.
"""
import json
import math
import os
import re
import tempfile

CONFIG_DIR = "/var/senko/mcp-servers"
CONFIG_PATH = os.path.join(CONFIG_DIR, "servers.json")
DEFAULT_STARTUP_TIMEOUT = 60
MAX_STARTUP_TIMEOUT = 900
STARTUP_TIMEOUT_KEYS = (
    "startupTimeoutSeconds",
    "startup_timeout_sec",
    "startupTimeout",
    "handshakeTimeout",
    "initializeTimeout",
)


class StoreUnreadable(ValueError):
    """The store's content is not a usable store; writing would destroy it."""


class StoreNotRead(OSError):
    """The store is there but could not be read just now (an I/O failure)."""


def _empty_store():
    return {"mcpServers": {}}


def _make_store_dir():
    try:
        os.makedirs(CONFIG_DIR, exist_ok=True)
    except OSError:
        pass


def load_config():
    """Return the whole store, or an empty one when it is missing or unusable."""
    try:
        return _read_store()
    except (StoreUnreadable, StoreNotRead):
        return _empty_store()


def _read_store():
    """The whole store; empty when missing or blank, StoreUnreadable when the
    file holds something that is not a store (C4-C6, M4)."""
    _make_store_dir()
    try:
        with open(CONFIG_PATH, "r", encoding="utf-8") as handle:
            text = handle.read()
    except (FileNotFoundError, NotADirectoryError):
        return _empty_store()  # no store there; nothing to lose
    except OSError as problem:
        raise StoreNotRead(problem.errno, problem.strerror) from None  # M4
    except ValueError:
        raise StoreUnreadable("servers.json is not UTF-8") from None
    if not text.strip():
        return _empty_store()
    try:
        parsed = json.loads(text)
    except (ValueError, RecursionError):  # C5: nesting too deep is unreadable too
        raise StoreUnreadable("servers.json is not valid JSON") from None
    if not isinstance(parsed, dict) or not isinstance(parsed.get("mcpServers"), dict):
        raise StoreUnreadable("servers.json does not hold an mcpServers object") from None
    return parsed


def save_config(config):
    """Write `config` to a fresh private side file, then swap it in for the store.

    The side file is made new each time (owner-only, never through a link), is
    flushed to disk before the swap, and does not outlive a failed save. A side
    file left at the old fixed name by an earlier version is removed.
    """
    _make_store_dir()
    target = CONFIG_PATH
    folder, base = os.path.split(target)
    _discard(target + ".tmp")
    descriptor, side = tempfile.mkstemp(prefix="." + base + ".", suffix=".tmp", dir=folder or ".")
    try:
        with os.fdopen(descriptor, "w", encoding="utf-8") as handle:
            json.dump(config, handle, indent=2, ensure_ascii=False)
            handle.flush()
            try:
                os.fsync(handle.fileno())
            except OSError:
                pass
        os.replace(side, target)
    except BaseException:
        _discard(side)
        raise


def _discard(path):
    try:
        os.unlink(path)
    except OSError:
        pass


def get_servers():
    return load_config()["mcpServers"]


def get_server(name):
    return get_servers().get(name)


def read_server(name):
    """The entry for `name`, or None; StoreNotRead or StoreUnreadable when the
    store is there but cannot be read (M4), where get_server sees no servers."""
    return _read_store()["mcpServers"].get(name)


def upsert_server(name, server):
    store = _read_store()  # M4: a damaged store is refused, never replaced
    store["mcpServers"][name] = server
    save_config(store)


def remove_server(name):
    store = load_config()
    servers = store["mcpServers"]
    if name not in servers:
        return False
    del servers[name]
    save_config(store)
    return True


def set_enabled(name, enabled):
    store = load_config()
    entry = store["mcpServers"].get(name)
    if not isinstance(entry, dict):
        return False  # M9: unknown, null, or not an object; nothing is written
    entry["enabled"] = bool(enabled)
    save_config(store)
    return True


def is_http(server):
    return bool(server.get("url"))


def is_stdio(server):
    return bool(server.get("command"))


# T3: a text is taken only when it is plain digits, perhaps with a fraction of
# zeros; signs, blanks, exponents, underscores and other digit sets are not.
_PLAIN_NUMBER = re.compile(r"[0-9]+(\.0+)?")
_SHOWN_LIMIT = 60


def _whole_seconds(value):
    """Return `value` as int seconds when acceptable, else None."""
    if isinstance(value, bool):
        return None
    if isinstance(value, str):
        if not _PLAIN_NUMBER.fullmatch(value):
            return None
    elif not isinstance(value, (int, float)):
        return None
    try:
        number = float(value)
    except (TypeError, ValueError, OverflowError):
        return None
    if not math.isfinite(number) or not number.is_integer():
        return None
    if number < 1 or number > MAX_STARTUP_TIMEOUT:
        return None
    return int(number)


def resolve_startup_timeout(server):
    """Return (seconds, warning or None) for a server entry."""
    if not isinstance(server, dict):
        return DEFAULT_STARTUP_TIMEOUT, None  # T1: nothing, or not an entry at all
    for field in STARTUP_TIMEOUT_KEYS:
        if field not in server:
            continue
        value = server[field]
        seconds = _whole_seconds(value)
        if seconds is not None:
            return seconds, None
        shown = repr(value)
        if len(shown) > _SHOWN_LIMIT:
            shown = shown[:_SHOWN_LIMIT] + "…"  # T6: a long value is cut
        warning = (
            f"ignoring {field}={shown}: startup timeout must be an integer "
            f"number of seconds in [1, {MAX_STARTUP_TIMEOUT}]; "
            f"using default {DEFAULT_STARTUP_TIMEOUT}s instead"
        )
        return DEFAULT_STARTUP_TIMEOUT, warning
    return DEFAULT_STARTUP_TIMEOUT, None
