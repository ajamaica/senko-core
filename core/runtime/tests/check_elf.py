#!/usr/bin/env python3
"""Assemble real ELF fixtures and test the CLI; optionally compare to QEMU Linux user mode."""
import json
import hashlib
import os
from pathlib import Path
import shutil
import subprocess
import sys
import time


def main():
    runner, output = Path(sys.argv[1]).resolve(), Path(sys.argv[2]).resolve()
    output.mkdir(parents=True, exist_ok=True)
    fixtures = Path(__file__).parent / "fixtures"
    clang = os.environ.get("SENKO_RUNTIME_CLANG", "clang")
    linker = os.environ.get("SENKO_RUNTIME_LD", "ld.lld")
    qemu = os.environ.get("SENKO_RUNTIME_QEMU") or shutil.which("qemu-aarch64")
    reference = json.loads(os.environ["SENKO_RUNTIME_REFERENCE_JSON"]) if "SENKO_RUNTIME_REFERENCE_JSON" in os.environ else ([qemu] if qemu else [])
    if not isinstance(reference, list) or not all(isinstance(arg, str) for arg in reference):
        raise ValueError("SENKO_RUNTIME_REFERENCE_JSON must be a JSON array of command arguments")
    # Signal syscalls are available only in rootfs mode. Assemble here for the
    # Alpine runner, and independently execute the exact binary on the reference.
    signal_obj, signal_elf=output / "signal.o", output / "signal.elf"
    subprocess.run([clang,"--target=aarch64-linux-gnu","-c",str(fixtures / "signal.S"),"-o",str(signal_obj)],check=True)
    subprocess.run([linker,"-m","aarch64elf","-static","--build-id=none","-e","_start","-o",str(signal_elf),str(signal_obj)],check=True)
    signal_reference = "not run"
    if reference:
        signal=subprocess.run([*reference,str(signal_elf)],capture_output=True,timeout=15)
        assert (signal.returncode,signal.stdout,signal.stderr)==(0,b"signal ok\n",b""), signal
        signal_reference = "pass"
    vfork_obj, vfork_elf = output / "vfork.o", output / "vfork.elf"
    subprocess.run([clang,"--target=aarch64-linux-gnu","-c",str(fixtures / "vfork.S"),"-o",str(vfork_obj)],check=True)
    subprocess.run([linker,"-m","aarch64elf","-static","--build-id=none","-e","_start","-o",str(vfork_elf),str(vfork_obj)],check=True)
    vfork_reference = "not run"
    # QEMU user mode runs CLONE_VFORK as a plain fork (no shared memory), so it cannot
    # be the reference for this fixture; compare only against a real AArch64 Linux.
    if reference and Path(reference[0]).name.startswith("qemu-"):
        vfork_reference = "skipped: qemu-user emulates vfork as fork"
    elif reference:
        native=subprocess.run([*reference,str(vfork_elf)],capture_output=True,timeout=15)
        assert (native.returncode,native.stdout,native.stderr)==(0,b"vfork-childvfork-parent\n",b""), native
        vfork_reference="pass"
    # Pseudo-terminals need the rootfs-mode kernel paths; the same binary runs on the reference.
    pty_obj, pty_elf = output / "pty.o", output / "pty.elf"
    subprocess.run([clang, "--target=aarch64-linux-gnu", "-c", str(fixtures / "pty.S"), "-o", str(pty_obj)], check=True)
    subprocess.run([linker, "-m", "aarch64elf", "-static", "--build-id=none", "-e", "_start", "-o", str(pty_elf), str(pty_obj)], check=True)
    pty_reference = "not run"
    if reference:
        native = subprocess.run([*reference, str(pty_elf)], capture_output=True, timeout=15)
        assert (native.returncode, native.stdout, native.stderr) == (0, b"pty ok\n", b""), native
        pty_reference = "pass"
    expectations = {
        "isa": (0, bytes.fromhex((fixtures / "isa.hex").read_text()), b""),
        "smoke": (42, b"senko rust runtime\n", b"stderr\n"),
        "errno": (0, b"", b"senko-run: 1 unimplemented syscall(s) returned ENOSYS\n"),
        "loop": (125, b"", b"instruction budget"),
        "fault": (125, b"", b"guest Write fault"),
        "unsupported": (125, b"", b"unsupported instruction"),
        "stack-execute": (125, b"", b"guest Execute fault"),
    }
    results = []
    for name, (code, stdout, stderr) in expectations.items():
        obj, elf = output / (name + ".o"), output / (name + ".elf")
        subprocess.run([clang, "--target=aarch64-linux-gnu", "-c", str(fixtures / (name + ".S")), "-o", str(obj)], check=True)
        subprocess.run([linker, "-m", "aarch64elf", "-static", "--build-id=none", "-e", "_start", "-o", str(elf), str(obj)], check=True)
        started = time.monotonic()
        result = subprocess.run([str(runner), str(elf)], capture_output=True, timeout=15)
        assert result.returncode == code, (name, result.returncode, result.stderr)
        assert result.stdout == stdout, (name, result.stdout)
        if name in ("smoke", "errno", "isa"):
            assert result.stderr == stderr, (name, result.stderr)
        else:
            assert stderr in result.stderr, (name, result.stderr)
        row = {"fixture": name, "status": "pass", "exit": result.returncode,
               "stdout": result.stdout.decode(errors="replace"), "stdout_hex": result.stdout.hex(), "stderr": result.stderr.decode(),
               "seconds": time.monotonic() - started, "reference": "not run"}
        if reference and name in ("smoke", "errno", "isa"):
            native = subprocess.run([*reference, str(elf)], capture_output=True, timeout=15)
            assert native.returncode == code and native.stdout == stdout, (name, native)
            expected_stderr = stderr if name == "smoke" else b""
            assert native.stderr == expected_stderr, (name, native.stderr)
            row["reference"] = "exit/stdout/stderr match (excluding runtime ENOSYS diagnostic)"
        results.append(row)
        print(f"PASS {name}: exit {code}; {row['reference']}")
    report = output / "report.json"
    report.write_text(json.dumps({"runner": str(runner), "reference_runner": reference, "signal_reference": signal_reference, "signal_elf_sha256": hashlib.sha256(signal_elf.read_bytes()).hexdigest(), "vfork_reference":vfork_reference, "vfork_elf_sha256":hashlib.sha256(vfork_elf.read_bytes()).hexdigest(), "pty_reference": pty_reference, "pty_elf_sha256": hashlib.sha256(pty_elf.read_bytes()).hexdigest(), "results": results}, indent=2) + "\n")
    print(f"ELF fixture report: {report}")


if __name__ == "__main__":
    main()
