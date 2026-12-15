"""MCP over HTTP POST.

Written from docs/cleanroom/shared/mcp-cli-transports.md; the rule ids in the
comments (H3, S4, A10, ...) point into that document.

One transport object serves one caller at a time. It keeps three things
between operations: the session id the server handed out, whether the
handshake has been done, and the last request id. Everything else (the
module constants, `httpx.post`, the token file, the clock) is looked up again
at each use.
"""
import json
import logging
import os
import re
import tempfile
import time
from urllib.parse import quote

try:
    import httpx
except ImportError:  # N4: the module must still load; operations fail instead
    httpx = None

TIMEOUT_SECONDS = 300
OAUTH_DIR = "/var/senko/mcp-servers/oauth"

# L2: httpx announces every request, full URL included, at INFO. A URL may
# carry an expanded key in its query, so only its warnings and errors pass.
logging.getLogger("httpx").setLevel(logging.WARNING)

_RENEWAL_TIMEOUT = 30
_RENEW_EARLY = 60
_SESSION_HEADER = "Mcp-Session-Id"
_FIXED_HEADERS = {
    "Content-Type": "application/json",
    "Accept": "application/json, text/event-stream",
}
_LOST_SESSION_BODIES = frozenset((
    "no valid session id provided",
    "bad request: no valid session id provided",
))
_SETTINGS_LINK = "senko://settings/mcp-servers/"

# X2/X7: one or two dollars, then a name, bare or inside a pair of braces.
_REFERENCE = re.compile(r"\$\$?(?:\{([A-Za-z_][A-Za-z0-9_]*)\}|([A-Za-z_][A-Za-z0-9_]*))")


class MCPError(Exception):
    """An expected failure, with the short code callers compare."""

    def __init__(self, code, message):
        super().__init__(message)
        self.code = code
        self.message = message


def expand_env(value):
    """Replace $NAME references in a string by environment values (X1-X8)."""
    if not isinstance(value, str):
        return value
    return _REFERENCE.sub(lambda found: os.environ.get(found.group(1) or found.group(2), ""), value)


def _is_lost_session(status, body):
    """S5, for a POST that carried a session id."""
    if status == 404:
        return True
    return status == 400 and body.strip().lower() in _LOST_SESSION_BODIES


_LINE_END = re.compile(r"\r\n|\r|\n")


def _stream_payloads(text):
    """The JSON values an event stream carries, in order (R5, R8).

    Lines end only at CR LF, CR or LF. The `data:` lines of one event (up to
    a blank line or the end) are joined with line feeds and parsed as one
    document; when that fails, each of them is tried alone, for servers that
    put several messages into one event.
    """
    payloads = []
    pending = []

    def dispatch():
        if not pending:
            return
        try:
            payloads.append(json.loads("\n".join(pending)))
        except ValueError:
            for piece in pending:
                try:
                    payloads.append(json.loads(piece))
                except ValueError:
                    continue
        del pending[:]

    # R5: a byte-order mark may open the stream; it is not part of a line.
    for line in _LINE_END.split(text.removeprefix("\ufeff")):
        line = line.strip()
        if not line:
            dispatch()
        elif line.startswith("data:"):
            pending.append(line[len("data:"):].strip())
    dispatch()
    return payloads


def _is_message_of_its_own(payload):
    """A notice or a request from the server, not an answer (R7)."""
    return isinstance(payload, dict) and "method" in payload


def _same_id(given, expected):
    """R10: the request's id, also when the server echoes it as text."""
    return given == expected or (isinstance(given, str) and given == str(expected))


def _answer_for(payload, expected):
    """R10: an answer with an id must carry the request's own."""
    if isinstance(payload, dict) and payload.get("id") is not None \
            and not _same_id(payload["id"], expected):
        raise MCPError("PARSE_ERROR", "the server answered another request")
    return payload


def _stream_answer(text, expected):
    """R6, R7, R9: the answer an event stream carries for request `expected`.

    The last payload with the request's id wins; notices and the server's own
    requests never count; a JSON null hides nothing.
    """
    usable = [payload for payload in _stream_payloads(text)
              if payload is not None and not _is_message_of_its_own(payload)]
    for payload in reversed(usable):
        if isinstance(payload, dict) and _same_id(payload.get("id"), expected):
            return payload
    if not usable:
        raise MCPError("PARSE_ERROR", "no JSON-RPC payload in SSE stream")
    return _answer_for(usable[-1], expected)


def _read_answer(response, expected):
    """The JSON value a response to request `expected` carries (R2-R10)."""
    if "text/event-stream" in response.headers.get("content-type", ""):
        return _stream_answer(response.text, expected)
    try:
        # R2: the text as httpx decodes it (the charset the server names).
        answer = json.loads(response.text)
    except ValueError as problem:
        raise MCPError("PARSE_ERROR", "invalid JSON response: %s" % problem) from None
    return _answer_for(answer, expected)


def _result_of(answer):
    """Turn an answer into its result, or raise what it reports (R11-R13)."""
    if not isinstance(answer, dict):
        return answer
    error = answer.get("error")
    if not error:
        return answer.get("result")
    if not isinstance(error, dict):
        raise MCPError("PARSE_ERROR", "the server's answer has an error member that is not an object")  # E1
    if "message" in error:
        raise MCPError("MCP_ERROR", error["message"])
    raise MCPError("MCP_ERROR", json.dumps(error))


def _renewal_is_due(record):
    """A6: a positive numeric expiry that is less than a minute away."""
    expires_at = record.get("expires_at")
    if not isinstance(expires_at, (int, float)) or expires_at <= 0:
        return False
    return time.time() > expires_at - _RENEW_EARLY


def _store_record(path, record):
    """Replace the token file as a whole; a failure is ignored (A8, A14).

    The side file is new each time and owner-only from the start, so the
    token is never readable by others, and a link at the old fixed side name
    is removed rather than written through.
    """
    folder = os.path.dirname(path)
    side = None
    try:
        os.makedirs(folder, exist_ok=True)
        _remove_quietly(path + ".new")
        descriptor, side = tempfile.mkstemp(
            prefix="." + os.path.basename(path) + ".", suffix=".new", dir=folder)
        with os.fdopen(descriptor, "w", encoding="utf-8") as handle:
            json.dump(record, handle)
        os.replace(side, path)  # A8: mkstemp made it 0600; nothing to change afterwards
        side = None
    except OSError:
        if side is not None:
            _remove_quietly(side)


def _remove_quietly(path):
    try:
        os.unlink(path)
    except OSError:
        pass


class HTTPTransport:
    def __init__(self, server, server_name):
        self._name = server_name
        self._url = expand_env(server.get("url") or "")
        self._uses_tokens = isinstance(server.get("oauth"), dict)
        # Headers the client sets itself are not taken from the entry, in any
        # letter case: the session id is the server's to hand out (S8), and
        # with tokens on the bearer token is the only authorisation (A15).
        owned = {"accept", "content-type", _SESSION_HEADER.lower()}
        if self._uses_tokens:
            owned.add("authorization")
        self._headers = {}
        for name, value in (server.get("headers") or {}).items():
            if name.lower() in owned:
                continue
            self._headers[name] = expand_env(value)
        self._headers.update(_FIXED_HEADERS)
        self._session = None
        self._greeted = False
        self._last_id = 0

    # -- operations ---------------------------------------------------------

    def list_tools(self):
        result = self._operation("tools/list", None)
        if not result:
            return []
        tools = result.get("tools") if isinstance(result, dict) else ()
        if tools is None:
            return []
        if not isinstance(tools, list):
            raise MCPError("PARSE_ERROR", "the server's tool list is not a list")  # E1
        return tools

    def call_tool(self, tool, arguments):
        return self._operation("tools/call", {"name": tool, "arguments": arguments or {}})

    def ping(self):
        self._require_httpx()
        self._forget_session()
        self._handshake()
        return True

    # -- handshake and the one repeat for a lost session ---------------------

    def _operation(self, method, params):
        self._require_httpx()
        self._handshake()
        try:
            return self._request(method, params)
        except MCPError as refusal:
            if refusal.code != "SESSION_REJECTED":
                raise
        # S4/RF2: one new handshake and one repeat; whatever happens now is final.
        self._forget_session()
        self._handshake()
        return self._request(method, params)

    def _require_httpx(self):
        if httpx is None:
            raise MCPError("CONNECTION_ERROR", "httpx unavailable")

    def _forget_session(self):
        self._session = None
        self._greeted = False

    def _handshake(self):
        if self._greeted:
            return
        self._request("initialize", {
            "protocolVersion": "2025-06-18",
            "capabilities": {},
            "clientInfo": {"name": "senko-mcp-cli", "version": "1.0.0"},
        })
        try:
            self._exchange("notifications/initialized", None, expects_answer=False)
        except MCPError:
            pass  # H14: a server that refuses the notice is still greeted
        self._greeted = True

    def _request(self, method, params):
        response = self._exchange(method, params, expects_answer=True)
        return _result_of(_read_answer(response, self._last_id))

    # -- one message, sent at most twice (A10) --------------------------------

    def _exchange(self, method, params, expects_answer):
        """POST one message and give back the response once its status is fine."""
        token = None
        for attempt in (1, 2):
            message = {"jsonrpc": "2.0", "method": method}
            if expects_answer:
                self._last_id += 1
                message["id"] = self._last_id
            if params is not None:
                message["params"] = params

            headers = dict(self._headers)
            if self._uses_tokens:
                if token is None:
                    token = self._access_token(forced=False)
                headers["Authorization"] = "Bearer %s" % token
            if self._session:
                headers[_SESSION_HEADER] = self._session

            limit = TIMEOUT_SECONDS
            try:
                response = httpx.post(self._url, json=message, headers=headers, timeout=limit)
            except httpx.TimeoutException:
                raise MCPError("TIMEOUT", "request timed out after %ds" % limit) from None
            except (httpx.LocalProtocolError, UnicodeError):
                # R22: httpx's own text may quote the offending header value.
                raise MCPError("CONNECTION_ERROR", "request could not be sent: "
                               "a header name or value is not valid HTTP") from None
            except httpx.InvalidURL:
                # E2: its text can quote the URL, which may carry a key.
                raise MCPError("CONNECTION_ERROR", "the server URL cannot be used") from None
            except httpx.HTTPError as problem:
                raise MCPError("CONNECTION_ERROR", str(problem)) from None

            handed_out = response.headers.get(_SESSION_HEADER)
            if handed_out:
                self._session = handed_out

            status = response.status_code
            if status == 401 and self._uses_tokens and attempt == 1:
                token = self._access_token(forced=True)
                continue
            if status >= 400:
                body = response.text
                turned_away = bool(headers.get(_SESSION_HEADER)) and _is_lost_session(status, body)
                raise MCPError("SESSION_REJECTED" if turned_away else "CONNECTION_ERROR",
                               "HTTP %d: %s" % (status, body[:200]))
            return response

    # -- stored OAuth tokens --------------------------------------------------

    def _auth_required(self, wording):
        link = _SETTINGS_LINK + quote(self._name, safe="")
        return MCPError("AUTH_REQUIRED", wording.format(name=self._name, link=link))

    def _token_path(self):
        """A5: the token file, which must lie inside the token folder."""
        folder = os.path.normpath(OAUTH_DIR)
        path = os.path.normpath(os.path.join(folder, self._name + ".json"))
        if not path.startswith(folder + os.sep):
            raise self._auth_required(
                "server '{name}' uses OAuth, but its name cannot be used to name its "
                "token file; give the server a name without '..' or a leading '/'")
        return path

    def _access_token(self, forced):
        """The bearer token for the next POST, renewed first when due or forced."""
        path = self._token_path()
        try:
            with open(path, encoding="utf-8") as handle:
                record = json.load(handle)
        except (OSError, ValueError):
            record = None
        if not isinstance(record, dict) or not record.get("access_token"):
            raise self._auth_required(
                "server '{name}' uses OAuth but has no stored token — tap "
                "[Authorize]({link}) to open its settings page and sign in")
        if not forced and not _renewal_is_due(record):
            return record["access_token"]

        granted = self._ask_for_renewal(record)
        if not isinstance(granted, dict) or not granted.get("access_token"):
            raise self._auth_required(
                "server '{name}' OAuth token expired and refresh failed — tap "
                "[Authorize]({link}) to re-authorize")

        record["access_token"] = granted["access_token"]
        if granted.get("refresh_token"):
            record["refresh_token"] = granted["refresh_token"]
        try:
            lasts = int(granted.get("expires_in"))
        except (TypeError, ValueError, OverflowError):
            lasts = 0
        # A8: without a usable lifetime the expiry becomes unknown (0), so the
        # next POST does not renew again; a 401 still renews (A10).
        record["expires_at"] = int(time.time()) + lasts if lasts > 0 else 0
        _store_record(path, record)
        return record["access_token"]

    def _ask_for_renewal(self, record):
        """The token endpoint's JSON answer, or None when there is none (A7, A9)."""
        endpoint = record.get("token_endpoint")
        form = {
            "grant_type": "refresh_token",
            "refresh_token": record.get("refresh_token"),
            "client_id": record.get("client_id"),
        }
        if not endpoint or not form["refresh_token"] or not form["client_id"]:
            return None
        for optional in ("client_secret", "resource"):
            if record.get(optional):
                form[optional] = record[optional]
        try:
            reply = httpx.post(endpoint, data=form, timeout=_RENEWAL_TIMEOUT)
            if reply.status_code >= 400:
                return None
            return reply.json()
        except (httpx.HTTPError, httpx.InvalidURL, TypeError, ValueError):
            return None
