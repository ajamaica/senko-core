#!/usr/bin/env python3
"""Run the production command coordinator against the real Swift/Rust adapters."""
import os
from pathlib import Path
import subprocess
import sys
import tempfile
from prepare_alpine import prepare


def main():
    if sys.platform != 'darwin':
        print('SKIP Swift coordinator integration: requires Apple toolchain')
        return
    library, output = (Path(value).resolve() for value in sys.argv[1:3])
    repo = Path(__file__).resolve().parents[5]
    output.mkdir(parents=True, exist_ok=True)
    binary = output/'swift-coordinator-test'
    sources = ['RustRuntimeSession', 'RustRuntimeProcess', 'RuntimeCPUGovernor', 'RuntimeMountObserver', 'RustRuntimeKernel', 'RustRuntimeFiles',
               'RustRuntimeNativeIO', 'RustNativeRegistry', 'RustNativeInvocation', 'RustRuntimeLegacyImport',
               'RustCommandExecutor', 'ShellExecutor', 'ExecutionCoordinator']
    subprocess.run(['xcrun', 'swiftc', '-I', str(repo/'src/shared/core/include'),
                    *(str(repo/'src/ios/Terminal'/f'{name}.swift') for name in sources),
                    str(Path(__file__).with_name('swift_coordinator.swift')), str(library), '-o', str(binary)],
                   check=True, timeout=60)
    with tempfile.TemporaryDirectory(prefix='senko-swift-coordinator-') as folder:
        root = Path(folder)
        source = prepare(root, os.environ.get('SENKO_RUNTIME_ALPINE_ARCHIVE'))
        subprocess.run([str(binary), str(source), str(root/'state')], check=True, timeout=60)


if __name__ == '__main__':
    main()
