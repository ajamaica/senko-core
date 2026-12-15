import json
from pathlib import Path
import sys
import tempfile
import unittest

import run


class HarnessTests(unittest.TestCase):
    def test_output_exit_and_missing_command_are_not_false_passes(self):
        cases = [
            {"id": "pass", "group": "test", "command": "printf ok; exit 7", "stdout": "ok", "exit": 7},
            {"id": "wrong-output", "group": "test", "command": "printf wrong", "stdout": "ok", "exit": 0},
            {"id": "missing", "group": "test", "command": "senko_nonexistent_command", "stdout": "", "exit": 0},
        ]
        self.assertEqual([r["status"] for r in run.run_cases(cases, [], 2, 1024)], ["pass", "fail", "fail"])

    def test_timeout_and_output_cap(self):
        timeout = run.execute([sys.executable, "-c", "import time; time.sleep(10)"], 0.1, 1024)
        self.assertEqual(timeout["status"], "timeout")
        self.assertLess(timeout["seconds"], 3)
        output = run.execute([sys.executable, "-c", "import os\nwhile True: os.write(1,b'x'*4096)"], 2, 1024)
        self.assertEqual(output["status"], "output_limit")
        self.assertEqual(len(output["stdout"]), 1024)

    def test_descendant_holding_pipe_is_timed_out(self):
        result = run.execute([sys.executable, "-c", "import subprocess; subprocess.Popen(['sleep','10'])"], 0.1, 1024)
        self.assertEqual(result["status"], "timeout")
        self.assertLess(result["seconds"], 3)

    def test_missing_backend_is_launch_error(self):
        self.assertEqual(run.execute(["/senko/no-such-backend"], 1, 1024)["status"], "launch_error")

    def test_group_selection_records_omissions_and_rejects_typos(self):
        selected, omitted, digest = run.load_cases(run.DEFAULT_CASES, ["shell"])
        self.assertEqual(len(selected), 4)
        self.assertEqual(len(omitted), 13)
        self.assertEqual(len(digest), 64)
        with self.assertRaises(ValueError):
            run.load_cases(run.DEFAULT_CASES, ["typo"])

    def test_duplicate_cases_are_rejected(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "cases.json"
            case = {"id": "same", "group": "test", "command": "true", "stdout": "", "exit": 0}
            path.write_text(json.dumps({"schema_version": 1, "cases": [case, case]}))
            with self.assertRaises(ValueError):
                run.load_cases(path, [])


if __name__ == "__main__":
    unittest.main()
