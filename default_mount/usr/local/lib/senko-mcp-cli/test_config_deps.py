"""Contract tests for utils.config and utils.deps.

The rules are in docs/cleanroom/shared/mcp-cli-config-deps.md; every test name
starts with the id of the rule it pins. Run from any directory:

    python3 test_config_deps.py

Everything happens under a temporary directory: the data file and the log are
redirected there by replacing the modules' path constants, and "installers" are
small stand-in programs on a private PATH. Nothing is installed, nothing touches
the network, and the real data file is never opened.
"""
import contextlib
import io
import json
import os
import re
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path
from unittest import mock

PACKAGE = Path(__file__).resolve().parent
sys.path.insert(0, str(PACKAGE))

from utils import config  # noqa: E402
from utils import deps  # noqa: E402

SECRET = "tok-9f31c7-do-not-leak"
DEFAULT_PAIR = (60, None)
WARNING = ("ignoring {field}={shown}: startup timeout must be an integer number of "
           "seconds in [1, 900]; using default 60s instead")
STAMPED = re.compile(r"^\[\d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2}\] \[deps\] (.*)$", re.S)

APK_NODE = ["apk", "add", "--quiet", "nodejs", "npm"]
APK_PYTHON = ["apk", "add", "--quiet", "python3", "py3-pip"]
PIP_UV = ["pip", "install", "--quiet", "uv"]
PIP_UV_FORCED = ["pip", "install", "--quiet", "--break-system-packages", "uv"]

# The stand-in installer: notes how it was called, then does what the plan says.
STAND_IN = r'''
import json, os, sys
state, bindir, name = sys.argv[1], sys.argv[2], sys.argv[3]
words = sys.argv[4:]
with open(os.path.join(state, "calls.jsonl"), "a") as out:
    out.write(json.dumps([name] + words) + "\n")
with open(os.path.join(state, "plan.json")) as source:
    steps = json.load(source).get(name, [])
line = " ".join(words)
step = next((s for s in steps if s.get("when", "") in line), {})
for made in step.get("provides", []):
    target = os.path.join(bindir, made)
    with open(target, "w") as out:
        out.write("#!/bin/sh\nexit 0\n")
    os.chmod(target, 0o755)
sys.stdout.write(step.get("stdout", ""))
sys.stdout.flush()
sys.stderr.write(step.get("stderr", ""))
sys.stderr.flush()
sys.exit(step.get("exit", 0))
'''


class TempStore(unittest.TestCase):
    """A private data directory and log file for one test."""

    def setUp(self):
        holder = tempfile.TemporaryDirectory()
        self.addCleanup(holder.cleanup)
        self.top = Path(holder.name).resolve()
        self.store = self.top / "store"
        self.data = self.store / "servers.json"
        self.log = self.top / "logs" / "cli.log"
        self.point_at(self.store)
        swap = mock.patch.object(deps, "LOG_PATH", str(self.log))
        swap.start()
        self.addCleanup(swap.stop)

    def point_at(self, directory):
        for name, value in (("CONFIG_DIR", str(directory)),
                            ("CONFIG_PATH", str(Path(directory) / "servers.json"))):
            swap = mock.patch.object(config, name, value)
            swap.start()
            self.addCleanup(swap.stop)

    def put(self, content):
        self.store.mkdir(parents=True, exist_ok=True)
        if isinstance(content, (dict, list)):
            content = json.dumps(content)
        if isinstance(content, str):
            content = content.encode("utf-8")
        self.data.write_bytes(content)
        return content

    def stored(self):
        return json.loads(self.data.read_text(encoding="utf-8"))

    def names(self):
        return list(self.stored()["mcpServers"])


UNREADABLE = {
    "zero bytes": b"",
    "blank": b"  \n\t",
    "not json": b"{mcpServers: nope",
    "cut short": b'{"mcpServers": {"a": {"url": "https://example.test"}',
    "byte order mark": b'\xef\xbb\xbf{"mcpServers": {"a": {}}}',
    "bad utf-8": b'{"mcpServers": {"\xff\xfe": {}}}',
}
MISSHAPEN = {
    "array": [1, 2],
    "string": "mcpServers",
    "number": 4,
    "null": None,
    "no servers key": {"servers": {"a": {}}},
    "servers as list": {"mcpServers": [{"name": "a"}], "keep": 1},
    "servers as string": {"mcpServers": "a"},
    "servers as null": {"mcpServers": None},
    "servers as number": {"mcpServers": 0},
}
MISSHAPEN = {label: json.dumps(value).encode("utf-8") for label, value in MISSHAPEN.items()}


class ConstantsAndPaths(TempStore):
    def test_C1_fixed_values(self):
        # This process has the constants replaced, so a fresh interpreter reads them.
        probe = ("import sys; sys.path.insert(0, sys.argv[1]);"
                 "from utils import config, deps; import json;"
                 "print(json.dumps([config.CONFIG_DIR, config.CONFIG_PATH,"
                 "config.DEFAULT_STARTUP_TIMEOUT, config.MAX_STARTUP_TIMEOUT,"
                 "list(config.STARTUP_TIMEOUT_KEYS),"
                 "type(config.STARTUP_TIMEOUT_KEYS).__name__, deps.LOG_PATH]))")
        done = subprocess.run([sys.executable, "-c", probe, str(PACKAGE)],
                              capture_output=True, text=True, cwd=str(self.top))
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertEqual(json.loads(done.stdout), [
            "/var/senko/mcp-servers",
            "/var/senko/mcp-servers/servers.json",
            60, 900,
            ["startupTimeoutSeconds", "startup_timeout_sec", "startupTimeout",
             "handshakeTimeout", "initializeTimeout"],
            "tuple",
            "/var/senko/mcp-servers/mcp-cli.log",
        ])

    def test_C2_paths_are_read_at_each_call(self):
        config.upsert_server("first", {"url": "https://one.example.test"})
        elsewhere = self.top / "second-store"
        self.point_at(elsewhere)
        self.assertEqual(config.get_servers(), {})
        config.upsert_server("second", {"command": "tool"})
        self.assertEqual(json.loads((elsewhere / "servers.json").read_text())["mcpServers"],
                         {"second": {"command": "tool"}})
        self.assertEqual(self.names(), ["first"])

    def test_C3_reading_makes_the_directory_and_shrugs_when_it_cannot(self):
        deep = self.top / "a" / "b" / "c"
        self.point_at(deep)
        self.assertEqual(config.load_config(), {"mcpServers": {}})
        self.assertTrue(deep.is_dir())
        blocker = self.top / "plain-file"
        blocker.write_text("x")
        self.point_at(blocker / "below")
        self.assertEqual(config.load_config(), {"mcpServers": {}})
        self.assertEqual(config.get_servers(), {})
        self.assertIsNone(config.get_server("any"))
        self.assertEqual(blocker.read_text(), "x")


class Reading(TempStore):
    def test_C4_missing_file_reads_as_no_servers(self):
        first = config.load_config()
        self.assertEqual(first, {"mcpServers": {}})
        first["mcpServers"]["ghost"] = {}
        self.assertEqual(config.load_config(), {"mcpServers": {}})
        self.assertEqual(config.get_servers(), {})
        self.assertFalse(self.data.exists())
        self.assertEqual(os.listdir(self.store), [])

    def test_C5_unreadable_content_reads_as_no_servers(self):
        for label, content in UNREADABLE.items():
            with self.subTest(label):
                written = self.put(content)
                self.assertEqual(config.load_config(), {"mcpServers": {}})
                self.assertEqual(config.get_servers(), {})
                self.assertEqual(self.data.read_bytes(), written)
        self.data.unlink()
        self.data.mkdir()
        self.assertEqual(config.load_config(), {"mcpServers": {}})
        self.assertTrue(self.data.is_dir())

    def test_C5_json_too_deep_to_parse_reads_as_no_servers(self):
        raw = self.put("[" * 200000 + "]" * 200000)
        self.assertEqual(config.load_config(), {"mcpServers": {}})
        self.assertEqual(config.get_servers(), {})
        self.assertIs(config.remove_server("a"), False)
        self.assertIs(config.set_enabled("a", True), False)
        self.assertEqual(self.data.read_bytes(), raw)

    def test_C6_wrong_shape_reads_as_no_servers(self):
        for label, content in MISSHAPEN.items():
            with self.subTest(label):
                written = self.put(content)
                self.assertEqual(config.load_config(), {"mcpServers": {}})
                self.assertEqual(config.get_servers(), {})
                self.assertEqual(self.data.read_bytes(), written)

    def test_C7_a_good_file_comes_back_whole_and_unjudged(self):
        self.put('{"schema": 3, "mcpServers": {'
                 '"web": {"url": "https://example.test", "colour": "teal", "disabled": true},'
                 '"odd": 12, "none": null, "twice": {"note": "old"}, "twice": {"note": "new"}},'
                 '"trailer": {"k": [1]}}')
        whole = config.load_config()
        self.assertEqual(list(whole), ["schema", "mcpServers", "trailer"])
        self.assertEqual(whole["schema"], 3)
        self.assertEqual(whole["trailer"], {"k": [1]})
        servers = config.get_servers()
        self.assertEqual(list(servers), ["web", "odd", "none", "twice"])
        self.assertEqual(servers["web"],
                         {"url": "https://example.test", "colour": "teal", "disabled": True})
        self.assertNotIn("enabled", servers["web"])
        self.assertEqual(servers["odd"], 12)
        self.assertIsNone(servers["none"])
        self.assertEqual(servers["twice"], {"note": "new"})
        self.assertEqual(config.get_server("odd"), 12)

    def test_C8_every_call_reads_the_file_again(self):
        self.put({"mcpServers": {"a": {"url": "https://a.example.test"}}})
        held = config.get_servers()
        held["a"]["url"] = "changed in memory"
        held["b"] = {}
        self.assertEqual(config.get_servers(), {"a": {"url": "https://a.example.test"}})
        self.put({"mcpServers": {"c": {"command": "tool"}}})
        self.assertEqual(config.get_servers(), {"c": {"command": "tool"}})
        self.assertIsNone(config.get_server("a"))
        self.data.unlink()
        self.assertEqual(config.get_servers(), {})

    def test_C9_lookup_is_exact(self):
        self.put({"mcpServers": {"Mail": {"note": "upper"}, "mail": {"note": "lower"},
                                 " pad ": {"note": "spaces"}, "": {"note": "nameless"}}})
        self.assertEqual(config.get_server("Mail"), {"note": "upper"})
        self.assertEqual(config.get_server("mail"), {"note": "lower"})
        self.assertEqual(config.get_server(" pad "), {"note": "spaces"})
        self.assertEqual(config.get_server(""), {"note": "nameless"})
        for absent in ("MAIL", "pad", "mail ", "nobody"):
            self.assertIsNone(config.get_server(absent), absent)

    def test_C10_transport_kind_follows_truthiness(self):
        cases = [
            ({"url": "https://example.test"}, True, False),
            ({"command": "tool"}, False, True),
            ({"url": "https://example.test", "command": "tool"}, True, True),
            ({}, False, False),
            ({"url": "", "command": ""}, False, False),
            ({"url": None, "command": None}, False, False),
            ({"url": 0, "command": []}, False, False),
            ({"url": 1, "command": ["x"]}, True, True),
        ]
        for entry, http, stdio in cases:
            with self.subTest(entry=entry):
                self.assertIs(config.is_http(entry), http)
                self.assertIs(config.is_stdio(entry), stdio)


class Writing(TempStore):
    def test_W1_exact_bytes_on_disk(self):
        config.save_config({
            "mcpServers": {
                "zeta": {"url": "https://example.test/a/b", "note": "café ☕", "enabled": True},
                "alpha": {"command": "tool", "args": ["-x"], "env": {}, "limit": None},
            },
            "extra": [1, 2.5],
        })
        expected = "\n".join([
            '{',
            '  "mcpServers": {',
            '    "zeta": {',
            '      "url": "https://example.test/a/b",',
            '      "note": "café ☕",',
            '      "enabled": true',
            '    },',
            '    "alpha": {',
            '      "command": "tool",',
            '      "args": [',
            '        "-x"',
            '      ],',
            '      "env": {},',
            '      "limit": null',
            '    }',
            '  },',
            '  "extra": [',
            '    1,',
            '    2.5',
            '  ]',
            '}',
        ])
        self.assertEqual(self.data.read_bytes(), expected.encode("utf-8"))

    def test_W2_goes_through_a_fresh_side_file_that_then_replaces_the_data_file(self):
        self.put({"mcpServers": {"kept": {"url": "https://example.test"}}})
        legacy = Path(str(self.data) + ".tmp")
        legacy.write_text("left over from an earlier crash")
        config.save_config({"mcpServers": {"fresh": {}}})
        self.assertEqual(sorted(os.listdir(self.store)), ["servers.json"])
        self.assertEqual(self.names(), ["fresh"])

        before = self.data.read_bytes()
        with self.assertRaises(TypeError):
            config.save_config({"mcpServers": {"bad": {"value": object()}}})
        self.assertEqual(self.data.read_bytes(), before)
        with self.assertRaises(TypeError):
            config.upsert_server("bad", {"value": {1, 2}})
        self.assertEqual(self.data.read_bytes(), before)
        # A failed save leaves no side file behind (Known bugs 9, fixed).
        self.assertEqual(sorted(os.listdir(self.store)), ["servers.json"])

    def test_W2_a_link_at_the_old_side_path_is_never_written_through(self):
        self.put({"mcpServers": {}})
        elsewhere = self.top / "elsewhere.txt"
        elsewhere.write_text("not ours")
        os.chmod(elsewhere, 0o644)
        os.symlink(elsewhere, str(self.data) + ".tmp")
        config.save_config({"mcpServers": {"a": {}}})
        self.assertEqual(elsewhere.read_text(), "not ours")
        self.assertFalse(self.data.is_symlink())
        self.assertEqual(self.names(), ["a"])
        self.assertEqual(sorted(os.listdir(self.store)), ["servers.json"])

    def test_W3_writing_makes_the_directory_and_reports_when_it_cannot(self):
        deep = self.top / "x" / "y"
        self.point_at(deep)
        config.save_config({"mcpServers": {}})
        self.assertEqual(json.loads((deep / "servers.json").read_text()), {"mcpServers": {}})
        blocker = self.top / "plain-file"
        blocker.write_text("x")
        self.point_at(blocker / "below")
        with self.assertRaises(OSError):
            config.save_config({"mcpServers": {}})
        with self.assertRaises(OSError):
            config.upsert_server("n", {"command": "tool"})

    def test_W4_the_store_is_readable_by_its_owner_only(self):
        self.put({"mcpServers": {}})
        os.chmod(self.data, 0o644)
        earlier = os.umask(0o000)
        self.addCleanup(os.umask, earlier)
        config.save_config({"mcpServers": {"a": {}}})
        self.assertEqual(self.data.stat().st_mode & 0o777, 0o600)
        leftover = Path(str(self.data) + ".tmp")
        leftover.write_text("x")
        os.chmod(leftover, 0o666)
        config.save_config({"mcpServers": {"b": {}}})
        self.assertEqual(self.data.stat().st_mode & 0o777, 0o600)

    def test_W5_whatever_is_handed_over_is_written(self):
        config.save_config({})
        self.assertEqual(self.data.read_bytes(), b"{}")
        self.assertEqual(config.load_config(), {"mcpServers": {}})
        config.save_config(["not", "a", "store"])
        self.assertEqual(self.stored(), ["not", "a", "store"])
        self.assertEqual(config.get_servers(), {})


class Changing(TempStore):
    def seed(self):
        return self.put({
            "version": 2,
            "mcpServers": {
                "one": {"url": "https://one.example.test", "enabled": False, "shade": "x",
                        "headers": {"Authorization": "Bearer " + SECRET}},
                "two": {"command": "tool", "args": ["a"], "createdAt": 1700000000.5},
                "three": {"enabled": True, "command": "other", "updatedAt": 5},
            },
            "tail": "end",
        })

    def test_M1_a_new_name_is_added_last_and_nothing_else_moves(self):
        self.seed()
        before = self.stored()
        self.assertIsNone(config.upsert_server("four", {"url": "https://four.example.test"}))
        after = self.stored()
        self.assertEqual(list(after), ["version", "mcpServers", "tail"])
        self.assertEqual(self.names(), ["one", "two", "three", "four"])
        self.assertEqual(after["mcpServers"]["four"], {"url": "https://four.example.test"})
        for untouched in ("one", "two", "three"):
            self.assertEqual(after["mcpServers"][untouched], before["mcpServers"][untouched])
            self.assertEqual(list(after["mcpServers"][untouched]),
                             list(before["mcpServers"][untouched]))
        self.assertEqual((after["version"], after["tail"]), (2, "end"))

    def test_M2_an_existing_name_is_replaced_whole_in_its_place(self):
        self.seed()
        config.upsert_server("two", {"note": "only this", "url": "https://two.example.test"})
        self.assertEqual(self.names(), ["one", "two", "three"])
        entry = self.stored()["mcpServers"]["two"]
        self.assertEqual(entry, {"note": "only this", "url": "https://two.example.test"})
        self.assertEqual(list(entry), ["note", "url"])

    def test_M3_first_write_creates_directory_and_file(self):
        self.assertFalse(self.store.exists())
        config.upsert_server("solo", {"enabled": True, "command": "tool"})
        self.assertEqual(self.stored(), {"mcpServers": {"solo": {"enabled": True, "command": "tool"}}})

    def test_M4_adding_to_a_damaged_file_refuses_and_keeps_it(self):
        entry = {"command": "tool"}
        for label, content in list(UNREADABLE.items()) + list(MISSHAPEN.items()):
            if label in ("zero bytes", "blank"):
                continue
            with self.subTest(label):
                raw = self.put(content)
                with self.assertRaises(config.StoreUnreadable):
                    config.upsert_server("new", entry)
                self.assertEqual(self.data.read_bytes(), raw)
                self.assertEqual(sorted(os.listdir(self.store)), ["servers.json"])

    def test_M4_a_store_that_cannot_be_read_now_is_not_called_damaged(self):
        entry = {"command": "tool"}
        self.data.parent.mkdir(parents=True, exist_ok=True)
        self.data.mkdir()
        with self.assertRaises(config.StoreNotRead) as caught:
            config.upsert_server("new", entry)
        self.assertIsInstance(caught.exception, OSError)
        self.assertNotIsInstance(caught.exception, config.StoreUnreadable)
        self.assertTrue(self.data.is_dir())

    def test_M4_adding_to_an_empty_or_blank_file_writes_a_store(self):
        entry = {"command": "tool"}
        for content in (b"", b"  \n\t"):
            self.put(content)
            config.upsert_server("new", entry)
            self.assertEqual(self.stored(), {"mcpServers": {"new": entry}})
        self.assertTrue(issubclass(config.StoreUnreadable, ValueError))

    def test_M5_removing_a_known_name(self):
        self.seed()
        before = self.stored()
        self.assertIs(config.remove_server("two"), True)
        after = self.stored()
        self.assertEqual(self.names(), ["one", "three"])
        self.assertEqual(after["mcpServers"]["one"], before["mcpServers"]["one"])
        self.assertEqual((after["version"], after["tail"]), (2, "end"))
        self.assertIsNone(config.get_server("two"))

    def test_M6_removing_an_unknown_name_writes_nothing(self):
        self.assertIs(config.remove_server("nobody"), False)
        self.assertFalse(self.data.exists())
        raw = self.seed()
        for name in ("nobody", "TWO", "two "):
            self.assertIs(config.remove_server(name), False)
        self.assertEqual(self.data.read_bytes(), raw)
        for content in list(UNREADABLE.values()) + list(MISSHAPEN.values()):
            raw = self.put(content)
            self.assertIs(config.remove_server("a"), False)
            self.assertEqual(self.data.read_bytes(), raw)

    def test_M7_switching_a_known_name_on_and_off(self):
        self.seed()
        self.assertIs(config.set_enabled("one", True), True)
        one = self.stored()["mcpServers"]["one"]
        self.assertIs(one["enabled"], True)
        self.assertEqual(list(one), ["url", "enabled", "shade", "headers"])
        self.assertEqual(one["shade"], "x")
        self.assertEqual(one["headers"], {"Authorization": "Bearer " + SECRET})

        self.assertIs(config.set_enabled("two", False), True)
        two = self.stored()["mcpServers"]["two"]
        self.assertEqual(list(two), ["command", "args", "createdAt", "enabled"])
        self.assertIs(two["enabled"], False)
        self.assertEqual(two["createdAt"], 1700000000.5)

        for given, kept in ((1, True), (0, False), ("", False), ("false", True),
                            (None, False), ([0], True)):
            self.assertIs(config.set_enabled("three", given), True)
            self.assertIs(self.stored()["mcpServers"]["three"]["enabled"], kept)
        self.assertEqual(self.names(), ["one", "two", "three"])
        self.assertEqual(list(self.stored()), ["version", "mcpServers", "tail"])

    def test_M8_switching_an_unknown_name_writes_nothing(self):
        self.assertIs(config.set_enabled("nobody", True), False)
        self.assertFalse(self.data.exists())
        raw = self.seed()
        for name in ("nobody", "ONE", " one"):
            self.assertIs(config.set_enabled(name, False), False)
        self.assertEqual(self.data.read_bytes(), raw)
        for content in list(UNREADABLE.values()) + list(MISSHAPEN.values()):
            raw = self.put(content)
            self.assertIs(config.set_enabled("a", True), False)
            self.assertEqual(self.data.read_bytes(), raw)

    def test_M9_switching_an_entry_that_is_not_an_object(self):
        raw = self.put({"mcpServers": {"none": None, "count": 7, "text": "hello", "row": [1]}})
        self.assertIs(config.set_enabled("none", True), False)
        for name in ("count", "text", "row"):
            with self.subTest(name):
                self.assertIs(config.set_enabled(name, True), False)
        self.assertEqual(self.data.read_bytes(), raw)
        config.upsert_server("good", {"command": "tool"})
        self.assertEqual(self.names(), ["none", "count", "text", "row", "good"])
        self.assertIs(config.remove_server("count"), True)
        self.assertEqual(self.names(), ["none", "text", "row", "good"])

    def test_M10_names_are_taken_as_given(self):
        for name in ("Mail", "mail", "", " lead", "with space", "sláinte/☕", "../up"):
            config.upsert_server(name, {"note": name})
        self.assertEqual(self.names(), ["Mail", "mail", "", " lead", "with space", "sláinte/☕", "../up"])
        self.assertEqual(config.get_server("sláinte/☕"), {"note": "sláinte/☕"})
        self.assertIs(config.set_enabled("", False), True)
        self.assertIs(config.remove_server("Mail"), True)
        self.assertEqual(config.get_server("mail"), {"note": "mail"})
        self.assertEqual(sorted(os.listdir(self.store)), ["servers.json"])


class StartupTimeout(unittest.TestCase):
    def ask(self, value, field="startupTimeoutSeconds"):
        return config.resolve_startup_timeout({field: value})

    def test_T1_nothing_set_gives_the_default(self):
        for entry in (None, {}, {"command": "tool", "timeout": 5, "startuptimeoutseconds": 9}):
            with self.subTest(entry=entry):
                self.assertEqual(config.resolve_startup_timeout(entry), DEFAULT_PAIR)

    def test_T1_an_entry_that_is_not_an_object_gives_the_default(self):
        for entry in (5, "startupTimeoutSeconds", ["startupTimeoutSeconds"], True, 2.5):
            with self.subTest(entry=entry):
                self.assertEqual(config.resolve_startup_timeout(entry), DEFAULT_PAIR)

    def test_T2_whole_seconds_inside_the_range(self):
        for value in (1, 2, 60, 899, 900):
            with self.subTest(value=value):
                seconds, warning = self.ask(value)
                self.assertEqual((seconds, warning), (value, None))
                self.assertIs(type(seconds), int)

    def test_T3_other_spellings_of_a_whole_number(self):
        for given, seconds in ((120.0, 120), ("120", 120), ("7.0", 7), ("900", 900),
                               (900.0, 900), ("0060", 60), ("12.00", 12)):
            with self.subTest(given=given):
                got, warning = self.ask(given)
                self.assertEqual((got, warning), (seconds, None))
                self.assertIs(type(got), int)

    def test_T4_everything_else_falls_back_with_a_warning(self):
        for bad in (True, False, None, "", "soon", "0x10", "12s", "1,5", 1.5, "1.5", 0, "0",
                    -5, "-1", 901, "901", 900.5, 10 ** 400, float("inf"), float("nan"),
                    "inf", "nan", [5], {"s": 5}, 0.999, "1e2", "1_0", b"12", " 45 ",
                    "+3", "\t8\n", "7.", "\u0663"):
            with self.subTest(bad=bad):
                seconds, warning = self.ask(bad)
                self.assertEqual(seconds, 60)
                self.assertIs(type(seconds), int)
                shown = repr(bad) if len(repr(bad)) <= 60 else repr(bad)[:60] + "…"
                self.assertEqual(warning, WARNING.format(field="startupTimeoutSeconds",
                                                         shown=shown))

    def test_T5_the_first_field_present_decides_alone(self):
        order = ["startupTimeoutSeconds", "startup_timeout_sec", "startupTimeout",
                 "handshakeTimeout", "initializeTimeout"]
        for position, field in enumerate(order):
            later = {name: 300 + index for index, name in enumerate(order[position + 1:])}
            with self.subTest(field=field):
                self.assertEqual(self.ask(11 + position, field), (11 + position, None))
                entry = dict(reversed(list(later.items())))
                entry[field] = 20 + position
                self.assertEqual(config.resolve_startup_timeout(entry), (20 + position, None))
                entry[field] = "junk"
                self.assertEqual(config.resolve_startup_timeout(entry),
                                 (60, WARNING.format(field=field, shown="'junk'")))
                entry[field] = None
                self.assertEqual(config.resolve_startup_timeout(entry),
                                 (60, WARNING.format(field=field, shown="None")))

    def test_T6_a_long_value_is_cut_in_the_warning(self):
        long = "x" * 5000
        warning = self.ask(long)[1]
        self.assertLess(len(warning), 300)
        self.assertIn("'" + "x" * 40, warning)
        self.assertIn("…", warning)
        self.assertTrue(warning.endswith("using default 60s instead"))

    def test_T6_warning_wording(self):
        self.assertEqual(
            self.ask("abc", "handshakeTimeout")[1],
            "ignoring handshakeTimeout='abc': startup timeout must be an integer number of "
            "seconds in [1, 900]; using default 60s instead")
        self.assertEqual(
            self.ask(0)[1],
            "ignoring startupTimeoutSeconds=0: startup timeout must be an integer number of "
            "seconds in [1, 900]; using default 60s instead")
        self.assertEqual(
            self.ask(True, "startup_timeout_sec")[1],
            "ignoring startup_timeout_sec=True: startup timeout must be an integer number of "
            "seconds in [1, 900]; using default 60s instead")

    def test_T7_the_entry_is_left_alone_and_only_the_field_is_quoted(self):
        entry = {"command": "tool", "env": {"API_TOKEN": SECRET},
                 "headers": {"Authorization": "Bearer " + SECRET},
                 "startupTimeout": "never", "note": "private note"}
        copy = json.loads(json.dumps(entry))
        seconds, warning = config.resolve_startup_timeout(entry)
        self.assertEqual(seconds, 60)
        self.assertEqual(entry, copy)
        self.assertEqual(warning, WARNING.format(field="startupTimeout", shown="'never'"))
        for private in (SECRET, "API_TOKEN", "Authorization", "private note"):
            self.assertNotIn(private, warning)


class FakeTools(TempStore):
    """A PATH holding only what the test puts there."""

    def setUp(self):
        super().setUp()
        self.bin = self.top / "bin"
        self.bin.mkdir()
        self.state = self.top / "state"
        self.state.mkdir()
        (self.state / "stand_in.py").write_text(STAND_IN)
        self.plan = {}
        self.write_plan()
        swap = mock.patch.dict(os.environ, {"PATH": str(self.bin)})
        swap.start()
        self.addCleanup(swap.stop)

    def write_plan(self):
        (self.state / "plan.json").write_text(json.dumps(self.plan))

    def have(self, name, directory=None):
        target = Path(directory or self.bin) / name
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text("#!/bin/sh\nexit 0\n")
        target.chmod(0o755)
        return target

    def installer(self, name, *steps):
        launcher = self.bin / name
        launcher.write_text('#!/bin/sh\nexec "%s" "%s" "%s" "%s" "%s" "$@"\n' % (
            sys.executable, self.state / "stand_in.py", self.state, self.bin, name))
        launcher.chmod(0o755)
        self.plan[name] = list(steps)
        self.write_plan()

    def calls(self):
        record = self.state / "calls.jsonl"
        if not record.exists():
            return []
        return [json.loads(line) for line in record.read_text().splitlines()]

    def messages(self):
        if not self.log.exists():
            return []
        found = []
        for line in self.log.read_text(encoding="utf-8").split("\n")[:-1]:
            match = STAMPED.match(line)
            if match:
                found.append(match.group(1))
            else:  # the rest of a message that itself held a line break
                found[-1] += "\n" + line
        return found

    def assert_story(self, *expected):
        """One logged message per item, in order; an item names the facts
        (one string or several) that its message has to carry. The words
        around the facts are free."""
        said = self.messages()
        self.assertEqual(len(said), len(expected), said)
        for message, facts in zip(said, expected):
            for fact in ((facts,) if isinstance(facts, str) else facts):
                self.assertIn(fact, message)


class Dependencies(FakeTools):
    def test_D1_no_command_means_no_work(self):
        self.installer("apk", {"provides": ["npx"]})
        for nothing in (None, ""):
            self.assertIsNone(deps.ensure_command(nothing))
        self.assertEqual(self.calls(), [])
        self.assertFalse(self.log.parent.exists())

    def test_D1_a_command_that_is_not_text_means_no_work(self):
        self.installer("apk", {"provides": ["npx"]})
        for odd in (5, ["npx"], {"npx": 1}, True, b"npx"):
            with self.subTest(odd=odd):
                self.assertIsNone(deps.ensure_command(odd))
        self.assertEqual(self.calls(), [])
        self.assertFalse(self.log.parent.exists())

    def test_D12_a_full_log_is_moved_aside_before_the_next_line(self):
        self.log.parent.mkdir(parents=True)
        old = "[earlier] " + "x" * 1100 + "\n"
        self.log.write_text(old * 1000, encoding="utf-8")
        deps.ensure_command("mystery")
        self.assert_story("mystery")
        self.assertEqual(Path(str(self.log) + ".1").read_text(encoding="utf-8"), old * 1000)

    def test_D12_a_name_utf8_cannot_hold_is_still_logged(self):
        self.assertIsNone(deps.ensure_command("tool\udcff"))
        text = self.log.read_text(encoding="utf-8")
        self.assertIn("tool\\udcff", text)
        self.assertEqual(self.calls(), [])

    def test_D2_a_command_already_on_the_path_is_left_alone(self):
        self.installer("apk", {"provides": ["npx"]})
        self.installer("pip", {"provides": ["uvx"]})
        for name in ("npx", "uvx", "my-own-server"):
            self.have(name)
            self.assertIsNone(deps.ensure_command(name))
        self.assertEqual(self.calls(), [])
        self.assertFalse(self.log.exists())

    def test_D3_a_full_path_is_judged_by_the_file_it_names(self):
        real = self.have("npm", self.top / "elsewhere")
        self.assertIsNone(deps.ensure_command(str(real)))
        self.assertEqual(self.calls(), [])
        self.assertFalse(self.log.exists())

        self.installer("apk", {"provides": ["npx"]})
        self.have("npx")
        place = self.top / "no" / "such" / "place" / "npx"
        self.assertIsNone(deps.ensure_command(str(place)))
        self.assertEqual(self.calls(), [APK_NODE])
        self.assert_story("npx", ("npx", "1"))
        self.assertNotIn(str(place.parent), self.log.read_text(encoding="utf-8"))

        plain = self.top / "elsewhere" / "node"
        plain.write_text("not runnable")
        deps.ensure_command(str(plain))
        self.assertEqual(self.calls(), [APK_NODE, APK_NODE])

    def test_D4_an_unknown_missing_command_gets_one_log_line(self):
        self.installer("apk")
        self.installer("pip")
        self.assertIsNone(deps.ensure_command("blender-mcp"))
        self.assertIsNone(deps.ensure_command("/opt/tools/NPX"))
        self.assertEqual(self.calls(), [])
        self.assert_story("blender-mcp", "NPX")
        self.assertNotIn("/opt/tools", self.log.read_text(encoding="utf-8"))

    def test_D5_which_installer_serves_which_command(self):
        table = {"npx": APK_NODE, "node": APK_NODE, "npm": APK_NODE,
                 "python3": APK_PYTHON, "pip": APK_PYTHON,
                 "uvx": PIP_UV, "uv": PIP_UV}
        for name, expected in table.items():
            with self.subTest(name):
                for old in self.bin.iterdir():
                    old.unlink()
                for old in (self.state / "calls.jsonl", self.log):
                    if old.exists():
                        old.unlink()
                self.plan = {}
                self.installer("apk", {"provides": [name]})
                if name != "pip":
                    self.installer("pip", {"provides": [name]})
                self.assertIsNone(deps.ensure_command(name))
                self.assertEqual(self.calls(), [expected])
                self.assert_story(name, (name, " ".join(expected)))

    def test_D6_success_stops_at_the_first_installer_that_delivers(self):
        self.installer("pip", {"provides": ["uv"], "stdout": "fetched uv\n"})
        self.assertIsNone(deps.ensure_command("uv"))
        self.assertEqual(self.calls(), [PIP_UV])
        self.assert_story("uv",
                          ("pip install --quiet uv", "fetched uv"),
                          ("uv", "pip install --quiet uv"))
        self.assertTrue((self.bin / "uv").exists())

    def test_D7_a_failed_installer_hands_over_to_the_next(self):
        self.installer("pip",
                       {"when": "--break-system-packages", "provides": ["uvx"]},
                       {"exit": 1, "stderr": "managed environment"})
        self.assertIsNone(deps.ensure_command("uvx"))
        self.assertEqual(self.calls(), [PIP_UV, PIP_UV_FORCED])
        self.assert_story("uvx",
                          ("pip install --quiet uv", "managed environment"),
                          ("uvx", "pip install --quiet --break-system-packages uv"))

    def test_D7_all_installers_failing_is_logged_and_swallowed(self):
        self.installer("pip", {"exit": 3})
        self.assertIsNone(deps.ensure_command("uvx"))
        self.assertEqual(self.calls(), [PIP_UV, PIP_UV_FORCED])
        self.assert_story("uvx", ("uvx", "2"))

    def test_D7_exit_zero_without_the_command_counts_as_failure(self):
        self.installer("apk", {"exit": 0, "provides": ["something-else"]})
        self.assertIsNone(deps.ensure_command("node"))
        self.assertEqual(self.calls(), [APK_NODE])
        self.assert_story("node", ("node", "1"))

    def test_D7_nonzero_exit_fails_even_when_the_command_appeared(self):
        self.installer("pip",
                       {"when": "--break-system-packages", "exit": 1},
                       {"exit": 2, "provides": ["uv"]})
        self.assertIsNone(deps.ensure_command("uv"))
        self.assertEqual(self.calls(), [PIP_UV, PIP_UV_FORCED])
        self.assert_story("uv", ("uv", "2"))

    def test_D8_installer_output_is_trimmed_then_cut_at_500(self):
        self.installer("apk", {"exit": 1, "stdout": "  \n" + "a" * 620 + "\n\n"})
        deps.ensure_command("npx")
        self.assert_story("npx", ("apk add --quiet nodejs npm", "a" * 500), ("npx", "1"))
        self.assertNotIn("a" * 501, self.messages()[1])

    def test_D8_white_space_inside_the_output_counts_towards_the_cut(self):
        kept = "a" * 250 + " \n " + "c" * 246 + " "
        self.assertEqual(len(kept), 500)
        self.installer("apk", {"exit": 1, "stdout": "\n" + kept + "Z" * 40 + "\n"})
        deps.ensure_command("npx")
        self.assert_story("npx", ("apk add --quiet nodejs npm", kept), ("npx", "1"))
        self.assertNotIn("Z", self.messages()[1])

    def test_D8_both_streams_are_kept_and_line_breaks_survive(self):
        self.installer("apk", {"provides": ["npm"], "stdout": "to out\nsecond\n",
                               "stderr": "to err ü\n"})
        deps.ensure_command("npm")
        self.assert_story("npm",
                          ("apk add --quiet nodejs npm", "to out\nsecond\nto err ü"),
                          ("npm", "apk add --quiet nodejs npm"))
        shown = self.messages()[1]
        self.assertEqual(shown, shown.strip())

    def test_D9_an_installer_that_is_not_there_is_just_another_failure(self):
        self.assertIsNone(deps.ensure_command("python3"))
        self.assert_story("python3", "apk add --quiet python3 py3-pip", ("python3", "1"))

    def test_D13_a_stuck_installer_is_stopped_after_the_time_limit(self):
        stuck = self.bin / "apk"
        stuck.write_text("#!/bin/sh\n(/bin/sleep 3; : > %s) &\n/bin/sleep 30\n" % (self.state / "late"))
        stuck.chmod(0o755)
        self.installer("pip", {"provides": ["uv"]})
        swap = mock.patch.object(deps, "INSTALL_TIMEOUT_SECONDS", 1)
        swap.start()
        self.addCleanup(swap.stop)
        began = time.monotonic()
        self.assertIsNone(deps.ensure_command("npx"))
        self.assertLess(time.monotonic() - began, 5)
        self.assert_story("npx", ("apk add --quiet nodejs npm", "1 s"), ("npx", "1"))
        time.sleep(3.5)  # a helper the installer left running was stopped with it
        self.assertFalse((self.state / "late").exists())

    def test_D13_an_installer_is_asked_to_stop_before_it_is_killed(self):
        polite = self.bin / "apk"
        polite.write_text("#!/bin/sh\ntrap '/usr/bin/touch %s; exit 1' TERM\n"
                          "/bin/sleep 30 &\nwait\n" % (self.state / "asked"))
        polite.chmod(0o755)
        stubborn = self.bin / "pip"
        stubborn.write_text("#!/bin/sh\ntrap '' TERM\n/bin/sleep 30 &\nwait\n")
        stubborn.chmod(0o755)
        for name, value in (("INSTALL_TIMEOUT_SECONDS", 1), ("INSTALL_GRACE_SECONDS", 1)):
            swap = mock.patch.object(deps, name, value)
            swap.start()
            self.addCleanup(swap.stop)
        deps.ensure_command("npx")
        self.assertTrue((self.state / "asked").exists())
        began = time.monotonic()
        deps.ensure_command("uv")
        self.assertLess(time.monotonic() - began, 8)

    def test_D13_an_installer_does_not_read_the_callers_input(self):
        reader = self.bin / "apk"
        reader.write_text("#!/bin/sh\n/bin/cat > %s\nexit 1\n" % (self.state / "stdin"))
        reader.chmod(0o755)
        readable, writable = os.pipe()
        os.write(writable, b"meant for the caller")
        os.close(writable)
        saved = os.dup(0)
        os.dup2(readable, 0)
        try:
            deps.ensure_command("npx")
        finally:
            os.dup2(saved, 0)
            os.close(saved)
            os.close(readable)
        self.assertEqual((self.state / "stdin").read_text(), "")

    def test_D10_nothing_is_remembered_between_calls(self):
        self.installer("apk", {"exit": 1})
        for _ in range(3):
            deps.ensure_command("npx")
            deps.ensure_command("mystery")
        self.assertEqual(self.calls(), [APK_NODE] * 3)
        self.assert_story(*(["npx", ("npx", "1"), "mystery"] * 3))
        self.plan["apk"] = [{"provides": ["npx"]}]
        self.write_plan()
        deps.ensure_command("npx")
        deps.ensure_command("npx")
        self.assertEqual(self.calls(), [APK_NODE] * 4)

    def test_D11_the_callers_own_output_stays_empty(self):
        self.installer("apk", {"exit": 1, "stdout": "noise on out\n", "stderr": "noise on err\n"})
        self.installer("pip", {"provides": ["uvx"], "stdout": "more noise\n"})
        script = ("import sys; sys.path.insert(0, sys.argv[1]);"
                  "from utils import deps; deps.LOG_PATH = sys.argv[2];"
                  "[deps.ensure_command(c) for c in ('npx', 'uvx', 'mystery', '', None)]")
        done = subprocess.run([sys.executable, "-c", script, str(PACKAGE), str(self.log)],
                              capture_output=True, cwd=str(self.top))
        self.assertEqual((done.returncode, done.stdout, done.stderr), (0, b"", b""))
        self.assertEqual(self.calls(), [APK_NODE, PIP_UV])
        self.assertTrue(any("apk add --quiet nodejs npm" in said and
                            "noise on out\nnoise on err" in said for said in self.messages()))

    def test_D12_log_lines_are_stamped_tagged_and_appended(self):
        self.log.parent.mkdir(parents=True)
        self.log.write_text("earlier line\n", encoding="utf-8")
        deps.ensure_command("first-missing")
        deps.ensure_command("second-missing")
        lines = self.log.read_text(encoding="utf-8").split("\n")
        self.assertEqual(lines[0], "earlier line")
        self.assertEqual(lines[-1], "")
        self.assertEqual(len(lines), 4)
        for line, name in zip(lines[1:3], ("first-missing", "second-missing")):
            self.assertRegex(line, r"^\[\d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2}\] \[deps\] \S")
            self.assertIn(name, line)

        moved = self.top / "new" / "place" / "other.log"
        with mock.patch.object(deps, "LOG_PATH", str(moved)):
            deps.ensure_command("third-missing")
        self.assertIn("third-missing", moved.read_text(encoding="utf-8"))
        self.assertNotIn("third-missing", self.log.read_text(encoding="utf-8"))

    def test_D12_a_log_that_cannot_be_written_changes_nothing_else(self):
        blocker = self.top / "plain-file"
        blocker.write_text("x")
        self.installer("apk", {"provides": ["npx"], "stdout": "ok"})
        with mock.patch.object(deps, "LOG_PATH", str(blocker / "sub" / "cli.log")):
            self.assertIsNone(deps.ensure_command("npx"))
            self.assertIsNone(deps.ensure_command("mystery"))
        self.assertEqual(self.calls(), [APK_NODE])
        self.assertTrue((self.bin / "npx").exists())
        self.assertEqual(blocker.read_text(), "x")


class ReviewFocus(FakeTools):
    def test_RF4_damaged_or_unusual_files_never_lose_data_on_the_quiet_paths(self):
        for label, content in list(UNREADABLE.items()) + list(MISSHAPEN.items()):
            with self.subTest(label):
                raw = self.put(content)
                self.assertEqual(config.get_servers(), {})
                self.assertIsNone(config.get_server("a"))
                self.assertIs(config.remove_server("a"), False)
                self.assertIs(config.set_enabled("a", False), False)
                self.assertEqual(self.data.read_bytes(), raw)
        self.data.unlink()
        self.assertEqual(config.get_servers(), {})
        self.assertIs(config.remove_server("a"), False)
        self.assertIs(config.set_enabled("a", True), False)
        self.assertFalse(self.data.exists())

        self.put({
            "appOwned": {"schema": 4},
            "mcpServers": {
                "known": {"url": "https://example.test", "enabled": True,
                          "createdAt": 1764000000.25, "updatedAt": 1764000001,
                          "oauth": {"mode": "static", "clientId": "abc"},
                          "futureField": {"deep": [1, {"x": None}]}},
                "broken": "this is not an object",
                "victim": {"command": "tool"},
                "switch": {"command": "tool", "vendorFlag": 1},
            },
        })
        self.assertEqual(list(config.get_servers()), ["known", "broken", "victim", "switch"])
        self.assertEqual(config.get_server("broken"), "this is not an object")
        original = self.stored()
        self.assertIs(config.set_enabled("switch", False), True)
        config.upsert_server("added", {"command": "tool", "enabled": True})
        self.assertIs(config.remove_server("victim"), True)
        after = self.stored()
        self.assertEqual(after["appOwned"], {"schema": 4})
        self.assertEqual(after["mcpServers"]["known"], original["mcpServers"]["known"])
        self.assertEqual(list(after["mcpServers"]["known"]), list(original["mcpServers"]["known"]))
        self.assertEqual(after["mcpServers"]["broken"], "this is not an object")
        self.assertEqual(after["mcpServers"]["switch"],
                         {"command": "tool", "vendorFlag": 1, "enabled": False})
        self.assertEqual(list(after["mcpServers"]), ["known", "broken", "switch", "added"])

    def test_RF5_the_store_helpers_say_nothing_anywhere(self):
        entry = {"url": "https://example.test/mcp",
                 "headers": {"Authorization": "Bearer " + SECRET},
                 "env": {"API_TOKEN": SECRET}, "enabled": True,
                 "startupTimeoutSeconds": "not-a-number"}
        out, err = io.StringIO(), io.StringIO()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            config.upsert_server("guarded", entry)
            config.get_servers()
            config.get_server("guarded")
            config.set_enabled("guarded", False)
            config.set_enabled("absent", True)
            config.is_http(entry)
            config.is_stdio(entry)
            _, warning = config.resolve_startup_timeout(entry)
            config.remove_server("absent")
            self.put(b"{ broken " + SECRET.encode())
            config.get_servers()
            config.remove_server("guarded")
        self.assertEqual((out.getvalue(), err.getvalue()), ("", ""))
        self.assertNotIn(SECRET, warning)
        self.assertFalse(self.log.exists())
        self.assertEqual(sorted(os.listdir(self.store)), ["servers.json"])

    def test_RF5_the_dependency_log_names_the_program_and_nothing_more(self):
        hidden = self.top / ("dir-" + SECRET)
        self.have("npx", hidden)
        self.installer("apk", {"exit": 1})
        extra = mock.patch.dict(os.environ, {"API_TOKEN": SECRET})
        extra.start()
        self.addCleanup(extra.stop)
        deps.ensure_command(str(hidden / "missing" / "npx"))
        deps.ensure_command(str(hidden / "private-tool"))
        text = self.log.read_text(encoding="utf-8")
        self.assertNotIn(SECRET, text)
        self.assertNotIn(str(self.top), text)
        self.assert_story("npx", ("npx", "1"), "private-tool")


if __name__ == "__main__":
    unittest.main()
