#!/usr/bin/env python3
"""Exercise streaming stdin and job control against the pinned Alpine shell."""
import json
import os
from pathlib import Path
import selectors
import shutil
import subprocess
import sys
import time
import termios
from prepare_alpine import prepare, SHA256


class Session:
    def __init__(self, argv, host_tty=False):
        self.pty = os.openpty() if host_tty else None
        self.saved = termios.tcgetattr(self.pty[1]) if self.pty else None
        self.process = subprocess.Popen(argv, stdin=self.pty[1] if self.pty else subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        self.selector = selectors.DefaultSelector()
        self.selector.register(self.process.stdout, selectors.EVENT_READ, "stdout")
        self.selector.register(self.process.stderr, selectors.EVENT_READ, "stderr")
        self.stdout = bytearray()
        self.stderr = bytearray()

    def send(self, data):
        if self.pty:
            assert os.write(self.pty[0], data) == len(data)
        else:
            self.process.stdin.write(data)
            self.process.stdin.flush()

    def until(self, expected, timeout=10):
        end = time.monotonic() + timeout
        while expected not in self.stdout:
            assert time.monotonic() < end, (expected, bytes(self.stdout), bytes(self.stderr))
            assert self.selector.get_map(), (self.process.poll(), bytes(self.stdout), bytes(self.stderr))
            for key, _ in self.selector.select(0.05):
                data = os.read(key.fileobj.fileno(), 8192)
                if not data:
                    self.selector.unregister(key.fileobj)
                else:
                    getattr(self, key.data).extend(data)
            assert len(self.stdout) + len(self.stderr) < 262144
        result = bytes(self.stdout)
        self.stdout.clear()
        return result

    def close(self):
        if self.process.poll() is None:
            self.process.kill()
        self.process.wait()
        self.selector.close()
        for stream in [self.process.stdin, self.process.stdout, self.process.stderr]:
            if stream is not None:
                stream.close()
        if self.pty:
            for fd in self.pty:
                os.close(fd)


def main():
    runner, output = Path(sys.argv[1]).resolve(), Path(sys.argv[2]).resolve()
    root = prepare(output, os.environ.get("SENKO_RUNTIME_ALPINE_ARCHIVE"))
    sessions = []
    checks = []
    prefix = [str(runner), "--instructions", "100000000"]
    try:
        stream = Session([*prefix, "--stream", "--rootfs", str(root), "/bin/sh", "-c",
                          "printf ready; read value; printf 'got:%s\\n' \"$value\"; cat; printf done"])
        sessions.append(stream)
        stream.until(b"ready")
        stream.send(b"hello\n")
        stream.until(b"got:hello\n")
        stream.send(b"tail\n")
        stream.until(b"tail\n")
        stream.process.stdin.close()
        stream.until(b"done")
        assert stream.process.wait(timeout=10) == 0
        checks.append("streamed-read-resume-eof")

        tty = Session([*prefix, "--tty", "--env", "PS1=senko-test> ", "--rootfs", str(root), "/bin/sh", "-i"])
        sessions.append(tty)
        tty.until(b"senko-test> ")
        tty.send(b"tty; stty size\n")
        out = tty.until(b"senko-test> ")
        assert b"\r\n/dev/tty\r\n24 80\r\n" in out, out
        checks.append("controlling-terminal-and-size")
        tty.send(b"printf '3\\n1\\n2\\n' | sort | head -n 1\n")
        assert b"\r\n1\r\n" in tty.until(b"senko-test> ")
        checks.append("interactive-pipeline")
        tty.send(b"printf 'running\\n'; sleep 30\n")
        tty.until(b"\r\nrunning\r\n")
        tty.send(b"\x03")
        tty.until(b"senko-test> ")
        checks.append("interrupt-foreground-job")
        tty.send(b"printf 'running\\n'; sleep 30\n")
        tty.until(b"\r\nrunning\r\n")
        tty.send(b"\x1a")
        assert b"Stopped" in tty.until(b"senko-test> ")
        tty.send(b"jobs\n")
        assert b"Stopped" in tty.until(b"senko-test> ")
        tty.send(b"fg\n")
        tty.until(b"sleep 30\r\n")
        tty.send(b"\x03")
        tty.until(b"senko-test> ")
        checks.append("stop-jobs-foreground-continue")
        tty.send(b"exit 0\n")
        assert tty.process.wait(timeout=10) == 0
        tty.stderr.extend(tty.process.stderr.read())
        assert not tty.stderr, tty.stderr
        checks.append("interactive-exit")
        host = Session([*prefix, "--tty", "--env", "PS1=host-test> ", "--rootfs", str(root), "/bin/sh", "-i"], host_tty=True)
        sessions.append(host)
        host.until(b"host-test> ")
        assert termios.tcgetattr(host.pty[1]) != host.saved
        host.send(b"/bin/sh -c 'printf ready; sleep 30'\n")
        host.until(b"\r\nready")
        host.send(b"\x03")
        host.until(b"host-test> ")
        host.send(b"exit 0\n")
        assert host.process.wait(timeout=10) == 0
        host.stderr.extend(host.process.stderr.read())
        assert not host.stderr, host.stderr
        assert termios.tcgetattr(host.pty[1]) == host.saved, (host.saved, termios.tcgetattr(host.pty[1]))
        checks.append("host-terminal-raw-input-and-restoration")
        # The same adapter contract is exercised across the actual C boundary.
        if len(sys.argv) > 3:
            config = json.dumps({"rootfs": str(root), "args": ["/bin/sh", "-c",
                "printf ready; read value; printf 'got:%s\\n' \"$value\"; while :; do :; done"], "stdin": True})
            subprocess.run([sys.argv[3], config], check=True, timeout=20)
            checks.append("c-abi-stream-cancel-close")
        output.mkdir(parents=True, exist_ok=True)
        (output / "terminal-report.json").write_text(json.dumps({"archive_sha256": SHA256, "checks": checks, "status": "pass"}, indent=2) + "\n")
        print(f"PASS {len(checks)} streaming/terminal/bridge acceptance checks")
    finally:
        for session in sessions:
            session.close()
        shutil.rmtree(root)


if __name__ == "__main__":
    main()
