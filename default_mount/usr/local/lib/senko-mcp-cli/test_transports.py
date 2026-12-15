"""Contract tests for transport.http.

The rules are in docs/cleanroom/shared/mcp-cli-transports.md; every test name
starts with the id of the rule it pins. Run from any directory:

    python3 test_transports.py

The transport talks to a scripted server on 127.0.0.1 (a free port, one per
test). Nothing leaves the machine, no real data file or token file is opened,
and the longest waits are the one-second limits the tests set through the
module's TIMEOUT_SECONDS constant.
"""
import contextlib
import io
import json
import logging
import os
import stat
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from unittest import mock
from urllib.parse import parse_qs

PACKAGE = Path(__file__).resolve().parent
sys.path.insert(0, str(PACKAGE))

import transport.http as http  # noqa: E402
from transport.http import HTTPTransport, MCPError, expand_env  # noqa: E402

SECRET = "tok-5b77e0-keep-out"
HELLO = {
    "protocolVersion": "2025-06-18",
    "capabilities": {},
    "clientInfo": {"name": "senko-mcp-cli", "version": "1.0.0"},
}
ACCEPT = "application/json, text/event-stream"
NO_TOKEN = ("server '{name}' uses OAuth but has no stored token — tap "
            "[Authorize](senko://settings/mcp-servers/{link}) to open its settings "
            "page and sign in")
NO_REFRESH = ("server '{name}' OAuth token expired and refresh failed — tap "
              "[Authorize](senko://settings/mcp-servers/{link}) to re-authorize")
PROXY_NAMES = ("HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "NO_PROXY",
               "http_proxy", "https_proxy", "all_proxy", "no_proxy")


def raised(case, action):
    """Run action, which must raise MCPError; give back (code, message)."""
    with case.assertRaises(MCPError) as caught:
        action()
    return caught.exception.code, caught.exception.message


# --------------------------------------------------------------------------
# The scripted HTTP server
# --------------------------------------------------------------------------

class Seen:
    """One request as the server received it."""

    def __init__(self, path, headers, raw):
        self.path = path
        self.headers = headers
        self.raw = raw
        try:
            self.msg = json.loads(raw)
        except ValueError:
            self.msg = None
        self.form = {k: v[0] for k, v in parse_qs(raw.decode("utf-8", "replace")).items()}

    @property
    def method(self):
        return self.msg.get("method") if isinstance(self.msg, dict) else None

    @property
    def rpc_id(self):
        return self.msg.get("id") if isinstance(self.msg, dict) else None

    @property
    def session(self):
        return self.headers.get("Mcp-Session-Id")


def as_json(seen, status=200, **members):
    """A JSON-RPC answer to `seen` as a plain JSON body."""
    body = {"jsonrpc": "2.0", "id": seen.rpc_id}
    body.update(members)
    return status, {"Content-Type": "application/json"}, json.dumps(body)


def as_stream(text, kind="text/event-stream"):
    return 200, {"Content-Type": kind}, text


class _Wire(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *args):
        pass

    def do_POST(self):
        size = int(self.headers.get("Content-Length") or 0)
        seen = Seen(self.path, self.headers, self.rfile.read(size))
        status, headers, body = self.server.owner.answer(seen)
        if isinstance(body, str):
            body = body.encode("utf-8")
        try:
            self.send_response(status)
            for name, value in headers.items():
                self.send_header(name, value)
            self.send_header("Content-Length", str(len(body)))
            self.send_header("Connection", "close")
            self.end_headers()
            self.wfile.write(body)
        except OSError:
            pass
        self.close_connection = True


class _Quiet(ThreadingHTTPServer):
    daemon_threads = True

    def handle_error(self, request, client_address):
        pass


class Stub:
    """A loopback MCP server. `script(seen)` may return (status, headers, body)
    to take over one request; returning None lets the polite default answer."""

    def __init__(self, script=None, session=None):
        self.script = script
        self.session = session
        self.seen = []
        self.gate = threading.Event()
        self._guard = threading.Lock()
        self._server = _Quiet(("127.0.0.1", 0), _Wire)
        self._server.owner = self
        self.port = self._server.server_address[1]
        self.url = "http://127.0.0.1:%d/mcp" % self.port
        threading.Thread(target=self._server.serve_forever, args=(0.01,), daemon=True).start()

    def close(self):
        self.gate.set()
        self._server.shutdown()
        self._server.server_close()

    def answer(self, seen):
        with self._guard:
            self.seen.append(seen)
        custom = self.script(seen) if self.script else None
        return custom if custom is not None else self.polite(seen)

    def polite(self, seen):
        if seen.rpc_id is None:
            return 202, {}, ""
        if seen.method == "initialize":
            status, headers, body = as_json(seen, result={
                "protocolVersion": "2025-06-18", "capabilities": {"tools": {}},
                "serverInfo": {"name": "stub", "version": "0"}})
            if self.session:
                headers["Mcp-Session-Id"] = self.session
            return status, headers, body
        if seen.method == "tools/list":
            return as_json(seen, result={"tools": [{"name": "echo"}]})
        return as_json(seen, result={"sent": seen.msg.get("params")})

    def methods(self):
        return [seen.method for seen in self.seen]

    def count(self, method):
        return self.methods().count(method)

    def of(self, method):
        return [seen for seen in self.seen if seen.method == method]


class HttpCase(unittest.TestCase):
    def setUp(self):
        clean = {k: v for k, v in os.environ.items() if k not in PROXY_NAMES}
        swap = mock.patch.dict(os.environ, clean, clear=True)
        swap.start()
        self.addCleanup(swap.stop)

    def stub(self, script=None, session=None):
        server = Stub(script, session)
        self.addCleanup(server.close)
        return server

    def client(self, server, name="remote", **entry):
        entry.setdefault("url", server.url)
        return HTTPTransport(entry, name)

    def ready(self, script=None, session=None, **entry):
        """A stub and a transport that has already done its handshake."""
        server = self.stub(None, session)
        client = self.client(server, **entry)
        client.ping()
        del server.seen[:]
        server.script = script
        return server, client

    def limit(self, seconds):
        swap = mock.patch.object(http, "TIMEOUT_SECONDS", seconds)
        swap.start()
        self.addCleanup(swap.stop)


# --------------------------------------------------------------------------
# N: names
# --------------------------------------------------------------------------

class NameTests(HttpCase):
    def test_N1_error_carries_code_and_message(self):
        error = MCPError("SOME_CODE", "what went wrong")
        self.assertIsInstance(error, Exception)
        self.assertEqual((error.code, error.message), ("SOME_CODE", "what went wrong"))
        self.assertEqual(str(error), "what went wrong")
        self.assertEqual(error.args, ("what went wrong",))

    def test_N2_constants(self):
        self.assertEqual(http.TIMEOUT_SECONDS, 300)
        self.assertEqual(http.OAUTH_DIR, "/var/senko/mcp-servers/oauth")

    def test_N3_requests_go_through_the_post_function_of_the_httpx_module(self):
        import httpx
        self.assertIs(http.httpx, httpx)
        calls = []

        def stand_in(url, json, **rest):
            calls.append((url, json.get("method")))
            return httpx.Response(200, json={"jsonrpc": "2.0", "id": json.get("id"),
                                             "result": {"tools": [{"name": "swapped"}]}})

        with mock.patch.object(httpx, "post", side_effect=stand_in):
            tools = HTTPTransport({"url": "https://nowhere.invalid/mcp"}, "n4").list_tools()
        self.assertEqual(tools, [{"name": "swapped"}])
        self.assertEqual(calls, [("https://nowhere.invalid/mcp", "initialize"),
                                 ("https://nowhere.invalid/mcp", "notifications/initialized"),
                                 ("https://nowhere.invalid/mcp", "tools/list")])

    def test_N4_without_httpx_the_module_loads_and_calls_fail_cleanly(self):
        with mock.patch.object(http, "httpx", None):
            client = HTTPTransport({"url": "http://127.0.0.1:9/mcp"}, "n5")
            for action in (client.ping, client.list_tools, lambda: client.call_tool("t", {})):
                self.assertEqual(raised(self, action), ("CONNECTION_ERROR", "httpx unavailable"))
        probe = ("import sys; sys.modules['httpx'] = None; sys.path.insert(0, sys.argv[1]);"
                 "import transport.http as h;"
                 "print(h.httpx is None, h.expand_env('x'))")
        done = subprocess.run([sys.executable, "-c", probe, str(PACKAGE)],
                              capture_output=True, text=True)
        self.assertEqual((done.returncode, done.stdout.split()), (0, ["True", "x"]), done.stderr)


# --------------------------------------------------------------------------
# X: expand_env
# --------------------------------------------------------------------------

class ExpandTests(unittest.TestCase):
    def setUp(self):
        swap = mock.patch.dict(os.environ, {"X_ONE": "uno", "X_TWO": "dos", "_x9": "under",
                                            "X_REF": "$X_ONE", "X_ONE_more": "longer"})
        swap.start()
        self.addCleanup(swap.stop)
        os.environ.pop("X_UNSET", None)

    def test_X1_non_strings_come_back_untouched(self):
        for value in (None, 7, 1.5, True, ["$X_ONE"], {"k": "$X_ONE"}, b"$X_ONE"):
            self.assertIs(expand_env(value), value)

    def test_X2_four_spellings_of_a_reference(self):
        for text in ("$X_ONE", "${X_ONE}", "$$X_ONE", "$${X_ONE}"):
            self.assertEqual(expand_env(text), "uno", text)
        self.assertEqual(expand_env("a-$X_ONE-${X_TWO}-$$_x9."), "a-uno-dos-under.")

    def test_X3_unset_variable_becomes_empty(self):
        self.assertEqual(expand_env("[$X_UNSET]"), "[]")
        self.assertEqual(expand_env("[${X_UNSET}]"), "[]")

    def test_X4_name_is_the_longest_run_of_name_characters(self):
        self.assertEqual(expand_env("$X_ONE_more"), "longer")
        self.assertEqual(expand_env("$X_ONE/path"), "uno/path")
        self.assertEqual(expand_env("$X_ONE.txt"), "uno.txt")
        self.assertEqual(expand_env("${X_ONE}_more"), "uno_more")

    def test_X5_text_that_is_not_a_reference_stays(self):
        for text in ("", "plain", "$", "$$", "cost $5", "${}", "$ X_ONE", "$-X_ONE",
                     "$9X", "100%", "{X_ONE}"):
            self.assertEqual(expand_env(text), text, text)

    def test_X6_one_pass_only(self):
        self.assertEqual(expand_env("$X_REF"), "$X_ONE")
        self.assertEqual(expand_env("$$$X_ONE"), "$uno")

    def test_X7_braces_come_in_pairs(self):
        self.assertEqual(expand_env("${X_ONE"), "${X_ONE")
        self.assertEqual(expand_env("$X_ONE}"), "uno}")
        self.assertEqual(expand_env("${X_ONE}}"), "uno}")
        self.assertEqual(expand_env("${X_ONE:-other}"), "${X_ONE:-other}")
        self.assertEqual(expand_env("$${X_ONE"), "$${X_ONE")

    def test_X8_environment_is_read_at_each_call(self):
        self.assertEqual(expand_env("$X_ONE"), "uno")
        os.environ["X_ONE"] = "changed"
        self.assertEqual(expand_env("$X_ONE"), "changed")
        del os.environ["X_ONE"]
        self.assertEqual(expand_env("$X_ONE"), "")


# --------------------------------------------------------------------------
# H: HTTP requests and the handshake
# --------------------------------------------------------------------------

class HttpRequestTests(HttpCase):
    def test_H1_building_a_transport_contacts_nobody_and_checks_nothing(self):
        server = self.stub()
        self.client(server)
        HTTPTransport({}, "empty")
        HTTPTransport({"url": "not a url", "headers": None}, "odd")
        self.assertEqual(server.seen, [])

    def test_H2_url_and_header_values_are_expanded_once_when_built(self):
        server = self.stub()
        with mock.patch.dict(os.environ, {"H2_PORT": str(server.port), "H2_KEY": "first"}):
            client = HTTPTransport({"url": "http://127.0.0.1:$H2_PORT/mcp?k=${H2_KEY}",
                                    "headers": {"X-Key": "v-$$H2_KEY", "$H2_KEY": "name stays",
                                                "X-Plain": "as is"}}, "h2")
            os.environ["H2_KEY"] = "second"
            client.ping()
        first = server.seen[0]
        self.assertEqual(first.path, "/mcp?k=first")
        self.assertEqual(first.headers.get("X-Key"), "v-first")
        self.assertEqual(first.headers.get("$H2_KEY"), "name stays")
        self.assertEqual(first.headers.get("X-Plain"), "as is")

    def test_H3_first_call_sends_hello_then_notice_then_the_request(self):
        for action, last in ((lambda c: c.list_tools(), "tools/list"),
                             (lambda c: c.call_tool("echo", {"a": 1}), "tools/call")):
            server = self.stub()
            action(self.client(server))
            self.assertEqual(server.methods(), ["initialize", "notifications/initialized", last])
            self.assertEqual({seen.path for seen in server.seen}, {"/mcp"})

    def test_H4_hello_message(self):
        server = self.stub()
        self.client(server).ping()
        self.assertEqual(server.seen[0].msg,
                         {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": HELLO})

    def test_H5_notice_has_no_id_and_no_params(self):
        server = self.stub()
        self.client(server).ping()
        self.assertEqual(server.seen[1].msg,
                         {"jsonrpc": "2.0", "method": "notifications/initialized"})

    def test_H6_list_and_call_messages(self):
        server, client = self.ready()
        client.list_tools()
        client.call_tool("echo", {"text": "hi", "n": [1, 2]})
        listing, calling = server.seen
        self.assertEqual(sorted(listing.msg), ["id", "jsonrpc", "method"])
        self.assertEqual(listing.msg["method"], "tools/list")
        self.assertEqual(calling.msg["params"],
                         {"name": "echo", "arguments": {"text": "hi", "n": [1, 2]}})
        self.assertEqual(calling.msg["jsonrpc"], "2.0")

    def test_H7_missing_arguments_are_sent_as_an_empty_object(self):
        server, client = self.ready()
        for empty in (None, {}, [], "", 0):
            client.call_tool("echo", empty)
        self.assertEqual([seen.msg["params"] for seen in server.seen],
                         [{"name": "echo", "arguments": {}}] * 5)

    def test_H8_ids_count_up_from_one_and_notices_take_none(self):
        server = self.stub()
        client = self.client(server)
        client.list_tools()
        client.call_tool("echo", {})
        client.ping()
        client.list_tools()
        self.assertEqual([(seen.method, seen.rpc_id) for seen in server.seen], [
            ("initialize", 1), ("notifications/initialized", None), ("tools/list", 2),
            ("tools/call", 3),
            ("initialize", 4), ("notifications/initialized", None),
            ("tools/list", 5)])
        other = self.client(server)
        other.ping()
        self.assertEqual(server.seen[-2].rpc_id, 1)

    def test_H9_fixed_headers_on_every_request(self):
        server = self.stub()
        self.client(server, headers={"accept": "text/html", "ACCEPT": "*/*",
                                     "content-type": "text/plain", "Content-TYPE": "x/y",
                                     "X-Team": "blue"}).call_tool("echo", {})
        self.assertEqual(len(server.seen), 3)
        for seen in server.seen:
            self.assertEqual(seen.headers.get_all("Accept"), [ACCEPT])
            self.assertEqual(seen.headers.get_all("Content-Type"), ["application/json"])
            self.assertEqual(seen.headers.get("X-Team"), "blue")

    def test_H10_nothing_extra_is_sent_by_default(self):
        server = self.stub()
        self.client(server).call_tool("echo", {})
        for seen in server.seen:
            for name in ("Authorization", "Mcp-Session-Id", "MCP-Protocol-Version", "Cookie"):
                self.assertIsNone(seen.headers.get(name), name)

    def test_H11_one_handshake_for_the_life_of_a_transport(self):
        server = self.stub()
        client = self.client(server)
        client.call_tool("echo", {"n": 1})
        client.list_tools()
        again = client.call_tool("echo", {"n": 2})
        self.assertEqual(server.methods(), ["initialize", "notifications/initialized",
                                            "tools/call", "tools/list", "tools/call"])
        self.assertEqual(again, {"sent": {"name": "echo", "arguments": {"n": 2}}})

    def test_H12_whatever_the_server_answers_to_hello_is_accepted(self):
        for result in ({"protocolVersion": "2024-11-05"}, {"protocolVersion": "1999-01-01"},
                       {}, None, "fine", 3, ["x"]):
            def script(seen, result=result):
                if seen.method == "initialize":
                    return as_json(seen, result=result)
            server = self.stub(script)
            client = self.client(server)
            self.assertIs(client.ping(), True)
            self.assertEqual(client.list_tools(), [{"name": "echo"}])
            self.assertIsNone(server.seen[-1].headers.get("MCP-Protocol-Version"))

    def test_H13_failed_hello_is_reported_and_tried_again_next_time(self):
        broken = [True]

        def script(seen):
            if seen.method == "initialize" and broken[0]:
                return as_json(seen, error={"code": -32600, "message": "not yet"})

        server = self.stub(script)
        client = self.client(server)
        self.assertEqual(raised(self, client.list_tools), ("MCP_ERROR", "not yet"))
        self.assertEqual(server.methods(), ["initialize"])
        broken[0] = False
        self.assertEqual(client.list_tools(), [{"name": "echo"}])
        self.assertEqual(server.methods(), ["initialize", "initialize",
                                            "notifications/initialized", "tools/list"])

    def test_H14_a_refused_notice_does_not_fail_the_handshake(self):
        for refusal in ((500, {}, "no notices here"), (404, {}, ""), (400, {}, "bad")):
            def script(seen, refusal=refusal):
                if seen.method == "notifications/initialized":
                    return refusal
            server = self.stub(script)
            client = self.client(server)
            self.assertEqual(client.list_tools(), [{"name": "echo"}])
            client.list_tools()
            self.assertEqual(server.count("initialize"), 1)
            self.assertEqual(server.count("notifications/initialized"), 1)

    def test_H15_ping_is_a_fresh_handshake_and_nothing_else(self):
        server = self.stub(session="s-1")
        client = self.client(server)
        client.call_tool("echo", {})
        del server.seen[:]
        server.session = "s-2"
        self.assertIs(client.ping(), True)
        self.assertEqual([(seen.method, seen.session) for seen in server.seen],
                         [("initialize", None), ("notifications/initialized", "s-2")])
        client.call_tool("echo", {})
        self.assertEqual([(seen.method, seen.session) for seen in server.seen[2:]],
                         [("tools/call", "s-2")])

    def test_H16_failed_ping_is_reported_and_leaves_no_handshake_behind(self):
        down = [True]

        def script(seen):
            if seen.method == "initialize" and down[0]:
                return 503, {}, "resting"

        server, client = self.ready(script, session="s-1")
        self.assertEqual(raised(self, client.ping), ("CONNECTION_ERROR", "HTTP 503: resting"))
        down[0] = False
        client.list_tools()
        self.assertEqual(server.methods(), ["initialize", "initialize",
                                            "notifications/initialized", "tools/list"])
        self.assertEqual([seen.session for seen in server.seen[:2]], [None, None])

    def test_H17_list_gives_the_tools_member_or_an_empty_list(self):
        answers = [({"tools": [{"name": "a"}, {"name": "b"}], "nextCursor": "more"},
                    [{"name": "a"}, {"name": "b"}]),
                   ({"tools": []}, []), ({}, []), (None, []), ({"other": 1}, [])]
        for result, expected in answers:
            def script(seen, result=result):
                if seen.method == "tools/list":
                    return as_json(seen, result=result)
            server, client = self.ready(script)
            self.assertEqual(client.list_tools(), expected)
            self.assertEqual(server.methods(), ["tools/list"])

    def test_H18_call_gives_the_result_member_as_it_came(self):
        flagged = {"content": [{"type": "text", "text": "it broke"}], "isError": True}
        for result in (flagged, {"content": []}, "text", 0, None, [1]):
            def script(seen, result=result):
                if seen.method == "tools/call":
                    return as_json(seen, result=result)
            server, client = self.ready(script)
            self.assertEqual(client.call_tool("echo", {}), result)
        server, client = self.ready(lambda seen: as_json(seen))
        self.assertIsNone(client.call_tool("echo", {}))


# --------------------------------------------------------------------------
# R: HTTP answers
# --------------------------------------------------------------------------

class HttpAnswerTests(HttpCase):
    def call_with(self, reply):
        """Result of one tools/call that the server answers with `reply`."""
        def script(seen):
            if seen.method == "tools/call":
                return reply(seen) if callable(reply) else reply
        self.server, client = self.ready(script)
        return client.call_tool("echo", {})

    def test_R1_answer_to_a_notice_is_not_read(self):
        for reply in ((202, {}, ""), (204, {}, ""), (200, {}, "<html>ok</html>"),
                      (200, {"Content-Type": "text/event-stream"}, "nothing useful")):
            def script(seen, reply=reply):
                if seen.rpc_id is None:
                    return reply
            server = self.stub(script)
            self.assertIs(self.client(server).ping(), True)

    def test_R2_plain_json_answer(self):
        for kind in ("application/json", "application/json; charset=utf-8", "text/plain", None):
            def reply(seen, kind=kind):
                status, headers, body = as_json(seen, result={"ok": kind})
                return status, ({"Content-Type": kind} if kind else {}), body
            self.assertEqual(self.call_with(reply), {"ok": kind})

    def test_R2_body_text_is_decoded_the_way_the_content_type_says(self):
        def latin(seen):
            body = json.dumps({"jsonrpc": "2.0", "id": seen.rpc_id, "result": {"word": "caf\u00e9"}},
                              ensure_ascii=False)
            return 200, {"Content-Type": "application/json; charset=iso-8859-1"}, body.encode("latin-1")
        self.assertEqual(self.call_with(latin), {"word": "caf\u00e9"})

    def test_R3_body_that_is_not_json(self):
        for status, body in ((200, ""), (202, ""), (204, ""), (200, "<html>hello</html>"),
                             (200, '{"jsonrpc": "2.0", ')):
            code, message = raised(self, lambda: self.call_with((status, {}, body)))
            self.assertEqual(code, "PARSE_ERROR")
            self.assertTrue(message.startswith("invalid JSON response: "), message)
            self.assertGreater(len(message), len("invalid JSON response: "))
            self.assertEqual(self.server.methods(), ["tools/call"])

    def test_R4_event_stream_answer(self):
        for kind in ("text/event-stream", "text/event-stream; charset=utf-8"):
            def reply(seen, kind=kind):
                frame = json.dumps({"jsonrpc": "2.0", "id": seen.rpc_id, "result": {"via": "stream"}})
                return as_stream("event: message\ndata: %s\n\n" % frame, kind)
            self.assertEqual(self.call_with(reply), {"via": "stream"})

    def test_R5_stream_lines_that_are_skipped(self):
        def reply(seen):
            frame = json.dumps({"jsonrpc": "2.0", "id": seen.rpc_id, "result": {"n": 1}})
            return as_stream(
                ": keep-alive comment\r\n"
                "retry: 3000\r\n"
                "id: 41\r\n"
                "event: message\r\n"
                "\r\n"
                "data: not json at all\r\n"
                "data:\r\n"
                "   data:" + frame + "   \r\n"
                "datum: {\"result\": \"wrong field\"}\r\n"
                "{\"result\": \"no field name\"}\r\n"
                "\r\n")
        self.assertEqual(self.call_with(reply), {"n": 1})

    def test_R5_where_a_stream_is_cut_into_lines(self):
        def frame(seen, text):
            return json.dumps({"jsonrpc": "2.0", "id": seen.rpc_id, "result": {"text": text}},
                              ensure_ascii=False)

        def bare_returns(seen):
            return as_stream("event: message\rdata: %s\rdata: %s\r\r"
                             % (frame(seen, "one"), frame(seen, "two")))
        self.assertEqual(self.call_with(bare_returns), {"text": "two"})

        # Only CR LF, a lone CR and LF end a line; other characters that some
        # systems treat as line ends are ordinary text inside a JSON string.
        for breaker in ("\u2028", "\u2029", "\u0085", "\x0b", "\x0c", "\x1c"):
            def inside(seen, breaker=breaker):
                return as_stream("data: %s\n\n" % frame(seen, "before" + breaker + "after"))
            self.assertEqual(self.call_with(inside), {"text": "before" + breaker + "after"},
                             repr(breaker))

    def test_R5_a_byte_order_mark_before_the_stream_is_dropped(self):
        def reply(seen):
            frame = json.dumps({"jsonrpc": "2.0", "id": seen.rpc_id, "result": {"bom": True}})
            return as_stream("\ufeffdata: %s\n\n" % frame)
        self.assertEqual(self.call_with(reply), {"bom": True})

    def test_R6_last_readable_data_line_is_the_answer(self):
        def reply(seen):
            lines = [{"jsonrpc": "2.0", "method": "notifications/progress", "params": {"p": 1}},
                     {"jsonrpc": "2.0", "id": seen.rpc_id, "result": {"which": "first"}},
                     {"jsonrpc": "2.0", "id": seen.rpc_id, "result": {"which": "last"}}]
            text = "".join("event: message\ndata: %s\n\n" % json.dumps(line) for line in lines)
            return as_stream(text + "data: trailing words\n\n")
        self.assertEqual(self.call_with(reply), {"which": "last"})

    def test_R7_messages_around_the_answer_do_not_replace_it(self):
        def reply(seen):
            early = {"jsonrpc": "2.0", "id": 900, "method": "roots/list"}
            real = {"jsonrpc": "2.0", "id": seen.rpc_id, "result": {"real": True}}
            late = {"jsonrpc": "2.0", "method": "notifications/message", "params": {}}
            other = {"jsonrpc": "2.0", "id": seen.rpc_id + 50, "result": {"real": False}}
            return as_stream("".join("data: %s\n\n" % json.dumps(m) for m in (early, real, late, other)))
        self.assertEqual(self.call_with(reply), {"real": True})

        def only_notices(seen):
            late = {"jsonrpc": "2.0", "method": "notifications/message", "params": {}}
            return as_stream("data: %s\n\n" % json.dumps(late))
        self.assertEqual(raised(self, lambda: self.call_with(only_notices)),
                         ("PARSE_ERROR", "no JSON-RPC payload in SSE stream"))

    def test_R8_data_lines_of_one_event_are_joined(self):
        def split_only(seen):
            return as_stream('data: {"jsonrpc": "2.0", "id": %d,\ndata: "result": {"x": 1}}\n\n'
                             % seen.rpc_id)
        self.assertEqual(self.call_with(split_only), {"x": 1})

        def split_without_end(seen):
            return as_stream('data: {"jsonrpc": "2.0", "id": %d,\r\ndata:"result": {"x": 4}}'
                             % seen.rpc_id)
        self.assertEqual(self.call_with(split_without_end), {"x": 4})

    def test_R9_stream_without_a_readable_data_line(self):
        for text in ("", ": only a comment\n\n", "event: message\n\n", "data: words\n\n"):
            self.assertEqual(raised(self, lambda: self.call_with(as_stream(text))),
                             ("PARSE_ERROR", "no JSON-RPC payload in SSE stream"))
            self.assertEqual(self.server.methods(), ["tools/call"])

    def test_R9_a_null_payload_hides_nothing(self):
        def reply(seen):
            real = json.dumps({"jsonrpc": "2.0", "id": seen.rpc_id, "result": {"real": True}})
            return as_stream("data: %s\n\ndata: null\n\n" % real)
        self.assertEqual(self.call_with(reply), {"real": True})
        self.assertEqual(raised(self, lambda: self.call_with(as_stream("data: null\n\n"))),
                         ("PARSE_ERROR", "no JSON-RPC payload in SSE stream"))

    def test_R10_an_answer_to_another_request_is_refused(self):
        refused = ("PARSE_ERROR", "the server answered another request")

        def other_id(seen):
            return 200, {"Content-Type": "application/json"}, json.dumps(
                {"jsonrpc": "2.0", "id": "someone-else", "result": {"taken": True}})
        self.assertEqual(raised(self, lambda: self.call_with(other_id)), refused)

        def other_id_stream(seen):
            return as_stream('data: {"jsonrpc": "2.0", "id": 9999, "result": {"taken": 2}}\n\n')
        self.assertEqual(raised(self, lambda: self.call_with(other_id_stream)), refused)

        def null_id_error(seen):
            return 200, {"Content-Type": "application/json"}, json.dumps(
                {"jsonrpc": "2.0", "id": None, "error": {"code": -32700, "message": "parse error"}})
        self.assertEqual(raised(self, lambda: self.call_with(null_id_error)),
                         ("MCP_ERROR", "parse error"))

    def test_R10_an_id_echoed_as_text_still_matches(self):
        def text_id(seen):
            return 200, {"Content-Type": "application/json"}, json.dumps(
                {"jsonrpc": "2.0", "id": str(seen.rpc_id), "result": {"taken": True}})
        self.assertEqual(self.call_with(text_id), {"taken": True})

        def text_id_stream(seen):
            late = {"jsonrpc": "2.0", "method": "notifications/message", "params": {}}
            answer = {"jsonrpc": "2.0", "id": str(seen.rpc_id), "result": {"taken": 2}}
            return as_stream("data: %s\n\ndata: %s\n\n" % (json.dumps(answer), json.dumps(late)))
        self.assertEqual(self.call_with(text_id_stream), {"taken": 2})

    def test_R11_error_member_becomes_an_error(self):
        told = [({"code": -32602, "message": "Unknown tool: echo"}, "Unknown tool: echo"),
                ({"code": -32000, "message": "", "data": 1}, ""),
                ({"code": -32000}, '{"code": -32000}'),
                ({"code": 1, "data": {"why": "x"}}, '{"code": 1, "data": {"why": "x"}}')]
        for error, text in told:
            reply = lambda seen, error=error: as_json(seen, error=error, result={"ignored": 1})  # noqa: E731
            self.assertEqual(raised(self, lambda: self.call_with(reply)), ("MCP_ERROR", text))
            self.assertEqual(self.server.methods(), ["tools/call"])

    def test_R12_empty_error_member_is_no_error(self):
        for empty in (None, {}, 0, "", []):
            reply = lambda seen, empty=empty: as_json(seen, error=empty, result={"fine": 1})  # noqa: E731
            self.assertEqual(self.call_with(reply), {"fine": 1})

    def test_R13_answer_that_is_not_an_object_is_handed_over_whole(self):
        for body in ([1, 2], "words", 12, None, True):
            reply = (200, {"Content-Type": "application/json"}, json.dumps(body))
            self.assertEqual(self.call_with(reply), body)

    def test_R14_status_400_and_up_is_a_connection_error(self):
        for status in (400, 401, 403, 404, 405, 429, 500, 502, 503):
            reply = (status, {"Content-Type": "text/plain"}, "  refused, sorry\n")
            self.assertEqual(raised(self, lambda: self.call_with(reply)),
                             ("CONNECTION_ERROR", "HTTP %d:   refused, sorry\n" % status))
            self.assertEqual(self.server.methods(), ["tools/call"])
        self.assertEqual(raised(self, lambda: self.call_with((500, {}, ""))),
                         ("CONNECTION_ERROR", "HTTP 500: "))

    def test_R15_error_text_is_cut_after_200_characters(self):
        for size in (199, 200, 201, 5000):
            body = ("abcdefghij" * 500)[:size]
            code, message = raised(self, lambda: self.call_with((500, {}, body)))
            self.assertEqual(message, "HTTP 500: " + body[:200])

    def test_R16_status_is_judged_before_the_body(self):
        well_formed = lambda seen: as_json(seen, status=500, result={"looks": "fine"})  # noqa: E731
        code, message = raised(self, lambda: self.call_with(well_formed))
        self.assertEqual(code, "CONNECTION_ERROR")
        self.assertTrue(message.startswith('HTTP 500: {"jsonrpc"'), message)
        with_error = lambda seen: as_json(seen, status=400, error={"code": 1, "message": "inner"})  # noqa: E731
        self.assertEqual(raised(self, lambda: self.call_with(with_error))[0], "CONNECTION_ERROR")

    def test_R17_redirects_are_not_followed(self):
        for status in (301, 302, 307, 308):
            def reply(seen, status=status):
                return status, {"Location": "http://127.0.0.1:%d/elsewhere" % self.server.port}, ""
            code, message = raised(self, lambda: self.call_with(reply))
            self.assertEqual(code, "PARSE_ERROR")
            self.assertEqual([seen.path for seen in self.server.seen], ["/mcp"])
        moved_with_body = lambda seen: as_json(seen, status=302, result={"odd": True})  # noqa: E731
        self.assertEqual(self.call_with(moved_with_body), {"odd": True})

    def test_R18_no_answer_within_the_limit(self):
        def script(seen):
            if seen.method == "tools/call":
                server.gate.wait(20)
                return as_json(seen, result={"late": True})

        server, client = self.ready(script)
        self.limit(1)
        began = time.monotonic()
        code, message = raised(self, lambda: client.call_tool("slow", {}))
        took = time.monotonic() - began
        self.assertEqual((code, message), ("TIMEOUT", "request timed out after 1s"))
        self.assertGreaterEqual(took, 0.9)
        self.assertLess(took, 8)
        self.assertEqual(server.methods(), ["tools/call"])
        server.script = None
        self.assertEqual(client.list_tools(), [{"name": "echo"}])
        self.assertEqual(server.methods(), ["tools/call", "tools/list"])

    def test_R19_server_that_cannot_be_reached(self):
        server = self.stub()
        server.close()
        for action in (lambda c: c.ping(), lambda c: c.list_tools(), lambda c: c.call_tool("t", {})):
            code, message = raised(self, lambda: action(self.client(server)))
            self.assertEqual(code, "CONNECTION_ERROR")
            self.assertTrue(message)
        for url in ("", "no-scheme.invalid/mcp", "ftp://127.0.0.1/mcp"):
            code, message = raised(self, HTTPTransport({"url": url}, "r19").ping)
            self.assertEqual(code, "CONNECTION_ERROR")
            self.assertTrue(message)

    def test_R20_a_failed_request_is_sent_once(self):
        failures = [lambda seen: as_json(seen, error={"code": -32000,
                                                        "message": "done, but the session log failed"}),
                    (500, {}, "done, but the session log failed"),
                    (400, {}, "session trouble of some other kind"),
                    (200, {}, "not json"),
                    as_stream("data: nope\n\n")]
        for reply in failures:
            for action in (lambda c: c.call_tool("book", {}), lambda c: c.list_tools()):
                def script(seen, reply=reply):
                    if seen.method in ("tools/call", "tools/list"):
                        return reply(seen) if callable(reply) else reply
                server, client = self.ready(script, session="held")
                with self.assertRaises(MCPError):
                    action(client)
                self.assertEqual(len(server.seen), 1, server.methods())

    def test_R21_proxy_settings_of_the_environment_are_used(self):
        proxy = self.stub()
        with mock.patch.dict(os.environ, {"HTTP_PROXY": "http://127.0.0.1:%d" % proxy.port,
                                          "http_proxy": "http://127.0.0.1:%d" % proxy.port}):
            HTTPTransport({"url": "http://mcp.invalid/mcp"}, "r21").ping()
        self.assertEqual(proxy.methods(), ["initialize", "notifications/initialized"])
        self.assertEqual(proxy.seen[0].path, "http://mcp.invalid/mcp")


# --------------------------------------------------------------------------
# S: the HTTP session
# --------------------------------------------------------------------------

class HttpSessionTests(HttpCase):
    GONE = (404, {}, "Not Found")

    def forgetful(self, times, reply=None, session="first"):
        """A ready pair whose server turns away the next `times` requests that
        are not part of a handshake."""
        left = [times]

        def script(seen):
            if seen.method in ("tools/call", "tools/list") and left[0] > 0:
                left[0] -= 1
                return reply or self.GONE

        return self.ready(script, session=session)

    def test_S1_session_id_is_kept_and_sent_back(self):
        server = self.stub(session="abc-1")
        client = self.client(server)
        client.list_tools()
        client.call_tool("echo", {})
        self.assertEqual([seen.session for seen in server.seen], [None, "abc-1", "abc-1", "abc-1"])

    def test_S2_a_newer_session_id_from_any_answer_replaces_it(self):
        def script(seen):
            if seen.method == "tools/list":
                status, headers, body = as_json(seen, result={"tools": []})
                headers["mcp-session-id"] = "from-list"
                return status, headers, body
            if seen.method == "tools/call" and seen.msg["params"]["name"] == "fail":
                return 500, {"MCP-SESSION-ID": "from-error"}, "oops"
            if seen.rpc_id is None:
                return 202, {"Mcp-Session-Id": "from-notice"}, ""

        server = self.stub(script, session="from-hello")
        client = self.client(server)
        client.list_tools()
        client.call_tool("echo", {})
        with self.assertRaises(MCPError):
            client.call_tool("fail", {})
        client.call_tool("echo", {})
        self.assertEqual([(seen.method, seen.session) for seen in server.seen], [
            ("initialize", None), ("notifications/initialized", "from-hello"),
            ("tools/list", "from-notice"), ("tools/call", "from-list"),
            ("tools/call", "from-list"), ("tools/call", "from-error")])

    def test_S3_server_without_sessions_gets_no_session_header(self):
        server = self.stub()
        client = self.client(server)
        client.list_tools()
        client.call_tool("echo", {})
        client.ping()
        client.call_tool("echo", {})
        self.assertEqual({seen.session for seen in server.seen}, {None})

    def test_S4_turned_away_session_is_replaced_and_the_request_repeated(self):
        for action, method in ((lambda c: c.call_tool("echo", {"n": 2}), "tools/call"),
                               (lambda c: c.list_tools(), "tools/list")):
            server, client = self.forgetful(1)
            server.session = "second"
            result = action(client)
            self.assertEqual([(seen.method, seen.session) for seen in server.seen], [
                (method, "first"), ("initialize", None),
                ("notifications/initialized", "second"), (method, "second")])
            self.assertNotEqual(server.seen[0].rpc_id, server.seen[3].rpc_id)
            self.assertEqual(server.seen[0].msg.get("params"), server.seen[3].msg.get("params"))
            if method == "tools/call":
                self.assertEqual(result, {"sent": {"name": "echo", "arguments": {"n": 2}}})
            else:
                self.assertEqual(result, [{"name": "echo"}])
            del server.seen[:]
            action(client)
            self.assertEqual(server.methods(), [method])

    def test_S5_which_answers_count_as_a_turned_away_session(self):
        turned_away = [(404, "Not Found"), (404, ""), (404, '{"error": "x"}'),
                       (400, "No valid session ID provided"),
                       (400, "Bad Request: No valid session ID provided"),
                       (400, "  bad request: no valid SESSION id provided \n")]
        for status, text in turned_away:
            server, client = self.forgetful(1, (status, {}, text))
            client.call_tool("echo", {})
            self.assertEqual(server.count("initialize"), 1, (status, text))
        not_that = [(400, "Bad Request: Server already initialized"),
                    (400, "No valid session ID provided."),
                    (400, "Error: Bad Request: No valid session ID provided"),
                    (400, ""), (401, "No valid session ID provided"),
                    (410, "Gone"), (500, "session expired")]
        for status, text in not_that:
            server, client = self.forgetful(1, (status, {}, text))
            self.assertEqual(raised(self, lambda: client.call_tool("echo", {})),
                             ("CONNECTION_ERROR", "HTTP %d: %s" % (status, text)))
            self.assertEqual(server.methods(), ["tools/call"])

    def test_S6_without_a_session_a_404_is_just_an_error(self):
        server, client = self.forgetful(1, session=None)
        self.assertEqual(raised(self, lambda: client.call_tool("missing", {})),
                         ("CONNECTION_ERROR", "HTTP 404: Not Found"))
        self.assertEqual(server.methods(), ["tools/call"])
        server, client = self.forgetful(1, (400, {}, "No valid session ID provided"), session=None)
        self.assertEqual(raised(self, client.list_tools)[0], "CONNECTION_ERROR")
        self.assertEqual(server.methods(), ["tools/list"])

    def test_S7_an_error_that_only_talks_about_sessions_is_not_a_reason_to_repeat(self):
        server, client = self.forgetful(1, None)
        server.script = lambda seen: (as_json(seen, error={"code": -32001,
                                                            "message": "No valid session ID provided"})
                                      if seen.method == "tools/call" else None)
        self.assertEqual(raised(self, lambda: client.call_tool("echo", {})),
                         ("MCP_ERROR", "No valid session ID provided"))
        self.assertEqual(server.methods(), ["tools/call"])

    def test_S8_a_session_header_from_the_entry_is_not_sent_and_is_no_session(self):
        for spelling in ("Mcp-Session-Id", "mcp-session-id", "MCP-SESSION-ID"):
            server, client = self.ready(lambda seen: self.GONE if seen.method == "tools/call" else None,
                                        headers={spelling: "pinned", "X-Kept": "yes"})
            self.assertEqual(raised(self, lambda: client.call_tool("echo", {})),
                             ("CONNECTION_ERROR", "HTTP 404: Not Found"))
            self.assertEqual([(seen.method, seen.session) for seen in server.seen],
                             [("tools/call", None)])
            self.assertEqual(server.seen[0].headers.get("X-Kept"), "yes")
        server, client = self.ready(session="handed-out", headers={"mcp-session-id": "pinned"})
        client.call_tool("echo", {})
        self.assertEqual(server.seen[-1].headers.get_all("Mcp-Session-Id"), ["handed-out"])

    def test_S8_an_empty_session_header_from_the_entry_is_no_session(self):
        with mock.patch.dict(os.environ):
            os.environ.pop("S8_NOT_SET", None)
            for value in ("", "$S8_NOT_SET"):
                server, client = self.ready(
                    lambda seen: self.GONE if seen.method == "tools/call" else None,
                    headers={"Mcp-Session-Id": value})
                self.assertEqual(raised(self, lambda: client.call_tool("echo", {})),
                                 ("CONNECTION_ERROR", "HTTP 404: Not Found"))
                self.assertEqual(server.methods(), ["tools/call"])

    def test_RF2_second_refusal_is_reported_not_looped(self):
        for action, method in ((lambda c: c.call_tool("echo", {}), "tools/call"),
                               (lambda c: c.list_tools(), "tools/list")):
            server, client = self.forgetful(1000)
            self.assertEqual(raised(self, lambda: action(client)),
                             ("SESSION_REJECTED", "HTTP 404: Not Found"))
            self.assertEqual(server.methods(), [method, "initialize",
                                                "notifications/initialized", method])
            del server.seen[:]
            self.assertEqual(raised(self, lambda: action(client))[0], "SESSION_REJECTED")
            self.assertEqual(server.methods(), [method, "initialize",
                                                "notifications/initialized", method])

    def test_RF2_other_failure_of_the_repeat_is_reported_as_itself(self):
        turn = [0]

        def script(seen):
            if seen.method == "tools/call":
                turn[0] += 1
                return self.GONE if turn[0] == 1 else (500, {}, "still unwell")

        server, client = self.ready(script, session="first")
        self.assertEqual(raised(self, lambda: client.call_tool("echo", {})),
                         ("CONNECTION_ERROR", "HTTP 500: still unwell"))
        self.assertEqual(server.count("tools/call"), 2)
        self.assertEqual(server.count("initialize"), 1)

    def test_RF2_failed_new_handshake_ends_the_call(self):
        def script(seen):
            if seen.method == "tools/call":
                return self.GONE
            if seen.method == "initialize":
                return 503, {}, "closed for the day"

        server, client = self.ready(script, session="first")
        self.assertEqual(raised(self, lambda: client.call_tool("echo", {})),
                         ("CONNECTION_ERROR", "HTTP 503: closed for the day"))
        self.assertEqual(server.methods(), ["tools/call", "initialize"])
        server.script = None
        client.call_tool("echo", {})
        self.assertEqual(server.methods()[2:], ["initialize", "notifications/initialized",
                                                "tools/call"])

    def test_RF2_session_dropped_in_mid_call_is_healed_once(self):
        server, client = self.forgetful(1)
        self.assertEqual(client.call_tool("echo", {"keep": "me"}),
                         {"sent": {"name": "echo", "arguments": {"keep": "me"}}})
        self.assertEqual(server.count("initialize"), 1)
        self.assertEqual(server.count("tools/call"), 2)


# --------------------------------------------------------------------------
# A: stored OAuth tokens
# --------------------------------------------------------------------------

class HttpTokenTests(HttpCase):
    NOW = 1_800_000_000

    def setUp(self):
        super().setUp()
        holder = tempfile.TemporaryDirectory()
        self.addCleanup(holder.cleanup)
        self.folder = Path(holder.name) / "tokens"
        swap = mock.patch.object(http, "OAUTH_DIR", str(self.folder))
        swap.start()
        self.addCleanup(swap.stop)
        self.grants = []

    def store(self, name="remote", **fields):
        self.folder.mkdir(parents=True, exist_ok=True)
        (self.folder / (name + ".json")).write_text(json.dumps(fields), encoding="utf-8")

    def stored(self, name="remote"):
        return json.loads((self.folder / (name + ".json")).read_text(encoding="utf-8"))

    def bearers(self, server):
        return [seen.headers.get("Authorization") for seen in server.seen
                if seen.path == "/mcp"]

    def issuer(self, grant=None, mcp=None):
        """A stub that is both the MCP server and the token endpoint."""
        def script(seen):
            if seen.path == "/token":
                self.grants.append(seen)
                if grant is None:
                    return as_grant(access_token="fresh", expires_in=3600)
                return grant(seen) if callable(grant) else grant
            return mcp(seen) if mcp else None
        server = self.stub(script)
        self.endpoint = "http://127.0.0.1:%d/token" % server.port
        return server

    def test_A1_only_an_object_under_oauth_turns_tokens_on(self):
        for value in ("yes", True, 1, ["static"], None):
            server = self.stub()
            self.client(server, oauth=value, headers={"Authorization": "Basic abc"}).ping()
            self.assertEqual(self.bearers(server), ["Basic abc", "Basic abc"])
        for value in ({}, {"mode": "static", "clientId": "c"}):
            server = self.stub()
            code, _ = raised(self, self.client(server, oauth=value).ping)
            self.assertEqual(code, "AUTH_REQUIRED")
            self.assertEqual(server.seen, [])

    def test_A2_stored_token_is_sent_on_every_request(self):
        self.store(access_token="tok-a")
        server = self.stub()
        client = self.client(server, oauth={}, headers={"Authorization": "Basic from-entry",
                                                        "X-Other": "kept"})
        client.call_tool("echo", {})
        self.assertEqual(self.bearers(server), ["Bearer tok-a"] * 3)
        self.assertEqual([seen.headers.get_all("Authorization") for seen in server.seen],
                         [["Bearer tok-a"]] * 3)
        self.assertEqual(server.seen[0].headers.get("X-Other"), "kept")

    def test_A3_token_file_is_read_again_for_each_request(self):
        self.store(access_token="tok-a")
        server = self.stub()
        client = self.client(server, oauth={})
        client.ping()
        self.store(access_token="tok-b")
        client.list_tools()
        (self.folder / "remote.json").unlink()
        self.assertEqual(raised(self, client.list_tools)[0], "AUTH_REQUIRED")
        self.assertEqual(self.bearers(server), ["Bearer tok-a", "Bearer tok-a", "Bearer tok-b"])

    def test_A4_no_usable_token_means_sign_in_first(self):
        server = self.stub()
        expected = ("AUTH_REQUIRED", NO_TOKEN.format(name="remote", link="remote"))
        client = self.client(server, oauth={})
        self.assertEqual(raised(self, client.ping), expected)
        self.folder.mkdir(parents=True)
        for content in ("", "{ not json", "{}", '{"access_token": ""}', '{"access_token": null}',
                        '{"refresh_token": "r"}'):
            (self.folder / "remote.json").write_text(content, encoding="utf-8")
            for action in (client.ping, client.list_tools, lambda: client.call_tool("t", {})):
                self.assertEqual(raised(self, action), expected, content)
        self.assertEqual(server.seen, [])

    def test_A5_file_and_link_are_named_after_the_server(self):
        server = self.stub()
        name = "My Server+1"
        self.store(name=name, access_token="tok-named")
        self.client(server, name=name, oauth={}).ping()
        self.assertEqual(self.bearers(server)[0], "Bearer tok-named")
        for name, link in (("plain-name_1.0~x", "plain-name_1.0~x"),
                           ("My Server+1 (EU)", "My%20Server%2B1%20%28EU%29"),
                           ("a/b?c#d&e", "a%2Fb%3Fc%23d%26e"),
                           ("café", "caf%C3%A9")):
            self.assertEqual(raised(self, self.client(server, name=name, oauth={}).list_tools),
                             ("AUTH_REQUIRED", NO_TOKEN.format(name=name, link=link)))

    def test_A5_a_name_that_would_leave_the_token_folder_is_refused(self):
        server = self.stub()
        outside = self.folder.parent / "outside.json"
        outside.write_text(json.dumps({"access_token": "tok-outside"}), encoding="utf-8")
        for name in ("../outside", "../../x", "/abs/path", "a/../../outside"):
            code, message = raised(self, self.client(server, name=name, oauth={}).ping)
            self.assertEqual(code, "AUTH_REQUIRED", name)
            self.assertIn("cannot be used to name its token file", message)
        self.assertEqual(server.seen, [])

    def test_A8_the_side_file_is_private_from_the_start_and_never_followed(self):
        server = self.issuer()
        self.store(access_token="old", refresh_token="r", token_endpoint=self.endpoint,
                   client_id="c", expires_at=5)
        bait = self.folder.parent / "bait.txt"
        bait.write_text("untouched")
        os.symlink(bait, self.folder / "remote.json.new")
        modes = []
        real_replace = os.replace

        def watching(source, target):
            modes.append(stat.S_IMODE(os.lstat(source).st_mode))
            return real_replace(source, target)

        with mock.patch.object(http.os, "replace", watching):
            self.client(server, oauth={}).ping()
        self.assertEqual(modes, [0o600])
        self.assertEqual(bait.read_text(), "untouched")
        self.assertEqual(self.stored()["access_token"], "fresh")
        self.assertEqual(sorted(os.listdir(self.folder)), ["remote.json"])

    def test_A8_no_mode_change_follows_a_link_put_in_after_the_swap(self):
        server = self.issuer()
        self.store(access_token="old", refresh_token="r", token_endpoint=self.endpoint,
                   client_id="c", expires_at=5)
        bait = self.folder.parent / "bait.txt"
        bait.write_text("someone else's")
        os.chmod(bait, 0o644)
        real_replace = os.replace

        def then_a_link(source, target):
            real_replace(source, target)
            os.unlink(target)
            os.symlink(bait, target)  # another guest process, at the worst moment

        with mock.patch.object(http.os, "replace", then_a_link):
            self.client(server, oauth={}).ping()
        self.assertEqual(stat.S_IMODE(bait.stat().st_mode), 0o644)

    def test_A6_token_is_renewed_one_minute_before_it_runs_out(self):
        server = self.issuer()
        with mock.patch("time.time", return_value=float(self.NOW)):
            for expires_at, renewed in ((self.NOW + 3600, False), (self.NOW + 61, False),
                                        (self.NOW + 60, False), (self.NOW + 59, True),
                                        (self.NOW + 59.5, True), (self.NOW - 5, True),
                                        (1, True), (0, False), (-10, False),
                                        (None, False), ("soon", False), (str(self.NOW - 5), False)):
                del self.grants[:], server.seen[:]
                self.store(access_token="old", refresh_token="r", token_endpoint=self.endpoint,
                           client_id="c", expires_at=expires_at)
                self.client(server, oauth={}).ping()
                self.assertEqual(len(self.grants), 1 if renewed else 0, expires_at)
                self.assertEqual(self.bearers(server)[0],
                                 "Bearer fresh" if renewed else "Bearer old", expires_at)
        self.store(access_token="old", refresh_token="r", token_endpoint=self.endpoint,
                   client_id="c")
        self.client(server, oauth={}).ping()
        self.assertEqual(self.bearers(server)[-1], "Bearer old")

    def test_A7_renewal_request(self):
        server = self.issuer()
        self.store(access_token="old", refresh_token="r-1", token_endpoint=self.endpoint,
                   client_id="client-9", expires_at=5)
        self.client(server, oauth={"clientId": "not-this-one"}).ping()
        grant = self.grants[0]
        self.assertEqual(grant.form, {"grant_type": "refresh_token", "refresh_token": "r-1",
                                      "client_id": "client-9"})
        self.assertEqual(grant.headers.get_content_type(), "application/x-www-form-urlencoded")
        self.assertIsNone(grant.headers.get("Authorization"))
        self.assertEqual(server.seen[0], grant)
        self.store(access_token="old", refresh_token="r-1", token_endpoint=self.endpoint,
                   client_id="client-9", expires_at=5, client_secret="shh",
                   resource="https://mcp.example.test/")
        self.client(server, oauth={}).ping()
        self.assertEqual(self.grants[-1].form, {
            "grant_type": "refresh_token", "refresh_token": "r-1", "client_id": "client-9",
            "client_secret": "shh", "resource": "https://mcp.example.test/"})
        self.store(access_token="old", refresh_token="r-1", token_endpoint=self.endpoint,
                   client_id="client-9", expires_at=5, client_secret="", resource=None)
        self.client(server, oauth={}).ping()
        self.assertEqual(sorted(self.grants[-1].form), ["client_id", "grant_type", "refresh_token"])

    def test_A8_renewed_token_is_used_and_written_back(self):
        grants = [as_grant(access_token="new-1", refresh_token="r-2", expires_in=900,
                           token_type="Bearer", scope="a b")]
        server = self.issuer(lambda seen: grants[0])
        before = dict(access_token="old", refresh_token="r-1", token_endpoint="set below",
                      client_id="c", client_secret="s", expires_at=5, resource="res",
                      extra={"left": "alone"})
        before["token_endpoint"] = self.endpoint
        with mock.patch("time.time", return_value=self.NOW + 0.75):
            self.store(**before)
            self.client(server, oauth={}).ping()
            self.assertEqual(self.bearers(server), ["Bearer new-1", "Bearer new-1"])
            self.assertEqual(len(self.grants), 1)
            self.assertEqual(self.stored(), dict(before, access_token="new-1", refresh_token="r-2",
                                                 expires_at=self.NOW + 900))
            path = self.folder / "remote.json"
            self.assertEqual(stat.S_IMODE(path.stat().st_mode), 0o600)
            self.assertEqual(sorted(os.listdir(self.folder)), ["remote.json"])

            # An answer without a usable expires_in leaves no expiry behind,
            # so the next request does not renew again (A6: 0 means unknown).
            for given, kept_at in (("120", self.NOW + 120), (None, 0), ("later", 0), (0, 0),
                                   (float("inf"), 0), (-30, 0)):
                grants[0] = as_grant(access_token="new-2", expires_in=given)
                self.store(**before)
                self.client(server, oauth={}).ping()
                self.assertEqual(self.stored(), dict(before, access_token="new-2",
                                                     expires_at=kept_at), given)
            grants[0] = as_grant(access_token="new-3", refresh_token="")
            self.store(**before)
            self.client(server, oauth={}).ping()
            self.assertEqual(self.stored()["refresh_token"], "r-1")

    def test_A9_renewal_that_cannot_work_means_authorise_again(self):
        expected = ("AUTH_REQUIRED", NO_REFRESH.format(name="remote", link="remote"))
        server = self.issuer((400, {"Content-Type": "application/json"},
                              '{"error": "invalid_grant"}'))
        whole = dict(access_token="old", refresh_token="r", token_endpoint=self.endpoint,
                     client_id="c", expires_at=5)
        for missing in ("refresh_token", "token_endpoint", "client_id"):
            fields = dict(whole)
            del fields[missing]
            self.store(**fields)
            self.assertEqual(raised(self, self.client(server, oauth={}).ping), expected)
            self.assertEqual(self.stored(), fields)
        self.assertEqual(server.seen, [])
        replies = [(400, {}, '{"error": "invalid_grant"}'), (500, {}, ""),
                   (200, {}, "<html>"), as_grant(token_type="Bearer"), as_grant(access_token="")]
        for reply in replies:
            del self.grants[:]
            server.script = lambda seen, reply=reply: (self.grants.append(seen), reply)[1]
            self.store(**whole)
            self.assertEqual(raised(self, self.client(server, oauth={}).ping), expected)
            self.assertEqual(len(self.grants), 1)
            self.assertEqual(self.stored(), whole)
        self.assertEqual({seen.path for seen in server.seen}, {"/token"})
        server.close()
        self.assertEqual(raised(self, self.client(server, oauth={}).ping), expected)

    def test_A10_a_401_renews_the_token_and_repeats_the_request_once(self):
        def mcp(seen):
            if seen.headers.get("Authorization") != "Bearer fresh":
                return 401, {}, "token no longer valid"

        server = self.issuer(mcp=mcp)
        self.store(access_token="stale", refresh_token="r", token_endpoint=self.endpoint,
                   client_id="c")
        client = self.client(server, oauth={})
        self.assertEqual(client.call_tool("echo", {"n": 1}),
                         {"sent": {"name": "echo", "arguments": {"n": 1}}})
        self.assertEqual([(seen.path, seen.method, seen.headers.get("Authorization"))
                          for seen in server.seen], [
            ("/mcp", "initialize", "Bearer stale"), ("/token", None, None),
            ("/mcp", "initialize", "Bearer fresh"),
            ("/mcp", "notifications/initialized", "Bearer fresh"),
            ("/mcp", "tools/call", "Bearer fresh")])
        self.assertEqual([seen.rpc_id for seen in server.of("initialize")], [1, 2])
        self.assertEqual(self.stored()["access_token"], "fresh")

    def test_A11_a_second_401_is_reported(self):
        server = self.issuer(mcp=lambda seen: (401, {}, "never good enough")
                             if seen.method == "tools/call" else None)
        self.store(access_token="stale", refresh_token="r", token_endpoint=self.endpoint,
                   client_id="c")
        client = self.client(server, oauth={})
        client.ping()
        del server.seen[:]
        self.assertEqual(raised(self, lambda: client.call_tool("echo", {})),
                         ("CONNECTION_ERROR", "HTTP 401: never good enough"))
        self.assertEqual([seen.path for seen in server.seen], ["/mcp", "/token", "/mcp"])

    def test_A12_a_401_that_cannot_be_renewed_means_authorise_again(self):
        server = self.issuer(grant=(400, {}, "{}"), mcp=lambda seen: (401, {}, "no"))
        self.store(access_token="stale", refresh_token="r", token_endpoint=self.endpoint,
                   client_id="c")
        client = self.client(server, oauth={})
        self.assertEqual(raised(self, client.list_tools),
                         ("AUTH_REQUIRED", NO_REFRESH.format(name="remote", link="remote")))
        self.assertEqual([seen.path for seen in server.seen], ["/mcp", "/token"])
        self.store(access_token="stale")
        del server.seen[:]
        self.assertEqual(raised(self, client.list_tools)[0], "AUTH_REQUIRED")
        self.assertEqual([seen.path for seen in server.seen], ["/mcp"])

    def test_A13_only_401_on_a_token_server_triggers_renewal(self):
        server = self.issuer(mcp=lambda seen: (403, {}, "forbidden"))
        self.store(access_token="tok", refresh_token="r", token_endpoint=self.endpoint,
                   client_id="c")
        self.assertEqual(raised(self, self.client(server, oauth={}).ping),
                         ("CONNECTION_ERROR", "HTTP 403: forbidden"))
        self.assertEqual(self.grants, [])
        plain = self.stub(lambda seen: (401, {}, "who are you"))
        self.assertEqual(raised(self, self.client(plain, headers={"Authorization": "Bearer x"}).ping),
                         ("CONNECTION_ERROR", "HTTP 401: who are you"))
        self.assertEqual(len(plain.seen), 1)

    @unittest.skipIf(hasattr(os, "geteuid") and os.geteuid() == 0, "root can write anywhere")
    def test_A14_a_token_that_cannot_be_written_back_is_still_used(self):
        server = self.issuer()
        self.store(access_token="old", refresh_token="r", token_endpoint=self.endpoint,
                   client_id="c", expires_at=5)
        os.chmod(self.folder, 0o500)
        self.addCleanup(os.chmod, self.folder, 0o700)
        self.client(server, oauth={}).ping()
        self.assertEqual(self.bearers(server), ["Bearer fresh", "Bearer fresh"])
        self.assertEqual(self.stored()["access_token"], "old")

    def test_A15_the_token_replaces_an_authorization_header_in_any_letter_case(self):
        for spelling in ("authorization", "AUTHORIZATION", "Authorization"):
            self.store(access_token="tok-a")
            server = self.stub()
            self.client(server, oauth={}, headers={spelling: "Basic from-entry"}).ping()
            self.assertEqual(server.seen[0].headers.get_all("Authorization"), ["Bearer tok-a"])
        plain = self.stub()
        self.client(plain, headers={"authorization": "Basic from-entry"}).ping()
        self.assertEqual(plain.seen[0].headers.get_all("Authorization"), ["Basic from-entry"])


def as_grant(**fields):
    return 200, {"Content-Type": "application/json"}, json.dumps(fields)


# --------------------------------------------------------------------------
# E: answers of the wrong shape
# --------------------------------------------------------------------------

class WrongShapeTests(HttpCase):
    def assert_other_error(self, action):
        try:
            action()
        except MCPError as error:
            self.fail("expected an error that is not MCPError, got %s" % error.code)
        except Exception:
            return
        self.fail("expected an error")

    def test_E1_http_answers_of_the_wrong_shape_are_parse_errors(self):
        for members in ({"error": "just words"}, {"error": ["a", "list"]}, {"error": 5}):
            server, client = self.ready(lambda seen, members=members: as_json(seen, **members))
            self.assertEqual(raised(self, lambda: client.call_tool("echo", {})),
                             ("PARSE_ERROR", "the server's answer has an error member that is not an object"))
            self.assertEqual(server.methods(), ["tools/call"])
        for result in (["a", "list"], "words", 5, {"tools": "words"}, {"tools": {"a": 1}}):
            server, client = self.ready(lambda seen, result=result: as_json(seen, result=result))
            self.assertEqual(raised(self, client.list_tools),
                             ("PARSE_ERROR", "the server's tool list is not a list"))
            self.assertEqual(server.methods(), ["tools/list"])
        server, client = self.ready(lambda seen: as_json(seen, result={"tools": None}))
        self.assertEqual(client.list_tools(), [])

    def test_E2_values_that_cannot_be_sent_or_stored_end_cleanly(self):
        bad = HTTPTransport({"url": "http://[::1"}, "remote")
        self.assertEqual(raised(self, bad.ping),
                         ("CONNECTION_ERROR", "the server URL cannot be used"))
        server = self.stub()
        client = self.client(server, headers={"X-Api-Key": "caf\u00e9-" + SECRET})
        code, message = raised(self, client.ping)
        self.assertEqual((code, message), ("CONNECTION_ERROR", "request could not be sent: "
                                           "a header name or value is not valid HTTP"))
        self.assertEqual(server.seen, [])


# --------------------------------------------------------------------------
# RF5 and L: secrets and logging
# --------------------------------------------------------------------------

class Listening(logging.Handler):
    def __init__(self):
        super().__init__(logging.DEBUG)
        self.lines = []

    def emit(self, record):
        self.lines.append("%s %s" % (record.name, record.getMessage()))


class SecretTests(HttpCase):
    def setUp(self):
        super().setUp()
        swap = mock.patch.dict(os.environ, {"RF5_TOKEN": SECRET})
        swap.start()
        self.addCleanup(swap.stop)
        self.ear = Listening()
        root = logging.getLogger()
        before = root.level
        root.addHandler(self.ear)
        root.setLevel(logging.INFO)
        self.addCleanup(root.setLevel, before)
        self.addCleanup(root.removeHandler, self.ear)
        self.out, self.err = io.StringIO(), io.StringIO()

    def quietly(self, action):
        """Run action with stdout and stderr captured; give back its error text."""
        with contextlib.redirect_stdout(self.out), contextlib.redirect_stderr(self.err):
            try:
                action()
            except MCPError as error:
                return "%s %s %s %r" % (error.code, error.message, error, error.args)
        return ""

    def assert_clean(self, texts):
        self.assertEqual((self.out.getvalue(), self.err.getvalue()), ("", ""))
        for text in texts:
            self.assertNotIn(SECRET, text)

    def test_RF5_http_errors_carry_no_header_or_argument_values(self):
        entry = {"headers": {"Authorization": "Bearer $RF5_TOKEN", "X-Api-Key": "${RF5_TOKEN}"}}
        args = {"password": SECRET}
        replies = [(500, {}, "boom"), (401, {}, "denied"), (404, {}, "Not Found"),
                   (200, {}, "not json"), as_stream("data: nope\n\n"),
                   lambda seen: as_json(seen, error={"code": 1, "message": "tool failed"}),
                   (302, {"Location": "/x"}, "")]
        said = []
        for reply in replies:
            def script(seen, reply=reply):
                if seen.method == "tools/call":
                    return reply(seen) if callable(reply) else reply
            server, client = self.ready(script, session="held", **entry)
            said.append(self.quietly(lambda: client.call_tool("login", args)))
            self.assertEqual(server.seen[0].headers.get("X-Api-Key"), SECRET)
        self.assertTrue(all(said))
        server, client = self.ready(**entry)
        server.close()
        said.append(self.quietly(lambda: client.call_tool("login", args)))
        self.limit(1)
        server, client = self.ready(lambda seen: (server.gate.wait(20), None)[1], **entry)
        said.append(self.quietly(lambda: client.call_tool("login", args)))
        self.assertIn("TIMEOUT", said[-1])
        self.assert_clean(said)
        self.assert_clean(line for line in self.ear.lines if not line.startswith("httpx "))

    def test_RF5_token_errors_carry_no_token(self):
        holder = tempfile.TemporaryDirectory()
        self.addCleanup(holder.cleanup)
        swap = mock.patch.object(http, "OAUTH_DIR", holder.name)
        swap.start()
        self.addCleanup(swap.stop)
        server = self.stub(lambda seen: (401, {}, "expired") if seen.path == "/mcp"
                           else (400, {}, '{"error": "invalid_grant"}'))
        Path(holder.name, "remote.json").write_text(json.dumps({
            "access_token": SECRET + "-a", "refresh_token": SECRET + "-r",
            "client_secret": SECRET + "-s", "client_id": "c",
            "token_endpoint": "http://127.0.0.1:%d/token" % server.port}))
        said = [self.quietly(self.client(server, oauth={}).ping)]
        self.assertIn("AUTH_REQUIRED", said[0])
        self.assertEqual(server.seen[0].headers.get("Authorization"), "Bearer %s-a" % SECRET)
        self.assert_clean(said)

    def test_R22_a_request_that_cannot_be_put_on_the_wire_is_not_quoted(self):
        fixed = ("CONNECTION_ERROR",
                 "request could not be sent: a header name or value is not valid HTTP")
        server = self.stub()
        client = self.client(server, headers={"X-Api-Key": SECRET + "\nX-Extra: y"})
        for action in (client.ping, client.list_tools, lambda: client.call_tool("t", {"p": SECRET})):
            self.assertEqual(raised(self, action), fixed)
        holder = tempfile.TemporaryDirectory()
        self.addCleanup(holder.cleanup)
        swap = mock.patch.object(http, "OAUTH_DIR", holder.name)
        swap.start()
        self.addCleanup(swap.stop)
        Path(holder.name, "remote.json").write_text(json.dumps({"access_token": SECRET + "\r\nX: y"}))
        self.assertEqual(raised(self, self.client(server, oauth={}).ping), fixed)
        self.assertEqual(server.seen, [])

    def test_L1_the_transport_logs_and_prints_nothing_of_its_own(self):
        server = self.stub(session="held")
        client = self.client(server)
        self.assertEqual(self.quietly(lambda: client.call_tool("echo", {"q": 1})), "")
        self.assertEqual(self.quietly(client.list_tools), "")
        self.assertEqual(self.quietly(client.ping), "")
        self.assertEqual((self.out.getvalue(), self.err.getvalue()), ("", ""))
        self.assertEqual([line for line in self.ear.lines if not line.startswith("httpx ")], [])

    def test_L2_the_request_address_stays_out_of_the_log(self):
        server = self.stub()
        client = HTTPTransport({"url": server.url + "?api_key=$RF5_TOKEN"}, "l2")
        client.call_tool("echo", {})
        self.assertEqual(server.seen[0].path, "/mcp?api_key=" + SECRET)
        self.assert_clean(self.ear.lines)


if __name__ == "__main__":
    unittest.main()
