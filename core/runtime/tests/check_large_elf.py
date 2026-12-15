#!/usr/bin/env python3
"""Run a program larger than its memory budget, which only demand paging can load."""
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys

MEMORY_MIB = 16


def main():
    runner, output = Path(sys.argv[1]).resolve(), Path(sys.argv[2]).resolve()
    shutil.rmtree(output, ignore_errors=True)
    rootfs = output / "rootfs"
    rootfs.mkdir(parents=True)
    fixture = Path(__file__).parent / "fixtures" / "large_elf.S"
    clang = os.environ.get("SENKO_RUNTIME_CLANG", "clang")
    linker = os.environ.get("SENKO_RUNTIME_LD", "ld.lld")
    objects, program = output / "large.o", rootfs / "large"
    subprocess.run([clang, "--target=aarch64-linux-gnu", "-c", str(fixture), "-o", str(objects)], check=True)
    subprocess.run([linker, "-m", "aarch64elf", "-static", "--build-id=none", "-e", "_start",
                    "-o", str(program), str(objects)], check=True)
    objects.unlink()
    assert program.stat().st_size > 128 << 20, "the fixture must exceed the old whole-file limit"
    assert program.stat().st_size > 8 * (MEMORY_MIB << 20), "the fixture must dwarf its memory budget"

    expected = (0, b"large ok\n")
    guest = subprocess.run([str(runner), "--storage", str(output / "store"), "--memory-mib", str(MEMORY_MIB),
                            "--instructions", "1000000", "--rootfs", str(rootfs), "/large"],
                           capture_output=True, timeout=120)
    assert (guest.returncode, guest.stdout) == expected, guest

    reference = os.environ.get("SENKO_RUNTIME_QEMU") or shutil.which("qemu-aarch64")
    if reference:
        native = subprocess.run([reference, str(program)], capture_output=True, timeout=60)
        assert (native.returncode, native.stdout) == expected, native
    print(json.dumps({"large_elf": "pass", "reference": "pass" if reference else "not run"}))
    shutil.rmtree(output)


if __name__ == "__main__":
    main()
