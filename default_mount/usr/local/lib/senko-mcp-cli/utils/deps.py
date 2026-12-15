"""One quiet attempt to install a missing program before a server starts.

Nothing here writes to the caller's stdout or stderr (that stream carries the
JSON the agent reads); everything goes to the log file at LOG_PATH, which is
looked up on the module at each write.
"""
import os
import shutil
import signal
import subprocess
import time

LOG_PATH = "/var/senko/mcp-servers/mcp-cli.log"
INSTALL_TIMEOUT_SECONDS = 600  # D13: one installer line, read at each run
INSTALL_GRACE_SECONDS = 5  # D13: between SIGTERM and SIGKILL, read at each run

_OUTPUT_LIMIT = 500
LOG_LIMIT = 1024 * 1024  # D12: a fuller log is moved to <log>.1 first

_NODE = ("apk add --quiet nodejs npm",)
_PYTHON = ("apk add --quiet python3 py3-pip",)
_UV = (
    "pip install --quiet uv",
    "pip install --quiet --break-system-packages uv",
)

_INSTALLERS = {
    "npx": _NODE,
    "node": _NODE,
    "npm": _NODE,
    "python3": _PYTHON,
    "pip": _PYTHON,
    "uvx": _UV,
    "uv": _UV,
}


def _log(message):
    path = LOG_PATH
    stamp = time.strftime("%Y-%m-%d %H:%M:%S")
    try:
        folder = os.path.dirname(path)
        if folder:
            os.makedirs(folder, exist_ok=True)
        make_room(path)
        # D12: a name UTF-8 cannot hold is written escaped, not dropped.
        with open(path, "a", encoding="utf-8", errors="backslashreplace") as handle:
            handle.write(f"[{stamp}] [deps] {message}\n")
    except OSError:
        pass


def make_room(path):
    """D12: once the log has grown past LOG_LIMIT it becomes `<path>.1`
    (replacing an older one), so the log never holds much more than that."""
    try:
        if os.path.getsize(path) > LOG_LIMIT:
            os.replace(path, path + ".1")
    except OSError:
        pass


def _signal_group(worker, number):
    try:
        os.killpg(worker.pid, number)
    except OSError:
        pass


def _run_installer(line):
    """Run one installer line; return True when it exited 0.

    D13: it gets no input, and it is stopped, with everything it started,
    once INSTALL_TIMEOUT_SECONDS have passed."""
    limit = INSTALL_TIMEOUT_SECONDS
    try:
        worker = subprocess.Popen(
            ["/bin/sh", "-c", line],
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            start_new_session=True,
        )
    except Exception as error:  # the shell itself could not be started
        _log(f"could not start `{line}`: {error}")
        return False
    try:
        output, _ = worker.communicate(timeout=limit)
    except subprocess.TimeoutExpired:
        # D13: asked first, so a package manager can leave its database whole.
        _signal_group(worker, signal.SIGTERM)
        try:
            worker.communicate(timeout=INSTALL_GRACE_SECONDS)
        except subprocess.TimeoutExpired:
            _signal_group(worker, signal.SIGKILL)
            try:
                worker.communicate(timeout=5)
            except subprocess.TimeoutExpired:
                worker.kill()  # something outside the group still holds the output
                worker.stdout.close()
                worker.wait()
        _log(f"`{line}` was stopped after {limit} s")
        return False
    text = output.decode("utf-8", errors="replace").strip()
    if text:
        _log(f"`{line}` said: {text[:_OUTPUT_LIMIT]}")
    return worker.returncode == 0


def _present(command):
    """D2, D3: a bare name is looked up on PATH; a path names its own file."""
    if os.sep in command:
        return os.path.isfile(command) and os.access(command, os.X_OK)
    return shutil.which(command) is not None


def ensure_command(command):
    """Try to make `command` available on PATH. Never reports failure."""
    if not command or not isinstance(command, str):
        return None  # D1: nothing, or nothing that names a program
    program = os.path.basename(command)
    if _present(command):
        return None
    lines = _INSTALLERS.get(program)
    if not lines:
        _log(f"{program} is not on PATH and there is no known way to install it")
        return None
    _log(f"{program} is not on PATH; trying to install it")
    for line in lines:
        exited_ok = _run_installer(line)
        if exited_ok and _present(command):
            _log(f"{program} is now available, installed by `{line}`")
            return None
    _log(f"could not install {program}; {len(lines)} installer(s) tried")
    return None
